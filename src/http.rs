use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::io::{self, BufRead, BufReader, Read};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpLimits {
    pub max_request_line_bytes: usize,
    pub max_header_count: usize,
    pub max_header_bytes: usize,
    pub max_body_bytes: usize,
}

impl Default for HttpLimits {
    fn default() -> Self {
        Self {
            max_request_line_bytes: 8 * 1024,
            max_header_count: 100,
            max_header_bytes: 32 * 1024,
            max_body_bytes: 10 * 1024 * 1024,
        }
    }
}

#[derive(Debug)]
pub enum HttpParseError {
    BadRequest(String),
    UriTooLong,
    HeadersTooLarge,
    PayloadTooLarge,
    Io(io::Error),
}

impl HttpParseError {
    pub fn to_response(&self) -> Option<Response> {
        match self {
            HttpParseError::BadRequest(msg) => {
                Some(Response::new(400, "Bad Request", msg.as_bytes().to_vec()))
            }
            HttpParseError::UriTooLong => Some(Response::new(
                414,
                "URI Too Long",
                b"request line exceeds limit".to_vec(),
            )),
            HttpParseError::HeadersTooLarge => Some(Response::new(
                431,
                "Request Header Fields Too Large",
                b"headers exceed limit".to_vec(),
            )),
            HttpParseError::PayloadTooLarge => Some(Response::new(
                413,
                "Payload Too Large",
                b"request body exceeds limit".to_vec(),
            )),
            HttpParseError::Io(_) => None,
        }
    }
}

impl fmt::Display for HttpParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpParseError::BadRequest(msg) => write!(f, "bad request: {msg}"),
            HttpParseError::UriTooLong => write!(f, "request line too long"),
            HttpParseError::HeadersTooLarge => write!(f, "request headers too large"),
            HttpParseError::PayloadTooLarge => write!(f, "request payload too large"),
            HttpParseError::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl From<io::Error> for HttpParseError {
    fn from(err: io::Error) -> Self {
        HttpParseError::Io(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
    Head,
    Other(String),
}

impl Method {
    pub fn parse(s: &str) -> Self {
        match s {
            "GET" => Method::Get,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "DELETE" => Method::Delete,
            "HEAD" => Method::Head,
            other => Method::Other(other.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub version: String,
    pub headers: HashMap<String, String>,
    pub params: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }

    pub fn wants_keep_alive(&self) -> bool {
        if let Some(conn) = self.header("connection") {
            let mut has_keep_alive = false;
            for token in conn.split(',').map(str::trim) {
                if token.eq_ignore_ascii_case("close") {
                    return false;
                }
                if token.eq_ignore_ascii_case("keep-alive") {
                    has_keep_alive = true;
                }
            }
            if has_keep_alive {
                return true;
            }
        }
        self.version != "HTTP/1.0"
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub chunked: bool,
}

impl Response {
    pub fn new(status: u16, reason: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            reason: reason.to_string(),
            headers: vec![(
                "Content-Type".to_string(),
                "text/plain; charset=utf-8".to_string(),
            )],
            body: body.into(),
            chunked: false,
        }
    }

    pub fn set_header(&mut self, name: &str, value: &str) {
        if let Some((_, existing)) = self
            .headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            *existing = value.to_string();
        } else {
            self.headers.push((name.to_string(), value.to_string()));
        }
    }

    pub fn to_bytes(&self, keep_alive: bool) -> Vec<u8> {
        self.to_bytes_for_method(keep_alive, false)
    }

    pub fn to_bytes_for_method(&self, keep_alive: bool, suppress_body: bool) -> Vec<u8> {
        let mut head = format!("HTTP/1.1 {} {}\r\n", self.status, self.reason);
        for (k, v) in &self.headers {
            if k.eq_ignore_ascii_case("content-length")
                || k.eq_ignore_ascii_case("transfer-encoding")
                || k.eq_ignore_ascii_case("connection")
            {
                continue;
            }
            let _ = write!(head, "{k}: {v}\r\n");
        }
        let conn_val = if keep_alive { "keep-alive" } else { "close" };
        let _ = write!(head, "Connection: {conn_val}\r\n");

        let mut out = Vec::new();
        if self.chunked && !suppress_body {
            head.push_str("Transfer-Encoding: chunked\r\n\r\n");
            out.extend_from_slice(head.as_bytes());
            if !self.body.is_empty() {
                for chunk in self.body.chunks(64) {
                    let marker = format!("{:x}\r\n", chunk.len());
                    out.extend_from_slice(marker.as_bytes());
                    out.extend_from_slice(chunk);
                    out.extend_from_slice(b"\r\n");
                }
            }
            out.extend_from_slice(b"0\r\n\r\n");
        } else {
            let _ = write!(head, "Content-Length: {}\r\n\r\n", self.body.len());
            out.extend_from_slice(head.as_bytes());
            if !suppress_body {
                out.extend_from_slice(&self.body);
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeSpec {
    Slice(usize, usize),
    Unsatisfiable,
}

pub fn parse_range_header(header: &str, total_len: usize) -> Option<RangeSpec> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return Some(RangeSpec::Unsatisfiable);
    }
    let (start_str, end_str) = spec.split_once('-')?;
    let start_str = start_str.trim();
    let end_str = end_str.trim();
    if total_len == 0 {
        return Some(RangeSpec::Unsatisfiable);
    }
    if start_str.is_empty() {
        if end_str.is_empty() {
            return None;
        }
        let suffix: usize = end_str.parse().ok()?;
        if suffix == 0 {
            return Some(RangeSpec::Unsatisfiable);
        }
        let start = total_len.saturating_sub(suffix);
        return Some(RangeSpec::Slice(start, total_len - 1));
    }
    let start: usize = start_str.parse().ok()?;
    if start >= total_len {
        return Some(RangeSpec::Unsatisfiable);
    }
    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        let parsed_end: usize = end_str.parse().ok()?;
        if parsed_end < start {
            return Some(RangeSpec::Unsatisfiable);
        }
        parsed_end.min(total_len - 1)
    };
    Some(RangeSpec::Slice(start, end))
}

enum LineRead {
    Eof,
    Line(String),
    TooLong,
}

fn read_line_bounded<R: Read>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
) -> Result<LineRead, HttpParseError> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(LineRead::Eof);
            }
            let s = String::from_utf8(buf)
                .map_err(|_| HttpParseError::BadRequest("non-UTF-8 HTTP line".to_string()))?;
            return Ok(LineRead::Line(s));
        }

        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                reader.consume(take);
                return Ok(LineRead::TooLong);
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            let s = String::from_utf8(buf)
                .map_err(|_| HttpParseError::BadRequest("non-UTF-8 HTTP line".to_string()))?;
            return Ok(LineRead::Line(s));
        }

        let avail_len = available.len();
        if buf.len() + avail_len > max_bytes {
            reader.consume(avail_len);
            return Ok(LineRead::TooLong);
        }
        buf.extend_from_slice(available);
        reader.consume(avail_len);
    }
}

pub fn read_request<R: Read>(reader: &mut BufReader<R>) -> io::Result<Option<Request>> {
    match read_request_strict(reader, &HttpLimits::default()) {
        Ok(req) => Ok(req),
        Err(HttpParseError::Io(e)) => Err(e),
        Err(other) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            other.to_string(),
        )),
    }
}

pub fn read_request_strict<R: Read>(
    reader: &mut BufReader<R>,
    limits: &HttpLimits,
) -> Result<Option<Request>, HttpParseError> {
    let request_line = match read_line_bounded(reader, limits.max_request_line_bytes)? {
        LineRead::Eof => return Ok(None),
        LineRead::TooLong => return Err(HttpParseError::UriTooLong),
        LineRead::Line(line) => line,
    };

    let trimmed = request_line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Ok(None);
    }

    let parts: Vec<&str> = trimmed.split(' ').collect();
    if parts.len() != 3 {
        return Err(HttpParseError::BadRequest(
            "malformed HTTP request line".to_string(),
        ));
    }
    let method_str = parts[0];
    let target = parts[1];
    let version = parts[2];

    if method_str.is_empty() || !method_str.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(HttpParseError::BadRequest(
            "invalid HTTP method".to_string(),
        ));
    }
    if target.is_empty() || (!target.starts_with('/') && target != "*") {
        return Err(HttpParseError::BadRequest(
            "invalid request target".to_string(),
        ));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HttpParseError::BadRequest(
            "unsupported HTTP version".to_string(),
        ));
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut headers: HashMap<String, String> = HashMap::new();
    let mut header_line_count = 0usize;
    let mut total_header_bytes = 0usize;
    let mut terminated = false;

    loop {
        let remaining = limits.max_header_bytes.saturating_sub(total_header_bytes);
        let line = match read_line_bounded(reader, remaining.max(2))? {
            LineRead::Eof => break,
            LineRead::TooLong => return Err(HttpParseError::HeadersTooLarge),
            LineRead::Line(l) => l,
        };
        total_header_bytes += line.len();
        if total_header_bytes > limits.max_header_bytes {
            return Err(HttpParseError::HeadersTooLarge);
        }
        if !line.ends_with('\n') {
            break;
        }
        let clean = line.trim_end_matches(['\r', '\n']);
        if clean.is_empty() {
            terminated = true;
            break;
        }
        if header_line_count >= limits.max_header_count {
            return Err(HttpParseError::HeadersTooLarge);
        }
        header_line_count += 1;
        let Some((k, v)) = clean.split_once(':') else {
            return Err(HttpParseError::BadRequest(
                "malformed header line".to_string(),
            ));
        };
        if k.is_empty() || k.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(HttpParseError::BadRequest(
                "invalid header name".to_string(),
            ));
        }
        let key = k.to_ascii_lowercase();
        let val = v.trim();
        if let Some(existing) = headers.get_mut(&key) {
            if matches!(
                key.as_str(),
                "content-length" | "host" | "transfer-encoding"
            ) {
                return Err(HttpParseError::BadRequest(format!(
                    "duplicate {key} header"
                )));
            }
            existing.push_str(", ");
            existing.push_str(val);
        } else {
            headers.insert(key, val.to_string());
        }
    }

    if !terminated {
        return Err(HttpParseError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unexpected EOF before end of headers",
        )));
    }

    if version == "HTTP/1.1" && !headers.contains_key("host") {
        return Err(HttpParseError::BadRequest(
            "missing required Host header".to_string(),
        ));
    }

    let has_te = headers.contains_key("transfer-encoding");
    let has_cl = headers.contains_key("content-length");
    if has_te && has_cl {
        return Err(HttpParseError::BadRequest(
            "conflicting Transfer-Encoding and Content-Length headers".to_string(),
        ));
    }

    let body = if let Some(te) = headers.get("transfer-encoding") {
        if !te.trim().eq_ignore_ascii_case("chunked") {
            return Err(HttpParseError::BadRequest(
                "unsupported Transfer-Encoding".to_string(),
            ));
        }
        read_chunked_body_bounded(reader, limits.max_body_bytes)?
    } else if let Some(cl_raw) = headers.get("content-length") {
        if cl_raw.is_empty() || !cl_raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HttpParseError::BadRequest(
                "invalid Content-Length".to_string(),
            ));
        }
        let len = cl_raw
            .parse::<usize>()
            .map_err(|_| HttpParseError::BadRequest("invalid Content-Length".to_string()))?;
        if len > limits.max_body_bytes {
            return Err(HttpParseError::PayloadTooLarge);
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        buf
    } else {
        Vec::new()
    };

    Ok(Some(Request {
        method: Method::parse(method_str),
        path,
        query,
        version: version.to_string(),
        headers,
        params: HashMap::new(),
        body,
    }))
}

fn read_chunked_body_bounded<R: Read>(
    reader: &mut BufReader<R>,
    max_body_bytes: usize,
) -> Result<Vec<u8>, HttpParseError> {
    let mut out = Vec::new();
    loop {
        let size_line = match read_line_bounded(reader, 1024)? {
            LineRead::Eof => {
                return Err(HttpParseError::BadRequest(
                    "unexpected EOF in chunked body".to_string(),
                ));
            }
            LineRead::TooLong => {
                return Err(HttpParseError::BadRequest(
                    "chunk size line too long".to_string(),
                ));
            }
            LineRead::Line(l) => l,
        };
        if !size_line.ends_with('\n') {
            return Err(HttpParseError::BadRequest(
                "unterminated chunk size line".to_string(),
            ));
        }
        let hex_part = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(HttpParseError::BadRequest("invalid chunk size".to_string()));
        }
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| HttpParseError::BadRequest("invalid chunk size".to_string()))?;
        if chunk_len == 0 {
            let mut ended = false;
            for _ in 0..32 {
                match read_line_bounded(reader, 1024)? {
                    LineRead::Eof => break,
                    LineRead::TooLong => return Err(HttpParseError::HeadersTooLarge),
                    LineRead::Line(trailer) => {
                        if !trailer.ends_with('\n') {
                            break;
                        }
                        if trailer.trim_end_matches(['\r', '\n']).is_empty() {
                            ended = true;
                            break;
                        }
                    }
                }
            }
            if !ended {
                return Err(HttpParseError::BadRequest(
                    "unterminated final chunk".to_string(),
                ));
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > max_body_bytes {
            return Err(HttpParseError::PayloadTooLarge);
        }
        let mut chunk = vec![0u8; chunk_len];
        reader
            .read_exact(&mut chunk)
            .map_err(|_| HttpParseError::BadRequest("truncated chunk payload".to_string()))?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|_| HttpParseError::BadRequest("missing chunk terminator".to_string()))?;
        if crlf != *b"\r\n" {
            return Err(HttpParseError::BadRequest(
                "invalid chunk CRLF terminator".to_string(),
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        parse_range_header, read_request_strict, HttpLimits, HttpParseError, Method, RangeSpec,
        Response,
    };
    use std::io::BufReader;

    fn parse_raw(raw: &[u8], limits: HttpLimits) -> Result<Option<super::Request>, HttpParseError> {
        let mut reader = BufReader::new(raw);
        read_request_strict(&mut reader, &limits)
    }

    #[test]
    fn parses_valid_request_and_connection_keep_alive_tokens() {
        let raw = b"GET /items?sort=asc HTTP/1.1\r\nHost: example.com\r\nConnection: keep-alive, close\r\n\r\n";
        let req = parse_raw(raw, HttpLimits::default()).unwrap().unwrap();
        assert_eq!(req.method, Method::Get);
        assert_eq!(req.path, "/items");
        assert_eq!(req.query, "sort=asc");
        assert!(!req.wants_keep_alive());

        let http10 = b"GET / HTTP/1.0\r\n\r\n";
        let req10 = parse_raw(http10, HttpLimits::default()).unwrap().unwrap();
        assert!(!req10.wants_keep_alive());
    }

    #[test]
    fn rejects_malformed_request_lines_headers_and_smuggling() {
        let cases: &[&[u8]] = &[
            b"GET /\r\nHost: a\r\n\r\n",
            b"GET / HTTP/2.0\r\nHost: a\r\n\r\n",
            b"GET / HTTP/1.1\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: a\r\nBadHeaderNoColon\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: a\r\n: empty-name\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: nope\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        ];
        for raw in cases {
            assert!(
                matches!(
                    parse_raw(raw, HttpLimits::default()),
                    Err(HttpParseError::BadRequest(_))
                ),
                "expected BadRequest for {:?}",
                String::from_utf8_lossy(raw)
            );
        }
    }

    #[test]
    fn enforces_request_line_header_and_body_limits() {
        let tiny = HttpLimits {
            max_request_line_bytes: 24,
            max_header_count: 2,
            max_header_bytes: 40,
            max_body_bytes: 8,
        };
        assert!(matches!(
            parse_raw(
                b"GET /very-long-request-path HTTP/1.1\r\nHost: a\r\n\r\n",
                tiny
            ),
            Err(HttpParseError::UriTooLong)
        ));
        assert!(matches!(
            parse_raw(
                b"GET / HTTP/1.1\r\nHost: a\r\nX-A: 1\r\nX-B: 2\r\n\r\n",
                tiny
            ),
            Err(HttpParseError::HeadersTooLarge)
        ));
        assert!(matches!(
            parse_raw(
                b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 9\r\n\r\n123456789",
                tiny
            ),
            Err(HttpParseError::PayloadTooLarge)
        ));
        assert!(matches!(
            parse_raw(
                b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n9\r\n123456789\r\n0\r\n\r\n",
                tiny
            ),
            Err(HttpParseError::PayloadTooLarge)
        ));
    }

    #[test]
    fn rejects_malformed_and_truncated_chunked_bodies() {
        let bad_hex = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\nZZ\r\n";
        assert!(matches!(
            parse_raw(bad_hex, HttpLimits::default()),
            Err(HttpParseError::BadRequest(_))
        ));

        let bad_crlf =
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabcXX0\r\n\r\n";
        assert!(matches!(
            parse_raw(bad_crlf, HttpLimits::default()),
            Err(HttpParseError::BadRequest(_))
        ));

        let truncated = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhi";
        assert!(matches!(
            parse_raw(truncated, HttpLimits::default()),
            Err(HttpParseError::BadRequest(_))
        ));

        let missing_end = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n";
        assert!(matches!(
            parse_raw(missing_end, HttpLimits::default()),
            Err(HttpParseError::BadRequest(_))
        ));
    }

    #[test]
    fn parses_range_header_edge_cases() {
        assert_eq!(
            parse_range_header("bytes=2-5", 10),
            Some(RangeSpec::Slice(2, 5))
        );
        assert_eq!(
            parse_range_header("bytes=5-", 10),
            Some(RangeSpec::Slice(5, 9))
        );
        assert_eq!(
            parse_range_header("bytes=-4", 10),
            Some(RangeSpec::Slice(6, 9))
        );
        assert_eq!(
            parse_range_header("bytes=-99", 10),
            Some(RangeSpec::Slice(0, 9))
        );
        assert_eq!(
            parse_range_header("bytes=0-99", 10),
            Some(RangeSpec::Slice(0, 9))
        );
        assert_eq!(
            parse_range_header("bytes=-0", 10),
            Some(RangeSpec::Unsatisfiable)
        );
        assert_eq!(
            parse_range_header("bytes=7-3", 10),
            Some(RangeSpec::Unsatisfiable)
        );
        assert_eq!(
            parse_range_header("bytes=10-12", 10),
            Some(RangeSpec::Unsatisfiable)
        );
        assert_eq!(
            parse_range_header("bytes=0-1", 0),
            Some(RangeSpec::Unsatisfiable)
        );
        assert_eq!(
            parse_range_header("bytes=0-1, 3-4", 10),
            Some(RangeSpec::Unsatisfiable)
        );
        assert_eq!(parse_range_header("bytes=abc-def", 10), None);
        assert_eq!(parse_range_header("items=0-5", 10), None);
        assert_eq!(parse_range_header("bytes=-", 10), None);
    }

    #[test]
    fn rejects_duplicate_framing_headers_signed_lengths_and_non_utf8() {
        let cases: &[&[u8]] = &[
            b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\nContent-Length: 10\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: +5\r\n\r\nhello",
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n+3\r\nabc\r\n0\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r",
            b"GET /\xff HTTP/1.1\r\nHost: a\r\n\r\n",
        ];
        for raw in cases {
            assert!(
                matches!(
                    parse_raw(raw, HttpLimits::default()),
                    Err(HttpParseError::BadRequest(_))
                ),
                "expected BadRequest for {:?}",
                String::from_utf8_lossy(raw)
            );
        }

        // Duplicate Connection headers must merge instead of overwriting 'close'.
        let dup_conn =
            b"GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\nConnection: keep-alive\r\n\r\n";
        let req = parse_raw(dup_conn, HttpLimits::default()).unwrap().unwrap();
        assert!(!req.wants_keep_alive());

        // Duplicate header lines must still count against max_header_count.
        let tiny = HttpLimits {
            max_request_line_bytes: 128,
            max_header_count: 2,
            max_header_bytes: 512,
            max_body_bytes: 32,
        };
        let dup_spam = b"GET / HTTP/1.1\r\nHost: a\r\nX-A: 1\r\nX-A: 2\r\n\r\n";
        assert!(matches!(
            parse_raw(dup_spam, tiny),
            Err(HttpParseError::HeadersTooLarge)
        ));

        // Truncated header terminator with bare CR (no LF) must report EOF error.
        let bare_cr = b"GET / HTTP/1.1\r\nHost: a\r\n\r";
        assert!(matches!(
            parse_raw(bare_cr, HttpLimits::default()),
            Err(HttpParseError::Io(_))
        ));
    }

    #[test]
    fn head_response_keeps_content_length_without_body_bytes() {
        let resp = Response::new(200, "OK", b"hello world".to_vec());
        let wire = resp.to_bytes_for_method(false, true);
        let text = String::from_utf8(wire).unwrap();
        assert!(text.contains("Content-Length: 11\r\n"));
        assert!(text.ends_with("\r\n\r\n"));
    }
}
