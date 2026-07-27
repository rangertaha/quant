//! The bottom chrome: the status bar, the `:` command line and its completion
//! popup, and the which-key drawer.
//!
//! These are one module because they are one region of the screen and they
//! stack in a fixed order:
//!
//! ```text
//!   … the tiled body …
//!   ┌ drawer ─────────────────────────┐   when a key sequence is open
//!   │ q → quit      c → +3 keys       │
//!   │      Esc close   ⌫ back         │
//!   ├ popup ────────┐                 │   when the : line has offers
//!   │ ▸ widgets     │                 │
//!   ├───────────────┴─────────────────┤
//!   │ N  monitor   saved      ◇ bots 14:03 │   the status bar, always
//!   │ :wid█                                │   the : line, when open
//!   └─────────────────────────────────────┘
//! ```
//!
//! The status bar is ALWAYS drawn now. It used to be the same single line as
//! the command line and the which-key hint, which meant the mode, the focused
//! widget and the clock vanished the moment you typed `:` — the states in which
//! you most want to know what is focused and whether the last thing you did
//! worked.
//!
//! Everything here is a pure function of state plus a `Frame`. The layout
//! arithmetic that decides how tall a drawer is or how wide a popup needs to be
//! is separated out and unit-tested, because getting it wrong is a panic
//! (ratatui rejects a `Rect` outside the frame), not a cosmetic bug.

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;

use super::complete::{Completion, MAX_ROWS};
use super::theme::{Severity, Theme};
use super::trie::WhichKey;

// --- the status bar ---------------------------------------------------------

/// Everything the status bar shows, gathered by the caller so this stays pure.
pub struct Status<'a> {
    /// Key mode — `normal`, `resize`, … Rendered as its initial in a block.
    pub mode: &'a str,
    /// Where you are: the focused tab and pane.
    pub context: String,
    /// The last thing the console said, and how loudly.
    pub message: &'a str,
    pub severity: Severity,
    /// The focused widget's kind, shown on the right like a file type.
    pub widget: String,
    /// Wall clock, `HH:MM`.
    pub clock: String,
}

/// One letter for the mode block. `normal` is `N`, `resize` is `R` — the
/// vim/lualine convention, and short enough to keep the block narrow.
fn mode_initial(mode: &str) -> String {
    mode.chars()
        .next()
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// The mode block's colour. Normal is the accent; anything else is amber,
/// because a non-normal mode means keys do something other than what the
/// operator's fingers expect — that IS a caution, so the palette's meaning rule
/// is respected rather than bent.
fn mode_style(theme: &Theme, mode: &str) -> Style {
    let bg = if mode == "normal" {
        theme.accent
    } else {
        theme.warn
    };
    Style::default()
        .bg(bg)
        .fg(theme.bg)
        .add_modifier(Modifier::BOLD)
}

/// Draw the status bar across `area` (one line).
///
/// Left to right: the mode block, the context, then the message; the widget kind
/// and the clock are pushed to the right edge. When the line is too narrow for
/// all of it the MESSAGE is what gets truncated — the mode and the clock are
/// fixed-width and the message is the only part that can be long.
pub fn render_status(f: &mut Frame, area: Rect, theme: &Theme, s: &Status) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    f.render_widget(
        Paragraph::new("").style(Style::default().bg(theme.panel)),
        area,
    );

    let mode = format!(" {} ", mode_initial(s.mode));
    let right = if s.widget.is_empty() {
        format!(" {} ", s.clock)
    } else {
        format!(" ◇ {}  {} ", s.widget, s.clock)
    };
    let right_w = right.chars().count() as u16;

    let mut left = vec![
        Span::styled(mode.clone(), mode_style(theme, s.mode)),
        Span::styled(format!(" {} ", s.context), theme.muted()),
    ];
    // Routine info stays quiet: a status bar that shouts "saved" in green for
    // every keystroke trains the operator to stop reading it, and then the one
    // that says "rejected" goes unread too.
    if !s.message.is_empty() {
        let used = mode.chars().count() + s.context.chars().count() + 2;
        let room = (area.width as usize).saturating_sub(used + right_w as usize + 1);
        left.push(Span::styled(
            truncate(s.message, room),
            Style::default()
                .fg(match s.severity {
                    Severity::Info => theme.muted,
                    Severity::Ok => theme.ok,
                    Severity::Warn => theme.warn,
                    Severity::Error => theme.danger,
                })
                .bg(theme.panel),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(left)), area);

    // The right group, drawn last so it wins the cells it needs.
    if area.width > right_w {
        let x = area.x + area.width - right_w;
        let rect = Rect::new(x, area.y, right_w, 1);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    right[..right.len() - s.clock.len() - 2].to_string(),
                    theme.muted(),
                ),
                Span::styled(
                    format!(" {} ", s.clock),
                    Style::default()
                        .bg(theme.accent)
                        .fg(theme.bg)
                        .add_modifier(Modifier::BOLD),
                ),
            ])),
            rect,
        );
    }
}

/// Cut to `max` display columns, marking the cut with `…` so a truncated
/// message never reads as a complete one.
///
/// Measured in COLUMNS by [`text::truncate`](super::text::truncate). It counted
/// characters, so a wide (CJK/emoji) message cut to `max` still drew up to
/// twice that and pushed the clock off the status bar — the regression this
/// function exists to prevent.
fn truncate(s: &str, max: usize) -> String {
    super::text::truncate(s, max)
}

// --- the `:` command line ---------------------------------------------------

/// Draw the command line: `:` then what has been typed, then a block cursor.
///
/// The cursor is drawn rather than placed with `Frame::set_cursor_position`
/// because the console runs with the terminal cursor hidden; a reversed cell is
/// the same signal and it survives a redraw that does not move the real cursor.
pub fn render_cmdline(f: &mut Frame, area: Rect, theme: &Theme, input: &str) {
    if area.height == 0 {
        return;
    }
    let accent = Style::default().fg(theme.accent).bg(theme.bg);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!(":{input}"), accent),
            Span::styled(
                " ",
                Style::default()
                    .bg(theme.accent)
                    .fg(theme.bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(Style::default().bg(theme.bg)),
        area,
    );
}

/// Where the completion popup goes: bottom-left, sitting ON the body directly
/// above `anchor` (the command line), sized to its contents.
///
/// Returns `None` when there is no room — a popup taller than the screen is a
/// panic in ratatui, and one column wide is not worth drawing.
pub fn popup_area(anchor: Rect, screen: Rect, c: &Completion) -> Option<Rect> {
    let rows = c.items.len().min(MAX_ROWS).min(anchor.y as usize) as u16;
    if rows == 0 {
        return None;
    }
    let widest = c
        .items
        .iter()
        .map(|i| i.text.chars().count())
        .max()
        .unwrap_or(0);
    // glyph + space + text + a padding column each side, plus the scrollbar.
    let want = widest as u16 + 6;
    let width = want.clamp(12, screen.width.max(12) / 2).min(screen.width);
    let y = anchor.y.checked_sub(rows)?;
    Some(Rect::new(anchor.x, y, width, rows))
}

/// Draw the completion popup: one row per offer, the characters the query
/// matched picked out bright against the rest.
///
/// That highlight is the point. A list of things that do not obviously contain
/// what you typed looks broken; the same list with the matched letters lit up
/// explains itself.
pub fn render_completion(f: &mut Frame, area: Rect, theme: &Theme, c: &Completion) {
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new("").style(Style::default().bg(theme.panel)),
        area,
    );
    let rows = area.height as usize;
    let scrollbar = c.items.len() > rows;
    let text_w = area.width.saturating_sub(if scrollbar { 4 } else { 3 }) as usize;

    for (row, idx) in (c.top..c.items.len()).take(rows).enumerate() {
        let item = &c.items[idx];
        let selected = idx == c.sel;
        let bg = if selected { theme.border } else { theme.panel };
        let base = Style::default().bg(bg);
        let mut spans = vec![
            Span::styled(" ", base),
            Span::styled(item.kind.glyph().to_string(), base.fg(theme.accent)),
            Span::styled(" ", base),
        ];
        // Matched characters bright, the rest muted — and bold when selected so
        // the row still reads as chosen on a terminal with a weak background.
        for (i, ch) in item.text.chars().take(text_w).enumerate() {
            let hit = item.matched.contains(&i);
            let mut st = base.fg(if hit { theme.text } else { theme.muted });
            if hit {
                st = st.add_modifier(Modifier::BOLD);
            }
            spans.push(Span::styled(ch.to_string(), st));
        }
        let used: usize = 3 + item.text.chars().count().min(text_w);
        let pad = (area.width as usize).saturating_sub(used + usize::from(scrollbar));
        spans.push(Span::styled(" ".repeat(pad), base));
        if scrollbar {
            // A one-column track with the thumb over the visible slice.
            let thumb = thumb_rows(c.items.len(), rows, c.top);
            let on = thumb.contains(&row);
            spans.push(Span::styled(
                if on { "▐" } else { " " }.to_string(),
                base.fg(theme.accent),
            ));
        }
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(area.x, area.y + row as u16, area.width, 1),
        );
    }
}

/// The scrollbar thumb's row range for a window of `rows` starting at `top`.
fn thumb_rows(total: usize, rows: usize, top: usize) -> std::ops::Range<usize> {
    if total <= rows || rows == 0 {
        return 0..rows;
    }
    let size = (rows * rows).div_ceil(total).max(1);
    let span = rows.saturating_sub(size);
    let start = if total > rows {
        (top * span).div_ceil(total - rows)
    } else {
        0
    };
    let start = start.min(span);
    start..(start + size).min(rows)
}

// --- the which-key drawer ---------------------------------------------------

/// Columns are laid out to fill the width, then entries are dealt down each
/// column in turn — reading order for a keymap is alphabetical DOWN a column,
/// the way `which-key` does it.
pub struct DrawerLayout {
    pub cols: usize,
    pub rows: usize,
    pub col_w: usize,
}

/// Gutter between drawer columns.
const GUTTER: usize = 3;

/// The bottom drawer as a **surface**, not as one feature's overlay.
///
/// The drawer is the console's shared bottom edge: a panel that grows upward
/// off the status bar, capped at a share of the screen, never covering the bar
/// or the danger banner above it. Which-key was the first thing to use it and
/// for a while the only thing, which is how its geometry ended up written into
/// its renderer.
///
/// It is a surface because more than one thing wants it. A widget — and in this
/// console a widget IS the plugin, a Rust type implementing
/// [`Widget`](crate::console::widget::Widget) — can raise
/// [`Request::Drawer`](crate::console::widget::Request::Drawer) and get the same
/// panel, the same cap and the same anchoring as the built-in overlay, rather
/// than inventing a rectangle at the bottom of the screen and getting the edge
/// cases wrong. There is nothing to register and no second layout path: a
/// plugin hands over a title and some lines.
pub struct Panel {
    /// Shown on the drawer's top edge, so the operator knows what is talking.
    pub title: String,
    /// The body, one string per row. Plain text: a plugin describes WHAT to
    /// show and the console decides how it looks, which is what keeps a
    /// plugin's panel from drifting out of the theme.
    pub lines: Vec<String>,
}

/// How tall a drawer may be: a share of the space above the bar, at least one
/// row so it can never be open-but-invisible.
///
/// ONE definition, used by every caller. The cap was computed at the two call
/// sites that wanted it, which is how the same drawer came to be a quarter of
/// the screen in one place and three quarters in another.
pub fn drawer_cap(available: u16, pct: u16) -> usize {
    (available as u32 * pct as u32 / 100).max(1) as usize
}

/// Where a drawer of `want` rows sits: against the top of `bar`, growing up,
/// clipped to what is above it.
pub fn drawer_rect(body: Rect, bar_y: u16, want: u16) -> Rect {
    let height = want.min(body.height);
    Rect::new(body.x, bar_y.saturating_sub(height), body.width, height)
}

/// How tall a [`Panel`] wants to be: its lines, its title row and its edges,
/// within `cap`.
pub fn panel_height(panel: &Panel, cap: usize) -> u16 {
    if panel.lines.is_empty() {
        return 0;
    }
    (panel.lines.len() + 2).min(cap.max(3)) as u16
}

/// Draw a plugin's [`Panel`] into the drawer: a framed, lifted box with the
/// plugin's title on its edge and its lines inside, scrolled to the top and
/// clipped to the room available.
pub fn render_panel(f: &mut Frame, area: Rect, theme: &Theme, panel: &Panel) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    f.render_widget(Clear, area);
    let block = ratatui::widgets::Block::default()
        .title(format!(" {} ", panel.title))
        .title_style(theme.focus())
        .borders(ratatui::widgets::Borders::ALL)
        .border_type(theme.border_type)
        .border_style(theme.border(true))
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    // Clipped to COLUMNS, so a wide character in a plugin's line cannot push
    // the panel's own edge off the screen.
    let text_w = inner.width as usize;
    let lines: Vec<Line<'static>> = panel
        .lines
        .iter()
        .take(inner.height as usize)
        .map(|l| {
            Line::from(Span::styled(
                super::text::truncate(l, text_w),
                Style::default().fg(theme.text).bg(theme.panel),
            ))
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// Decide the drawer's shape for `n` entries in `width` columns, growing to at
/// most `max_rows` before it widens into more columns instead.
pub fn drawer_layout(entries: &[WhichKey], width: u16, max_rows: usize) -> DrawerLayout {
    let n = entries.len();
    if n == 0 {
        return DrawerLayout {
            cols: 0,
            rows: 0,
            col_w: 0,
        };
    }
    let key_w = entries
        .iter()
        .map(|e| e.key.chars().count())
        .max()
        .unwrap_or(1);
    let label_w = entries
        .iter()
        .map(|e| e.display().chars().count())
        .max()
        .unwrap_or(1);
    // `key → label`
    let col_w = key_w + 3 + label_w;
    let usable = width.saturating_sub(2) as usize;
    let cols = ((usable + GUTTER) / (col_w + GUTTER)).clamp(1, n);
    let rows = n.div_ceil(cols).min(max_rows.max(1));
    // With a row cap in force, widen back out so nothing is dropped.
    let cols = n.div_ceil(rows).max(cols).min(n);
    DrawerLayout { cols, rows, col_w }
}

/// Total height the drawer needs: its rows, a blank line, and the footer.
pub fn drawer_height(entries: &[WhichKey], width: u16, max_rows: usize) -> u16 {
    let l = drawer_layout(entries, width, max_rows);
    if l.rows == 0 {
        return 0;
    }
    (l.rows + 2) as u16
}

/// Draw the drawer: the keys you can press next, in columns, over a lifted
/// panel, with the two ways out spelled along the bottom.
pub fn render_drawer(
    f: &mut Frame,
    area: Rect,
    theme: &Theme,
    entries: &[WhichKey],
    prefix: &str,
    max_rows: usize,
) {
    if area.height == 0 || entries.is_empty() {
        return;
    }
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new("").style(Style::default().bg(theme.panel)),
        area,
    );
    let l = drawer_layout(entries, area.width, max_rows);
    let key_w = entries
        .iter()
        .map(|e| e.key.chars().count())
        .max()
        .unwrap_or(1);

    for row in 0..l.rows {
        let mut spans = vec![Span::styled(" ", Style::default().bg(theme.panel))];
        for col in 0..l.cols {
            // Column-major: entries run DOWN each column, then across.
            let Some(e) = entries.get(col * l.rows + row) else {
                continue;
            };
            let pad = key_w.saturating_sub(e.key.chars().count());
            spans.push(Span::styled(
                format!("{}{}", " ".repeat(pad), e.key),
                Style::default()
                    .bg(theme.panel)
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                " → ",
                Style::default().bg(theme.panel).fg(theme.muted),
            ));
            let label = e.display();
            let shown = label.chars().count();
            // A group reads as a folder, an action as itself — told apart by
            // colour, since both are just words.
            spans.push(Span::styled(
                label,
                Style::default().bg(theme.panel).fg(if e.group > 0 {
                    theme.accent
                } else {
                    theme.text
                }),
            ));
            let cell = key_w + 3 + shown;
            spans.push(Span::styled(
                " ".repeat((l.col_w + GUTTER).saturating_sub(cell)),
                Style::default().bg(theme.panel),
            ));
        }
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(area.x, area.y + row as u16, area.width, 1),
        );
    }

    // Footer: what is being shown, and the two ways out.
    let cap = Style::default()
        .bg(theme.border)
        .fg(theme.text)
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().bg(theme.panel).fg(theme.muted);
    let mut footer = vec![Span::styled(" ", Style::default().bg(theme.panel))];
    if !prefix.is_empty() {
        footer.push(Span::styled(
            format!(" {prefix} "),
            Style::default()
                .bg(theme.accent)
                .fg(theme.bg)
                .add_modifier(Modifier::BOLD),
        ));
        footer.push(Span::styled("  ", dim));
    }
    footer.extend([
        Span::styled(" Esc ", cap),
        Span::styled(" close  ", dim),
        Span::styled(" ⌫ ", cap),
        Span::styled(" back", dim),
    ]);
    f.render_widget(
        Paragraph::new(Line::from(footer)),
        Rect::new(area.x, area.y + l.rows as u16 + 1, area.width, 1),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use crate::console::complete::{Completion, Sources};

    fn keys(n: usize) -> Vec<WhichKey> {
        (0..n)
            .map(|i| WhichKey {
                key: format!("{}", (b'a' + i as u8) as char),
                label: format!("action {i}"),
                group: 0,
            })
            .collect()
    }

    /// Render into a test terminal and return the screen as lines of text.
    fn draw(w: u16, h: u16, f: impl FnOnce(&mut Frame, Rect, &Theme)) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).expect("test terminal");
        let theme = Theme::dark();
        term.draw(|frame| {
            let area = frame.area();
            f(frame, area, &theme);
        })
        .expect("draw");
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn the_status_bar_shows_the_mode_the_message_and_the_clock() {
        let lines = draw(60, 1, |f, area, theme| {
            render_status(
                f,
                area,
                theme,
                &Status {
                    mode: "normal",
                    context: "monitor".into(),
                    message: "saved",
                    severity: Severity::Ok,
                    widget: "bots".into(),
                    clock: "14:03".into(),
                },
            );
        });
        let bar = &lines[0];
        assert!(bar.starts_with(" N "), "mode block first: {bar:?}");
        assert!(bar.contains("monitor"), "{bar:?}");
        assert!(bar.contains("saved"), "the message is shown: {bar:?}");
        assert!(bar.contains("bots"), "{bar:?}");
        assert!(bar.trim_end().ends_with("14:03"), "clock last: {bar:?}");
    }

    /// The bar has to survive an error long enough to be read, and errors are
    /// exactly the messages that tend to be long.
    #[test]
    fn a_long_error_is_truncated_rather_than_pushing_the_clock_off() {
        let long = "server unreachable: error sending request for url \
                    (http://127.0.0.1:8088/entity/of/trader): connection refused";
        let lines = draw(60, 1, |f, area, theme| {
            render_status(
                f,
                area,
                theme,
                &Status {
                    mode: "normal",
                    context: "monitor".into(),
                    message: long,
                    severity: Severity::Error,
                    widget: "bots".into(),
                    clock: "14:03".into(),
                },
            );
        });
        let bar = &lines[0];
        assert!(bar.trim_end().ends_with("14:03"), "clock survives: {bar:?}");
        assert!(bar.contains("server unreachable"), "{bar:?}");
        assert!(bar.contains('…'), "the cut is marked: {bar:?}");
    }

    /// The same guarantee for a WIDE message. Truncation counted characters, so
    /// a CJK error cut to `max` still drew up to twice that and pushed the
    /// clock off the bar — the failure the test above exists to catch, reached
    /// by a message the test above could not express.
    #[test]
    fn a_wide_character_error_does_not_push_the_clock_off_either() {
        let long = "服务器无法访问".repeat(12);
        let lines = draw(60, 1, |f, area, theme| {
            render_status(
                f,
                area,
                theme,
                &Status {
                    mode: "normal",
                    context: "monitor".into(),
                    message: &long,
                    severity: Severity::Error,
                    widget: "bots".into(),
                    clock: "14:03".into(),
                },
            );
        });
        let bar = &lines[0];
        assert!(bar.trim_end().ends_with("14:03"), "clock survives: {bar:?}");
        assert!(bar.contains('…'), "the cut is marked: {bar:?}");
    }

    #[test]
    fn a_non_normal_mode_gets_its_own_letter() {
        let lines = draw(40, 1, |f, area, theme| {
            render_status(
                f,
                area,
                theme,
                &Status {
                    mode: "resize",
                    context: String::new(),
                    message: "",
                    severity: Severity::Info,
                    widget: String::new(),
                    clock: "09:00".into(),
                },
            );
        });
        assert!(lines[0].starts_with(" R "), "{:?}", lines[0]);
    }

    #[test]
    fn the_command_line_shows_a_block_cursor_after_what_was_typed() {
        let lines = draw(30, 1, |f, area, theme| {
            render_cmdline(f, area, theme, "wid");
        });
        assert!(lines[0].starts_with(":wid"), "{:?}", lines[0]);
    }

    #[test]
    fn the_popup_lists_offers_with_the_selection_first() {
        let src = Sources {
            types: vec!["trader".into(), "team".into()],
            ..Sources::default()
        };
        let c = Completion::compute("new t", &src).expect("offers");
        let lines = draw(40, 6, |f, area, theme| {
            let anchor = Rect::new(0, 5, area.width, 1);
            let popup = popup_area(anchor, area, &c).expect("room for a popup");
            render_completion(f, popup, theme, &c);
        });
        let shown: Vec<&String> = lines.iter().filter(|l| l.contains("tea")).collect();
        assert!(!shown.is_empty(), "the first offer is drawn: {lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("trader")),
            "and the rest: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains('◆')),
            "each offer carries its kind glyph: {lines:?}"
        );
    }

    /// A popup is drawn ON the body above the command line. Asking for one
    /// taller than the space above it used to be a ratatui panic, which in a
    /// full-screen app means the terminal is left in raw mode.
    #[test]
    fn a_popup_never_asks_for_more_room_than_there_is() {
        let src = Sources {
            types: (0..40).map(|i| format!("type{i:02}")).collect(),
            ..Sources::default()
        };
        let c = Completion::compute("new ", &src).expect("offers");
        let screen = Rect::new(0, 0, 80, 24);
        let area = popup_area(Rect::new(0, 23, 80, 1), screen, &c).expect("room");
        assert!(area.height as usize <= MAX_ROWS);
        assert!(area.y + area.height <= 23, "sits above the anchor");
        assert!(area.width <= screen.width);

        // One line from the top there is room for exactly one row...
        let tight = popup_area(Rect::new(0, 1, 80, 1), screen, &c).expect("one row");
        assert_eq!(tight.height, 1);
        // ...and at the very top, none at all.
        assert!(popup_area(Rect::new(0, 0, 80, 1), screen, &c).is_none());
    }

    #[test]
    fn the_drawer_lays_keys_out_in_columns_and_never_drops_one() {
        for n in [1usize, 5, 12, 30, 60] {
            let entries = keys(n);
            let l = drawer_layout(&entries, 100, 12);
            assert!(l.rows > 0 && l.cols > 0, "{n} entries");
            assert!(
                l.cols * l.rows >= n,
                "{n} entries do not fit in {}x{}",
                l.cols,
                l.rows
            );
        }
    }

    /// The row cap is what makes the drawer taller, and raising it must
    /// actually make it taller rather than merely widening the columns.
    #[test]
    fn raising_the_row_cap_makes_the_drawer_taller() {
        let entries: Vec<WhichKey> = (0..40)
            .map(|i| WhichKey {
                key: format!("k{i}"),
                label: format!("action {i}"),
                group: 0,
            })
            .collect();
        // Narrow enough that the entries cannot all fit side by side, so the
        // cap is what binds.
        let short = drawer_layout(&entries, 40, 6);
        let tall = drawer_layout(&entries, 40, 12);
        assert_eq!(short.rows, 6);
        assert_eq!(tall.rows, 12);
        assert!(
            drawer_height(&entries, 40, 12) > drawer_height(&entries, 40, 6),
            "a higher cap has to yield a taller drawer"
        );
        // Nothing is ever dropped: the layout widens to fit whatever the cap
        // will not hold.
        assert!(short.cols * short.rows >= entries.len());
        assert!(tall.cols * tall.rows >= entries.len());
    }

    /// A cap of zero would make the drawer un-openable with no clue why. The
    /// theme loader refuses it, and the layout floors it regardless.
    #[test]
    fn a_zero_row_cap_cannot_produce_an_invisible_drawer() {
        let entries = vec![WhichKey {
            key: "q".into(),
            label: "quit".into(),
            group: 0,
        }];
        assert_eq!(drawer_layout(&entries, 40, 0).rows, 1);
    }

    #[test]
    fn the_drawer_renders_keys_groups_and_the_way_out() {
        let entries = vec![
            WhichKey {
                key: "q".into(),
                label: "quit".into(),
                group: 0,
            },
            WhichKey {
                key: "C-w".into(),
                label: "window".into(),
                group: 15,
            },
        ];
        let h = drawer_height(&entries, 80, 12);
        let lines = draw(80, h, |f, area, theme| {
            render_drawer(f, area, theme, &entries, "", 12);
        });
        let all = lines.join("\n");
        assert!(all.contains("q → quit"), "{all}");
        assert!(all.contains("+15 keys"), "a prefix reads as a group: {all}");
        assert!(all.contains("Esc"), "{all}");
        assert!(all.contains("close"), "{all}");
        assert!(all.contains("back"), "{all}");
    }

    /// Once a prefix is being built the drawer says which one, or a nested
    /// menu is indistinguishable from the root.
    #[test]
    fn the_drawer_names_the_prefix_it_is_showing() {
        let entries = keys(3);
        let h = drawer_height(&entries, 60, 12);
        let lines = draw(60, h, |f, area, theme| {
            render_drawer(f, area, theme, &entries, "C-w", 12);
        });
        assert!(lines.join("\n").contains("C-w"), "{lines:?}");
    }

    #[test]
    fn the_scrollbar_thumb_tracks_the_window() {
        // Top of a long list: the thumb is at the top.
        let t = thumb_rows(40, 10, 0);
        assert_eq!(t.start, 0);
        assert!(t.end <= 10 && t.end > t.start);
        // Bottom: the thumb reaches the last row.
        let t = thumb_rows(40, 10, 30);
        assert_eq!(t.end, 10, "{t:?}");
        // A list that fits has no thumb to move.
        assert_eq!(thumb_rows(5, 10, 0), 0..10);
    }

    #[test]
    fn truncation_marks_the_cut() {
        assert_eq!(truncate("short", 20), "short");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 0), "");
    }
}
