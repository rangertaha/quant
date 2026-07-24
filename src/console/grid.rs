//! The **Grid** — the shared interaction substrate every data widget embeds
//! (widget-interaction.md). A widget hands the grid its columns and rows each
//! frame; the grid owns all interaction: modes, cursor, scroll, search, column
//! visibility, and highlight rules — so every widget behaves the same.
//!
//! State split: the host rebuilds `columns`/`rows` from the snapshot each call
//! (pure), while the grid keeps the *interaction* state (mode, cursor, search,
//! config) across refreshes. `handle_key` mutates it, `render` reads it. Scroll
//! offsets are derived from the cursor + area each render, so there is no scroll
//! state to keep in sync.

use std::collections::BTreeSet;

use serde_json::Value;

use super::trie::Chord;
use super::widget::{Align, Cell, Row, Tone};
use crossterm::event::KeyCode;

/// A grid column: a data key plus how to present it.
#[derive(Debug, Clone)]
pub struct Column {
    pub key: String,
    pub title: String,
    pub align: Align,
}

/// One cell of a grid row: display text plus the host's semantic tone (e.g.
/// `RUNNING` → ok). The grid overlays cursor/selection/highlight tones on top.
#[derive(Debug, Clone)]
pub struct GridCell {
    pub text: String,
    pub tone: Tone,
}

impl GridCell {
    pub fn text(s: impl Into<String>) -> GridCell {
        GridCell {
            text: s.into(),
            tone: Tone::Text,
        }
    }
    pub fn toned(mut self, tone: Tone) -> GridCell {
        self.tone = tone;
        self
    }
}

/// One data row: a stable identity and one cell per column (parallel to the
/// host's column order).
#[derive(Debug, Clone)]
pub struct GridRow {
    /// Stable identity of the row (used for visual-mode selection/submit).
    pub key: String,
    pub cells: Vec<GridCell>,
}

/// The interaction mode of a grid (widget-interaction.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// Row selection: `j`/`k` extend, `y`/`Enter` submit.
    Visual,
    /// In-widget config editor (column show/hide; more categories to come).
    Edit,
}

/// The result of routing a key to the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridEvent {
    /// The grid handled the key.
    Consumed,
    /// The grid did not handle it (let the tile layer see it).
    Ignored,
    /// Visual-mode submit: the selected row keys, to hand to a host action.
    Submit(Vec<String>),
    /// Edit-mode config change: the grid's config keys (`hidden`/`columns`/
    /// `highlights`) to merge into the widget's persisted config.
    ConfigChanged(Value),
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::Visual => "visual",
            Mode::Edit => "edit",
        }
    }
}

/// A comparison operator for highlight rules (and, later, filters/alerts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Contains,
    Gt,
    Lt,
}

impl Op {
    fn parse(s: &str) -> Option<Op> {
        Some(match s {
            "eq" | "=" | "==" => Op::Eq,
            "ne" | "!=" => Op::Ne,
            "contains" | "~" => Op::Contains,
            "gt" | ">" => Op::Gt,
            "lt" | "<" => Op::Lt,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Op::Eq => "eq",
            Op::Ne => "ne",
            Op::Contains => "contains",
            Op::Gt => "gt",
            Op::Lt => "lt",
        }
    }

    /// Evaluate `cell <op> value`. Numeric when both parse as numbers, else
    /// string semantics.
    fn test(self, cell: &str, value: &str) -> bool {
        let (c, v) = (cell.trim(), value.trim());
        match self {
            Op::Eq => c == v,
            Op::Ne => c != v,
            Op::Contains => c.to_lowercase().contains(&v.to_lowercase()),
            Op::Gt | Op::Lt => match (c.parse::<f64>(), v.parse::<f64>()) {
                (Ok(a), Ok(b)) => {
                    if self == Op::Gt {
                        a > b
                    } else {
                        a < b
                    }
                }
                _ => {
                    if self == Op::Gt {
                        c > v
                    } else {
                        c < v
                    }
                }
            },
        }
    }
}

/// A highlight rule: rows/cells where `col <op> value` take `tone`.
#[derive(Debug, Clone)]
pub struct Rule {
    pub col: String,
    pub op: Op,
    pub value: String,
    pub tone: Tone,
    /// `true` tones the whole row, `false` only the matching cell.
    pub whole_row: bool,
}

fn parse_tone(s: &str) -> Tone {
    match s.to_ascii_lowercase().as_str() {
        "muted" => Tone::Muted,
        "ok" | "good" => Tone::Ok,
        "warn" | "caution" => Tone::Warn,
        "danger" | "bad" | "error" => Tone::Danger,
        _ => Tone::Text,
    }
}

fn tone_str(tone: Tone) -> &'static str {
    match tone {
        Tone::Muted => "muted",
        Tone::Ok => "ok",
        Tone::Warn => "warn",
        Tone::Danger => "danger",
        _ => "text",
    }
}

fn rule_json(rule: &Rule) -> Value {
    serde_json::json!({
        "col": rule.col,
        "op": rule.op.as_str(),
        "value": rule.value,
        "tone": tone_str(rule.tone),
        "target": if rule.whole_row { "row" } else { "cell" },
    })
}

/// The grid's persistent interaction + config state.
pub struct Grid {
    mode: Mode,
    /// Cursor row, an index into the *filtered* rows.
    cursor: usize,
    /// Cursor column, an index into the *visible* columns.
    col: usize,
    /// Search query; empty when inactive. `searching` = currently typing it.
    query: String,
    searching: bool,
    /// Visual-mode selection anchor (the other end is the cursor).
    anchor: Option<usize>,
    area_w: u16,
    area_h: u16,
    /// Config (persisted in the widget's config): hidden columns + highlights.
    hidden: BTreeSet<String>,
    highlights: Vec<Rule>,
    /// Explicit column order/inclusion; empty = infer from the data.
    columns_cfg: Vec<String>,
}

impl Grid {
    /// Build from a widget's config (`hidden`, `highlights`, `columns`).
    pub fn from_config(config: &std::collections::BTreeMap<String, Value>) -> Grid {
        let hidden = config
            .get("hidden")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let columns_cfg = config
            .get("columns")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let highlights = config
            .get("highlights")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(parse_rule).collect())
            .unwrap_or_default();
        Grid {
            mode: Mode::Normal,
            cursor: 0,
            col: 0,
            query: String::new(),
            searching: false,
            anchor: None,
            area_w: 0,
            area_h: 0,
            hidden,
            highlights,
            columns_cfg,
        }
    }

    pub fn mode_str(&self) -> &'static str {
        if self.searching {
            "search"
        } else {
            self.mode.as_str()
        }
    }

    /// The key of the row the cursor is on, given the current data — the stable
    /// selection identity a host can act on (consumed by the visual-mode stage).
    #[allow(dead_code)]
    pub fn selected_key(&self, columns: &[Column], rows: &[GridRow]) -> Option<String> {
        let visible = self.filtered(columns, rows);
        visible
            .get(self.cursor.min(visible.len().saturating_sub(1)))
            .map(|r| r.key.clone())
    }

    pub fn set_area(&mut self, w: u16, h: u16) {
        self.area_w = w;
        self.area_h = h;
    }

    /// The visible (non-hidden) columns in effect, honoring an explicit order.
    fn visible_columns<'a>(&self, columns: &'a [Column]) -> Vec<&'a Column> {
        if self.columns_cfg.is_empty() {
            columns
                .iter()
                .filter(|c| !self.hidden.contains(&c.key))
                .collect()
        } else {
            self.columns_cfg
                .iter()
                .filter_map(|k| columns.iter().find(|c| &c.key == k))
                .filter(|c| !self.hidden.contains(&c.key))
                .collect()
        }
    }

    /// Rows passing the active search, as references in display order.
    fn filtered<'a>(&self, _columns: &[Column], rows: &'a [GridRow]) -> Vec<&'a GridRow> {
        if self.query.is_empty() {
            return rows.iter().collect();
        }
        let q = self.query.to_lowercase();
        rows.iter()
            .filter(|r| r.cells.iter().any(|c| c.text.to_lowercase().contains(&q)))
            .collect()
    }

    /// Handle a key in the current mode.
    pub fn handle_key(&mut self, chord: Chord, columns: &[Column], rows: &[GridRow]) -> GridEvent {
        // Edit mode: navigate the column list and toggle visibility.
        if self.mode == Mode::Edit {
            let ncols = columns.len();
            match chord.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.mode = Mode::Normal;
                    return GridEvent::Consumed;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.col = (self.col + 1).min(ncols.saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => self.col = self.col.saturating_sub(1),
                KeyCode::Char(' ') => {
                    if let Some(c) = columns.get(self.col.min(ncols.saturating_sub(1))) {
                        if !self.hidden.remove(&c.key) {
                            self.hidden.insert(c.key.clone());
                        }
                        return GridEvent::ConfigChanged(self.config_json());
                    }
                }
                _ => {}
            }
            return GridEvent::Consumed;
        }
        // While typing a search, keys build the query.
        if self.searching {
            match chord.code {
                KeyCode::Esc => {
                    self.query.clear();
                    self.searching = false;
                }
                KeyCode::Enter => self.searching = false,
                KeyCode::Backspace => {
                    self.query.pop();
                }
                KeyCode::Char(c) if !chord.ctrl && !chord.alt => self.query.push(c),
                _ => {}
            }
            self.clamp(columns, rows);
            return GridEvent::Consumed;
        }
        let vis = self.filtered(columns, rows);
        let n = vis.len();
        let vcols = self.visible_columns(columns).len();
        let page = (self.area_h.saturating_sub(1) / 2).max(1) as usize;
        // Visual-mode-only keys: enter/leave and submit.
        match (self.mode, chord.code) {
            (Mode::Normal, KeyCode::Char('v')) => {
                self.mode = Mode::Visual;
                self.anchor = Some(self.cursor);
                return GridEvent::Consumed;
            }
            (Mode::Normal, KeyCode::Char('e')) | (Mode::Normal, KeyCode::Char('i')) => {
                self.mode = Mode::Edit;
                self.col = 0;
                return GridEvent::Consumed;
            }
            (Mode::Visual, KeyCode::Esc) | (Mode::Visual, KeyCode::Char('v')) => {
                self.mode = Mode::Normal;
                self.anchor = None;
                return GridEvent::Consumed;
            }
            (Mode::Visual, KeyCode::Enter) | (Mode::Visual, KeyCode::Char('y')) => {
                let keys = self.selected_keys(columns, rows);
                self.mode = Mode::Normal;
                self.anchor = None;
                return GridEvent::Submit(keys);
            }
            _ => {}
        }
        let consumed = match chord.code {
            KeyCode::Char('j') | KeyCode::Down if !chord.ctrl => {
                self.cursor = (self.cursor + 1).min(n.saturating_sub(1));
                true
            }
            KeyCode::Char('k') | KeyCode::Up if !chord.ctrl => {
                self.cursor = self.cursor.saturating_sub(1);
                true
            }
            KeyCode::Char('d') if chord.ctrl => {
                self.cursor = (self.cursor + page).min(n.saturating_sub(1));
                true
            }
            KeyCode::Char('u') if chord.ctrl => {
                self.cursor = self.cursor.saturating_sub(page);
                true
            }
            KeyCode::Char('g') => {
                self.cursor = 0;
                true
            }
            KeyCode::Char('G') => {
                self.cursor = n.saturating_sub(1);
                true
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.col = (self.col + 1).min(vcols.saturating_sub(1));
                true
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.col = self.col.saturating_sub(1);
                true
            }
            // Search only makes sense in normal mode.
            KeyCode::Char('/') if self.mode == Mode::Normal => {
                self.searching = true;
                self.query.clear();
                true
            }
            _ => false,
        };
        self.clamp(columns, rows);
        if consumed {
            GridEvent::Consumed
        } else {
            GridEvent::Ignored
        }
    }

    /// The inclusive `[lo, hi]` row range currently selected in visual mode.
    fn selection_range(&self, len: usize) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if self.mode != Mode::Visual || len == 0 {
            return None;
        }
        let cur = self.cursor.min(len - 1);
        let a = anchor.min(len - 1);
        Some((a.min(cur), a.max(cur)))
    }

    /// The keys of the rows selected in visual mode (empty if not visual).
    fn selected_keys(&self, columns: &[Column], rows: &[GridRow]) -> Vec<String> {
        let vis = self.filtered(columns, rows);
        match self.selection_range(vis.len()) {
            Some((lo, hi)) => vis[lo..=hi].iter().map(|r| r.key.clone()).collect(),
            None => Vec::new(),
        }
    }

    /// The grid's editable config as JSON, to merge into the widget's persisted
    /// config (preserving other keys like `type`).
    fn config_json(&self) -> Value {
        serde_json::json!({
            "hidden": self.hidden.iter().cloned().collect::<Vec<String>>(),
            "columns": self.columns_cfg,
            "highlights": self.highlights.iter().map(rule_json).collect::<Vec<Value>>(),
        })
    }

    fn clamp(&mut self, columns: &[Column], rows: &[GridRow]) {
        let n = self.filtered(columns, rows).len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
        let vcols = self.visible_columns(columns).len();
        self.col = self.col.min(vcols.saturating_sub(1));
    }

    /// Render the grid to semantic rows: a header, then the visible row window,
    /// with the cursor row toned `Focus` and highlight rules applied elsewhere.
    pub fn render(&self, columns: &[Column], rows: &[GridRow]) -> Vec<Row> {
        // Edit mode shows the column list (including hidden ones) with toggles.
        if self.mode == Mode::Edit {
            let cursor = self.col.min(columns.len().saturating_sub(1));
            let mut out = vec![row_of(vec![Cell::text(
                "edit columns · space toggle · esc done",
            )
            .toned(Tone::Muted)])];
            for (i, c) in columns.iter().enumerate() {
                let mark = if self.hidden.contains(&c.key) {
                    "[ ]"
                } else {
                    "[x]"
                };
                let tone = if i == cursor { Tone::Focus } else { Tone::Text };
                out.push(row_of(vec![
                    Cell::text(format!("{mark} {}", c.title)).toned(tone)
                ]));
            }
            return out;
        }
        let vcols = self.visible_columns(columns);
        if vcols.is_empty() {
            return vec![row_of(vec![Cell::text("no columns").toned(Tone::Muted)])];
        }
        let vis = self.filtered(columns, rows);
        let cursor = self.cursor.min(vis.len().saturating_sub(1));

        // Horizontal window: columns fit into the width, keeping the cursor col
        // visible. Column i's source index is looked up from the host row.
        let widths = self.col_widths(columns, &vcols, &vis);
        let col_window = self.window_cols(&widths);

        // Vertical window: rows minus the header line, keep the cursor visible.
        let body_h = (self.area_h as usize).saturating_sub(1).max(1);
        let top = window_start(cursor, body_h, vis.len());

        let mut out = Vec::with_capacity(body_h + 2);
        // Header (or the live search prompt).
        if self.searching || !self.query.is_empty() {
            out.push(row_of(vec![
                Cell::text(format!("/{}", self.query)).toned(Tone::Focus)
            ]));
        }
        out.push(row_of(
            col_window
                .clone()
                .map(|ci| Cell::text(vcols[ci].title.clone()).toned(Tone::Muted))
                .collect(),
        ));

        let selection = self.selection_range(vis.len());
        for (ri, r) in vis.iter().enumerate().skip(top).take(body_h) {
            let is_cursor = ri == cursor;
            let is_selected = !is_cursor && selection.is_some_and(|(lo, hi)| ri >= lo && ri <= hi);
            let cells = col_window
                .clone()
                .map(|ci| {
                    let src = self.source_index(columns, vcols[ci]);
                    let gcell = src.and_then(|s| r.cells.get(s));
                    let text = gcell.map(|c| c.text.clone()).unwrap_or_default();
                    let host_tone = gcell.map(|c| c.tone).unwrap_or(Tone::Text);
                    let mut cell = Cell {
                        text,
                        align: vcols[ci].align,
                        tone: host_tone,
                    };
                    // Precedence: cursor > visual selection > config highlight >
                    // the host's own semantic tone.
                    if is_cursor {
                        cell.tone = Tone::Focus;
                    } else if is_selected {
                        cell.tone = Tone::Selected;
                    } else if let Some(t) = self.highlight_for(vcols[ci], r, columns) {
                        cell.tone = t;
                    }
                    cell
                })
                .collect();
            out.push(row_of(cells));
        }
        out
    }

    /// The index of `col` within the host's full column list (to read the cell).
    fn source_index(&self, columns: &[Column], col: &Column) -> Option<usize> {
        columns.iter().position(|c| c.key == col.key)
    }

    /// The highlight tone for a cell, if a rule matches (whole-row rules win).
    fn highlight_for(&self, col: &Column, row: &GridRow, columns: &[Column]) -> Option<Tone> {
        for rule in &self.highlights {
            let target_idx = columns.iter().position(|c| c.key == rule.col)?;
            let val = row
                .cells
                .get(target_idx)
                .map(|c| c.text.as_str())
                .unwrap_or("");
            if rule.op.test(val, &rule.value) && (rule.whole_row || rule.col == col.key) {
                return Some(rule.tone);
            }
        }
        None
    }

    fn col_widths(&self, columns: &[Column], vcols: &[&Column], vis: &[&GridRow]) -> Vec<usize> {
        vcols
            .iter()
            .map(|c| {
                let src = self.source_index(columns, c);
                let header = c.title.chars().count();
                let data = vis
                    .iter()
                    .filter_map(|r| src.and_then(|s| r.cells.get(s)))
                    .map(|cell| cell.text.chars().count())
                    .max()
                    .unwrap_or(0);
                header.max(data)
            })
            .collect()
    }

    /// Which visible columns fit into the width, keeping the cursor column in
    /// view. Returns an inclusive range over `vcols`.
    fn window_cols(&self, widths: &[usize]) -> std::ops::Range<usize> {
        let total = widths.len();
        if total == 0 {
            return 0..0;
        }
        let budget = self.area_w as usize;
        // Grow a window around the cursor column until the budget is used.
        let mut start = self.col.min(total - 1);
        let mut end = start + 1;
        let mut used = widths[start];
        // Extend right first, then left.
        while end < total && used + 1 + widths[end] <= budget {
            used += 1 + widths[end];
            end += 1;
        }
        while start > 0 && used + 1 + widths[start - 1] <= budget {
            used += 1 + widths[start - 1];
            start -= 1;
        }
        start..end
    }
}

fn row_of(cells: Vec<Cell>) -> Row {
    Row {
        key: String::new(),
        cells,
    }
}

fn window_start(cursor: usize, height: usize, len: usize) -> usize {
    if len <= height || height == 0 {
        return 0;
    }
    // Keep the cursor within the window, biased so it isn't glued to an edge.
    let half = height / 2;
    cursor.saturating_sub(half).min(len - height)
}

fn parse_rule(v: &Value) -> Option<Rule> {
    let col = v.get("col")?.as_str()?.to_string();
    let op = Op::parse(v.get("op").and_then(Value::as_str).unwrap_or("eq"))?;
    let value = v
        .get("value")
        .map(|x| match x {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let tone = parse_tone(v.get("tone").and_then(Value::as_str).unwrap_or("warn"));
    let whole_row = v
        .get("target")
        .and_then(Value::as_str)
        .map(|t| t.eq_ignore_ascii_case("row"))
        .unwrap_or(false);
    Some(Rule {
        col,
        op,
        value,
        tone,
        whole_row,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn cols(keys: &[&str]) -> Vec<Column> {
        keys.iter()
            .map(|k| Column {
                key: (*k).into(),
                title: (*k).into(),
                align: Align::Left,
            })
            .collect()
    }

    fn rows(data: &[(&str, &[&str])]) -> Vec<GridRow> {
        data.iter()
            .map(|(k, cs)| GridRow {
                key: (*k).into(),
                cells: cs.iter().map(|s| GridCell::text(*s)).collect(),
            })
            .collect()
    }

    fn chord(c: char) -> Chord {
        Chord {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        }
    }

    #[test]
    fn cursor_moves_and_clamps() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[
            ("a", &["A", "RUN"]),
            ("b", &["B", "STOP"]),
            ("c", &["C", "RUN"]),
        ]);
        assert_eq!(g.handle_key(chord('j'), &c, &r), GridEvent::Consumed);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("b"));
        g.handle_key(chord('G'), &c, &r);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
        // Past the end stays clamped.
        g.handle_key(chord('j'), &c, &r);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
        g.handle_key(chord('g'), &c, &r);
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
    }

    #[test]
    fn search_filters_rows() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('/'), &c, &r);
        for ch in "bo".chars() {
            g.handle_key(chord(ch), &c, &r);
        }
        // Only Bob matches; the cursor lands on it.
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("b"));
        // Esc clears the search.
        g.handle_key(
            Chord {
                code: KeyCode::Esc,
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        );
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
    }

    #[test]
    fn cursor_row_is_focus_toned_and_header_present() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        let out = g.render(&c, &r);
        // header + 2 rows
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].cells[0].text, "name");
        assert!(out[1].cells.iter().all(|cell| cell.tone == Tone::Focus));
        assert!(out[2].cells.iter().all(|cell| cell.tone == Tone::Text));
    }

    #[test]
    fn highlight_rule_tones_matching_cells() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "highlights": [ {"col":"state","op":"eq","value":"STOP","tone":"danger","target":"row"} ]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        // Move cursor off row "b" so the highlight (not the cursor) tones it.
        let out = g.render(&c, &r);
        // out[2] is row "b" (STOP) → whole row danger.
        assert!(out[2].cells.iter().all(|cell| cell.tone == Tone::Danger));
    }

    #[test]
    fn hidden_columns_are_dropped() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "hidden": ["state"]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells.len(), 1, "only 'name' column shows");
        assert_eq!(out[0].cells[0].text, "name");
    }

    fn chord_key(code: KeyCode) -> Chord {
        Chord {
            code,
            ctrl: false,
            alt: false,
        }
    }

    #[test]
    fn visual_mode_selects_a_range_and_submits() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"]), ("b", &["B"]), ("c", &["C"]), ("d", &["D"])]);
        // Enter visual on row 0, extend down two rows → selection {a,b,c}.
        assert_eq!(g.handle_key(chord('v'), &c, &r), GridEvent::Consumed);
        assert_eq!(g.mode_str(), "visual");
        g.handle_key(chord('j'), &c, &r);
        g.handle_key(chord('j'), &c, &r);
        // Selected rows (not the cursor) render with the Selected tone.
        let out = g.render(&c, &r);
        // out: header + 4 rows; rows a,b are selected, c is cursor.
        assert_eq!(out[1].cells[0].tone, Tone::Selected, "row a selected");
        assert_eq!(out[2].cells[0].tone, Tone::Selected, "row b selected");
        assert_eq!(out[3].cells[0].tone, Tone::Focus, "row c is the cursor");
        // Submit yields the three selected keys and returns to normal.
        let ev = g.handle_key(chord('y'), &c, &r);
        assert_eq!(
            ev,
            GridEvent::Submit(vec!["a".into(), "b".into(), "c".into()])
        );
        assert_eq!(g.mode_str(), "normal");
    }

    #[test]
    fn edit_mode_toggles_columns_and_emits_config() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        // e enters edit mode; the column list renders with toggles.
        assert_eq!(g.handle_key(chord('e'), &c, &r), GridEvent::Consumed);
        assert_eq!(g.mode_str(), "edit");
        let out = g.render(&c, &r);
        assert!(out[1].cells[0].text.starts_with("[x] name"));
        // Move to 'state' and toggle it hidden → ConfigChanged with hidden set.
        g.handle_key(chord('j'), &c, &r);
        let ev = g.handle_key(chord_key(KeyCode::Char(' ')), &c, &r);
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                let hidden = cfg["hidden"].as_array().unwrap();
                assert_eq!(hidden, &vec![serde_json::json!("state")]);
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // Back to normal; the hidden column is gone from the table.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        assert_eq!(g.mode_str(), "normal");
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells.len(), 1, "state column hidden: {:?}", out[0]);
        assert_eq!(out[0].cells[0].text, "name");
    }

    #[test]
    fn visual_escape_clears_selection() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"]), ("b", &["B"])]);
        g.handle_key(chord('v'), &c, &r);
        g.handle_key(chord('j'), &c, &r);
        assert_eq!(
            g.handle_key(chord_key(KeyCode::Esc), &c, &r),
            GridEvent::Consumed
        );
        assert_eq!(g.mode_str(), "normal");
        // Nothing selected now → a plain render, no Selected tone.
        let out = g.render(&c, &r);
        assert!(out
            .iter()
            .all(|row| row.cells.iter().all(|c| c.tone != Tone::Selected)));
    }
}
