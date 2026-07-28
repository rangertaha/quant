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
                                // Through `gnum`: a figure is a rendering AND a
                                // quantity, and `position eq 0` on a flat bot
                                // matched nothing while the cell read `0.0000`.
                                gnum(b, "position"),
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
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/bots".into())]
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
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
        "bots".into()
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
                        // An ABSENT return is not a flat one. `unwrap_or(0.0)`
                        // drew a still-running or failed run as a green
                        // "+0.00%" — a P&L figure the run never reported,
                        // indistinguishable from a real break-even.
                        let ret = r.get("total_return").and_then(Value::as_f64);
                        let cell = match ret {
                            Some(x) => GridCell::text(format!("{:+.2}%", x * 100.0))
                                .valued(x * 100.0)
                                .toned(if x >= 0.0 { Tone::Ok } else { Tone::Danger }),
                            None => GridCell::text("—").toned(Tone::Muted),
                        };
                        GridRow {
                            key: sstr(r, "id"),
                            cells: vec![
                                GridCell::text(sstr(r, "id")),
                                GridCell::text(sstr(r, "kind")),
                                GridCell::text(sstr(r, "symbol")),
                                cell,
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
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route("/runs".into())]
    }
    /// `/runs` carries LIVE runs and their realised return, so this pane is a
    /// money pane and must say so. The default is `Other`, which `danger()` ranks
    /// BELOW `Testing` — so a pane of live P&L drew with the calmest border and
    /// no LIVE tag, quieter than the generated demo panes beside it.
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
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
        "runs".into()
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
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/brokers")
    }
    fn data_mode(&self, snap: &Snapshot) -> DataMode {
        system_mode(snap)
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
        "brokers".into()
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
                            gnum(a, "price"),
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
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        one_route("/alerts")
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
        "alerts".into()
    }
}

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

pub struct NoticesWidget {
    grid: Grid,
}

impl NoticesWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> NoticesWidget {
        let mut grid = Grid::from_config(config);
        // `/console/alerts` PREPENDS — the app pushes each new notice to the
        // front — so the top of the list is the live edge. Without this a cursor
        // parked on the newest notice is pushed down one place per alert and
        // drifts into history without the operator touching anything, which is
        // the failure `follow_stream` exists to prevent. The other two prepending
        // grids (`mock`, `news`) already opt in.
        grid.follow_stream();
        // Alert rules here cannot run (see `poll`), so an operator who wrote
        // some is told once rather than left with rules that look armed.
        if grid.alert_count() > 0 {
            grid.notice(
                "mid",
                "notices does not run alert rules — its own rows ARE the alerts".into(),
            );
        }
        NoticesWidget { grid }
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
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        // Local, app-maintained data — nothing to fetch from the server.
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
        "notices".into()
    }
    /// The ONE grid that must not evaluate alert rules.
    ///
    /// Its rows ARE the alerts: a rule firing here appends a notice, which is a
    /// new row with a new key, which the next poll sees as a fresh crossing —
    /// an unbounded feedback loop with a POST behind each turn. Its config
    /// notices still drain; the rules do not run, and a config that has some
    /// says so once, from `new`.
    fn poll(&mut self, _snap: &Snapshot) -> Vec<Request> {
        drain_notices(&mut self.grid, "notices")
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
    /// The record id the first `d` armed on — not a bare flag. A refresh can
    /// reorder the rows between the two presses, and an index-based cursor
    /// would then delete a DIFFERENT record than the one the operator saw.
    delete_armed: Option<String>,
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
            delete_armed: None,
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
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        vec![DataKey::Route(self.route())]
    }
    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        let (c, r) = self.grid_rows(snap);
        if r.is_empty() {
            return vec![Row {
                key: "empty".into(),
                cells: vec![Cell::text("no records — n to create").toned(Tone::Muted)],
            }];
        }
        self.grid.render(&c, &r)
    }
    fn on_key(&mut self, key: Chord, snap: &Snapshot) -> KeyOutcome {
        let (columns, rows) = self.grid_rows(snap);
        // FIRST, before any CRUD key: if the grid owns this key, it gets it.
        // Checked ahead of `n` too — typing "nasdaq" into a search used to open
        // the create form on the first character. And `owns_keys` rather than
        // "is it searching": in EDIT mode `d` deletes a filter rule, and this
        // widget used to intercept it and delete the RECORD from the server
        // with no confirm.
        if self.grid.owns_keys() {
            self.delete_armed = None;
            return grid_key(&mut self.grid, key, &columns, &rows, &self.type_name);
        }
        // 'n' (create) works even with no records.
        if key.code == KeyCode::Char('n') {
            self.delete_armed = None;
            return KeyOutcome::Effect(vec![Request::New {
                type_name: self.type_name.clone(),
            }]);
        }
        let current = self.grid.selected_key(&columns, &rows);
        let armed = std::mem::take(&mut self.delete_armed);
        match key.code {
            // `Enter` ALONE opens the record. `e` used to do it too, and `e`
            // is now how every pane opens its own CONFIGURATION — so a records
            // pane that kept it would be the one pane whose config was
            // unreachable by key, because this arm runs before the grid ever
            // sees the chord. `Enter` was always the primary gesture here and
            // loses nothing by being the only one.
            KeyCode::Enter => match current {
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
                // Confirm the SAME record is still selected. The cursor is a
                // position, so a refresh landing between the two presses can
                // slide a different row under it — re-arming on the new one is
                // the safe answer, and the operator presses `d` again having
                // seen what is now selected.
                (Some(armed_id), Some(id)) if armed_id == id => {
                    KeyOutcome::Effect(vec![Request::Delete {
                        type_name: self.type_name.clone(),
                        id,
                    }])
                }
                (_, current) => {
                    self.delete_armed = current; // first d: arm on this record
                    KeyOutcome::Consumed
                }
            },
            // Navigation + search fall through to the grid.
            _ => grid_key(&mut self.grid, key, &columns, &rows, &self.type_name),
        }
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

/// Browse the plugins with an identity cursor; Enter opens the config form.
pub struct PluginsWidget {
    sel: Option<String>,
    /// Rows the pane can show, and where the window starts.
    ///
    /// This widget has no `Grid`, so nothing was windowing it: `view` emitted a
    /// row per plugin and the app's own offset is only ever moved by the WHEEL.
    /// With thirty plugins in a ten-row pane, `j` moved the `▸` onto a row that
    /// was never drawn — the key looked dead after the tenth press, and `Enter`
    /// then opened the config form for a plugin the operator could not see.
    height: usize,
    top: usize,
}

impl PluginsWidget {
    pub(crate) fn new() -> PluginsWidget {
        PluginsWidget {
            sel: None,
            height: 0,
            top: 0,
        }
    }

    /// Keep the window over the selection — [`super::super::ui::window_start`],
    /// the one scroll rule, rather than a fourth implementation of it.
    fn settle(&mut self, names: &[String]) {
        let sel = self
            .sel
            .as_deref()
            .and_then(|s| names.iter().position(|n| n == s))
            .unwrap_or(0);
        self.top = super::super::ui::window_start(self.top, sel, self.height, names.len());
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
        // The window this pane can actually draw. Without it the marker walks
        // off the bottom and `Enter` acts on a row nobody can see.
        //
        // Recomputed here rather than trusted from `self.top`, so a list that
        // shrank under a stored offset corrects itself on the next paint instead
        // of drawing a blank pane.
        let height = if self.height == 0 { ps.len() } else { self.height };
        // Follow the SELECTION when there is one; otherwise just stay inside
        // the list. Defaulting a missing selection to row 0 would drag the
        // window home on the next paint after every wheel — the same
        // selection-follow-beats-scrolling trap the grid already has a name for.
        let top = match self
            .sel
            .as_deref()
            .and_then(|s| ps.iter().position(|p| sstr(p, "name") == s))
        {
            Some(sel) => super::super::ui::window_start(self.top, sel, height, ps.len()),
            None => self.top.min(ps.len().saturating_sub(height)),
        };
        ps.iter()
            .skip(top)
            .take(height)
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
    fn on_area(&mut self, _w: u16, h: u16) {
        self.height = h as usize;
    }
    /// The wheel moves THIS widget's window.
    ///
    /// Taken rather than left to the app's per-pane offset: with the widget
    /// windowing itself for the keyboard, a second offset applied on top of it
    /// would be two scroll positions for one list, and the app's — which only
    /// the wheel ever moves — would fight the selection.
    fn on_scroll(&mut self, up: bool, snap: &Snapshot) -> KeyOutcome {
        const STEP: usize = 3;
        let len = self.names(snap).len();
        let max = len.saturating_sub(self.height);
        let next = if up {
            self.top.saturating_sub(STEP)
        } else {
            (self.top + STEP).min(max)
        };
        if next == self.top {
            return KeyOutcome::Ignored;
        }
        self.top = next;
        // Carry the selection with the window, the way a grid's cursor moves
        // when it is scrolled off. Left behind, it would drag the window
        // straight back on the next paint and the wheel would look broken.
        if self.height > 0 {
            let names = self.names(snap);
            if let Some(i) = self
                .sel
                .as_deref()
                .and_then(|s| names.iter().position(|n| n == s))
            {
                let last = next + self.height - 1;
                if i < next {
                    self.sel = names.get(next).cloned();
                } else if i > last {
                    self.sel = names.get(last).cloned();
                }
            }
        }
        KeyOutcome::Consumed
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
                self.settle(&names);
                KeyOutcome::Consumed
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.sel = Some(names[cur.saturating_sub(1)].clone());
                self.settle(&names);
                KeyOutcome::Consumed
            }
            // `Enter` alone — see `RecordsWidget`: `e` opens a pane's config.
            KeyCode::Enter => KeyOutcome::Effect(vec![Request::EditPlugin {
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

/// A grid backed by a **data source** rather than a server route.
///
/// What a source's state should SAY on the pane, or `None` when it is fine.
///
/// `stopped` counts: a stream the peer closed keeps its last rows and looks
/// exactly like a live one that has gone quiet.
fn state_note(view: &super::SourceView) -> Option<String> {
    let bad = matches!(
        view.state.as_str(),
        "failed" | "retrying" | "lagging" | "stopped"
    );
    if !bad {
        return None;
    }
    Some(match &view.error {
        Some(e) => format!("⚠ {} — {e}", view.state),
        None => format!("⚠ {} — the rows below are the last that arrived", view.state),
    })
}

/// The widget an operator gets by picking a source on the SOURCE tab: it names
/// a source, the supervisor runs the driver, and this draws whatever comes
/// back. It knows nothing about SQL, sockets or retries — only that a source
/// with this name may have produced a table.
///
/// The state is drawn as a row, not merely used for a title tint. A grid that
/// has gone quiet because its driver died at 3am and one whose query
/// legitimately returns nothing are the same empty box otherwise, which is the
/// failure the whole supervisor exists to prevent — it would be undone here by
/// rendering only the rows.
pub struct DataWidget {
    source: String,
    grid: Grid,
}

impl DataWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> DataWidget {
        DataWidget {
            source: config
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            grid: Grid::from_config(config),
        }
    }

    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        match snap.source(&self.source) {
            Some(view) => {
                let mut rows = view.table.rows.clone();
                // The STATE, drawn as a row — which is what this widget's doc
                // says it does, and what it had stopped doing. The supervisor
                // keeps the last table when a driver dies, so a failed source
                // rendered the same forty rows forever: no title tint (the frame
                // carries only LIVE and rename), no progress (`source_progress`
                // returns None for Failed), and, until the trait's `health`
                // learned to ask, an `ok` on the health board beside the
                // source's own `down`. Nothing on the pane said anything was
                // wrong.
                if let Some(note) = state_note(view) {
                    let n = view.table.columns.len().max(1);
                    let mut cells = vec![GridCell::text(note).toned(Tone::Danger)];
                    cells.resize(n, GridCell::text(""));
                    rows.insert(
                        0,
                        GridRow {
                            // Reserved, so it cannot collide with a data row —
                            // the cursor and a delete are held by this.
                            key: "__source_state__".into(),
                            cells,
                        },
                    );
                }
                (view.table.columns.clone(), rows)
            }
            // Not running yet, or no source configured. One column and a row
            // saying which, rather than a blank box the operator has to guess at.
            None => (
                vec![gcol("status", "status", Align::Left)],
                vec![GridRow {
                    key: "status".into(),
                    cells: vec![GridCell::text(if self.source.is_empty() {
                        "no data source selected — open the config and pick one".to_string()
                    } else {
                        format!("{}: not running", self.source)
                    })
                    .toned(Tone::Muted)],
                }],
            ),
        }
    }
}

impl Widget for DataWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        if self.source.is_empty() {
            Vec::new()
        } else {
            vec![DataKey::Source(self.source.clone())]
        }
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
    /// The SOURCE it reads, not the widget kind: this names the alerts a pane
    /// raises, and every source pane answering "source" made an alert from the
    /// fills feed indistinguishable from one from the prices feed. Falls back
    /// to the kind when no source is configured — a pane that reads nothing
    /// cannot raise an alert anyway, but a blank attribution would be worse
    /// than a vague one.
    fn grid_source(&self) -> String {
        if self.source.is_empty() {
            "source".into()
        } else {
            self.source.clone()
        }
    }
}

/// Every data-source service: what it is, what it is doing, and what broke.
///
/// This is the whole reason the console runs a supervisor rather than spawning
/// tasks and hoping. A source that died at 3am and a source with nothing to say
/// produce the same empty grid; the difference only exists if something shows
/// it. Driven by `:sources start|stop|restart <name>`.
///
/// It reads the snapshot like any other widget rather than holding a reference
/// to the supervisor — a widget that could reach the supervisor could also stop
/// a service from inside `view`, which is a render pass.
pub struct SourcesWidget {
    grid: Grid,
}

impl SourcesWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> SourcesWidget {
        SourcesWidget {
            grid: Grid::from_config(config),
        }
    }

    pub(crate) fn data(&self, snap: &Snapshot) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("source", "source", Align::Left),
            gcol("state", "state", Align::Left),
            gcol("rows", "rows", Align::Right),
            gcol("seen", "seen", Align::Right),
            gcol("quiet", "quiet", Align::Right),
            gcol("detail", "detail", Align::Left),
        ];
        let rows = snap
            .source_names()
            .into_iter()
            .filter_map(|name| {
                let view = snap.source(&name)?;
                // A failing source is toned by its state, so the eye lands on
                // it without reading the column.
                let tone = match view.state.as_str() {
                    "failed" => Tone::Danger,
                    "retrying" | "lagging" => Tone::Warn,
                    "running" => Tone::Ok,
                    _ => Tone::Muted,
                };
                Some(GridRow {
                    key: name.clone(),
                    cells: vec![
                        GridCell::text(name),
                        GridCell::text(view.state.clone()).toned(tone),
                        GridCell::text(view.table.len().to_string())
                            .valued(view.table.len() as f64),
                        GridCell::text(view.received.to_string()).valued(view.received as f64),
                        // "never" is the tell for a source that connected and
                        // has said nothing since — indistinguishable from a
                        // healthy quiet one without it.
                        GridCell::text(match view.quiet_for {
                            Some(s) => format!("{s}s"),
                            None => "never".into(),
                        })
                        .toned(if view.quiet_for.is_none() {
                            Tone::Warn
                        } else {
                            Tone::Text
                        }),
                        GridCell::text(match (&view.error, view.dropped) {
                            (Some(e), _) => e.clone(),
                            (None, d) if d > 0 => format!("{d} batches dropped"),
                            _ => String::new(),
                        })
                        .toned(Tone::Muted),
                    ],
                })
            })
            .collect();
        (columns, rows)
    }
}

impl Widget for SourcesWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta::grid()
    }
    fn data_needs(&self) -> Vec<DataKey> {
        // It reports on whatever is already running; asking for a source here
        // would start one just by looking at the list.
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
        "sources".into()
    }
}

#[cfg(test)]
mod records_key_tests {
    use super::*;
    use crate::console::grid::Mode;

    fn cfg(t: &str) -> BTreeMap<String, Value> {
        BTreeMap::from([("type".to_string(), Value::from(t))])
    }

    fn chord(c: char) -> Chord {
        Chord {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        }
    }

    fn snap_with(ids: &[&str]) -> Snapshot {
        let mut s = Snapshot::default();
        let entities: Vec<Value> = ids
            .iter()
            .map(|id| serde_json::json!({"id": id, "props": {"name": id}}))
            .collect();
        s.insert(
            "/entity/of/trader",
            serde_json::json!({"entities": entities}),
        );
        s
    }

    /// The grid owns its keys. Before this, `d` in EDIT mode — where the grid's
    /// own `d` deletes a filter RULE — was intercepted here and deleted the
    /// RECORD from the server, with no confirm anywhere.
    #[test]
    fn crud_keys_never_fire_while_the_grid_owns_the_key() {
        let snap = snap_with(&["entity:a", "entity:b"]);
        let mut w = RecordsWidget::new(&cfg("trader"));
        let _ = w.view(&snap);

        w.on_key(chord('e'), &snap); // enter the grid's edit mode
        assert_eq!(w.grid.mode_str(), "edit");
        assert!(w.grid.owns_keys());

        for c in ['d', 'e', 'n', 'r'] {
            if let KeyOutcome::Effect(reqs) = w.on_key(chord(c), &snap) {
                panic!("'{c}' escaped to the server as {reqs:?}");
            }
        }
        assert!(
            w.delete_armed.is_none(),
            "never armed while the grid owns keys"
        );
    }

    /// Arming remembers WHICH record. The cursor is a position, so a refresh
    /// between the two presses can slide a different row under it — deleting
    /// that one would destroy a record the operator never looked at.
    #[test]
    fn a_second_d_on_a_different_record_re_arms_instead_of_deleting() {
        let snap = snap_with(&["entity:a", "entity:b"]);
        let mut w = RecordsWidget::new(&cfg("trader"));
        let _ = w.view(&snap);

        assert!(matches!(w.on_key(chord('d'), &snap), KeyOutcome::Consumed));
        let armed = w
            .delete_armed
            .clone()
            .expect("armed on the selected record");

        // The row under the cursor changes identity before the second press.
        let moved = snap_with(&["entity:z", "entity:a", "entity:b"]);
        if let KeyOutcome::Effect(reqs) = w.on_key(chord('d'), &moved) {
            panic!("deleted a record the operator never selected: {reqs:?}");
        }
        assert_ne!(
            w.delete_armed.as_deref(),
            Some(armed.as_str()),
            "re-armed on whatever is selected now"
        );

        // The ordinary path still works: same record twice deletes it.
        let mut w2 = RecordsWidget::new(&cfg("trader"));
        let _ = w2.view(&snap);
        assert!(matches!(w2.on_key(chord('d'), &snap), KeyOutcome::Consumed));
        assert!(matches!(
            w2.on_key(chord('d'), &snap),
            KeyOutcome::Effect(_)
        ));
    }

    /// Typing a search must not fire CRUD: the first character of "nasdaq" used
    /// to open the create form.
    #[test]
    fn typing_a_search_does_not_open_the_create_form() {
        let snap = snap_with(&["entity:a"]);
        let mut w = RecordsWidget::new(&cfg("trader"));
        let _ = w.view(&snap);
        w.on_key(chord('/'), &snap);
        assert!(w.grid.is_capturing());
        for c in "nasdaq".chars() {
            if let KeyOutcome::Effect(reqs) = w.on_key(chord(c), &snap) {
                panic!("'{c}' escaped while typing: {reqs:?}");
            }
        }
    }

    /// An unknown number is drawn as unknown, never as a value.
    ///
    /// `snum` mapped a MISSING key to `—` but a JSON `null` to the word
    /// "null" — printed in a numeric column, and used as the notices row KEY,
    /// where every null-`seq` row then collided on the identity "null". And a
    /// run with no return was drawn as a green `+0.00%`: a P&L figure the run
    /// never reported, indistinguishable from a real break-even.
    #[test]
    fn a_null_is_drawn_as_unknown_not_as_data() {
        assert_eq!(snum(&serde_json::json!({ "price": null }), "price"), "—");
        assert_eq!(snum(&serde_json::json!({}), "price"), "—");
        assert_eq!(snum(&serde_json::json!({ "price": 12.5 }), "price"), "12.5");

        let mut snap = Snapshot::default();
        snap.insert(
            "/runs",
            serde_json::json!({ "runs": [
                { "id": "done", "kind": "backtest", "symbol": "BTC", "total_return": 0.0 },
                { "id": "running", "kind": "paper", "symbol": "BTC", "total_return": null },
            ]}),
        );
        let (_, rows) = RunsWidget::new(&BTreeMap::new()).data(&snap);
        let ret = |i: usize| rows[i].cells[3].clone();
        assert_eq!(
            ret(0).text,
            "+0.00%",
            "a real break-even still reads as one"
        );
        assert_eq!(ret(0).tone, Tone::Ok);
        assert_eq!(ret(1).text, "—", "an absent return is not a flat one");
        assert_eq!(ret(1).tone, Tone::Muted);
        assert_eq!(ret(1).num, None, "and it is not comparable as zero");
    }

    /// Sanity: in NORMAL mode the widget still owns its CRUD keys — and `e`
    /// is NOT one of them any more.
    ///
    /// `e` opens a pane's CONFIGURATION now, everywhere. This arm runs before
    /// the grid sees the chord, so a records pane that kept `e` would be the
    /// one pane whose config was unreachable by key. `Enter` opens the record
    /// and always did.
    #[test]
    fn crud_keys_still_work_in_normal_mode() {
        let snap = snap_with(&["entity:a"]);
        let mut w = RecordsWidget::new(&cfg("trader"));
        let _ = w.view(&snap);
        assert_eq!(w.grid.mode_str(), "normal");
        assert!(matches!(w.on_key(chord('n'), &snap), KeyOutcome::Effect(_)));
        assert!(
            matches!(
                w.on_key(
                    Chord {
                        code: KeyCode::Enter,
                        ctrl: false,
                        alt: false
                    },
                    &snap
                ),
                KeyOutcome::Effect(_)
            ),
            "Enter opens the record"
        );
        // And `e` reaches the GRID, which takes it into edit mode — the pane's
        // config — rather than being swallowed here.
        let _ = w.on_key(chord('e'), &snap);
        assert_eq!(w.grid.mode_str(), "edit", "`e` opens the pane's config");
        let _ = Mode::Normal; // the import documents what "owns_keys" excludes
    }

    /// An alert from a source pane names the SOURCE, not the widget kind.
    ///
    /// Regression: every `source` widget answered "source", so an alert raised
    /// by the fills feed and one raised by the prices feed were logged under
    /// the same name — the alerts pane could not tell an operator which feed
    /// crossed its threshold. `table`/`records` already answer their type.
    #[test]
    fn a_source_pane_attributes_its_alerts_to_the_source_it_reads() {
        let config = BTreeMap::from([
            ("source".to_string(), Value::from("prices")),
            (
                "alerts".to_string(),
                serde_json::json!([
                    {"col": "px", "op": "gt", "value": "10", "severity": "high", "message": "spike"}
                ]),
            ),
        ]);
        let mut w = DataWidget::new(&config);
        let mut snap = Snapshot::default();
        snap.set_source(
            "prices",
            SourceView {
                table: crate::console::table::Table::from_json(&serde_json::json!([{"px": "42"}])),
                state: "running".into(),
                error: None,
                received: 1,
                quiet_for: Some(0),
                dropped: 0,
            },
        );
        let reqs = w.poll(&snap);
        match reqs.as_slice() {
            [Request::Alert { source, .. }] => assert_eq!(source, "prices"),
            other => panic!("expected one alert naming the source, got {other:?}"),
        }
        // With none configured it still says what kind of pane it is.
        assert_eq!(DataWidget::new(&BTreeMap::new()).grid_source(), "source");
    }
}
