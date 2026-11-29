//! A small HTTP/1.1 server on top of `std::net`.
//!
//! One thread per connection, keep-alive, `Content-Length` and chunked
//! request bodies, `Expect: 100-continue`, and hard limits on everything a
//! client controls: sizes, the time a request may take to arrive, and the
//! number of connections in total and per address (see [`Limits`]). It
//! speaks plain HTTP; put a reverse proxy in front for TLS, as one would
//! with uvicorn for FINALES2.
//!
//! Requests are read strictly. Whatever two HTTP implementations could
//! frame differently is refused with 400 and the connection is closed,
//! because behind a proxy such a request can carry a second one that the
//! proxy never saw: `Content-Length` together with `Transfer-Encoding`, a
//! repeated length or coding, a length that is not all digits, a coding
//! other than `chunked`, bare line feeds, folded header lines, white space
//! before the colon of a header, and an encoded slash (`%2F`) in the path.

use finales_core::Json;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Request {
    pub method: String,
    /// Percent-decoded path without the query string.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Header names are lower-cased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The address of the client: that of the connection or, when
    /// [`Limits::trust_forwarded_for`] is set and the proxy named one, the
    /// last address in `X-Forwarded-For` (with port 0).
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
    /// The request line and all headers together.
    pub max_header_bytes: usize,
    pub max_body_bytes: usize,
    /// The body limit for requests without an `Authorization` header. Such
    /// requests are read before anyone has signed in; signing in is the
    /// largest of them and fits many times.
    pub max_unauthenticated_body_bytes: usize,
    /// Connections served at the same time.
    pub max_connections: usize,
    /// Connections accepted beyond `max_connections`. They are answered
    /// only if they ask for `GET /healthz`, so that a monitor still gets
    /// through when the server is full.
    pub reserved_connections: usize,
    /// Connections served at the same time for one client address. With
    /// `trust_forwarded_for` it is the number of requests being handled
    /// for one forwarded address instead.
    pub max_connections_per_peer: usize,
    /// Connections from this computer itself are not counted against
    /// `max_connections_per_peer`. A reverse proxy on the same machine
    /// would otherwise make all its users share one allowance. (With
    /// `trust_forwarded_for` the address counted is the one the proxy
    /// names, so the cap then applies per user again.)
    pub loopback_exempt: bool,
    /// Take the client's address from the last entry of `X-Forwarded-For`.
    /// Only for a server whose every connection comes from a reverse proxy
    /// that sets this header itself; anyone else could claim any address.
    pub trust_forwarded_for: bool,
    /// How long a connection may stay open between two requests.
    pub idle_timeout: Duration,
    /// How long the request line and headers may take to arrive, from the
    /// moment the connection is accepted or the first byte of a further
    /// request is seen.
    pub head_timeout: Duration,
    /// How long a body may take to arrive, on top of the time its size
    /// allows at `min_body_rate`.
    pub body_timeout: Duration,
    /// The slowest a body may arrive, in bytes per second.
    pub min_body_rate: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_header_bytes: 64 * 1024,
            max_body_bytes: 32 * 1024 * 1024,
            max_unauthenticated_body_bytes: 64 * 1024,
            max_connections: 512,
            reserved_connections: 8,
            max_connections_per_peer: 64,
            loopback_exempt: false,
            trust_forwarded_for: false,
            idle_timeout: Duration::from_secs(5),
            head_timeout: Duration::from_secs(10),
            body_timeout: Duration::from_secs(30),
            min_body_rate: 32 * 1024,
        }
    }
}

/// The one path that connections beyond the limit are answered on.
const HEALTH_PATH: &str = "/healthz";
/// The stack of a connection thread. Nothing is meant to recurse deeply;
/// the room is there in case something does.
const STACK_BYTES: usize = 4 * 1024 * 1024;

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
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

enum ReadError {
    /// The peer closed the connection or went quiet; nothing to answer.
    Closed,
    /// Nothing arrived in time, not even the start of a line.
    Quiet,
    /// Answer with this status and close.
    Reject(u16, &'static str),
}

const TOO_SLOW: ReadError = ReadError::Reject(408, "the request did not arrive in time");
const TOO_LARGE: ReadError = ReadError::Reject(413, "the request body is too large");

fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

impl From<io::Error> for ReadError {
    fn from(error: io::Error) -> Self {
        if is_timeout(&error) {
            TOO_SLOW
        } else {
            ReadError::Closed
        }
    }
}

/// Once a request has begun, silence is a request that is too slow.
fn begun<T>(outcome: Result<T, ReadError>) -> Result<T, ReadError> {
    outcome.map_err(|e| if matches!(e, ReadError::Quiet) { TOO_SLOW } else { e })
}

/// The reading side of a connection with an absolute deadline. A socket
/// timeout alone bounds each read, so that a client sending one byte at a
/// time could hold a connection for as long as it liked.
struct Timed {
    stream: TcpStream,
    deadline: Instant,
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buffer)
    }
}

type Reader = BufReader<Timed>;

/// Characters of a method or header name (RFC 9110 "token").
fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Reads one line that ends in CR LF and returns it without them.
fn read_line(reader: &mut Reader, budget: &mut usize) -> Result<String, ReadError> {
    let mut line = Vec::new();
    let read = match reader.by_ref().take(*budget as u64 + 1).read_until(b'\n', &mut line) {
        Ok(read) => read,
        Err(e) if is_timeout(&e) => return Err(if line.is_empty() { ReadError::Quiet } else { TOO_SLOW }),
        Err(_) => return Err(ReadError::Closed),
    };
    if read == 0 {
        return Err(ReadError::Closed);
    }
    if read > *budget {
        return Err(ReadError::Reject(431, "the request headers are too large"));
    }
    if line.last() != Some(&b'\n') {
        return Err(ReadError::Closed);
    }
    *budget -= read;
    line.pop();
    // A bare line feed ends a line for some servers and not for others.
    if line.pop() != Some(b'\r') || line.iter().any(|b| matches!(b, b'\r' | b'\0')) {
        return Err(ReadError::Reject(400, "lines must end in CR LF and contain no other control characters"));
    }
    String::from_utf8(line).map_err(|_| ReadError::Reject(400, "the request headers are not valid UTF-8"))
}

/// The pace a body has to keep: the deadline moves with what has arrived.
struct Pace {
    start: Instant,
    grace: Duration,
    rate: usize,
    received: usize,
}

impl Pace {
    fn deadline(&self) -> Instant {
        self.start + self.grace + Duration::from_secs_f64(self.received as f64 / self.rate.max(1) as f64)
    }
}

/// Appends exactly `count` bytes to `body`. The buffer grows with what has
/// arrived, never with what was announced.
fn read_exactly(reader: &mut Reader, body: &mut Vec<u8>, mut count: usize, pace: &mut Pace) -> Result<(), ReadError> {
    while count > 0 {
        reader.get_mut().deadline = pace.deadline();
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Err(ReadError::Closed);
        }
        let taken = available.len().min(count);
        body.extend_from_slice(&available[..taken]);
        reader.consume(taken);
        count -= taken;
        pace.received += taken;
    }
    Ok(())
}

/// The value of the one header called `name`; more than one is an error.
fn only<'h>(headers: &'h [(String, String)], name: &str, twice: &'static str) -> Result<Option<&'h str>, ReadError> {
    let mut found = headers.iter().filter(|(n, _)| n == name).map(|(_, v)| v.as_str());
    match (found.next(), found.next()) {
        (value, None) => Ok(value),
        _ => Err(ReadError::Reject(400, twice)),
    }
}

/// The client address a trusted proxy reports: the last entry of the last
/// `X-Forwarded-For` header, which is the one the proxy itself added.
fn forwarded_for(headers: &[(String, String)]) -> Option<IpAddr> {
    let (_, value) = headers.iter().rev().find(|(n, _)| n == "x-forwarded-for")?;
    let last = value.rsplit(',').next()?.trim();
    last.parse::<IpAddr>().ok().or_else(|| last.parse::<SocketAddr>().ok().map(|a| a.ip()))
}

fn read_request(
    reader: &mut Reader,
    writer: &mut TcpStream,
    limits: &Limits,
    peer: Option<SocketAddr>,
) -> Result<(Request, bool), ReadError> {
    let mut budget = limits.max_header_bytes;
    // Silence before the first byte is a connection that was not used.
    let mut request_line = read_line(reader, &mut budget).map_err(|e| match e {
        ReadError::Quiet => ReadError::Closed,
        other => other,
    })?;
    while request_line.is_empty() {
        request_line = begun(read_line(reader, &mut budget))?;
    }
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ReadError::Reject(400, "the request line is malformed"));
    };
    if !is_token(method) || !target.bytes().all(|b| (0x21..0x7f).contains(&b) || b >= 0x80) {
        return Err(ReadError::Reject(400, "the request line is malformed"));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(ReadError::Reject(400, "only HTTP/1.x is supported"));
    }
    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    // An encoded slash would become a path separator here and stay part of
    // a segment for a proxy that routes or filters by path.
    if raw_path.to_ascii_lowercase().contains("%2f") {
        return Err(ReadError::Reject(400, "the request path must not contain an encoded slash"));
    }
    let path = percent_decode(raw_path, false)
        .filter(|p| p.starts_with('/') && !p.contains('\0') && !p.split('/').any(|s| s == ".."))
        .ok_or(ReadError::Reject(400, "the request path is not valid"))?;

    let mut headers = Vec::new();
    loop {
        let line = begun(read_line(reader, &mut budget))?;
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            return Err(ReadError::Reject(400, "folded header lines are not accepted"));
        }
        let (name, value) = line.split_once(':').ok_or(ReadError::Reject(400, "a header line is malformed"))?;
        // This also refuses white space between the name and the colon.
        if !is_token(name) {
            return Err(ReadError::Reject(400, "a header name is not valid"));
        }
        let value = value.trim_matches([' ', '\t']);
        if value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(ReadError::Reject(400, "a header value contains control characters"));
        }
        if headers.len() >= 100 {
            return Err(ReadError::Reject(431, "too many request headers"));
        }
        headers.push((name.to_ascii_lowercase(), value.to_string()));
    }
    let header = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());

    let keep_alive = match header("connection").map(str::to_ascii_lowercase).as_deref() {
        Some("close") => false,
        Some("keep-alive") => true,
        _ => version == "HTTP/1.1",
    };

    // How long is the body? Exactly one answer is accepted.
    let length = only(&headers, "content-length", "more than one content-length header")?;
    let coding = only(&headers, "transfer-encoding", "more than one transfer-encoding header")?;
    if length.is_some() && coding.is_some() {
        return Err(ReadError::Reject(400, "content-length and transfer-encoding must not be combined"));
    }
    if coding.is_some() && version == "HTTP/1.0" {
        return Err(ReadError::Reject(400, "transfer-encoding is not part of HTTP/1.0"));
    }
    if coding.is_some_and(|c| !c.eq_ignore_ascii_case("chunked")) {
        return Err(ReadError::Reject(501, "only the chunked transfer coding is supported"));
    }
    let limit = match header("authorization") {
        Some(_) => limits.max_body_bytes,
        None => limits.max_body_bytes.min(limits.max_unauthenticated_body_bytes),
    };
    let length = match length {
        None => 0,
        Some(digits) if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) => {
            return Err(ReadError::Reject(400, "content-length is not a number"));
        }
        // All digits and still not a number: too many of them.
        Some(digits) => digits.parse::<usize>().ok().filter(|n| *n <= limit).ok_or(TOO_LARGE)?,
    };

    if (length > 0 || coding.is_some()) && header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }

    let mut body = Vec::new();
    let mut pace = Pace { start: Instant::now(), grace: limits.body_timeout, rate: limits.min_body_rate, received: 0 };
    if coding.is_some() {
        loop {
            reader.get_mut().deadline = pace.deadline();
            let mut size_budget = 1024;
            let size_line = begun(read_line(reader, &mut size_budget))?;
            // Hexadecimal digits, then perhaps an extension, which is ignored.
            let digits = size_line.split(';').next().unwrap_or("");
            if digits.is_empty() || digits.len() > 16 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ReadError::Reject(400, "a chunk size is malformed"));
            }
            let size = usize::from_str_radix(digits, 16).map_err(|_| TOO_LARGE)?;
            if body.len().checked_add(size).is_none_or(|total| total > limit) {
                return Err(TOO_LARGE);
            }
            if size == 0 {
                // Trailers, then the final empty line.
                let mut trailer_budget = 8 * 1024;
                while !begun(read_line(reader, &mut trailer_budget))?.is_empty() {}
                break;
            }
            read_exactly(reader, &mut body, size, &mut pace)?;
            let mut end = Vec::with_capacity(2);
            read_exactly(reader, &mut end, 2, &mut pace)?;
            if end != b"\r\n" {
                return Err(ReadError::Reject(400, "a chunk is not followed by CR LF"));
            }
        }
    } else {
        read_exactly(reader, &mut body, length, &mut pace)?;
    }

    let peer = match forwarded_for(&headers) {
        Some(address) if limits.trust_forwarded_for => Some(SocketAddr::new(address, 0)),
        _ => peer,
    };
    let request =
        Request { method: method.to_ascii_uppercase(), path, query: parse_pairs(raw_query), headers, body, peer };
    Ok((request, keep_alive))
}

/// Headers that every response carries unless the handler set its own.
const STANDARD_HEADERS: [(&str, &str); 6] = [
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("x-frame-options", "DENY"),
    ("cross-origin-opener-policy", "same-origin"),
    ("cross-origin-resource-policy", "same-origin"),
    // The interface records voice notes and takes pictures; it has no use
    // for the location.
    ("permissions-policy", "camera=(self), microphone=(self), geolocation=()"),
];

/// For everything that is not a page: if a browser is talked into showing
/// it as one, it may load and run nothing.
const INERT_CONTENT_POLICY: &str = "default-src 'none'; frame-ancestors 'none'";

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
    let sets = |name: &str| response.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
    for (name, value) in STANDARD_HEADERS {
        if !sets(name) {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    let is_page = response.headers.iter().any(|(n, v)| {
        n.eq_ignore_ascii_case("content-type") && v.trim_start().to_ascii_lowercase().starts_with("text/html")
    });
    if !is_page && !sets("content-security-policy") {
        head.push_str(&format!("content-security-policy: {INERT_CONTENT_POLICY}\r\n"));
    }
    head.push_str("\r\n");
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
fn linger(reader: &mut Reader, writer: &TcpStream) {
    let _ = writer.shutdown(std::net::Shutdown::Write);
    reader.get_mut().deadline = Instant::now() + Duration::from_secs(2);
    let mut sink = [0u8; 8192];
    let mut swallowed = 0;
    while swallowed < 1 << 20 {
        match reader.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => swallowed += n,
        }
    }
}

/// Who is connected. Shared by the accepting thread and every connection.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    connections: usize,
    /// Connections per address, or requests being handled per forwarded
    /// address when a proxy is trusted.
    per_peer: HashMap<IpAddr, usize>,
}

/// What a client address is counted under. An IPv6 host usually has a
/// whole /64 network to pick addresses from, so that is the unit there;
/// an IPv4 address written as IPv6 counts as the IPv4 address.
fn counted_as(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into()),
        },
    }
}

/// A place taken at the gate. It is given back when this is dropped, also
/// when the thread that holds it panics or is never started.
struct Slot {
    gate: Arc<Gate>,
    connection: bool,
    peer: Option<IpAddr>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.connection {
            state.connections = state.connections.saturating_sub(1);
        }
        if let Some(peer) = self.peer {
            match state.per_peer.get_mut(&peer) {
                Some(count) if *count > 1 => *count -= 1,
                _ => drop(state.per_peer.remove(&peer)),
            }
        }
    }
}

enum Admission {
    /// Served like any other.
    Open(Slot),
    /// Beyond the limit: served only for the health check.
    Reserved(Slot),
    Refused(&'static str),
}

impl Gate {
    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Counts `peer` in, unless it already has as many places as allowed.
    fn count_peer(state: &mut GateState, peer: IpAddr, limits: &Limits) -> bool {
        let most =
            if limits.loopback_exempt && peer.is_loopback() { usize::MAX } else { limits.max_connections_per_peer };
        let count = state.per_peer.entry(peer).or_insert(0);
        if *count >= most {
            if *count == 0 {
                state.per_peer.remove(&peer);
            }
            return false;
        }
        *count += 1;
        true
    }

    fn admit(self: &Arc<Self>, peer: Option<IpAddr>, limits: &Limits) -> Admission {
        let mut state = self.lock();
        if state.connections >= limits.max_connections.saturating_add(limits.reserved_connections) {
            return Admission::Refused("the server has no free connections");
        }
        // Behind a trusted proxy every connection comes from the proxy; the
        // clients are told apart once their request has been read.
        let counted = peer.filter(|_| !limits.trust_forwarded_for).map(counted_as);
        if let Some(peer) = counted {
            if !Gate::count_peer(&mut state, peer, limits) {
                return Admission::Refused("too many connections from this address");
            }
        }
        let reserved = state.connections >= limits.max_connections;
        state.connections += 1;
        let slot = Slot { gate: self.clone(), connection: true, peer: counted };
        if reserved {
            Admission::Reserved(slot)
        } else {
            Admission::Open(slot)
        }
    }

    /// A place for one request of a forwarded client.
    fn admit_request(self: &Arc<Self>, client: IpAddr, limits: &Limits) -> Option<Slot> {
        let client = counted_as(client);
        let mut state = self.lock();
        Gate::count_peer(&mut state, client, limits).then(|| Slot {
            gate: self.clone(),
            connection: false,
            peer: Some(client),
        })
    }
}

fn refusal(status: u16, message: &str) -> Response {
    Response::json(status, &finales_core::obj! { "detail" => message })
}

fn serve_connection(stream: TcpStream, handler: &dyn Handler, limits: &Limits, gate: &Arc<Gate>, reserved: bool) {
    let peer = stream.peer_addr().ok();
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_nodelay(true);
    let Ok(read_half) = stream.try_clone() else { return };
    // A connection beyond the limit gets little time to say what it wants.
    let head_timeout = if reserved { limits.head_timeout.min(Duration::from_secs(2)) } else { limits.head_timeout };
    let mut reader =
        BufReader::with_capacity(16 * 1024, Timed { stream: read_half, deadline: Instant::now() + head_timeout });
    let mut writer = stream;
    let mut first = true;
    loop {
        if !first {
            // Between requests the connection may idle for a while; once
            // the next request begins it has to arrive like the first.
            reader.get_mut().deadline = Instant::now() + limits.idle_timeout;
            match reader.fill_buf() {
                Ok(waiting) if !waiting.is_empty() => {}
                _ => return,
            }
            reader.get_mut().deadline = Instant::now() + head_timeout;
        }
        first = false;
        let (request, keep_alive) = match read_request(&mut reader, &mut writer, limits, peer) {
            Ok(parsed) => parsed,
            Err(ReadError::Closed | ReadError::Quiet) => return,
            Err(ReadError::Reject(status, message)) => {
                let _ = write_response(&mut writer, &refusal(status, message), false, false);
                linger(&mut reader, &writer);
                return;
            }
        };
        let head_only = request.method == "HEAD";
        if reserved && !(matches!(request.method.as_str(), "GET" | "HEAD") && request.path == HEALTH_PATH) {
            let busy = refusal(503, "the server has no free connections").header("retry-after", "5");
            let _ = write_response(&mut writer, &busy, false, head_only);
            linger(&mut reader, &writer);
            return;
        }
        // Behind a trusted proxy the limit per client is on its requests.
        let _place = match request.peer.map(|p| p.ip()).filter(|_| limits.trust_forwarded_for) {
            Some(client) => match gate.admit_request(client, limits) {
                Some(place) => Some(place),
                None => {
                    let busy = refusal(503, "too many requests from this address at once").header("retry-after", "5");
                    let _ = write_response(&mut writer, &busy, false, head_only);
                    linger(&mut reader, &writer);
                    return;
                }
            },
            None => None,
        };
        let response = catch_unwind(AssertUnwindSafe(|| handler.handle(request)))
            .unwrap_or_else(|_| refusal(500, "the server failed to handle this request"));
        let keep_alive = keep_alive && !reserved;
        if write_response(&mut writer, &response, keep_alive, head_only).is_err() || !keep_alive {
            return;
        }
    }
}

/// Tells a connection that is not served why. The answer is short and the
/// connection new, so writing it does not hold up the accepting thread.
fn turn_away(mut stream: TcpStream, message: &str) -> Option<TcpStream> {
    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
    let body = finales_core::obj! { "detail" => message }.to_compact();
    let answer = format!(
        "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         retry-after: 5\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(answer.as_bytes()).ok()?;
    stream.shutdown(std::net::Shutdown::Write).ok()?;
    Some(stream)
}

/// Starts the thread that sees refused connections out. Closing one at
/// once, with the client's request unread, would reset it, and the client
/// would see a broken connection instead of the 503. So each is read from
/// for a moment first, all of them in turn and none of them waited for.
/// What does not fit in the queue is closed without that courtesy.
fn doorkeeper() -> std::sync::mpsc::SyncSender<TcpStream> {
    use std::sync::mpsc::RecvTimeoutError;
    let (queue, refused) = std::sync::mpsc::sync_channel::<TcpStream>(256);
    let spawned = std::thread::Builder::new().name("finales-http-refuse".into()).spawn(move || {
        let mut leaving: Vec<(TcpStream, Instant)> = Vec::new();
        let mut sink = [0u8; 4096];
        loop {
            let arrived = if leaving.is_empty() {
                match refused.recv() {
                    Ok(stream) => Some(stream),
                    Err(_) => return,
                }
            } else {
                match refused.recv_timeout(Duration::from_millis(20)) {
                    Ok(stream) => Some(stream),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            if let Some(stream) = arrived {
                if leaving.len() < 256 && stream.set_nonblocking(true).is_ok() {
                    leaving.push((stream, Instant::now()));
                }
            }
            leaving.retain_mut(|(stream, since)| {
                if since.elapsed() > Duration::from_millis(300) {
                    return false;
                }
                for _ in 0..16 {
                    match stream.read(&mut sink) {
                        Ok(0) => return false,
                        Ok(_) => {}
                        Err(e) => return e.kind() == io::ErrorKind::WouldBlock,
                    }
                }
                true
            });
        }
    });
    if spawned.is_err() {
        eprintln!("finales: could not start the thread that closes refused connections");
    }
    queue
}

/// Accepts connections on `listener` until the process exits.
pub fn serve(listener: TcpListener, handler: Arc<dyn Handler>, limits: Limits) -> io::Result<()> {
    let gate = Arc::new(Gate::default());
    let refusals = doorkeeper();
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            // Out of file descriptors, most likely; do not spin on it.
            std::thread::sleep(Duration::from_millis(10));
            continue;
        };
        let (slot, reserved) = match gate.admit(stream.peer_addr().ok().map(|a| a.ip()), &limits) {
            Admission::Open(slot) => (slot, false),
            Admission::Reserved(slot) => (slot, true),
            Admission::Refused(why) => {
                if let Some(stream) = turn_away(stream, why) {
                    let _ = refusals.try_send(stream);
                }
                continue;
            }
        };
        let (handler, gate) = (handler.clone(), gate.clone());
        // The slot moves into the thread. It is released when the thread
        // ends, however it ends, and also if the thread cannot be started,
        // because then the closure is dropped unrun.
        let spawned =
            std::thread::Builder::new().name("finales-http".into()).stack_size(STACK_BYTES).spawn(move || {
                let _slot = slot;
                // Nothing in here is expected to panic, but a panic must not
                // go unnoticed or take more than this connection with it.
                if catch_unwind(AssertUnwindSafe(|| {
                    serve_connection(stream, handler.as_ref(), &limits, &gate, reserved)
                }))
                .is_err()
                {
                    eprintln!("finales: a connection was dropped after an internal error");
                }
            });
        if spawned.is_err() {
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
    fn a_body_buffer_grows_with_what_arrives_not_with_what_is_announced() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        client.write_all(b"only this").unwrap();
        drop(client);
        let mut reader = BufReader::new(Timed { stream: server, deadline: Instant::now() + Duration::from_secs(5) });
        let mut pace = Pace { start: Instant::now(), grace: Duration::from_secs(5), rate: 1, received: 0 };
        let mut body = Vec::new();
        // A gibibyte is announced; nine bytes come.
        assert!(matches!(read_exactly(&mut reader, &mut body, 1 << 30, &mut pace), Err(ReadError::Closed)));
        assert_eq!(body, b"only this");
        assert!(body.capacity() < 1 << 16, "{}", body.capacity());
        assert_eq!(pace.received, 9);
    }

    #[test]
    fn places_at_the_gate_are_given_back_however_a_connection_ends() {
        let gate = Arc::new(Gate::default());
        let limits =
            Limits { max_connections: 2, reserved_connections: 1, max_connections_per_peer: 2, ..Limits::default() };
        let (a, b): (IpAddr, IpAddr) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        let Admission::Open(first) = gate.admit(Some(a), &limits) else { panic!("room for one") };
        let Admission::Open(second) = gate.admit(Some(a), &limits) else { panic!("room for two") };
        assert!(matches!(gate.admit(Some(a), &limits), Admission::Refused(_)), "the address has its share");
        let Admission::Reserved(third) = gate.admit(Some(b), &limits) else { panic!("the reserve") };
        assert!(matches!(gate.admit(Some(b), &limits), Admission::Refused(_)), "full");
        // A thread that panics while holding a place gives it back.
        let holder = std::thread::spawn(move || {
            let _held = first;
            panic!("the connection thread dies");
        });
        assert!(holder.join().is_err());
        // So does a closure that is dropped without ever running, which is
        // what happens when a thread cannot be started.
        let never_run = move || drop(second);
        drop(never_run);
        drop(third);
        {
            let state = gate.lock();
            assert_eq!(state.connections, 0);
            assert!(state.per_peer.is_empty());
        }
        // Addresses of one IPv6 network share their places, and an IPv4
        // address is the same client however it is written.
        let v6 = |text: &str| -> Option<IpAddr> { Some(text.parse().unwrap()) };
        let _one = gate.admit(v6("2001:db8:1:2::1"), &limits);
        let _two = gate.admit(v6("2001:db8:1:2:ffff::2"), &limits);
        assert!(matches!(gate.admit(v6("2001:db8:1:2:3:4:5:6"), &limits), Admission::Refused(_)));
        assert!(!matches!(gate.admit(v6("2001:db8:1:3::1"), &limits), Admission::Refused(_)));
        assert_eq!(counted_as("::ffff:192.0.2.1".parse().unwrap()), a);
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
