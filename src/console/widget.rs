//! The `Widget` trait — the core abstraction (widget-contract.md §1). Built-in
//! and (later) scripted widgets are the SAME interface: TEA at the leaf. A
//! widget is pure over its config + a data [`Snapshot`]; it never does I/O and
//! never draws — `view` returns semantic [`Row`]s that the renderer paints, and
//! `on_key` returns effect requests the runtime fulfils. The async fetch layer
//! that fills the snapshot is a later stage; here the snapshot is just handed in.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use super::trie::Chord;

/// Text alignment of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// Semantic color — meaning, not a raw color (the theme maps it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Text,
    Muted,
    Accent,
    Ok,
    Warn,
    Danger,
}

/// One cell of a row.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub text: String,
    pub align: Align,
    pub tone: Tone,
}

impl Cell {
    pub fn text(s: impl Into<String>) -> Cell {
        Cell {
            text: s.into(),
            align: Align::Left,
            tone: Tone::Text,
        }
    }
    pub fn num(s: impl Into<String>) -> Cell {
        Cell {
            text: s.into(),
            align: Align::Right,
            tone: Tone::Text,
        }
    }
    pub fn toned(mut self, tone: Tone) -> Cell {
        self.tone = tone;
        self
    }
}

/// One row. `key` is a STABLE identity (review 8.4) so selection holds under
/// refresh — never the row index.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub cells: Vec<Cell>,
}

/// A widget's static shape — drives the picker and the min-size render rule.
#[derive(Debug, Clone)]
pub struct WidgetMeta {
    pub title: String,
    pub min_w: u16,
    pub min_h: u16,
    pub refresh_secs: u16,
}

/// A server data dependency, by route key. The runtime fetches/coalesces these.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DataKey {
    Route(String),
}

/// Server data available to `view`, keyed by route. Filled by the fetch layer
/// (a later stage); `view` only reads it.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    data: HashMap<String, Value>,
}

impl Snapshot {
    pub fn insert(&mut self, route: impl Into<String>, v: Value) {
        self.data.insert(route.into(), v);
    }
    pub fn get(&self, route: &str) -> Option<&Value> {
        self.data.get(route)
    }
}

/// An effect a widget's `on_key` requests (the runtime executes it — a widget
/// never performs effects itself). Minimal for now; grows with the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Navigate/open something identified by a route or id.
    Open(String),
}

/// The result of routing a key to the focused widget.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyOutcome {
    /// Not handled — let the tile layer see the key.
    Ignored,
    /// Handled, no effect (e.g. moved the widget's own cursor).
    Consumed,
    /// Handled, and the runtime should perform these effects.
    Effect(Vec<Request>),
}

/// The core abstraction. Pure over config + snapshot; effects are requests.
pub trait Widget {
    fn meta(&self) -> WidgetMeta;
    /// Which server data this widget needs this frame.
    fn data_needs(&self) -> Vec<DataKey>;
    /// Build rows from the snapshot. Pure; never fetches.
    fn view(&self, snap: &Snapshot) -> Vec<Row>;
    /// Route a key to the widget. Default: ignore (tile layer handles it).
    fn on_key(&mut self, _key: Chord) -> KeyOutcome {
        KeyOutcome::Ignored
    }
}

// --- built-in widgets --------------------------------------------------------

fn sstr(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("—").to_string()
}

/// The bot fleet — one row per bot (widget-contract.md data catalog).
pub struct BotsWidget;

impl Widget for BotsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            title: "bots".into(),
            min_w: 24,
            min_h: 3,
            refresh_secs: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/bots".into())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(bots) = snap
            .get("/bots")
            .and_then(|v| v.get("bots"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        bots.iter()
            .map(|b| {
                let state = sstr(b, "state");
                let tone = if state == "RUNNING" {
                    Tone::Ok
                } else {
                    Tone::Muted
                };
                Row {
                    key: sstr(b, "name"),
                    cells: vec![
                        Cell::text(sstr(b, "name")),
                        Cell::text(sstr(b, "instrument")),
                        Cell::text(state).toned(tone),
                        Cell::num(sstr(b, "position")),
                    ],
                }
            })
            .collect()
    }
}

/// The recent runs — id, kind, symbol, return (colored by sign).
pub struct RunsWidget;

impl Widget for RunsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            title: "runs".into(),
            min_w: 24,
            min_h: 3,
            refresh_secs: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/runs".into())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(runs) = snap
            .get("/runs")
            .and_then(|v| v.get("runs"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        runs.iter()
            .take(8)
            .map(|r| {
                let ret = r.get("total_return").and_then(Value::as_f64).unwrap_or(0.0);
                let tone = if ret >= 0.0 { Tone::Ok } else { Tone::Danger };
                Row {
                    key: sstr(r, "id"),
                    cells: vec![
                        Cell::text(sstr(r, "id")),
                        Cell::text(sstr(r, "kind")),
                        Cell::text(sstr(r, "symbol")),
                        Cell::num(format!("{:+.2}%", ret * 100.0)).toned(tone),
                    ],
                }
            })
            .collect()
    }
}

/// An empty placeholder — what a fresh split/add drops in until the picker
/// fills it (internal kind, not in the catalog).
pub struct EmptyWidget;

impl Widget for EmptyWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            title: "empty".into(),
            min_w: 8,
            min_h: 1,
            refresh_secs: 0,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        Vec::new()
    }
    fn view(&self, _snap: &Snapshot) -> Vec<Row> {
        vec![Row {
            key: "empty".into(),
            cells: vec![Cell::text("empty — Ctrl-w n to fill").toned(Tone::Muted)],
        }]
    }
}

/// Build a widget from its kind name + config. Returns `None` for an unknown
/// kind (the caller renders a "unknown widget" cell). Scripted widgets join
/// here in stage 4.
pub fn build(kind: &str, _config: &BTreeMap<String, Value>) -> Option<Box<dyn Widget>> {
    match kind {
        "bots" => Some(Box::new(BotsWidget)),
        "runs" => Some(Box::new(RunsWidget)),
        "empty" => Some(Box::new(EmptyWidget)),
        _ => None,
    }
}

/// The built-in widget kinds, for the `Ctrl-w n` picker.
pub fn catalog() -> &'static [&'static str] {
    &["bots", "runs"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bots_widget_builds_rows_with_stable_keys() {
        let mut snap = Snapshot::default();
        snap.insert(
            "/bots",
            json!({"bots": [
                {"name": "band1", "instrument": "BTC-USD", "state": "RUNNING", "position": "0.02"},
                {"name": "sma-x", "instrument": "ETH-USD", "state": "PAUSED", "position": "0.00"}
            ]}),
        );
        let rows = BotsWidget.view(&snap);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "band1", "row key is identity, not index");
        assert_eq!(rows[0].cells[0].text, "band1");
        assert_eq!(rows[0].cells[2].tone, Tone::Ok, "RUNNING is ok-toned");
        assert_eq!(rows[1].cells[2].tone, Tone::Muted, "PAUSED is muted");
        assert_eq!(
            rows[0].cells[3].align,
            Align::Right,
            "position right-aligned"
        );
    }

    #[test]
    fn runs_widget_colors_return_by_sign() {
        let mut snap = Snapshot::default();
        snap.insert(
            "/runs",
            json!({"runs": [
                {"id": "7f2a", "kind": "live", "symbol": "BTC-USD", "total_return": 0.021},
                {"id": "6c1d", "kind": "backtest", "symbol": "ETH-USD", "total_return": -0.004}
            ]}),
        );
        let rows = RunsWidget.view(&snap);
        assert_eq!(rows[0].cells[3].text, "+2.10%");
        assert_eq!(rows[0].cells[3].tone, Tone::Ok);
        assert_eq!(rows[1].cells[3].tone, Tone::Danger);
    }

    #[test]
    fn missing_data_yields_no_rows_not_a_panic() {
        assert!(BotsWidget.view(&Snapshot::default()).is_empty());
        assert!(RunsWidget.view(&Snapshot::default()).is_empty());
    }

    #[test]
    fn build_resolves_known_kinds_and_declares_needs() {
        let cfg = BTreeMap::new();
        let w = build("bots", &cfg).expect("bots is a kind");
        assert_eq!(w.data_needs(), vec![DataKey::Route("/bots".into())]);
        assert_eq!(w.meta().title, "bots");
        assert!(build("nope", &cfg).is_none());
        assert!(catalog().contains(&"bots"));
    }
}
