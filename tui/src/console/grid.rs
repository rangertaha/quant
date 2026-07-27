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

use super::script::{Action, Listener, RowView};
use super::trie::Chord;
use super::widget::{Align, Cell, Row, Tone};
use crossterm::event::KeyCode;

/// A grid column: a data key plus how to present it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub key: String,
    pub title: String,
    pub align: Align,
}

/// One cell of a grid row: display text plus the host's semantic tone (e.g.
/// `RUNNING` → ok). The grid overlays cursor/selection/highlight tones on top.
///
/// A cell may also carry the NUMBER it renders. Rules (`filters`, `highlights`,
/// `alerts`) compare against that number when it is there, because comparing
/// the RENDERING is wrong in a way that looks right: `total_return: 0.021`
/// renders as `+2.10%`, which does not parse as a float, so `return lt 0` fell
/// through to bytewise ordering — where `'+'` sorts below `'0'` — and matched
/// every profitable run. Formatting is presentation; comparison is data.
#[derive(Debug, Clone, PartialEq)]
pub struct GridCell {
    pub text: String,
    pub tone: Tone,
    /// The value this cell renders, when it renders one. `None` for text.
    pub num: Option<f64>,
}

impl GridCell {
    pub fn text(s: impl Into<String>) -> GridCell {
        GridCell {
            text: s.into(),
            tone: Tone::Text,
            num: None,
        }
    }
    pub fn toned(mut self, tone: Tone) -> GridCell {
        self.tone = tone;
        self
    }
    /// Declare the number behind the text, in the units the text shows: a cell
    /// reading `+2.10%` carries `2.10`, so an operator writing `return lt 0`
    /// gets the comparison they can see.
    pub fn valued(mut self, v: f64) -> GridCell {
        self.num = Some(v);
        self
    }
}

/// Read a number out of display text: `+2.10%`, `$1,200.00`, `-3` all parse.
///
/// The safety net under [`GridCell::valued`], for cells whose host has not
/// declared a value (a scripted widget, a JSON source). Strips the decorations
/// a formatter adds — sign prefix aside, currency, thousands separators, a
/// trailing percent or unit-free suffix is NOT stripped, because `12ms` and
/// `12` are not the same quantity and guessing is how units silently disagree.
fn numeric(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let t = t.strip_prefix('+').unwrap_or(t);
    let t = t.strip_suffix('%').unwrap_or(t);
    let t = t.replace(['$', ','], "");
    t.parse::<f64>().ok()
}

/// One data row: a stable identity and one cell per column (parallel to the
/// host's column order).
///
/// `PartialEq` but not `Eq`: a cell carries the float it renders, and float
/// equality is partial. Nothing keys a set or a map on a row.
#[derive(Debug, Clone, PartialEq)]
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

    /// Evaluate `cell <op> value`.
    ///
    /// `eq`/`ne`/`contains` are text questions and stay on the text — an
    /// operator filtering `state = RUNNING` means the word. `gt`/`lt` are
    /// ordering questions and take the cell's VALUE where there is one (see
    /// [`GridCell`]), then the number its text parses as, and only then fall
    /// back to lexicographic order — which is meaningful for `id gt r5` and
    /// meaningless for a formatted number, hence the two attempts before it.
    fn test(self, cell: &GridCell, value: &str) -> bool {
        let (c, v) = (cell.text.trim(), value.trim());
        match self {
            Op::Eq => c == v,
            Op::Ne => c != v,
            Op::Contains => c.to_lowercase().contains(&v.to_lowercase()),
            Op::Gt | Op::Lt => match (cell.num.or_else(|| numeric(c)), numeric(v)) {
                (Some(a), Some(b)) => {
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

/// A row filter: rows are kept only where `col <op> value` (all filters AND).
#[derive(Debug, Clone)]
pub struct Filter {
    pub col: String,
    pub op: Op,
    pub value: String,
}

fn filter_json(f: &Filter) -> Value {
    serde_json::json!({ "col": f.col, "op": f.op.as_str(), "value": f.value })
}

fn parse_filter(v: &Value) -> Option<Filter> {
    Some(Filter {
        col: v.get("col")?.as_str()?.to_string(),
        op: Op::parse(v.get("op").and_then(Value::as_str).unwrap_or("eq"))?,
        value: json_value_str(v.get("value")),
    })
}

/// An alert rule: a matching row raises an alert. Firing is a later stage; here
/// the rules are edited and persisted.
#[derive(Debug, Clone)]
pub struct Alert {
    pub col: String,
    pub op: Op,
    pub value: String,
    pub severity: String,
    pub message: String,
}

fn alert_json(a: &Alert) -> Value {
    serde_json::json!({
        "col": a.col, "op": a.op.as_str(), "value": a.value,
        "severity": a.severity, "message": a.message,
    })
}

fn parse_alert(v: &Value) -> Option<Alert> {
    Some(Alert {
        col: v.get("col")?.as_str()?.to_string(),
        op: Op::parse(v.get("op").and_then(Value::as_str).unwrap_or("eq"))?,
        value: json_value_str(v.get("value")),
        // `mid` — a severity `valid_severity` actually accepts. This defaulted
        // to "warn", which the validator rejected, so the fallback could only
        // ever return `None`: an alert written without a severity was dropped
        // by the very line meant to give it one.
        severity: valid_severity(v.get("severity").and_then(Value::as_str).unwrap_or("mid"))?
            .to_string(),
        message: v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

fn json_value_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// Alert severities, escalating: `low` < `mid` < `high` < `critical`.
///
/// THE spelling rule, including the aliases. Anything that has to understand a
/// severity — the rule parser here, the tone map in `widget` — normalises
/// through this rather than listing the words again.
///
/// `warn` is an alias for `mid` because the console teaches that word two lines
/// away: a HIGHLIGHT takes a TONE, whose vocabulary is `warn`/`danger`, so an
/// operator writing an ALERT reaches for `warn` and used to have the whole rule
/// silently refused. The vocabularies stay distinct; the obvious crossing is
/// accepted rather than punished.
pub(crate) fn valid_severity(s: &str) -> Option<&'static str> {
    match s.to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "mid" | "medium" | "warn" | "warning" => Some("mid"),
        "high" => Some("high"),
        "critical" | "crit" => Some("critical"),
        _ => None,
    }
}

/// Parse a compact filter expression: `col op value` (e.g. `state = RUNNING`).
fn parse_filter_expr(s: &str) -> Option<Filter> {
    let t: Vec<&str> = s.split_whitespace().collect();
    if t.len() < 3 {
        return None;
    }
    Some(Filter {
        col: t[0].to_string(),
        op: Op::parse(t[1])?,
        value: t[2..].join(" "),
    })
}

/// Parse a compact highlight expression: `col op value tone [row|cell]`
/// (e.g. `pnl < 0 danger row`). `tone` must be a real tone.
fn parse_highlight_expr(s: &str) -> Option<Rule> {
    let t: Vec<&str> = s.split_whitespace().collect();
    if t.len() < 4 {
        return None;
    }
    let tone = parse_tone(t[3]);
    if tone == Tone::Text {
        return None;
    }
    Some(Rule {
        col: t[0].to_string(),
        op: Op::parse(t[1])?,
        value: t[2].to_string(),
        tone,
        whole_row: t.get(4).is_some_and(|x| x.eq_ignore_ascii_case("row")),
    })
}

/// Parse a compact alert expression: `col op value severity [message…]`
/// (e.g. `price > 100 warn breakout`).
fn parse_alert_expr(s: &str) -> Option<Alert> {
    let t: Vec<&str> = s.split_whitespace().collect();
    if t.len() < 4 {
        return None;
    }
    Some(Alert {
        col: t[0].to_string(),
        op: Op::parse(t[1])?,
        value: t[2].to_string(),
        severity: valid_severity(t[3])?.to_string(),
        message: t.get(4..).map(|m| m.join(" ")).unwrap_or_default(),
    })
}

/// Read one persisted rule array: the rules that parse, and — into `unparsed`,
/// verbatim — the elements that do not.
///
/// The two halves are read in ONE place so a new rule kind cannot get the
/// keeping-what-it-cannot-read half wrong by omission.
fn read_rules<T>(
    config: &std::collections::BTreeMap<String, Value>,
    key: &'static str,
    parse: fn(&Value) -> Option<T>,
    unparsed: &mut std::collections::BTreeMap<&'static str, Vec<Value>>,
) -> Vec<T> {
    let Some(arr) = config.get(key).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut good = Vec::new();
    for v in arr {
        match parse(v) {
            Some(rule) => good.push(rule),
            None => unparsed.entry(key).or_default().push(v.clone()),
        }
    }
    good
}

/// A rule-entry prompt shown in edit mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleKind {
    Filter,
    Highlight,
    Alert,
}

impl RuleKind {
    fn label(self) -> &'static str {
        match self {
            RuleKind::Filter => "filter?",
            RuleKind::Highlight => "highlight?",
            RuleKind::Alert => "alert?",
        }
    }

    /// The grammar, shown when what was typed does not parse. An operator who
    /// typed the wrong shape needs the right shape, not a rejection.
    fn grammar(self) -> &'static str {
        match self {
            RuleKind::Filter => "col op value  (e.g. state = RUNNING)",
            RuleKind::Highlight => "col op value tone [row|cell]  (e.g. pnl lt 0 danger row)",
            RuleKind::Alert => "col op value severity [message]  (e.g. price gt 100 high breakout)",
        }
    }
}

/// An open rule-entry prompt: what is being written, what has been typed, and
/// why the last attempt to commit it was refused.
///
/// The buffer SURVIVES a refusal. A rule the grid would not take used to close
/// the prompt and vanish, so a single mistyped column meant retyping the whole
/// expression — and, since nothing said why, retyping it the same way.
#[derive(Debug, Clone)]
struct Prompt {
    kind: RuleKind,
    buf: String,
    error: Option<String>,
}

impl Prompt {
    fn new(kind: RuleKind) -> Prompt {
        Prompt {
            kind,
            buf: String::new(),
            error: None,
        }
    }
}

/// An open rule prompt, as the editor draws it: the label, what has been typed,
/// and the refusal to show under it.
pub struct PromptView<'a> {
    pub label: &'static str,
    pub buf: &'a str,
    pub error: Option<&'a str>,
    /// The shape this rule kind takes, shown while the line is still empty.
    pub grammar: &'static str,
}

/// One navigable item in the edit-mode list.
#[derive(Clone, Copy)]
enum EditItem {
    Col(usize),
    Filter(usize),
    Highlight(usize),
    Alert(usize),
}

/// Which list the edit cursor is in, and how far down it — the public,
/// columns-free view of `edit_cursor`.
///
/// The editor draws the FILTERS and ALERTS lists but does not know the grid's
/// column set, so it cannot re-derive the flat index `edit_cursor` walks. It
/// asks for this instead. Without it the cursor moved (`j`/`k`) and `d` deleted
/// the row it was on, with nothing on screen saying which row that was — you
/// were deleting a rule you could not see selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditSection {
    /// A column, toggled in the grid's own body rather than in the editor.
    Column,
    Filter,
    Highlight,
    Alert,
}

/// A queued `on_alert` payload: (severity, message, row-key, row-fields).
type AlertNotify = (String, String, String, Vec<(String, String)>);

/// An alert that just started matching — handed to the host to route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiredAlert {
    pub severity: String,
    pub message: String,
    /// The row that triggered it (its stable key).
    pub row: String,
}

/// The grid's persistent interaction + config state.
pub struct Grid {
    mode: Mode,
    /// Cursor row, an index into the *filtered* rows — where the cursor is,
    /// once [`sel`](Self::sel) has said which row that is.
    cursor: usize,
    /// The IDENTITY of the row the cursor is on. The index is a position in a
    /// list that the next refresh may reorder; the key is the row.
    ///
    /// A streaming source prepends, so a positional cursor crawled away from
    /// the row the operator had chosen — visibly, at the rate rows arrived —
    /// and a visual selection yanked with `y` handed the host rows that had
    /// never been highlighted. Resolved against the live rows before every
    /// move, re-remembered after; `None`, or a key no longer present, falls
    /// back to the clamped index, which is the right answer when the row the
    /// operator was on has genuinely gone.
    sel: Option<String>,
    /// Cursor column, an index into the *visible* columns.
    col: usize,
    /// Search query; empty when inactive. `searching` = currently typing it.
    query: String,
    searching: bool,
    /// Visual-mode selection anchor (the other end is the cursor), as an index
    /// and — for the same reason as [`sel`](Self::sel) — as an identity.
    anchor: Option<usize>,
    anchor_key: Option<String>,
    /// Edit-mode cursor over the flat list of editable items.
    edit_cursor: usize,
    /// How many columns `edit_items` last put at the front of its flat list.
    /// Recorded where the grid IS handed the columns, so `edit_selection` can
    /// answer without them.
    last_ncols: usize,
    /// First visible row. Kept rather than recomputed from the cursor, which is
    /// what lets the cursor travel to the bottom of the pane before the rows
    /// start moving. Held in step by `clamp`, which runs after every key.
    top: usize,
    /// An active rule-entry prompt (edit mode).
    prompt: Option<Prompt>,
    /// Alert `rule|row` keys currently matching — an alert fires once per
    /// crossing (re-arms when the row stops matching).
    fired: BTreeSet<String>,
    /// The name of a trusted listener script attached via config `script`, and
    /// the compiled listener once the registry has attached it.
    script_name: Option<String>,
    listener: Option<Listener>,
    /// Notifications a listener hook produced, awaiting drain by the host.
    pending: Vec<Action>,
    /// A listener reshaped this grid's view (filters/columns) — set so the host
    /// persists the new config; cleared by [`Grid::take_config_dirty`].
    config_dirty: bool,
    area_w: u16,
    area_h: u16,
    /// Config (persisted in the widget's config): hidden columns, filters,
    /// highlight rules, and alert rules.
    hidden: BTreeSet<String>,
    filters: Vec<Filter>,
    highlights: Vec<Rule>,
    alerts: Vec<Alert>,
    /// Explicit column order/inclusion; empty = infer from the data.
    columns_cfg: Vec<String>,
    /// Persisted rules this grid could NOT read, kept verbatim under their
    /// config key so they are written back out untouched.
    ///
    /// Dropping them was a quiet data-loss path with two steps: load
    /// `filter_map`-ed the bad element away, and then the next unrelated edit —
    /// toggling a column — re-emitted the whole array through `config_json` and
    /// overwrote `tree.json` without it. One mistyped operator in one rule and
    /// the console garbage-collected an operator's own rule off disk.
    unparsed: std::collections::BTreeMap<&'static str, Vec<Value>>,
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
        // Each rule array is read into the rules that parse plus the elements
        // that did not, VERBATIM — see `unparsed`. A rule the console cannot
        // read is the operator's text, not the console's to delete.
        let mut unparsed: std::collections::BTreeMap<&'static str, Vec<Value>> =
            std::collections::BTreeMap::new();
        let highlights = read_rules(config, "highlights", parse_rule, &mut unparsed);
        let filters = read_rules(config, "filters", parse_filter, &mut unparsed);
        let alerts = read_rules(config, "alerts", parse_alert, &mut unparsed);
        // One notice per unreadable rule, drained by the host like any other:
        // an inactive rule the operator believes is armed is exactly the state
        // an alert exists to prevent.
        let pending: Vec<Action> = unparsed
            .iter()
            .flat_map(|(key, bad)| {
                bad.iter().map(move |v| Action::Notify {
                    severity: "mid".into(),
                    message: format!("unreadable {key} rule kept but INACTIVE: {v}"),
                })
            })
            .collect();
        let script_name = config
            .get("script")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        Grid {
            mode: Mode::Normal,
            cursor: 0,
            sel: None,
            col: 0,
            query: String::new(),
            searching: false,
            anchor: None,
            anchor_key: None,
            edit_cursor: 0,
            top: 0,
            last_ncols: 0,
            prompt: None,
            fired: BTreeSet::new(),
            script_name,
            listener: None,
            pending,
            config_dirty: false,
            area_w: 0,
            area_h: 0,
            hidden,
            filters,
            highlights,
            alerts,
            columns_cfg,
            unparsed,
        }
    }

    /// Whether a chrome label means the grid is being CONFIGURED — edit mode
    /// itself, or one of its rule prompts.
    ///
    /// A prompt reports its own label (`filter?`) rather than `edit`, because
    /// the title has to say what is being typed. Consumers that ask "is this
    /// widget being edited" must not compare against `"edit"` alone: the config
    /// editor did, so opening a rule prompt made it vanish and the operator
    /// typed the rule blind, with the buffer rendered nowhere.
    ///
    /// Colocated with [`mode_str`](Self::mode_str), which produces these
    /// labels, so a new prompt kind cannot be added to one without the other.
    pub fn chrome_means_editing(label: Option<&str>) -> bool {
        matches!(label, Some(l) if l == "edit" || l.ends_with('?'))
    }

    pub fn mode_str(&self) -> &'static str {
        if let Some(p) = &self.prompt {
            p.kind.label()
        } else if self.searching {
            "search"
        } else {
            self.mode.as_str()
        }
    }

    /// The mode chrome for the widget title — `None` in plain normal mode (no
    /// clutter), `Some` for visual/edit/search.
    pub fn mode_chrome(&self) -> Option<&'static str> {
        match self.mode_str() {
            "normal" => None,
            other => Some(other),
        }
    }

    /// The open rule prompt, for the editor to draw.
    ///
    /// The buffer had no renderer at all: `mode_str` put `filter?` in the pane
    /// title and the characters went nowhere, so a rule was typed BLIND and a
    /// refusal was indistinguishable from a rule that worked.
    pub fn prompt(&self) -> Option<PromptView<'_>> {
        self.prompt.as_ref().map(|p| PromptView {
            label: p.kind.label(),
            buf: &p.buf,
            error: p.error.as_deref(),
            grammar: p.kind.grammar(),
        })
    }

    /// Is the grid capturing free text (search or a rule prompt)? While it is,
    /// the host must feed it raw keys — the app's `:`/`g`/digit leaders must not
    /// steal characters meant for the buffer.
    pub fn is_capturing(&self) -> bool {
        self.searching || self.prompt.is_some()
    }

    /// Whether the GRID owns the next key, so a host widget must not act on it.
    ///
    /// Broader than [`is_capturing`](Self::is_capturing): it also covers edit
    /// and visual mode, where the grid's own bindings (`d` deletes a RULE, `y`
    /// yanks a selection) collide with a host's CRUD keys. A widget that asked
    /// only "is it capturing text" still stole `d` in edit mode and turned
    /// "delete this filter" into "delete this record from the server".
    ///
    /// One predicate, so every host asks the same question.
    pub fn owns_keys(&self) -> bool {
        self.is_capturing() || self.mode != Mode::Normal
    }

    /// Where the cursor is in `vis`: the row it is ON if that row is still
    /// there, else the stored index clamped into range.
    ///
    /// Pure, so `render` (which must not mutate) resolves identically to the
    /// key handlers — the bar is drawn on the row a key would act on.
    fn cursor_in(&self, vis: &[&GridRow]) -> usize {
        if let Some(key) = &self.sel {
            if let Some(i) = vis.iter().position(|r| &r.key == key) {
                return i;
            }
        }
        self.cursor.min(vis.len().saturating_sub(1))
    }

    /// The visual anchor's position in `vis`, resolved the same way.
    fn anchor_in(&self, vis: &[&GridRow]) -> Option<usize> {
        if let Some(key) = &self.anchor_key {
            if let Some(i) = vis.iter().position(|r| &r.key == key) {
                return Some(i);
            }
        }
        self.anchor.map(|a| a.min(vis.len().saturating_sub(1)))
    }

    /// Bring the stored index back onto the row the operator can see, BEFORE a
    /// move is applied to it — otherwise `j` moves one row down from wherever
    /// the row has drifted to, not from where the bar is.
    fn resolve_cursor(&mut self, columns: &[Column], rows: &[GridRow]) {
        let vis = self.filtered(columns, rows);
        self.cursor = self.cursor_in(&vis);
        if self.anchor.is_some() {
            self.anchor = self.anchor_in(&vis);
        }
    }

    /// Record which row the cursor now points AT, after a move — the identity
    /// the next refresh will resolve against.
    fn remember_cursor(&mut self, columns: &[Column], rows: &[GridRow]) {
        let vis = self.filtered(columns, rows);
        self.sel = vis.get(self.cursor).map(|r| r.key.clone());
        // The anchor is remembered on the same terms, and forgotten with the
        // selection it belongs to — a stale key would resurrect a range the
        // operator has already cancelled.
        self.anchor_key = match self.anchor {
            Some(a) => vis.get(a).map(|r| r.key.clone()),
            None => None,
        };
    }

    /// Scroll the cursor by a few rows (mouse wheel). Returns whether it moved.
    pub fn scroll(&mut self, up: bool, columns: &[Column], rows: &[GridRow]) -> bool {
        let n = self.filtered(columns, rows).len();
        if n == 0 {
            return false;
        }
        self.resolve_cursor(columns, rows);
        const STEP: usize = 3;
        let new = if up {
            self.cursor.saturating_sub(STEP)
        } else {
            (self.cursor + STEP).min(n - 1)
        };
        if new != self.cursor {
            self.cursor = new;
            self.remember_cursor(columns, rows);
            true
        } else {
            false
        }
    }

    /// Set the row search query directly — the `:search` command's entry point,
    /// as opposed to the interactive `/` prompt. An empty query clears it.
    pub fn set_query(&mut self, q: &str) {
        self.query = q.to_string();
        self.searching = false;
        self.cursor = 0;
        // A new query is a new list: the row that was under the cursor is not
        // the row that should be under it now.
        self.sel = None;
    }

    /// The current search query, for reporting what a command did.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Move the cursor to the data row under a content-relative click `dy`.
    /// Returns whether the cursor moved. No-op in edit mode (whose rows are the
    /// config editor, not data) or on the header/search line.
    pub fn click_row(&mut self, dy: u16, columns: &[Column], rows: &[GridRow]) -> bool {
        if self.mode == Mode::Edit {
            return false;
        }
        let vis = self.filtered(columns, rows);
        if vis.is_empty() {
            return false;
        }
        // Rendered layout: [search line?] header, then data rows from `top`.
        let hdr = self.chrome_rows();
        let dy = dy as usize;
        if dy < hdr {
            return false;
        }
        let body_h = self.body_h();
        let cursor = self.cursor_in(&vis);
        let top = window_start(self.top, cursor, body_h, vis.len());
        let target = (top + (dy - hdr)).min(vis.len() - 1);
        if target != cursor {
            self.cursor = target;
            drop(vis);
            self.remember_cursor(columns, rows);
            true
        } else {
            false
        }
    }

    /// The key of the row the cursor is on, given the current data — the stable
    /// selection identity a host can act on (e.g. the records widget's CRUD).
    pub fn selected_key(&self, columns: &[Column], rows: &[GridRow]) -> Option<String> {
        let visible = self.filtered(columns, rows);
        let i = self.cursor_in(&visible);
        visible.get(i).map(|r| r.key.clone())
    }

    pub fn set_area(&mut self, w: u16, h: u16) {
        self.area_w = w;
        self.area_h = h;
    }

    /// Whether the live search line is drawn above the header.
    ///
    /// The condition was written out three times — here, in `body_h`, and in
    /// `render` — each deriving its own answer to the same question. `render` is
    /// the one that actually decides (it pushes the line), so a drift in either
    /// of the others would have mapped clicks to the wrong row or let the window
    /// paint past the bottom of the tile. One question now.
    fn showing_search(&self) -> bool {
        self.searching || !self.query.is_empty()
    }

    /// Rows of chrome above the data: the header, plus the search line when it
    /// is shown.
    fn chrome_rows(&self) -> usize {
        1 + usize::from(self.showing_search())
    }

    /// Lines available for data rows: the area minus the chrome (so the window
    /// never paints past the tile and clips the cursor row). At least one row
    /// always renders.
    fn body_h(&self) -> usize {
        (self.area_h as usize)
            .saturating_sub(self.chrome_rows())
            .max(1)
    }

    /// All columns in effective display order: the configured order first (for
    /// keys that exist), then any remaining columns in data order — so a partial
    /// `columns` config never drops a column.
    fn ordered_columns<'a>(&self, columns: &'a [Column]) -> Vec<&'a Column> {
        let mut out: Vec<&Column> = Vec::new();
        for k in &self.columns_cfg {
            if let Some(c) = columns.iter().find(|c| &c.key == k) {
                if !out.iter().any(|x| x.key == c.key) {
                    out.push(c);
                }
            }
        }
        for c in columns {
            if !out.iter().any(|x| x.key == c.key) {
                out.push(c);
            }
        }
        out
    }

    /// The visible columns: the effective order, minus hidden ones.
    fn visible_columns<'a>(&self, columns: &'a [Column]) -> Vec<&'a Column> {
        self.ordered_columns(columns)
            .into_iter()
            .filter(|c| !self.hidden.contains(&c.key))
            .collect()
    }

    /// Move the column at effective-order index `i` one step (`later` = right).
    /// Materializes the order into `columns_cfg` and swaps. Returns success.
    fn reorder_column(&mut self, i: usize, later: bool, columns: &[Column]) -> bool {
        let mut order: Vec<String> = self
            .ordered_columns(columns)
            .iter()
            .map(|c| c.key.clone())
            .collect();
        let j = if later { i + 1 } else { i.wrapping_sub(1) };
        if i >= order.len() || j >= order.len() {
            return false;
        }
        order.swap(i, j);
        self.columns_cfg = order;
        true
    }

    /// Rows passing the active filters (AND) and search, in display order.
    fn filtered<'a>(&self, columns: &[Column], rows: &'a [GridRow]) -> Vec<&'a GridRow> {
        // Resolve each filter to a column index ONCE, not once per row. This ran
        // a linear scan of the columns for every filter of every row — the work
        // was O(rows × filters × columns) on a path that runs on every frame AND
        // every keystroke, all of it re-deriving the same handful of indices.
        let cols: Vec<(Option<usize>, &Filter)> = self
            .filters
            .iter()
            .map(|f| (columns.iter().position(|c| c.key == f.col), f))
            .collect();
        rows.iter()
            .filter(|r| {
                let passes_filters = cols.iter().all(|(idx, f)| match idx {
                    // Unknown column → skip that filter (don't blank the grid).
                    None => true,
                    Some(i) => r
                        .cells
                        .get(*i)
                        .is_some_and(|cell| f.op.test(cell, &f.value)),
                });
                let passes_search = self.query.is_empty()
                    || r.cells
                        .iter()
                        .any(|c| contains_ignore_case(&c.text, &self.query));
                passes_filters && passes_search
            })
            .collect()
    }

    /// Handle a key in the current mode.
    pub fn handle_key(&mut self, chord: Chord, columns: &[Column], rows: &[GridRow]) -> GridEvent {
        // Record the column count HERE — the one point every key passes through
        // while holding the columns. It used to be taken in `clamp`, which the
        // edit-mode branch returns before reaching, so it stayed 0: the editor
        // marked the first FILTER while the cursor was still on a column, and
        // `d` then deleted nothing while pointing at a row.
        self.last_ncols = columns.len();
        // A listener sees every key event.
        self.fire_key(chord, columns, rows);
        // The cursor is an identity that a refresh may have moved: put the
        // index back on that row before the key acts on it, and record the row
        // it lands on afterwards.
        self.resolve_cursor(columns, rows);
        let sel_before = self.sel.clone();
        let ev = self.handle_key_inner(chord, columns, rows);
        self.remember_cursor(columns, rows);
        // A listener sees cursor moves — by row, so a refresh that shuffles the
        // list under a still cursor is not reported as a move.
        if self.sel != sel_before {
            self.fire_cursor(columns, rows);
        }
        ev
    }

    fn handle_key_inner(
        &mut self,
        chord: Chord,
        columns: &[Column],
        rows: &[GridRow],
    ) -> GridEvent {
        // Edit mode: manage columns / filters / highlights / alerts.
        if self.mode == Mode::Edit {
            // A rule-entry prompt is active: build it, commit on Enter.
            if self.prompt.is_some() {
                match chord.code {
                    KeyCode::Esc => self.prompt = None,
                    KeyCode::Enter => {
                        let p = self.prompt.take().expect("prompt is some");
                        let typed = p.buf.trim().to_string();
                        match self.commit_rule(p.kind, &typed, columns) {
                            Ok(()) => return self.config_changed(),
                            // Refused: keep the prompt open with what was typed
                            // and why it was refused, so the fix is an edit
                            // rather than retyping the whole rule blind.
                            Err(why) => {
                                self.prompt = Some(Prompt {
                                    kind: p.kind,
                                    buf: p.buf,
                                    error: Some(why),
                                });
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        if let Some(p) = &mut self.prompt {
                            p.buf.pop();
                            p.error = None;
                        }
                    }
                    KeyCode::Char(c) if !chord.ctrl && !chord.alt => {
                        if let Some(p) = &mut self.prompt {
                            p.buf.push(c);
                            p.error = None;
                        }
                    }
                    _ => {}
                }
                return GridEvent::Consumed;
            }
            let items = self.edit_items(columns);
            let ec = self.edit_cursor.min(items.len().saturating_sub(1));
            match chord.code {
                KeyCode::Esc | KeyCode::Enter => self.mode = Mode::Normal,
                // `v` leaves edit straight into visual (no Esc-to-normal first).
                KeyCode::Char('v') => {
                    self.mode = Mode::Visual;
                    self.anchor = Some(self.cursor);
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.edit_cursor = (ec + 1).min(items.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => self.edit_cursor = ec.saturating_sub(1),
                KeyCode::Char(' ') => {
                    if let Some(EditItem::Col(i)) = items.get(ec) {
                        let key = self.ordered_columns(columns).get(*i).map(|c| c.key.clone());
                        if let Some(key) = key {
                            if !self.hidden.remove(&key) {
                                self.hidden.insert(key);
                            }
                            return self.config_changed();
                        }
                    }
                }
                // Reorder the column under the cursor: `[` earlier, `]` later.
                KeyCode::Char('[') | KeyCode::Char(']') => {
                    if let Some(EditItem::Col(i)) = items.get(ec).copied() {
                        let later = chord.code == KeyCode::Char(']');
                        if self.reorder_column(i, later, columns) {
                            self.edit_cursor = if later { i + 1 } else { i.saturating_sub(1) };
                            return self.config_changed();
                        }
                    }
                }
                KeyCode::Char('d') => {
                    if self.delete_edit_item(items.get(ec)) {
                        return self.config_changed();
                    }
                }
                KeyCode::Char('f') => self.prompt = Some(Prompt::new(RuleKind::Filter)),
                KeyCode::Char('h') => self.prompt = Some(Prompt::new(RuleKind::Highlight)),
                KeyCode::Char('a') => self.prompt = Some(Prompt::new(RuleKind::Alert)),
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
            // `e`/`i` enter edit — from Normal OR directly from Visual (no need
            // to Esc to Normal first). Leaving Visual clears the selection.
            (Mode::Normal, KeyCode::Char('e'))
            | (Mode::Normal, KeyCode::Char('i'))
            | (Mode::Visual, KeyCode::Char('e'))
            | (Mode::Visual, KeyCode::Char('i')) => {
                self.mode = Mode::Edit;
                self.edit_cursor = 0;
                self.prompt = None;
                self.anchor = None;
                return GridEvent::Consumed;
            }
            (Mode::Visual, KeyCode::Esc) | (Mode::Visual, KeyCode::Char('v')) => {
                self.mode = Mode::Normal;
                self.anchor = None;
                return GridEvent::Consumed;
            }
            (Mode::Visual, KeyCode::Enter) | (Mode::Visual, KeyCode::Char('y')) => {
                let keys = self.selected_keys(columns, rows);
                self.fire_submit(&keys, columns, rows);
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
            // A page at a time. `Ctrl-d`/`Ctrl-u` are the vim spelling and
            // `PageDown`/`PageUp` the one every other program uses — a table
            // that only answered to the first would be unusable to anyone who
            // has not learned vim, in a widget whose whole job is scrolling.
            KeyCode::Char('d') if chord.ctrl => {
                self.cursor = (self.cursor + page).min(n.saturating_sub(1));
                true
            }
            KeyCode::PageDown => {
                self.cursor = (self.cursor + page).min(n.saturating_sub(1));
                true
            }
            KeyCode::Char('u') if chord.ctrl => {
                self.cursor = self.cursor.saturating_sub(page);
                true
            }
            KeyCode::PageUp => {
                self.cursor = self.cursor.saturating_sub(page);
                true
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.cursor = 0;
                true
            }
            KeyCode::Char('G') | KeyCode::End => {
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
    ///
    /// Both ends are resolved by IDENTITY against the rows in hand, so a
    /// refresh between `v` and `y` cannot hand the host a range of rows the
    /// operator never highlighted.
    fn selection_range(&self, vis: &[&GridRow]) -> Option<(usize, usize)> {
        if self.mode != Mode::Visual || vis.is_empty() {
            return None;
        }
        let anchor = self.anchor_in(vis)?;
        let cur = self.cursor_in(vis);
        Some((anchor.min(cur), anchor.max(cur)))
    }

    /// The keys of the rows selected in visual mode (empty if not visual).
    fn selected_keys(&self, columns: &[Column], rows: &[GridRow]) -> Vec<String> {
        let vis = self.filtered(columns, rows);
        match self.selection_range(&vis) {
            Some((lo, hi)) => vis[lo..=hi].iter().map(|r| r.key.clone()).collect(),
            None => Vec::new(),
        }
    }

    /// Evaluate alert rules against ALL rows; return the alerts that NEWLY match
    /// this poll. An alert fires once per crossing — it re-arms only after the
    /// row stops matching — so a persistent condition is not re-fired every tick.
    pub fn poll_alerts(&mut self, columns: &[Column], rows: &[GridRow]) -> Vec<FiredAlert> {
        let mut current = BTreeSet::new();
        let mut newly = Vec::new();
        // Payloads for the listener's `on_alert` hook — fired after the loop so
        // it doesn't clash with the `&self.alerts` borrow.
        let mut to_notify: Vec<AlertNotify> = Vec::new();
        let has_listener = self.listener.is_some();
        for a in &self.alerts {
            let Some(i) = columns.iter().position(|c| c.key == a.col) else {
                continue;
            };
            for r in rows {
                let Some(cell) = r.cells.get(i) else { continue };
                if a.op.test(cell, &a.value) {
                    // Include severity+message so two distinct rules sharing a
                    // col/op/value on the same row each fire (else the second is
                    // permanently suppressed by the first's crossing).
                    let key = format!(
                        "{}|{}|{}|{}|{}|{}",
                        a.col,
                        a.op.as_str(),
                        a.value,
                        a.severity,
                        a.message,
                        r.key
                    );
                    if !self.fired.contains(&key) {
                        let message = if a.message.is_empty() {
                            format!("{} {} {}", a.col, a.op.as_str(), a.value)
                        } else {
                            a.message.clone()
                        };
                        if has_listener {
                            to_notify.push((
                                a.severity.clone(),
                                message.clone(),
                                r.key.clone(),
                                row_fields(columns, r),
                            ));
                        }
                        newly.push(FiredAlert {
                            severity: a.severity.clone(),
                            message,
                            row: r.key.clone(),
                        });
                    }
                    current.insert(key);
                }
            }
        }
        self.fired = current;
        for (sev, msg, rk, fields) in to_notify {
            let acts = self
                .listener
                .as_ref()
                .map(|l| {
                    l.on_alert(
                        &sev,
                        &msg,
                        RowView {
                            key: &rk,
                            fields: &fields,
                        },
                    )
                })
                .unwrap_or_default();
            self.push_actions(acts);
        }
        newly
    }

    /// The listener script this grid wants (config `script`), if any.
    pub fn script_name(&self) -> Option<&str> {
        self.script_name.as_deref()
    }

    /// Attach (or clear) the compiled listener the registry built for this grid.
    pub fn attach(&mut self, listener: Option<Listener>) {
        self.listener = listener;
    }

    /// Drain the actions listener hooks have produced since the last call.
    pub fn take_pending(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.pending)
    }

    /// How many alert rules this grid holds — for a host that does NOT evaluate
    /// them and has to say so.
    pub(crate) fn alert_count(&self) -> usize {
        self.alerts.len()
    }

    /// Queue a notice from the host, drained with the listener's own.
    pub(crate) fn notice(&mut self, severity: &str, message: String) {
        self.pending.push(Action::Notify {
            severity: severity.to_string(),
            message,
        });
    }

    /// Whether a listener reshaped this grid's VIEW (filters/columns) since the
    /// last check — the host then persists the new config. Clears the flag.
    pub fn take_config_dirty(&mut self) -> bool {
        std::mem::take(&mut self.config_dirty)
    }

    /// Process listener actions: view-reshaping ones (`SetFilters`/`Hide`/`Show`
    /// columns) apply to THIS grid immediately (display-only, no confirm) and
    /// set the config-dirty flag; the rest (`Notify`/`Write`) queue for the host
    /// to drain and route (a write still goes through the operator confirm).
    pub(crate) fn push_actions(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::SetFilters(exprs) => {
                    let new: Vec<Filter> =
                        exprs.iter().filter_map(|s| parse_filter_expr(s)).collect();
                    // "Unparseable" must never read as "clear everything": a
                    // typo'd expression would otherwise wipe (and persist over)
                    // the operator's saved filters. Clearing requires an
                    // explicitly EMPTY list; a partial parse is refused whole,
                    // and the operator is told why.
                    if new.len() != exprs.len() {
                        let bad: Vec<&str> = exprs
                            .iter()
                            .filter(|s| parse_filter_expr(s).is_none())
                            .map(|s| s.as_str())
                            .collect();
                        self.pending.push(Action::Notify {
                            severity: "mid".into(),
                            message: format!("script filter ignored (unparseable): {bad:?}"),
                        });
                        continue;
                    }
                    // Only dirty on a real change, so a script re-asserting the
                    // same filter every cursor move doesn't churn persistence.
                    let changed = new.len() != self.filters.len()
                        || new
                            .iter()
                            .zip(&self.filters)
                            .any(|(a, b)| filter_json(a) != filter_json(b));
                    if changed {
                        self.filters = new;
                        self.config_dirty = true;
                    }
                }
                Action::HideColumns(cols) => {
                    for c in cols {
                        if self.hidden.insert(c) {
                            self.config_dirty = true;
                        }
                    }
                }
                Action::ShowColumns(cols) => {
                    for c in &cols {
                        if self.hidden.remove(c) {
                            self.config_dirty = true;
                        }
                    }
                }
                other => self.pending.push(other),
            }
        }
    }

    /// Fire `on_cursor` for the current cursor row, if a listener is attached.
    fn fire_cursor(&mut self, columns: &[Column], rows: &[GridRow]) {
        if self.listener.is_none() {
            return;
        }
        let vis = self.filtered(columns, rows);
        let Some(row) = vis.get(self.cursor_in(&vis)).copied() else {
            return;
        };
        let fields = row_fields(columns, row);
        let key = row.key.clone();
        let acts = self
            .listener
            .as_ref()
            .map(|l| {
                l.on_cursor(RowView {
                    key: &key,
                    fields: &fields,
                })
            })
            .unwrap_or_default();
        self.push_actions(acts);
    }

    /// Fire `on_key` for a raw key, if a listener is attached.
    fn fire_key(&mut self, chord: Chord, columns: &[Column], rows: &[GridRow]) {
        if self.listener.is_none() {
            return;
        }
        let vis = self.filtered(columns, rows);
        let row = vis.get(self.cursor_in(&vis)).copied();
        let fields = row.map(|r| row_fields(columns, r));
        let key = row.map(|r| r.key.clone());
        let disp = chord.display();
        let acts = self
            .listener
            .as_ref()
            .map(|l| {
                let rv = match (&key, &fields) {
                    (Some(k), Some(f)) => Some(RowView { key: k, fields: f }),
                    _ => None,
                };
                l.on_key(&disp, rv)
            })
            .unwrap_or_default();
        self.push_actions(acts);
    }

    /// Fire `on_submit` for the selected rows, if a listener is attached.
    fn fire_submit(&mut self, keys: &[String], columns: &[Column], rows: &[GridRow]) {
        if self.listener.is_none() {
            return;
        }
        let owned: Vec<(String, Vec<(String, String)>)> = rows
            .iter()
            .filter(|r| keys.contains(&r.key))
            .map(|r| (r.key.clone(), row_fields(columns, r)))
            .collect();
        let views: Vec<RowView> = owned
            .iter()
            .map(|(k, f)| RowView { key: k, fields: f })
            .collect();
        let acts = self
            .listener
            .as_ref()
            .map(|l| l.on_submit(&views))
            .unwrap_or_default();
        self.push_actions(acts);
    }

    /// Emit a `ConfigChanged` event, firing the listener's `on_config` hook.
    fn config_changed(&mut self) -> GridEvent {
        let cfg = self.config_json();
        if self.listener.is_some() {
            let acts = self
                .listener
                .as_ref()
                .map(|l| l.on_config(&cfg))
                .unwrap_or_default();
            self.push_actions(acts);
        }
        GridEvent::ConfigChanged(cfg)
    }

    /// The grid's editable config as JSON, to merge into the widget's persisted
    /// config (preserving other keys like `type`).
    pub(crate) fn config_json(&self) -> Value {
        serde_json::json!({
            "hidden": self.hidden.iter().cloned().collect::<Vec<String>>(),
            "columns": self.columns_cfg,
            "filters": self.with_unparsed("filters", self.filters.iter().map(filter_json)),
            "highlights": self.with_unparsed("highlights", self.highlights.iter().map(rule_json)),
            "alerts": self.with_unparsed("alerts", self.alerts.iter().map(alert_json)),
        })
    }

    /// One rule array as it goes back to disk: what the grid understands, then
    /// what it kept without understanding. Writing only the first half is how
    /// an unreadable rule got garbage-collected by an unrelated edit.
    fn with_unparsed(&self, key: &'static str, good: impl Iterator<Item = Value>) -> Vec<Value> {
        let mut out: Vec<Value> = good.collect();
        if let Some(bad) = self.unparsed.get(key) {
            out.extend(bad.iter().cloned());
        }
        out
    }

    /// Where the edit cursor is, as a list and an index — or `None` when the
    /// grid is not in edit mode.
    ///
    /// Pure arithmetic over the same layout `edit_items` builds
    /// (columns → filters → highlights → alerts), so the two cannot disagree
    /// about which row is selected.
    pub fn edit_selection(&self) -> Option<(EditSection, usize)> {
        if self.mode != Mode::Edit {
            return None;
        }
        let (nc, nf, nh) = (self.last_ncols, self.filters.len(), self.highlights.len());
        let total = nc + nf + nh + self.alerts.len();
        if total == 0 {
            return None;
        }
        let i = self.edit_cursor.min(total - 1);
        Some(if i < nc {
            (EditSection::Column, i)
        } else if i < nc + nf {
            (EditSection::Filter, i - nc)
        } else if i < nc + nf + nh {
            (EditSection::Highlight, i - nc - nf)
        } else {
            (EditSection::Alert, i - nc - nf - nh)
        })
    }

    /// The flat, ordered list of edit-mode items (columns, then each rule kind).
    fn edit_items(&self, columns: &[Column]) -> Vec<EditItem> {
        let mut v: Vec<EditItem> = (0..columns.len()).map(EditItem::Col).collect();
        v.extend((0..self.filters.len()).map(EditItem::Filter));
        v.extend((0..self.highlights.len()).map(EditItem::Highlight));
        v.extend((0..self.alerts.len()).map(EditItem::Alert));
        v
    }

    /// Parse a typed rule expression, check it against the LIVE columns, and add
    /// it. `Err` carries what to tell the operator.
    ///
    /// Validation happens here, once, for all three rule kinds — because a rule
    /// naming a column that does not exist fails DIFFERENTLY in each of them and
    /// silently in all three: a filter matches every row, an alert never fires,
    /// a highlight tones nothing. One typo, three unrelated-looking symptoms,
    /// no message. Rules are checked where they are WRITTEN, where the operator
    /// is still looking at what they typed.
    fn commit_rule(&mut self, kind: RuleKind, s: &str, columns: &[Column]) -> Result<(), String> {
        let known = |col: &str| columns.iter().any(|c| c.key == col);
        let unknown = |col: &str| {
            let names: Vec<&str> = columns.iter().map(|c| c.key.as_str()).take(6).collect();
            format!("no column `{col}` — this grid has: {}", names.join(", "))
        };
        match kind {
            RuleKind::Filter => match parse_filter_expr(s) {
                Some(f) if !known(&f.col) => Err(unknown(&f.col)),
                Some(f) => {
                    self.filters.push(f);
                    Ok(())
                }
                None => Err(kind.grammar().to_string()),
            },
            RuleKind::Highlight => match parse_highlight_expr(s) {
                Some(r) if !known(&r.col) => Err(unknown(&r.col)),
                Some(r) => {
                    self.highlights.push(r);
                    Ok(())
                }
                None => Err(kind.grammar().to_string()),
            },
            RuleKind::Alert => match parse_alert_expr(s) {
                Some(a) if !known(&a.col) => Err(unknown(&a.col)),
                Some(a) => {
                    self.alerts.push(a);
                    Ok(())
                }
                None => Err(kind.grammar().to_string()),
            },
        }
    }

    /// Delete the rule at an edit item (columns are not deletable). Returns
    /// whether anything was removed.
    fn delete_edit_item(&mut self, item: Option<&EditItem>) -> bool {
        match item {
            Some(EditItem::Filter(i)) if *i < self.filters.len() => {
                self.filters.remove(*i);
                true
            }
            Some(EditItem::Highlight(i)) if *i < self.highlights.len() => {
                self.highlights.remove(*i);
                true
            }
            Some(EditItem::Alert(i)) if *i < self.alerts.len() => {
                self.alerts.remove(*i);
                true
            }
            _ => false,
        }
    }

    fn clamp(&mut self, columns: &[Column], rows: &[GridRow]) {
        let n = self.filtered(columns, rows).len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
        let vcols = self.visible_columns(columns).len();
        self.col = self.col.min(vcols.saturating_sub(1));
        // Follow the cursor if it has just left the window — and no further, so
        // a filter that shortened the list cannot leave the view past its end.
        self.top = window_start(self.top, self.cursor, self.body_h(), n);
        self.last_ncols = columns.len();
    }

    /// Render the grid to semantic rows: a header, then the visible row window,
    /// with the cursor row toned `Focus` and highlight rules applied elsewhere.
    /// The pane keeps showing its DATA in every mode, including edit. The
    /// config editor is the floating modal
    /// ([`super::config_modal`]), which draws over the layout — so an operator
    /// editing a filter can still see the rows it applies to. The grid used to
    /// replace its own content with a sectioned editor here, which hid exactly
    /// the data being configured.
    pub fn render(&self, columns: &[Column], rows: &[GridRow]) -> Vec<Row> {
        let vcols = self.visible_columns(columns);
        if vcols.is_empty() {
            return vec![row_of(vec![Cell::text("no columns").toned(Tone::Muted)])];
        }
        let vis = self.filtered(columns, rows);
        // By identity, so the bar stays on the operator's row while a streaming
        // source shuffles the list under it.
        let cursor = self.cursor_in(&vis);

        // Horizontal window: columns fit into the width, keeping the cursor col
        // visible. Column i's source index is looked up from the host row.
        let widths = self.col_widths(columns, &vcols, &vis);
        let col_window = self.window_cols(&widths);

        // Vertical window: rows minus the header (and search line), cursor kept
        // visible. `body_h` reserves the search line so the window doesn't
        // overflow the tile and clip the bottom (cursor) row.
        let body_h = self.body_h();
        let top = window_start(self.top, cursor, body_h, vis.len());

        let mut out = Vec::with_capacity(body_h + 2);
        // Header (or the live search prompt).
        if self.showing_search() {
            out.push(row_of(vec![
                Cell::text(format!("/{}", self.query)).toned(Tone::Focus)
            ]));
        }
        out.push(row_of(
            col_window
                .clone()
                // Headers render uppercase (the column key stays lower-case).
                .map(|ci| Cell::text(vcols[ci].title.to_uppercase()).toned(Tone::Muted))
                .collect(),
        ));

        let selection = self.selection_range(&vis);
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
            // The row carries its IDENTITY out with it. `widget::Row::key` is
            // documented as a stable identity "so selection holds under
            // refresh", and the grid — the one place that HAS the identity —
            // emitted an empty string, which the first consumer would have read
            // as "every row is the same row".
            out.push(Row {
                key: r.key.clone(),
                cells,
            });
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
            // A rule naming a column that isn't present is skipped, not fatal —
            // a stale/typo'd key must not disable the rules that follow it
            // (matches `filtered`/`poll_alerts`, which also skip-and-continue).
            let Some(target_idx) = columns.iter().position(|c| c.key == rule.col) else {
                continue;
            };
            // A row shorter than the column list is compared as an EMPTY cell
            // rather than skipped, so a rule like `note ne x` still tones the
            // rows that are missing the cell entirely.
            let blank = GridCell::text("");
            let val = row.cells.get(target_idx).unwrap_or(&blank);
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
                // COLUMNS, not characters: a CJK cell draws twice as wide as it
                // measures by `chars()`, so the budget `window_cols` spends
                // here has to be the budget the renderer actually fills.
                let header = super::text::cols(&c.title);
                let data = vis
                    .iter()
                    .filter_map(|r| src.and_then(|s| r.cells.get(s)))
                    .map(|cell| super::text::cols(&cell.text))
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

/// A CHROME row — the header, the search line, a placeholder. Not data, so it
/// gets a reserved identity rather than an empty one that could collide with a
/// data row whose key is genuinely blank.
fn row_of(cells: Vec<Cell>) -> Row {
    Row {
        key: "__chrome__".into(),
        cells,
    }
}

/// A row's `(column-key, cell-text)` pairs, for a listener [`RowView`].
fn row_fields(columns: &[Column], row: &GridRow) -> Vec<(String, String)> {
    columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            (
                c.key.clone(),
                row.cells
                    .get(i)
                    .map(|cell| cell.text.clone())
                    .unwrap_or_default(),
            )
        })
        .collect()
}

/// Case-insensitive substring search, without allocating for the ASCII case.
///
/// The search used to lowercase every CELL of every row into a fresh `String`
/// on each pass — one allocation per cell, per frame, per keystroke. Text in a
/// trading console is overwhelmingly ASCII, so that case is done in place and
/// anything else falls back to the allocating path it always used.
fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let (h, n) = (haystack.as_bytes(), needle.as_bytes());
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// The first visible row: `top`, moved only as far as it must be for `cursor` to
/// stay on screen.
///
/// The window used to be DERIVED from the cursor (`cursor - height/2`), which
/// centred it — so the cursor sat in the middle of the pane and could never
/// reach the rows below it; pressing `j` scrolled the table under a cursor that
/// never moved. Every table the operator already uses works the other way: the
/// cursor moves to the bottom row first, and only then does the view follow.
///
/// Pure, and applied to the stored `top` by both the renderer and the click
/// map, so the two cannot disagree about which row is under the pointer.
fn window_start(top: usize, cursor: usize, height: usize, len: usize) -> usize {
    if len <= height || height == 0 {
        return 0;
    }
    let max_top = len - height;
    let mut t = top.min(max_top);
    if cursor < t {
        t = cursor; // walked off the top
    } else if cursor >= t + height {
        t = cursor + 1 - height; // walked off the bottom
    }
    t.min(max_top)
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

    /// Scrolling has to answer to more than vim. Each pair below moves the
    /// cursor identically — the second spelling is the one someone who has never
    /// opened vim reaches for first, in a widget whose whole job is scrolling.
    /// The cursor must be able to reach the BOTTOM of the pane. The window used
    /// to be derived from the cursor and centred it, so `j` scrolled the table
    /// under a cursor pinned to the middle row — the rows below it were
    /// unreachable.
    /// Search stayed case-insensitive when it stopped allocating — including
    /// for the non-ASCII text that still takes the old path.
    #[test]
    fn case_insensitive_search_matches_without_allocating_for_ascii() {
        assert!(contains_ignore_case("RUNNING", "run"));
        assert!(contains_ignore_case("running", "RUN"));
        assert!(contains_ignore_case("BTC-USD", "c-u"));
        assert!(!contains_ignore_case("RUNNING", "stopped"));
        assert!(!contains_ignore_case("ab", "abc"), "needle longer than hay");
        assert!(
            contains_ignore_case("anything", ""),
            "an empty query matches"
        );
        // Non-ASCII falls back to the allocating path and still folds case.
        assert!(contains_ignore_case("ÉCART", "écart"));
        assert!(!contains_ignore_case("ÉCART", "zzz"));
    }

    #[test]
    fn the_cursor_walks_to_the_bottom_before_the_rows_move() {
        let h = 10; // 1 header + 9 data rows
        let body = 9;
        let len = 40;
        // Walking down: the view does not move until the cursor leaves it.
        let mut top = 0;
        for cursor in 0..body {
            top = window_start(top, cursor, body, len);
            assert_eq!(top, 0, "row {cursor} is on screen already");
        }
        // One past the bottom scrolls by exactly one row, not by half a page.
        top = window_start(top, body, body, len);
        assert_eq!(top, 1);

        // Walking back up behaves the same way in reverse.
        for cursor in (0..body).rev() {
            top = window_start(top, cursor, body, len);
        }
        assert_eq!(top, 0, "back to the top, one row at a time");

        // The end is the end: `G` shows the last screenful, never past it.
        let top = window_start(0, len - 1, body, len);
        assert_eq!(top, len - body);
        // A list that fits never scrolls at all.
        assert_eq!(window_start(5, 3, body, 4), 0);
        let _ = h;
    }

    /// The stored window follows the cursor through the real key path, and a
    /// list that fits never scrolls at all.
    #[test]
    fn the_window_follows_the_cursor_through_the_keys() {
        let c = cols(&["n"]);
        let r: Vec<GridRow> = (0..50)
            .map(|i| GridRow {
                key: i.to_string(),
                cells: vec![GridCell::text(format!("row{i}"))],
            })
            .collect();
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 12); // 11 data rows
        let down = Chord {
            code: KeyCode::Char('j'),
            ctrl: false,
            alt: false,
        };
        for _ in 0..10 {
            g.handle_key(down, &c, &r);
        }
        assert_eq!(g.top, 0, "ten rows down is still on the first screen");
        g.handle_key(down, &c, &r);
        assert_eq!(g.top, 1, "the eleventh scrolls by one");

        // `G` shows the last screenful and no further.
        g.handle_key(
            Chord {
                code: KeyCode::Char('G'),
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        );
        assert_eq!(g.top, 50 - 11);
        let shown = g.render(&c, &r);
        assert!(
            format!("{shown:?}").contains("row49"),
            "the last row is visible"
        );
    }

    #[test]
    fn page_home_and_end_match_their_vim_spellings() {
        let c = cols(&["n"]);
        let owned: Vec<(String, Vec<String>)> = (0..100)
            .map(|i| (i.to_string(), vec![i.to_string()]))
            .collect();
        let refs: Vec<(&str, Vec<&str>)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.iter().map(String::as_str).collect()))
            .collect();
        let r: Vec<GridRow> = refs
            .iter()
            .map(|(k, cells)| GridRow {
                key: (*k).to_string(),
                cells: cells.iter().map(|t| GridCell::text(*t)).collect(),
            })
            .collect();

        let press = |code: KeyCode, ctrl: bool, first: Option<KeyCode>| {
            let mut g = Grid::from_config(&BTreeMap::new());
            g.set_area(40, 12);
            if let Some(f) = first {
                g.handle_key(
                    Chord {
                        code: f,
                        ctrl: false,
                        alt: false,
                    },
                    &c,
                    &r,
                );
            }
            g.handle_key(
                Chord {
                    code,
                    ctrl,
                    alt: false,
                },
                &c,
                &r,
            );
            g.cursor
        };

        let down = press(KeyCode::Char('d'), true, None);
        assert!(down > 0, "Ctrl-d moved a page: {down}");
        assert_eq!(
            press(KeyCode::PageDown, false, None),
            down,
            "PageDown == C-d"
        );
        assert_eq!(press(KeyCode::End, false, None), 99, "End == G");
        assert_eq!(press(KeyCode::Char('G'), false, None), 99);

        // And back, from the bottom.
        let bottom = Some(KeyCode::Char('G'));
        let up = press(KeyCode::Char('u'), true, bottom);
        assert!(up < 99, "Ctrl-u moved back a page: {up}");
        assert_eq!(press(KeyCode::PageUp, false, bottom), up, "PageUp == C-u");
        assert_eq!(press(KeyCode::Home, false, bottom), 0, "Home == g");
        assert_eq!(press(KeyCode::Char('g'), false, bottom), 0);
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
    fn highlight_skips_an_unknown_column_and_still_applies_later_rules() {
        // A rule naming a missing column must be skipped, not abort every rule
        // after it (regression: a `?` used to return None from the whole fn).
        let mut config = BTreeMap::new();
        config.insert(
            "highlights".to_string(),
            serde_json::json!([
                { "col": "gone", "op": "eq", "value": "X", "tone": "warn", "target": "row" },
                { "col": "state", "op": "eq", "value": "STOP", "tone": "danger", "target": "row" }
            ]),
        );
        let g = Grid::from_config(&config);
        let mut g = g;
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["A", "RUN"]), ("b", &["B", "STOP"])]);
        let out = g.render(&c, &r);
        // out[0] = header, out[1] = row a (cursor → Focus), out[2] = row b (STOP).
        let row_b = &out[2];
        assert_eq!(
            row_b.cells[0].tone,
            Tone::Danger,
            "the STOP rule still fires despite the earlier unknown-column rule"
        );
    }

    #[test]
    fn search_line_keeps_the_cursor_row_on_screen() {
        // With the search line shown, the row window must reserve it so the
        // bottom (cursor) row isn't painted past the tile and clipped.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 5); // header + search + 3 data rows
        let c = cols(&["name"]);
        let data: Vec<(&str, &[&str])> = vec![
            ("a", &["n1"]),
            ("b", &["n2"]),
            ("c", &["n3"]),
            ("d", &["n4"]),
            ("e", &["n5"]),
        ];
        let r = rows(&data);
        g.handle_key(chord('/'), &c, &r); // start typing a search
        g.handle_key(chord('n'), &c, &r); // query "n" matches every row
        g.handle_key(
            Chord {
                code: KeyCode::Enter,
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        ); // commit: the search line stays shown, keys resume navigating
        g.handle_key(chord('G'), &c, &r); // jump to the last row
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("e"));
        let out = g.render(&c, &r);
        // 5 lines total: search + header + 3 rows — never more than the area.
        assert!(out.len() <= 5, "window never exceeds the tile height");
        // The cursor row (Focus tone) is among the painted rows.
        let has_cursor = out
            .iter()
            .any(|row| row.cells.first().is_some_and(|c| c.tone == Tone::Focus));
        assert!(has_cursor, "the cursor row stays visible while searching");
    }

    #[test]
    fn distinct_alerts_on_the_same_cell_both_fire() {
        // Two rules sharing col/op/value but differing in severity/message must
        // each fire (regression: the dedup key omitted severity+message).
        let mut config = BTreeMap::new();
        config.insert(
            "alerts".to_string(),
            serde_json::json!([
                { "col": "state", "op": "eq", "value": "STOP", "severity": "mid", "message": "watch" },
                { "col": "state", "op": "eq", "value": "STOP", "severity": "high", "message": "halt" }
            ]),
        );
        let mut g = Grid::from_config(&config);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["A", "STOP"])]);
        let fired = g.poll_alerts(&c, &r);
        assert_eq!(fired.len(), 2, "both distinct rules fire on the same row");
        let msgs: Vec<&str> = fired.iter().map(|f| f.message.as_str()).collect();
        assert!(msgs.contains(&"watch") && msgs.contains(&"halt"));
        // A second poll with no change re-fires nothing (each stays de-duped).
        assert!(g.poll_alerts(&c, &r).is_empty());
    }

    #[test]
    fn listener_actions_reshape_columns_and_the_filter_query() {
        use super::Action;
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(60, 12);
        let c = cols(&["name", "state", "pnl"]);
        let r = rows(&[("a", &["A", "RUN", "1"]), ("b", &["B", "STOP", "2"])]);

        // Hide a column → gone from the visible set; config marked dirty.
        g.push_actions(vec![Action::HideColumns(vec!["pnl".into()])]);
        assert!(g.take_config_dirty(), "a hide marks config dirty");
        let vis: Vec<String> = g
            .visible_columns(&c)
            .iter()
            .map(|c| c.key.clone())
            .collect();
        assert!(!vis.contains(&"pnl".to_string()), "pnl hidden");
        assert!(vis.contains(&"state".to_string()), "state still shown");
        // Hiding the same column again is a no-op (not dirty).
        g.push_actions(vec![Action::HideColumns(vec!["pnl".into()])]);
        assert!(!g.take_config_dirty(), "re-hiding is not a change");

        // Show it back → returns; dirty. Showing a non-hidden column is a no-op.
        g.push_actions(vec![Action::ShowColumns(vec!["pnl".into()])]);
        assert!(g.take_config_dirty());
        assert!(
            g.visible_columns(&c).iter().any(|c| c.key == "pnl"),
            "pnl shown"
        );
        g.push_actions(vec![Action::ShowColumns(vec!["pnl".into()])]);
        assert!(
            !g.take_config_dirty(),
            "showing a shown column is not a change"
        );

        // Set a filter (the query) → only matching rows survive; dirty.
        g.push_actions(vec![Action::SetFilters(vec!["state eq STOP".into()])]);
        assert!(g.take_config_dirty());
        let f = g.filtered(&c, &r);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].key, "b");
        // The identical filter again → not dirty (no persistence churn).
        g.push_actions(vec![Action::SetFilters(vec!["state eq STOP".into()])]);
        assert!(!g.take_config_dirty());
        // Clearing filters → all rows return; dirty.
        g.push_actions(vec![Action::SetFilters(vec![])]);
        assert!(g.take_config_dirty());
        assert_eq!(g.filtered(&c, &r).len(), 2);
        // A malformed filter expr must NOT wipe the operator's existing
        // filters. Set a real filter FIRST, then send a typo — the saved filter
        // must survive. (An earlier version of this test ran against an
        // already-empty filter list, so it passed whether the typo was ignored
        // or wiped everything: it proved nothing.)
        g.push_actions(vec![Action::SetFilters(vec!["state eq STOP".into()])]);
        let _ = g.take_config_dirty();
        let _ = g.take_pending();
        assert_eq!(g.filtered(&c, &r).len(), 1, "the real filter applies");
        g.push_actions(vec![Action::SetFilters(vec!["state=STOP".into()])]); // typo: no spaces
        assert_eq!(
            g.filtered(&c, &r).len(),
            1,
            "an unparseable filter is refused, NOT read as 'clear everything'"
        );
        assert!(!g.take_config_dirty(), "a refused filter persists nothing");
        let notes = g.take_pending();
        assert!(
            matches!(&notes[0], Action::Notify { message, .. } if message.contains("unparseable")),
            "the operator is told the filter was ignored: {notes:?}"
        );
        // A partially-bad list is refused whole — never half-applied.
        g.push_actions(vec![Action::SetFilters(vec![
            "state eq RUN".into(),
            "junk".into(),
        ])]);
        assert_eq!(g.filtered(&c, &r).len(), 1, "still the original filter");
        let _ = g.take_pending();
        // An explicitly EMPTY list remains the way to clear.
        g.push_actions(vec![Action::SetFilters(vec![])]);
        assert_eq!(g.filtered(&c, &r).len(), 2, "an empty list clears");
        assert!(g.take_config_dirty(), "clearing a real filter is a change");

        // Notify/Write are NOT view actions — they queue to pending, not dirty.
        g.push_actions(vec![Action::Notify {
            severity: "low".into(),
            message: "hi".into(),
        }]);
        assert!(!g.take_config_dirty());
        assert_eq!(g.take_pending().len(), 1, "notify queued for the host");

        // The reshaped view round-trips through config_json (persisted form).
        g.push_actions(vec![Action::HideColumns(vec!["pnl".into()])]);
        let cfg = g.config_json();
        let hidden = cfg.get("hidden").and_then(|v| v.as_array()).unwrap();
        assert!(hidden.iter().any(|v| v.as_str() == Some("pnl")));
    }

    #[test]
    fn modes_transition_directly_without_escaping_first() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"])]);
        assert_eq!(g.mode, Mode::Normal);
        g.handle_key(chord('v'), &c, &r);
        assert_eq!(g.mode, Mode::Visual);
        // Visual → Edit directly (previously needed Esc → Normal → e).
        g.handle_key(chord('e'), &c, &r);
        assert_eq!(g.mode, Mode::Edit);
        // Edit → Visual directly.
        g.handle_key(chord('v'), &c, &r);
        assert_eq!(g.mode, Mode::Visual);
        // Visual → Edit via `i` too.
        g.handle_key(chord('i'), &c, &r);
        assert_eq!(g.mode, Mode::Edit);
        // Edit → Normal via Esc.
        g.handle_key(
            Chord {
                code: KeyCode::Esc,
                ctrl: false,
                alt: false,
            },
            &c,
            &r,
        );
        assert_eq!(g.mode, Mode::Normal);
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
        assert_eq!(out[0].cells[0].text, "NAME");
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
        assert_eq!(out[0].cells[0].text, "NAME");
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
        // `e` enters edit mode. The pane keeps rendering its DATA — the config
        // editor is the floating modal now, so the rows being configured stay
        // visible instead of being replaced by a sectioned editor.
        assert_eq!(g.handle_key(chord('e'), &c, &r), GridEvent::Consumed);
        assert_eq!(g.mode_str(), "edit");
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells[0].text, "NAME", "still the data header");
        assert!(
            out.iter()
                .any(|row| row.cells.iter().any(|c| c.text == "Ada")),
            "the data is still on screen while editing: {out:?}"
        );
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
        assert_eq!(out[0].cells[0].text, "NAME");
    }

    /// A rendered row carries the identity of the row it came from.
    ///
    /// `widget::Row::key` is documented as a stable identity "so selection
    /// holds under refresh", and the grid — the one place that has the
    /// identity — emitted an empty string for every row.
    #[test]
    fn rendered_rows_carry_their_identity_out() {
        let c = cols(&["name"]);
        let r = rows(&[("bot-a", &["Ada"]), ("bot-b", &["Bob"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(20, 10);
        let out = g.render(&c, &r);
        assert_eq!(out[0].key, "__chrome__", "the header is not a data row");
        assert_eq!(
            out.iter()
                .skip(1)
                .map(|x| x.key.as_str())
                .collect::<Vec<_>>(),
            vec!["bot-a", "bot-b"]
        );
    }

    /// The cursor is a ROW, not a position. A streaming source prepends, so a
    /// positional cursor crawled away from the row the operator chose — at the
    /// rate rows arrived — and the bar ended up on a row that did not exist
    /// when they pressed `j`.
    #[test]
    fn the_cursor_holds_its_row_when_the_list_grows_underneath() {
        let c = cols(&["asset"]);
        let before = rows(&[("r3", &["c"]), ("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(20, 10);
        g.handle_key(chord('j'), &c, &before); // cursor onto r2
        assert_eq!(g.selected_key(&c, &before).as_deref(), Some("r2"));

        // Two new rows arrive at the FRONT, the way a stream delivers them.
        let after = rows(&[
            ("r5", &["e"]),
            ("r4", &["d"]),
            ("r3", &["c"]),
            ("r2", &["b"]),
            ("r1", &["a"]),
        ]);
        assert_eq!(
            g.selected_key(&c, &after).as_deref(),
            Some("r2"),
            "same row, new position"
        );
        // And the bar is drawn on it, not on whatever slid into index 1.
        let out = g.render(&c, &after);
        let bar: Vec<&str> = out
            .iter()
            .filter(|r| r.cells.iter().all(|cell| cell.tone == Tone::Focus))
            .map(|r| r.cells[0].text.as_str())
            .collect();
        assert_eq!(bar, vec!["b"], "the focus bar is on r2: {out:?}");
        // A move continues from where the operator sees the bar.
        g.handle_key(chord('j'), &c, &after);
        assert_eq!(g.selected_key(&c, &after).as_deref(), Some("r1"));

        // When the row genuinely goes away, the index is the fallback.
        let gone = rows(&[("r5", &["e"]), ("r4", &["d"])]);
        assert!(
            g.selected_key(&c, &gone).is_some(),
            "still points at a row that exists"
        );
    }

    /// A visual selection is a set of ROWS. A refresh between `v` and `y` used
    /// to hand the host whatever now sat between the two indices — rows the
    /// operator had never highlighted.
    #[test]
    fn a_visual_selection_survives_a_refresh_that_reorders_the_rows() {
        let c = cols(&["asset"]);
        let before = rows(&[("r3", &["c"]), ("r2", &["b"]), ("r1", &["a"])]);
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(20, 10);
        g.handle_key(chord('j'), &c, &before); // onto r2
        g.handle_key(chord('v'), &c, &before); // anchor on r2
        g.handle_key(chord('j'), &c, &before); // extend to r1

        let after = rows(&[
            ("r5", &["e"]),
            ("r4", &["d"]),
            ("r3", &["c"]),
            ("r2", &["b"]),
            ("r1", &["a"]),
        ]);
        let ev = g.handle_key(chord('y'), &c, &after);
        match ev {
            GridEvent::Submit(keys) => assert_eq!(
                keys,
                vec!["r2".to_string(), "r1".to_string()],
                "the rows that were highlighted, not the positions"
            ),
            other => panic!("expected Submit, got {other:?}"),
        }
    }

    /// A rule orders by the VALUE a cell renders, not by its rendering.
    ///
    /// The shipped bug: the runs widget renders `total_return: 0.021` as
    /// `+2.10%`, which does not parse as a float, so `gt`/`lt` fell through to
    /// bytewise ordering — `'+'` (0x2B) sorts below `'0'` (0x30) — and
    /// `return lt 0` matched EVERY profitable run. As a filter that blanked the
    /// grid; as a highlight it painted the whole book red; as an alert it paged
    /// high severity once per row.
    #[test]
    fn rules_compare_the_value_a_cell_renders_not_its_formatting() {
        let c = cols(&["id", "return"]);
        // Exactly what RunsWidget builds: formatted text carrying its value.
        let r = vec![
            GridRow {
                key: "win".into(),
                cells: vec![GridCell::text("win"), GridCell::text("+2.10%").valued(2.10)],
            },
            GridRow {
                key: "loss".into(),
                cells: vec![
                    GridCell::text("loss"),
                    GridCell::text("-3.00%").valued(-3.00),
                ],
            },
        ];

        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('f'), &c, &r);
        typ(&mut g, "return lt 0", &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // leave edit mode

        let out = g.render(&c, &r);
        assert_eq!(out.len(), 2, "header + only the losing run: {out:?}");
        assert!(out[1].cells.iter().any(|cell| cell.text == "loss"));

        // And the other direction, on the alert path — the one that pages.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('a'), &c, &r);
        typ(&mut g, "return lt 0 high drawdown", &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        let fired = g.poll_alerts(&c, &r);
        assert_eq!(fired.len(), 1, "only the loss crosses: {fired:?}");
        assert_eq!(fired[0].row, "loss");
    }

    /// A cell whose host never declared a value still orders numerically when
    /// its text plainly IS a number — the safety net under the declaration, for
    /// scripted widgets and JSON sources. Text that is not a number keeps
    /// lexicographic order, which is what `id gt r5` means.
    #[test]
    fn undeclared_numbers_parse_out_of_the_text_and_words_stay_lexicographic() {
        let money = GridCell::text("$1,200.00");
        assert!(Op::Gt.test(&money, "1000"));
        assert!(!Op::Lt.test(&money, "1000"));
        let pct = GridCell::text("+2.10%");
        assert!(Op::Gt.test(&pct, "0"));
        assert!(!Op::Lt.test(&pct, "0"));
        // Not a number on either side: bytewise, as before.
        let word = GridCell::text("running");
        assert!(Op::Gt.test(&word, "aborted"));
        assert!(Op::Lt.test(&word, "stopped"));
        // A declared value wins over anything the text says.
        let odd = GridCell::text("two hundred").valued(200.0);
        assert!(Op::Gt.test(&odd, "100"));
    }

    // Type a string into an open prompt (each char via handle_key).
    fn typ(g: &mut Grid, s: &str, c: &[Column], r: &[GridRow]) {
        for ch in s.chars() {
            g.handle_key(chord_key(KeyCode::Char(ch)), c, r);
        }
    }

    #[test]
    fn edit_add_filter_persists_and_filters_rows() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('e'), &c, &r); // edit mode
        g.handle_key(chord('f'), &c, &r); // open filter prompt
        assert_eq!(g.mode_str(), "filter?");
        typ(&mut g, "state = RUN", &c, &r);
        let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        // The change persists to config…
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                let f = &cfg["filters"].as_array().unwrap()[0];
                assert_eq!(f["col"], "state");
                assert_eq!(f["op"], "eq");
                assert_eq!(f["value"], "RUN");
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // …and only the matching row survives in normal mode.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
        let out = g.render(&c, &r);
        // header + exactly one data row (Ada / RUN)
        assert_eq!(out.len(), 2, "one row passes the filter: {out:?}");
        assert!(out[1].cells.iter().any(|cell| cell.text == "Ada"));
    }

    #[test]
    fn edit_add_highlight_and_alert() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('e'), &c, &r);
        // Highlight: STOP rows danger.
        g.handle_key(chord('h'), &c, &r);
        typ(&mut g, "state = STOP danger row", &c, &r);
        g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        // Alert: a bad state.
        g.handle_key(chord('a'), &c, &r);
        typ(&mut g, "state = STOP high halt", &c, &r);
        let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                assert_eq!(cfg["highlights"].as_array().unwrap().len(), 1);
                let a = &cfg["alerts"].as_array().unwrap()[0];
                assert_eq!(a["severity"], "high");
                assert_eq!(a["message"], "halt");
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // The highlight tones the (non-cursor) STOP row danger.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        let out = g.render(&c, &r);
        assert!(out[2].cells.iter().all(|cell| cell.tone == Tone::Danger));
    }

    #[test]
    fn edit_invalid_rule_does_not_commit_and_says_why() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["Ada"])]);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('f'), &c, &r);
        typ(&mut g, "garbage", &c, &r);
        // A non-parsing rule emits no config change, and the prompt STAYS —
        // holding what was typed and the grammar it did not match, so the fix
        // is an edit rather than retyping the rule blind.
        let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
        assert_eq!(ev, GridEvent::Consumed);
        assert_eq!(g.mode_str(), "filter?", "the prompt is still open");
        let p = g.prompt().expect("prompt open");
        assert_eq!(p.buf, "garbage", "what was typed is kept");
        assert!(p.error.expect("a reason").contains("col op value"));
        // Typing again clears the refusal; Esc abandons the rule.
        g.handle_key(chord_key(KeyCode::Backspace), &c, &r);
        assert!(g.prompt().expect("still open").error.is_none());
        g.handle_key(chord_key(KeyCode::Esc), &c, &r);
        assert_eq!(g.mode_str(), "edit", "Esc closes the prompt");
        // No filter was added.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        assert_eq!(g.render(&c, &r).len(), 2, "row still shows (no filter)");
    }

    /// A rule naming a column that does not exist is refused where it is
    /// WRITTEN. It used to be accepted and persisted, then fail differently and
    /// silently in each rule kind: a filter matched every row, an alert never
    /// fired, a highlight toned nothing. One typo, no message.
    #[test]
    fn a_rule_naming_an_unknown_column_is_refused_at_the_prompt() {
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        for (open, text) in [
            ('f', "stat = RUN"),
            ('h', "stat = RUN danger row"),
            ('a', "stat = RUN high halt"),
        ] {
            let mut g = Grid::from_config(&BTreeMap::new());
            g.set_area(40, 10);
            g.handle_key(chord('e'), &c, &r);
            g.handle_key(chord(open), &c, &r);
            typ(&mut g, text, &c, &r);
            let ev = g.handle_key(chord_key(KeyCode::Enter), &c, &r);
            assert_eq!(ev, GridEvent::Consumed, "{text} committed nothing");
            let p = g.prompt().unwrap_or_else(|| panic!("{text}: prompt open"));
            let why = p.error.unwrap_or_else(|| panic!("{text}: a reason"));
            assert!(why.contains("no column `stat`"), "{text}: {why}");
            assert!(why.contains("name, state"), "{text}: names the real ones");
            // Nothing reached the config.
            let cfg = g.config_json();
            for key in ["filters", "highlights", "alerts"] {
                assert!(
                    cfg[key].as_array().is_none_or(|a| a.is_empty()),
                    "{text}: {key} stayed empty"
                );
            }
        }
        // The same expression with the RIGHT column is taken.
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        g.handle_key(chord('e'), &c, &r);
        g.handle_key(chord('f'), &c, &r);
        typ(&mut g, "state = RUN", &c, &r);
        assert!(matches!(
            g.handle_key(chord_key(KeyCode::Enter), &c, &r),
            GridEvent::ConfigChanged(_)
        ));
    }

    /// A rule the grid cannot read is kept, not quietly deleted.
    ///
    /// The loss took two steps: load dropped the unreadable element, and the
    /// next unrelated edit re-emitted the array without it and overwrote
    /// `tree.json`. An operator lost a rule by toggling a column.
    #[test]
    fn an_unreadable_rule_survives_load_and_the_next_edit() {
        let cfg: BTreeMap<String, Value> = [
            (
                "alerts".to_string(),
                serde_json::json!([
                    { "col": "state", "op": "eq", "value": "STOP", "severity": "high" },
                    { "col": "state", "op": "wat", "value": "STOP" },
                ]),
            ),
            (
                "filters".to_string(),
                serde_json::json!([{ "col": "state", "op": "nope", "value": "RUN" }]),
            ),
        ]
        .into_iter()
        .collect();
        let mut g = Grid::from_config(&cfg);
        // The operator is told, once per unreadable rule.
        let notices = g.take_pending();
        assert_eq!(notices.len(), 2, "one notice per bad rule: {notices:?}");
        assert!(notices.iter().all(|a| matches!(
            a, Action::Notify { message, .. } if message.contains("INACTIVE")
        )));

        // An unrelated edit (toggle a column) re-emits the config…
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"])]);
        g.handle_key(chord('e'), &c, &r);
        let ev = g.handle_key(chord(' '), &c, &r);
        let cfg = match ev {
            GridEvent::ConfigChanged(cfg) => cfg,
            other => panic!("expected ConfigChanged, got {other:?}"),
        };
        // …carrying BOTH rules it could read and the ones it could not.
        let alerts = cfg["alerts"].as_array().expect("alerts");
        assert_eq!(alerts.len(), 2, "the unreadable alert is still there");
        assert!(
            alerts.iter().any(|a| a["op"] == "wat"),
            "verbatim: {alerts:?}"
        );
        let filters = cfg["filters"].as_array().expect("filters");
        assert_eq!(filters.len(), 1, "the unreadable filter survives too");
    }

    /// An alert written without a severity used to be dropped by the very line
    /// meant to give it one: the default was `warn`, which the validator
    /// rejected, so `unwrap_or("warn")?` could only ever return `None`. And
    /// `warn` is the word the HIGHLIGHT grammar teaches, so operators typed it.
    #[test]
    fn an_alert_takes_a_default_severity_and_warn_means_mid() {
        let cfg: BTreeMap<String, Value> = [(
            "alerts".to_string(),
            serde_json::json!([
                { "col": "state", "op": "eq", "value": "STOP" },
                { "col": "state", "op": "eq", "value": "HALT", "severity": "warn" },
            ]),
        )]
        .into_iter()
        .collect();
        let g = Grid::from_config(&cfg);
        let alerts = g.config_json()["alerts"].as_array().cloned().unwrap();
        assert_eq!(alerts.len(), 2, "neither was dropped: {alerts:?}");
        assert_eq!(alerts[0]["severity"], "mid", "the default validates");
        assert_eq!(alerts[1]["severity"], "mid", "warn normalises to mid");
        // And the typed grammar accepts it too.
        assert_eq!(valid_severity("warn"), Some("mid"));
        assert_eq!(valid_severity("nonsense"), None);
    }

    #[test]
    fn edit_reorder_moves_a_column() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name", "state", "pnl"]);
        let r = rows(&[("a", &["A", "RUN", "1"])]);
        g.handle_key(chord('e'), &c, &r); // edit; cursor on the first column (name)
                                          // `]` moves `name` later (after `state`).
        match g.handle_key(chord_key(KeyCode::Char(']')), &c, &r) {
            GridEvent::ConfigChanged(cfg) => {
                let order: Vec<&str> = cfg["columns"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                assert_eq!(order, vec!["state", "name", "pnl"]);
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        // The table header now reflects the new order.
        g.handle_key(chord_key(KeyCode::Enter), &c, &r); // exit edit
        let out = g.render(&c, &r);
        assert_eq!(out[0].cells[0].text, "STATE");
        assert_eq!(out[0].cells[1].text, "NAME");
    }

    #[test]
    fn edit_delete_removes_a_rule() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "filters": [ {"col":"state","op":"eq","value":"RUN"} ]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        g.set_area(40, 10);
        let c = cols(&["name", "state"]);
        let r = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        g.handle_key(chord('e'), &c, &r); // edit
                                          // Items: Col(0), Col(1), Filter(0). Move to the filter (2 downs) and delete.
        g.handle_key(chord('j'), &c, &r);
        g.handle_key(chord('j'), &c, &r);
        let ev = g.handle_key(chord('d'), &c, &r);
        match ev {
            GridEvent::ConfigChanged(cfg) => {
                assert!(cfg["filters"].as_array().unwrap().is_empty());
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
    }

    #[test]
    fn scroll_moves_the_cursor_and_clamps() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[
            ("a", &["A"]),
            ("b", &["B"]),
            ("c", &["C"]),
            ("d", &["D"]),
            ("e", &["E"]),
        ]);
        // Scroll down a notch (3 rows).
        assert!(g.scroll(false, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("d"));
        // Down again clamps to the last.
        assert!(g.scroll(false, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("e"));
        // At the bottom, no further move.
        assert!(!g.scroll(false, &c, &r));
        // Scroll up.
        assert!(g.scroll(true, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("b"));
    }

    #[test]
    fn click_row_maps_content_y_to_a_row() {
        let mut g = Grid::from_config(&BTreeMap::new());
        g.set_area(40, 10);
        let c = cols(&["name"]);
        let r = rows(&[("a", &["A"]), ("b", &["B"]), ("c", &["C"])]);
        // Layout: dy 0 = header, dy 1 = row a, dy 2 = row b, dy 3 = row c.
        assert!(!g.click_row(0, &c, &r), "header click is a no-op");
        assert!(g.click_row(3, &c, &r), "third data row");
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
        assert!(g.click_row(1, &c, &r), "back to the first data row");
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("a"));
        // A click past the last row clamps to the last.
        assert!(g.click_row(9, &c, &r));
        assert_eq!(g.selected_key(&c, &r).as_deref(), Some("c"));
    }

    #[test]
    fn poll_alerts_fires_once_per_crossing_and_rearms() {
        let cfg: BTreeMap<String, Value> = serde_json::from_value(serde_json::json!({
            "alerts": [ {"col":"state","op":"eq","value":"STOP","severity":"high","message":"halt"} ]
        }))
        .unwrap();
        let mut g = Grid::from_config(&cfg);
        let c = cols(&["name", "state"]);
        let stopped = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "STOP"])]);
        // First crossing fires once.
        let fired = g.poll_alerts(&c, &stopped);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].severity, "high");
        assert_eq!(fired[0].message, "halt");
        assert_eq!(fired[0].row, "b");
        // Still matching → no re-fire.
        assert!(g.poll_alerts(&c, &stopped).is_empty());
        // Row stops matching → alert re-arms.
        let running = rows(&[("a", &["Ada", "RUN"]), ("b", &["Bob", "RUN"])]);
        assert!(g.poll_alerts(&c, &running).is_empty());
        // …and fires again on the next crossing.
        assert_eq!(g.poll_alerts(&c, &stopped).len(), 1);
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
