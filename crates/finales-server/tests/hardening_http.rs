//! The HTTP layer under hostile input: malformed framing, slow and idle
//! connections, oversized bodies, and too many connections at once.

mod support;

use finales_core::obj;
use finales_server::http::{self, Handler, Limits, Request, Response};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{eventually, TestServer, PASSWORD};

/// Answers every request with what it saw of it.
struct Echo;

impl Handler for Echo {
    fn handle(&self, request: Request) -> Response {
        match request.path.as_str() {
            "/panic" => panic!("boom"),
            "/wait" => std::thread::sleep(Duration::from_millis(600)),
            _ => {}
        }
        Response::json(
            200,
            &obj! {
                "method" => request.method.as_str(),
                "path" => request.path.as_str(),
                "body" => String::from_utf8_lossy(&request.body).to_string(),
                "length" => request.body.len() as i64,
                "peer" => request.peer.map(|p| p.ip().to_string()),
            },
        )
    }
}

fn start(limits: Limits) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || http::serve(listener, Arc::new(Echo), limits));
    address
}

fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    stream
}

/// Everything the server sends until it closes the connection.
fn rest(stream: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    String::from_utf8_lossy(&out).to_string()
}

/// Sends `raw`, half-closes, and returns the whole answer.
fn exchange(address: SocketAddr, raw: &[u8]) -> String {
    let mut stream = connect(address);
    stream.write_all(raw).unwrap();
    let _ = stream.shutdown(std::net::Shutdown::Write);
    rest(&mut stream)
}

/// Exactly one response, head and body, from a connection that stays open.
fn one_response(stream: &mut TcpStream) -> String {
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let text = String::from_utf8_lossy(&seen).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                return text;
            }
        }
        match stream.read(&mut byte) {
            Ok(1) => seen.push(byte[0]),
            _ => return String::from_utf8_lossy(&seen).to_string(),
        }
    }
}

fn status(answer: &str) -> &str {
    answer.get(9..12).unwrap_or("none")
}

const PROBE: &[u8] = b"GET /probe HTTP/1.1\r\nConnection: close\r\n\r\n";

// ------------------------------------------------------------------- C1

#[test]
fn a_huge_chunk_size_is_refused_and_costs_no_connection() {
    let address = start(Limits { max_connections: 4, reserved_connections: 0, ..Limits::default() });
    let overflow = b"POST /x HTTP/1.1\r\nAuthorization: Bearer t\r\nTransfer-Encoding: chunked\r\n\r\n\
                     1\r\nx\r\nffffffffffffffff\r\n";
    // Far more requests than there are connections: if any of them took
    // its slot along, the server would be full for good.
    for _ in 0..40 {
        let answer = exchange(address, overflow);
        assert_eq!(status(&answer), "413", "{answer}");
    }
    for _ in 0..40 {
        assert_eq!(status(&exchange(address, b"GET /panic HTTP/1.1\r\n\r\n")), "500");
    }
    for size in ["fffffffffffffffff", "7fffffffffffffff", "100000000", "ffffffffffffffff"] {
        let request = format!("POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n{size}\r\n");
        assert!(matches!(status(&exchange(address, request.as_bytes())), "400" | "413"), "{size}");
    }
    let answer = exchange(address, PROBE);
    assert_eq!(status(&answer), "200", "the server still answers: {answer}");
}

// ------------------------------------------------------------------- H2

#[test]
fn requests_without_credentials_have_a_small_body_limit() {
    let address = start(Limits::default());
    let body = "x".repeat(100_000);
    let anonymous = format!("POST /a HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    assert_eq!(status(&exchange(address, anonymous.as_bytes())), "413");
    // Refused on the header alone: nothing of the body needs to be sent.
    assert_eq!(status(&exchange(address, b"POST /a HTTP/1.1\r\nContent-Length: 65537\r\n\r\n")), "413");
    let chunked =
        format!("POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
    assert_eq!(status(&exchange(address, chunked.as_bytes())), "413");
    // Signing in fits easily, and so does anything up to the limit.
    let form = "x".repeat(65_536);
    let fits = format!("POST /a HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{form}", form.len());
    assert!(exchange(address, fits.as_bytes()).contains(r#""length":65536"#));
    // With credentials the general limit applies.
    let signed = format!(
        "POST /a HTTP/1.1\r\nConnection: close\r\nAuthorization: Bearer t\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    assert!(exchange(address, signed.as_bytes()).contains(r#""length":100000"#));
    let chunked = format!(
        "POST /a HTTP/1.1\r\nConnection: close\r\nAuthorization: Bearer t\r\nTransfer-Encoding: chunked\r\n\r\n\
         {:x}\r\n{body}\r\n0\r\n\r\n",
        body.len()
    );
    assert!(exchange(address, chunked.as_bytes()).contains(r#""length":100000"#));
}

#[test]
fn announcing_a_large_body_reserves_nothing() {
    // Two hundred connections each promise 30 MiB and send nothing. If the
    // promise were believed, that would be 6 GiB of zeroed memory; as it
    // is, the connections wait for data that never comes.
    let address = start(Limits { max_connections_per_peer: 400, ..Limits::default() });
    let promise = b"POST /a HTTP/1.1\r\nAuthorization: Bearer t\r\nContent-Length: 31457280\r\n\r\nabc";
    let held: Vec<TcpStream> = (0..200)
        .map(|_| {
            let mut stream = connect(address);
            stream.write_all(promise).unwrap();
            stream
        })
        .collect();
    assert_eq!(status(&exchange(address, PROBE)), "200");
    drop(held);
}

// ------------------------------------------------------------------- H3

#[test]
fn a_request_head_must_arrive_within_its_deadline() {
    let address = start(Limits { head_timeout: Duration::from_millis(400), ..Limits::default() });
    // One byte every 100 ms keeps every single read alive. Only a deadline
    // for the whole head ends this.
    let mut stream = connect(address);
    stream.write_all(b"GET /slow HTTP/1.1\r\nX-Drip: ").unwrap();
    let started = Instant::now();
    let mut answer = String::new();
    for _ in 0..50 {
        if stream.write_all(b"a").is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        stream.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        let mut seen = [0u8; 2048];
        match stream.read(&mut seen) {
            Ok(0) => break,
            Ok(n) => {
                answer.push_str(&String::from_utf8_lossy(&seen[..n]));
                break;
            }
            Err(_) => {}
        }
    }
    assert!(started.elapsed() < Duration::from_secs(3), "cut off after {:?}", started.elapsed());
    assert_eq!(status(&answer), "408", "{answer}");
    assert!(answer.to_ascii_lowercase().contains("connection: close"));

    // A connection that says nothing at all is closed without an answer.
    let mut silent = connect(address);
    let started = Instant::now();
    assert_eq!(rest(&mut silent), "");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_body_must_keep_a_minimum_pace() {
    let address = start(Limits { body_timeout: Duration::from_millis(600), min_body_rate: 5_000, ..Limits::default() });
    let mut stream = connect(address);
    stream.write_all(b"POST /slow HTTP/1.1\r\nAuthorization: Bearer t\r\nContent-Length: 5000\r\n\r\nstart").unwrap();
    let started = Instant::now();
    let answer = rest(&mut stream);
    assert_eq!(status(&answer), "408", "{answer}");
    assert!(started.elapsed() < Duration::from_secs(3));
    // The same for a chunked body that stops in the middle of a chunk.
    let mut stream = connect(address);
    stream
        .write_all(b"POST /slow HTTP/1.1\r\nAuthorization: Bearer t\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabc")
        .unwrap();
    assert_eq!(status(&rest(&mut stream)), "408");
    // A body that arrives at a fair pace gets the time its size needs:
    // 6000 bytes in six parts take longer than the grace period alone.
    let mut stream = connect(address);
    stream
        .write_all(
            b"POST /fair HTTP/1.1\r\nConnection: close\r\nAuthorization: Bearer t\r\nContent-Length: 6000\r\n\r\n",
        )
        .unwrap();
    for _ in 0..6 {
        stream.write_all(&[b'x'; 1000]).unwrap();
        std::thread::sleep(Duration::from_millis(150));
    }
    assert!(rest(&mut stream).contains(r#""length":6000"#));
}

#[test]
fn idle_connections_are_closed_sooner_than_new_ones() {
    let address = start(Limits {
        idle_timeout: Duration::from_millis(700),
        head_timeout: Duration::from_secs(5),
        ..Limits::default()
    });
    let mut stream = connect(address);
    stream.write_all(b"GET /one HTTP/1.1\r\n\r\n").unwrap();
    assert!(one_response(&mut stream).contains("connection: keep-alive"));
    // A second request on the same connection is served ...
    std::thread::sleep(Duration::from_millis(100));
    stream.write_all(b"GET /two HTTP/1.1\r\n\r\n").unwrap();
    assert!(one_response(&mut stream).contains(r#""path":"/two""#));
    // ... and then the connection is closed for being idle.
    let started = Instant::now();
    assert_eq!(rest(&mut stream), "");
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
}

#[test]
fn one_address_cannot_take_every_connection() {
    let address = start(Limits { max_connections_per_peer: 3, ..Limits::default() });
    let held: Vec<TcpStream> = (0..3).map(|_| connect(address)).collect();
    // The server counts a connection when it accepts it, shortly after the
    // client sees it established.
    let refused = eventually("the limit to apply", || {
        let answer = exchange(address, PROBE);
        (status(&answer) == "503").then_some(answer)
    });
    assert!(refused.contains("too many connections from this address"), "{refused}");
    drop(held);
    eventually("the places to be given back", || (status(&exchange(address, PROBE)) == "200").then_some(()));
}

#[test]
fn the_health_check_answers_when_the_server_is_full() {
    let address = start(Limits { max_connections: 3, reserved_connections: 2, ..Limits::default() });
    let held: Vec<TcpStream> = (0..3).map(|_| connect(address)).collect();
    eventually("the server to be full", || {
        (status(&exchange(address, b"GET /other HTTP/1.1\r\n\r\n")) == "503").then_some(())
    });
    let health = exchange(address, b"GET /healthz HTTP/1.1\r\n\r\n");
    assert_eq!(status(&health), "200", "{health}");
    assert!(health.contains("connection: close"), "a reserved connection serves one request");
    assert_eq!(status(&exchange(address, b"POST /healthz HTTP/1.1\r\n\r\n")), "503");
    // The reserve is small and guarded by the same deadline, only shorter.
    let reserve: Vec<TcpStream> = (0..2).map(|_| connect(address)).collect();
    let full = eventually("the reserve to be full", || {
        let answer = exchange(address, b"GET /healthz HTTP/1.1\r\n\r\n");
        (status(&answer) == "503").then_some(answer)
    });
    assert!(full.contains("no free connections"), "{full}");
    let started = Instant::now();
    eventually("the reserve to clear", || {
        (status(&exchange(address, b"GET /healthz HTTP/1.1\r\n\r\n")) == "200").then_some(())
    });
    assert!(started.elapsed() < Duration::from_secs(4));
    drop((held, reserve));
}

#[test]
fn the_forwarded_address_counts_only_when_the_proxy_is_trusted() {
    let request = b"GET /who HTTP/1.1\r\nConnection: close\r\nX-Forwarded-For: 203.0.113.9, 198.51.100.7\r\n\r\n";
    let plain = start(Limits::default());
    assert!(exchange(plain, request).contains(r#""peer":"127.0.0.1""#));

    let trusting = start(Limits { trust_forwarded_for: true, max_connections_per_peer: 2, ..Limits::default() });
    // The last entry is the one the proxy added; the others are hearsay.
    assert!(exchange(trusting, request).contains(r#""peer":"198.51.100.7""#));
    assert!(exchange(trusting, PROBE).contains(r#""peer":"127.0.0.1""#), "no header, no change");
    let garbled = b"GET /who HTTP/1.1\r\nConnection: close\r\nX-Forwarded-For: nonsense\r\n\r\n";
    assert!(exchange(trusting, garbled).contains(r#""peer":"127.0.0.1""#));

    // The proxy's own connections are not limited, its clients' requests
    // are: two at a time for one address here.
    let slow = |client: &str| {
        let mut stream = connect(trusting);
        write!(stream, "GET /wait HTTP/1.1\r\nConnection: close\r\nX-Forwarded-For: {client}\r\n\r\n").unwrap();
        stream
    };
    let mut busy: Vec<TcpStream> = (0..2).map(|_| slow("198.51.100.7")).collect();
    std::thread::sleep(Duration::from_millis(200));
    let mut third = slow("198.51.100.7");
    let mut other = slow("198.51.100.8");
    let third = rest(&mut third);
    assert_eq!(status(&third), "503", "{third}");
    assert!(third.contains("too many requests from this address"));
    assert_eq!(status(&rest(&mut other)), "200");
    for stream in &mut busy {
        assert_eq!(status(&rest(stream)), "200");
    }
    let held: Vec<TcpStream> = (0..10).map(|_| connect(trusting)).collect();
    assert_eq!(status(&exchange(trusting, request)), "200");
    drop(held);
}

// ------------------------------------------------------------------- M6

#[test]
fn ambiguous_framing_is_refused_and_the_connection_closed() {
    let address = start(Limits::default());
    let auth = "Authorization: Bearer t\r\n";
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "content-length with transfer-encoding",
            format!("POST /a HTTP/1.1\r\n{auth}Content-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"),
            "400",
        ),
        (
            "transfer-encoding with content-length",
            format!("POST /a HTTP/1.1\r\n{auth}Transfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n0\r\n\r\n"),
            "400",
        ),
        (
            "two different lengths",
            "POST /a HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello!".into(),
            "400",
        ),
        ("two equal lengths", "POST /a HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello".into(), "400"),
        ("a list of lengths", "POST /a HTTP/1.1\r\nContent-Length: 5, 5\r\n\r\nhello".into(), "400"),
        (
            "two transfer codings",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".into(),
            "400",
        ),
        ("space before the colon", "POST /a HTTP/1.1\r\nContent-Length : 5\r\n\r\nhello".into(), "400"),
        ("tab before the colon", "GET /a HTTP/1.1\r\nHost\t: x\r\n\r\n".into(), "400"),
        ("a folded header", "GET /a HTTP/1.1\r\nX-A: 1\r\n continued\r\n\r\n".into(), "400"),
        ("a header that starts with a tab", "GET /a HTTP/1.1\r\n\tX-A: 1\r\n\r\n".into(), "400"),
        ("a header name with a space", "GET /a HTTP/1.1\r\nX A: 1\r\n\r\n".into(), "400"),
        ("a header name with a bracket", "GET /a HTTP/1.1\r\nX(A): 1\r\n\r\n".into(), "400"),
        ("an empty header name", "GET /a HTTP/1.1\r\n: 1\r\n\r\n".into(), "400"),
        ("a header without a colon", "GET /a HTTP/1.1\r\nHost\r\n\r\n".into(), "400"),
        ("a signed length", "POST /a HTTP/1.1\r\nContent-Length: +5\r\n\r\nhello".into(), "400"),
        ("a negative length", "POST /a HTTP/1.1\r\nContent-Length: -1\r\n\r\n".into(), "400"),
        ("a hexadecimal length", "POST /a HTTP/1.1\r\nContent-Length: 0x5\r\n\r\nhello".into(), "400"),
        ("an empty length", "POST /a HTTP/1.1\r\nContent-Length:\r\n\r\n".into(), "400"),
        ("a length with a space inside", "POST /a HTTP/1.1\r\nContent-Length: 1 0\r\n\r\n0123456789".into(), "400"),
        (
            "a length beyond all integers",
            format!("POST /a HTTP/1.1\r\nContent-Length: {}\r\n\r\n", "9".repeat(40)),
            "413",
        ),
        (
            "a coding that only contains chunked",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: xchunked\r\n\r\n0\r\n\r\n".into(),
            "501",
        ),
        (
            "a coding before chunked",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n".into(),
            "501",
        ),
        ("a coding other than chunked", "POST /a HTTP/1.1\r\nTransfer-Encoding: identity\r\n\r\n".into(), "501"),
        ("chunked in HTTP/1.0", "POST /a HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".into(), "400"),
        (
            "a signed chunk size",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n+3\r\nabc\r\n0\r\n\r\n".into(),
            "400",
        ),
        (
            "a prefixed chunk size",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0x3\r\nabc\r\n0\r\n\r\n".into(),
            "400",
        ),
        (
            "a padded chunk size",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3 \r\nabc\r\n0\r\n\r\n".into(),
            "400",
        ),
        (
            "an empty chunk size",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n\r\nabc\r\n0\r\n\r\n".into(),
            "400",
        ),
        (
            "chunk data without CR LF",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabcXX0\r\n\r\n".into(),
            "400",
        ),
        (
            "chunk data longer than its size",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabcd\r\n0\r\n\r\n".into(),
            "400",
        ),
        (
            "chunk data ended by a bare LF",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\n0\r\n\r\n".into(),
            "400",
        ),
        (
            "a chunk size ended by a bare LF",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\nabc\r\n0\r\n\r\n".into(),
            "400",
        ),
        ("a request line ended by a bare LF", "GET /a HTTP/1.1\nHost: x\r\n\r\n".into(), "400"),
        ("a header ended by a bare LF", "GET /a HTTP/1.1\r\nHost: x\n\r\n".into(), "400"),
        ("only bare LFs", "GET /a HTTP/1.1\nHost: x\n\n".into(), "400"),
        ("a bare CR inside a header", "GET /a HTTP/1.1\r\nX-A: 1\rX-B: 2\r\n\r\n".into(), "400"),
        ("a NUL inside a header", "GET /a HTTP/1.1\r\nX-A: 1\0\r\n\r\n".into(), "400"),
        ("an encoded slash", "GET /assets/js%2Fapp.js HTTP/1.1\r\n\r\n".into(), "400"),
        ("an encoded slash in lower case", "GET /a%2fb HTTP/1.1\r\n\r\n".into(), "400"),
        ("an encoded slash before dots", "GET /a/..%2f..%2fb HTTP/1.1\r\n\r\n".into(), "400"),
        ("two spaces in the request line", "GET  /a HTTP/1.1\r\n\r\n".into(), "400"),
        ("a tab in the request line", "GET\t/a HTTP/1.1\r\n\r\n".into(), "400"),
        ("an unknown version", "GET /a HTTP/1.15\r\n\r\n".into(), "400"),
        ("HTTP/2 in clear text", "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".into(), "400"),
        ("a method with a bracket", "G(ET /a HTTP/1.1\r\n\r\n".into(), "400"),
    ];
    for (what, request, expected) in &cases {
        // A second request follows on the same connection. If the first
        // were framed differently by a proxy in front, this is the one
        // that would slip through; it must never be answered.
        let smuggled = format!("{request}GET /smuggled HTTP/1.1\r\nConnection: close\r\n\r\n");
        let answer = exchange(address, smuggled.as_bytes());
        assert_eq!(status(&answer), *expected, "{what}: {answer}");
        assert!(answer.contains("connection: close"), "{what}: {answer}");
        assert_eq!(answer.matches("HTTP/1.1 ").count(), 1, "{what}: nothing after the refusal: {answer}");
        assert!(!answer.contains("smuggled"), "{what}: {answer}");
    }
}

#[test]
fn well_formed_requests_of_every_kind_are_still_served() {
    let address = start(Limits::default());
    let cases: Vec<(&str, String, &str)> = vec![
        ("lower-case headers", "post /a HTTP/1.1\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi".into(), r#""body":"hi""#),
        ("no space after the colon", "POST /a HTTP/1.1\r\nContent-Length:2\r\nConnection:close\r\n\r\nhi".into(), r#""body":"hi""#),
        ("padded values", "POST /a HTTP/1.1\r\nContent-Length: \t2 \r\nConnection: close\r\n\r\nhi".into(), r#""body":"hi""#),
        ("an empty value", "GET /a HTTP/1.1\r\nX-Empty:\r\nConnection: close\r\n\r\n".into(), r#""path":"/a""#),
        ("leading zeros", "POST /a HTTP/1.1\r\nContent-Length: 002\r\nConnection: close\r\n\r\nhi".into(), r#""body":"hi""#),
        ("HTTP/1.0", "GET /a HTTP/1.0\r\n\r\n".into(), r#""path":"/a""#),
        (
            "chunked, any case, with extensions and trailers",
            "POST /a HTTP/1.1\r\nTransfer-Encoding: Chunked\r\nConnection: close\r\n\r\n\
             3;name=value\r\nabc\r\nA\r\n0123456789\r\n0\r\nX-Trailer: 1\r\n\r\n"
                .into(),
            r#""body":"abc0123456789""#,
        ),
        ("an empty line first", "\r\nGET /a HTTP/1.1\r\nConnection: close\r\n\r\n".into(), r#""path":"/a""#),
        ("encoded characters", "GET /a%20b%3Fc/%C3%A9?q=%2F HTTP/1.1\r\nConnection: close\r\n\r\n".into(), r#""path":"/a b?c/é""#),
        ("a colon in the value", "GET /a HTTP/1.1\r\nHost: localhost:13371\r\nConnection: close\r\n\r\n".into(), r#""path":"/a""#),
        (
            "what a browser sends",
            "GET /a HTTP/1.1\r\nHost: localhost:13371\r\nUser-Agent: Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101\r\n\
             Accept: text/html,application/xhtml+xml;q=0.9,*/*;q=0.8\r\nAccept-Language: de,en-US;q=0.7\r\n\
             Accept-Encoding: gzip, deflate, br\r\nCookie: a=b; c=\"d\"\r\nSec-Fetch-Dest: document\r\n\
             If-None-Match: \"abc\"\r\nConnection: close\r\n\r\n"
                .into(),
            r#""path":"/a""#,
        ),
    ];
    for (what, request, expected) in &cases {
        let answer = exchange(address, request.as_bytes());
        assert_eq!(status(&answer), "200", "{what}: {answer}");
        assert!(answer.contains(expected), "{what}: {answer}");
    }
    // Requests in a row on one connection, each framed by its length.
    let answer = exchange(
        address,
        b"POST /1 HTTP/1.1\r\nContent-Length: 3\r\n\r\noneGET /2 HTTP/1.1\r\n\r\nPOST /3 HTTP/1.1\r\n\
          Transfer-Encoding: chunked\r\n\r\n5\r\nthree\r\n0\r\n\r\nGET /4 HTTP/1.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(answer.matches("HTTP/1.1 200").count(), 4, "{answer}");
    assert!(answer.contains(r#""body":"three""#));
    // Expect: 100-continue is honoured only for a body that will be read.
    let answer = exchange(address, b"POST /a HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 70000\r\n\r\n");
    assert_eq!(status(&answer), "413", "{answer}");
}

// ------------------------------------------------------------------ L13

/// The headers of the answer to a GET, lower-cased.
fn head_of(server: &TestServer, path: &str, extra: &str) -> String {
    let mut stream = TcpStream::connect(server.url.trim_start_matches("http://")).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n{extra}\r\n").unwrap();
    let answer = rest(&mut stream).to_ascii_lowercase();
    answer.split("\r\n\r\n").next().unwrap_or_default().to_string()
}

#[test]
fn every_response_isolates_itself_from_other_origins() {
    let server = TestServer::new();
    let ada = server.user("ada", &[]);
    let page = "content-security-policy: default-src 'self'";
    let inert = "content-security-policy: default-src 'none'; frame-ancestors 'none'";
    let cases = [
        ("/", "accept: text/html\r\n", "200", page),
        ("/docs", "", "200", page),
        // Scripts carry the page's policy: the service worker is governed
        // by the policy it is delivered with and must be able to fetch.
        ("/sw.js", "", "200", page),
        ("/assets/js/app.js", "", "200", page),
        ("/assets/css/base.css", "", "200", inert),
        ("/assets/icons/icon-192.png", "", "200", inert),
        ("/manifest.webmanifest", "", "200", inert),
        ("/favicon.ico", "", "200", "content-security-policy: default-src 'none'; style-src 'unsafe-inline'"),
        ("/healthz", "", "200", inert),
        ("/api/v1/me", "", "401", inert),
        ("/no/such/route", "", "401", inert),
        ("/a%2fb", "", "400", inert),
    ];
    for (path, extra, expected, policy) in cases {
        let head = head_of(&server, path, extra);
        assert!(head.starts_with(&format!("http/1.1 {expected}")), "{path}: {head}");
        for header in [
            "x-content-type-options: nosniff",
            "x-frame-options: deny",
            "referrer-policy: no-referrer",
            "cross-origin-opener-policy: same-origin",
            "cross-origin-resource-policy: same-origin",
            "permissions-policy: camera=(self), microphone=(self), geolocation=()",
            policy,
        ] {
            assert!(head.contains(header), "{path} lacks {header}: {head}");
        }
        assert_eq!(head.matches("content-security-policy:").count(), 1, "{path}: {head}");
    }
    // A stored file keeps the stricter policy it is handed out with.
    let stored = ada
        .upload("/api/v1/attachments", &[("filename", "page.html")], "text/html", b"<script>alert(1)</script>")
        .unwrap();
    let token = ada
        .post("/user_management/authenticate", &obj! { "username" => "ada", "password" => PASSWORD })
        .unwrap();
    let head = head_of(
        &server,
        &format!("/api/v1/attachments/{}/content", stored.str_at("id").unwrap()),
        &format!("authorization: Bearer {}\r\n", token.str_at("access_token").unwrap()),
    );
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert_eq!(head.matches("content-security-policy:").count(), 1, "{head}");
    assert!(head.contains("sandbox") && !head.contains(inert), "{head}");
    assert!(head.contains("cross-origin-resource-policy: same-origin"));
}

#[test]
fn asset_paths_cannot_leave_the_interface_directory() {
    let dir = std::env::temp_dir().join(format!("finales-ui-{}", finales_core::crypto::uuid4()));
    std::fs::create_dir_all(dir.join("ui/js")).unwrap();
    std::fs::write(dir.join("ui/js/app.js"), "// app").unwrap();
    std::fs::write(dir.join("secret.key"), "secret").unwrap();
    let server = TestServer::start(finales_server::Config { ui_dir: Some(dir.join("ui")), ..support::config() });
    assert!(head_of(&server, "/assets/js/app.js", "").starts_with("http/1.1 200"));
    for path in [
        "/assets/..%5Csecret.key",
        "/assets/js%5C..%5C..%5Csecret.key",
        "/assets/C:%5Csecret.key",
        "/assets/js/app.js::$DATA",
        "/assets/js/app.js:stream",
        "/assets/%2E%2E/secret.key",
        "/assets/..%2Fsecret.key",
    ] {
        let head = head_of(&server, path, "");
        assert!(head.starts_with("http/1.1 404") || head.starts_with("http/1.1 400"), "{path}: {head}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
