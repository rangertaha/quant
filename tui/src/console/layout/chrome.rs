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

use super::super::input::complete::{Completion, MAX_ROWS};
use super::super::input::trie::WhichKey;
use super::super::paint::theme::{Severity, Theme};

// --- the status bar ---------------------------------------------------------

/// Work in progress, reported by a plugin or a subsystem.
///
/// The status bar is the console's ONE progress surface. Anything long-running
/// — a data source doing its first load, a pane fetching a page, a job the
/// engine is grinding through — reports what it is doing and how far along it
/// is, and appears here. There is nothing to register, and the console decides
/// how it LOOKS, which is what keeps one plugin's idea of a progress bar from
/// drifting from another's.
///
/// **Dormant, not dead.** `App::progress_view` still builds this every frame
/// and the renderer below still draws it, but the map it reads is never filled:
/// the widget layer that raised progress requests was deleted, so today the
/// view is always `None`. The component is kept because it is generic — a
/// label, a fraction and a count — and the plugin-node rebuild needs exactly
/// this surface back.
///
/// The bar is the LAST thing to get space and the first to give it up. It sits
/// between the message and the clock, and on a narrow terminal it is dropped
/// entirely rather than pushing the mode block, the alarm or the clock off the
/// row — those are the parts an operator cannot afford to lose, and progress is
/// by definition temporary.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// What is happening, in the reporter's own words. Truncated to fit.
    pub label: String,
    /// How far along, in `[0, 1]` — or `None` when the total is not knowable.
    ///
    /// Indeterminate is a first-class answer, not a failure to measure. A
    /// streaming source cannot know how many rows are coming, and a spinner that
    /// says "still working" is honest where a bar stuck at 0% reads as hung.
    pub frac: Option<f64>,
    /// How many OTHER reporters are active. Shown as `+N`, so a bar showing one
    /// subsystem never implies it is the only one running.
    pub others: usize,
    /// Animation phase for the indeterminate case, from elapsed time — supplied
    /// by the caller so this module stays a pure function of its inputs.
    pub phase: usize,
}

/// The widest the progress group is allowed to draw.
const PROGRESS_W: u16 = 34;
/// Columns of actual bar inside that.
const PROGRESS_BAR_W: usize = 10;
/// The frames an indeterminate reporter cycles through.
const SPINNER: [&str; 4] = ["⠋", "⠙", "⠹", "⠸"];

impl Progress {
    /// The spans for the bar, and how many columns they take.
    fn spans(&self, theme: &Theme) -> (Vec<Span<'static>>, u16) {
        let base = Style::default().bg(theme.panel);
        let extra = if self.others > 0 {
            format!(" +{}", self.others)
        } else {
            String::new()
        };
        // How much room the label gets depends on what is beside it. A
        // DETERMINATE reporter spends its columns on the bar and the
        // percentage, which is where the information is, and the label gives
        // way first. An INDETERMINATE one has no bar and no number, so those
        // columns belong to the label — and it needs them, because with nothing
        // else to read the label IS the report. Charging it for a bar that is
        // not drawn truncated "connecting to 127.0.0.1:7878" down to
        // "connecting to…", which is the half that says nothing.
        let room = (PROGRESS_W as usize).saturating_sub(
            super::super::paint::text::cols(&extra)
                + match self.frac {
                    Some(_) => PROGRESS_BAR_W + 6,
                    None => 4,
                },
        );
        let label = super::super::paint::text::truncate(&self.label, room);

        let mut spans = Vec::new();
        match self.frac {
            Some(f) => {
                spans.push(Span::styled(format!(" {label} "), base.fg(theme.muted)));
                let f = f.clamp(0.0, 1.0);
                let filled = super::super::paint::ui::meter(f, PROGRESS_BAR_W);
                let pad = PROGRESS_BAR_W.saturating_sub(super::super::paint::text::cols(&filled));
                spans.push(Span::styled(filled, base.fg(theme.accent)));
                // The unfilled part is DRAWN, not left blank: a bar with no
                // track behind it gives the eye nothing to judge the fill
                // against, so 30% and 60% look much the same at a glance.
                spans.push(Span::styled("░".repeat(pad), base.fg(theme.border)));
                spans.push(Span::styled(
                    format!(" {:>3.0}%", f * 100.0),
                    base.fg(theme.text),
                ));
            }
            None => {
                // The spinner then the label, and nothing else. The word
                // "working" was there when the label had no room; now that it
                // does, the label says what is happening far better than a
                // generic word could.
                let frame = SPINNER[self.phase % SPINNER.len()];
                spans.push(Span::styled(format!(" {frame} "), base.fg(theme.accent)));
                spans.push(Span::styled(label, base.fg(theme.text)));
            }
        }
        if !extra.is_empty() {
            spans.push(Span::styled(extra, base.fg(theme.muted)));
        }
        let w: usize = spans
            .iter()
            .map(|s| super::super::paint::text::cols(&s.content))
            .sum();
        (spans, w as u16)
    }
}

/// Everything the status bar shows, gathered by the caller so this stays pure.
pub struct Status<'a> {
    /// Key mode — `normal`, `resize`, … Rendered as its initial in a block.
    pub mode: &'a str,
    /// Where you are: the focused tab and pane.
    pub context: String,
    /// The last thing the console said, and how loudly.
    pub message: &'a str,
    pub severity: Severity,
    /// A SAFETY condition — kill switch tripped, live broker armed, server
    /// unreachable, data stale. Un-dismissable, and it outranks everything on
    /// the row except the mode block.
    ///
    /// Its own field, not smuggled in as `message`, which is how it came to be
    /// the lowest-priority thing on the bar: the message is budgeted LAST, after
    /// the mode block, the never-truncated context and the whole right group, so
    /// on a 40-column terminal with a renamed tab the room left for it was zero
    /// and `⚠ KILL SWITCH TRIPPED` was not drawn AT ALL — while `◇ brokers ·
    /// SEARCH` kept its eighteen columns. A progress bar could do it at 66
    /// columns, reducing the four alarms to `⚠ KILL …`, `⚠ LIVE …`, `⚠ SERVE…`
    /// and `⚠ DATA …`, which are indistinguishable.
    pub alarm: Option<&'a str>,
    /// The focused widget's kind, shown on the right like a file type.
    pub widget: String,
    /// How the SELECTED container divides — one glyph, on the right.
    ///
    /// The container the layout keys act on, so the indicator says what `A-V`,
    /// `A-B`, `A-s`, `A-w` and `A-e` are about to change. Without it the only
    /// way to know which way a container splits is to look at the panes and
    /// infer it, which a container holding one pane makes impossible.
    pub layout: Option<&'a str>,
    /// Wall clock, `HH:MM`.
    pub clock: String,
    /// What a plugin or subsystem is working on, if anything.
    pub progress: Option<&'a Progress>,
    /// **What is capturing keystrokes**, if anything — `CMD`, `FIND`, `QUERY`.
    ///
    /// Separate from `mode`, and shown in FULL beside it. A mode is one letter
    /// by convention (vim, lualine) and that is right for a mode; it is far too
    /// quiet for "your keys are going into a box right now", which is the thing
    /// an operator said they could not tell half the time. A caret answers
    /// *where* the next character lands; this answers *whether* anything is
    /// listening, and stays legible when the caret is off the visible part of a
    /// long line.
    pub typing: Option<&'a str>,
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
    theme.chip(if mode == "normal" {
        theme.accent
    } else {
        theme.warn
    })
}

/// Draw the status bar across `area` (one line).
///
/// Left to right: the mode block, the context, then the alarm or the message;
/// the widget kind and the clock are pushed to the right edge.
///
/// # What gives way first
///
/// One order, and it is by what an operator cannot afford to lose:
///
/// 1. **The mode block** — three columns, fixed.
/// 2. **The alarm** — never truncated, and never dropped. A safety signal that
///    is present but unreadable is worse than one that is absent, because the
///    row still looks like it is telling you something.
/// 3. **The clock.**
/// 4. **The widget kind** — decorative; dropped to make room for an alarm.
/// 5. **Progress** — by definition temporary; dropped entirely.
/// 6. **The context** — truncated.
/// 7. **The message** — truncated, and there is no message while an alarm is up.
///
/// The alarm used to be passed in AS the message, which put it at the bottom of
/// that list instead of near the top: it was budgeted after everything else and
/// could be truncated to nothing while the decorative widget-kind group kept its
/// full width.
/// Returns whether the MESSAGE was drawn — the caller clears its `line_fresh`
/// from this, because being seen is what ends the contest between two messages.
///
/// Not `#[must_use]`: every test here calls this as the tail expression of a draw
/// closure, and annotating it would mean nine `let _ =` bindings that say
/// nothing. `an_alarm_does_not_silence_the_console_or_the_burial` is what holds
/// the app to using it, and it fails when the app clears the flag regardless.
pub fn render_status(f: &mut Frame, area: Rect, theme: &Theme, s: &Status) -> bool {
    if area.height == 0 || area.width == 0 {
        return false;
    }
    f.render_widget(
        Paragraph::new("").style(Style::default().bg(theme.panel)),
        area,
    );

    let mode = format!(" {} ", mode_initial(s.mode));
    let clock_only = format!(" {} ", s.clock);
    // The widget kind is DECORATIVE. With an alarm up it is dropped rather than
    // competing with it for the row — it kept eighteen columns while
    // `⚠ KILL SWITCH TRIPPED` was truncated to nothing.
    // The width DRAWN, padding included — `format!(" {alarm} ")` below. Measured
    // without it, every budget here was two columns optimistic, and the clock
    // (drawn last, so it wins its cells) took the alarm's tail.
    let alarm_w = s
        .alarm
        .map_or(0, |a| super::super::paint::text::cols(a) + 2);
    let mode_w = super::super::paint::text::cols(&mode);
    // The typing chip's columns, counted ONCE and spent by every budget below.
    //
    // There are four of them — the right group's tier test, the progress drop,
    // the context's room and the message's — and each used to sum the left run
    // by hand. All four forgot this chip, because it is pushed further down
    // than any of them read. Nothing overflowed: the budgets simply promised
    // columns the left run had already spent, and the right group (drawn last,
    // so it wins the cells) painted over the tail of the message INCLUDING the
    // `…` that says it was cut. The operator saw a sentence stop mid-word with
    // nothing to say it had been shortened. A width rule summed at four call
    // sites is four chances to forget a term; this is the term, named once.
    let typing_w = s
        .typing
        .map_or(0, |t| super::super::paint::text::cols(t) + 2);
    // The layout glyph sits with the widget kind: both describe WHERE you are
    // rather than what the console just did, which is what the right group is.
    let kind = match (s.layout, s.widget.is_empty()) {
        (Some(l), false) => format!(" {l} ◇ {} ", s.widget),
        (Some(l), true) => format!(" {l} "),
        (None, false) => format!(" ◇ {} ", s.widget),
        (None, true) => String::new(),
    };
    let full_right = if kind.is_empty() {
        clock_only.clone()
    } else {
        format!("{kind} {} ", s.clock)
    };
    // Three tiers, and an alarm walks down them: the full group, then the clock
    // alone, then nothing. The alarm is never what gives way — a safety signal
    // that is present but cut off is worse than one that is absent, because the
    // row still looks like it is telling you something.
    let right = if alarm_w == 0 {
        full_right
    } else {
        let need = mode_w + typing_w + alarm_w + 2;
        if (area.width as usize) >= need + super::super::paint::text::cols(&full_right) {
            full_right
        } else if (area.width as usize) >= need + super::super::paint::text::cols(&clock_only) {
            clock_only
        } else {
            String::new()
        }
    };
    // COLUMNS, not characters. The widget kind can be an entity type the
    // operator named, and a wide-script one measured by character reserved half
    // the cells it drew — pushing the clock off the row it is pinned to.
    let right_w = super::super::paint::text::cols(&right) as u16;

    // Progress is the LAST thing to get space and the first to give it up: on a
    // row too narrow for all of it, the bar is dropped rather than the mode
    // block, the alarm or the clock. Those are what an operator cannot afford to
    // lose; progress is by definition temporary.
    let (prog_spans, prog_w) = match s.progress {
        // NEVER beside an alarm. The old rule gave the message a floor of eight
        // columns, which is enough for `⚠ KILL …` and not enough to tell it from
        // `⚠ LIVE …` — a temporary bar rendering a permanent safety signal
        // ambiguous, which is the trade this rule exists to refuse.
        Some(_) if alarm_w > 0 => (Vec::new(), 0),
        Some(p) => {
            let (spans, w) = p.spans(theme);
            let used = mode_w + typing_w + super::super::paint::text::cols(&s.context) + 2;
            if (area.width as usize) > used + right_w as usize + w as usize + 8 {
                (spans, w)
            } else {
                (Vec::new(), 0)
            }
        }
        None => (Vec::new(), 0),
    };

    // The context gives way to the alarm too: it is where you are, which the
    // panes already show, and the alarm is a condition that stops trading.
    let context_room =
        (area.width as usize).saturating_sub(mode_w + typing_w + alarm_w + right_w as usize + 2);
    let context = if alarm_w > 0 {
        truncate(&s.context, context_room)
    } else {
        s.context.clone()
    };
    let mut left = vec![Span::styled(mode.clone(), mode_style(theme, s.mode))];
    // Immediately after the mode block, so the two read as one group: what the
    // keys mean, then where they are going.
    if let Some(t) = s.typing {
        left.push(Span::styled(format!(" {t} "), theme.chip(theme.ok)));
    }
    if !context.is_empty() {
        left.push(Span::styled(format!(" {context} "), theme.muted()));
    }
    // Routine info stays quiet: a status bar that shouts "saved" in green for
    // every keystroke trains the operator to stop reading it, and then the one
    // that says "rejected" goes unread too.
    if let Some(alarm) = s.alarm {
        // WHOLE, always. Everything above has already given way to make room,
        // and if the terminal is still too narrow the alarm overruns the clock
        // rather than being cut — an unreadable safety signal is worse than a
        // missing clock.
        left.push(Span::styled(
            format!(" {alarm} "),
            Style::default()
                .fg(theme.danger)
                .bg(theme.panel)
                .add_modifier(Modifier::BOLD),
        ));
    }
    // The message goes BESIDE the alarm, in whatever is left.
    //
    // Not instead of it: a live broker keeps `⚠ LIVE BROKER ARMED` on the row for
    // the whole session, and an alarm that replaced the message meant an armed
    // console could never say anything again — `:w` refused, a route 401, a
    // rejected order, all silent for as long as the condition held. The alarm
    // still gets its columns first; the message gets the remainder or nothing.
    let mut said = false;
    if !s.message.is_empty() {
        let used = mode_w + typing_w + super::super::paint::text::cols(&context) + alarm_w + 2;
        let room =
            (area.width as usize).saturating_sub(used + right_w as usize + prog_w as usize + 1);
        // Below this there is no room for a message plus its cut marker, and half
        // a word is not a message. Reported, so the caller knows it was not said.
        if room >= 4 {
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
            said = true;
        }
    }
    f.render_widget(Paragraph::new(Line::from(left)), area);

    // Progress sits immediately left of the right group, so the two read as one
    // block on the right rather than the bar floating in the message's space.
    if prog_w > 0 && area.width > right_w + prog_w {
        let x = area.x + area.width - right_w - prog_w;
        f.render_widget(
            Paragraph::new(Line::from(prog_spans)),
            Rect::new(x, area.y, prog_w, 1),
        );
    }

    // The right group, drawn last so it wins the cells it needs — unless it gave
    // way to an alarm, in which case there is nothing to draw and `right_w` is 0.
    if right_w > 0 && area.width > right_w {
        let x = area.x + area.width - right_w;
        let rect = Rect::new(x, area.y, right_w, 1);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    right[..right.len() - s.clock.len() - 2].to_string(),
                    theme.muted(),
                ),
                Span::styled(format!(" {} ", s.clock), theme.chip(theme.accent)),
            ])),
            rect,
        );
    }
    said
}

/// Cut to `max` display columns, marking the cut with `…` so a truncated
/// message never reads as a complete one.
///
/// Measured in COLUMNS by [`text::truncate`](super::super::paint::text::truncate). It counted
/// characters, so a wide (CJK/emoji) message cut to `max` still drew up to
/// twice that and pushed the clock off the status bar — the regression this
/// function exists to prevent.
fn truncate(s: &str, max: usize) -> String {
    super::super::paint::text::truncate(s, max)
}

// --- the `:` command line ---------------------------------------------------

/// Draw the command line: `:` then what has been typed, then a block cursor.
///
/// The cursor is drawn rather than placed with `Frame::set_cursor_position`
/// because the console runs with the terminal cursor hidden; a reversed cell is
/// the same signal and it survives a redraw that does not move the real cursor.
///
/// A line longer than the screen SCROLLS, for the reason
/// [`ui::input`](super::super::paint::ui::input) does: this `Paragraph` has no
/// `.wrap()`, so it clips at `area`, and the caret is the LAST span — the
/// moment `:` plus what was typed reached the terminal's width the caret was
/// the first thing lost, and typing past the edge changed nothing the operator
/// could see. This is the same surface, drawn separately because it lives in
/// the frame rather than in a modal; it is held to the same rule.
///
/// The `:` stays put while the text scrolls under it. It is what says this row
/// is a command line rather than a message, and a prompt that scrolls away
/// leaves the row unidentifiable.
pub fn render_cmdline(f: &mut Frame, area: Rect, theme: &Theme, input: &str) {
    if area.height == 0 {
        return;
    }
    let accent = Style::default().fg(theme.accent).bg(theme.bg);
    // The caret has the first claim on the width, then the prompt, then what
    // was typed — cut at the FRONT, so the end of the line and the caret after
    // it are what survives.
    let mark = super::super::paint::ui::caret(theme);
    let mut room =
        (area.width as usize).saturating_sub(super::super::paint::text::cols(&mark.content));
    let prompt = if room > 0 { ":" } else { "" };
    room -= super::super::paint::text::cols(prompt);
    let shown = super::super::paint::text::truncate_front(input, room);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!("{prompt}{shown}"), accent),
            mark,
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
    // DISPLAY COLUMNS, not chars: an offer containing a wide glyph occupies two
    // cells each, and sizing the box by character count draws a popup narrower
    // than the text it holds.
    let widest = c
        .items
        .iter()
        .map(|i| super::super::paint::text::cols(&i.text))
        .max()
        .unwrap_or(0);
    // glyph + space + text + a padding column each side, plus the scrollbar.
    let want = widest as u16 + 6;
    // The floor must not exceed the cap. On a screen narrower than 24 columns
    // half of it is under the 12-column minimum, and `Ord::clamp` PANICS when
    // its bounds cross — inside the draw closure, which leaves the terminal in
    // raw mode with the message invisible. The cap wins: a popup can be smaller
    // than the preferred minimum, but it can never be wider than the screen.
    let cap = (screen.width / 2).max(1);
    let width = crate::clamped(want, 12, cap);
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

    // The window CONTAINS the selection — see `ui::Windowed`. Iterating from the
    // stored `top` meant a terminal shrunk with a late offer selected drew rows
    // 0..n with nothing highlighted, and `Tab` then inserted an offer the
    // operator had never seen.
    let win = super::super::paint::ui::Windowed::window(c, rows);
    let top = win.start;
    for (row, idx) in win.enumerate() {
        let item = &c.items[idx];
        let selected = idx == c.sel;
        // The shared ranked-list row — one element behind this popup, the pane
        // finder and the add-widget picker, so a selected row is the same bar
        // in all three.
        let mut spans = super::super::paint::ui::result_spans(
            theme,
            &format!(" {} ", item.kind.glyph()),
            &item.text,
            &item.matched,
            selected,
            (area.width as usize).saturating_sub(usize::from(scrollbar)),
        );
        if scrollbar {
            // A one-column track with the thumb over the visible slice.
            let thumb = thumb_rows(c.items.len(), rows, top);
            let on = thumb.contains(&row);
            // The track keeps the panel ground, not the selected row's bar:
            // it belongs to the popup, not to whichever row it happens to be
            // beside.
            spans.push(Span::styled(
                if on { "▐" } else { " " }.to_string(),
                Style::default().bg(theme.panel).fg(theme.accent),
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
#[derive(Debug)]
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
/// It is a surface because more than one thing wants it. A plugin can ask for
/// the drawer and get the same panel, the same cap and the same anchoring as
/// the built-in overlay, rather than inventing a rectangle at the bottom of the
/// screen and getting the edge cases wrong. There is nothing to register and no
/// second layout path: a plugin hands over a title and some lines.
///
/// **Dormant, not dead**, in the same way [`Progress`] is: `App` still holds an
/// `Option<Panel>` and still draws it through [`render_panel`], but nothing
/// sets it since the widget layer was deleted. Kept because the type is two
/// plain fields and the drawer geometry around it is the part that is expensive
/// to get right again.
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
                super::super::paint::text::truncate(l, text_w),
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
    // COLUMNS, not chars. `display()` is operator-supplied keymap help, so it
    // can hold wide glyphs — counted as characters, three ideographs measured 3
    // and drew 6, the row overran the drawer's width, `Paragraph` clipped the
    // last hint mid-label, and `drawer_overflow` reported nothing hidden. A
    // hint truncated to `h → ` is a key with no meaning, which is what the
    // `fits` bound below exists to prevent.
    let key_w = entries
        .iter()
        .map(|e| super::super::paint::text::cols(&e.key))
        .max()
        .unwrap_or(1);
    let label_w = entries
        .iter()
        .map(|e| super::super::paint::text::cols(&e.display()))
        .max()
        .unwrap_or(1);
    // `key → label`
    let col_w = key_w + 3 + label_w;
    let usable = width.saturating_sub(2) as usize;
    // How many columns actually FIT. This is a hard bound: past it, labels are
    // truncated by the renderer, and a hint truncated to `h → ` is a key with
    // no meaning — worse than not listing it, because it looks answered.
    let fits = crate::clamped((usable + GUTTER) / (col_w + GUTTER), 1, n);
    let rows = n.div_ceil(fits).min(max_rows.max(1));
    // Widening past `fits` to avoid dropping an entry was the old rule, and it
    // traded a missing hint for a whole drawer of unreadable ones. It now stays
    // within the width and the CALLER is told how many did not fit, so the cap
    // is visible rather than silent — see `drawer_overflow`.
    let cols = n.div_ceil(rows).min(fits).max(1);
    DrawerLayout { cols, rows, col_w }
}

/// How many entries the drawer cannot show at this size.
///
/// Never a silent cap. A drawer that quietly listed two thirds of the keys
/// reads as "these are the keys", and the operator concludes the one they
/// wanted does not exist.
pub fn drawer_overflow(entries: &[WhichKey], width: u16, max_rows: usize) -> usize {
    let l = drawer_layout(entries, width, max_rows);
    entries.len().saturating_sub(l.cols * l.rows)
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
        .map(|e| super::super::paint::text::cols(&e.key))
        .max()
        .unwrap_or(1);

    for row in 0..l.rows {
        let mut spans = vec![Span::styled(" ", Style::default().bg(theme.panel))];
        for col in 0..l.cols {
            // Column-major: entries run DOWN each column, then across.
            let Some(e) = entries.get(col * l.rows + row) else {
                continue;
            };
            let pad = key_w.saturating_sub(super::super::paint::text::cols(&e.key));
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
            let shown = super::super::paint::text::cols(&label);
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
    // Anything that did not fit is COUNTED here. A drawer that quietly listed
    // two thirds of the keys reads as "these are the keys", and the operator
    // concludes the one they wanted does not exist.
    //
    // Through `drawer_overflow`, not the same subtraction written out again:
    // the two had drifted apart into a rule and a copy of the rule, and only
    // the copy was on screen.
    let hidden = drawer_overflow(entries, area.width, max_rows);
    if hidden > 0 {
        footer.push(Span::styled(
            format!(" +{hidden} more "),
            Style::default().bg(theme.panel).fg(theme.warn),
        ));
    }
    if !prefix.is_empty() {
        footer.push(Span::styled(
            format!(" {prefix} "),
            theme.chip(theme.accent),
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

    /// The drawer's layout measures its hints in COLUMNS, so a wide-glyph label
    /// gets the space it will actually occupy.
    ///
    /// Measured as characters, three ideographs counted 3 and drew 6: the row
    /// overran the drawer's width, `Paragraph` clipped the last hint mid-label,
    /// and `drawer_overflow` reported nothing hidden — a key with no meaning,
    /// which the `fits` bound exists to prevent.
    #[test]
    fn the_drawer_measures_its_hints_in_columns() {
        let hint = |key: &str, label: &str| WhichKey {
            key: key.to_string(),
            label: label.to_string(),
            group: 0,
        };
        let ascii: Vec<WhichKey> = (0..3).map(|i| hint(&format!("{i}"), "abcde")).collect();
        let wide: Vec<WhichKey> = (0..3)
            .map(|i| hint(&format!("{i}"), "比特币买入"))
            .collect();
        let a = drawer_layout(&ascii, 40, 8);
        let w = drawer_layout(&wide, 40, 8);
        assert!(
            w.col_w > a.col_w,
            "five ideographs are ten columns, not five: {} vs {}",
            w.col_w,
            a.col_w
        );
        // And the wider cell means fewer fit, which the overflow count reports
        // rather than the renderer clipping in silence.
        assert!(
            w.cols <= a.cols,
            "wide hints do not claim to fit as many: {} vs {}",
            w.cols,
            a.cols
        );
        assert!(
            (w.col_w + GUTTER) * w.cols <= 40 + GUTTER,
            "and what it claims fits, fits: col_w {} x cols {}",
            w.col_w,
            w.cols
        );
    }

    /// A completion with these offers and nothing else set.
    fn offers(texts: &[&str]) -> Completion {
        Completion {
            items: texts
                .iter()
                .map(|t| super::super::super::input::complete::Candidate {
                    text: (*t).to_string(),
                    kind: super::super::super::input::complete::Kind::Command,
                    matched: Vec::new(),
                })
                .collect(),
            sel: 0,
            token_start: 0,
            stem: String::new(),
            accepted: false,
            top: 0,
            rows: None,
        }
    }

    /// A narrow terminal must not take the console down.
    ///
    /// Regression: the width was `want.clamp(12, screen.width.max(12) / 2)`, and
    /// below 24 columns that upper bound falls under the hard-coded 12 — so
    /// `Ord::clamp` asserted, inside the draw closure, leaving the terminal in
    /// raw mode with the panic message invisible. Every test used 80 or 40.
    #[test]
    fn a_narrow_screen_sizes_the_popup_instead_of_panicking() {
        let c = offers(&["write"]);
        for w in 1..=30u16 {
            let screen = Rect::new(0, 0, w, 24);
            let anchor = Rect::new(0, 19, w, 1);
            let area = popup_area(anchor, screen, &c);
            if let Some(r) = area {
                assert!(
                    r.width <= screen.width,
                    "at {w} columns the popup was {} wide",
                    r.width
                );
                assert!(r.width >= 1, "and not zero at {w}");
                assert!(r.y + r.height <= anchor.y, "never over the input line");
            }
        }
    }

    /// A WIDE offer is measured in columns, so the box holds the text it drew.
    #[test]
    fn a_wide_offer_sizes_the_popup_in_columns() {
        let screen = Rect::new(0, 0, 200, 24);
        let anchor = Rect::new(0, 19, 200, 1);
        let narrow = popup_area(anchor, screen, &offers(&["aaaaa"])).expect("a popup");
        let cjk = popup_area(anchor, screen, &offers(&["买入比特币"])).expect("a popup");
        assert!(
            cjk.width > narrow.width,
            "five wide glyphs are ten columns, not five: {} vs {}",
            cjk.width,
            narrow.width
        );
    }
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use crate::console::input::complete::{Completion, Sources};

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
                    progress: None,
                    typing: None,
                    context: "monitor".into(),
                    message: "saved",
                    severity: Severity::Ok,
                    alarm: None,
                    widget: "bots".into(),
                    layout: None,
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
                    progress: None,
                    typing: None,
                    context: "monitor".into(),
                    message: long,
                    severity: Severity::Error,
                    alarm: None,
                    widget: "bots".into(),
                    layout: None,
                    clock: "14:03".into(),
                },
            );
        });
        let bar = &lines[0];
        assert!(bar.trim_end().ends_with("14:03"), "clock survives: {bar:?}");
        assert!(bar.contains("server unreachable"), "{bar:?}");
        assert!(bar.contains('…'), "the cut is marked: {bar:?}");
    }

    /// The same guarantee while the operator is TYPING.
    ///
    /// Regression: the `RENAME`/`SEARCH`/`ADD` chip sits between the mode block
    /// and the context, and no width budget counted it. The message was cut to a
    /// width that had already been spent, and the right group — drawn last, so
    /// it wins the cells — painted over the tail of it, `…` included. The
    /// sentence stopped mid-word with nothing to say it had been shortened, and
    /// `render_status` still reported that the message was said.
    ///
    /// Reachable with no setup at all: `:rename` with no argument, on a 60
    /// column terminal.
    #[test]
    fn a_message_beside_a_typing_chip_keeps_its_cut_marker() {
        let long = "rename — Enter saves, Esc cancels (the name is what the tab strip shows)";
        let lines = draw(60, 1, |f, area, theme| {
            render_status(
                f,
                area,
                theme,
                &Status {
                    mode: "normal",
                    progress: None,
                    typing: Some("RENAME"),
                    context: "1 MONITOR · health".into(),
                    message: long,
                    severity: Severity::Info,
                    alarm: None,
                    widget: "health".into(),
                    layout: None,
                    clock: "14:03".into(),
                },
            );
        });
        let bar = &lines[0];
        assert!(bar.contains("RENAME"), "the chip is drawn: {bar:?}");
        assert!(bar.trim_end().ends_with("14:03"), "clock survives: {bar:?}");
        assert!(
            bar.contains('…'),
            "the cut marker was overdrawn by the right group: {bar:?}"
        );
    }

    /// The same guarantee for a WIDE message. Truncation counted characters, so
    /// a CJK error cut to `max` still drew up to twice that and pushed the
    /// clock off the bar — the failure the test above exists to catch, reached
    /// **The safety alarm is never truncated and never dropped**, at any width
    /// and beside anything.
    ///
    /// Regression: the alarm was passed in AS the message, so it inherited the
    /// message's place in the width budget — last, after the mode block, the
    /// never-truncated context and the whole right group. At 40 columns with a
    /// tab named `MONITOR` and a grid in search mode, the room left for it was
    /// ZERO and `⚠ KILL SWITCH TRIPPED` was not drawn at all, while
    /// `◇ brokers · SEARCH` kept its eighteen columns. A progress bar did it at
    /// 66, cutting the four alarms to `⚠ KILL …`, `⚠ LIVE …`, `⚠ SERVE…` and
    /// `⚠ DATA …` — which cannot be told apart.
    #[test]
    fn the_alarm_survives_every_width_and_everything_beside_it() {
        const ALARMS: [&str; 4] = [
            "⚠ KILL SWITCH TRIPPED",
            "⚠ LIVE BROKER ARMED",
            "⚠ SERVER UNREACHABLE",
            "⚠ DATA STALE",
        ];
        let busy = Progress {
            label: "loading books".into(),
            frac: Some(0.4),
            others: 0,
            phase: 0,
        };
        for alarm in ALARMS {
            for width in [30u16, 40, 50, 66, 80, 120] {
                for progress in [None, Some(&busy)] {
                    let lines = draw(width, 1, |f, area, theme| {
                        render_status(
                            f,
                            area,
                            theme,
                            &Status {
                                mode: "normal",
                                progress,
                                // The long context and the long widget kind are
                                // what used to win the row.
                                context: "MONITOR · brokers".into(),
                                message: "",
                                severity: Severity::Error,
                                alarm: Some(alarm),
                                widget: "brokers · SEARCH".into(),
                                layout: None,
                                clock: "14:03".into(),
                                typing: None,
                            },
                        );
                    });
                    let bar = &lines[0];
                    assert!(
                        bar.contains(alarm),
                        "w={width} progress={}: `{alarm}` is not on the row: {bar:?}",
                        progress.is_some()
                    );
                }
            }
        }
    }

    /// With an alarm up, the DECORATIVE parts give way — that is what makes room.
    #[test]
    fn an_alarm_takes_the_row_from_the_widget_kind_and_the_progress_bar() {
        let busy = Progress {
            label: "loading books".into(),
            frac: Some(0.4),
            others: 0,
            phase: 0,
        };
        let bar_with = |alarm: Option<&str>| -> String {
            draw(66, 1, |f, area, theme| {
                render_status(
                    f,
                    area,
                    theme,
                    &Status {
                        mode: "normal",
                        progress: Some(&busy),
                        context: "MONITOR".into(),
                        message: "saved",
                        severity: Severity::Ok,
                        alarm,
                        widget: "bots".into(),
                        layout: None,
                        clock: "14:03".into(),
                        typing: None,
                    },
                );
            })[0]
                .clone()
        };

        // Without an alarm, both are there — this is the behaviour being kept.
        let quiet = bar_with(None);
        assert!(quiet.contains("loading books"), "{quiet:?}");
        assert!(quiet.contains("bots"), "{quiet:?}");

        // With one, the temporary bar is gone — ALWAYS, whatever the width. Eight
        // columns is enough for `⚠ KILL …` and not enough to tell it from
        // `⚠ LIVE …`, so a bar for a job that is by definition temporary would be
        // rendering a permanent safety signal ambiguous.
        let loud = bar_with(Some("⚠ KILL SWITCH TRIPPED"));
        assert!(loud.contains("⚠ KILL SWITCH TRIPPED"), "{loud:?}");
        assert!(
            !loud.contains("loading books"),
            "progress yielded: {loud:?}"
        );
        // At 66 there is room for the decorative kind as well, so it stays —
        // yielding is what it does when it is NEEDED, not a punishment.
        assert!(loud.contains("bots"), "{loud:?}");
        assert!(loud.contains("14:03"), "{loud:?}");

        // Narrow enough that it IS needed: the kind goes, then the clock, and
        // the alarm is whole throughout.
        let at = |w: u16| -> String {
            draw(w, 1, |f, area, theme| {
                render_status(
                    f,
                    area,
                    theme,
                    &Status {
                        mode: "normal",
                        progress: None,
                        typing: None,
                        context: "MONITOR".into(),
                        message: "",
                        severity: Severity::Error,
                        alarm: Some("⚠ KILL SWITCH TRIPPED"),
                        widget: "brokers · SEARCH".into(),
                        layout: None,
                        clock: "14:03".into(),
                    },
                );
            })[0]
                .clone()
        };
        let narrow = at(40);
        assert!(narrow.contains("⚠ KILL SWITCH TRIPPED"), "{narrow:?}");
        assert!(!narrow.contains("brokers"), "the kind gave way: {narrow:?}");
        assert!(narrow.contains("14:03"), "the clock had room: {narrow:?}");

        let tiny = at(28);
        assert!(tiny.contains("⚠ KILL SWITCH TRIPPED"), "{tiny:?}");
        assert!(!tiny.contains("14:03"), "even the clock gave way: {tiny:?}");
    }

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
                    progress: None,
                    typing: None,
                    context: "monitor".into(),
                    message: &long,
                    severity: Severity::Error,
                    alarm: None,
                    widget: "bots".into(),
                    layout: None,
                    clock: "14:03".into(),
                },
            );
        });
        let bar = &lines[0];
        assert!(bar.trim_end().ends_with("14:03"), "clock survives: {bar:?}");
        assert!(bar.contains('…'), "the cut is marked: {bar:?}");
    }

    fn bar_at(frac: Option<f64>, others: usize, width: u16) -> String {
        let p = Progress {
            label: "loading books".into(),
            frac,
            others,
            phase: 1,
        };
        draw(width, 1, |f, area, theme| {
            render_status(
                f,
                area,
                theme,
                &Status {
                    mode: "normal",
                    progress: Some(&p),
                    context: "MONITOR".into(),
                    message: "saved",
                    severity: Severity::Info,
                    alarm: None,
                    widget: "bots".into(),
                    layout: None,
                    clock: "14:03".into(),
                    typing: None,
                },
            );
        })[0]
            .clone()
    }

    /// The status bar is the console's ONE progress surface: any plugin or
    /// subsystem reports into it and gets the same bar.
    #[test]
    fn progress_draws_a_bar_that_tracks_the_fraction() {
        let empty = bar_at(Some(0.0), 0, 80);
        let part = bar_at(Some(0.42), 0, 80);
        let full = bar_at(Some(1.0), 0, 80);

        assert!(empty.contains("0%") && empty.contains('░'), "{empty:?}");
        assert!(part.contains("42%"), "{part:?}");
        assert!(full.contains("100%"), "{full:?}");
        // The fill grows with the fraction, and the unfilled TRACK is drawn —
        // a bar with nothing behind it gives the eye nothing to judge against.
        let filled = |s: &str| s.chars().filter(|c| *c == '█').count();
        assert!(filled(&empty) < filled(&part), "{empty:?} vs {part:?}");
        assert!(filled(&part) < filled(&full), "{part:?} vs {full:?}");
        assert!(part.contains('░'), "the track is drawn: {part:?}");
        // The label is there, and so is everything the bar must never displace.
        assert!(part.contains("loading books"), "{part:?}");
        assert!(
            part.contains("14:03") && part.starts_with(" N "),
            "{part:?}"
        );
    }

    /// Work with no knowable total is a spinner, not a bar stuck at zero — one
    /// that never moves reads as hung, which is the opposite of the truth.
    #[test]
    fn indeterminate_progress_spins_instead_of_showing_zero_percent() {
        let s = bar_at(None, 0, 80);
        assert!(!s.contains('%'), "no percentage it cannot know: {s:?}");
        assert!(
            s.contains("loading books"),
            "the label gets the room: {s:?}"
        );
        assert!(
            SPINNER.iter().any(|g| s.contains(g)),
            "a spinner frame is drawn: {s:?}"
        );
        // And it actually turns.
        let frames: std::collections::BTreeSet<String> = (0..SPINNER.len())
            .map(|phase| {
                let p = Progress {
                    label: "x".into(),
                    frac: None,
                    others: 0,
                    phase,
                };
                let (spans, _) = p.spans(&Theme::dark());
                spans.iter().map(|s| s.content.to_string()).collect()
            })
            .collect();
        assert_eq!(frames.len(), SPINNER.len(), "every phase is distinct");
    }

    /// One bar, several reporters: it says how many others are live rather than
    /// implying it is the only thing running.
    #[test]
    fn progress_says_when_it_is_not_the_only_reporter() {
        assert!(bar_at(Some(0.6), 2, 80).contains("+2"));
        assert!(!bar_at(Some(0.6), 0, 80).contains('+'));
    }

    /// Progress is the LAST thing to get space and the FIRST to give it up: on
    /// a narrow row the bar is dropped, never the mode block or the clock.
    #[test]
    fn a_narrow_status_bar_drops_the_progress_not_the_clock() {
        let narrow = bar_at(Some(0.42), 0, 40);
        assert!(!narrow.contains("42%"), "the bar gave way: {narrow:?}");
        assert!(narrow.contains("14:03"), "the clock survived: {narrow:?}");
        assert!(narrow.starts_with(" N "), "and the mode block: {narrow:?}");
    }

    /// The bar is RIGHT-ALIGNED, immediately left of the widget name and clock
    /// — not floating in the message's space. It is a right-hand-side status
    /// indicator, and the right-hand side is where the eye already goes for the
    /// clock and the focused widget.
    #[test]
    fn progress_sits_immediately_left_of_the_widget_name() {
        for (label, frac) in [
            ("loading books", Some(0.42)),
            ("connecting to 127.0.0.1:7878", None),
        ] {
            let p = Progress {
                label: label.into(),
                frac,
                others: 0,
                phase: 1,
            };
            let bar = draw(90, 1, |f, area, theme| {
                render_status(
                    f,
                    area,
                    theme,
                    &Status {
                        mode: "normal",
                        progress: Some(&p),
                        context: "MONITOR".into(),
                        message: "saved",
                        severity: Severity::Info,
                        widget: "bots".into(),
                        clock: "14:03".into(),
                        alarm: None,
                        layout: None,
                        typing: None,
                    },
                );
            })[0]
                .clone();

            let widget_at = bar.find("◇ bots").expect("the widget name is drawn");
            // Everything between the progress and the widget name is at most the
            // single space the group carries — no gap, so the two read as one
            // right-hand block.
            let tail = &bar[..widget_at];
            let gap = tail.len() - tail.trim_end().len();
            assert!(
                gap <= 1,
                "progress is flush against the widget name: {bar:?}"
            );
            // And it is on the RIGHT: the message is far to its left.
            let msg_at = bar.find("saved").expect("the message");
            assert!(msg_at < widget_at, "{bar:?}");
            assert!(
                widget_at - msg_at > 20,
                "the bar is right-aligned, not trailing the message: {bar:?}"
            );
        }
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
                    progress: None,
                    typing: None,
                    context: String::new(),
                    message: "",
                    severity: Severity::Info,
                    alarm: None,
                    widget: String::new(),
                    layout: None,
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

    /// A command longer than the screen scrolls, and the caret stays on it.
    ///
    /// The same defect `ui::input` had: the row was assembled at whatever
    /// length the buffer happened to be, the `Paragraph` clipped it at the
    /// terminal's edge, and the caret — the last span — went first. Typing past
    /// the width then changed nothing visible.
    #[test]
    fn a_command_longer_than_the_screen_keeps_its_caret() {
        let width = 20u16;
        let typed: String = ('a'..='z').cycle().take(60).collect();
        let mut term = Terminal::new(TestBackend::new(width, 1)).expect("test terminal");
        let theme = Theme::dark();
        term.draw(|f| {
            let area = f.area();
            render_cmdline(f, area, &theme, &typed);
        })
        .expect("draw");
        let cells = term.backend().buffer().clone();
        let row: String = (0..width)
            .map(|x| cells[(x, 0)].symbol().to_string())
            .collect();
        // The caret is a SPACE on the accent — see `ui::caret`. Anything past
        // the edge was clipped by the draw, so finding one here means it is on
        // screen.
        let seen = (0..width).any(|x| {
            cells[(x, 0)].style().bg == Some(theme.accent) && cells[(x, 0)].symbol() == " "
        });
        assert!(seen, "nothing says where the next character lands: {row:?}");
        // It scrolled rather than cut: the prompt is still there, the END of
        // what was typed is what is shown, and the front is marked as elided.
        assert!(row.starts_with(':'), "{row:?}");
        assert!(
            row.contains('…'),
            "nothing says the line is scrolled: {row:?}"
        );
        assert!(
            row.contains(&typed[typed.len() - 8..]),
            "the last characters typed are off the row: {row:?}"
        );
    }

    #[test]
    fn the_popup_lists_offers_with_the_selection_first() {
        // A live pool: `:workspace` completes against the tab labels. It was
        // `:new` against entity types, which is neither a command nor a pool
        // any more — a renderer test should not be the last thing keeping a
        // deleted completion alive.
        let src = Sources {
            tabs: vec!["trader".into(), "team".into()],
            ..Sources::default()
        };
        let c = Completion::compute("workspace t", &src).expect("offers");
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
            lines.iter().any(|l| l.contains('▪')),
            "each offer carries its kind glyph: {lines:?}"
        );
    }

    /// A popup is drawn ON the body above the command line. Asking for one
    /// taller than the space above it used to be a ratatui panic, which in a
    /// full-screen app means the terminal is left in raw mode.
    #[test]
    fn a_popup_never_asks_for_more_room_than_there_is() {
        let src = Sources {
            tabs: (0..40).map(|i| format!("tab{i:02}")).collect(),
            ..Sources::default()
        };
        let c = Completion::compute("workspace ", &src).expect("offers");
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
        // The layout stays WITHIN the width it was given. Widening past it to
        // fit every entry was the old rule, and it traded one missing hint for
        // a drawer full of unreadable ones — every label truncated to `k12 → `,
        // a key with no meaning, which looks answered.
        let fits = |l: &DrawerLayout| l.cols * (l.col_w + GUTTER) <= 40 + GUTTER;
        assert!(fits(&short), "{short:?} overflows 40 columns");
        assert!(fits(&tall), "{tall:?} overflows 40 columns");
        // Whatever did not fit is COUNTED, never silently absent: a drawer
        // listing two thirds of the keys reads as "these are the keys".
        assert_eq!(
            drawer_overflow(&entries, 40, 6),
            entries.len() - short.cols * short.rows
        );
        assert!(
            drawer_overflow(&entries, 40, 12) < drawer_overflow(&entries, 40, 6),
            "a taller drawer hides fewer"
        );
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
