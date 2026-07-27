//! The `sse` driver: a server-sent-events stream, appended to a rolling window.
//!
//! The streaming rhythm, on the same [`DataSource`] trait as the polling one —
//! `run` holds a socket instead of sleeping between queries. A frame's `data:`
//! is parsed as JSON and shaped by [`Table::from_json`], so a stream and a poll
//! of the same payload draw the same columns.
//!
//! **A malformed frame is skipped, not fatal.** A stream that has delivered
//! thousands of good frames and then sends one truncated object has not broken
//! the connection, and tearing it down would lose everything buffered upstream
//! for the sake of one bad line. Skips are counted and surfaced, so "quietly
//! dropping half the feed" is still visible. Only the socket dying is an error.

use std::time::Duration;

use super::{Batch, Cancel, Config, DataSource, Sink, SourceError, SourceInfo};
use crate::console::grid::Column;
use crate::console::table::{rows_against, Table};

/// How long the stream may say nothing at all before it is treated as dead.
///
/// A half-open socket — the peer gone, the FIN never delivered — reads as a
/// connection that is simply quiet, and without this the driver would sit in
/// `running` forever on a feed that ended hours ago. SSE servers send comment
/// keep-alives precisely so this can be enforced. NOTE: `quantui-mock` sends
/// none — its `/events` emits only data frames — so against the mock this
/// timeout rests on the frame cadence alone, and `--stream-ms` above 90s trips
/// it on a healthy connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// How long the TCP/TLS handshake may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for RESPONSE HEADERS after the connection is up.
///
/// `IDLE_TIMEOUT` starts only once headers have arrived, so without this the
/// request phase was unbounded: a proxy that completes the handshake and never
/// answers (no healthy backend behind it) left the driver parked in `send()`
/// forever. The service sat in `Starting` — spinner on the progress surface, no
/// error, no retry — which is exactly the picture the http driver's own doc
/// calls unacceptable.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);

/// Cap on one line's length, so a server that never sends a newline cannot make
/// the console allocate without bound.
const MAX_LINE: usize = 1 << 20;

/// Cap on one FRAME's accumulated `data:` payload, for the same reason one line
/// is capped: a server that sends `data:` lines and never the blank line that
/// ends the frame is otherwise unbounded. Eight times the line cap, because a
/// legitimate pretty-printed payload arrives as many short lines.
const MAX_FRAME: usize = 8 << 20;

pub struct SseSource {
    cfg: Config,
    /// The header deadline, overridable so a test does not have to wait
    /// [`HEADER_TIMEOUT`] to prove the deadline exists.
    header_timeout: Duration,
    /// Carried across reconnects so a flapping stream does not reset its
    /// header — and so row identities keep advancing rather than restarting at
    /// `#0` and colliding with rows already on screen.
    columns: Vec<Column>,
    seen: usize,
}

impl SseSource {
    pub fn new(cfg: &Config) -> SseSource {
        SseSource {
            cfg: cfg.clone(),
            header_timeout: HEADER_TIMEOUT,
            columns: Vec::new(),
            seen: 0,
        }
    }
}

#[async_trait::async_trait]
impl DataSource for SseSource {
    fn describe(&self) -> SourceInfo {
        SourceInfo {
            name: self.cfg.name.clone(),
            columns: self.columns.clone(),
        }
    }

    async fn run(&mut self, sink: Sink, mut cancel: Cancel) -> Result<(), SourceError> {
        let url = Config::resolve(&self.cfg.dsn)?;
        if url.trim().is_empty() {
            return Err(SourceError::config("no URL configured (set `dsn`)"));
        }
        let token = Config::resolve(&self.cfg.token)?;

        // No overall timeout: the response never completes by design. The idle
        // deadline below is what bounds the BODY — a `reqwest` timeout here
        // would kill a healthy stream on the dot.
        //
        // The handshake and the header phase are a different matter, and used to
        // be bounded by nothing at all. Both are now, because neither can kill a
        // stream that is working: by the time a stream is delivering, both have
        // already happened.
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(SourceError::transient)?;
        let mut req = client.get(&url).header("Accept", "text/event-stream");
        if !token.is_empty() {
            req = req.bearer_auth(token);
        }
        // Deadlined AND cancellable. `req.send().await` was neither: a parked
        // request never observed the cancel, so closing the pane dropped the
        // `Service` while its driver stayed alive holding the socket — open and
        // close the pane N times and the process held N stuck tasks.
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(()),
            r = tokio::time::timeout(self.header_timeout, req.send()) => match r {
                Err(_) => {
                    return Err(SourceError::transient(format!(
                        "no response headers for {}s — the server accepted the \
                         connection and never answered",
                        self.header_timeout.as_secs_f32()
                    )))
                }
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => return Err(SourceError::transient(e)),
            },
        };
        if !resp.status().is_success() {
            return Err(SourceError::Transient(format!("HTTP {}", resp.status())));
        }
        let mut resp = resp;

        let mut parser = Parser::default();
        let mut skipped: u64 = 0;

        loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(()),
                r = tokio::time::timeout(IDLE_TIMEOUT, resp.chunk()) => match r {
                    Err(_) => {
                        return Err(SourceError::transient(format!(
                            "no data for {}s — the stream is dead or half-open",
                            IDLE_TIMEOUT.as_secs()
                        )))
                    }
                    Ok(Ok(Some(bytes))) => bytes,
                    // A clean end. `Ok` so the supervisor does not retry: the
                    // server said it was done.
                    Ok(Ok(None)) => return Ok(()),
                    Ok(Err(e)) => return Err(SourceError::transient(e)),
                },
            };

            for frame in parser.push(&chunk)? {
                let Some(value) = frame.json() else {
                    // Truncated JSON, an empty payload, a heartbeat comment —
                    // none is a reason to drop a working connection.
                    skipped += 1;
                    continue;
                };
                if self.columns.is_empty() {
                    let shaped = Table::from_json(&value);
                    // Two conditions, both learned the hard way.
                    //
                    // Wait for a frame that actually HAS records: the shaper
                    // never returns an empty column list — it synthesises one so
                    // an empty payload still draws a header — so a `!is_empty()`
                    // guard on the COLUMNS was dead code, and a first frame
                    // carrying an empty array (see
                    // `an_empty_first_frame_does_not_poison_the_columns`) locked
                    // this source onto a nameless placeholder. `self.columns`
                    // survives reconnects, so every cell of every later row
                    // rendered blank for the life of the process while the
                    // status board read `running` with rows climbing.
                    //
                    // And only remember the shape once the consumer HAS it: a
                    // declaration dropped for a full channel would otherwise
                    // never be resent, and every row after it would be laid
                    // against columns the consumer never received.
                    if !shaped.rows.is_empty() && sink.declare(shaped.columns.clone()) {
                        self.columns = shaped.columns;
                    }
                }
                if self.columns.is_empty() {
                    // Nothing to lay the frame against yet.
                    continue;
                }
                let rows = rows_against(&value, &self.columns, self.seen);
                self.seen += rows.len();
                if !rows.is_empty() {
                    sink.send(Batch::Append(rows));
                }
            }

            // Surfaced rather than merely counted: a feed silently dropping half
            // its frames looks identical to a quiet one.
            if skipped > 0 && skipped.is_power_of_two() {
                tracing::warn!(
                    source = %self.cfg.name,
                    skipped,
                    "skipped malformed frames on the stream"
                );
            }
        }
    }
}

/// One `event:`/`data:` frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub event: String,
    pub data: String,
}

impl Frame {
    /// The frame's payload as JSON, or `None` if it is not a JSON object worth
    /// showing. A `null` payload parses fine and is deliberately rejected here:
    /// it carries nothing, and shaping it would append an empty row per frame.
    pub fn json(&self) -> Option<serde_json::Value> {
        if self.data.trim().is_empty() {
            return None;
        }
        match serde_json::from_str::<serde_json::Value>(&self.data) {
            Ok(serde_json::Value::Null) => None,
            Ok(v) => Some(v),
            Err(_) => None,
        }
    }
}

/// An incremental SSE parser.
///
/// Byte chunks do not respect line or frame boundaries, so the state has to
/// survive between reads: a frame split across two TCP segments is the normal
/// case, not an edge one.
#[derive(Default)]
pub struct Parser {
    line: Vec<u8>,
    event: String,
    data: String,
    /// Whether any field has been seen since the last dispatch — distinguishes
    /// a real frame from the blank line after one.
    open: bool,
}

impl Parser {
    /// Feed bytes; returns every frame they completed.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Frame>, SourceError> {
        let mut out = Vec::new();
        for &b in bytes {
            if b == b'\n' {
                let line = std::mem::take(&mut self.line);
                // A trailing CR from CRLF line endings is part of the framing,
                // not of the value.
                let line = String::from_utf8_lossy(&line)
                    .trim_end_matches('\r')
                    .to_string();
                if let Some(frame) = self.line(&line) {
                    out.push(frame);
                }
                // The line bound above bounds ONE line. A frame is every
                // `data:` line until a blank one, so a server that never sends
                // the blank line grows this without limit — a million short
                // `data:` lines is a well-formed prefix of nothing, and the
                // console is holding all of it.
                if self.data.len() > MAX_FRAME {
                    return Err(SourceError::transient(
                        "a frame exceeded 8 MiB with no blank line — this is not an SSE stream",
                    ));
                }
            } else {
                if self.line.len() >= MAX_LINE {
                    return Err(SourceError::transient(
                        "a line exceeded 1 MiB with no newline — this is not an SSE stream",
                    ));
                }
                self.line.push(b);
            }
        }
        Ok(out)
    }

    /// Handle one complete line; a blank line dispatches the frame.
    fn line(&mut self, line: &str) -> Option<Frame> {
        if line.is_empty() {
            if !self.open {
                return None;
            }
            self.open = false;
            return Some(Frame {
                event: std::mem::take(&mut self.event),
                data: std::mem::take(&mut self.data),
            });
        }
        // A comment. Servers send these as keep-alives; they reset the idle
        // deadline by virtue of being bytes, and carry nothing else.
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            // A bare field name with no colon is a field with an empty value.
            None => (line, ""),
        };
        match field {
            "event" => {
                self.event = value.to_string();
                self.open = true;
            }
            "data" => {
                // Multiple `data:` lines in one frame are joined with newlines,
                // per the spec — a pretty-printed JSON payload arrives this way.
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.open = true;
            }
            // `id` and `retry` are part of SSE's reconnection protocol, which
            // the supervisor owns instead. Ignored, but they still open a frame.
            "id" | "retry" => self.open = true,
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(chunks: &[&str]) -> Vec<Frame> {
        let mut p = Parser::default();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(p.push(c.as_bytes()).expect("well-formed"));
        }
        out
    }

    /// A server that accepts the connection and never answers is BOUNDED, and
    /// the wait is CANCELLABLE.
    ///
    /// Regression, two halves of the same line. `IDLE_TIMEOUT` starts only once
    /// headers arrive, so the request phase was unbounded — a proxy with no
    /// healthy backend left the driver parked in `send()` forever, the service
    /// stuck in `Starting` with no error and no retry. And `send().await` was
    /// not raced against `cancel`, so closing the pane dropped the `Service`
    /// while the driver stayed alive holding the socket: open and close the pane
    /// N times and the process held N stuck tasks.
    #[tokio::test]
    async fn a_server_that_never_answers_is_bounded_and_cancellable() {
        use std::sync::atomic::AtomicU64;
        use std::sync::Arc;
        use tokio::sync::{mpsc, watch};

        // A listener that accepts and then says nothing, ever.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let _accepting = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock); // hold it open; never write
            }
        });

        let driver = |ms: u64| {
            let mut cfg = Config::new("hung", "sse");
            cfg.dsn = format!("http://{addr}/stream");
            let mut d = SseSource::new(&cfg);
            d.header_timeout = Duration::from_millis(ms);
            d
        };
        let parts = || {
            let (tx, _rx) = mpsc::channel(8);
            Sink::new(tx, Arc::new(AtomicU64::new(0)))
        };

        // 1. The deadline fires, as a TRANSIENT error — so the supervisor
        //    retries with backoff instead of leaving a spinner turning.
        let (_keep, rx) = watch::channel(false);
        // Under an outer timeout so a REGRESSION fails this test instead of
        // hanging it. Without the deadline the driver parks forever, and a test
        // that hangs blocks the suite rather than reporting the defect.
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            driver(80).run(parts(), Cancel::new(rx)),
        )
        .await
        .expect("the driver bounded its own wait rather than parking")
        .expect_err("the deadline fires");
        assert!(
            matches!(err, SourceError::Transient(_)),
            "transient, so it is retried: {err:?}"
        );
        assert!(
            format!("{err:?}").contains("never answered"),
            "and it says what happened: {err:?}"
        );

        // 2. And a cancel while parked returns PROMPTLY and cleanly — the task
        //    does not outlive the service that owned it.
        let (stop, rx) = watch::channel(false);
        let mut hung = driver(30_000);
        let sink = parts();
        let run = tokio::spawn(async move { hung.run(sink, Cancel::new(rx)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        stop.send(true).expect("receiver alive");
        let out = tokio::time::timeout(Duration::from_secs(2), run)
            .await
            .expect("the driver observed the cancel rather than staying parked")
            .expect("no panic");
        assert!(out.is_ok(), "a cancellation is not a failure: {out:?}");
    }

    #[test]
    fn a_frame_is_dispatched_on_the_blank_line() {
        let f = frames(&["event: tick\ndata: {\"a\":1}\n\n"]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].event, "tick");
        assert_eq!(f[0].data, r#"{"a":1}"#);
    }

    #[test]
    fn a_frame_split_across_chunks_survives() {
        // The normal case on a real socket, not an edge one.
        let f = frames(&["event: ti", "ck\ndata: {\"a\"", ":1}\n", "\n"]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].data, r#"{"a":1}"#);
    }

    #[test]
    fn crlf_endings_do_not_leak_into_the_value() {
        let f = frames(&["data: {\"a\":1}\r\n\r\n"]);
        assert_eq!(
            f[0].data, r#"{"a":1}"#,
            "a trailing CR is framing, not data"
        );
        assert!(f[0].json().is_some(), "and it still parses");
    }

    #[test]
    fn multiple_data_lines_join_with_newlines() {
        let f = frames(&["data: {\ndata:   \"a\": 1\ndata: }\n\n"]);
        assert_eq!(f[0].data, "{\n  \"a\": 1\n}");
        assert!(
            f[0].json().is_some(),
            "a pretty-printed payload still parses"
        );
    }

    #[test]
    fn only_the_first_space_after_the_colon_is_stripped() {
        let f = frames(&["data:   x\n\n"]);
        assert_eq!(f[0].data, "  x", "the rest of the indentation is the value");
    }

    #[test]
    fn a_comment_keepalive_produces_no_frame() {
        assert!(frames(&[": keep-alive\n\n"]).is_empty());
    }

    #[test]
    fn a_stray_blank_line_does_not_emit_an_empty_frame() {
        // Servers pad with blank lines. Each one emitting a frame would append
        // an empty row per keep-alive.
        assert!(frames(&["\n\n\n"]).is_empty());
    }

    #[test]
    fn an_unknown_field_is_ignored_but_id_still_opens_a_frame() {
        assert!(frames(&["custom: x\n\n"]).is_empty());
        let f = frames(&["id: 7\n\n"]);
        assert_eq!(f.len(), 1, "an id-only frame is a frame");
        assert!(f[0].data.is_empty());
    }

    #[test]
    fn the_malformed_kinds_the_mock_injects_are_skipped_not_fatal() {
        // These are exactly the four the mock's `--malformed-every` produces.
        let truncated = Frame {
            event: "tick".into(),
            data: r#"{"a": 1"#.into(),
        };
        assert!(truncated.json().is_none(), "truncated JSON is skipped");

        let null = Frame {
            event: "tick".into(),
            data: "null".into(),
        };
        assert!(
            null.json().is_none(),
            "a null payload parses but carries nothing — appending it would add \
             an empty row per frame"
        );

        let empty_name = Frame {
            event: String::new(),
            data: r#"{"a":1}"#.into(),
        };
        assert!(
            empty_name.json().is_some(),
            "an empty event NAME is not malformed data — the payload is fine"
        );

        let no_data = Frame {
            event: "tick".into(),
            data: String::new(),
        };
        assert!(no_data.json().is_none());
    }

    #[test]
    fn a_line_that_never_ends_is_refused_rather_than_allocated() {
        let mut p = Parser::default();
        let big = vec![b'x'; MAX_LINE + 1];
        let err = p.push(&big).expect_err("bounded");
        assert!(!err.to_string().is_empty());
    }

    /// A frame is bounded, not just a line.
    ///
    /// The line cap bounds ONE line, so a server sending short `data:` lines
    /// and never the blank line that ends the frame grew the buffer without
    /// limit — a well-formed prefix of nothing, held entirely in memory.
    #[test]
    fn a_frame_that_never_ends_is_bounded_too() {
        let mut p = Parser::default();
        let chunk = "data: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n".repeat(1024);
        for _ in 0..1024 {
            if let Err(e) = p.push(chunk.as_bytes()) {
                assert!(e.to_string().contains("8 MiB"), "{e}");
                return;
            }
        }
        panic!("a frame grew past 8 MiB without complaint");
    }

    #[test]
    fn invalid_utf8_does_not_panic() {
        let mut p = Parser::default();
        // A multi-byte sequence cut in half by a chunk boundary.
        let f = p.push(b"data: \xf0\x9f\n\n").expect("lossy");
        assert_eq!(f.len(), 1, "the frame still dispatches");
    }

    #[test]
    fn frame_json_rejects_a_bare_scalar_stream_gracefully() {
        let f = Frame {
            event: String::new(),
            data: "42".into(),
        };
        // Not malformed: a scalar shapes into a one-cell row.
        assert_eq!(f.json(), Some(serde_json::json!(42)));
    }

    /// An empty first frame must not fix the header.
    ///
    /// The shaper synthesises a placeholder column for an empty payload so a
    /// table always has a header. Adopting THAT as the stream's shape — which
    /// the old guard could not prevent, because the column list is never empty
    /// — left every later cell blank forever, across reconnects, while the
    /// status board reported `running` with rows climbing.
    #[tokio::test]
    async fn an_empty_first_frame_does_not_poison_the_columns() {
        use crate::console::source::{State, Supervisor};
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut r = BufReader::new(sock.try_clone().expect("clone"));
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                if line == "\r\n" {
                    break;
                }
                line.clear();
            }
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                  data: {\"seq\":1,\"alerts\":[]}\n\n\
                  data: {\"alerts\":[{\"id\":\"a\",\"px\":7}]}\n\n",
            );
            let _ = sock.flush();
            std::thread::sleep(Duration::from_secs(2));
        });

        let mut cfg = Config::new("ev", "sse");
        cfg.dsn = format!("http://{addr}");
        let mut sup = Supervisor::new();
        sup.start(cfg);
        for _ in 0..300 {
            sup.drain();
            if sup.get("ev").is_some_and(|s| !s.rows().is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let svc = sup.get("ev").expect("svc");
        assert_eq!(*svc.state(), State::Running);
        assert_eq!(
            svc.columns().iter().map(|c| c.title.as_str()).collect::<Vec<_>>(),
            ["id", "px"],
            "the header came from the first frame WITH records"
        );
        assert_eq!(svc.rows()[0].cells[0].text, "a", "and the cells are filled");
    }

    #[tokio::test]
    async fn a_stream_appends_rows_and_survives_a_malformed_frame() {
        use crate::console::source::{State, Supervisor};
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut r = BufReader::new(sock.try_clone().expect("clone"));
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                if line == "\r\n" {
                    break;
                }
                line.clear();
            }
            // No Content-Length: the body is the stream.
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                  event: tick\ndata: {\"id\":\"a\",\"px\":1}\n\n\
                  event: tick\ndata: {\"id\": \n\n\
                  : keep-alive\n\n\
                  event: tick\ndata: {\"id\":\"b\",\"px\":2}\n\n",
            );
            let _ = sock.flush();
            // Hold the socket open so the driver does not see a clean close
            // before the test has drained.
            std::thread::sleep(Duration::from_secs(2));
        });

        let mut cfg = Config::new("ticks", "sse");
        cfg.dsn = format!("http://{addr}");
        let mut sup = Supervisor::new();
        sup.start(cfg);

        for _ in 0..300 {
            sup.drain();
            if sup.get("ticks").is_some_and(|s| s.rows().len() >= 2) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let svc = sup.get("ticks").expect("svc");
        assert_eq!(
            svc.rows().len(),
            2,
            "both good frames landed and the malformed one did not stop the \
             stream: state {:?}",
            svc.state()
        );
        assert_eq!(svc.rows()[0].key, "a");
        assert_eq!(svc.rows()[1].key, "b");
        assert_eq!(*svc.state(), State::Running);
        assert_eq!(
            svc.columns()
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            ["id", "px"],
            "the header came from the first good frame"
        );
    }
}
