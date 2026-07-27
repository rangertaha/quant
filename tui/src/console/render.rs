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
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use super::theme::{Severity, Theme};
use super::tile::{SplitLayout, Tile, PPT};
use super::widget::{self, Align, Cell, DataMode, Row, Snapshot, Store, Tone};

/// Below this the content can't render usefully — show a marker instead.
const MIN_W: u16 = 8;
const MIN_H: u16 = 3;

/// What a rename in progress is renaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameTarget {
    /// A root tab, by its index in the root split.
    Tab(usize),
    /// A pane, by leaf id.
    Pane(u64),
}

/// A rename in progress: which node, and the text typed so far.
///
/// Passed into the render walk so the name is edited **where it is drawn** — on
/// the tab strip, or on the pane's own border — rather than on a prompt line
/// somewhere else. The operator is renaming a thing they are looking at, so the
/// edit belongs on the thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rename {
    pub target: RenameTarget,
    pub buf: String,
}

impl Rename {
    /// The label to draw while editing: the buffer with a block cursor after it,
    /// the same cursor the `:` line uses, so an edit reads as an edit wherever
    /// it appears.
    fn label(&self) -> String {
        format!("{}█", self.buf)
    }

    /// The in-progress label for `target`, if that is what is being renamed.
    fn label_for(this: Option<&Rename>, target: RenameTarget) -> Option<String> {
        this.filter(|r| r.target == target).map(Rename::label)
    }
}

/// The label a leaf draws on its border: an explicit name wins; otherwise the
/// widget's subject — the entity type for `table`/`records`, else the kind.
///
/// One definition, because renaming has to match what the operator SEES. A
/// second copy of this rule anywhere else would let a pane be listed under one
/// name and drawn under another.
pub(crate) fn leaf_label(name: Option<&str>, widget: &super::tile::WidgetSpec) -> String {
    match name {
        Some(n) => n.to_string(),
        None => match widget.kind.as_str() {
            "table" | "records" => widget
                .config
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or(&widget.kind)
                .to_string(),
            other => other.to_string(),
        },
    }
}

/// The mode a widget's config declares, if it declares one.
fn declared_mode(widget: &super::tile::WidgetSpec) -> Option<DataMode> {
    match widget.config.get("mode").and_then(|v| v.as_str())? {
        // TRAIN and TEST are both "no broker" as far as the frame is concerned;
        // the DETAIL tab keeps them apart, the border does not need to.
        "TRAIN" | "TEST" => Some(DataMode::Testing),
        "PAPER" => Some(DataMode::Paper),
        "LIVE" => Some(DataMode::Live),
        _ => None,
    }
}

/// How alarming a mode is. The ONE ordering, so "louder, never calmer" means the
/// same thing everywhere it is asked.
fn danger(m: DataMode) -> u8 {
    match m {
        DataMode::Other => 0,
        DataMode::Testing => 1,
        DataMode::Paper => 2,
        DataMode::Live => 3,
    }
}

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
    /// A rename in progress, drawn in place of the name it is replacing.
    rename: Option<&'a Rename>,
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
            rename: None,
        }
    }

    /// Draw a rename in progress on the node it names. A builder rather than a
    /// fifth argument: every existing caller renames nothing.
    pub(crate) fn renaming(mut self, r: Option<&'a Rename>) -> Ctx<'a> {
        self.rename = r;
        self
    }
}

/// Render `tile` into `area`. `on_focus` = this node is on the root→leaf focus
/// path (so a leaf with `on_focus` is THE focused leaf).
pub(crate) fn render_tree(f: &mut Frame, area: Rect, tile: &Tile, on_focus: bool, cx: &mut Ctx) {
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
    let Tile::Leaf { id, widget, .. } = tile else {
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
    let renaming = Rename::label_for(cx.rename, RenameTarget::Pane(*id));
    // The trading mode of the widget's data drives its border tint: LIVE reads
    // red (money at risk), TESTING amber, paper/other plain.
    let dmode = cx
        .store
        .get(id)
        .map(|w| w.data_mode(snap))
        .unwrap_or(DataMode::Other);
    // A widget may DECLARE its mode on the config's DETAIL tab. It can only ever
    // make the frame louder, never calmer: the border is the signal that real
    // money is at risk, and a label typed into a config must not be able to
    // paint over what the broker state actually says.
    let dmode = match declared_mode(widget) {
        Some(d) if danger(d) > danger(dmode) => d,
        _ => dmode,
    };
    let dtag = match dmode {
        DataMode::Live => "LIVE",
        DataMode::Testing => "TEST",
        _ => "",
    };

    // Neither the pane's NAME nor its interaction mode is drawn on the border. It is already on the tab
    // strip and in the config editor, and repeating it here spent a line of
    // frame on something the operator picked and is looking straight at — while
    // pushing the parts that are NOT redundant (the data-mode tag, the
    // interaction mode) further from the eye.
    //
    // Two things still put text there, and both are exceptions on purpose:
    // a rename in progress, because the operator is editing a name and has to
    // see what they are typing where they are typing it; and the LIVE/TEST tag,
    // which is the money-at-risk signal and never optional.
    // Built from parts and joined, rather than formatted with a separator baked
    // into each piece: with the name gone, a `" · LIVE"` written that way leaves
    // the border reading `┌ · LIVE`, a separator with nothing on its left.
    //
    // The interaction mode is not here either. It changes on a keystroke, and a
    // border that redraws its own title as you move is noise around the content
    // you are actually reading; the status bar carries the mode, in one fixed
    // place that does not move.
    let parts: Vec<&str> = [renaming.as_deref().unwrap_or(""), dtag]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect();
    let title = if parts.is_empty() {
        String::new()
    } else {
        format!(" {} ", parts.join(" · "))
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
    // The frame's edges and its line weight are the operator's (theme.json).
    // `Block::inner` accounts for `Borders::NONE`, so a borderless theme gives
    // the widget the cells the frame would have taken rather than leaving a gap.
    let block = Block::default()
        .title(title)
        .title_style(title_style)
        .borders(theme.borders)
        .border_type(theme.border_type)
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
                .map(|cell| super::text::cols(&cell.text))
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
            // Padded by COLUMNS. `{:>w$}` pads by characters, so a wide cell
            // was given its own width back and then drew past it — every
            // column to the right of a CJK one shifted.
            let text = super::text::pad(&cell.text, w, cell.align == Align::Right);
            used += super::text::cols(&text);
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
        // A rename in progress replaces this tab's name, in place. The strip is
        // where a tab's name lives, so it is where it is edited.
        let editing = Rename::label_for(cx.rename, RenameTarget::Tab(i));
        spans.push(Span::styled(
            format!(
                " {} ",
                editing.clone().unwrap_or_else(|| tab_label(child, i))
            ),
            match (editing.is_some(), active) {
                (true, _) => cx.theme.cursor(),
                (false, true) => cx.theme.focus(),
                (false, false) => cx.theme.muted(),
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

/// A tab's name as it is STORED and matched: the node's own name, or what it
/// derives from.
///
/// Separate from [`tab_label`] because the strip shouts and the file does not.
/// `:rename` seeds from this; seeding from the label instead retyped a tab
/// called `monitor` as `MONITOR` and quietly persisted the new case.
pub(crate) fn tab_name(t: &Tile, idx: usize) -> String {
    match t {
        Tile::Split { name: Some(n), .. } | Tile::Leaf { name: Some(n), .. } => n.clone(),
        Tile::Leaf { widget, .. } => widget.kind.clone(),
        Tile::Split { .. } => format!("tab {}", idx + 1),
    }
}

/// A tab's label as DRAWN: uppercase, matching the grid's uppercase headers.
/// The width measurement (tiling::render_leaf hit-testing) uses this same value,
/// so the hitboxes stay aligned; `:tab <name>` still matches the raw name.
pub(crate) fn tab_label(t: &Tile, idx: usize) -> String {
    tab_name(t, idx).to_uppercase()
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

    /// A wide cell occupies the columns it draws, so the cell beside it lands
    /// where the header says it does.
    ///
    /// Widths were counted in CHARACTERS and padded with `{:>w$}`, which counts
    /// the same way — so the error did not cancel: `比特币` was measured as 3,
    /// given 3 columns, and drew 6, pushing everything to its right along.
    #[test]
    fn a_wide_cell_does_not_shift_the_column_beside_it() {
        let rows = vec![
            Row {
                key: "a".into(),
                cells: vec![Cell::text("比特币"), Cell::text("X")],
            },
            Row {
                key: "b".into(),
                cells: vec![Cell::text("abc"), Cell::text("Y")],
            },
        ];
        let theme = Theme::dark();
        let mut term = Terminal::new(TestBackend::new(20, 2)).unwrap();
        term.draw(|f| render_rows(f, f.area(), &rows, &theme))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let column_of = |y: u16, want: &str| {
            (0..buf.area.width)
                .find(|&x| buf[(x, y)].symbol() == want)
                .unwrap_or_else(|| panic!("{want} is on the frame"))
        };
        assert_eq!(
            column_of(0, "X"),
            column_of(1, "Y"),
            "the second column starts at the same place in both rows"
        );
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
        // Panes are identified by the CONTENT they draw, not by a name on the
        // border — the border no longer carries one.
        assert!(
            frame.contains("INSTRUMENT") && frame.contains("RETURN"),
            "both panes drew their own content: {frame}"
        );
        assert!(
            !frame.contains("bots"),
            "the pane's name is not repeated on its border: {frame}"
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
        // Both leaves rendered as bordered boxes. Identified by their own
        // headers: the border carries no name.
        assert!(
            frame.contains("INSTRUMENT") && frame.contains("RETURN"),
            "{frame}"
        );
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

    /// A widget's DECLARED mode may make the frame louder, never calmer. The
    /// border is the signal that real money is at risk; a word typed into a
    /// config must not be able to paint over what the broker state says.
    #[test]
    fn a_declared_mode_can_only_raise_the_alarm() {
        // Louder: a widget marked LIVE over data the system calls testing.
        assert!(danger(DataMode::Live) > danger(DataMode::Paper));
        assert!(danger(DataMode::Paper) > danger(DataMode::Testing));
        assert!(danger(DataMode::Testing) > danger(DataMode::Other));

        let mut spec = crate::console::tile::WidgetSpec::new("bots");
        for (word, want) in [
            ("TRAIN", DataMode::Testing),
            ("TEST", DataMode::Testing),
            ("PAPER", DataMode::Paper),
            ("LIVE", DataMode::Live),
        ] {
            spec.config
                .insert("mode".into(), serde_json::Value::String(word.into()));
            assert_eq!(declared_mode(&spec), Some(want), "{word}");
        }
        // A word that is not a mode declares nothing rather than guessing.
        spec.config
            .insert("mode".into(), serde_json::Value::String("SAFE".into()));
        assert_eq!(declared_mode(&spec), None);
    }
}
