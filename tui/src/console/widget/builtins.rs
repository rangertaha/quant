//! Built-in widget implementations (widget-contract.md). Each is a thin host
//! over the shared core in the parent module: the `Widget` trait, the semantic
//! row/cell types, the `Grid` interaction substrate, and the grid-adapter
//! helpers (`gcol`/`grid_key`/`grid_poll`/…). To add a widget: implement
//! `Widget` here and register its kind in the parent `build`/`catalog`.

use std::collections::BTreeMap;

use serde_json::Value;

use super::*;
use crate::console::grid::{Column, Grid, GridCell, GridRow};
use crate::console::trie::Chord;

/// Console-local notices — the alerts this console has fired from grid rules,
/// newest first. Reads the synthetic `/console/alerts` the app maintains (no
/// server route), on the shared Grid.
/// **HEALTH** — every component's last word, worst first.
///
/// The console asks each component how it is doing on a heartbeat and records
/// the answer; this draws the table. Reads `/console/health` out of the
/// snapshot like any other widget reads its data, rather than reaching into the
/// app for a private field — so it is a widget, not a special case, and search,
/// filters, highlight rules and alerts all work on it.
///
/// Worst first, decided upstream: the board exists to answer "is anything
/// wrong", and that answer must never be below the fold.
///
/// A STALE component reads `degraded`, not `ok`. One that has stopped answering
/// is not known to be fine, and silence is the failure mode a periodic health
/// check exists to catch.
pub struct HealthWidget {
    grid: Grid,
}

impl HealthWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> HealthWidget {
        HealthWidget {
            grid: Grid::from_config(config),
        }
    }

    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("component", "component", Align::Left),
            gcol("state", "state", Align::Left),
            gcol("detail", "detail", Align::Left),
        ];
        let rows = snap
            .get("/console/health")
            .and_then(|v| v.get("health"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|h| {
                        let state = sstr(h, "state");
                        // Tone carries the meaning, so a board scanned at a
                        // glance reads before it is read.
                        let tone = match state.as_str() {
                            "ok" => Tone::Ok,
                            "degraded" => Tone::Warn,
                            _ => Tone::Danger,
                        };
                        GridRow {
                            // The component names itself uniquely, and the
                            // cursor must hold as the board reorders on every
                            // heartbeat — worst-first means rows move.
                            key: sstr(h, "component"),
                            cells: vec![
                                GridCell::text(sstr(h, "component")),
                                GridCell::text(state).toned(tone),
                                GridCell::text(sstr(h, "detail")).toned(Tone::Muted),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for HealthWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta::grid()
    }
    /// Local: the console assembles the board from what it already knows.
    fn data_needs(&self) -> Vec<DataKey> {
        Vec::new()
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.grid_rows(snap);
        self.grid.render(&c, &r)
    }
    fn grid(&self) -> Option<&crate::console::grid::Grid> {
        Some(&self.grid)
    }
    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn grid_data(&self, snap: &Snapshot) -> Option<(Vec<Column>, Vec<GridRow>)> {
        Some(self.data(snap))
    }
    fn grid_source(&self) -> String {
        "health".into()
    }
}

/// The console's own frame timings — `:perf`.
///
/// Reads the snapshot like every other widget rather than reaching into the
/// App for the counters, so it is testable with nothing running and cannot
/// hold a borrow the render walk needs. See [`crate::console::perf`] for why
/// collection is unconditional and only this display is a command.
pub struct PerfWidget {
    grid: Grid,
}

impl PerfWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> PerfWidget {
        PerfWidget {
            grid: Grid::from_config(config),
        }
    }

    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("what", "what", Align::Left),
            gcol("value", "value", Align::Right),
            gcol("note", "note", Align::Left),
        ];
        let Some(p) = snap.get("/console/perf") else {
            return (columns, Vec::new());
        };
        let num = |k: &str| p.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let row = |key: &str, what: &str, value: String, note: &str, tone: Tone| GridRow {
            key: key.to_string(),
            cells: vec![
                GridCell::text(what),
                GridCell::text(value).toned(tone),
                GridCell::text(note).toned(Tone::Muted),
            ],
        };
        let ms = |v: f64| format!("{v:.2} ms");

        let drawn = num("drawn");
        let wasted = num("wasted");
        // The share is the number worth reading: 400 wasted frames is alarming
        // or irrelevant depending entirely on how many were drawn.
        let share = if drawn > 0.0 { wasted / drawn * 100.0 } else { 0.0 };
        let mut rows = vec![
            row(
                "p50",
                "frame p50",
                ms(num("p50_ms")),
                "median",
                Tone::Text,
            ),
            row(
                "p99",
                "frame p99",
                ms(num("p99_ms")),
                "the stalls an operator feels",
                if num("p99_ms") > 16.0 {
                    Tone::Warn
                } else {
                    Tone::Ok
                },
            ),
            row("drawn", "frames drawn", format!("{drawn:.0}"), "", Tone::Text),
            row(
                "wasted",
                "redrawn unchanged",
                format!("{wasted:.0} ({share:.0}%)"),
                "same screen as the frame before",
                if share > 25.0 { Tone::Warn } else { Tone::Ok },
            ),
        ];
        if let Some(fps) = p.get("fps").and_then(Value::as_f64) {
            rows.push(row("fps", "frames/sec", format!("{fps:.1}"), "measured", Tone::Text));
        }
        for w in p.get("widgets").and_then(Value::as_array).into_iter().flatten() {
            let kind = sstr(w, "kind");
            rows.push(row(
                &format!("w:{kind}"),
                &format!("  view {kind}"),
                ms(w.get("mean_ms").and_then(Value::as_f64).unwrap_or(0.0)),
                &format!(
                    "{} calls, worst {:.2} ms",
                    w.get("calls").and_then(Value::as_u64).unwrap_or(0),
                    w.get("worst_ms").and_then(Value::as_f64).unwrap_or(0.0)
                ),
                Tone::Text,
            ));
        }
        (columns, rows)
    }
}

impl Widget for PerfWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta::grid()
    }
    /// Local: the console already has the counters.
    fn data_needs(&self) -> Vec<DataKey> {
        Vec::new()
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.grid_rows(snap);
        self.grid.render(&c, &r)
    }
    fn grid(&self) -> Option<&crate::console::grid::Grid> {
        Some(&self.grid)
    }
    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn grid_data(&self, snap: &Snapshot) -> Option<(Vec<Column>, Vec<GridRow>)> {
        Some(self.data(snap))
    }
    fn grid_source(&self) -> String {
        "perf".into()
    }
}

/// An empty placeholder — what a fresh split/add drops in until the picker
/// fills it (internal kind, not in the catalog).
pub struct EmptyWidget;

impl Widget for EmptyWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta { min_w: 8, min_h: 1 }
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

/// A table over an entity type, built on the shared [`Grid`]
/// substrate: modes, cursor, scroll, search, column control, and highlight
/// rules (widget-interaction.md). It queries `/entity/of/<type>` and shows one
/// row per record, columns from the records' props.
pub struct TableWidget {
    type_name: String,
    grid: Grid,
}

impl TableWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> TableWidget {
        let type_name = config
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        TableWidget {
            type_name,
            grid: Grid::from_config(config),
        }
    }

    fn route(&self) -> String {
        format!("/entity/of/{}", self.type_name)
    }

    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let entities: Vec<&Value> = snap
            .get(&self.route())
            .and_then(|v| v.get("entities"))
            .and_then(|v| v.as_array())
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        // Columns: the sorted union of prop keys across records; if there are
        // none, a single label column so the table is never empty.
        let mut keys: Vec<String> = Vec::new();
        for e in &entities {
            if let Some(props) = e.get("props").and_then(|p| p.as_object()) {
                for k in props.keys() {
                    if !keys.iter().any(|x| x == k) {
                        keys.push(k.clone());
                    }
                }
            }
        }
        keys.sort();
        let use_label = keys.is_empty();
        if use_label {
            keys.push("entity".to_string());
        }
        let columns: Vec<Column> = keys
            .iter()
            .map(|k| Column {
                key: k.clone(),
                title: k.clone(),
                align: Align::Left,
            })
            .collect();
        let rows = entities
            .iter()
            .map(|e| {
                let key = e
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let cells = if use_label {
                    vec![GridCell::text(entity_label(e))]
                } else {
                    let props = e.get("props");
                    keys.iter()
                        .map(|k| GridCell::text(prop_str(props.and_then(|p| p.get(k)))))
                        .collect()
                };
                GridRow { key, cells }
            })
            .collect();
        (columns, rows)
    }
}

impl Widget for TableWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route(self.route())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (columns, rows) = self.grid_rows(snap);
        self.grid.render(&columns, &rows)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (columns, rows) = self.grid_rows(snap);
        let source = self.type_name.clone();
        grid_key(&mut self.grid, key, &columns, &rows, &source)
    }
    fn grid(&self) -> Option<&crate::console::grid::Grid> {
        Some(&self.grid)
    }
    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn grid_data(&self, snap: &Snapshot) -> Option<(Vec<Column>, Vec<GridRow>)> {
        Some(self.data(snap))
    }
    fn grid_source(&self) -> String {
        self.type_name.clone()
    }
    fn selection(&self, snap: &Snapshot) -> Option<Value> {
        let (c, r) = self.grid_rows(snap);
        let key = self.grid.selected_key(&c, &r)?;
        entity_selection(snap, &self.route(), &self.type_name, &key)
    }
}

