//! The **widget config modal** — a floating, tabbed editor for a grid widget.
//!
//! Per `docs/dia/widget.png`: four tabs (DATA / FILTERS / ALERTS / SCRIPTS)
//! over the widget's own configuration, with `Save` and `Cancel` on the footer.
//! It floats centred over the layout rather than replacing the pane, so the
//! operator keeps the surrounding context while editing.
//!
//! **Open/close is derived, not stored.** The modal is shown exactly when the
//! focused widget reports `edit` mode, so entering edit mode opens it and
//! leaving closes it — there is no second piece of state that could disagree
//! with the widget about whether it is being edited.
//!
//! The tabs are a view of what the grid already keeps:
//!
//! | Tab | Shows |
//! |---|---|
//! | DATA | the source (entity type / route) and which columns are shown |
//! | FILTERS | the row query — `field op value`, one per line |
//! | ALERTS | alert rules with severity, plus *Visual Actions* (highlight rules) |
//! | SCRIPTS | the attached listener script |

use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use serde_json::Value;

use super::theme::Theme;
use super::ui;

/// Which tab of the config modal is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Data,
    Filters,
    Alerts,
    Scripts,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Data, Tab::Filters, Tab::Alerts, Tab::Scripts];

    pub fn as_str(self) -> &'static str {
        match self {
            Tab::Data => "DATA",
            Tab::Filters => "FILTERS",
            Tab::Alerts => "ALERTS",
            Tab::Scripts => "SCRIPTS",
        }
    }

    /// Cycle right (`dir = 1`) or left (`dir = -1`), wrapping — so the operator
    /// can reach every tab without knowing how many there are.
    pub fn cycle(self, dir: i32) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0) as i32;
        let n = Tab::ALL.len() as i32;
        Tab::ALL[(i + dir).rem_euclid(n) as usize]
    }
}

/// Render the modal centred over `area`, from the widget's config JSON.
///
/// `config` is the same shape the widget persists (`hidden`, `columns`,
/// `filters`, `highlights`, `alerts`, `script`, `type`), so the modal always
/// shows what would actually be saved — it cannot drift from the widget's real
/// state because it has no copy of its own.
/// Where a tab label sits on screen: `(x0, x1, y, tab)`, absolute columns/rows,
/// so a click can be matched against it.
pub type TabHit = (u16, u16, u16, Tab);

/// Draw the modal and return the on-screen position of each tab, so clicks can
/// be routed to them. Returned rather than stored because the position is a
/// property of the frame just drawn — keeping a copy elsewhere would let it go
/// stale the moment the terminal is resized.
/// The size the floated form wants. `ui::centered` clamps it inside the
/// terminal, so a small screen cannot push it off-screen.
pub const FLOAT_W: u16 = 64;
pub const FLOAT_H: u16 = 18;

/// A pane smaller than this cannot host the editor legibly, so an inline edit
/// floats instead — better to cover the layout than to draw a form nobody can
/// read.
pub const MIN_INLINE_W: u16 = 34;
pub const MIN_INLINE_H: u16 = 10;

/// Where the editor is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Host {
    /// Over the widget's own pane — the default, so configuration sits where
    /// the thing being configured is.
    #[default]
    Inline,
    /// Floating and centred, for when the operator wants room.
    Float,
}

/// The rect the editor should occupy: the pane itself, or a centred float when
/// asked for — or when the pane is too small to host a legible form.
pub fn host_rect(
    host: Host,
    screen: ratatui::layout::Rect,
    pane: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let too_small = pane.width < MIN_INLINE_W || pane.height < MIN_INLINE_H;
    if host == Host::Float || too_small {
        ui::centered(screen, FLOAT_W, FLOAT_H)
    } else {
        pane
    }
}

/// Draw the editor into `rect` and return the on-screen position of each tab,
/// so clicks can be routed to them. Returned rather than stored because the
/// position is a property of the frame just drawn — a kept copy would go stale
/// the moment the terminal is resized.
///
/// ONE editor, two hosts: the caller decides whether `rect` is the widget's own
/// pane or a centred float, and everything below this line is identical either
/// way — so the two placements cannot drift into two different forms.
pub fn render(
    f: &mut Frame,
    theme: &Theme,
    tab: Tab,
    title: &str,
    config: &Value,
    rect: ratatui::layout::Rect,
) -> Vec<TabHit> {
    let inner = ui::modal_frame(f, theme, rect, &format!("{title} · config"));
    if inner.height < 3 {
        return Vec::new(); // too small to say anything useful
    }

    let labels: Vec<&str> = Tab::ALL.iter().map(|t| t.as_str()).collect();
    let active = Tab::ALL.iter().position(|t| *t == tab).unwrap_or(0);
    let mut lines: Vec<Line> = Vec::with_capacity(inner.height as usize);
    lines.push(ui::tabs(theme, &labels, active));
    lines.push(ui::rule(theme, inner.width));
    // The tab strip is the first line of the modal's inner area.
    let hits: Vec<TabHit> = ui::tab_hits(&labels)
        .into_iter()
        .zip(Tab::ALL)
        .map(|((x0, x1), t)| (inner.x + x0, inner.x + x1, inner.y, t))
        .collect();

    // The body: as many rows as fit, leaving one line for the footer.
    let body_h = inner.height.saturating_sub(3) as usize;
    let body = match tab {
        Tab::Data => data_lines(theme, config),
        Tab::Filters => rule_lines(theme, config, "filters", filter_line),
        Tab::Alerts => alert_lines(theme, config),
        Tab::Scripts => script_lines(theme, config),
    };
    for line in body.into_iter().take(body_h) {
        lines.push(line);
    }
    while lines.len() < inner.height.saturating_sub(1) as usize {
        lines.push(Line::from(""));
    }
    lines.push(ui::hints(
        theme,
        &[
            ("s", "save"),
            ("esc", "cancel"),
            ("←/→", "tab"),
            ("E", "float"),
        ],
    ));

    f.render_widget(Paragraph::new(lines), inner);
    hits
}

fn muted(theme: &Theme, s: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(s.into(), theme.title()))
}

/// DATA: where the rows come from, and which columns are shown/hidden.
fn data_lines(theme: &Theme, config: &Value) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let src = config
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("(this widget's own feed)");
    out.push(ui::field(theme, "source", src));
    let hidden: Vec<String> = strings(config, "hidden");
    let order: Vec<String> = strings(config, "columns");
    out.push(Line::from(""));
    out.push(Line::from(vec![
        Span::styled("columns ", theme.title()),
        Span::raw(if order.is_empty() {
            "(all, in the data's own order)".to_string()
        } else {
            order.join(", ")
        }),
    ]));
    out.push(Line::from(vec![
        Span::styled("hidden  ", theme.title()),
        Span::raw(if hidden.is_empty() {
            "(none)".to_string()
        } else {
            hidden.join(", ")
        }),
    ]));
    out
}

/// FILTERS: the row query, one `field op value` per line.
fn rule_lines(
    theme: &Theme,
    config: &Value,
    key: &str,
    fmt: fn(&Theme, &Value) -> Line<'static>,
) -> Vec<Line<'static>> {
    let rules = config.get(key).and_then(Value::as_array);
    let mut out: Vec<Line<'static>> = match rules {
        Some(rs) if !rs.is_empty() => rs.iter().map(|r| fmt(theme, r)).collect(),
        _ => vec![muted(theme, format!("no {key} — every row shows"))],
    };
    // The mock's trailing add row, so adding is where the eye already is.
    out.push(ui::add_row(
        theme,
        &super::ui::TextInput::new(""),
        &format!("add a {}…", key.trim_end_matches('s')),
        false,
    ));
    out
}

/// One filter as the mock's rule row: `field │ op │ value   ×`.
fn filter_line(theme: &Theme, r: &Value) -> Line<'static> {
    ui::rule_row(
        theme,
        &[
            r.get("col").and_then(Value::as_str).unwrap_or("?"),
            r.get("op").and_then(Value::as_str).unwrap_or("?"),
            r.get("value").and_then(Value::as_str).unwrap_or(""),
        ],
        &FILTER_COLS,
        false,
        true,
    )
}

/// Column widths shared by the rule lists, so FILTERS and ALERTS line up.
const FILTER_COLS: [u16; 3] = [14, 4, 16];
const ALERT_COLS: [u16; 4] = [14, 4, 12, 6];

/// ALERTS: the rules and their severity, then *Visual Actions* (the highlight
/// rules) — the mock's two sections, which the grid already stores separately.
fn alert_lines(theme: &Theme, config: &Value) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let alerts = config
        .get("alerts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if alerts.is_empty() {
        out.push(muted(theme, "no alerts"));
    } else {
        for a in &alerts {
            out.push(ui::rule_row(
                theme,
                &[
                    a.get("col").and_then(Value::as_str).unwrap_or("?"),
                    a.get("op").and_then(Value::as_str).unwrap_or("?"),
                    a.get("value").and_then(Value::as_str).unwrap_or(""),
                    a.get("severity").and_then(Value::as_str).unwrap_or("low"),
                ],
                &ALERT_COLS,
                false,
                true,
            ));
        }
    }
    out.push(Line::from(""));
    out.push(Line::from(Span::styled("Visual Actions", theme.title())));
    let highlights = config
        .get("highlights")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if highlights.is_empty() {
        out.push(muted(theme, "no highlight rules"));
    } else {
        for h in &highlights {
            out.push(ui::rule_row(
                theme,
                &[
                    h.get("col").and_then(Value::as_str).unwrap_or("?"),
                    h.get("op").and_then(Value::as_str).unwrap_or("?"),
                    h.get("value").and_then(Value::as_str).unwrap_or(""),
                    h.get("tone").and_then(Value::as_str).unwrap_or("text"),
                ],
                &ALERT_COLS,
                false,
                true,
            ));
        }
    }
    out
}

/// SCRIPTS: which listener is attached (its hooks run on this grid's events).
fn script_lines(theme: &Theme, config: &Value) -> Vec<Line<'static>> {
    match config.get("script").and_then(Value::as_str) {
        Some(name) if !name.is_empty() => vec![
            Line::from(vec![
                Span::styled("attached  ", theme.title()),
                Span::raw(name.to_string()),
            ]),
            Line::from(""),
            muted(
                theme,
                "hooks: on_cursor · on_key · on_submit · on_alert · on_config",
            ),
            muted(
                theme,
                "a listener may notify, reshape this view, or request a",
            ),
            muted(theme, "gated write — never place an order or arm money."),
        ],
        _ => vec![
            muted(theme, "no script attached"),
            Line::from(""),
            muted(
                theme,
                "attach one by name in the widget's config; it must be",
            ),
            muted(theme, "trusted first with `:widgets trust <name>`."),
        ],
    }
}

fn strings(config: &Value, key: &str) -> Vec<String> {
    config
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tabs_cycle_both_ways_and_wrap() {
        assert_eq!(Tab::Data.cycle(1), Tab::Filters);
        assert_eq!(Tab::Scripts.cycle(1), Tab::Data, "wraps forward");
        assert_eq!(Tab::Data.cycle(-1), Tab::Scripts, "wraps back");
        // Every tab is reachable by cycling.
        let mut seen = vec![Tab::Data];
        let mut t = Tab::Data;
        for _ in 0..3 {
            t = t.cycle(1);
            seen.push(t);
        }
        assert_eq!(seen, Tab::ALL.to_vec());
    }

    fn draw(tab: Tab, config: &Value) -> String {
        let backend = ratatui::backend::TestBackend::new(70, 22);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::dark();
        term.draw(|f| {
            let r = ui::centered(f.area(), FLOAT_W, FLOAT_H);
            render(f, &theme, tab, "position", config, r);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn sample() -> Value {
        json!({
            "type": "position",
            "hidden": ["qty"],
            "columns": [],
            "filters": [{"col":"side","op":"eq","value":"long"}],
            "highlights": [{"col":"state","op":"eq","value":"STOP","tone":"danger","target":"row"}],
            "alerts": [{"col":"state","op":"eq","value":"STOP","severity":"high","message":"halt"}],
            "script": "viewshape",
        })
    }

    /// Every tab shows its own content, and the chrome (title, tab strip, the
    /// two exits) is always present — the operator can always tell where they
    /// are and how to get out.
    #[test]
    fn each_tab_renders_its_own_content_with_the_chrome() {
        let cfg = sample();

        let data = draw(Tab::Data, &cfg);
        assert!(data.contains("position · config"), "titled: {data}");
        for t in ["DATA", "FILTERS", "ALERTS", "SCRIPTS"] {
            assert!(data.contains(t), "tab strip shows {t}");
        }
        assert!(
            data.contains("save") && data.contains("cancel"),
            "both exits"
        );
        assert!(data.contains("qty"), "DATA lists the hidden column");

        let filters = draw(Tab::Filters, &cfg);
        assert!(
            filters.contains("side") && filters.contains("long"),
            "the query"
        );

        let alerts = draw(Tab::Alerts, &cfg);
        assert!(alerts.contains("high"), "alert severity");
        assert!(alerts.contains("Visual Actions"), "the highlight section");
        assert!(alerts.contains("danger"), "a highlight rule");

        let scripts = draw(Tab::Scripts, &cfg);
        assert!(scripts.contains("viewshape"), "the attached listener");
    }

    /// An empty config must read as "nothing configured", not as a blank pane
    /// the operator has to interpret.
    #[test]
    fn an_empty_config_says_so_on_every_tab() {
        let cfg = json!({});
        assert!(draw(Tab::Filters, &cfg).contains("no filters"));
        assert!(draw(Tab::Alerts, &cfg).contains("no alerts"));
        assert!(draw(Tab::Scripts, &cfg).contains("no script attached"));
    }

    /// It must not panic or overflow on a terminal too small for it.
    #[test]
    fn a_tiny_terminal_is_survivable() {
        let backend = ratatui::backend::TestBackend::new(12, 4);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::dark();
        term.draw(|f| {
            let r = ui::centered(f.area(), FLOAT_W, FLOAT_H);
            render(f, &theme, Tab::Data, "x", &sample(), r);
        })
        .unwrap();
    }
}
