//! InfluxDB egress — push time-series telemetry OUT to an InfluxDB v2 bucket.
//!
//! A monitoring sink, not a system of record. The catalogue (Parquet) and the
//! event store (SQLite/Postgres) hold the exact, durable money path; this plugin
//! mirrors live telemetry — equity, cash, position, fills — into InfluxDB so an
//! operator can watch bots in Grafana. Field values are written as f64 line
//! protocol, which is InfluxDB's native numeric type; that is fine for a
//! dashboard and never feeds back into a decision.
//!
//! Two rules, shared with the notifier egress:
//! 1. **Never block or fail the loop.** Writing is best-effort and off the hot
//!    path; a slow or dead InfluxDB slows nothing and drops points with a warning
//!    rather than stalling the engine.
//! 2. **Never hold a secret in config.** The write token is read by name from
//!    `QUANT_INFLUXDB_TOKEN` at wiring time — never from `config.toml`/`conf.d`,
//!    which are safe to paste into an issue.

use chrono::{DateTime, Utc};

use crate::core::{Error, Result};

/// One InfluxDB line-protocol point: a measurement, tags, fields, and a time.
///
/// Tags are indexed strings (symbol, side, run id); fields are the values
/// (equity, price, qty). At least one field is required for a valid point.
#[derive(Debug, Clone)]
pub struct Point {
    measurement: String,
    tags: Vec<(String, String)>,
    fields: Vec<(String, FieldValue)>,
    ts: DateTime<Utc>,
}

/// A line-protocol field value. Numbers are written as f64 (InfluxDB's native
/// numeric); strings are quoted and escaped.
#[derive(Debug, Clone)]
pub enum FieldValue {
    Float(f64),
    Int(i64),
    Str(String),
    Bool(bool),
}

impl Point {
    /// Start a point for `measurement` stamped at `ts`.
    pub fn new(measurement: impl Into<String>, ts: DateTime<Utc>) -> Self {
        Point {
            measurement: measurement.into(),
            tags: Vec::new(),
            fields: Vec::new(),
            ts,
        }
    }

    /// Add an indexed tag (a string dimension: symbol, side, run id).
    pub fn tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.push((key.into(), value.into()));
        self
    }

    /// Add a floating-point field (the common case: equity, price, qty).
    ///
    /// A NON-FINITE value (NaN/±inf) is DROPPED rather than added: `NaN`/`inf` are
    /// invalid line protocol, and InfluxDB rejects the ENTIRE write body for one
    /// bad field — which, because [`super::TelemetryBus`] coalesces up to
    /// `MAX_BATCH` points per request, would silently lose hundreds of good points
    /// for a single degenerate mark (a `x/0` net-target, a Decimal→f64 overflow).
    /// Dropping just the bad field keeps the point (with its other fields) and the
    /// batch valid.
    pub fn field_f64(mut self, key: impl Into<String>, value: f64) -> Self {
        if value.is_finite() {
            self.fields.push((key.into(), FieldValue::Float(value)));
        }
        self
    }

    /// Add an integer field.
    pub fn field_i64(mut self, key: impl Into<String>, value: i64) -> Self {
        self.fields.push((key.into(), FieldValue::Int(value)));
        self
    }

    /// Add a string field (a value, not an indexed tag).
    pub fn field_str(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.fields
            .push((key.into(), FieldValue::Str(value.into())));
        self
    }

    /// Whether the point is renderable line protocol at all. A point is skipped
    /// by the encoder — never sent — unless it has a non-empty measurement AND at
    /// least one field with a non-empty key. Either omission produces a line
    /// (`" field=1 <ts>"` for an empty measurement, `=1` for an empty field key)
    /// that InfluxDB rejects, and because points are coalesced into one write, a
    /// single bad point would take the whole batch (up to MAX_BATCH) down — the
    /// exact silent-data-loss mode the tag/non-finite guards exist to prevent.
    /// `to_line` additionally drops the empty-key fields, so a point that still
    /// has a good field survives with just that field.
    fn is_valid(&self) -> bool {
        !self.measurement.is_empty() && self.fields.iter().any(|(k, _)| !k.is_empty())
    }

    /// Render this point as one line of InfluxDB line protocol at second
    /// precision: `measurement,tag=v field=v <unix_seconds>`. Tag/field keys and
    /// tag values escape `,`, `=`, and space; the measurement escapes `,` and
    /// space; string field values are quoted with `"`/`\` escaped.
    fn to_line(&self) -> String {
        let mut line = escape_key(&self.measurement, false);
        for (k, v) in &self.tags {
            // A tag with an empty key or value is invalid line protocol — skip it
            // rather than emit a broken line the whole batch would be rejected for.
            if k.is_empty() || v.is_empty() {
                continue;
            }
            line.push(',');
            line.push_str(&escape_key(k, true));
            line.push('=');
            line.push_str(&escape_key(v, true));
        }
        line.push(' ');
        let fields: Vec<String> = self
            .fields
            .iter()
            // Skip an empty field key for the same reason an empty tag key is
            // skipped: `=1` is not valid line protocol and would sink the batch.
            // `is_valid` has already guaranteed at least one good field remains.
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, v)| format!("{}={}", escape_key(k, true), render_field(v)))
            .collect();
        line.push_str(&fields.join(","));
        line.push(' ');
        line.push_str(&self.ts.timestamp().to_string());
        line
    }
}

/// Escape a measurement (`with_equals=false`) or a tag/field key or tag value
/// (`with_equals=true`) for line protocol.
///
/// Escapes `,` and space always, `=` for the key/tag case, and — critically — a
/// backslash (a trailing `\` in a value would otherwise escape the delimiter that
/// follows, merging two tags) and any CR/LF (a raw newline splits the line,
/// injecting or corrupting a point). A venue symbol or operator bot-name is
/// untrusted input, so these must not reach the wire unescaped.
fn escape_key(s: &str, with_equals: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            // A literal newline has no line-protocol escape and would break the
            // record, so it becomes a space — which must itself be ESCAPED:
            // match arms are exclusive, so a raw space here would never reach
            // the escape arm below and would split the key, making InfluxDB
            // reject the entire batch (up to MAX_BATCH points) with a 400.
            '\n' | '\r' => {
                out.push('\\');
                out.push(' ');
            }
            '\\' | ',' | ' ' => {
                out.push('\\');
                out.push(c);
            }
            '=' if with_equals => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Render a field value: numbers bare (ints get the `i` suffix), strings quoted
/// with `"` and `\` escaped, bools as `true`/`false`. A non-finite float cannot
/// occur here — [`Point::field_f64`] drops it before it becomes a field.
fn render_field(v: &FieldValue) -> String {
    match v {
        FieldValue::Float(f) => format!("{f}"),
        FieldValue::Int(i) => format!("{i}i"),
        FieldValue::Bool(b) => b.to_string(),
        FieldValue::Str(s) => {
            // A raw newline in a string field terminates the record; neutralize it
            // along with the quote/backslash escapes.
            let escaped = s
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace(['\n', '\r'], " ");
            format!("\"{escaped}\"")
        }
    }
}

/// Encode a batch of points into a line-protocol body (one line per point),
/// skipping any point with no fields. Returns `None` if nothing is left to send.
pub fn encode_batch(points: &[Point]) -> Option<String> {
    let body: Vec<String> = points
        .iter()
        .filter(|p| p.is_valid())
        .map(|p| p.to_line())
        .collect();
    if body.is_empty() {
        None
    } else {
        Some(body.join("\n"))
    }
}

/// Writes points to an InfluxDB v2 bucket via the `/api/v2/write` HTTP API.
///
/// Best-effort by contract: `write` returns an error the caller logs and moves
/// past — it never panics, so a dead InfluxDB cannot stall a drain worker or the
/// loop. The token is supplied at construction (read from `QUANT_INFLUXDB_TOKEN`
/// by the wiring, never stored in config).
pub struct InfluxDbEgress {
    base: String,
    org: String,
    bucket: String,
    token: String,
    http: reqwest::Client,
}

impl InfluxDbEgress {
    /// `base` is the server root (e.g. `http://localhost:8086`); `token` is the
    /// v2 API write token, read by name from the environment by the caller.
    pub fn new(
        base: impl Into<String>,
        org: impl Into<String>,
        bucket: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
            // A short timeout: a slow InfluxDB must not tie up the drain worker,
            // and a dropped batch beats a wedged queue.
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("reqwest client builds with valid settings");
        InfluxDbEgress {
            base: base.into(),
            org: org.into(),
            bucket: bucket.into(),
            token: token.into(),
            http,
        }
    }

    /// Write a batch of points. A batch with no valid points is a no-op (`Ok`).
    /// A transport failure is `VenueUnavailable`; a non-2xx is `VenueRejected`
    /// carrying the status and body — both returned, never panicked.
    pub async fn write(&self, points: &[Point]) -> Result<()> {
        let Some(body) = encode_batch(points) else {
            return Ok(());
        };
        // Build the write URL with properly-encoded query params (org/bucket are
        // operator strings that may need escaping).
        let url = reqwest::Url::parse_with_params(
            &format!("{}/api/v2/write", self.base),
            &[
                ("org", self.org.as_str()),
                ("bucket", self.bucket.as_str()),
                ("precision", "s"),
            ],
        )
        .map_err(|e| Error::VenueUnavailable(format!("influxdb url: {e}")))?;

        let resp = crate::observability::timed_call("influxdb", "write", async {
            self.http
                .post(url)
                .header("Authorization", format!("Token {}", self.token))
                .header("Content-Type", "text/plain; charset=utf-8")
                .body(body)
                .send()
                .await
        })
        .await
        .map_err(|e| Error::VenueUnavailable(format!("influxdb write failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::VenueRejected { status, body });
        }
        Ok(())
    }
}

/// The non-blocking entry point the money-path loop uses to export telemetry.
///
/// `record` never awaits and never fails — it `try_send`s a point onto a bounded
/// queue and, if the queue is full, **drops the point with a warning**. That is
/// the same trade the notifier bus makes: a burst of telemetry must never apply
/// backpressure to trading. A background worker drains the queue, batches all
/// immediately-available points, and writes them in one request.
pub struct TelemetryBus {
    tx: tokio::sync::mpsc::Sender<Point>,
}

/// The most points the worker coalesces into a single write, bounding one
/// request's body and latency under a burst.
const MAX_BATCH: usize = 500;

impl TelemetryBus {
    /// Create the bus and the worker future that drains it into `sink`. The
    /// caller spawns the worker; keeping it un-spawned means constructing a bus
    /// needs no runtime, so ownership is explicit and it stays testable.
    pub fn new(
        sink: InfluxDbEgress,
        capacity: usize,
    ) -> (Self, impl std::future::Future<Output = ()>) {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Point>(capacity.max(1));
        let worker = async move {
            while let Some(first) = rx.recv().await {
                // Coalesce everything already queued into one write.
                let mut batch = vec![first];
                while batch.len() < MAX_BATCH {
                    match rx.try_recv() {
                        Ok(p) => batch.push(p),
                        Err(_) => break,
                    }
                }
                if let Err(e) = sink.write(&batch).await {
                    tracing::warn!(
                        points = batch.len(),
                        "influxdb telemetry write failed; dropping batch: {e}"
                    );
                }
            }
        };
        (TelemetryBus { tx }, worker)
    }

    /// Enqueue a point. Returns `false` if the queue was full or the worker is
    /// gone and the point was dropped — advisory; the caller has been warned and
    /// there is nothing useful it can do, so it never blocks the loop.
    pub fn record(&self, point: Point) -> bool {
        match self.tx.try_send(point) {
            Ok(()) => true,
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    "telemetry queue full; dropping point rather than blocking the loop"
                );
                false
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts() -> DateTime<Utc> {
        DateTime::from_timestamp(1_704_117_600, 0).unwrap()
    }

    #[test]
    fn a_point_renders_line_protocol_with_tags_fields_and_seconds() {
        let p = Point::new("equity", ts())
            .tag("run", "job_1")
            .tag("symbol", "BTC-USD")
            .field_f64("equity", 10_250.5)
            .field_f64("cash", 250.0);
        assert_eq!(
            p.to_line(),
            "equity,run=job_1,symbol=BTC-USD equity=10250.5,cash=250 1704117600"
        );
    }

    #[test]
    fn keys_tags_and_string_fields_are_escaped() {
        let p = Point::new("m x", ts())
            .tag("a b", "c,d")
            .field_str("note", r#"a "quote" and \ slash"#)
            .field_i64("n", 3);
        // Measurement space escaped; tag key space + tag value comma escaped;
        // string field quoted with " and \ escaped; int gets the `i` suffix.
        assert_eq!(
            p.to_line(),
            r#"m\ x,a\ b=c\,d note="a \"quote\" and \\ slash",n=3i 1704117600"#
        );
    }

    #[test]
    fn a_newline_in_a_key_becomes_an_escaped_space() {
        // A raw space here would split the key and make InfluxDB reject the
        // WHOLE batch (up to MAX_BATCH points) with a 400 — the newline
        // replacement must be escaped like any other space.
        let p = Point::new("m", ts())
            .tag("bot", "alpha\nv2")
            .field_i64("n", 1);
        let line = p.to_line();
        assert_eq!(line, r"m,bot=alpha\ v2 n=1i 1704117600");
        assert!(!line.contains('\n'), "no raw newline: {line:?}");
        // The tag section (between the measurement and the first unescaped
        // space) must contain no UNESCAPED space, or the line is malformed.
        let tags = line.split(" n=1i").next().unwrap();
        let mut prev = '\0';
        for c in tags.chars() {
            assert!(c != ' ' || prev == '\\', "unescaped space in key: {line:?}");
            prev = c;
        }
    }

    #[test]
    fn a_point_with_no_fields_is_skipped_by_the_encoder() {
        let empty = Point::new("equity", ts()).tag("run", "j1");
        let good = Point::new("equity", ts()).field_f64("equity", 1.0);
        // The invalid point is dropped; only the valid line is encoded.
        let body = encode_batch(&[empty.clone(), good]).unwrap();
        assert_eq!(body, "equity equity=1 1704117600");
        // A batch of only-invalid points encodes to nothing at all.
        assert!(encode_batch(&[empty]).is_none());
    }

    #[test]
    fn a_non_finite_float_field_is_dropped_not_written() {
        // A NaN/inf field would make the whole write body invalid — InfluxDB
        // rejects the entire batch. It is dropped; the point's other field remains.
        let p = Point::new("m", ts())
            .field_f64("bad", f64::NAN)
            .field_f64("worse", f64::INFINITY)
            .field_f64("ok", 2.5);
        assert_eq!(
            p.to_line(),
            "m ok=2.5 1704117600",
            "only the finite field is written"
        );
        // A point whose ONLY field was non-finite has no fields → skipped.
        let all_bad = Point::new("m", ts()).field_f64("x", f64::NAN);
        assert!(encode_batch(&[all_bad]).is_none());
    }

    #[test]
    fn a_backslash_or_newline_in_a_tag_or_field_cannot_break_the_line() {
        // A trailing backslash would escape the following delimiter (merging tags);
        // a newline would split the record and inject a fabricated point.
        let p = Point::new("m", ts())
            .tag("sym", "BTC\\")
            .tag("evil", "x\ny=z")
            .field_str("note", "line1\nline2")
            .field_f64("f", 1.0);
        let line = p.to_line();
        assert_eq!(
            line.lines().count(),
            1,
            "still exactly one line — no injection"
        );
        assert!(
            line.contains(r"sym=BTC\\"),
            "trailing backslash escaped: {line}"
        );
        assert!(!line.contains('\n'), "no raw newline reaches the wire");
    }

    #[test]
    fn an_empty_tag_key_or_value_is_dropped_not_emitted() {
        let p = Point::new("m", ts())
            .tag("", "v")
            .tag("k", "")
            .tag("ok", "yes")
            .field_f64("f", 1.0);
        assert_eq!(p.to_line(), "m,ok=yes f=1 1704117600");
    }

    #[test]
    fn an_empty_field_key_is_dropped_but_a_good_field_survives() {
        // `=1` is not valid line protocol; the empty-key field must be dropped
        // while the good field still renders, so the point is not lost wholesale.
        let p = Point::new("m", ts())
            .field_f64("", 9.9)
            .field_f64("ok", 1.0);
        assert_eq!(p.to_line(), "m ok=1 1704117600");
    }

    #[test]
    fn a_point_with_no_valid_field_key_or_no_measurement_cannot_poison_the_batch() {
        // Each of these renders a line InfluxDB rejects, and one bad point in a
        // coalesced write sinks the whole batch. The encoder must skip them while
        // still emitting the sibling good point.
        let only_empty_key = Point::new("m", ts()).field_f64("", 9.9);
        let empty_measurement = Point::new("", ts()).field_f64("f", 1.0);
        let good = Point::new("m", ts()).field_f64("f", 2.0);

        assert!(!only_empty_key.is_valid(), "no non-empty field key");
        assert!(!empty_measurement.is_valid(), "no measurement");
        assert!(good.is_valid());

        let body = encode_batch(&[only_empty_key, empty_measurement, good])
            .expect("the good point still produces a batch");
        assert_eq!(
            body, "m f=2 1704117600",
            "only the good point reaches the wire — the batch is not poisoned"
        );
    }

    // -- the delivered write, against a mock InfluxDB (wiremock) ---------------
    use wiremock::matchers::{body_string_contains, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn a_batch_is_written_to_the_v2_api_with_auth_and_precision() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/write"))
            .and(query_param("org", "my-org"))
            .and(query_param("bucket", "my-bucket"))
            .and(query_param("precision", "s"))
            .and(header("authorization", "Token secret-token"))
            .and(body_string_contains("equity,symbol=BTC-USD equity=100"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let sink = InfluxDbEgress::new(server.uri(), "my-org", "my-bucket", "secret-token");
        let p = Point::new("equity", ts())
            .tag("symbol", "BTC-USD")
            .field_f64("equity", 100.0);
        sink.write(&[p]).await.expect("a 2xx must accept the batch");
    }

    #[tokio::test]
    async fn an_empty_batch_makes_no_request() {
        // No mock mounted: if write hit the network it would error, but an
        // all-invalid batch must short-circuit to Ok without any request.
        let sink = InfluxDbEgress::new("http://127.0.0.1:1", "o", "b", "t");
        let empty = Point::new("equity", ts()).tag("run", "j1"); // no fields
        sink.write(&[empty]).await.expect("empty batch is a no-op");
    }

    #[tokio::test]
    async fn a_non_2xx_is_a_rejection_with_status_and_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/write"))
            .respond_with(ResponseTemplate::new(422).set_body_string("unparseable points"))
            .mount(&server)
            .await;
        let sink = InfluxDbEgress::new(server.uri(), "o", "b", "t");
        let p = Point::new("equity", ts()).field_f64("equity", 1.0);
        match sink.write(&[p]).await.unwrap_err() {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 422);
                assert!(body.contains("unparseable points"), "body: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_unreachable_server_is_venue_unavailable() {
        let sink = InfluxDbEgress::new("http://127.0.0.1:1", "o", "b", "t");
        let p = Point::new("equity", ts()).field_f64("equity", 1.0);
        match sink.write(&[p]).await.unwrap_err() {
            Error::VenueUnavailable(msg) => assert!(msg.contains("influxdb write failed")),
            other => panic!("expected VenueUnavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_bus_coalesces_queued_points_into_one_write() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/write"))
            .and(body_string_contains("a value=1"))
            .and(body_string_contains("b value=2"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1) // BOTH points arrive in a single request
            .mount(&server)
            .await;

        let sink = InfluxDbEgress::new(server.uri(), "o", "b", "t");
        let (bus, worker) = TelemetryBus::new(sink, 16);
        // Queue both before the worker runs so they are coalesced into one batch.
        assert!(bus.record(Point::new("a", ts()).field_f64("value", 1.0)));
        assert!(bus.record(Point::new("b", ts()).field_f64("value", 2.0)));
        drop(bus); // close the channel so the worker drains, writes, and exits
        worker.await;
        // The server's expect(1) is verified on drop.
    }

    #[tokio::test]
    async fn record_drops_rather_than_blocks_when_the_queue_is_full() {
        // No worker is spawned, so nothing drains the bounded queue.
        let sink = InfluxDbEgress::new("http://127.0.0.1:1", "o", "b", "t");
        let (bus, _worker) = TelemetryBus::new(sink, 1);
        assert!(
            bus.record(Point::new("m", ts()).field_f64("v", 1.0)),
            "the first point fits"
        );
        assert!(
            !bus.record(Point::new("m", ts()).field_f64("v", 2.0)),
            "a full queue drops the point instead of blocking"
        );
    }
}
