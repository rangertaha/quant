//! Built-in widget implementations (widget-contract.md). Each is a thin host
//! over the shared core in the parent module: the `Widget` trait, the semantic
//! row/cell types, the `Grid` interaction substrate, and the grid-adapter
//! helpers (`gcol`/`grid_key`/`grid_poll`/…). To add a widget: implement
//! `Widget` here and register its kind in the parent `build`/`catalog`.

use std::collections::BTreeMap;

use crossterm::event::KeyCode;
use serde_json::Value;

use super::*;
use crate::console::grid::{Column, Grid, GridCell, GridRow};
use crate::console::trie::Chord;

/// The bot fleet — one row per bot, on the shared Grid (scroll/search/visual/
/// edit for free; `RUNNING` stays ok-toned).
pub struct BotsWidget {
    grid: Grid,
}

impl BotsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> BotsWidget {
        BotsWidget {
            grid: Grid::from_config(config),
        }
    }
    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("name", "name", Align::Left),
            gcol("instrument", "instrument", Align::Left),
            gcol("state", "state", Align::Left),
            gcol("position", "position", Align::Right),
        ];
        let rows = snap
            .get("/bots")
            .and_then(|v| v.get("bots"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|b| {
                        let state = sstr(b, "state");
                        let stone = if state == "RUNNING" {
                            Tone::Ok
                        } else {
                            Tone::Muted
                        };
                        GridRow {
                            key: sstr(b, "name"),
                            cells: vec![
                                GridCell::text(sstr(b, "name")),
                                GridCell::text(sstr(b, "instrument")),
                                GridCell::text(state).toned(stone),
                                GridCell::text(sstr(b, "position")),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for BotsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/bots".into())]
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "bots")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "bots")
    }
    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// The recent runs — id, kind, symbol, return (formatted `+x.xx%`, colored by
/// sign), on the shared Grid.
pub struct RunsWidget {
    grid: Grid,
}

impl RunsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> RunsWidget {
        RunsWidget {
            grid: Grid::from_config(config),
        }
    }
    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("id", "id", Align::Left),
            gcol("kind", "kind", Align::Left),
            gcol("symbol", "symbol", Align::Left),
            gcol("return", "return", Align::Right),
        ];
        let rows = snap
            .get("/runs")
            .and_then(|v| v.get("runs"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|r| {
                        let ret = r.get("total_return").and_then(Value::as_f64).unwrap_or(0.0);
                        let tone = if ret >= 0.0 { Tone::Ok } else { Tone::Danger };
                        GridRow {
                            key: sstr(r, "id"),
                            cells: vec![
                                GridCell::text(sstr(r, "id")),
                                GridCell::text(sstr(r, "kind")),
                                GridCell::text(sstr(r, "symbol")),
                                GridCell::text(format!("{:+.2}%", ret * 100.0)).toned(tone),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for RunsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/runs".into())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "runs")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "runs")
    }
    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// The account summary — equity, allocated, exposure, kill switch.
pub struct AccountWidget;

impl Widget for AccountWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 20,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/account")
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(a) = snap.get("/account") else {
            return Vec::new();
        };
        let kill = a
            .get("kill_switch")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        vec![
            Row {
                key: "equity".into(),
                cells: vec![Cell::text("equity"), Cell::num(snum(a, "equity"))],
            },
            Row {
                key: "allocated".into(),
                cells: vec![Cell::text("allocated"), Cell::num(snum(a, "allocated"))],
            },
            Row {
                key: "exposure".into(),
                cells: vec![Cell::text("exposure"), Cell::num(snum(a, "exposure"))],
            },
            Row {
                key: "kill".into(),
                cells: vec![
                    Cell::text("kill-switch"),
                    Cell::text(if kill { "TRIPPED" } else { "ok" }).toned(if kill {
                        Tone::Danger
                    } else {
                        Tone::Ok
                    }),
                ],
            },
        ]
    }
}

/// The connectable brokers — link/mode/creds, on the shared Grid.
pub struct BrokersWidget {
    grid: Grid,
}

impl BrokersWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> BrokersWidget {
        BrokersWidget {
            grid: Grid::from_config(config),
        }
    }
    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("name", "name", Align::Left),
            gcol("link", "link", Align::Left),
            gcol("mode", "mode", Align::Left),
            gcol("creds", "creds", Align::Left),
        ];
        let rows = snap
            .get("/brokers")
            .and_then(|v| v.get("brokers"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|b| {
                        let connected =
                            b.get("connected").and_then(Value::as_bool).unwrap_or(false);
                        let paper = b.get("paper").and_then(Value::as_bool).unwrap_or(true);
                        let creds = b
                            .get("credentialsResolved")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        GridRow {
                            key: sstr(b, "name"),
                            cells: vec![
                                GridCell::text(sstr(b, "name")),
                                GridCell::text(if connected {
                                    "● connected"
                                } else {
                                    "○ standby"
                                })
                                .toned(if connected {
                                    Tone::Ok
                                } else {
                                    Tone::Muted
                                }),
                                GridCell::text(if paper { "paper" } else { "LIVE" })
                                    .toned(if paper { Tone::Muted } else { Tone::Warn }),
                                GridCell::text(if creds { "creds ok" } else { "—" })
                                    .toned(if creds { Tone::Ok } else { Tone::Muted }),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for BrokersWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 28,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/brokers")
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "brokers")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "brokers")
    }
    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// Order-flow counters parsed from the Prometheus `/metrics` text.
pub struct FlowWidget;

impl Widget for FlowWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/metrics")
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(text) = snap.get("/metrics").and_then(Value::as_str) else {
            return vec![Row {
                key: "off".into(),
                cells: vec![Cell::text("metrics off").toned(Tone::Muted)],
            }];
        };
        let total = |needle: &str| -> u64 {
            text.lines()
                .filter(|l| l.starts_with("quant_") && l.contains(needle))
                .filter_map(|l| l.rsplit_once(' ').and_then(|(_, v)| v.parse::<f64>().ok()))
                .map(|f| f as u64)
                .sum()
        };
        let rejected = total("rejected");
        vec![
            Row {
                key: "proposed".into(),
                cells: vec![
                    Cell::text("proposed"),
                    Cell::num(total("proposed").to_string()),
                ],
            },
            Row {
                key: "approved".into(),
                cells: vec![
                    Cell::text("approved"),
                    Cell::num(total("approved").to_string()),
                ],
            },
            Row {
                key: "fills".into(),
                cells: vec![Cell::text("fills"), Cell::num(total("fills").to_string())],
            },
            Row {
                key: "rejected".into(),
                cells: vec![
                    Cell::text("rejected"),
                    Cell::num(rejected.to_string()).toned(if rejected > 0 {
                        Tone::Danger
                    } else {
                        Tone::Ok
                    }),
                ],
            },
        ]
    }
}

/// The armed price alerts, on the shared Grid.
pub struct AlertsWidget {
    grid: Grid,
}

impl AlertsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> AlertsWidget {
        AlertsWidget {
            grid: Grid::from_config(config),
        }
    }
    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("symbol", "symbol", Align::Left),
            gcol("op", "op", Align::Left),
            gcol("price", "price", Align::Right),
        ];
        let rows = snap
            .get("/alerts")
            .and_then(|v| v.get("alerts"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|a| GridRow {
                        key: sstr(a, "id"),
                        cells: vec![
                            GridCell::text(sstr(a, "symbol")),
                            GridCell::text(sstr(a, "op")),
                            GridCell::text(snum(a, "price")),
                        ],
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for AlertsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/alerts")
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "alerts")
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        grid_poll(&mut self.grid, &c, &r, "alerts")
    }
    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// Console-local notices — the alerts this console has fired from grid rules,
/// newest first. Reads the synthetic `/console/alerts` the app maintains (no
/// server route), on the shared Grid.
pub struct NoticesWidget {
    grid: Grid,
}

impl NoticesWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> NoticesWidget {
        NoticesWidget {
            grid: Grid::from_config(config),
        }
    }
    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("severity", "severity", Align::Left),
            gcol("source", "source", Align::Left),
            gcol("message", "message", Align::Left),
        ];
        let rows = snap
            .get("/console/alerts")
            .and_then(|v| v.get("alerts"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|a| {
                        let sev = sstr(a, "severity");
                        GridRow {
                            key: snum(a, "seq"),
                            cells: vec![
                                GridCell::text(sev.clone()).toned(severity_tone(&sev)),
                                GridCell::text(sstr(a, "source")),
                                GridCell::text(sstr(a, "message")),
                            ],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for NoticesWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 24,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        // Local, app-maintained data — nothing to fetch from the server.
        Vec::new()
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        grid_key(&mut self.grid, key, &c, &r, "notices")
    }
    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}

/// A read-only detail of the record selected in another widget of the same
/// console. Reads the app-maintained `/console/selection` (`{type, id, props}`)
/// and shows its properties as a key/value table — the master-detail pane.
pub struct DetailWidget;

impl Widget for DetailWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 16,
            min_h: 2,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        // Local, app-maintained selection — nothing to fetch.
        Vec::new()
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(sel) = snap.get("/console/selection") else {
            return vec![Row {
                key: "empty".into(),
                cells: vec![Cell::text("no selection").toned(Tone::Muted)],
            }];
        };
        let type_name = sel.get("type").and_then(Value::as_str).unwrap_or("");
        let id = sel.get("id").and_then(Value::as_str).unwrap_or("");
        let mut rows = vec![Row {
            key: "__hdr__".into(),
            cells: vec![
                Cell::text(type_name).toned(Tone::Muted),
                Cell::text(id).toned(Tone::Muted),
            ],
        }];
        if let Some(props) = sel.get("props").and_then(Value::as_object) {
            for (k, v) in props {
                rows.push(Row {
                    key: k.clone(),
                    cells: vec![
                        Cell::text(k.clone()).toned(Tone::Muted),
                        Cell::text(prop_str(Some(v))),
                    ],
                });
            }
        }
        rows
    }
}

/// Browse records of one entity type on the shared Grid (scroll/search for
/// free), with entity CRUD layered on top: `n` new, `e`/Enter edit, `r`
/// relations, `dd` delete — all acting on the grid's cursor row. The type comes
/// from `config["type"]`.
pub struct RecordsWidget {
    type_name: String,
    grid: Grid,
    /// First `d` of a `dd` delete (armed until the next key).
    delete_armed: bool,
}

impl RecordsWidget {
    pub(crate) fn new(config: &BTreeMap<String, Value>) -> RecordsWidget {
        RecordsWidget {
            type_name: config
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            grid: Grid::from_config(config),
            delete_armed: false,
        }
    }

    fn route(&self) -> String {
        format!("/entity/of/{}", self.type_name)
    }

    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![gcol("record", "record", Align::Left)];
        let rows = snap
            .get(&self.route())
            .and_then(|v| v.get("entities"))
            .and_then(Value::as_array)
            .map(|es| {
                es.iter()
                    .map(|e| GridRow {
                        key: e
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        cells: vec![GridCell::text(entity_label(e))],
                    })
                    .collect()
            })
            .unwrap_or_default();
        (columns, rows)
    }
}

impl Widget for RecordsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 16,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route(self.route())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.data(snap);
        if r.is_empty() {
            return vec![Row {
                key: "empty".into(),
                cells: vec![Cell::text("no records — n to create").toned(Tone::Muted)],
            }];
        }
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        // 'n' (create) works even with no records.
        if key.code == KeyCode::Char('n') {
            self.delete_armed = false;
            return KeyOutcome::Effect(vec![Request::New {
                type_name: self.type_name.clone(),
            }]);
        }
        let (columns, rows) = self.data(snap);
        // While typing a search, every key belongs to the grid.
        if self.grid.mode_str() == "search" {
            self.delete_armed = false;
            return grid_key(&mut self.grid, key, &columns, &rows, &self.type_name);
        }
        let current = self.grid.selected_key(&columns, &rows);
        let armed = std::mem::take(&mut self.delete_armed);
        match key.code {
            KeyCode::Enter | KeyCode::Char('e') => match current {
                Some(id) => KeyOutcome::Effect(vec![Request::Edit {
                    type_name: self.type_name.clone(),
                    id,
                }]),
                None => KeyOutcome::Consumed,
            },
            KeyCode::Char('r') => match current {
                Some(id) => KeyOutcome::Effect(vec![Request::Relations {
                    type_name: self.type_name.clone(),
                    id,
                }]),
                None => KeyOutcome::Consumed,
            },
            KeyCode::Char('d') => match (armed, current) {
                (true, Some(id)) => KeyOutcome::Effect(vec![Request::Delete {
                    type_name: self.type_name.clone(),
                    id,
                }]),
                _ => {
                    self.delete_armed = true; // first d: arm
                    KeyOutcome::Consumed
                }
            },
            // Navigation + search fall through to the grid.
            _ => grid_key(&mut self.grid, key, &columns, &rows, &self.type_name),
        }
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        let source = self.type_name.clone();
        grid_poll(&mut self.grid, &c, &r, &source)
    }
    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn selection(&self, snap: &Snapshot) -> Option<Value> {
        let (c, r) = self.data(snap);
        let key = self.grid.selected_key(&c, &r)?;
        entity_selection(snap, &self.route(), &self.type_name, &key)
    }
}

/// Browse the plugins with an identity cursor; Enter opens the config form.
pub struct PluginsWidget {
    sel: Option<String>,
}

impl PluginsWidget {
    pub(crate) fn new() -> PluginsWidget {
        PluginsWidget { sel: None }
    }
    fn names(&self, snap: &Snapshot) -> Vec<String> {
        snap.get("/plugins")
            .and_then(|v| v.get("plugins"))
            .and_then(Value::as_array)
            .map(|ps| {
                ps.iter()
                    .filter_map(|p| p.get("name").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Widget for PluginsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 20,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/plugins")
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let Some(ps) = snap
            .get("/plugins")
            .and_then(|v| v.get("plugins"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        ps.iter()
            .map(|p| {
                let name = sstr(p, "name");
                let enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                let selected = self.sel.as_deref() == Some(name.as_str());
                Row {
                    key: name.clone(),
                    cells: vec![
                        Cell::text(if selected {
                            format!("▸ {name}")
                        } else {
                            format!("  {name}")
                        })
                        .toned(if selected {
                            Tone::Ok
                        } else {
                            Tone::Text
                        }),
                        Cell::text(sstr(p, "kind")).toned(Tone::Muted),
                        Cell::text(if enabled { "on" } else { "off" }).toned(if enabled {
                            Tone::Ok
                        } else {
                            Tone::Muted
                        }),
                    ],
                }
            })
            .collect()
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let names = self.names(snap);
        if names.is_empty() {
            return KeyOutcome::Ignored;
        }
        let cur = self
            .sel
            .as_deref()
            .and_then(|s| names.iter().position(|n| n == s))
            .unwrap_or(0);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.sel = Some(names[(cur + 1).min(names.len() - 1)].clone());
                KeyOutcome::Consumed
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.sel = Some(names[cur.saturating_sub(1)].clone());
                KeyOutcome::Consumed
            }
            KeyCode::Enter | KeyCode::Char('e') => KeyOutcome::Effect(vec![Request::EditPlugin {
                name: names[cur].clone(),
            }]),
            _ => {
                if self.sel.is_none() {
                    self.sel = Some(names[cur].clone());
                }
                KeyOutcome::Ignored
            }
        }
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

/// A table over an entity type, built on the shared [`Grid`](Grid)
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

    /// Build the grid's columns + rows from the snapshot (pure).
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
        WidgetMeta {
            min_w: 20,
            min_h: 3,
        }
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route(self.route())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (columns, rows) = self.data(snap);
        self.grid.render(&columns, &rows)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (columns, rows) = self.data(snap);
        let source = self.type_name.clone();
        grid_key(&mut self.grid, key, &columns, &rows, &source)
    }
    fn poll(&mut self, snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data(snap);
        let source = self.type_name.clone();
        grid_poll(&mut self.grid, &c, &r, &source)
    }
    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn selection(&self, snap: &Snapshot) -> Option<Value> {
        let (c, r) = self.data(snap);
        let key = self.grid.selected_key(&c, &r)?;
        entity_selection(snap, &self.route(), &self.type_name, &key)
    }
    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }
    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }
    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }
    fn wants_raw_keys(&self) -> bool {
        self.grid.is_capturing()
    }
    fn on_click(&mut self, _dx: u16, dy: u16, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.click_row(dy, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        let (c, r) = self.data(snap);
        if self.grid.scroll(up, &c, &r) {
            KeyOutcome::Consumed
        } else {
            KeyOutcome::Ignored
        }
    }
}
