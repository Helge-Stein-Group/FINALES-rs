//! A small HTTP client for the FINALES API.
//!
//! Signs in with a username and password, keeps the bearer token until it
//! is refused, and exchanges JSON. Plain HTTP only: the standard library
//! has no TLS, so a tenant that must cross an untrusted network should
//! connect through a local TLS-terminating proxy or tunnel.

use finales_core::{obj, Json};
use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum ClientError {
    /// The server could not be reached.
    Connect(String),
    /// The server answered with an error status.
    Http { status: u16, detail: String },
    /// The answer could not be understood.
    Protocol(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Connect(message) => write!(f, "cannot reach the server: {message}"),
            ClientError::Http { status, detail } => write!(f, "the server answered {status}: {detail}"),
            ClientError::Protocol(message) => write!(f, "unexpected answer from the server: {message}"),
        }
    }
}

impl std::error::Error for ClientError {}

pub struct Client {
    host: String,
    port: u16,
    base_path: String,
    username: String,
    password: String,
    token: Mutex<Option<String>>,
    pub timeout: Duration,
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn query_string(pairs: &[(&str, &str)]) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let joined: Vec<String> = pairs.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect();
    format!("?{}", joined.join("&"))
}

struct RawResponse {
    status: u16,
    body: Vec<u8>,
}

impl Client {
    /// `url` is the server address, e.g. `http://localhost:13371`.
    pub fn new(url: &str, username: &str, password: &str) -> Result<Client, ClientError> {
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| ClientError::Connect(format!("{url}: only http:// addresses are supported")))?;
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => {
                (host, port.parse().map_err(|_| ClientError::Connect(format!("{url}: the port is not a number")))?)
            }
            None => (authority, 80),
        };
        if host.is_empty() {
            return Err(ClientError::Connect(format!("{url}: the host is missing")));
        }
        Ok(Client {
            host: host.to_string(),
            port,
            base_path: format!("/{}", path.trim_matches('/')).trim_end_matches('/').to_string(),
            username: username.to_string(),
            password: password.to_string(),
            token: Mutex::new(None),
            timeout: Duration::from_secs(30),
        })
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    fn exchange(
        &self,
        method: &str,
        target: &str,
        content_type: &str,
        body: &[u8],
        token: Option<&str>,
    ) -> Result<RawResponse, ClientError> {
        self.exchange_with(method, target, content_type, body, token, "")
    }

    /// As [`Client::exchange`], with further header lines (each ending in
    /// `\r\n`).
    fn exchange_with(
        &self,
        method: &str,
        target: &str,
        content_type: &str,
        body: &[u8],
        token: Option<&str>,
        extra: &str,
    ) -> Result<RawResponse, ClientError> {
        let connect_error = |e: std::io::Error| ClientError::Connect(format!("{}:{}: {e}", self.host, self.port));
        let address = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(connect_error)?
            .next()
            .ok_or_else(|| ClientError::Connect(format!("{} does not resolve to an address", self.host)))?;
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(10)).map_err(connect_error)?;
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));

        let mut head = format!(
            "{method} {}{target} HTTP/1.1\r\nhost: {}:{}\r\naccept: application/json\r\nconnection: close\r\ncontent-length: {}\r\n",
            self.base_path,
            self.host,
            self.port,
            body.len()
        );
        if !body.is_empty() {
            head.push_str(&format!("content-type: {content_type}\r\n"));
        }
        if let Some(token) = token {
            head.push_str(&format!("authorization: Bearer {token}\r\n"));
        }
        head.push_str(extra);
        head.push_str("\r\n");
        let _ = stream.set_nodelay(true);
        stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body)).map_err(connect_error)?;

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|e| ClientError::Protocol(format!("the connection broke: {e}")))?;
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| ClientError::Protocol("the response has no header section".into()))?;
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| ClientError::Protocol("the status line is malformed".into()))?;
        let chunked = lines.any(|line| {
            let lower = line.to_ascii_lowercase();
            lower.starts_with("transfer-encoding:") && lower.contains("chunked")
        });
        let payload = &raw[split + 4..];
        let body = if chunked { dechunk(payload)? } else { payload.to_vec() };
        Ok(RawResponse { status, body })
    }

    fn sign_in(&self) -> Result<String, ClientError> {
        let form =
            format!("grant_type=password&username={}&password={}", encode(&self.username), encode(&self.password));
        let response = self.exchange(
            "POST",
            "/user_management/authenticate",
            "application/x-www-form-urlencoded",
            form.as_bytes(),
            None,
        )?;
        let value = decode(&response)?;
        let token = value
            .str_at("access_token")
            .ok_or_else(|| ClientError::Protocol("the sign-in answer carries no access_token".into()))?
            .to_string();
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) = Some(token.clone());
        Ok(token)
    }

    /// One signed-in exchange; signs in again once if the token is refused.
    fn authorized(
        &self,
        method: &str,
        target: &str,
        content_type: &str,
        payload: &[u8],
    ) -> Result<RawResponse, ClientError> {
        self.authorized_with(method, target, content_type, payload, "")
    }

    fn authorized_with(
        &self,
        method: &str,
        target: &str,
        content_type: &str,
        payload: &[u8],
        extra: &str,
    ) -> Result<RawResponse, ClientError> {
        let cached = self.token.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let token = match cached {
            Some(token) => token,
            None => self.sign_in()?,
        };
        let response = self.exchange_with(method, target, content_type, payload, Some(&token), extra)?;
        if response.status == 401 {
            // The token expired (or the server restarted): sign in again once.
            let fresh = self.sign_in()?;
            return self.exchange_with(method, target, content_type, payload, Some(&fresh), extra);
        }
        Ok(response)
    }

    /// Waits until one of the tables in `topics` changed on the server
    /// after `since` (a number from an earlier call; 0 at first), or for
    /// `wait`. Returns the number to pass next time. This is how a tenant
    /// learns of a request the moment it is posted. FINALES2 servers do
    /// not have it and answer 404.
    pub fn changes(&self, since: u64, wait: Duration, topics: &str) -> Result<u64, ClientError> {
        let (since, wait) = (since.to_string(), wait.as_secs().min(20).to_string());
        let answer = self.get("/api/v1/changes", &[("since", &since), ("wait", &wait), ("topics", topics)])?;
        answer
            .get("seq")
            .and_then(Json::as_i64)
            .map(|n| n as u64)
            .ok_or_else(|| ClientError::Protocol("the answer carries no seq".into()))
    }

    /// Waits for the result of `request` without asking in a loop: the
    /// server says when results change. `None` if there is none after
    /// `timeout`.
    pub fn wait_for_result(&self, request: &str, timeout: Duration) -> Result<Option<Json>, ClientError> {
        let deadline = std::time::Instant::now() + timeout;
        let mut seen = self.changes(0, Duration::ZERO, "results")?;
        loop {
            let found = self.get(&format!("/results_requested/{request}"), &[])?;
            if !found.is_null() {
                return Ok(Some(found));
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            // Whole seconds on the wire; round up so as not to spin.
            seen = self.changes(seen, left.min(Duration::from_secs(20)) + Duration::from_millis(999), "results")?;
        }
    }

    /// Uploads the file at `path` in parts and attaches it to
    /// `target` (`("request", id)`, `("instance", key)`, … or `("none",
    /// "")`). Files of any size the server takes; a broken connection is
    /// picked up where it broke. Returns the attachment.
    pub fn upload_file(
        &self,
        path: &std::path::Path,
        content_type: &str,
        target: (&str, &str),
    ) -> Result<Json, ClientError> {
        use finales_core::crypto::{hex_encode, Sha256};
        use std::io::{Seek, SeekFrom};
        let local = |e: std::io::Error| ClientError::Protocol(format!("{}: {e}", path.display()));
        let mut file = std::fs::File::open(path).map_err(local)?;
        let size = file.metadata().map_err(local)?.len();
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
        let begun = self.post(
            "/api/v1/uploads",
            &obj! { "filename" => name, "content_type" => content_type, "size" => size, "target_kind" => target.0, "target_id" => target.1 },
        )?;
        let id = begun
            .str_at("id")
            .ok_or_else(|| ClientError::Protocol("the server did not name the upload".into()))?
            .to_string();
        let chunk_bytes = begun.get("chunk_bytes").and_then(Json::as_i64).unwrap_or(8 << 20).max(1) as usize;
        let place = format!("/api/v1/uploads/{id}");

        let mut hasher = Sha256::new();
        let mut offset = 0u64;
        let mut buffer = vec![0u8; chunk_bytes];
        let mut failures = 0;
        while offset < size {
            let wanted = chunk_bytes.min((size - offset) as usize);
            file.seek(SeekFrom::Start(offset)).and_then(|_| file.read_exact(&mut buffer[..wanted])).map_err(local)?;
            let sent = self
                .authorized("PUT", &format!("{place}?offset={offset}"), "application/octet-stream", &buffer[..wanted])
                .and_then(|response| decode(&response));
            match sent {
                Ok(_) => {
                    hasher.update(&buffer[..wanted]);
                    offset += wanted as u64;
                    failures = 0;
                }
                // The connection broke, or the server has a different
                // idea of how far we are: ask, and go on from there.
                Err(error) => {
                    failures += 1;
                    if failures > 5 || matches!(error, ClientError::Http { status, .. } if status != 409) {
                        return Err(error);
                    }
                    std::thread::sleep(Duration::from_millis(200 * failures));
                    let at = self.get(&place, &[])?.get("offset").and_then(Json::as_i64).unwrap_or(0) as u64;
                    if at != offset {
                        // Hash again what the server has.
                        hasher = Sha256::new();
                        let mut done = 0u64;
                        file.seek(SeekFrom::Start(0)).map_err(local)?;
                        while done < at {
                            let n = chunk_bytes.min((at - done) as usize);
                            file.read_exact(&mut buffer[..n]).map_err(local)?;
                            hasher.update(&buffer[..n]);
                            done += n as u64;
                        }
                        offset = at;
                    }
                }
            }
        }
        self.post(&format!("{place}/finish"), &obj! { "sha256" => hex_encode(&hasher.finish()) })
    }

    /// `length` bytes of an attachment from `start`: a slice of a large
    /// file without fetching the rest.
    pub fn download_range(&self, attachment: &str, start: u64, length: u64) -> Result<Vec<u8>, ClientError> {
        let range = format!("range: bytes={start}-{}\r\n", start + length.max(1) - 1);
        let response = self.authorized_with(
            "GET",
            &format!("/api/v1/attachments/{attachment}/content"),
            "application/json",
            &[],
            &range,
        )?;
        if (200..300).contains(&response.status) {
            Ok(response.body)
        } else {
            decode(&response).map(|_| Vec::new())
        }
    }

    /// Fetches an attachment of any size into the file `to`, in parts,
    /// and checks it against the SHA-256 the server keeps. Returns its
    /// size.
    pub fn download_file(&self, attachment: &str, to: &std::path::Path) -> Result<u64, ClientError> {
        use finales_core::crypto::{hex_encode, Sha256};
        let local = |e: std::io::Error| ClientError::Protocol(format!("{}: {e}", to.display()));
        let about = self.get(&format!("/api/v1/attachments/{attachment}"), &[])?;
        let size = about.get("size").and_then(Json::as_i64).unwrap_or(0) as u64;
        let mut file = std::fs::File::create(to).map_err(local)?;
        let mut hasher = Sha256::new();
        let mut offset = 0u64;
        while offset < size {
            let part = self.download_range(attachment, offset, (8u64 << 20).min(size - offset))?;
            if part.is_empty() {
                return Err(ClientError::Protocol("the server sent an empty part".into()));
            }
            file.write_all(&part).map_err(local)?;
            hasher.update(&part);
            offset += part.len() as u64;
        }
        let digest = hex_encode(&hasher.finish());
        if about.str_at("sha256").is_some_and(|expected| expected != digest) {
            return Err(ClientError::Protocol(format!("{} arrived damaged; fetch it again", to.display())));
        }
        Ok(size)
    }

    fn send(&self, method: &str, target: &str, body: Option<&Json>) -> Result<Json, ClientError> {
        let payload = body.map(|b| b.to_compact().into_bytes()).unwrap_or_default();
        decode(&self.authorized(method, target, "application/json", &payload)?)
    }

    /// Sends a file as the body of a POST, for example a photo to
    /// `/api/v1/attachments` of a finales-rs server.
    pub fn upload(
        &self,
        path: &str,
        query: &[(&str, &str)],
        content_type: &str,
        bytes: &[u8],
    ) -> Result<Json, ClientError> {
        decode(&self.authorized("POST", &format!("{path}{}", query_string(query)), content_type, bytes)?)
    }

    /// Sends bytes as the body of a PUT, for example one part of an
    /// upload to `/api/v1/uploads/{id}`.
    pub fn put_bytes(&self, path: &str, query: &[(&str, &str)], bytes: &[u8]) -> Result<Json, ClientError> {
        decode(&self.authorized("PUT", &format!("{path}{}", query_string(query)), "application/octet-stream", bytes)?)
    }

    /// Fetches something that is not JSON, such as an attachment or an
    /// export, as bytes.
    pub fn download(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<u8>, ClientError> {
        let response = self.authorized("GET", &format!("{path}{}", query_string(query)), "application/json", &[])?;
        if (200..300).contains(&response.status) {
            Ok(response.body)
        } else {
            decode(&response).map(|_| Vec::new())
        }
    }

    pub fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Json, ClientError> {
        self.send("GET", &format!("{path}{}", query_string(query)), None)
    }

    pub fn post(&self, path: &str, body: &Json) -> Result<Json, ClientError> {
        self.send("POST", path, Some(body))
    }

    /// A POST whose arguments travel in the query string, as FINALES2's
    /// status endpoints expect.
    pub fn post_query(&self, path: &str, query: &[(&str, &str)]) -> Result<Json, ClientError> {
        self.send("POST", &format!("{path}{}", query_string(query)), None)
    }

    pub fn put(&self, path: &str, body: &Json) -> Result<Json, ClientError> {
        self.send("PUT", path, Some(body))
    }

    pub fn patch(&self, path: &str, body: &Json) -> Result<Json, ClientError> {
        self.send("PATCH", path, Some(body))
    }
}

fn dechunk(mut data: &[u8]) -> Result<Vec<u8>, ClientError> {
    let malformed = || ClientError::Protocol("the chunked response is malformed".into());
    let mut out = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n").ok_or_else(malformed)?;
        let size_text = String::from_utf8_lossy(&data[..line_end]);
        let size =
            usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16).map_err(|_| malformed())?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 {
            return Err(malformed());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn decode(response: &RawResponse) -> Result<Json, ClientError> {
    let value = if response.body.is_empty() { Ok(Json::Null) } else { Json::parse_bytes(&response.body) };
    if (200..300).contains(&response.status) {
        return value.map_err(|e| ClientError::Protocol(e.to_string()));
    }
    let detail = match value {
        Ok(body) => match body.get("detail") {
            Some(Json::Str(text)) => text.clone(),
            Some(other) => other.to_compact(),
            None => body.to_compact(),
        },
        Err(_) => String::from_utf8_lossy(&response.body).chars().take(300).collect(),
    };
    Err(ClientError::Http { status: response.status, detail })
}

/// The body of a FINALES request.
pub fn request_body(quantity: &str, methods: &[&str], parameters: &Json, tenant_uuid: &str) -> Json {
    let per_method: Json = Json::Obj(methods.iter().map(|m| (m.to_string(), parameters.clone())).collect());
    obj! { "quantity" => quantity, "methods" => methods.to_vec(), "parameters" => per_method, "tenant_uuid" => tenant_uuid }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let client = Client::new("http://lab.example:13371/finales/", "u", "p").unwrap();
        assert_eq!((client.host.as_str(), client.port, client.base_path.as_str()), ("lab.example", 13371, "/finales"));
        let client = Client::new("http://localhost", "u", "p").unwrap();
        assert_eq!((client.port, client.base_path.as_str()), (80, ""));
        assert!(Client::new("https://secure.example", "u", "p").is_err());
        assert!(Client::new("http://:80", "u", "p").is_err());
        assert!(Client::new("http://h:port", "u", "p").is_err());
    }

    #[test]
    fn encoding_and_chunks() {
        assert_eq!(query_string(&[("quantity", "a b"), ("m", "x&y=é")]), "?quantity=a%20b&m=x%26y%3D%C3%A9");
        assert_eq!(query_string(&[]), "");
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
        assert!(dechunk(b"zz\r\n").is_err());
        let failure = RawResponse { status: 400, body: br#"{"detail":"No records for this quantity: x"}"#.to_vec() };
        assert_eq!(
            decode(&failure),
            Err(ClientError::Http { status: 400, detail: "No records for this quantity: x".into() })
        );
    }

    #[test]
    fn an_unreachable_server_is_reported_as_such() {
        // Port 1 on localhost is not listening.
        let client = Client::new("http://127.0.0.1:1", "u", "p").unwrap();
        assert!(matches!(client.get("/capabilities/", &[]), Err(ClientError::Connect(_))));
    }
}
