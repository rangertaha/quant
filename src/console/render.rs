//! Rendering the Tile tree — a pure function of the tree (tiling.md §5).
//!
//! Walk the tree each frame: `Rows`/`Cols` divide the Rect by ppt weights;
//! `Tabbed`/`Stacked` draw a one-line strip and give the body to the focused
//! child; leaves draw a bordered box (accent border when focused). A Rect
//! below a widget's minimum shows a "too small" cell instead of corrupting
//! content. Widget *content* is a later stage — a leaf renders its kind as a
//! placeholder for now. No mutation, no I/O.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::theme::{Severity, Theme};
use super::tile::{SplitLayout, Tile, PPT};
use super::widget::{self, Align, Cell, DataMode, Row, Snapshot, Store, Tone};

/// Below this the content can't render usefully — show a marker instead.
const MIN_W: u16 = 8;
const MIN_H: u16 = 3;

/// A rendered leaf's click target: its outer box (focus) and inner content area
/// (widget clicks), plus the leaf id. Collected each frame for mouse hit-tests.
#[derive(Clone, Copy)]
pub(crate) struct LeafHit {
    pub outer: Rect,
    pub inner: Rect,
    pub id: u64,
}

/// The render walk's shared inputs — theme + data (read) and the widget store +
/// click-hitbox sink (written) — bundled so the recursive fns stay small.
pub(crate) struct Ctx<'a> {
    theme: &'a Theme,
    snap: &'a Snapshot,
    store: &'a mut Store,
    hits: &'a mut Vec<LeafHit>,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(
        theme: &'a Theme,
        snap: &'a Snapshot,
        store: &'a mut Store,
        hits: &'a mut Vec<LeafHit>,
    ) -> Ctx<'a> {
        Ctx {
            theme,
            snap,
            store,
            hits,
        }
    }
}

/// Render `tile` into `area`. `on_focus` = this node is on the root→leaf focus
/// path (so a leaf with `on_focus` is THE focused leaf).
pub fn render_tree(f: &mut Frame, area: Rect, tile: &Tile, on_focus: bool, cx: &mut Ctx) {
    if area.width < MIN_W || area.height < MIN_H {
        f.render_widget(Paragraph::new("▢").style(cx.theme.muted()), area);
        return;
    }
    match tile {
        Tile::Leaf { .. } => render_leaf(f, area, tile, on_focus, cx),
        Tile::Split {
            layout,
            children,
            weights,
            focused,
            ..
        } => {
            if children.is_empty() {
                render_splash(f, area, cx.theme);
                return;
            }
            match layout {
                SplitLayout::Rows | SplitLayout::Cols => {
                    let axis = Axis {
                        layout: *layout,
                        children,
                        weights,
                        focused: *focused,
                        on_focus,
                    };
                    render_axis(f, area, &axis, cx);
                }
                SplitLayout::Tabbed | SplitLayout::Stacked => {
                    let t = Tabbed {
                        children,
                        focused: *focused,
                        on_focus,
                    };
                    render_tabbed(f, area, &t, cx);
                }
            }
        }
    }
}

fn render_leaf(f: &mut Frame, area: Rect, tile: &Tile, on_focus: bool, cx: &mut Ctx) {
    let Tile::Leaf { id, name, widget } = tile else {
        return;
    };
    let (theme, snap) = (cx.theme, cx.snap);
    // Ensure a held instance (carries cursor/mode state); build one for a leaf
    // the store hasn't synced yet.
    if !cx.store.contains_key(id) {
        if let Some(w) = widget::build(&widget.kind, &widget.config) {
            cx.store.insert(*id, w);
        }
    }
    // The border label: an explicit leaf name wins; otherwise the widget's
    // subject — the entity type for `table`/`records`, else the kind.
    let label = match name {
        Some(n) => n.clone(),
        None => match widget.kind.as_str() {
            "table" | "records" => widget
                .config
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or(&widget.kind)
                .to_string(),
            other => other.to_string(),
        },
    };
    // The trading mode of the widget's data drives its border tint: LIVE reads
    // red (money at risk), TESTING amber, paper/other plain.
    let dmode = cx
        .store
        .get(id)
        .map(|w| w.data_mode(snap))
        .unwrap_or(DataMode::Other);
    let dtag = match dmode {
        DataMode::Live => " · LIVE",
        DataMode::Testing => " · TEST",
        _ => "",
    };
    // Title carries the data mode tag + the widget's interaction mode.
    let mode = cx
        .store
        .get(id)
        .and_then(|w| w.mode())
        .map(str::to_uppercase);
    let title = match &mode {
        Some(m) => format!(" {label}{dtag} · {m} "),
        None => format!(" {label}{dtag} "),
    };
    let (border_style, title_style) = match dmode {
        DataMode::Live => {
            let mut s = Style::default().fg(theme.danger);
            if on_focus {
                s = s.add_modifier(Modifier::BOLD);
            }
            (s, s)
        }
        DataMode::Testing => {
            let s = Style::default().fg(theme.warn);
            (
                s,
                if on_focus {
                    theme.focus()
                } else {
                    theme.title()
                },
            )
        }
        _ => (
            theme.border(on_focus),
            if on_focus {
                theme.focus()
            } else {
                theme.title()
            },
        ),
    };
    let block = Block::default()
        .title(title)
        .title_style(title_style)
        .borders(Borders::ALL)
        .border_style(border_style);
    let inner = block.inner(area);
    cx.hits.push(LeafHit {
        outer: area,
        inner,
        id: *id,
    });
    f.render_widget(block, area);
    // Hand the widget its content area (so a scroller can window), then view.
    if let Some(w) = cx.store.get_mut(id) {
        w.on_area(inner.width, inner.height);
    }
    match cx.store.get(id) {
        Some(w) => {
            let m = w.meta();
            if inner.width < m.min_w || inner.height < m.min_h {
                f.render_widget(Paragraph::new("▢").style(theme.muted()), inner);
            } else {
                render_rows(f, inner, &w.view(snap), theme);
            }
        }
        None => f.render_widget(
            Paragraph::new(Line::styled(
                format!("unknown widget: {}", widget.kind),
                theme.status(Severity::Warn),
            )),
            inner,
        ),
    }
}

/// Map a semantic cell tone to a concrete style.
fn tone_style(theme: &Theme, tone: Tone) -> Style {
    match tone {
        Tone::Text => Style::default(),
        Tone::Muted => theme.muted(),
        Tone::Ok => theme.status(Severity::Ok),
        Tone::Warn => theme.status(Severity::Warn),
        Tone::Danger => theme.status(Severity::Error),
        Tone::Focus => theme.cursor(),
        Tone::Selected => theme.selected(),
    }
}

/// A row whose cells all share one non-`Text` tone renders as a continuous bar
/// (gutters and trailing padding toned too) — used for the cursor/selected row.
fn bar_tone(cells: &[Cell]) -> Option<Tone> {
    let first = cells.first()?.tone;
    if first != Tone::Text && cells.iter().all(|c| c.tone == first) {
        Some(first)
    } else {
        None
    }
}

/// Content-fit table of widget rows: columns exactly as wide as their widest
/// cell, single-space gutters; only the visible rows are built (viewport
/// windowing — the perf requirement).
fn render_rows(f: &mut Frame, area: Rect, rows: &[Row], theme: &Theme) {
    if rows.is_empty() {
        f.render_widget(Paragraph::new(Line::styled("no data", theme.muted())), area);
        return;
    }
    let ncols = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..ncols)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.cells.get(c))
                .map(|cell| cell.text.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut lines = Vec::new();
    for row in rows.iter().take(area.height as usize) {
        // A uniformly-toned row (cursor/selected) paints as one continuous bar.
        let bar = bar_tone(&row.cells);
        let gutter = bar.map(|t| tone_style(theme, t)).unwrap_or_default();
        let mut spans = Vec::new();
        let mut used = 0usize;
        for (c, cell) in row.cells.iter().enumerate() {
            if c > 0 {
                spans.push(Span::styled(" ", gutter));
                used += 1;
            }
            let w = widths[c];
            let text = if cell.align == Align::Right {
                format!("{:>w$}", cell.text)
            } else {
                format!("{:<w$}", cell.text)
            };
            used += text.chars().count();
            spans.push(Span::styled(text, tone_style(theme, cell.tone)));
        }
        // Extend the bar to the full width so it reads as one row.
        if let Some(t) = bar {
            let pad = (area.width as usize).saturating_sub(used);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), tone_style(theme, t)));
            }
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), area);
}

/// A Rows/Cols split's render inputs.
struct Axis<'a> {
    layout: SplitLayout,
    children: &'a [Tile],
    weights: &'a [u16],
    focused: usize,
    on_focus: bool,
}

fn render_axis(f: &mut Frame, area: Rect, axis: &Axis, cx: &mut Ctx) {
    let constraints: Vec<Constraint> = axis
        .weights
        .iter()
        .map(|&w| Constraint::Ratio(u32::from(w), u32::from(PPT)))
        .collect();
    let rects = if axis.layout == SplitLayout::Cols {
        Layout::horizontal(constraints).split(area)
    } else {
        Layout::vertical(constraints).split(area)
    };
    for (i, (rect, child)) in rects.iter().zip(axis.children).enumerate() {
        render_tree(f, *rect, child, axis.on_focus && i == axis.focused, cx);
    }
}

struct Tabbed<'a> {
    children: &'a [Tile],
    focused: usize,
    on_focus: bool,
}

fn render_tabbed(f: &mut Frame, area: Rect, t: &Tabbed, cx: &mut Ctx) {
    let (children, focused, on_focus) = (t.children, t.focused, t.on_focus);
    let [strip, body] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);

    let mut spans: Vec<Span> = Vec::new();
    for (i, child) in children.iter().enumerate() {
        let active = i == focused;
        spans.push(Span::styled(
            format!(" {} ", tab_label(child, i)),
            if active {
                cx.theme.focus()
            } else {
                cx.theme.muted()
            },
        ));
        spans.push(Span::raw(" "));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), strip);

    if let Some(child) = children.get(focused) {
        render_tree(f, body, child, on_focus, cx);
    }
}

fn render_splash(f: &mut Frame, area: Rect, theme: &Theme) {
    let lines = vec![
        Line::raw(""),
        Line::styled("  Ctrl-w n  add widget", theme.muted()),
        Line::styled("  :         command / search", theme.muted()),
        Line::styled("  F1        help", theme.muted()),
        Line::styled("  Ctrl-w Q  quit   (or :q)", theme.muted()),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

pub(crate) fn tab_label(t: &Tile, idx: usize) -> String {
    // Tab names render UPPERCASE (matching the grid's uppercase headers). The
    // width measurement (tiling::render_leaf hit-testing) uses this same value,
    // so the hitboxes stay aligned; `:tab <name>` still matches the raw name.
    let base = match t {
        Tile::Split { name: Some(n), .. } | Tile::Leaf { name: Some(n), .. } => n.clone(),
        Tile::Leaf { widget, .. } => widget.kind.clone(),
        Tile::Split { .. } => format!("tab {}", idx + 1),
    };
    base.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::tile::SplitLayout;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn draw(tile: &Tile, w: u16, h: u16) -> String {
        let theme = Theme::dark();
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let snap = Snapshot::default();
        let mut store = Store::new();
        let mut hits = Vec::new();
        let mut cx = Ctx::new(&theme, &snap, &mut store, &mut hits);
        term.draw(|f| render_tree(f, f.area(), tile, true, &mut cx))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn blank_root_shows_the_splash() {
        let frame = draw(&Tile::root(), 60, 12);
        assert!(frame.contains("add widget"), "{frame}");
        assert!(frame.contains("help"), "{frame}");
    }

    #[test]
    fn tabbed_draws_tab_strip_and_focused_body() {
        let mut t = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(
                    SplitLayout::Cols,
                    vec![Tile::leaf("bots"), Tile::leaf("runs")],
                )
                .named("monitor"),
                Tile::leaf("alerts").named("risk"),
            ],
        );
        // focus the first tab (monitor), first pane (bots)
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 0;
        }
        let frame = draw(&t, 100, 20);
        assert!(
            frame.contains("MONITOR") && frame.contains("RISK"),
            "tab strip (uppercase): {frame}"
        );
        assert!(
            frame.contains("bots") && frame.contains("runs"),
            "both panes: {frame}"
        );
        assert!(
            !frame.contains("alerts"),
            "inactive tab body not drawn: {frame}"
        );
    }

    #[test]
    fn split_divides_space_and_marks_focus() {
        let mut t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("bots"), Tile::leaf("runs")],
        );
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1; // focus runs
        }
        let frame = draw(&t, 100, 12);
        // both leaves rendered as bordered boxes with their kind
        assert!(frame.contains("bots") && frame.contains("runs"), "{frame}");
        assert!(
            frame.contains('┌') || frame.contains('│'),
            "borders drawn: {frame}"
        );
    }

    #[test]
    fn too_small_shows_marker() {
        let frame = draw(&Tile::leaf("bots"), 4, 2);
        assert!(frame.contains('▢'), "{frame}");
    }
}
