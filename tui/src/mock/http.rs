//! A minimal HTTP/1.1 server, hand-written on `std::net`.
//!
//! Why not an HTTP framework: the console crate's whole point is that it does
//! not compile the server's dependency tree (see Cargo.toml), and adding axum
//! for a development fixture would put it back — in the lockfile, in
//! `cargo check --all-targets`, in every contributor's first build. What the
//! mock actually needs is small enough to write down: parse a request line and
//! headers, read a `Content-Length` body, write a response with a length.
//!
//! It is deliberately a **development** server. It is bound to loopback by the
//! caller, it speaks no TLS, and it implements the subset of HTTP/1.1 that
//! `reqwest` — the console's only client — emits: no chunked request bodies, no
//! pipelining, no `Expect: 100-continue`. Anything outside that subset is
//! answered with a 4xx rather than guessed at.
//!
//! Everything unbounded in HTTP is bounded here (line length, header count,
//! body size, concurrent connections, idle time). A dev tool that can be wedged
//! by a stray `curl` is a dev tool that gets blamed for the bug you were
//! chasing.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

/// Longest request line or header line accepted.
const MAX_LINE: u64 = 8 * 1024;
/// Most header lines accepted on one request.
const MAX_HEADERS: usize = 64;
/// Largest request body accepted. The console's largest write is a form's
/// worth of entity props; a megabyte is orders of magnitude of headroom.
const MAX_BODY: usize = 1024 * 1024;
/// How long an idle keep-alive connection is held before it is dropped. Without
/// this, every console that exits without closing cleanly leaks a thread.
const IDLE: Duration = Duration::from_secs(120);
/// Concurrent connections served. The console opens a handful; the cap only
/// matters when something has gone wrong.
const MAX_CONNS: usize = 128;

/// A parsed request: the parts the mock routes on, and nothing else.
pub struct Request {
    pub method: String,
    /// Path with the query stripped and percent escapes decoded. No route the
    /// console calls takes a query string, so one is discarded rather than
    /// parsed — a mock that pretended to honour `?limit=` while ignoring it
    /// would be worse than one that plainly does not read it.
    pub path: String,
    pub body: Vec<u8>,
    /// The bearer token presented, if any.
    pub bearer: Option<String>,
    keep_alive: bool,
}

impl Request {
    /// The body as JSON, or `Null` when it is absent or malformed. The mock
    /// validates what it needs from the value; a body that is not an object at
    /// all fails the same way a missing field does.
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// Non-empty path segments, e.g. `/entity/of/trader` → `["entity", "of",
    /// "trader"]`.
    pub fn segments(&self) -> Vec<&str> {
        self.path.split('/').filter(|s| !s.is_empty()).collect()
    }
}

#[cfg(test)]
impl Request {
    /// Build a request directly, for the route tests. They exercise dispatch,
    /// not parsing — the parser has its own tests below, and going through a
    /// socket for every routing assertion would trade seconds for nothing.
    pub fn for_test(method: &str, path: &str, body: Value) -> Request {
        Request {
            method: method.to_string(),
            path: path.split('?').next().unwrap_or(path).to_string(),
            body: match body {
                Value::Null => Vec::new(),
                v => serde_json::to_vec(&v).expect("a test body serializes"),
            },
            bearer: None,
            keep_alive: false,
        }
    }

    pub fn set_bearer(&mut self, token: &str) {
        self.bearer = Some(token.to_string());
    }
}

/// A response to write back. Bodies are owned bytes: every one the mock
/// produces is a freshly serialized JSON document or a metrics rendering, so
/// there is nothing to borrow from.
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    /// When set, the socket is handed to this instead of `body`: headers go out
    /// with no `Content-Length` and the connection stays open until the
    /// generator says otherwise. That is what an event stream IS — a response
    /// whose length is not known when the headers are written.
    pub stream: Option<Sse>,
}

/// An open event stream: called repeatedly for the next frame, `None` to end.
///
/// The generator owns its own pacing. Sleeping HERE rather than in the writer
/// keeps the transport ignorant of what it is carrying — the mock decides how
/// often a bot ticks; the socket only knows how to put bytes on the wire.
pub struct Sse {
    pub next: Box<dyn FnMut() -> Option<String> + Send>,
}

impl Response {
    pub fn json(status: u16, v: &Value) -> Response {
        Response {
            status,
            content_type: "application/json",
            // A Value built in this process always serializes; an allocation
            // failure would have aborted before reaching here.
            body: serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec()),
            stream: None,
        }
    }

    pub fn ok(v: &Value) -> Response {
        Response::json(200, v)
    }

    /// Prometheus text exposition — the one non-JSON body the console reads.
    pub fn text(status: u16, body: String) -> Response {
        Response {
            status,
            content_type: "text/plain; version=0.0.4",
            body: body.into_bytes(),
            stream: None,
        }
    }

    /// An open event stream. `text/event-stream`, no length, no keep-alive:
    /// the connection IS the response.
    pub fn sse(next: Box<dyn FnMut() -> Option<String> + Send>) -> Response {
        Response {
            status: 200,
            content_type: "text/event-stream",
            body: Vec::new(),
            stream: Some(Sse { next }),
        }
    }

    /// An error in the shape the console renders: it reads `message` out of a
    /// non-2xx body and shows those words verbatim in the status line, so this
    /// is the only field that matters.
    pub fn error(status: u16, message: impl Into<String>) -> Response {
        Response::json(status, &serde_json::json!({ "message": message.into() }))
    }
}

/// Accept connections forever, handing each request to `handler`.
///
/// Blocks the calling thread. One thread per connection: the mock serves a
/// single console, and a thread that spends its life parked in `read` costs a
/// stack.
pub fn serve<H>(listener: TcpListener, handler: H)
where
    H: Fn(&Request) -> Response + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    let live = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        // Over the cap, refuse rather than queue: an unbounded backlog of
        // parked threads is how a dev tool turns into the bug being chased.
        if live.load(Ordering::Relaxed) >= MAX_CONNS {
            let _ = write_response(
                &stream,
                &Response::error(503, "mock: too many connections"),
                false,
            );
            continue;
        }
        live.fetch_add(1, Ordering::Relaxed);
        let handler = Arc::clone(&handler);
        let counter = Arc::clone(&live);
        // A connection that cannot get a thread is dropped, not fatal — but the
        // count it already took must go back either way, or the cap ratchets
        // shut over a long session.
        let spawned = std::thread::Builder::new()
            .name("mock-conn".into())
            .spawn(move || {
                connection(stream, &*handler);
                counter.fetch_sub(1, Ordering::Relaxed);
            });
        if spawned.is_err() {
            live.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Serve one connection until the peer closes it, asks to close, or goes idle.
fn connection<H>(stream: TcpStream, handler: &H)
where
    H: Fn(&Request) -> Response,
{
    let _ = stream.set_read_timeout(Some(IDLE));
    // Responses are single small writes; Nagle only adds latency to them.
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    loop {
        match read_request(&mut reader) {
            // Clean end of stream — the ordinary way a connection finishes.
            Ok(None) => return,
            Ok(Some(req)) => {
                let keep_alive = req.keep_alive;
                let resp = handler(&req);
                // A stream owns the rest of the connection: there is no second
                // request to read once the body has no end.
                if resp.stream.is_some() {
                    write_stream(&stream, resp);
                    return;
                }
                if write_response(&stream, &resp, keep_alive).is_err() || !keep_alive {
                    return;
                }
            }
            Err(e) => {
                // A malformed request gets one 400 and the connection ends:
                // after a parse failure the stream position is unknown, so
                // reading another request off it would be guesswork.
                let _ = write_response(&stream, &Response::error(400, e), false);
                return;
            }
        }
    }
}

/// Write an event stream until the generator ends or the client goes away.
///
/// No `Content-Length` and `Connection: close`, because neither is knowable: the
/// body ends when the stream does. Each frame is flushed on its own — an event
/// stream buffered until it is convenient is not a stream.
fn write_stream(stream: &TcpStream, mut resp: Response) {
    let Some(mut sse) = resp.stream.take() else {
        return;
    };
    let mut w = stream;
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        resp.content_type
    );
    if w.write_all(head.as_bytes()).is_err() {
        return;
    }
    let _ = w.flush();
    while let Some(frame) = (sse.next)() {
        // A write error is the client having hung up — the ordinary way a
        // stream ends, not something to report.
        if w.write_all(frame.as_bytes()).is_err() || w.flush().is_err() {
            return;
        }
    }
}

/// Read one request. `Ok(None)` is a clean EOF; `Err` is a malformed request or
/// one that exceeds a limit, and carries the words to put in the 400.
fn read_request(reader: &mut BufReader<TcpStream>) -> Result<Option<Request>, String> {
    let Some(start) = read_line(reader)? else {
        return Ok(None);
    };
    // Tolerate leading blank lines: a keep-alive peer is permitted to send a
    // stray CRLF between requests.
    let start = if start.is_empty() {
        match read_line(reader)? {
            Some(l) if !l.is_empty() => l,
            _ => return Ok(None),
        }
    } else {
        start
    };

    let mut parts = start.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() {
        return Err("malformed request line".into());
    }
    // HTTP/1.1 keeps the connection open unless told otherwise; anything older
    // closes unless it asks not to. reqwest sends 1.1.
    let mut keep_alive = version == "HTTP/1.1";

    let path = percent_decode(target.split('?').next().unwrap_or(target))?;

    let mut content_length = 0usize;
    let mut bearer = None;
    let mut chunked = false;
    for _ in 0..MAX_HEADERS {
        let Some(line) = read_line(reader)? else {
            return Err("headers ended without a blank line".into());
        };
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err("malformed header".into());
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => {
                content_length = value
                    .parse::<usize>()
                    .map_err(|_| "malformed content-length".to_string())?;
                if content_length > MAX_BODY {
                    return Err("request body too large".into());
                }
            }
            "connection" => {
                if value.eq_ignore_ascii_case("close") {
                    keep_alive = false;
                } else if value.eq_ignore_ascii_case("keep-alive") {
                    keep_alive = true;
                }
            }
            "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
            "authorization" => {
                bearer = value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
                    .map(|t| t.trim().to_string());
            }
            _ => {}
        }
    }
    // Said plainly rather than mis-parsed: the console's client never sends a
    // chunked body, so a chunked request means something other than the console
    // is talking, and decoding it would be dead code no test could reach.
    if chunked {
        return Err("mock: chunked request bodies are not supported".into());
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("truncated body: {e}"))?;
    }

    Ok(Some(Request {
        method,
        path,
        body,
        bearer,
        keep_alive,
    }))
}

/// One CRLF-terminated line, without the terminator. `Ok(None)` at EOF.
///
/// Length-capped: `BufRead::read_line` grows its buffer until it finds a
/// newline, so an endless line with no newline in it is an out-of-memory bug
/// waiting for a stray `nc`.
fn read_line(reader: &mut BufReader<TcpStream>) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    let read = reader
        .by_ref()
        .take(MAX_LINE)
        .read_until(b'\n', &mut buf)
        .map_err(|e| match e.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => "idle timeout".to_string(),
            _ => format!("read failed: {e}"),
        })?;
    if read == 0 {
        return Ok(None);
    }
    if !buf.ends_with(b"\n") {
        return Err("header line too long".into());
    }
    buf.pop();
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    String::from_utf8(buf).map(Some).map_err(|_| {
        // Request lines and headers are ASCII; a non-UTF-8 one is not a client
        // this mock serves.
        "non-UTF-8 header".to_string()
    })
}

/// Decode `%XX` escapes in a path. Rejects a malformed escape rather than
/// passing it through, so a route never matches on a half-decoded segment.
fn percent_decode(s: &str) -> Result<String, String> {
    if !s.contains('%') {
        return Ok(s.to_string());
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .ok_or_else(|| "truncated percent escape".to_string())?;
            let hex = std::str::from_utf8(hex).map_err(|_| "bad percent escape".to_string())?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| "bad percent escape".to_string())?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "percent escape decoded to non-UTF-8".to_string())
}

/// Write a response. Always length-delimited, so the peer never has to guess
/// where the body ends.
fn write_response(
    mut stream: &TcpStream,
    resp: &Response,
    keep_alive: bool,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
        resp.status,
        reason(resp.status),
        resp.content_type,
        resp.body.len(),
        if keep_alive { "keep-alive" } else { "close" },
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&resp.body)?;
    stream.flush()
}

/// The reason phrase for the statuses the mock actually returns. Clients ignore
/// it; a human reading a `curl -v` does not.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpStream;

    /// Run `body` against a live loopback server and return the raw bytes it
    /// wrote. Exercises the real socket path — the parser is only correct in
    /// company with the reader that feeds it.
    fn round_trip(request: &[u8], handler: fn(&Request) -> Response) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            connection(stream, &handler);
        });
        let mut client = TcpStream::connect(addr).expect("connect");
        client.write_all(request).expect("write");
        let mut out = String::new();
        client.read_to_string(&mut out).expect("read");
        out
    }

    fn echo(req: &Request) -> Response {
        Response::ok(&serde_json::json!({
            "method": req.method,
            "path": req.path,
            "segments": req.segments(),
            "bearer": req.bearer,
            "body": req.json(),
        }))
    }

    #[test]
    fn parses_a_get_with_query_and_bearer() {
        let out = round_trip(
            b"GET /entity/of/trader?limit=5 HTTP/1.1\r\nHost: x\r\n\
              Authorization: Bearer t0ken\r\nConnection: close\r\n\r\n",
            echo,
        );
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
        let body = out.split_once("\r\n\r\n").expect("body").1;
        let v: Value = serde_json::from_str(body).expect("json body");
        assert_eq!(v["method"], "GET");
        // The query is stripped, so a route matches on the path alone.
        assert_eq!(v["path"], "/entity/of/trader");
        assert_eq!(v["bearer"], "t0ken");
        assert_eq!(v["segments"], serde_json::json!(["entity", "of", "trader"]));
    }

    #[test]
    fn reads_a_body_of_exactly_content_length() {
        let out = round_trip(
            b"POST /entity/of/trader HTTP/1.1\r\nContent-Length: 15\r\n\
              Connection: close\r\n\r\n{\"name\":\"Ada\"}\n",
            echo,
        );
        let body = out.split_once("\r\n\r\n").expect("body").1;
        let v: Value = serde_json::from_str(body).expect("json body");
        assert_eq!(v["body"]["name"], "Ada");
    }

    /// Two requests down one socket. The console's client reuses connections,
    /// so a server that answered only the first would look like an intermittent
    /// hang rather than a bug here.
    #[test]
    fn keep_alive_serves_a_second_request_on_the_same_socket() {
        let out = round_trip(
            b"GET /a HTTP/1.1\r\nHost: x\r\n\r\nGET /b HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            echo,
        );
        assert_eq!(out.matches("HTTP/1.1 200 OK").count(), 2, "{out}");
        assert!(out.contains("\"path\":\"/a\""), "{out}");
        assert!(out.contains("\"path\":\"/b\""), "{out}");
    }

    #[test]
    fn a_malformed_request_gets_one_400_and_the_connection_ends() {
        let out = round_trip(b"NOT-HTTP\r\n\r\n", echo);
        assert!(out.starts_with("HTTP/1.1 400 Bad Request"), "{out}");
        assert!(out.contains("malformed request line"), "{out}");
        assert_eq!(out.matches("HTTP/1.1").count(), 1, "no second response");
    }

    #[test]
    fn an_oversized_body_is_refused_rather_than_allocated() {
        let out = round_trip(
            b"POST /x HTTP/1.1\r\nContent-Length: 99999999\r\nConnection: close\r\n\r\n",
            echo,
        );
        assert!(out.starts_with("HTTP/1.1 400"), "{out}");
        assert!(out.contains("too large"), "{out}");
    }

    #[test]
    fn percent_escapes_decode_and_a_broken_one_is_rejected() {
        assert_eq!(
            percent_decode("/entity/of/a%20b").unwrap(),
            "/entity/of/a b"
        );
        assert_eq!(percent_decode("/plain/path").unwrap(), "/plain/path");
        // `:` is legal unencoded in a segment — entity ids are `type:slug`.
        assert_eq!(
            percent_decode("/entity/record/trader:ada").unwrap(),
            "/entity/record/trader:ada"
        );
        assert!(percent_decode("/x/%zz").is_err());
        assert!(percent_decode("/x/%4").is_err());
    }

    #[test]
    fn every_response_is_length_delimited() {
        let out = round_trip(b"GET /x HTTP/1.1\r\nConnection: close\r\n\r\n", echo);
        let (head, body) = out.split_once("\r\n\r\n").expect("head/body");
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .expect("content-length header")
            .parse()
            .expect("numeric length");
        assert_eq!(len, body.len(), "declared length matches what was written");
    }
}
