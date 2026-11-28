//! A small HTTP/1.1 server on top of `std::net`.
//!
//! One thread per connection, keep-alive, `Content-Length` and chunked
//! request bodies, `Expect: 100-continue`, and hard limits on everything a
//! client controls. It speaks plain HTTP; put a reverse proxy in front for
//! TLS, as one would with uvicorn for FINALES2.

use finales_core::Json;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct Request {
    pub method: String,
    /// Percent-decoded path without the query string.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Header names are lower-cased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub peer: Option<SocketAddr>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// Path segments, ignoring a trailing slash: `/requests/` → `["requests"]`.
    pub fn segments(&self) -> Vec<&str> {
        self.path.split('/').filter(|s| !s.is_empty()).collect()
    }

    pub fn bearer_token(&self) -> Option<&str> {
        let value = self.header("authorization")?;
        let (scheme, token) = value.split_once(' ')?;
        scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
    }

    pub fn wants_html(&self) -> bool {
        self.header("accept").is_some_and(|a| a.contains("text/html"))
    }

    pub fn is_form(&self) -> bool {
        self.header("content-type").is_some_and(|t| t.starts_with("application/x-www-form-urlencoded"))
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
    /// Sent instead of `body`, straight from the disk: `length` bytes of
    /// the file from `start`. For files too large to hold in memory.
    pub file: Option<FileBody>,
}

pub struct FileBody {
    pub path: std::path::PathBuf,
    pub start: u64,
    pub length: u64,
}

impl Response {
    pub fn bytes(status: u16, content_type: &str, body: Vec<u8>) -> Response {
        Response { status, headers: vec![("content-type", content_type.to_string())], body, file: None }
    }

    /// A response whose body is a part of a file.
    pub fn file(status: u16, content_type: &str, path: std::path::PathBuf, start: u64, length: u64) -> Response {
        let mut response = Response::bytes(status, content_type, Vec::new());
        response.file = Some(FileBody { path, start, length });
        response
    }

    pub fn json(status: u16, value: &Json) -> Response {
        Response::bytes(status, "application/json", value.to_compact().into_bytes()).header("cache-control", "no-store")
    }

    pub fn text(status: u16, text: &str) -> Response {
        Response::bytes(status, "text/plain; charset=utf-8", text.as_bytes().to_vec())
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Response {
        self.headers.retain(|(n, _)| *n != name);
        self.headers.push((name, value.into()));
        self
    }
}

pub trait Handler: Send + Sync + 'static {
    fn handle(&self, request: Request) -> Response;
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub max_header_bytes: usize,
    pub max_body_bytes: usize,
    pub max_connections: usize,
    pub idle_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_header_bytes: 64 * 1024,
            max_body_bytes: 32 * 1024 * 1024,
            max_connections: 512,
            idle_timeout: Duration::from_secs(60),
        }
    }
}

/// Decodes `%XX` escapes (and `+` as a space when `plus` is set). `None`
/// if the result is not valid UTF-8.
pub fn percent_decode(text: &str, plus: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = text.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' if plus => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Parses `a=1&b=two` as sent in query strings and form bodies.
pub fn parse_pairs(text: &str) -> Vec<(String, String)> {
    text.split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((percent_decode(name, true)?, percent_decode(value, true)?))
        })
        .collect()
}

fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

enum ReadError {
    /// The peer closed the connection or went quiet; nothing to answer.
    Closed,
    /// Answer with this status and close.
    Reject(u16, &'static str),
}

impl From<io::Error> for ReadError {
    fn from(_: io::Error) -> Self {
        ReadError::Closed
    }
}

fn read_line(reader: &mut BufReader<TcpStream>, budget: &mut usize) -> Result<String, ReadError> {
    let mut line = Vec::new();
    let read = reader.by_ref().take(*budget as u64 + 1).read_until(b'\n', &mut line)?;
    if read == 0 {
        return Err(ReadError::Closed);
    }
    if read > *budget || line.last() != Some(&b'\n') {
        return Err(if read > *budget {
            ReadError::Reject(431, "the request headers are too large")
        } else {
            ReadError::Closed
        });
    }
    *budget -= read;
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| ReadError::Reject(400, "the request headers are not valid UTF-8"))
}

fn read_request(
    reader: &mut BufReader<TcpStream>,
    writer: &mut TcpStream,
    limits: &Limits,
    peer: Option<SocketAddr>,
) -> Result<(Request, bool), ReadError> {
    let mut budget = limits.max_header_bytes;
    let mut request_line = read_line(reader, &mut budget)?;
    while request_line.is_empty() {
        request_line = read_line(reader, &mut budget)?;
    }
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ReadError::Reject(400, "the request line is malformed"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(ReadError::Reject(400, "only HTTP/1.x is supported"));
    }
    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let path = percent_decode(raw_path, false)
        .filter(|p| p.starts_with('/') && !p.contains('\0') && !p.split('/').any(|s| s == ".."))
        .ok_or(ReadError::Reject(400, "the request path is not valid"))?;

    let mut headers = Vec::new();
    loop {
        let line = read_line(reader, &mut budget)?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or(ReadError::Reject(400, "a header line is malformed"))?;
        if headers.len() >= 100 {
            return Err(ReadError::Reject(431, "too many request headers"));
        }
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let header = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());

    let keep_alive = match header("connection").map(str::to_ascii_lowercase).as_deref() {
        Some("close") => false,
        Some("keep-alive") => true,
        _ => version == "HTTP/1.1",
    };
    if header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }

    let mut body = Vec::new();
    if header("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked")) {
        loop {
            let mut size_budget = 1024;
            let size_line = read_line(reader, &mut size_budget)?;
            let size = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16)
                .map_err(|_| ReadError::Reject(400, "a chunk size is malformed"))?;
            if body.len() + size > limits.max_body_bytes {
                return Err(ReadError::Reject(413, "the request body is too large"));
            }
            if size == 0 {
                // Trailers, then the final empty line.
                let mut trailer_budget = 8 * 1024;
                while !read_line(reader, &mut trailer_budget)?.is_empty() {}
                break;
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
        }
    } else if let Some(length) = header("content-length") {
        let length: usize = length.parse().map_err(|_| ReadError::Reject(400, "content-length is not a number"))?;
        if length > limits.max_body_bytes {
            return Err(ReadError::Reject(413, "the request body is too large"));
        }
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    }

    let request =
        Request { method: method.to_ascii_uppercase(), path, query: parse_pairs(raw_query), headers, body, peer };
    Ok((request, keep_alive))
}

fn write_response(writer: &mut TcpStream, response: &Response, keep_alive: bool, head_only: bool) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status));
    for (name, value) in &response.headers {
        // Header values come from the server itself; stripping line breaks
        // is a last line of defence against response splitting.
        let clean: String = value.chars().filter(|c| *c != '\r' && *c != '\n').collect();
        head.push_str(&format!("{name}: {clean}\r\n"));
    }
    // Open the file before promising its length.
    let mut source = match &response.file {
        Some(part) => {
            use std::io::Seek;
            let mut file = std::fs::File::open(&part.path)?;
            file.seek(io::SeekFrom::Start(part.start))?;
            Some(file.take(part.length))
        }
        None => None,
    };
    let length = response.file.as_ref().map_or(response.body.len() as u64, |part| part.length);
    head.push_str(&format!("content-length: {length}\r\n"));
    head.push_str(if keep_alive { "connection: keep-alive\r\n" } else { "connection: close\r\n" });
    head.push_str("x-content-type-options: nosniff\r\nreferrer-policy: no-referrer\r\nx-frame-options: DENY\r\n\r\n");
    writer.write_all(head.as_bytes())?;
    if !head_only {
        match &mut source {
            Some(file) => {
                // A file that is shorter than promised cannot be put
                // right once the head is out; the connection must close.
                if io::copy(file, writer)? != length {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file ended early"));
                }
            }
            None => writer.write_all(&response.body)?,
        }
    }
    writer.flush()
}

/// Closes a connection whose request was refused without losing the reply:
/// stop sending, then swallow what the client is still sending for a
/// moment. Closing with unread input would reset the connection and could
/// discard the response before the client reads it.
fn linger(reader: &mut BufReader<TcpStream>, writer: &TcpStream) {
    let _ = writer.shutdown(std::net::Shutdown::Write);
    let _ = writer.set_read_timeout(Some(Duration::from_secs(2)));
    let mut sink = [0u8; 8192];
    let mut swallowed = 0;
    while swallowed < 1 << 20 {
        match reader.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => swallowed += n,
        }
    }
}

fn serve_connection(stream: TcpStream, handler: &dyn Handler, limits: &Limits) {
    let peer = stream.peer_addr().ok();
    let _ = stream.set_read_timeout(Some(limits.idle_timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_nodelay(true);
    let Ok(read_half) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read_half);
    let mut writer = stream;
    loop {
        let (request, keep_alive) = match read_request(&mut reader, &mut writer, limits, peer) {
            Ok(parsed) => parsed,
            Err(ReadError::Closed) => return,
            Err(ReadError::Reject(status, message)) => {
                let body = finales_core::obj! { "detail" => message };
                let _ = write_response(&mut writer, &Response::json(status, &body), false, false);
                linger(&mut reader, &writer);
                return;
            }
        };
        let head_only = request.method == "HEAD";
        let response = catch_unwind(AssertUnwindSafe(|| handler.handle(request))).unwrap_or_else(|_| {
            Response::json(500, &finales_core::obj! { "detail" => "the server failed to handle this request" })
        });
        if write_response(&mut writer, &response, keep_alive, head_only).is_err() || !keep_alive {
            return;
        }
    }
}

/// Accepts connections on `listener` until the process exits.
pub fn serve(listener: TcpListener, handler: Arc<dyn Handler>, limits: Limits) -> io::Result<()> {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        if active.load(Ordering::Relaxed) >= limits.max_connections {
            let _ =
                stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            continue;
        }
        active.fetch_add(1, Ordering::Relaxed);
        let (handler, active) = (handler.clone(), active.clone());
        let spawned = std::thread::Builder::new().name("finales-http".into()).spawn(move || {
            serve_connection(stream, handler.as_ref(), &limits);
            active.fetch_sub(1, Ordering::Relaxed);
        });
        if spawned.is_err() {
            // The closure (and with it the count) never ran.
            // Nothing to undo beyond logging: the stream was moved and dropped.
            eprintln!("finales: could not start a thread for a new connection");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;

    impl Handler for Echo {
        fn handle(&self, request: Request) -> Response {
            if request.path == "/panic" {
                panic!("boom");
            }
            let body = finales_core::obj! {
                "method" => request.method,
                "path" => request.path,
                "q" => request.query_param("q"),
                "body" => String::from_utf8_lossy(&request.body).to_string(),
                "token" => request.bearer_token(),
            };
            Response::json(200, &body)
        }
    }

    fn start() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            serve(listener, Arc::new(Echo), Limits { max_body_bytes: 1000, ..Limits::default() })
        });
        address
    }

    fn exchange(address: SocketAddr, raw: &str) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn requests_bodies_and_keep_alive() {
        let address = start();
        let reply = exchange(
            address,
            "POST /a%20b/?q=x+y%26z HTTP/1.1\r\nHost: h\r\nAuthorization: Bearer tok\r\nContent-Length: 5\r\n\r\nhello\
             GET /second HTTP/1.1\r\nConnection: close\r\n\r\n",
        );
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
        assert!(reply.contains(r#""path":"/a b/""#) && reply.contains(r#""q":"x y&z""#), "{reply}");
        assert!(reply.contains(r#""body":"hello""#) && reply.contains(r#""token":"tok""#));
        assert!(reply.contains(r#""path":"/second""#), "the second request on the connection is answered");
        assert!(reply.contains("x-content-type-options: nosniff"));
    }

    #[test]
    fn chunked_bodies_and_expect_continue() {
        let address = start();
        let reply = exchange(
            address,
            "POST /c HTTP/1.1\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n\
             3\r\nabc\r\n2;ext=1\r\nde\r\n0\r\n\r\n",
        );
        assert!(reply.starts_with("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK"), "{reply}");
        assert!(reply.contains(r#""body":"abcde""#));
    }

    #[test]
    fn bad_and_oversized_requests_are_refused() {
        let address = start();
        assert!(exchange(address, "GARBAGE\r\n\r\n").starts_with("HTTP/1.1 400"));
        assert!(exchange(address, "GET /../etc/passwd HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 400"));
        assert!(exchange(address, "GET /%2e%2e/x HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 400"));
        assert!(exchange(address, "POST / HTTP/1.1\r\nContent-Length: 5000\r\n\r\n").starts_with("HTTP/1.1 413"));
        let huge = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(70_000));
        assert!(exchange(address, &huge).starts_with("HTTP/1.1 431"));
        assert!(exchange(address, "GET /panic HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 500"));
        // HEAD carries the length but no body.
        let head = exchange(address, "HEAD /x HTTP/1.1\r\nConnection: close\r\n\r\n");
        assert!(head.contains("content-length: ") && head.ends_with("\r\n\r\n"), "{head}");
    }

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("a%2Fb+c", false).as_deref(), Some("a/b+c"));
        assert_eq!(percent_decode("%ff", false), None);
        assert_eq!(percent_decode("%2", false), None);
        assert_eq!(
            parse_pairs("a=1&b=&c&d=%C3%A9"),
            [
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), String::new()),
                ("c".to_string(), String::new()),
                ("d".to_string(), "é".to_string())
            ]
        );
    }
}
