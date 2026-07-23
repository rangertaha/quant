//! The stage-B built-in plugins — enough to run the no-money slice.
//!
//! Three compiled built-ins and one script-backed node:
//!   - [`ReplaySource`] (service): replays recorded Events — the "replay is just
//!     a source" idea, so a test run and a live run are the same graph.
//!   - [`Sma`] (function): a simple moving average over an integer field —
//!     the Indicators stage, exact scaled-integer math.
//!   - [`EventLogSink`] (function, no outputs): renders each accepted Event as
//!     InfluxDB line protocol into a shared buffer and, optionally, a file —
//!     the EventLog stage.
//!   - [`ScriptNode`] (function): a Rhai script loaded FROM A DIRECTORY at
//!     runtime — plugins do not have to be compiled in. Compiled built-ins and
//!     directory-loaded scripts coexist in one registry; the graph cannot tell
//!     them apart.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::{Node, Ports};
use crate::dataflow::service::Service;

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
        tx: mpsc::Sender<Event>,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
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

// -- Sma ----------------------------------------------------------------------

/// A simple moving average over an integer field — exact scaled-integer math.
///
/// Consumes `input` Events, reads `field` (a scaled integer), and once `window`
/// values have arrived emits an `output` Event whose `sma` field is their mean
/// (integer division — sub-unit remainder truncates, which is fine for an
/// indicator; money itself never passes through an average).
pub struct Sma {
    input: String,
    output: String,
    field: String,
    window: usize,
    buf: VecDeque<i64>,
}

impl Sma {
    pub fn new(input: &str, output: &str, field: &str, window: usize) -> Self {
        Sma {
            input: input.into(),
            output: output.into(),
            field: field.into(),
            window: window.max(1),
            buf: VecDeque::new(),
        }
    }
}

impl Node for Sma {
    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &[&self.output])
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        let Some(v) = ev.get_int(&self.field) else {
            return; // a malformed event contributes nothing
        };
        self.buf.push_back(v);
        if self.buf.len() > self.window {
            self.buf.pop_front();
        }
        if self.buf.len() == self.window {
            let sum: i64 = self.buf.iter().sum();
            out.push(
                Event::new(self.output.clone(), ev.ts)
                    .field("sma", Value::Int(sum / self.window as i64)),
            );
        }
    }
}

// -- EventLogSink -------------------------------------------------------------

/// The captured lines of an [`EventLogSink`], shared with whoever wants to read
/// them (tests, the runtime, an exporter).
pub type SharedLog = Arc<Mutex<Vec<String>>>;

/// A sink node: renders every accepted Event as InfluxDB line protocol into a
/// shared buffer, and appends to a file when a path is configured. No outputs —
/// this is a leaf.
pub struct EventLogSink {
    accepts: Vec<String>,
    lines: SharedLog,
    path: Option<PathBuf>,
}

impl EventLogSink {
    pub fn new(accepts: &[&str], path: Option<PathBuf>) -> Self {
        EventLogSink {
            accepts: accepts.iter().map(|s| s.to_string()).collect(),
            lines: Arc::new(Mutex::new(Vec::new())),
            path,
        }
    }

    /// The shared buffer this sink appends to.
    pub fn lines(&self) -> SharedLog {
        Arc::clone(&self.lines)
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
        if let Some(path) = &self.path {
            use std::io::Write;
            // Append-only, best-effort: a full disk must not take the graph down.
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(f, "{line}");
            }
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
    ) -> Result<Self, crate::core::Error> {
        let mut engine = rhai::Engine::new();
        // The same defensive caps the bot host uses: a runaway script plugin
        // must not stall the graph.
        engine.set_max_operations(500_000);
        engine.set_max_string_size(64 * 1024);
        engine.set_max_array_size(4_096);
        engine.set_max_map_size(1_024);
        let ast = engine.compile(source).map_err(|e| {
            crate::core::Error::Other(anyhow::anyhow!("PLUGIN.BAD_SCRIPT: {name}: {e}"))
        })?;
        if !ast.iter_functions().any(|f| f.name == "on_event") {
            return Err(crate::core::Error::Other(anyhow::anyhow!(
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
    ) -> Result<Self, crate::core::Error> {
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
    fn sma_emits_the_exact_integer_mean_once_warm() {
        let mut sma = Sma::new("tick", "sma", "px", 2);
        let mut out = Vec::new();
        sma.handle(&tick(100, 1), &mut out);
        assert!(out.is_empty(), "window of 2 not yet full");
        sma.handle(&tick(200, 2), &mut out);
        sma.handle(&tick(300, 3), &mut out);
        let means: Vec<i64> = out.iter().filter_map(|e| e.get_int("sma")).collect();
        assert_eq!(means, vec![150, 250], "sliding exact means");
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
        assert_eq!(std::fs::read_to_string(path).unwrap(), "tick px=100i 7\n");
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
