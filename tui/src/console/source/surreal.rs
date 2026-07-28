//! The `surrealdb` driver: run SurrealQL against a SurrealDB server and turn
//! the last result set into a table.
//!
//! **A client, over HTTP — not an embedded engine.** SurrealDB ships a Rust
//! crate that can open a database file in-process, and using it here would be
//! the wrong shape twice over: this crate is deliberately a client of things
//! that run elsewhere (see the architecture note on why it has 219 dependencies
//! and not 594), and an embedded handle cannot be pointed at the database a
//! running server already has open. So this posts to `/sql`, the same way the
//! `http` driver posts to anything else, and needs no new dependency at all.
//!
//! ## The pane below the query shows the RESPONSE
//!
//! `POST /sql` answers with one envelope PER STATEMENT:
//!
//! ```json
//! [ { "time": "1.2ms", "status": "OK",  "result": [ … ] },
//!   { "time": "0.1ms", "status": "ERR", "result": "Parse error: …" } ]
//! ```
//!
//! The driver sends that back VERBATIM, pretty-printed, as a `Note::Said`, and
//! the SOURCE tab draws it under the query box, led by a one-line status. Not a digest of it: a summary is the driver deciding what the
//! operator wanted to know, and the whole point of a query console is that
//! they can see what the database actually said — the timings, the record
//! ids, the error text, in the shape it came in.
//!
//! The LAST successful statement's rows become the table, which is the
//! convention every SQL console uses because the closing `SELECT` is the one
//! you meant.
//!
//! ## Credentials
//!
//! Never written here and never written to a config file. `token` and `pass`
//! go through [`Config::resolve`], so they NAME an environment variable
//! (`"$SURREAL_PASS"`) and an unset one fails visibly rather than sending an
//! empty credential. `user`, `namespace` and `database` are not secrets and are
//! plain config.

use std::time::Duration;

use serde_json::Value;

use super::{Batch, Cancel, Config, DataSource, Note, Sink, SourceError, SourceInfo};
use crate::console::table::Table;
use crate::console::theme::Severity;

/// How long one statement batch may take before it is treated as a failure.
///
/// Longer than the `http` driver's, because a SurrealQL query is the operator's
/// own and may legitimately scan — but still bounded: a server that accepts the
/// connection and never answers would otherwise wedge the driver forever,
/// showing `running` with no rows and no error.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How much of a database's error text is kept. Enough for a parse error to
/// name the token it choked on, short of pasting a stack trace into a one-line
/// log entry.
const ERROR_CHARS: usize = 300;

pub struct SurrealSource {
    cfg: Config,
}

impl SurrealSource {
    pub fn new(cfg: &Config) -> SurrealSource {
        SurrealSource { cfg: cfg.clone() }
    }
}

#[async_trait::async_trait]
impl DataSource for SurrealSource {
    fn describe(&self) -> SourceInfo {
        SourceInfo {
            name: self.cfg.name.clone(),
            // Not knowable until a result arrives — a SurrealQL result set is
            // whatever the query selected.
            columns: Vec::new(),
        }
    }

    async fn run(&mut self, sink: Sink, mut cancel: Cancel) -> Result<(), SourceError> {
        let url = endpoint(&Config::resolve(&self.cfg.dsn)?, &self.cfg.name)?;
        let query = self.cfg.query.trim().to_string();
        if query.is_empty() {
            return Err(SourceError::config(
                "no query configured — write SurrealQL on the SOURCE tab",
            ));
        }
        let ns = self.cfg.namespace.clone();
        let db = self.cfg.database.clone();
        if ns.is_empty() || db.is_empty() {
            return Err(SourceError::config(
                "set both `namespace` and `database` for a surrealdb source",
            ));
        }
        // Resolved ONCE, outside the loop: an unset variable is a configuration
        // error the operator must fix, and re-reading the environment every
        // poll would turn it into a per-poll transient.
        let token = Config::resolve(&self.cfg.token)?;
        let user = self.cfg.user.clone();
        let pass = Config::resolve(&self.cfg.pass)?;

        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(SourceError::transient)?;

        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let mut req = client
                .post(&url)
                .header("Accept", "application/json")
                .header("surreal-ns", &ns)
                .header("surreal-db", &db)
                // The pre-2.0 spelling. Sent alongside the current one because
                // which a server accepts depends on its version, they are
                // ignored when unknown, and a console that works only against
                // the version it was built beside is a console that breaks on
                // upgrade.
                .header("NS", &ns)
                .header("DB", &db)
                .body(query.clone());
            if !token.is_empty() {
                req = req.bearer_auth(&token);
            } else if !user.is_empty() {
                req = req.basic_auth(&user, Some(&pass));
            }

            // RACED against the cancel — see `Cancel::race`. A bare await here
            // leaves the task parked on a stalled server for the full request
            // timeout after the pane that wanted it is gone.
            let Some(sent) = cancel.race(req.send()).await else {
                return Ok(());
            };
            let resp = sent.map_err(SourceError::transient)?;
            let status = resp.status();
            let Some(got) = cancel.race(resp.text()).await else {
                return Ok(());
            };
            let body = got.map_err(SourceError::transient)?;
            if !status.is_success() {
                let detail: String = body.trim().chars().take(ERROR_CHARS).collect();
                return Err(SourceError::Transient(if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {detail}")
                }));
            }
            let value: Value = serde_json::from_str(&body).map_err(|e| {
                let head: String = body.trim_start().chars().take(60).collect();
                SourceError::Transient(format!("response is not JSON ({e}): {head}"))
            })?;

            let Outcome { rows, failed } = read(&value);
            // The response ITSELF, pretty-printed, is what the SOURCE tab draws
            // under the query. Bounded: a SELECT with no LIMIT can answer with
            // megabytes, and the pane shows a screenful.
            // A STATUS line, then the response under it. The status is what
            // the operator reads first — "did that work, and how much came
            // back" — and the body is the answer they came for. Both, because
            // either alone is half the workflow: a status with no body cannot
            // be checked, and a body with no status makes them count records to
            // find out whether it worked.
            sink.offer_note(Note::Said {
                severity: if failed.is_some() {
                    Severity::Error
                } else {
                    Severity::Ok
                },
                text: format!("{}\n{}", status_line(&value), excerpt(&value)),
            });
            // A statement that ERRed is a real failure even though the request
            // was a 200 — SurrealDB reports query errors in the envelope, not
            // in the status code, and treating the 200 as success is how a
            // broken query comes to read as "running" with an empty grid.
            if let Some(err) = failed {
                return Err(SourceError::Transient(err));
            }
            if let Some(rows) = rows {
                let Table { columns, rows } = Table::from_json(&rows);
                // A poll result IS the table — replace, so a record deleted
                // upstream does not live on screen forever.
                if sink.declare(columns) {
                    sink.send(Batch::Replace(rows));
                }
            }

            if !cancel.sleep(self.cfg.every).await {
                return Ok(());
            }
        }
    }
}

/// What one `/sql` response amounted to.
struct Outcome {
    /// The last successful statement's result, if any statement returned one.
    rows: Option<Value>,
    /// The first statement that failed, if one did.
    failed: Option<String>,
}

/// How much of a response is kept for the pane below the query.
///
/// A `SELECT` with no `LIMIT` can answer with megabytes and the pane shows a
/// screenful; keeping the whole thing would put a copy of every poll's payload
/// in the activity ring. Truncation is MARKED, because a response silently cut
/// off mid-record reads as a malformed answer from the database.
const RESPONSE_CHARS: usize = 4_000;

/// The one-line verdict above the response: how many statements ran, how they
/// went, and how long they took.
///
/// `OK · 2 statements · 128 rows · 3.3ms` or `ERR · Parse error: …`. Derived
/// from the same envelopes [`read`] walks, so it cannot disagree with the body
/// printed underneath it.
fn status_line(value: &Value) -> String {
    let statements: Vec<&Value> = match value {
        Value::Array(items) if items.iter().any(is_envelope) => items.iter().collect(),
        Value::Object(_) if is_envelope(value) => vec![value],
        // No envelope to summarise — a bare payload. Say what there is.
        Value::Array(items) => return format!("OK · {} records", items.len()),
        _ => return "OK".to_string(),
    };
    let bad: Vec<&&Value> = statements
        .iter()
        .filter(|st| {
            !st.get("status")
                .and_then(Value::as_str)
                .unwrap_or("OK")
                .eq_ignore_ascii_case("OK")
        })
        .collect();
    if let Some(first) = bad.first() {
        let msg = first
            .get("result")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "failed".into());
        let msg: String = msg.chars().take(ERROR_CHARS).collect();
        return format!("ERR · {} of {} failed · {msg}", bad.len(), statements.len());
    }
    let rows: usize = statements
        .iter()
        .filter_map(|st| st.get("result").and_then(Value::as_array).map(Vec::len))
        .sum();
    let mut parts = vec!["OK".to_string()];
    if statements.len() > 1 {
        parts.push(format!("{} statements", statements.len()));
    }
    parts.push(if rows == 1 {
        "1 row".into()
    } else {
        format!("{rows} rows")
    });
    // The LAST statement's time — the one that produced the table.
    if let Some(t) = statements
        .last()
        .and_then(|st| st.get("time"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        parts.push(t.to_string());
    }
    parts.join(" · ")
}

/// The response as the operator reads it: pretty-printed, and marked if cut.
fn excerpt(value: &Value) -> String {
    let full = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    if full.chars().count() <= RESPONSE_CHARS {
        return full;
    }
    let head: String = full.chars().take(RESPONSE_CHARS).collect();
    format!("{head}\n… response truncated at {RESPONSE_CHARS} characters")
}

/// Read a `/sql` response.
///
/// Deliberately tolerant about the envelope. The documented shape is an array
/// of `{time, status, result}`, but a server version that answers with a bare
/// array of records, or with a single envelope rather than a list of one, is
/// still something an operator can be shown — and a driver that returned
/// "response is not JSON" for a payload it merely did not recognise would be
/// blaming the database for its own narrowness.
///
/// Pure, and separated from the request so the parsing is testable without a
/// server: the envelope handling is the part with the edge cases, and it is
/// exactly the part an HTTP round trip makes awkward to reach.
fn read(value: &Value) -> Outcome {
    let mut out = Outcome {
        rows: None,
        failed: None,
    };
    // A bare array of records — no envelope at all.
    let statements: Vec<&Value> = match value {
        Value::Array(items) if items.iter().any(is_envelope) => items.iter().collect(),
        Value::Object(_) if is_envelope(value) => vec![value],
        other => {
            out.rows = Some(other.clone());
            return out;
        }
    };
    for st in statements {
        let status = st.get("status").and_then(Value::as_str).unwrap_or("OK");
        let result = st.get("result");
        if status.eq_ignore_ascii_case("OK") {
            // The LAST statement that produced rows wins — the closing SELECT
            // is the one the operator meant.
            if let Some(r) = result {
                out.rows = Some(r.clone());
            }
        } else if out.failed.is_none() {
            // The database's own words. `result` carries the message for a
            // failed statement rather than a value.
            let msg = result
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| result.map(std::string::ToString::to_string))
                .unwrap_or_else(|| status.to_string());
            out.failed = Some(msg.chars().take(ERROR_CHARS).collect());
        }
    }
    out
}

/// Whether a value looks like a statement envelope rather than a record.
///
/// `status` is the discriminator, not `time`: a record with a `time` field is
/// ordinary (a trade, a candle, a log line), and treating it as an envelope
/// would silently drop every such table.
fn is_envelope(v: &Value) -> bool {
    v.get("status").and_then(Value::as_str).is_some() && v.get("result").is_some()
}

/// The `/sql` endpoint for a configured base URL.
///
/// Accepts the base (`http://127.0.0.1:8000`) and the full path
/// (`…/sql`) alike, because both are things an operator reasonably writes and
/// silently posting to `…/sql/sql` would 404 with nothing saying why.
fn endpoint(dsn: &str, name: &str) -> Result<String, SourceError> {
    let dsn = dsn.trim().trim_end_matches('/');
    if dsn.is_empty() {
        // NAME THE FILE AND BOTH WAYS OUT. "set `dsn`" is true and useless: it
        // does not say where, and the commonest cause is a placeholder entry an
        // EARLIER BUILD of this console seeded — so an operator reads it as
        // being told to fix something they never wrote.
        return Err(SourceError::config(format!(
            "`{name}`: no server to connect to. Either set `dsn` (and              `namespace`/`database`) for it in console/sources.toml, or delete              that entry and switch the console's own database on with              `[database] enabled = true` in settings.toml"
        )));
    }
    if !dsn.starts_with("http://") && !dsn.starts_with("https://") {
        // A `ws://` DSN is the RPC endpoint, which this driver does not speak.
        // Saying so beats a connection error that reads like the server is down.
        return Err(SourceError::config(format!(
            "`{dsn}` is not an http(s) URL — this driver uses SurrealDB's HTTP API"
        )));
    }
    Ok(if dsn.ends_with("/sql") {
        dsn.to_string()
    } else {
        format!("{dsn}/sql")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(status: &str, time: &str, result: Value) -> Value {
        serde_json::json!({"time": time, "status": status, "result": result})
    }

    #[test]
    fn the_last_successful_statement_is_the_table() {
        let v = Value::Array(vec![
            envelope("OK", "1.1ms", serde_json::json!([{"id": "a"}])),
            envelope("OK", "2.2ms", serde_json::json!([{"id": "b"}, {"id": "c"}])),
        ]);
        let out = read(&v);
        assert!(out.failed.is_none());
        let rows = out.rows.expect("rows");
        assert_eq!(rows.as_array().map(Vec::len), Some(2), "the SECOND result");
        assert_eq!(rows[0]["id"], "b");
    }

    /// The pane under the query shows what the database SAID, verbatim — the
    /// timings and the statuses in the shape they arrived, not a summary of
    /// them. A digest is the driver deciding what the operator wanted to know.
    #[test]
    fn the_response_is_carried_back_whole_and_pretty_printed() {
        let v = Value::Array(vec![
            envelope("OK", "1.1ms", serde_json::json!([{"id": "a"}])),
            envelope("OK", "2.2ms", serde_json::json!([{"id": "b"}])),
        ]);
        let shown = excerpt(&v);
        for needle in ["1.1ms", "2.2ms", "\"status\": \"OK\"", "\"id\": \"a\""] {
            assert!(shown.contains(needle), "{needle} survives: {shown}");
        }
        assert!(shown.contains('\n'), "pretty-printed, not one line: {shown}");
    }

    /// A response bigger than the pane is CUT and says so. Silently truncating
    /// mid-record reads as a malformed answer from the database.
    #[test]
    fn an_enormous_response_is_truncated_and_marked() {
        let rows: Vec<Value> = (0..5_000)
            .map(|i| serde_json::json!({"id": i, "pad": "xxxxxxxxxxxxxxxx"}))
            .collect();
        let shown = excerpt(&envelope("OK", "9ms", Value::Array(rows)));
        assert!(shown.chars().count() < RESPONSE_CHARS + 100, "bounded");
        assert!(shown.contains("truncated"), "and says so: {}", &shown[..80]);
    }

    /// SurrealDB reports a query error inside a 200 response. Reading only the
    /// status code would leave a broken query showing `running` with an empty
    /// grid — the picture the supervisor exists to prevent.
    #[test]
    fn a_failed_statement_inside_a_200_is_still_a_failure() {
        let v = Value::Array(vec![
            envelope("OK", "1.1ms", serde_json::json!([{"id": "a"}])),
            envelope(
                "ERR",
                "0.1ms",
                Value::String("Parse error: unexpected token `FROM`".into()),
            ),
        ]);
        let out = read(&v);
        assert_eq!(
            out.failed.as_deref(),
            Some("Parse error: unexpected token `FROM`"),
            "the database's own words reach the operator"
        );
        // And the operator sees the database's answer whole, error included.
        let shown = excerpt(&v);
        assert!(shown.contains("Parse error"), "{shown}");
        assert!(shown.contains("ERR"), "{shown}");
    }

    /// A record that happens to have a `time` column is DATA, not an envelope.
    /// Discriminating on `time` would silently drop every such table — trades,
    /// candles, log lines, which is most of what this console shows.
    #[test]
    fn records_with_a_time_field_are_rows_and_not_envelopes() {
        let v = serde_json::json!([
            {"time": "09:30:01", "px": 101.5},
            {"time": "09:30:02", "px": 101.75},
        ]);
        let out = read(&v);
        assert!(out.failed.is_none());
        let rows = out.rows.expect("rows");
        assert_eq!(rows.as_array().map(Vec::len), Some(2), "both rows kept");
        assert_eq!(rows[0]["px"], 101.5);
    }

    #[test]
    fn a_single_envelope_is_read_as_one_statement() {
        let out = read(&envelope("OK", "3ms", serde_json::json!([{"id": "a"}])));
        assert!(out.failed.is_none());
        assert_eq!(out.rows.and_then(|r| r.as_array().map(Vec::len)), Some(1));
    }

    /// A statement that returns no list still ran — an `UPDATE` or an `INFO`
    /// reporting a bare object is not a failure.
    #[test]
    fn a_statement_with_a_non_list_result_is_not_a_failure() {
        let out = read(&envelope("OK", "1ms", serde_json::json!({"ns": {}})));
        assert!(out.failed.is_none());
        assert!(out.rows.is_some(), "the object is still the result");
    }

    /// The status line is the first thing the operator reads. It says whether
    /// it worked, how much came back, and how long it took.
    #[test]
    fn the_status_line_says_whether_it_worked_and_how_much_came_back() {
        let one = Value::Array(vec![envelope(
            "OK",
            "1.2ms",
            serde_json::json!([{"id": "a"}, {"id": "b"}]),
        )]);
        assert_eq!(status_line(&one), "OK \u{b7} 2 rows \u{b7} 1.2ms");

        let singular = Value::Array(vec![envelope("OK", "1ms", serde_json::json!([{"id": "a"}]))]);
        assert_eq!(status_line(&singular), "OK \u{b7} 1 row \u{b7} 1ms");

        let many = Value::Array(vec![
            envelope("OK", "1ms", serde_json::json!([{"id": "a"}])),
            envelope("OK", "2ms", serde_json::json!([{"id": "b"}, {"id": "c"}])),
        ]);
        assert_eq!(
            status_line(&many),
            "OK \u{b7} 2 statements \u{b7} 3 rows \u{b7} 2ms",
            "the LAST statement's time — the one that produced the table"
        );
    }

    /// A failure says so in the database's own words, and counts how many
    /// statements went wrong — a five-statement query with one bad line should
    /// not read as wholly broken.
    #[test]
    fn the_status_line_of_a_failure_carries_the_databases_words() {
        let v = Value::Array(vec![
            envelope("OK", "1ms", serde_json::json!([{"id": "a"}])),
            envelope("ERR", "0.1ms", Value::String("Parse error: bad token".into())),
        ]);
        let line = status_line(&v);
        assert!(line.starts_with("ERR \u{b7} 1 of 2 failed"), "{line}");
        assert!(line.contains("Parse error: bad token"), "{line}");
    }

    /// A payload with no envelope at all still gets a status, rather than the
    /// pane leading with a blank line.
    #[test]
    fn a_bare_payload_still_gets_a_status_line() {
        let v = serde_json::json!([{"px": 1}, {"px": 2}]);
        assert_eq!(status_line(&v), "OK \u{b7} 2 records");
    }

    #[test]
    fn the_endpoint_is_derived_once_and_never_doubled() {
        assert_eq!(
            endpoint("http://127.0.0.1:8000", "s").unwrap(),
            "http://127.0.0.1:8000/sql"
        );
        assert_eq!(
            endpoint("http://127.0.0.1:8000/", "s").unwrap(),
            "http://127.0.0.1:8000/sql"
        );
        assert_eq!(
            endpoint("https://db.example.com/sql", "s").unwrap(),
            "https://db.example.com/sql",
            "an operator who wrote the full path does not get /sql/sql"
        );
    }

    /// A `ws://` DSN is the RPC endpoint this driver does not speak. Saying so
    /// beats a connection error that reads like the server is down.
    #[test]
    fn a_websocket_dsn_is_refused_by_name() {
        let e = endpoint("ws://127.0.0.1:8000/rpc", "s").unwrap_err();
        assert!(!e.retryable(), "a wrong URL is not fixed by retrying");
        assert!(e.to_string().contains("HTTP API"), "{e}");
    }

    /// An empty `dsn` names the SOURCE, the FILE, and both ways out. "set
    /// `dsn`" alone does not say where — and the commonest cause is a
    /// placeholder an earlier build of this console seeded, so an operator
    /// reads the bare version as being told to fix something they never wrote.
    #[test]
    fn an_empty_dsn_says_where_to_set_it_and_what_the_alternative_is() {
        let e = endpoint("   ", "SurrealDB").unwrap_err();
        let m = e.to_string();
        assert!(m.contains("SurrealDB"), "which source: {m}");
        assert!(m.contains("sources.toml"), "which file: {m}");
        assert!(m.contains("settings.toml"), "and the other way out: {m}");
        assert!(!e.retryable(), "retrying cannot supply a URL");
    }

    /// A source with no namespace, no database or no query fails as a CONFIG
    /// error — the supervisor must not back off and retry something only the
    /// operator can fix.
    #[tokio::test]
    async fn missing_configuration_fails_without_retrying() {
        use crate::console::source::{Cancel, SINK_CAPACITY};
        let mut cfg = Config::new("surreal", "surrealdb");
        cfg.dsn = "http://127.0.0.1:8000".into();
        // No query.
        let mut src = SurrealSource::new(&cfg);
        let (tx, _rx) = tokio::sync::mpsc::channel(SINK_CAPACITY);
        let sink = Sink::new(tx, std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)));
        let (_keep, rx) = tokio::sync::watch::channel(false);
        let err = src
            .run(sink, Cancel::new(rx))
            .await
            .expect_err("no query is an error");
        assert!(!err.retryable(), "retrying cannot supply a query");
        assert!(err.to_string().contains("query"), "{err}");
    }
}

#[cfg(test)]
mod live {
    //! Drives the real driver against a real SurrealDB, when one is listening.
    //!
    //! IGNORED by default — it needs a server, and a test that fails on a
    //! machine without one teaches people to ignore failures. Run it with a
    //! `surreal start --unauthenticated --bind 127.0.0.1:8000 memory` up:
    //!
    //! ```text
    //! cargo test --lib surreal::live -- --ignored --nocapture
    //! ```
    //!
    //! What it is FOR: every other test here parses a payload I wrote. This one
    //! parses a payload SurrealDB wrote, which is the only way to find out that
    //! its envelope carries `details`/`kind`/`type` fields alongside
    //! `time`/`status`/`result` — `is_envelope` has to tolerate that, and would
    //! not have been tested against it otherwise.
    use super::*;
    use crate::console::source::{Cancel, DataSource, Sink, SINK_CAPACITY};


    /// **It RE-RUNS on the interval**, without anyone pressing anything.
    ///
    /// A poller is a claim about time, and the one way to check it is to change
    /// the world underneath a running driver and wait. This inserts a row
    /// between two polls and asserts the second batch sees it — so a driver
    /// that fetched once and slept forever, or that cached, fails here and
    /// nowhere else.
    #[tokio::test]
    #[ignore = "needs a SurrealDB on 127.0.0.1:8000"]
    async fn the_driver_polls_again_on_its_interval_and_sees_new_rows() {
        let sql = |q: &str| {
            reqwest::Client::new()
                .post("http://127.0.0.1:8000/sql")
                .header("Accept", "application/json")
                .header("surreal-ns", "quant")
                .header("surreal-db", "poll")
                .body(q.to_string())
                .send()
        };
        // A table of this test's own, so it cannot be perturbed by another.
        let _ = sql("REMOVE TABLE tick; CREATE tick:1 SET n=1;").await;

        let mut cfg = Config::new("poll", "surrealdb");
        cfg.dsn = "http://127.0.0.1:8000".into();
        cfg.namespace = "quant".into();
        cfg.database = "poll".into();
        cfg.query = "SELECT n FROM tick;".into();
        cfg.every = std::time::Duration::from_secs(1);

        let (tx, mut rx) = tokio::sync::mpsc::channel(super::super::SINK_CAPACITY);
        let sink = Sink::new(tx, std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)));
        let (stop, cancel_rx) = tokio::sync::watch::channel(false);
        let mut src = SurrealSource::new(&cfg);
        let run = tokio::spawn(async move { src.run(sink, Cancel::new(cancel_rx)).await });

        // Batch sizes, in order. Real time, not tokio's paused clock: the
        // driver sleeps on a real timer and the server is a real process.
        let mut seen: Vec<usize> = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut added = false;
        while std::time::Instant::now() < deadline && seen.len() < 2 {
            let Ok(Some(ev)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await
            else {
                break;
            };
            if let super::super::Event::Rows(b) = ev {
                seen.push(b.rows().len());
                if !added {
                    // Change the world between polls.
                    let _ = sql("CREATE tick:2 SET n=2;").await;
                    added = true;
                }
            }
        }
        let _ = stop.send(true);
        let _ = run.await;

        assert!(
            seen.len() >= 2,
            "it polled more than once without being asked: {seen:?}"
        );
        assert!(
            seen[1] > seen[0],
            "and the second poll saw the row inserted after the first: {seen:?}"
        );
    }

    #[tokio::test]
    #[ignore = "needs a SurrealDB on 127.0.0.1:8000"]
    async fn a_real_server_answers_and_the_rows_become_a_table() {
        let mut cfg = Config::new("live", "surrealdb");
        cfg.dsn = "http://127.0.0.1:8000".into();
        cfg.namespace = "quant".into();
        cfg.database = "console".into();
        cfg.query = "SELECT sym, px, qty, side FROM trade ORDER BY px DESC;".into();
        cfg.every = std::time::Duration::from_secs(3600);

        let (tx, mut rx) = tokio::sync::mpsc::channel(SINK_CAPACITY);
        let sink = Sink::new(tx, std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)));
        let (stop, cancel_rx) = tokio::sync::watch::channel(false);
        let mut src = SurrealSource::new(&cfg);
        let run = tokio::spawn(async move { src.run(sink, Cancel::new(cancel_rx)).await });

        let mut columns = Vec::new();
        let mut rows = Vec::new();
        let mut said = Vec::new();
        // One poll's worth: the columns, the rows, and what the driver said.
        for _ in 0..8 {
            match tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await {
                Ok(Some(crate::console::source::Event::Columns(c))) => columns = c,
                Ok(Some(crate::console::source::Event::Rows(b))) => {
                    rows = b.rows().to_vec();
                }
                Ok(Some(crate::console::source::Event::Note(Note::Said { text, .. }))) => {
                    said.push(text);
                }
                Ok(Some(_)) => {}
                _ => break,
            }
            if !rows.is_empty() && !said.is_empty() {
                break;
            }
        }
        let _ = stop.send(true);
        let _ = run.await;

        let names: Vec<&str> = columns.iter().map(|c| c.key.as_str()).collect();
        println!("columns: {names:?}");
        println!("rows:    {}", rows.len());
        for r in &rows {
            let cells: Vec<&str> = r.cells.iter().map(|c| c.text.as_str()).collect();
            println!("  {cells:?}");
        }
        println!("said:\n{}", said.join("\n"));

        assert!(!rows.is_empty(), "the server's rows reached the table");
        for want in ["sym", "px", "qty", "side"] {
            assert!(names.contains(&want), "column {want} in {names:?}");
        }
        // The RESPONSE pane's content: a status line, then what the database
        // actually sent — including the envelope fields this driver does not
        // itself produce and therefore could not have invented.
        let response = said.join("\n");
        assert!(response.contains("OK \u{b7}"), "a status line: {response}");
        assert!(response.contains("\"status\""), "and the raw envelope");
    }
}
