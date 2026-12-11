//! The daemon's HTTP: one small request, one small response, then close.
//!
//! The enrolment API is a handful of JSON requests a minute at most, on a
//! loopback or LAN socket, so this is HTTP/1.1 at its plainest: read the
//! head and a `Content-Length` body (both capped), hand a [`Request`] to
//! the handler, write its [`Response`] with `Connection: close`. No
//! keep-alive, no chunked bodies, no TLS — the daemon binds loopback by
//! default, and a LAN deployment puts a TLS terminator in front
//! (docs/home-infra.md). Every connection gets a read and a write
//! timeout, so a silent client cannot hold a thread.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The most a request head may be.
pub const MAX_HEAD: usize = 16 * 1024;
/// The most a request body may be (the enrolment API's own limit).
pub const MAX_BODY: usize = 16 * 1024;
/// How long a client may take to send its request or read the answer.
pub const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// A parsed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    /// The path, without the query.
    pub path: String,
    /// The query string (after `?`), raw.
    pub query: String,
    /// Header names lowercased; the last of a repeated header wins.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    /// A header's value.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// The bearer token of the `Authorization` header.
    pub fn bearer(&self) -> Option<&str> {
        let auth = self.header("authorization")?;
        let (scheme, token) = auth.split_once(' ')?;
        scheme
            .eq_ignore_ascii_case("bearer")
            .then_some(token.trim())
    }
}

/// A response to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl Response {
    /// A JSON body. `<`, `>` and `&` leave as `\u` escapes, so no part of
    /// a body (an error text, a stored answer) can be read as markup.
    pub fn json(status: u16, value: &serde_json::Value) -> Response {
        let text = value
            .to_string()
            .replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e");
        Response {
            status,
            content_type: "application/json",
            body: text.into_bytes(),
        }
    }

    /// `{"error": why}`.
    pub fn error(status: u16, why: &str) -> Response {
        Response::json(status, &serde_json::json!({ "error": why }))
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "Status",
    }
}

/// Why a request could not be read.
#[derive(Debug, PartialEq, Eq)]
pub enum Bad {
    /// The client went away or sent nothing usable: nothing to answer.
    Gone,
    /// Answer with this status and text.
    Refuse(u16, &'static str),
}

/// Reads one request from `stream`.
pub fn read_request(stream: &mut impl Read) -> Result<Request, Bad> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if buf.len() > MAX_HEAD {
            return Err(Bad::Refuse(400, "the request head is too large"));
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(Bad::Gone),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some(version)) = (first.next(), first.next(), first.next())
    else {
        return Err(Bad::Refuse(400, "not an HTTP request"));
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(Bad::Refuse(400, "not an HTTP request"));
    }
    let headers: BTreeMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let length = match headers.get("content-length") {
        None => 0,
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| Bad::Refuse(400, "bad Content-Length"))?,
    };
    if length > MAX_BODY {
        return Err(Bad::Refuse(400, "bad request size"));
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(Bad::Gone),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    Ok(Request {
        method: method.to_string(),
        path: path.to_string(),
        query: query.to_string(),
        headers,
        body,
    })
}

/// Writes `resp` and ends the exchange.
pub fn write_response(stream: &mut impl Write, resp: &Response) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        reason(resp.status),
        resp.content_type,
        resp.body.len()
    )?;
    stream.write_all(&resp.body)?;
    stream.flush()
}

fn exchange(mut stream: TcpStream, handler: &(dyn Fn(&Request) -> Response + Sync)) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let resp = match read_request(&mut stream) {
        Ok(req) => handler(&req),
        Err(Bad::Refuse(status, why)) => Response::error(status, why),
        Err(Bad::Gone) => return,
    };
    // A client that left before the answer is its own business.
    let _ = write_response(&mut stream, &resp);
}

/// Serves `listener` until `stop` is set: a thread per connection, each
/// for one request. `stop` is seen when the next connection arrives (the
/// caller makes one to wake the loop).
pub fn serve(
    listener: &TcpListener,
    handler: &(dyn Fn(&Request) -> Response + Sync),
    stop: &AtomicBool,
) {
    std::thread::scope(|scope| {
        for stream in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(stream) = stream {
                scope.spawn(move || exchange(stream, handler));
            }
        }
    });
}

#[cfg(test)]
pub mod testclient {
    use std::io::{Read as _, Write as _};

    /// Sends raw bytes to `addr`; the status and the body of the answer.
    pub fn raw(addr: std::net::SocketAddr, request: &[u8]) -> (u16, String) {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.write_all(request).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        let status = answer
            .split(' ')
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let body = answer
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default();
        (status, body)
    }

    /// One request with an optional bearer token and JSON body.
    pub fn call(
        addr: std::net::SocketAddr,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: &str,
    ) -> (u16, String) {
        let auth = bearer
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        raw(addr, req.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Request, Bad> {
        read_request(&mut text.as_bytes())
    }

    #[test]
    fn a_request_is_parsed() {
        let r = parse("POST /api/enroll?x=1&y=2 HTTP/1.1\r\nHost: h\r\nAuthorization: Bearer  tok \r\nContent-Length: 4\r\nX-A: 1\r\nx-a: 2\r\n\r\nbodyEXTRA").unwrap();
        assert_eq!(
            (r.method.as_str(), r.path.as_str(), r.query.as_str()),
            ("POST", "/api/enroll", "x=1&y=2")
        );
        assert_eq!(r.body, b"body");
        assert_eq!(r.bearer(), Some("tok"));
        assert_eq!(r.header("x-a"), Some("2"));
        assert_eq!(r.header("missing"), None);
        let r = parse("GET /healthz HTTP/1.0\r\n\r\n").unwrap();
        assert_eq!(
            (r.path.as_str(), r.query.as_str(), r.body.len()),
            ("/healthz", "", 0)
        );
        assert_eq!(r.bearer(), None);
        let basic = parse("GET / HTTP/1.1\r\nAuthorization: Basic abc\r\n\r\n").unwrap();
        assert_eq!(basic.bearer(), None);
        let odd = parse("GET / HTTP/1.1\r\nAuthorization: token-without-scheme\r\n\r\n").unwrap();
        assert_eq!(odd.bearer(), None);
    }

    #[test]
    fn what_is_not_a_small_http_request_is_refused() {
        assert_eq!(parse("").unwrap_err(), Bad::Gone);
        assert_eq!(
            parse("GET / HTTP/1.1\r\nHost: h\r\n").unwrap_err(),
            Bad::Gone,
            "no end of head"
        );
        assert_eq!(
            parse("HELLO\r\n\r\n").unwrap_err(),
            Bad::Refuse(400, "not an HTTP request")
        );
        assert_eq!(
            parse("GET http://x/ HTTP/1.1\r\n\r\n").unwrap_err(),
            Bad::Refuse(400, "not an HTTP request")
        );
        assert_eq!(
            parse("GET / SPDY/3\r\n\r\n").unwrap_err(),
            Bad::Refuse(400, "not an HTTP request")
        );
        assert_eq!(
            parse("POST / HTTP/1.1\r\nContent-Length: many\r\n\r\n").unwrap_err(),
            Bad::Refuse(400, "bad Content-Length")
        );
        let big = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert_eq!(
            parse(&big).unwrap_err(),
            Bad::Refuse(400, "bad request size")
        );
        assert_eq!(
            parse("POST / HTTP/1.1\r\nContent-Length: 10\r\n\r\nshort").unwrap_err(),
            Bad::Gone
        );
        let endless = format!("GET / HTTP/1.1\r\nX: {}", "a".repeat(MAX_HEAD + 4096));
        assert_eq!(
            parse(&endless).unwrap_err(),
            Bad::Refuse(400, "the request head is too large")
        );
    }

    #[test]
    fn a_response_is_written_whole_and_escaped() {
        let resp = Response::error(403, "no <script> & no >");
        let mut out = Vec::new();
        write_response(&mut out, &resp).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{text}");
        assert!(
            text.contains("X-Content-Type-Options: nosniff\r\n")
                && text.contains("Cache-Control: no-store\r\n")
        );
        assert!(text.contains("Connection: close\r\n"));
        let body = text.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(
            body,
            r#"{"error":"no \u003cscript\u003e \u0026 no \u003e"}"#
        );
        assert!(text.contains(&format!("Content-Length: {}\r\n", body.len())));
        // The escapes are still JSON for the same text.
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["error"], "no <script> & no >");
        for (status, word) in [
            (200, "OK"),
            (400, "Bad Request"),
            (401, "Unauthorized"),
            (404, "Not Found"),
            (409, "Conflict"),
            (413, "Content Too Large"),
            (429, "Too Many Requests"),
            (500, "Internal Server Error"),
            (502, "Bad Gateway"),
            (299, "Status"),
        ] {
            assert_eq!(reason(status), word);
        }
    }

    #[test]
    fn the_server_answers_each_connection_and_stops() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = AtomicBool::new(false);
        let handler = |r: &Request| {
            Response::json(
                200,
                &serde_json::json!({ "path": r.path, "n": r.body.len() }),
            )
        };
        // The answers are gathered first and judged after the server has
        // stopped: a failed assertion inside the scope would leave the
        // accept loop running and the test hanging instead of failing.
        let answers = std::thread::scope(|s| {
            s.spawn(|| serve(&listener, &handler, &stop));
            let first = testclient::call(addr, "POST", "/a", None, "{}");
            let second = testclient::call(addr, "GET", "/b", Some("t"), "");
            // A bad request is answered, not dropped; a silent close is survived.
            let bad = testclient::raw(addr, b"NONSENSE\r\n\r\n");
            drop(std::net::TcpStream::connect(addr));
            let after = testclient::call(addr, "GET", "/c", None, "");
            stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(addr); // wakes the accept loop
            [first, second, bad, after]
        });
        let [first, second, bad, after] = answers;
        assert_eq!(first.0, 200);
        let v: serde_json::Value = serde_json::from_str(&first.1).unwrap();
        assert_eq!(v, serde_json::json!({ "path": "/a", "n": 2 }));
        assert_eq!((second.0, bad.0, after.0), (200, 400, 200));
    }
}
