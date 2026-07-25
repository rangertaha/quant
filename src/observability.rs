//! Engine metrics — the money-path counters, gated by config.
//!
//! Off by default and near-zero-cost when off: every helper early-returns after
//! a single relaxed `AtomicBool` load (a cheap, inlined branch), and even when
//! enabled `metrics::counter!` is a no-op unless a recorder is installed. `main`
//! flips the flag when `[observability].metrics = true`, and `serve` then
//! installs a Prometheus recorder ([`install_prometheus`]) and serves the
//! snapshot at an authenticated `GET /metrics`. A one-shot CLI command enables
//! the counters but installs no recorder (nothing to scrape a process that
//! exits), so its counters stay no-ops — correct, not a gap.
//!
//! Counters (all monotonic):
//! - `quant.orders.proposed` — orders entering the risk gate
//! - `quant.orders.approved` — verdict Allow or Reduce
//! - `quant.orders.rejected` `{code=RISK.*}` — verdict Reject, by reason code
//! - `quant.fills` — broker fills applied
//! - `quant.feed.items` `{venue}` — market-data items delivered by a live feed
//! - `quant.feed.disconnects` `{venue, reason}` — feed sessions ending, where
//!   `reason=stalled` means the idle bound fired on a silent/half-open socket
//!
//! Instrumented at the risk gate ([`crate::engine::risk::Gate::evaluate`]) — the
//! single choke point every money path funnels through — at fill application,
//! and in the feed reconnect wrapper
//! ([`crate::plugins::ingress::data_source::stream_trades_resilient`]). The feed
//! counters exist because a stalled feed is otherwise invisible outside the log:
//! `disconnects{reason="stalled"}` rising, or `items` flatlining, is the signal
//! that the engine is deciding on a frozen price.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Where the central log file lives by default: `<data_dir>/logs/quant.log`.
/// One file for every command and the server, so troubleshooting means reading
/// one place rather than reconstructing what each process printed to its own
/// terminal.
pub fn default_log_file(data_dir: Option<PathBuf>) -> PathBuf {
    crate::paths::data_dir(data_dir)
        .join("logs")
        .join("quant.log")
}

/// Resolve the tracing filter from the layered sources, highest priority first:
/// an explicit `--log-level` (or `-v`), then `[observability].log_level` from
/// the config file, then the `QUANT_LOG` environment variable, then the default.
///
/// Accepts either a bare level (`debug`) — expanded to `quant=debug` so a bare
/// level does not turn on every dependency's logging — or a full
/// `EnvFilter` directive (`quant=debug,tower_http=warn`) for fine control.
pub fn resolve_filter(cli: Option<&str>, config: Option<&str>) -> String {
    // Filter empties per-source, not after `.or`: an empty `--log-level ""`
    // means "not set here", so it must fall through to the config value rather
    // than swallow it.
    let pick = cli
        .filter(|s| !s.trim().is_empty())
        .or_else(|| config.filter(|s| !s.trim().is_empty()));
    if let Some(s) = pick {
        return expand_bare_level(s);
    }
    match std::env::var("QUANT_LOG") {
        Ok(s) if !s.is_empty() => expand_bare_level(&s),
        _ => "quant=info".to_string(),
    }
}

/// `debug` → `quant=debug`; anything containing `=` or `,` is already a
/// directive and passes through untouched.
fn expand_bare_level(s: &str) -> String {
    let t = s.trim();
    if t.contains('=') || t.contains(',') {
        return t.to_string();
    }
    match t.to_ascii_lowercase().as_str() {
        "trace" | "debug" | "info" | "warn" | "error" | "off" => {
            format!("quant={}", t.to_ascii_lowercase())
        }
        other => other.to_string(),
    }
}

/// How many pending log records may queue for the writer thread. Bounds memory
/// when the disk cannot keep up; beyond it records are dropped and counted
/// rather than blocking the thread that logged.
const LOG_QUEUE_CAP: usize = 16_384;

/// A **non-blocking** sink for the file log layer.
///
/// This exists so observability cannot interfere with the system it observes:
/// `fmt::layer().with_writer(File)` writes SYNCHRONOUSLY on whichever thread
/// emitted the record, so a `debug!` on the money path or in a feed loop would
/// perform disk I/O on a tokio worker — and a slow or full disk would stall the
/// dataflow itself. Here `write` only hands bytes to a channel; a dedicated
/// thread owns the file. A backed-up disk costs dropped log lines, never a
/// stalled engine.
#[derive(Clone)]
pub struct LogSink {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // try_send, never send: blocking here would defeat the entire point.
        if self.tx.try_send(buf.to_vec()).is_err() {
            self.dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(()) // the writer thread flushes when its queue goes idle
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = LogSink;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Joins the log-writer thread on drop so buffered records reach the file
/// before the process exits. Hold it for the lifetime of the program.
pub struct LogGuard {
    sink: Option<LogSink>,
    /// Told to the writer thread explicitly. Channel disconnect CANNOT be the
    /// stop condition: the sink is cloned into the global tracing subscriber,
    /// which is a process-lifetime static and is never dropped, so a sender
    /// always outlives this guard and `recv()` would block forever. That is a
    /// process that will not exit — which is exactly what it did.
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if let Some(sink) = self.sink.take() {
            let dropped = sink.dropped.load(std::sync::atomic::Ordering::Relaxed);
            if dropped > 0 {
                // NOT via tracing: logging about the logger would re-enter it.
                eprintln!("⚠ {dropped} log record(s) dropped (log writer fell behind)");
            }
            drop(sink); // release this guard's own sender
        }
        // Ask the thread to stop, then wait for it. It polls the flag, so this
        // returns within one poll interval whether or not any other sender is
        // still alive.
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Start the log-writer thread that owns `file`, returning the non-blocking
/// sink to install as the layer's writer plus a guard that flushes on exit.
/// How often the writer thread checks whether it has been told to stop. Bounds
/// how long process exit can wait on it.
const STOP_POLL: std::time::Duration = std::time::Duration::from_millis(100);

pub fn spawn_log_writer(file: std::fs::File) -> (LogSink, LogGuard) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(LOG_QUEUE_CAP);
    let dropped = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_w = std::sync::Arc::clone(&stop);
    let join = std::thread::Builder::new()
        .name("quant-log".into())
        .spawn(move || {
            use std::io::Write as _;
            let mut out = std::io::BufWriter::new(file);
            // Batch under load, flush when idle — the file must stay readable
            // live (tail -f) without a write syscall per record.
            //
            // `recv_timeout`, not `recv`: the stop flag has to be noticed even
            // when no record ever arrives again, and a blocking `recv` would
            // wait on a sender that outlives the process's interest in logging.
            loop {
                match rx.recv_timeout(STOP_POLL) {
                    Ok(first) => {
                        let _ = out.write_all(&first);
                        while let Ok(next) = rx.try_recv() {
                            let _ = out.write_all(&next);
                        }
                        let _ = out.flush();
                        if stop_w.load(std::sync::atomic::Ordering::Acquire) {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if stop_w.load(std::sync::atomic::Ordering::Acquire) {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            // Whatever was queued when the stop arrived still belongs in the
            // file: shutting down is not a reason to lose the last records,
            // which are usually the interesting ones.
            while let Ok(next) = rx.try_recv() {
                let _ = out.write_all(&next);
            }
            let _ = out.flush();
        })
        .ok();
    let sink = LogSink {
        tx,
        dropped: dropped.clone(),
    };
    let guard = LogGuard {
        sink: Some(sink.clone()),
        stop,
        join,
    };
    (sink, guard)
}

/// Open the central log file for appending, creating its directory. Returns
/// `None` (and warns on stderr) when it cannot be opened — logging to the
/// terminal must never be lost because a log FILE is unavailable.
pub fn open_log_file(path: &Path) -> Option<std::fs::File> {
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            eprintln!("⚠ log file {}: {e} — file logging disabled", path.display());
            return None;
        }
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("⚠ log file {}: {e} — file logging disabled", path.display());
            None
        }
    }
}

/// Turn the counters on. Called once from `main` when config enables metrics.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Whether the counters are live. Cheap — one relaxed atomic load.
#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Install the Prometheus recorder as the process-wide metrics recorder and
/// return a handle that renders the current snapshot in the text exposition
/// format (what `GET /metrics` returns).
///
/// Call ONCE, at `serve` startup, only when metrics are enabled: it sets the
/// global recorder via the `metrics` facade, so a second call — or a call after
/// any other recorder is installed — returns `None`. After it runs, the counters
/// above flow into this recorder. No HTTP listener is spawned (the metrics ride
/// the existing control-plane router), so nothing is bound here.
pub fn install_prometheus() -> Option<metrics_exporter_prometheus::PrometheusHandle> {
    metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .ok()
}

/// Count `n` orders entering the risk gate.
#[inline]
pub fn orders_proposed(n: u64) {
    if is_enabled() && n > 0 {
        metrics::counter!("quant.orders.proposed").increment(n);
    }
}

/// Count one order the gate approved (Allow or a resized Reduce).
#[inline]
pub fn order_approved() {
    if is_enabled() {
        metrics::counter!("quant.orders.approved").increment(1);
    }
}

/// Count one order the gate rejected, labelled by its `RISK.*` reason code. The
/// code is a bounded set of `&'static str`s, so label cardinality stays low.
#[inline]
pub fn order_rejected(code: &'static str) {
    if is_enabled() {
        metrics::counter!("quant.orders.rejected", "code" => code).increment(1);
    }
}

/// Count one broker fill applied to the book.
#[inline]
pub fn fill() {
    if is_enabled() {
        metrics::counter!("quant.fills").increment(1);
    }
}

/// Count one market-data feed session ending, labelled by `venue` and by why it
/// ended (`stalled` = the idle bound fired on a silent/half-open socket,
/// `error` = the venue reported a failure, `closed` = a clean server close).
///
/// A stalled feed is otherwise INVISIBLE: the reconnect is logged and nothing
/// else, so an operator watching dashboards rather than logs cannot tell a
/// frozen price from a quiet market. This is the metric to alert on — a rising
/// `reason="stalled"` means the engine is deciding on stale data.
#[inline]
pub fn feed_disconnect(venue: &'static str, reason: &'static str) {
    if is_enabled() {
        metrics::counter!("quant.feed.disconnects", "venue" => venue, "reason" => reason)
            .increment(1);
    }
}

/// Count one market-data item (tick/quote) delivered by a feed. A flatlining
/// counter is the leading indicator of the stall above, before the idle bound
/// even fires.
#[inline]
pub fn feed_item(venue: &'static str) {
    if is_enabled() {
        metrics::counter!("quant.feed.items", "venue" => venue).increment(1);
    }
}

/// Record one **inbound** API request: its latency and its outcome.
///
/// `route` is the matched route PATTERN (`/runs/{id}`), never the concrete path,
/// so label cardinality stays bounded no matter how many ids are requested.
pub fn api_request(route: String, method: &'static str, status: u16, elapsed: std::time::Duration) {
    if !is_enabled() {
        return;
    }
    // Bucket the status as a class as well as the exact code: dashboards alert
    // on "5xx rising", not on one specific code.
    let class = match status {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    };
    metrics::histogram!("quant.api.latency_seconds", "route" => route.clone(), "method" => method)
        .record(elapsed.as_secs_f64());
    metrics::counter!(
        "quant.api.requests",
        "route" => route,
        "method" => method,
        "class" => class,
    )
    .increment(1);
}

/// Record one **outbound** network call (a venue REST hit, a webhook, a
/// telemetry write): how long it took and how it ended.
///
/// `outcome` is one of `ok`, `error`, or `timeout` — separating a timeout from
/// an error is the point, because a timeout means the remote end went quiet
/// rather than refusing, which is the failure mode that hides.
pub fn net_call(
    target: &'static str,
    op: &'static str,
    outcome: &'static str,
    elapsed: std::time::Duration,
) {
    if !is_enabled() {
        return;
    }
    metrics::histogram!("quant.net.latency_seconds", "target" => target, "op" => op)
        .record(elapsed.as_secs_f64());
    metrics::counter!("quant.net.calls", "target" => target, "op" => op, "outcome" => outcome)
        .increment(1);
}

/// Time an outbound network call, record it, and log a slow one.
///
/// Wrap any request future: the latency histogram, the outcome counter, and a
/// `WARN` for anything over [`SLOW_CALL`] all come from one place, so a slow
/// dependency is visible in BOTH the metrics and the central log file without
/// each call site remembering to instrument itself.
pub async fn timed_call<T, E, F>(
    target: &'static str,
    op: &'static str,
    fut: F,
) -> std::result::Result<T, E>
where
    F: std::future::Future<Output = std::result::Result<T, E>>,
    E: std::fmt::Display,
{
    let started = std::time::Instant::now();
    let out = fut.await;
    let elapsed = started.elapsed();
    let outcome = match &out {
        Ok(_) => "ok",
        // A timeout reports itself as such where the caller can tell; otherwise
        // it is an error. Callers using `tokio::time::timeout` pass "timeout".
        Err(e) if e.to_string().to_lowercase().contains("timeout") => "timeout",
        Err(_) => "error",
    };
    net_call(target, op, outcome, elapsed);
    if elapsed >= SLOW_CALL {
        tracing::warn!(
            target_host = target,
            op,
            ms = elapsed.as_millis() as u64,
            outcome,
            "NET.SLOW: outbound call exceeded the slow threshold"
        );
    } else {
        tracing::debug!(
            target_host = target,
            op,
            ms = elapsed.as_millis() as u64,
            outcome,
            "net call"
        );
    }
    out
}

/// Outbound calls at or above this are logged at WARN — the threshold between
/// "the network is fine" and "something is wrong upstream".
pub const SLOW_CALL: std::time::Duration = std::time::Duration::from_secs(2);

/// Count one node panic quarantined by the graph. Unlike the throughput
/// counters this is NOT gated on DEBUG: a panicking node is an error every
/// operator must see, whatever the log level.
#[inline]
pub fn node_panic(node: &str) {
    if is_enabled() {
        metrics::counter!("quant.node.panics", "node" => node.to_string()).increment(1);
    }
}

/// Count events flowing THROUGH one dataflow node: one in, `emitted` out,
/// labelled by node id and the Type consumed.
///
/// This is the "where did the events stop?" view: comparing `in` against `out`
/// across the DAG shows which node went quiet or stopped emitting, which a
/// single end-to-end counter cannot. Label cardinality is bounded by the graph
/// (node ids and Types are both operator-defined and finite).
#[inline]
pub fn node_events(node: &str, event_type: &str, emitted: u64) {
    if !is_enabled() {
        return;
    }
    // HOT PATH: this runs once per event per node. The label strings must be
    // allocated to be recorded, so the highest-frequency instrumentation is
    // additionally gated on DEBUG being enabled — the log level is the one dial
    // that controls how much observability costs. At the default INFO you get
    // the money-path, feed, and API metrics; turn on debug to also see
    // per-node throughput.
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    metrics::counter!(
        "quant.node.events_in",
        "node" => node.to_string(),
        "type" => event_type.to_string(),
    )
    .increment(1);
    if emitted > 0 {
        metrics::counter!("quant.node.events_out", "node" => node.to_string()).increment(emitted);
    }
}

#[cfg(test)]
mod tests {
    /// THE process-will-not-exit bug: the sink is cloned into the global
    /// tracing subscriber, which is a static that never drops, so a sender
    /// outlives the guard forever. When the writer stopped on channel
    /// disconnect, `LogGuard::drop` joined a thread that could never finish and
    /// neither `quant serve` nor `quant console` would terminate.
    ///
    /// The guard must return even while another sender is alive.
    #[test]
    fn dropping_the_log_guard_returns_even_with_a_sender_still_alive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quant.log");
        let file = super::open_log_file(&path).expect("open");
        let (sink, guard) = super::spawn_log_writer(file);

        // Stand in for the global subscriber: a clone that is never dropped.
        let leaked = Box::leak(Box::new(sink));
        {
            use std::io::Write as _;
            leaked.write_all(b"before shutdown\n").unwrap();
        }

        // Let the writer drain that record and PARK waiting for the next one.
        // Without this the test is a race: the writer might still be awake when
        // the stop arrives and exit for the wrong reason, passing even when the
        // blocking-forever bug is present.
        std::thread::sleep(std::time::Duration::from_millis(400));

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(guard);
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("the guard must not block on a sender it does not own");

        // And the record written before shutdown still reached the file —
        // stopping is not a reason to lose the last lines.
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("before shutdown"), "{body:?}");
    }

    use super::*;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    /// `ENABLED` is process-global, so the tests that toggle it must not run
    /// concurrently: one flipping it off while another asserts "enabled" is a
    /// flake. Every such test takes this lock first (poison-tolerant — a panic
    /// in one test must not wedge the rest).
    static FLAG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn flag_guard() -> std::sync::MutexGuard<'static, ()> {
        FLAG_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Sum the counter values recorded for `name` in a debug snapshot.
    fn counter(
        snap: &[(
            metrics_util::CompositeKey,
            Option<metrics::Unit>,
            Option<metrics::SharedString>,
            DebugValue,
        )],
        name: &str,
    ) -> u64 {
        snap.iter()
            .filter(|(k, _, _, _)| k.key().name() == name)
            .filter_map(|(_, _, _, v)| match v {
                DebugValue::Counter(n) => Some(*n),
                _ => None,
            })
            .sum()
    }

    /// The network/API/node surfaces are gated by the same flag and carry the
    /// labels a dashboard groups by.
    #[test]
    fn network_api_and_node_metrics_record_their_labels() {
        let _guard = flag_guard();
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        set_enabled(true);
        metrics::with_local_recorder(&recorder, || {
            api_request(
                "/runs/{id}".into(),
                "GET",
                200,
                std::time::Duration::from_millis(5),
            );
            api_request(
                "/runs/{id}".into(),
                "GET",
                503,
                std::time::Duration::from_millis(9),
            );
            net_call(
                "influxdb",
                "write",
                "timeout",
                std::time::Duration::from_millis(50),
            );
            // Hot-path node metrics are ALSO gated on DEBUG: with no subscriber
            // enabling it they cost nothing and record nothing.
            node_events("sma-1", "tick", 1);
        });
        set_enabled(false);
        let snap = snapshotter.snapshot().into_vec();

        assert_eq!(counter(&snap, "quant.api.requests"), 2);
        assert_eq!(counter(&snap, "quant.net.calls"), 1);
        assert_eq!(
            counter(&snap, "quant.node.events_in"),
            0,
            "per-event node metrics stay off below DEBUG — the log level is the \
             dial that controls how much observability costs"
        );

        // With DEBUG enabled, the SAME calls do record per-node throughput.
        let deep = DebuggingRecorder::new();
        let deep_snap = deep.snapshotter();
        set_enabled(true);
        tracing::subscriber::with_default(tracing_subscriber::registry(), || {
            metrics::with_local_recorder(&deep, || {
                node_events("sma-1", "tick", 1);
                node_events("sink-1", "sma", 0);
            });
        });
        set_enabled(false);
        let snap2 = deep_snap.snapshot().into_vec();
        assert_eq!(counter(&snap2, "quant.node.events_in"), 2);
        assert_eq!(counter(&snap2, "quant.node.events_out"), 1);
        // The labels a dashboard/alert actually keys on survive.
        let has = |name: &str, k: &str, v: &str| {
            snap.iter().any(|(key, _, _, _)| {
                key.key().name() == name
                    && key.key().labels().any(|l| l.key() == k && l.value() == v)
            })
        };
        assert!(has("quant.api.requests", "class", "5xx"), "status class");
        assert!(
            has("quant.api.requests", "route", "/runs/{id}"),
            "route pattern, not a concrete id"
        );
        assert!(
            has("quant.net.calls", "outcome", "timeout"),
            "timeout is distinguishable from error"
        );
        // The per-node label lives in the DEBUG-enabled snapshot.
        assert!(
            snap2.iter().any(|(key, _, _, _)| {
                key.key().name() == "quant.node.events_in"
                    && key
                        .key()
                        .labels()
                        .any(|l| l.key() == "node" && l.value() == "sma-1")
            }),
            "per-node label"
        );
    }

    /// The log level comes from the layered sources in the documented order,
    /// and a BARE level is scoped to `quant=` so `--log-level debug` does not
    /// drown the operator in every dependency's internals.
    #[test]
    fn log_filter_precedence_and_bare_level_expansion() {
        // A bare level is scoped; a full directive passes through untouched.
        assert_eq!(resolve_filter(Some("debug"), None), "quant=debug");
        assert_eq!(resolve_filter(Some("DEBUG"), None), "quant=debug");
        assert_eq!(
            resolve_filter(Some("quant=trace,tower=warn"), None),
            "quant=trace,tower=warn"
        );
        // CLI wins over config; config wins over the default.
        assert_eq!(resolve_filter(Some("warn"), Some("error")), "quant=warn");
        assert_eq!(resolve_filter(None, Some("error")), "quant=error");
        // An empty CLI/config value is ignored rather than treated as a filter.
        assert_eq!(resolve_filter(Some(""), Some("warn")), "quant=warn");
        // A non-level word is left alone (it may be a target directive).
        assert_eq!(resolve_filter(Some("my_target"), None), "my_target");
    }

    /// The log file is created (with its directory) and appended to, and an
    /// unopenable path degrades to no-file rather than losing logging.
    #[test]
    fn log_file_opens_creating_its_directory_and_degrades_safely() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/deeper/quant.log");
        assert!(open_log_file(&path).is_some(), "creates the directory");
        assert!(path.exists());
        // Appending twice keeps one file (no truncation between processes).
        assert!(open_log_file(&path).is_some());
        // A path whose parent cannot be created (a FILE in the way) is refused.
        let blocker = dir.path().join("afile");
        std::fs::write(&blocker, b"x").unwrap();
        assert!(open_log_file(&blocker.join("nope.log")).is_none());
    }

    /// The Prometheus recorder installs and its handle renders the text format.
    /// This is the ONE test that installs the process-global recorder; it does
    /// not touch the `ENABLED` flag, so it cannot race the gating test below.
    #[test]
    fn prometheus_recorder_installs_and_renders() {
        let handle = install_prometheus().expect("first install succeeds");
        // A fresh recorder renders an (empty) exposition without panicking; a
        // second install fails because the global recorder is already set.
        let _ = handle.render();
        assert!(
            install_prometheus().is_none(),
            "the global recorder installs at most once"
        );
    }

    /// The counters are OFF by default (nothing recorded), and when enabled they
    /// record proposed / approved / rejected-by-code / fills with the right
    /// values. A thread-local recorder isolates this from the rest of the suite;
    /// this is the only test that toggles the global enable flag.
    #[test]
    fn counters_are_gated_and_labelled() {
        let _guard = flag_guard();
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        // Disabled (the default): nothing is recorded.
        set_enabled(false);
        metrics::with_local_recorder(&recorder, || {
            orders_proposed(3);
            order_approved();
            order_rejected("RISK.KILL_SWITCH");
            fill();
            feed_item("coinbase");
            feed_disconnect("coinbase", "stalled");
        });
        assert!(
            snapshotter.snapshot().into_vec().is_empty(),
            "disabled records nothing"
        );

        // Enabled: the counters fire with the expected totals and labels.
        set_enabled(true);
        metrics::with_local_recorder(&recorder, || {
            orders_proposed(4);
            order_approved();
            order_rejected("RISK.KILL_SWITCH");
            order_rejected("RISK.KILL_SWITCH");
            fill();
            // Feed health: a stalled feed must be visible on /metrics, not only
            // in the log, so an operator can tell a frozen price from a quiet
            // market — and alert on it.
            feed_item("coinbase");
            feed_item("coinbase");
            feed_disconnect("coinbase", "stalled");
            feed_disconnect("binance", "error");
        });
        set_enabled(false); // leave the global flag off for the rest of the suite

        let snap = snapshotter.snapshot().into_vec();
        assert_eq!(counter(&snap, "quant.feed.items"), 2);
        assert_eq!(counter(&snap, "quant.feed.disconnects"), 2);
        // The `reason` label is what an alert keys on — check it survives.
        assert!(
            snap.iter()
                .any(|(k, _, _, _)| k.key().name() == "quant.feed.disconnects"
                    && k.key()
                        .labels()
                        .any(|l| l.key() == "reason" && l.value() == "stalled")),
            "the stall reason is labelled"
        );
        assert_eq!(counter(&snap, "quant.orders.proposed"), 4);
        assert_eq!(counter(&snap, "quant.orders.approved"), 1);
        assert_eq!(
            counter(&snap, "quant.orders.rejected"),
            2,
            "both rejects, one code"
        );
        assert_eq!(counter(&snap, "quant.fills"), 1);
    }
}
