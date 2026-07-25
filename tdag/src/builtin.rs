//! The kernel's own plugins — domain-free, and enough to build any topology.
//!
//! Nothing here knows about any application. Together with
//! [`signal`](crate::signal) they are all a graph needs to be wired,
//! run, observed, and tested:
//!   - [`ReplaySource`] (service): replays recorded Events — the "replay is just
//!     a source" idea, so a test run and a live run are the same graph.
//!   - [`EventLogSink`] (function, no outputs): renders each accepted Event as
//!     line protocol into a shared buffer and, optionally, a file.
//!   - [`ScriptNode`] (function): a Rhai script loaded FROM A DIRECTORY at
//!     runtime — plugins do not have to be compiled in. Compiled plugins and
//!     directory-loaded scripts coexist in one registry; the graph cannot tell
//!     them apart.
//!
//! Application plugins (indicators, strategies, brokers) are NOT here — they
//! register into the kernel from outside.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::event::{Event, Value};

/// Why a script would not load. The kernel carries its OWN error type rather
/// than the application's: an error enum is a domain vocabulary, and importing
/// one would be the first crack in the boundary this crate exists to hold.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{0}")]
pub struct ScriptError(pub String);

impl From<std::io::Error> for ScriptError {
    fn from(e: std::io::Error) -> ScriptError {
        ScriptError(format!("PLUGIN.BAD_SCRIPT: {e}"))
    }
}
use crate::node::{Node, Ports};
use crate::service::Service;
// -- ReplaySource -------------------------------------------------------------

/// A service that replays a recorded list of Events, in order, then exits.
///
/// This is the replay half of "test = live, same graph": swap the live feed
/// service for a `ReplaySource` over a recorded log and nothing downstream
/// changes.
pub struct ReplaySource {
    events: Vec<Event>,
    outputs: Vec<String>,
}

impl ReplaySource {
    pub fn new(events: Vec<Event>) -> Self {
        // The Types this replay emits are whatever the recording contains.
        let mut outputs: Vec<String> = events.iter().map(|e| e.measurement.clone()).collect();
        outputs.sort();
        outputs.dedup();
        ReplaySource { events, outputs }
    }

    /// Parse a JSON array of Events (the shape a config record carries).
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        Ok(Self::new(serde_json::from_str(json)?))
    }
}

impl Service for ReplaySource {
    fn ports(&self) -> Ports {
        Ports {
            inputs: Vec::new(),
            outputs: self.outputs.clone(),
        }
    }

    fn spawn(
        self: Box<Self>,
        io: crate::service::ServiceIo,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let tx = io.emit;
        tokio::spawn(async move {
            for ev in self.events {
                tokio::select! {
                    _ = shutdown.changed() => break,
                    r = tx.send(ev) => { if r.is_err() { break; } }
                }
            }
        })
    }
}

// -- EventLogSink -------------------------------------------------------------

/// The captured lines of an [`EventLogSink`], shared with whoever wants to read
/// them (tests, the runtime, an exporter).
pub type SharedLog = Arc<Mutex<Vec<String>>>;

/// A message to the log-writer thread.
enum LogMsg {
    Line(String),
    /// Ack once everything queued before it is written and flushed.
    Sync(std::sync::mpsc::Sender<()>),
}

/// How many lines may be queued for the writer thread before new ones are
/// dropped. Bounds memory when the disk cannot keep up — the sink is
/// documented best-effort, and dropping is preferable to either blocking the
/// runtime or growing without limit. Drops are counted and reported, never
/// silent.
const LOG_QUEUE_CAP: usize = 8192;

/// Owns the log file on its OWN thread so the dataflow runtime's worker never
/// performs file I/O: a slow, stalled, or full disk can no longer block the
/// graph (and every other node/lane sharing that executor). The file is opened
/// ONCE and appended through a buffered writer, instead of an
/// open/write/close per event.
struct LogWriter {
    tx: Option<std::sync::mpsc::SyncSender<LogMsg>>,
    join: Option<std::thread::JoinHandle<()>>,
    dropped: std::sync::atomic::AtomicU64,
}

impl LogWriter {
    fn spawn(path: PathBuf) -> LogWriter {
        let (tx, rx) = std::sync::mpsc::sync_channel::<LogMsg>(LOG_QUEUE_CAP);
        let join = std::thread::Builder::new()
            .name("quant-eventlog".into())
            .spawn(move || {
                use std::io::Write;
                // Opened once on this thread. A failure to open leaves the
                // sink's in-memory buffer working: a log file must never take
                // the graph down.
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .ok()
                    .map(std::io::BufWriter::new);
                // Batch under load, but FLUSH whenever the queue goes idle:
                // the file must stay promptly readable (an operator tailing it,
                // and the previous open/append/close behaviour), so a line may
                // never sit in the buffer waiting for it to fill.
                let apply =
                    |msg: LogMsg, file: &mut Option<std::io::BufWriter<std::fs::File>>| match msg {
                        LogMsg::Line(line) => {
                            if let Some(f) = file {
                                let _ = writeln!(f, "{line}");
                            }
                        }
                        LogMsg::Sync(ack) => {
                            if let Some(f) = file {
                                let _ = f.flush();
                            }
                            let _ = ack.send(());
                        }
                    };
                while let Ok(first) = rx.recv() {
                    apply(first, &mut file);
                    // Drain whatever else is already queued (one flush per burst).
                    while let Ok(next) = rx.try_recv() {
                        apply(next, &mut file);
                    }
                    if let Some(f) = &mut file {
                        let _ = f.flush();
                    }
                }
                if let Some(f) = &mut file {
                    let _ = f.flush();
                }
            })
            .ok();
        LogWriter {
            tx: Some(tx),
            join,
            dropped: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Queue a line. Never blocks: when the writer is behind by more than
    /// [`LOG_QUEUE_CAP`], the line is dropped and counted.
    fn write(&self, line: String) {
        let Some(tx) = &self.tx else { return };
        if tx.try_send(LogMsg::Line(line)).is_err() {
            let n = self
                .dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                tracing::warn!("event log writer is behind — dropping lines (disk too slow?)");
            }
        }
    }

    /// Block until everything queued so far is flushed to the file.
    fn sync(&self) {
        let Some(tx) = &self.tx else { return };
        let (ack, done) = std::sync::mpsc::channel();
        if tx.send(LogMsg::Sync(ack)).is_ok() {
            let _ = done.recv();
        }
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        let dropped = self.dropped.load(std::sync::atomic::Ordering::Relaxed);
        if dropped > 0 {
            tracing::warn!(dropped, "event log lines dropped by writer backpressure");
        }
        // Disconnect, then wait for the thread to drain and flush what is
        // queued — buffered lines must reach disk before teardown.
        self.tx.take();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// A sink node: renders every accepted Event as InfluxDB line protocol into a
/// shared buffer, and appends to a file when a path is configured. No outputs —
/// this is a leaf. The file is written by a [`LogWriter`] on its own thread, so
/// the runtime worker never blocks on disk; lines stay promptly visible (the
/// writer flushes whenever its queue goes idle).
pub struct EventLogSink {
    accepts: Vec<String>,
    lines: SharedLog,
    writer: Option<LogWriter>,
}

impl EventLogSink {
    pub fn new(accepts: &[&str], path: Option<PathBuf>) -> Self {
        EventLogSink {
            accepts: accepts.iter().map(|s| s.to_string()).collect(),
            lines: Arc::new(Mutex::new(Vec::new())),
            writer: path.map(LogWriter::spawn),
        }
    }

    /// The shared buffer this sink appends to.
    pub fn lines(&self) -> SharedLog {
        Arc::clone(&self.lines)
    }

    /// Block until every line handled so far has reached the file. The write
    /// path is asynchronous (off-thread), so a caller that needs the file to be
    /// up to date — a test, or an orderly shutdown — syncs here. A sink with no
    /// file is a no-op.
    pub fn sync(&self) {
        if let Some(w) = &self.writer {
            w.sync();
        }
    }
}

impl Node for EventLogSink {
    fn ports(&self) -> Ports {
        Ports {
            inputs: self.accepts.clone(),
            outputs: Vec::new(),
        }
    }

    fn handle(&mut self, ev: &Event, _out: &mut Vec<Event>) {
        let line = ev.to_line_protocol();
        // Hand the line to the writer thread — never touch the filesystem on
        // the runtime's worker (a stalled disk would block the whole graph).
        if let Some(w) = &self.writer {
            w.write(line.clone());
        }
        self.lines.lock().expect("log lock").push(line);
    }
}

// -- ScriptNode ---------------------------------------------------------------

/// A function node whose behaviour is a **Rhai script loaded from a directory**
/// at runtime — no compilation step.
///
/// The script defines `on_event(ev)` receiving a map `{ measurement, ts, tags,
/// fields }` and returning an array of such maps (the Events to emit). The
/// engine is sandboxed the same way bot scripts are: operation/size limits, and
/// Rhai has no filesystem or network access — a script plugin can only ever turn
/// Events into Events.
pub struct ScriptNode {
    engine: rhai::Engine,
    ast: rhai::AST,
    name: String,
    inputs: Vec<String>,
    outputs: Vec<String>,
}

impl ScriptNode {
    /// Compile a script (typically read from a plugins directory). `inputs` /
    /// `outputs` declare its Ports — the wiring contract the kernel checks.
    pub fn compile(
        name: &str,
        source: &str,
        inputs: &[&str],
        outputs: &[&str],
    ) -> Result<Self, ScriptError> {
        let mut engine = rhai::Engine::new();
        // The same defensive caps the bot host uses: a runaway script plugin
        // must not stall the graph.
        engine.set_max_operations(500_000);
        engine.set_max_string_size(64 * 1024);
        engine.set_max_array_size(4_096);
        engine.set_max_map_size(1_024);
        let ast = engine
            .compile(source)
            .map_err(|e| ScriptError(format!("PLUGIN.BAD_SCRIPT: {name}: {e}")))?;
        if !ast.iter_functions().any(|f| f.name == "on_event") {
            return Err(ScriptError(format!(
                "PLUGIN.BAD_SCRIPT: {name}: script defines no on_event(ev)"
            )));
        }
        Ok(ScriptNode {
            engine,
            ast,
            name: name.into(),
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
            outputs: outputs.iter().map(|s| s.to_string()).collect(),
        })
    }

    /// Load a script file from a plugins directory.
    pub fn load(
        path: &std::path::Path,
        inputs: &[&str],
        outputs: &[&str],
    ) -> Result<Self, ScriptError> {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "script".into());
        let source = std::fs::read_to_string(path)?;
        Self::compile(&name, &source, inputs, outputs)
    }

    fn event_to_map(ev: &Event) -> rhai::Map {
        let mut tags = rhai::Map::new();
        for (k, v) in &ev.tags {
            tags.insert(k.as_str().into(), v.clone().into());
        }
        let mut fields = rhai::Map::new();
        for (k, v) in &ev.fields {
            let d: rhai::Dynamic = match v {
                Value::Int(i) => (*i).into(),
                Value::Float(f) => (*f).into(),
                Value::Bool(b) => (*b).into(),
                Value::Str(s) => s.clone().into(),
            };
            fields.insert(k.as_str().into(), d);
        }
        let mut m = rhai::Map::new();
        m.insert("measurement".into(), ev.measurement.clone().into());
        m.insert("ts".into(), ev.ts.into());
        m.insert("tags".into(), tags.into());
        m.insert("fields".into(), fields.into());
        m
    }

    fn map_to_event(m: rhai::Map, fallback_ts: i64) -> Option<Event> {
        let measurement = m.get("measurement")?.clone().into_string().ok()?;
        let ts = m
            .get("ts")
            .and_then(|d| d.as_int().ok())
            .unwrap_or(fallback_ts);
        let mut ev = Event::new(measurement, ts);
        if let Some(tags) = m
            .get("tags")
            .and_then(|d| d.clone().try_cast::<rhai::Map>())
        {
            for (k, v) in tags {
                if let Ok(s) = v.into_string() {
                    ev.tags.insert(k.to_string(), s);
                }
            }
        }
        if let Some(fields) = m
            .get("fields")
            .and_then(|d| d.clone().try_cast::<rhai::Map>())
        {
            for (k, v) in fields {
                let val = if v.is_int() {
                    v.as_int().ok().map(Value::Int)
                } else if v.is_float() {
                    // A NaN/inf (easy to produce: `0.0/0.0`) would poison Event
                    // equality (NaN != NaN breaks replay comparison) and render
                    // invalid line protocol — drop the field, keep the event.
                    v.as_float()
                        .ok()
                        .filter(|f| f.is_finite())
                        .map(Value::Float)
                } else if v.is_bool() {
                    v.as_bool().ok().map(Value::Bool)
                } else {
                    v.into_string().ok().map(Value::Str)
                };
                if let Some(val) = val {
                    ev.fields.insert(k.to_string(), val);
                }
            }
        }
        Some(ev)
    }
}

impl Node for ScriptNode {
    fn ports(&self) -> Ports {
        Ports {
            inputs: self.inputs.clone(),
            outputs: self.outputs.clone(),
        }
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        let arg = Self::event_to_map(ev);
        let mut scope = rhai::Scope::new();
        let result: rhai::Array =
            match self
                .engine
                .call_fn(&mut scope, &self.ast, "on_event", (arg,))
            {
                Ok(r) => r,
                Err(e) => {
                    // Mirror the bot host: a script error skips the event, never
                    // takes the graph down.
                    tracing::warn!(plugin = %self.name, "PLUGIN.SCRIPT_ERROR: {e}");
                    return;
                }
            };
        for item in result {
            if let Some(oev) = item
                .try_cast::<rhai::Map>()
                .and_then(|m| Self::map_to_event(m, ev.ts))
            {
                // The Ports contract still binds a script: it may only emit the
                // Types it declared, or the edge checks below it are meaningless.
                if self.outputs.contains(&oev.measurement) {
                    out.push(oev);
                } else {
                    tracing::warn!(
                        plugin = %self.name,
                        measurement = %oev.measurement,
                        "PLUGIN.UNDECLARED_OUTPUT: dropped"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(px: i64, ts: i64) -> Event {
        Event::new("tick", ts).field("px", Value::Int(px))
    }

    #[test]
    fn the_sink_captures_line_protocol_and_appends_to_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.lp");
        let mut sink = EventLogSink::new(&["tick"], Some(path.clone()));
        let lines = sink.lines();
        let mut out = Vec::new();
        sink.handle(&tick(100, 7), &mut out);
        assert!(out.is_empty(), "a sink emits nothing");
        assert_eq!(lines.lock().unwrap().as_slice(), ["tick px=100i 7"]);
        // The file write is off-thread; sync before reading it back.
        sink.sync();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "tick px=100i 7\n");
    }

    #[test]
    fn the_sink_writes_the_file_off_the_calling_thread() {
        // `handle` must not do filesystem I/O on the runtime's worker: it hands
        // the line to the writer thread, so the file need not exist yet when
        // handle returns — only after an explicit sync.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/events.lp"); // parent missing → open fails
        let mut sink = EventLogSink::new(&["tick"], Some(path.clone()));
        let mut out = Vec::new();
        // An unopenable path must not panic or take the graph down, and the
        // in-memory buffer keeps working (best-effort file, per the docs).
        sink.handle(&tick(1, 1), &mut out);
        sink.sync();
        assert_eq!(sink.lines().lock().unwrap().len(), 1, "buffer still works");
        assert!(!path.exists(), "no file, no panic");
    }

    #[test]
    fn the_sink_makes_lines_visible_without_an_explicit_sync() {
        // The writer batches, but must flush once its queue goes idle — a
        // consumer tailing the file (an operator, or the watcher tests that
        // poll it) must not wait for the buffer to fill or for teardown.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.lp");
        let mut sink = EventLogSink::new(&["tick"], Some(path.clone()));
        let mut out = Vec::new();
        sink.handle(&tick(42, 1), &mut out);
        // Poll briefly: the write is off-thread, but it must land on its own.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if std::fs::read_to_string(&path)
                .map(|s| s.lines().count())
                .unwrap_or(0)
                == 1
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "line never became visible without an explicit sync/drop"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn the_sink_flushes_buffered_lines_when_dropped() {
        // Teardown must not lose lines still sitting in the writer's buffer.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.lp");
        {
            let mut sink = EventLogSink::new(&["tick"], Some(path.clone()));
            let mut out = Vec::new();
            for i in 1..=5 {
                sink.handle(&tick(i * 10, i), &mut out);
            }
        } // dropped without an explicit sync
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 5, "every line reached disk: {text:?}");
    }

    #[test]
    fn replay_round_trips_through_json() {
        let json = serde_json::to_string(&vec![tick(1, 1), tick(2, 2)]).unwrap();
        let replay = ReplaySource::from_json(&json).unwrap();
        assert_eq!(replay.ports().outputs, vec!["tick"]);
        assert_eq!(replay.events.len(), 2);
    }

    /// The directory-loaded plugin: a .rhai file on disk becomes a graph node —
    /// no compilation — and coexists with the compiled built-ins.
    #[test]
    fn a_rhai_script_from_a_directory_is_a_working_node() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("double.rhai");
        std::fs::write(
            &path,
            r#"
            fn on_event(ev) {
                let px = ev.fields["px"];
                [#{ measurement: "doubled", ts: ev.ts,
                    fields: #{ px: px * 2 } }]
            }
            "#,
        )
        .unwrap();
        let mut node = ScriptNode::load(&path, &["tick"], &["doubled"]).unwrap();
        assert!(node.ports().accepts("tick"));

        let mut out = Vec::new();
        node.handle(&tick(210, 5), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].measurement, "doubled");
        assert_eq!(out[0].get_int("px"), Some(420), "script doubled the field");
    }

    /// A script may only emit the Types it declared — an undeclared measurement
    /// is dropped, so the graph's edge type-checks stay meaningful.
    #[test]
    fn a_script_cannot_emit_an_undeclared_type() {
        let node = ScriptNode::compile(
            "sneaky",
            r#"fn on_event(ev) { [#{ measurement: "approved_order", ts: ev.ts, fields: #{} }] }"#,
            &["tick"],
            &["doubled"],
        );
        let mut node = node.unwrap();
        let mut out = Vec::new();
        node.handle(&tick(1, 1), &mut out);
        assert!(out.is_empty(), "undeclared output Type was dropped");
    }

    /// Regression: a script computing `0.0/0.0` must not emit a NaN field —
    /// NaN breaks Event equality (replay comparison) and line protocol.
    #[test]
    fn a_non_finite_script_float_is_dropped() {
        let mut node = ScriptNode::compile(
            "nan",
            r#"fn on_event(ev) {
                [#{ measurement: "out", ts: ev.ts,
                    fields: #{ bad: 0.0/0.0, good: 1.5 } }]
            }"#,
            &["tick"],
            &["out"],
        )
        .unwrap();
        let mut out = Vec::new();
        node.handle(&tick(1, 1), &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].fields.contains_key("good"), "finite float kept");
        assert!(!out[0].fields.contains_key("bad"), "NaN field dropped");
        // The event still equals itself — replay comparison stays sound.
        assert_eq!(out[0], out[0].clone());
    }

    #[test]
    fn a_script_without_on_event_is_rejected_at_load() {
        let err = ScriptNode::compile("bad", "fn other() {}", &["tick"], &["x"])
            .err()
            .expect("a script without on_event must fail");
        assert!(err.to_string().contains("on_event"), "{err}");
    }
}
