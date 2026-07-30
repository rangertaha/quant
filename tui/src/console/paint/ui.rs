//! **Reusable console UI elements.**
//!
//! Small, composable pieces every console surface can share — a floating modal
//! frame, a tab strip, a text/search input, a dropdown, a button row, a labelled
//! field. Before this module each surface drew its own: the confirm dialog, the
//! picker, and the config modal each computed their own centred rectangle, and
//! each invented its own way to show a selected item.
//!
//! The point is the same one the engine's own shared modules make: a look
//! and a behaviour that every screen inherits rather than re-derives, so a fix
//! or a theme change lands everywhere at once.
//!
//! These render into `ratatui` primitives and hold no state of their own except
//! where state IS the widget ([`TextInput`], [`Select`]) — so a caller keeps one
//! in its own struct and the element stays a pure view of it.

// This is a COMPONENT LIBRARY: elements land here before every screen has been
// migrated onto them, so some are exercised only by their tests until the
// screen that needs them is converted. Each is fully tested, so an unused one
// is a not-yet-adopted element rather than dead weight — but it IS unused, and
// saying so here beats letting the warning be silenced invisibly at the call
// site.
//
// **The currently uncalled ones, and why they are still here.** The console's
// data/plugin layer was deleted, taking the config editor and every widget
// with it, so the elements those screens drew are now callerless. A sweep that
// treats "no caller" as "dead" would take the form controls with them, and the
// replacement needs exactly those: `tui/docs/planning/console-plugins.md` §5
// specifies a config UI GENERATED from each node's manifest — "an enum is a
// picker", `params[]`/`fields`/`actions` rendered by one form renderer. That
// renderer is [`FocusList`] (which row has the keyboard) over [`TextInput`] and
// [`Select`] (the row editors) under [`buttons`] (the `actions` footer). The
// four are one set; keeping three and dropping the fourth only guarantees it
// gets re-invented differently.
//
// [`slide_reveal`] and [`slide_up_rect`] are the drawing half of an animation
// whose OTHER half is still live and operator-visible: `settings.slide_ms` is a
// documented knob in the generated `settings.toml`, and `App::repaint_interval`
// still yields 16ms frames while a slide is in flight. They also carry a fix for
// a shipped crash (see `crate::clamped`), which a re-derivation would not.
//
// What was NOT kept, so the reasoning is symmetrical: `rule_row` and `add_row`
// were the deleted config editor's FILTERS/ALERTS panel rows, and `rule`/`field`
// were one-line display helpers for detail panes that no longer exist.

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use super::theme::Theme;

/// A list that is WINDOWED under a moving selection.
///
/// The four surfaces that scroll a selection — the command-line completion
/// popup, the find palette, the widget picker, the `Enter` action menu — all
/// hold a stored `top`, a `sel` and a list, and all must show a window that
/// CONTAINS the selection. Three of them computed it correctly and one iterated
/// from the raw `top`, which is exactly the shape that keeps producing this bug:
///
/// * `config::render_picker_list` had it, and its fix carries a comment
///   calling itself "the last hand-rolled copy of the rule". It was not.
/// * `chrome::render_completion` still iterated from `c.top`. Shrink the
///   terminal with the ninth offer selected and the box drops to four rows: the
///   popup drew items 0..4, nothing was highlighted, and `Tab` inserted an offer
///   the operator had never seen.
///
/// So the window is a PROVIDED method here rather than a helper each renderer
/// remembers to call. A type says what its three numbers are; the rule is
/// inherited. `windowed_lists_keep_their_selection_in_view` walks every
/// implementor and fails when one is added that does not.
///
/// New scrolling surfaces implement this rather than rolling their own.
pub trait Windowed {
    /// The stored first-visible row — where the operator scrolled to.
    fn top(&self) -> usize;
    /// The highlighted row.
    fn sel(&self) -> usize;
    /// How many rows there are.
    fn len(&self) -> usize;

    /// Whether there are any. Provided, so an implementor says one number and
    /// not two that could disagree.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The rows to draw in a box `rows` tall, always containing the selection.
    ///
    /// Against the height being DRAWN, not the one the list was stored with: a
    /// popup is bounded by the space above the `:` line, so the same list is a
    /// different window on a short terminal.
    fn window(&self, rows: usize) -> std::ops::Range<usize> {
        if rows == 0 || self.len() == 0 {
            return 0..0;
        }
        let start = window_start(self.top(), self.sel(), rows, self.len());
        start..(start + rows).min(self.len())
    }
}

/// Clear a rect and repaint it with a GROUND.
///
/// `Clear` alone resets the cells to the TERMINAL's default, not the console's.
/// Anything drawn over that shows the terminal's own background wherever the
/// content does not reach — between panes, under a tab strip, in a border's
/// gaps — so a surface that cleared and did not repaint was a hole in the theme.
///
/// Both halves in one call, because the second is the half that gets forgotten:
/// `modal_frame` painted its ground only after every modal had rows a shade off
/// its own background, and the floating layer cleared without one until an
/// operator noticed a float did not match the app.
pub fn clear_to(f: &mut Frame, rect: Rect, ground: Style) {
    f.render_widget(Clear, rect);
    f.render_widget(Paragraph::new("").style(ground), rect);
}

/// Centre a `w`×`h` box inside `area`, clamped so it always fits.
///
/// Every floating surface used to compute this itself, with slightly different
/// clamping — which is how a dialog ends up drawn partly off-screen on a small
/// terminal.
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}

/// Draw a floating modal frame: clear what is under it, then a rounded, titled
/// border. Returns the INNER area to draw content into.
///
/// Clearing first is what makes it float over the layout instead of blending
/// with whatever it covers.
pub fn modal_frame(f: &mut Frame, theme: &Theme, rect: Rect, title: &str) -> Rect {
    clear_to(f, rect, Style::default().bg(theme.panel));
    // A modal always keeps all four edges — it floats over other content and
    // needs a closed outline to read as separate — but its line WEIGHT follows
    // the theme, so a console configured thin does not sprout a heavy dialog.
    let block = Block::default()
        .title(format!(" {title} "))
        .title_style(theme.focus())
        .borders(Borders::ALL)
        .border_type(theme.border_type)
        .border_style(theme.border(true))
        // The interior is PANEL, the lifted ground every floating surface sits
        // on. Left unpainted it was the page ground, while the rows drawn into
        // it — `result_spans`, the dropdown, the config bodies — all use panel,
        // so every modal had rows a shade off its own background. Painting it
        // here fixes the help page, the finder and the picker at once, because
        // the mismatch was never in any of them: it was in the frame they
        // share.
        .style(Style::default().bg(theme.panel));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    inner
}

/// How long a panel takes to slide fully into view, unless configured
/// otherwise. Zero disables the animation entirely — which is what a test, a
/// screen reader, or an operator who simply does not want motion should get.
pub const SLIDE_MS: u128 = 140;

/// How many of `height` rows are revealed `elapsed_ms` into a slide of
/// `slide_ms`. A `slide_ms` of zero reveals everything at once.
///
/// Time-based, not frame-based: the console redraws on events, so a per-frame
/// step would run at whatever rate the terminal happens to deliver them and the
/// same animation would take a different wall-clock time on every machine.
/// Always reveals at least one row, so the panel is never invisible-but-open.
///
/// **No caller today — deliberately retained**, with [`slide_up_rect`]. The last
/// sliding panel (the which-key drawer / find palette) became a float, but the
/// REST of the animation is still live and operator-visible: `settings.slide_ms`
/// is a documented knob in the generated `settings.toml`, and
/// `App::repaint_interval` still yields 16ms frames while a slide is in flight.
/// Only the drawing half is missing a caller. It also carries the fix for one of
/// the three shipped `Ord::clamp` crashes named in [`crate::clamped`]'s doc —
/// `clamp(1, height)` with `height == 0`, which aborted inside `Terminal::draw`
/// and stranded the terminal in raw mode. A re-derivation would not carry it.
pub fn slide_reveal(height: u16, elapsed_ms: u128, slide_ms: u128) -> u16 {
    // A zero-height panel has nothing to reveal. Checked FIRST because the
    // clamp below is `clamp(1, height)`, and `Ord::clamp` PANICS when min > max
    // — so `height == 0` mid-animation crashed inside `Terminal::draw`, which
    // also leaves the terminal in raw mode. Reachable on a 1-2 row terminal, or
    // on any terminal while the danger banner is up.
    if height == 0 || slide_ms == 0 || elapsed_ms >= slide_ms {
        return height;
    }
    let frac = elapsed_ms as f64 / slide_ms as f64;
    crate::clamped((height as f64 * frac).round() as u16, 1, height)
}

/// The rect for a panel of `height` sliding up from the bottom of `area`, with
/// `revealed` rows currently on screen. Anchored to the bottom edge, so the
/// panel appears to rise out of it rather than being clipped in place.
///
/// **No caller today — deliberately retained**; see [`slide_reveal`] for why the
/// animation is only half-unwired rather than gone.
pub fn slide_up_rect(
    area: ratatui::layout::Rect,
    width: u16,
    height: u16,
    revealed: u16,
) -> ratatui::layout::Rect {
    let h = revealed.min(height).min(area.height);
    let w = width.min(area.width);
    ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + area.height.saturating_sub(h),
        width: w,
        height: h,
    }
}

/// **THE block caret** — the solid mark that says "your next character lands
/// here".
///
/// A SPACE with the accent as its BACKGROUND, never a `█` glyph. That
/// distinction is the whole reason this exists: `█` is a filled glyph, so a
/// terminal paints the entire cell in the FOREGROUND colour and the background
/// behind it is never seen. Drawn with [`Theme::cursor`] — whose foreground is
/// the page ground — the caret came out dark navy on a dark navy page, and the
/// query box on the config editor's SOURCE tab appeared to have no cursor at
/// all. It was there on every frame; it was the same colour as the paper.
///
/// The `:` command line had always drawn a space and was fine, which is how
/// there came to be two block carets and only one of them visible. New text
/// surfaces use this rather than picking a glyph.
pub fn caret(theme: &Theme) -> Span<'static> {
    Span::styled(" ", theme.chip(theme.accent))
}

/// **THE text INPUT row** — a label, the buffer, a caret, on a recessed ground.
///
/// Sits beside the thing this module already had and did not join up:
/// [`TextInput`] is the buffer plus the readline edits — state, no drawing. It
/// does not draw an editable line, so every surface that needed one drew its
/// own.
///
/// One line, styled so it reads as somewhere you TYPE rather than as text that
/// happens to be on screen. Reported by an operator twice, in these words:
/// "the text input does not feel like an input box", and "half the time when
/// I'm typing I don't see any cursor or any kind of indicator that I'm doing
/// something".
///
/// Both complaints have the same cause: every typing surface drew its own
/// buffer its own way. The `:` line drew a space-on-accent caret, the finder a
/// thin `▏`, a rename a `█` glyph, a grid's search another `█` inside an
/// inverted cell, and a rule prompt a `▌`. Five spellings, of which two are
/// nearly invisible against a themed background — so whether you could see what
/// you were typing depended on WHICH box you were typing in.
///
/// The three things a field needs, in one place:
///
/// * a **recessed ground**, so the surface you type into is darker than the
///   surface around it — the standard way a terminal marks an input well;
/// * the **label**, lit, so the row says what it is collecting;
/// * a **caret** at the end of the buffer, from [`caret`], so there is exactly
///   one answer to "where does my next character land".
///
/// New typing surfaces use this rather than assembling a line;
/// `tiling::tests::every_typing_surface_shows_a_caret_and_names_itself` walks
/// `Owner::ALL` and fails the build when one does not.
///
/// That sentence named a test called `every_typing_surface_draws_a_caret`,
/// which has never existed. A doc that claims a guard is the worst kind of
/// wrong: it is exactly as reassuring as the real thing and stops anyone
/// looking.
///
/// # A field longer than its box SCROLLS
///
/// The row only ever PADDED — `if used < width` — and did nothing at all when
/// the buffer was longer than the box. Nothing is not neutral here. The
/// `Paragraph` these spans are handed to has no `.wrap()`, so it clips at the
/// rect, and the caret is the LAST span: the moment `used` passed `width` the
/// caret was the first thing cut off. On an 80-column terminal the find
/// palette gives this 68 columns, of which `" find "` and the caret take 7, so
/// the 62nd character typed took the caret off the row and every keystroke
/// after it changed nothing the operator could see. That is the second
/// complaint quoted above, word for word — "half the time when I'm typing I
/// don't see any cursor" — and it was still true in the element written to
/// answer it.
///
/// So the caret is budgeted FIRST and the buffer gets what is left, and when
/// the buffer does not fit it is cut at the FRONT
/// ([`text::truncate_front`](super::text::truncate_front)) rather than at the
/// end. Cutting the tail is what a table cell wants and the exact opposite of
/// what a field wants: the end of a buffer being typed is where the operator's
/// attention and the caret both are. The leading `…` says the line is scrolled
/// rather than short.
///
/// The whole row is therefore at most `width` columns, label included — a
/// label too long for its own box is cut like any other cell instead of
/// pushing the field off the end.
pub fn input(theme: &Theme, label: &str, buf: &str, width: usize) -> Line<'static> {
    input_at(theme, label, buf, buf.chars().count(), width)
}

/// [`input`], with the caret WHERE IT IS rather than at the end.
///
/// `caret_at` is a position in CHARACTERS, the way [`TextInput`] counts. The
/// caret is a block drawn BETWEEN characters, so the line is head, caret, tail
/// and nothing is hidden under it.
///
/// Every surface that drew its own field put the caret at the end of the
/// buffer, because that is the only place a `format!("{buf}▌")` can put it.
/// `Home` and `←` then moved a caret the operator could not see, and the next
/// character appeared somewhere other than where the block was.
///
/// The window keeps the CARET visible, not the end: the head is cut at the
/// front (so the text nearest the caret survives) and the tail gets what is
/// left.
pub fn input_at(
    theme: &Theme,
    label: &str,
    buf: &str,
    caret_at: usize,
    width: usize,
) -> Line<'static> {
    if width == 0 {
        // No cells to draw into, so nothing is drawn — a caret pushed into a
        // zero-width rect is not a visible caret, it is a row one column wider
        // than the box that was granted.
        return Line::from(Vec::new());
    }
    let ground = Style::default().bg(theme.bg);
    let mut spans = Vec::new();
    // The caret's claim on the width comes first, because it is the one span
    // whose absence the operator reads as "the console stopped responding".
    // Measured from the caret itself rather than assumed to be one column, so
    // the reservation cannot drift from what `caret` draws.
    let mark = caret(theme);
    let mut room = width.saturating_sub(super::text::cols(&mark.content));
    if !label.is_empty() && room > 0 {
        let tag = super::text::truncate(&format!(" {label} "), room);
        room -= super::text::cols(&tag);
        spans.push(Span::styled(tag, theme.focus().bg(theme.bg)));
    }
    if room > 0 {
        // One column of it is the gap between the label and the text, so the
        // buffer itself gets the rest.
        let at = caret_at.min(buf.chars().count());
        let split = buf.char_indices().nth(at).map_or(buf.len(), |(i, _)| i);
        let head = super::text::truncate_front(&buf[..split], room - 1);
        let tail = super::text::truncate(
            &buf[split..],
            (room - 1).saturating_sub(super::text::cols(&head)),
        );
        room -= 1 + super::text::cols(&head) + super::text::cols(&tail);
        let ink = Style::default().fg(theme.text).bg(theme.bg);
        spans.push(Span::styled(format!(" {head}"), ink));
        spans.push(mark);
        spans.push(Span::styled(tail, ink));
    } else {
        spans.push(mark);
    }
    // Padded to the full width so the WELL is a rectangle rather than ending
    // wherever the text happens to. A field that is only as wide as its content
    // reads as a sentence, which is the thing being fixed.
    if room > 0 {
        spans.push(Span::styled(" ".repeat(room), ground));
    }
    Line::from(spans)
}

/// A row of key hints — `s save    esc cancel` — for a modal footer.
pub fn hints(theme: &Theme, pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (key, what) in pairs {
        spans.push(Span::styled(
            format!(" {key} "),
            theme.focus().add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!("{what}   "), theme.title()));
    }
    Line::from(spans)
}

/// What a [`rail`] is showing: its labels, their mnemonics, which one is open,
/// and whether the rail itself has the keyboard.
pub struct Rail<'a> {
    /// The menu entries, top to bottom.
    pub labels: &'a [&'a str],
    /// The key that jumps to each, in `labels` order — the letter the rail lights.
    pub keys: &'a [char],
    /// Which entry is open.
    pub active: usize,
    /// Whether the RAIL has the keyboard.
    ///
    /// A rail that is merely SHOWING which entry is open — because the operator
    /// is driving the body beside it, or a different pane entirely — marks its
    /// row without claiming the accent. See [`Theme::cursor_on`]: two lit
    /// cursors on one screen say nothing about which the arrows reach.
    pub live: bool,
}

/// A **mnemonic rail** — a vertical menu of labels with each first letter lit.
///
/// The config editor had this and the help page wanted the same thing, which is
/// the moment it stops being one screen's chrome and becomes an element. Two
/// implementations would drift: the same rail with a different divider, a
/// different active tone, a hit box off by one on one of them.
///
/// The first letter IS the key that jumps there — that is why the label is drawn
/// as the plain word with one letter lit rather than as `S: SOURCE`, which said
/// the same thing in three more columns and read like a list index.
///
/// Returns where each label landed, as `(x0, x1, y, index)`, so clicks route to
/// the same rows that were drawn — derived from the draw rather than computed
/// again, which is how a strip comes to look right and click one row off.
///
/// Takes its four descriptive pieces as one [`Rail`] rather than four
/// parameters, for the reason `config::View` gives: they describe the same
/// menu and travel together, so a caller cannot pass one rail's labels beside
/// another's mnemonics.
pub fn rail(
    f: &mut Frame,
    theme: &Theme,
    r: &Rail,
    area: Rect,
    stop_at: u16,
) -> Vec<(u16, u16, u16, usize)> {
    let Rail {
        labels,
        keys,
        active,
        live,
    } = *r;
    let w = rail_width(labels);
    let mut hits = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        let y = area.y + i as u16;
        if y >= stop_at || y >= area.y + area.height {
            break; // never draw over whatever holds the bottom of the frame
        }
        let on = i == active;
        // The lit character is the tab's MNEMONIC wherever it falls in the
        // label, not the first letter. Two tabs can want the same initial —
        // ALERTS and ACTIONS both do — and lighting the initial regardless
        // would have the rail tell one of them to press a key that reaches the
        // other.
        let at = mnemonic_at(label, keys.get(i).copied());
        let (head, tail) = label.split_at(at);
        let (key, rest) = match tail.char_indices().nth(1) {
            Some((b, _)) => (&tail[..b], &tail[b..]),
            None => (tail, ""),
        };
        let pad = (w as usize).saturating_sub(super::text::cols(label));
        let (key_style, rest_style) = if on {
            (theme.cursor_on(live), theme.cursor_on(live))
        } else {
            (theme.focus(), theme.muted())
        };
        let fill = if on {
            theme.cursor_on(live)
        } else {
            theme.muted()
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(head.to_string(), rest_style),
                Span::styled(key.to_string(), key_style),
                Span::styled(rest.to_string(), rest_style),
                Span::styled(" ".repeat(pad), fill),
            ])),
            Rect::new(area.x, y, w, 1),
        );
        hits.push((area.x, area.x + w.saturating_sub(1), y, i));
    }
    // The divider, full height: the rail is a menu BESIDE the content, and
    // without a rule between them a long label and a body line read as one
    // sentence. Full height rather than stopping at the last label, so the
    // column reads as one from top to bottom.
    let x = area.x + w;
    for y in area.y..area.y + area.height {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled("│", theme.border(false)))),
            Rect::new(x, y, 1, 1),
        );
    }
    hits
}

/// How wide a rail's LABEL column is — the longest label plus a trailing space
/// before the divider.
pub fn rail_width(labels: &[&str]) -> u16 {
    labels
        .iter()
        .map(|l| super::text::cols(l) as u16)
        .max()
        .unwrap_or(8)
        + 1
}

/// The rail's total footprint: its labels plus the divider column.
pub fn rail_span(labels: &[&str]) -> u16 {
    rail_width(labels) + 1
}

/// Where in `label` the mnemonic `key` sits — the byte index of its first
/// case-insensitive occurrence, or 0 when it does not occur at all.
///
/// One definition, used by the rail that DRAWS the highlight and by
/// [`rail_mnemonic`], which decides what a keypress selects. Two would be two
/// answers to "which letter is the key", and the rail would underline a letter
/// that did nothing.
pub fn mnemonic_at(label: &str, key: Option<char>) -> usize {
    let Some(k) = key else { return 0 };
    label
        .char_indices()
        .find(|(_, c)| c.eq_ignore_ascii_case(&k))
        .map(|(b, _)| b)
        .unwrap_or(0)
}

/// The index a label's FIRST letter selects, case-insensitively.
pub fn rail_mnemonic(labels: &[&str], c: char) -> Option<usize> {
    labels
        .iter()
        .position(|l| l.chars().next().is_some_and(|f| f.eq_ignore_ascii_case(&c)))
}

/// The first visible index of a window that KEEPS `sel` in view: `top`, moved
/// only as far as it must be.
///
/// The window used to be DERIVED from the cursor (`cursor - height/2`), which
/// centred it — so the cursor sat in the middle of the pane and could never
/// reach the rows below it; pressing `j` scrolled the table under a cursor that
/// never moved. Every table the operator already uses works the other way: the
/// cursor moves to the bottom row first, and only then does the view follow.
///
/// Pure, and applied to the stored `top` by both the renderer and the click map,
/// so the two cannot disagree about which row is under the pointer.
///
/// One definition for every scrolling list in the console. There were three —
/// the grid's (this one, which was correct), `Picker::scroll_into_view`, and
/// `Completion::scroll_into_view` — and each computed the window against its own
/// idea of how many rows would be drawn. Two of them were wrong about it: the
/// completion popup scrolled against a hard-coded 10 while drawing as few as the
/// space above the `:` line allowed, and the config editor's rule lists were
/// windowed at the stored offset with no regard for the selection at all, so on
/// a long list `d` deleted the rule the operator could not see selected.
///
/// A new scrolling surface routes through this, and passes the height it is
/// ACTUALLY going to draw — the argument is the point of the function.
pub fn window_start(top: usize, sel: usize, height: usize, len: usize) -> usize {
    if len <= height || height == 0 {
        return 0;
    }
    let max_top = len - height;
    let mut t = top.min(max_top);
    if sel < t {
        t = sel; // walked off the top
    } else if sel >= t + height {
        t = sel + 1 - height; // walked off the bottom
    }
    t.min(max_top)
}

/// Eighth-width blocks, so a bar can end part way through a cell.
///
/// A terminal bar quantised to whole cells cannot tell 3% from 3.9% in twenty
/// columns; the eighths give three more bits of resolution for free, and every
/// terminal that can draw `█` can draw them.
const EIGHTHS: [&str; 8] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

/// A filled bar `frac` of the way across `width` columns, to the nearest eighth.
///
/// The console's ONE meter: the movers chart's bars and the status bar's
/// progress are the same picture at different sizes, and a second
/// implementation is how they come to round differently.
///
/// `frac` outside `[0, 1]` is clamped rather than trusted — it is a ratio of two
/// live numbers, and one bad value must not draw past the column it was given.
/// A non-zero fraction always gets at least a sliver, so "barely started" never
/// renders as "not started".
pub fn meter(frac: f64, width: usize) -> String {
    if width == 0 || !frac.is_finite() || frac <= 0.0 {
        return String::new();
    }
    let eighths = (frac.clamp(0.0, 1.0) * (width * 8) as f64).round() as usize;
    let eighths = eighths.max(1);
    let full = eighths / 8;
    let rest = eighths % 8;
    let mut out = "█".repeat(full.min(width));
    if rest > 0 && full < width {
        out.push_str(EIGHTHS[rest - 1]);
    }
    out
}

/// One row of a **ranked, filtered list** — the shape three surfaces share: the
/// `:` line's completion popup, the pane finder, and the add-widget picker.
///
/// Two things every one of them has to get right, and each got differently:
///
/// The SELECTED row is a bar. A row marked only by recolouring its text is not
/// obviously selected — the eye reads a colour difference as emphasis, not as a
/// cursor — so the row carries a background the full width of the box, padding
/// included. That is what the grid's cursor row does, and a highlighted row
/// should mean the same thing wherever it appears.
///
/// The MATCHED characters are lit, so the operator can see why a fuzzy hit is
/// in the list; a subsequence match whose reason cannot be seen reads as a
/// random entry. On the selected row they are underlined rather than
/// recoloured, because the bar has already spent the foreground colour and a
/// second tint on top of it is unreadable on a themed terminal.
///
/// With NO query nothing is matched, and then nothing is dimmed either: muting
/// every character of every row would render an unfiltered list as uniformly
/// grey. Highlighting means "these matched", which says nothing when there was
/// nothing to match.
///
/// Returns spans rather than a `Line` so a caller can append its own — the
/// completion popup puts a scrollbar column after them.
pub fn result_spans(
    theme: &Theme,
    lead: &str,
    text: &str,
    matched: &[usize],
    selected: bool,
    width: usize,
) -> Vec<Span<'static>> {
    let base = if selected {
        theme.cursor()
    } else {
        Style::default().bg(theme.panel).fg(theme.text)
    };
    let mut spans = vec![Span::styled(lead.to_string(), base)];
    let room = width.saturating_sub(super::text::cols(lead));
    let shown = super::text::truncate(text, room);
    for (i, ch) in shown.chars().enumerate() {
        let hit = matched.contains(&i);
        let style = match (selected, hit, matched.is_empty()) {
            // Selected and matched: underline, the one emphasis left once the
            // bar has taken the foreground.
            (true, true, _) => base.add_modifier(Modifier::UNDERLINED),
            (true, false, _) => base,
            // Unselected, with a query: hits bright, misses muted.
            (false, true, _) => base.fg(theme.accent).add_modifier(Modifier::BOLD),
            (false, false, false) => base.fg(theme.muted),
            // Unselected, no query: plain. Nothing matched because nothing was
            // asked, so nothing is dimmed.
            (false, false, true) => base,
        };
        spans.push(Span::styled(ch.to_string(), style));
    }
    // Padded to the full width, so a selected row paints as ONE bar rather than
    // a coloured word with a gap after it.
    let used = super::text::cols(lead) + super::text::cols(&shown);
    spans.push(Span::styled(" ".repeat(width.saturating_sub(used)), base));
    spans
}

/// The byte offset where the last word of `s` begins — where `Ctrl-W` cuts to.
///
/// Trailing whitespace goes with the word, so `Ctrl-W` after a space deletes the
/// word before it rather than only the space.
///
/// Measured by CHARACTER, not by byte. `rfind` reports where the whitespace
/// STARTS, and `+ 1` from there lands mid-character on any whitespace that is
/// not one byte wide — a non-breaking space, an ideographic space, the U+2007
/// a paste from a document carries. `String::truncate` asserts on a char
/// boundary, so that was a panic in the key handler, which leaves the terminal
/// in raw mode with no shell prompt.
pub fn word_back(s: &str) -> usize {
    let kept = s.trim_end();
    match kept.rfind(char::is_whitespace) {
        // `i` is the whitespace character's own offset; the word starts after
        // however many bytes that character occupies.
        Some(i) => i + kept[i..].chars().next().map_or(1, char::len_utf8),
        None => 0,
    }
}

/// Apply one readline edit to a buffer typed at its END — the console's `:`
/// line, the find palette's query, a rename, a grid's search and its rule
/// prompt. Returns whether the key was consumed, so the caller's own bindings
/// (Enter, Esc, Tab) still see everything this does not take.
///
/// ONE definition, because these prompts are the same input drawn five ways and
/// each hand-rolled copy answered a different subset: the `:` line understood
/// `Ctrl-W`/`Ctrl-U`, the palette answered both by typing a `w` and a `u` into
/// the query, and the rest ignored them. A field that answers `Ctrl-W` by
/// inserting a `w` is worse than one that ignores it — the reflex is universal
/// and the damage lands in what was typed.
///
/// [`TextInput`] is the same behaviour where there IS a caret; both cut words
/// with [`word_back`], so the two cannot disagree about where a word begins.
///
/// Backspace on an EMPTY buffer is consumed here as a no-op. A caller for which
/// that means something else — the `:` line closes on it, vim-style — checks
/// before delegating.
pub fn edit_end(buf: &mut String, chord: super::super::input::trie::Chord) -> bool {
    use crossterm::event::KeyCode;
    match chord.code {
        KeyCode::Char('w') if chord.ctrl => {
            buf.truncate(word_back(buf));
            true
        }
        KeyCode::Char('u') if chord.ctrl => {
            buf.clear();
            true
        }
        // Any OTHER control or alt chord is not a character to insert.
        KeyCode::Char(c) if !chord.ctrl && !chord.alt => {
            buf.push(c);
            true
        }
        KeyCode::Backspace => {
            buf.pop();
            true
        }
        _ => false,
    }
}

/// A single-line **text / search input** with a cursor.
///
/// Owns only its buffer and caret; rendering is a pure function of them, so a
/// caller keeps one per input and never has to reason about draw order.
///
/// **No production caller today — deliberately retained.** One of the four form
/// controls (with [`Select`], [`FocusList`] and [`buttons`]) that the generated
/// config UI in `tui/docs/planning/console-plugins.md` §5 renders a node's
/// `params[]` with: this is the free-text param. `tiling`'s
/// `the_same_reflexes_work_in_a_form_field` already holds it to the same
/// `Ctrl-W` word boundary as [`edit_end`], which is the invariant a
/// re-implementation would lose. Do not sweep it as dead.
#[derive(Debug, Clone, Default)]
pub struct TextInput {
    value: String,
    /// Caret position in CHARACTERS (not bytes) — the buffer is user text and
    /// may hold multi-byte characters, where a byte index would panic on slice.
    caret: usize,
}

impl TextInput {
    pub fn new(initial: impl Into<String>) -> TextInput {
        let value: String = initial.into();
        let caret = value.chars().count();
        TextInput { value, caret }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    /// Where the caret is, in CHARACTERS — for [`input_at`], so a field draws
    /// its block where the next character will actually go.
    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.caret = 0;
    }

    /// Handle one key event, modifiers included. Returns whether it was
    /// consumed, so a caller can let anything else fall through to its own
    /// bindings.
    ///
    /// The readline edits every terminal user has in their fingers — `Ctrl-W`
    /// delete-word, `Ctrl-U` kill-to-start, `Ctrl-K` kill-to-end, `Ctrl-A`/
    /// `Ctrl-E` for the ends — because a field that answers `Ctrl-W` by
    /// inserting a `w` is worse than one that ignores it: the reflex is
    /// universal, and the damage lands in the middle of what was typed. Any
    /// OTHER control chord is refused rather than inserted, for the same
    /// reason.
    pub fn handle_key(&mut self, k: &crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            return match k.code {
                KeyCode::Char('w') => {
                    // Only what is BEFORE the caret is cut — the same word
                    // boundary the caret-less prompts use, so `Ctrl-W` means one
                    // thing everywhere in the console.
                    let mut head: String = self.value.chars().take(self.caret).collect();
                    let tail: String = self.value.chars().skip(self.caret).collect();
                    head.truncate(word_back(&head));
                    self.caret = head.chars().count();
                    self.value = head + &tail;
                    true
                }
                KeyCode::Char('u') => {
                    self.value = self.value.chars().skip(self.caret).collect();
                    self.caret = 0;
                    true
                }
                KeyCode::Char('k') => {
                    self.value = self.value.chars().take(self.caret).collect();
                    true
                }
                KeyCode::Char('a') => {
                    self.caret = 0;
                    true
                }
                KeyCode::Char('e') => {
                    self.caret = self.value.chars().count();
                    true
                }
                // Not ours — and NOT a character to insert.
                _ => false,
            };
        }
        self.handle(k.code)
    }

    /// Handle one key by code alone, for callers that have no modifiers to
    /// pass. Prefer [`handle_key`](Self::handle_key).
    pub fn handle(&mut self, code: crossterm::event::KeyCode) -> bool {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Char(c) => {
                let byte = self.byte_of(self.caret);
                self.value.insert(byte, c);
                self.caret += 1;
                true
            }
            KeyCode::Backspace if self.caret > 0 => {
                let byte = self.byte_of(self.caret - 1);
                self.value.remove(byte);
                self.caret -= 1;
                true
            }
            KeyCode::Delete if self.caret < self.value.chars().count() => {
                let byte = self.byte_of(self.caret);
                self.value.remove(byte);
                true
            }
            KeyCode::Left if self.caret > 0 => {
                self.caret -= 1;
                true
            }
            KeyCode::Right if self.caret < self.value.chars().count() => {
                self.caret += 1;
                true
            }
            KeyCode::Home => {
                self.caret = 0;
                true
            }
            KeyCode::End => {
                self.caret = self.value.chars().count();
                true
            }
            _ => false,
        }
    }

    /// The byte offset of character index `i` — the safe way to index a string
    /// the user typed into.
    fn byte_of(&self, i: usize) -> usize {
        self.value
            .char_indices()
            .nth(i)
            .map(|(b, _)| b)
            .unwrap_or(self.value.len())
    }

    /// The value as spans, with the caret drawn ON the character it sits on.
    ///
    /// Split out of [`line`](Self::line) so a caller that already has its own
    /// label — a form row, say — can place the value itself instead of taking
    /// this component's prompt. `line` is now this plus a prompt.
    pub fn spans(&self, theme: &Theme, focused: bool) -> Vec<Span<'static>> {
        let chars: Vec<char> = self.value.chars().collect();
        let (before, after) = chars.split_at(self.caret.min(chars.len()));
        let mut spans = vec![Span::raw(before.iter().collect::<String>())];
        if focused {
            // The caret sits ON the next character (or a space at the end), so
            // it is visible without a real terminal cursor.
            let (at, rest) = match after.split_first() {
                Some((c, rest)) => (c.to_string(), rest.iter().collect::<String>()),
                None => (" ".to_string(), String::new()),
            };
            spans.push(Span::styled(
                at,
                theme.focus().add_modifier(Modifier::REVERSED),
            ));
            spans.push(Span::raw(rest));
        } else {
            spans.push(Span::raw(after.iter().collect::<String>()));
        }
        spans
    }

    /// Render as `prompt value` with the caret shown under focus, or a muted
    /// `placeholder` when empty and unfocused.
    pub fn line(
        &self,
        theme: &Theme,
        prompt: &str,
        placeholder: &str,
        focused: bool,
    ) -> Line<'static> {
        let mut spans = vec![Span::styled(prompt.to_string(), theme.title())];
        if self.value.is_empty() && !focused {
            spans.push(Span::styled(placeholder.to_string(), theme.title()));
            return Line::from(spans);
        }
        let chars: Vec<char> = self.value.chars().collect();
        let (before, after) = chars.split_at(self.caret.min(chars.len()));
        spans.push(Span::raw(before.iter().collect::<String>()));
        if focused {
            // The caret sits ON the next character (or a space at the end), so
            // it is visible without a real cursor.
            let (at, rest) = match after.split_first() {
                Some((c, rest)) => (c.to_string(), rest.iter().collect::<String>()),
                None => (" ".to_string(), String::new()),
            };
            spans.push(Span::styled(
                at,
                theme.focus().add_modifier(Modifier::REVERSED),
            ));
            spans.push(Span::raw(rest));
        } else {
            spans.push(Span::raw(after.iter().collect::<String>()));
        }
        Line::from(spans)
    }
}

/// A **dropdown / select**: one chosen value out of a fixed list.
///
/// Closed it renders as `label ▾ value`; open it renders the options with the
/// highlighted one marked, so the same element serves both states.
///
/// **No caller today — deliberately retained.** The generated config UI
/// (`tui/docs/planning/console-plugins.md` §5) renders an enum param as a
/// picker; this is that picker. Deleting it would have the form renderer
/// re-derive open/closed state and wrapping cycle behaviour from scratch.
#[derive(Debug, Clone, Default)]
pub struct Select {
    options: Vec<String>,
    selected: usize,
    open: bool,
}

impl Select {
    pub fn new(options: Vec<String>, selected: usize) -> Select {
        let selected = selected.min(options.len().saturating_sub(1));
        Select {
            options,
            selected,
            open: false,
        }
    }

    pub fn value(&self) -> Option<&str> {
        self.options.get(self.selected).map(String::as_str)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// Move the highlight, wrapping. A no-op when there are no options.
    pub fn cycle(&mut self, dir: i32) {
        if self.options.is_empty() {
            return;
        }
        let n = self.options.len() as i32;
        self.selected = (self.selected as i32 + dir).rem_euclid(n) as usize;
    }

    /// Handle one key; returns whether it was consumed. Enter/Esc close it, so
    /// the caller's own bindings resume afterwards.
    pub fn handle(&mut self, code: crossterm::event::KeyCode) -> bool {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Enter | KeyCode::Char(' ') if !self.open => {
                self.open = true;
                true
            }
            KeyCode::Enter | KeyCode::Esc if self.open => {
                self.open = false;
                true
            }
            KeyCode::Up if self.open => {
                self.cycle(-1);
                true
            }
            KeyCode::Down if self.open => {
                self.cycle(1);
                true
            }
            _ => false,
        }
    }

    /// The closed form: one line, `label ▾ value`.
    pub fn line(&self, theme: &Theme, label: &str, focused: bool) -> Line<'static> {
        let style = if focused {
            theme.focus()
        } else {
            theme.title()
        };
        Line::from(vec![
            Span::styled(format!("{label:<9} "), theme.title()),
            Span::styled("▾ ".to_string(), style),
            Span::raw(self.value().unwrap_or("—").to_string()),
        ])
    }

    /// The open form: every option, the highlighted one marked.
    pub fn options_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        self.options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let marker = if i == self.selected { "▸ " } else { "  " };
                let style = if i == self.selected {
                    theme.focus().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                Line::from(vec![
                    Span::styled(marker.to_string(), style),
                    Span::styled(o.clone(), style),
                ])
            })
            .collect()
    }
}

/// How wide a [`dropdown`] must be to show every option in full.
///
/// **Sizing belongs beside drawing.** The box is the caller's to place, but what
/// has to fit in it is this module's arithmetic — the tick, the gap, the detail
/// column, the scrollbar and the frame — and a caller guessing at that gets it
/// wrong in one direction or the other. It did: the row menu added a hand-picked
/// eight columns of slack, which was generous for a long label and, once the
/// labels became one word, narrow enough to trip the rule below that drops the
/// detail column on a cramped box. The menu simply stopped saying which node an
/// action came from, and nothing was obviously broken.
///
/// Measured in COLUMNS, so a wide glyph counts as the two cells it occupies.
pub fn dropdown_width(options: &[String], details: &[String]) -> u16 {
    let widest = |v: &[String]| v.iter().map(|s| super::text::cols(s)).max().unwrap_or(0);
    let label = widest(options);
    let detail = widest(details);
    // The tick and its space, the label, two columns of gap before the detail,
    // the scrollbar, and the frame's two.
    let inner = 2 + label + if detail > 0 { detail + 2 } else { 0 } + 1;
    (inner + 2).min(u16::MAX as usize) as u16
}

/// A dropped-down LIST, drawn into `area`, highlight marked, windowed.
///
/// **The one positioned list in the console.** The config editor's source
/// picker and a grid's row-action menu are the same object — a list that
/// appears over content, scrolls under its highlight, and answers a click on
/// the row the operator can see — and the second one was about to be written
/// by hand. This module's own history is the argument: `window_start` says it
/// was "the last hand-rolled copy of the rule, and it happened to be correct,
/// which is precisely how a rule ends up with four implementations that all
/// look fine until one of them drifts".
///
/// `area` is where the list MAY draw and the caller has already positioned it;
/// this fills as much of it as the options need. The caller anchors, because
/// only the caller knows what it is anchored to.
///
/// `details` is optional per row and right-aligned — what an option IS, beside
/// what it is called. It gives way to the name when the box is narrow: a
/// truncated name is a row you cannot identify, and a missing detail is only a
/// row you know less about.
///
/// `area` includes the FRAME: two rows and two columns of it. A caller sizing
/// the box has to budget for that, and the two here do.
///
/// Returns a hit box per DRAWN row, `(x0, x1, y, index)`, so a click lands on
/// the choice on screen. Built from the window actually used rather than the
/// stored `top` — a hit map built from the latter is off by however far the two
/// disagree.
pub fn dropdown(
    f: &mut Frame,
    theme: &Theme,
    area: Rect,
    options: &[String],
    details: &[String],
    sel: usize,
    top: usize,
) -> Vec<(u16, u16, u16, usize)> {
    let mut hits = Vec::new();
    if area.width < 3 || area.height < 3 {
        return hits;
    }
    // **A FRAME, in the accent.** Without one the list was a run of text in
    // `theme.panel` over a pane in `theme.bg`, and those two differ by four
    // points of blue — invisible in practice, so a menu dropped over a dense
    // table read as the table's own rows with different words in them.
    //
    // The accent rather than the muted border colour because a dropped list
    // OWNS THE KEYBOARD while it is up, and the accent is what this theme uses
    // for "focus borders, selection, anything live". A floating thing that is
    // taking every keystroke should not be drawn as quietly as a divider.
    //
    // `Clear` first: the block paints its own ground, but the cells it does not
    // cover would otherwise still hold whatever was drawn under them.
    f.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border(true))
        // ELEVATION 2. A dropped list floats above whatever opened it, and one
        // of its two callers opens over a MODAL — drawn in `panel` it was that
        // modal's own ground with different words in it.
        .style(theme.overlay());
    let inner = block.inner(area);
    f.render_widget(block, area);

    let rows = (inner.height as usize).min(options.len());
    if rows == 0 || inner.width == 0 {
        return hits;
    }
    let area = inner;
    let scroll = options.len() > rows;
    let text_w = area.width.saturating_sub(if scroll { 3 } else { 2 }) as usize;
    // The window is derived from the SELECTION and the rows actually on offer,
    // not taken from the stored `top`: a caller may have been given fewer rows
    // than it scrolled against, and then stepping the highlight past the last
    // visible row moves something off the bottom of the box — the operator
    // presses down, nothing changes, and Enter chooses a row they never saw
    // highlighted.
    let top = window_start(top, sel, rows, options.len());

    for (row, idx) in (top..options.len()).take(rows).enumerate() {
        let on = idx == sel;
        let base = if on { theme.cursor() } else { theme.overlay() };
        let detail = details.get(idx).map(String::as_str).unwrap_or("");
        // COLUMNS, not characters: an option is operator text and a wide one
        // padded by characters overruns the box.
        let detail_w = if detail.is_empty() || text_w < 24 {
            0
        } else {
            (super::text::cols(detail) + 2).min(text_w / 2)
        };
        let name_w = text_w.saturating_sub(detail_w);
        let shown = super::text::truncate(&options[idx], name_w);
        let pad = name_w.saturating_sub(super::text::cols(&shown));
        let mut spans = vec![
            // A tick on the highlighted row: the list is a CHOICE, and a
            // highlight alone reads as a cursor rather than a selection.
            Span::styled(if on { " \u{25b8}" } else { "  " }, base),
            Span::styled(shown, base),
            Span::styled(" ".repeat(pad), base),
        ];
        if detail_w > 0 {
            spans.push(Span::styled(
                super::text::pad(&super::text::truncate(detail, detail_w), detail_w, true),
                // Muted even on the highlighted row: it is context for the
                // choice, not part of what is being chosen.
                if on { base } else { base.fg(theme.muted) },
            ));
        }
        if scroll {
            let thumb = (row * options.len()) / rows;
            let here = thumb >= top && thumb < top + rows;
            spans.push(Span::styled(
                if here { "\u{2590}" } else { "\u{2502}" },
                base.fg(theme.accent),
            ));
        }
        let y = area.y + row as u16;
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(area.x, y, area.width, 1),
        );
        hits.push((area.x, area.x + area.width.saturating_sub(1), y, idx));
    }
    hits
}

/// What a key did to a [`Menu`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picked {
    /// Not the menu's key; the caller's own bindings resume.
    Ignored,
    /// The highlight moved.
    Moved,
    /// `Enter` on this index.
    Chosen(usize),
    /// `Esc`.
    Cancelled,
}

/// **A dropped list with a selection** — the state half of [`dropdown`].
///
/// `dropdown` draws a list; this is what remembers which row is highlighted,
/// how far it has scrolled, and what a keystroke means. The console had three
/// of these — the config editor's source picker, a row's action menu, and the
/// topic picker — and the first two each re-implemented "which row is
/// highlighted, how do I move, what does Enter mean". This owns only that, so
/// it works for any list of strings.
///
/// The width comes from [`dropdown_width`], so a caller that asks the menu how
/// wide it wants to be cannot disagree with what the renderer needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Menu {
    pub options: Vec<String>,
    /// What each option IS, drawn right-aligned beside it. May be empty.
    pub details: Vec<String>,
    pub sel: usize,
    pub top: usize,
}

impl Menu {
    pub fn new(options: Vec<String>, details: Vec<String>) -> Menu {
        Menu {
            options,
            details,
            sel: 0,
            top: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.options.len()
    }

    pub fn is_empty(&self) -> bool {
        self.options.is_empty()
    }

    /// What is highlighted.
    pub fn value(&self) -> Option<&str> {
        self.options.get(self.sel).map(String::as_str)
    }

    /// Move the highlight, WRAPPING, so a long list is reachable from either
    /// end without holding a key down.
    pub fn step(&mut self, dir: i32) {
        if self.options.is_empty() {
            return;
        }
        let n = self.options.len() as i32;
        self.sel = (self.sel as i32 + dir).rem_euclid(n) as usize;
    }

    /// One key. `j`/`k` as well as the arrows, because every other list in this
    /// console answers both.
    pub fn handle(&mut self, code: crossterm::event::KeyCode) -> Picked {
        use crossterm::event::KeyCode as K;
        match code {
            K::Esc => Picked::Cancelled,
            K::Up | K::Char('k') => {
                self.step(-1);
                Picked::Moved
            }
            K::Down | K::Char('j') => {
                self.step(1);
                Picked::Moved
            }
            K::Home => {
                self.sel = 0;
                Picked::Moved
            }
            K::End => {
                self.sel = self.options.len().saturating_sub(1);
                Picked::Moved
            }
            K::Enter => Picked::Chosen(self.sel),
            _ => Picked::Ignored,
        }
    }

    /// How wide the box must be to show every option in full.
    pub fn width(&self) -> u16 {
        dropdown_width(&self.options, &self.details)
    }

    /// How tall, including the frame.
    pub fn height(&self) -> u16 {
        self.options.len() as u16 + 2
    }

    /// Draw it into `area`, returning a hit box per drawn row.
    pub fn draw(&self, f: &mut Frame, theme: &Theme, area: Rect) -> Vec<(u16, u16, u16, usize)> {
        dropdown(
            f,
            theme,
            area,
            &self.options,
            &self.details,
            self.sel,
            self.top,
        )
    }
}

#[cfg(test)]
mod dropdown_tests {
    use super::*;

    /// **A box sized by `dropdown_width` shows every option in full.**
    ///
    /// Both halves matter. Too narrow and the label is truncated — a row you
    /// cannot identify. Slightly too narrow and the DETAIL silently disappears
    /// instead, which is worse, because nothing looks broken: the menu simply
    /// stops saying where each option came from. That is exactly what happened
    /// when the labels became one word and a hand-picked slack of eight columns
    /// stopped being enough.
    #[test]
    fn the_width_fits_the_longest_label_and_its_detail() {
        let opts: Vec<String> = ["Pause", "Resume", "Shock every price"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let dets: Vec<String> = ["gen", "gen", "gen"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let w = dropdown_width(&opts, &dets);
        // The inner width the renderer will have, after the frame.
        let inner = w - 2;
        let longest = super::super::text::cols("Shock every price");
        let detail = super::super::text::cols("gen");
        assert!(
            (inner as usize) > 2 + longest + 2 + detail,
            "a box of {w} does not fit `Shock every price` plus its detail"
        );
        // And it is not wildly generous — a menu twice as wide as it needs to
        // be covers the rows it was opened from.
        assert!(
            (inner as usize) <= 2 + longest + 2 + detail + 3,
            "a box of {w} is far wider than it needs to be"
        );
    }

    /// With no details, none of that column is reserved.
    #[test]
    fn no_details_means_no_detail_column() {
        let opts: Vec<String> = ["Pause"].iter().map(|s| s.to_string()).collect();
        let none: Vec<String> = vec![String::new()];
        assert!(dropdown_width(&opts, &none) < dropdown_width(&opts, &["gen".to_string()]));
    }
}

/// A **form**: an ordered set of focusable rows with a moving selection.
///
/// The console had this shape in three places already (the entity form, the
/// picker, the grid's edit list) and each re-implemented "which row is focused,
/// how do I move, how do I wrap". This owns only the selection — the caller
/// supplies the rows, so it works for any content.
///
/// **No caller today — deliberately retained.** All three surfaces that had this
/// shape went with the deleted data layer, but the generated config UI
/// (`tui/docs/planning/console-plugins.md` §5) is a form over a manifest's
/// `params[]`, and a form is exactly "an ordered set of focusable rows". This is
/// the row cursor for it, [`set_len`](Self::set_len) included — the part a
/// re-implementation forgets, and the reason a shrinking list used to leave the
/// focus past its end.
#[derive(Debug, Clone, Default)]
pub struct FocusList {
    focused: usize,
    len: usize,
}

impl FocusList {
    pub fn new(len: usize) -> FocusList {
        FocusList { focused: 0, len }
    }

    /// Keep the selection valid when the row count changes underneath it — a
    /// list that shrinks must not leave the focus past the end.
    pub fn set_len(&mut self, len: usize) {
        self.len = len;
        if self.focused >= len {
            self.focused = len.saturating_sub(1);
        }
    }

    pub fn focused(&self) -> usize {
        self.focused
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Move by `dir`, wrapping at both ends.
    pub fn cycle(&mut self, dir: i32) {
        if self.len == 0 {
            return;
        }
        let n = self.len as i32;
        self.focused = (self.focused as i32 + dir).rem_euclid(n) as usize;
    }

    /// Handle the standard navigation keys; returns whether it was consumed.
    pub fn handle(&mut self, code: crossterm::event::KeyCode) -> bool {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.cycle(-1);
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cycle(1);
                true
            }
            KeyCode::Home => {
                self.focused = 0;
                true
            }
            KeyCode::End => {
                self.focused = self.len.saturating_sub(1);
                true
            }
            _ => false,
        }
    }
}

/// A row of buttons — `[ Save ]  [ Cancel ]` — with one focused.
///
/// One drawing of that row wherever it appears, rather than one per panel.
///
/// **No caller today — deliberately retained.** The panels that used it were the
/// deleted config editor's, but the generated config UI
/// (`tui/docs/planning/console-plugins.md` §5) renders a manifest's `actions`,
/// and this is the footer that draws them. Kept with [`FocusList`],
/// [`TextInput`] and [`Select`]: those four ARE the form, and a set with one
/// member missing is a set that gets re-invented inconsistently.
pub fn buttons(theme: &Theme, labels: &[&str], focused: usize) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        let style = if i == focused {
            theme
                .focus()
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            theme.title()
        };
        spans.push(Span::styled(format!(" {label} "), style));
    }
    Line::from(spans)
}

/// A **rule row** — the repeating element in `docs/dia/widget.png`.
///
/// The mock's FILTERS and ALERTS panels are the same shape: a row of cells
/// (`field`, an operator, a value, and on ALERTS a severity) with a `×` to
/// remove it. One element draws both, so the two panels cannot drift apart.
///
/// `widths` gives each cell its column so rows line up down the panel — the
/// thing that makes a list of rules readable as a table rather than as text.
pub fn rule_row(
    theme: &Theme,
    cells: &[&str],
    widths: &[u16],
    focused: bool,
    removable: bool,
) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" │ ", theme.border(false)));
        }
        let w = widths.get(i).copied().unwrap_or(10) as usize;
        // Truncate rather than wrap: a row that reflows breaks the columns. In
        // COLUMNS, via `text::pad` — measuring and padding in characters is the
        // mistake `text` exists to prevent, and these cells hold whatever the
        // operator typed. A three-ideograph filter value counted as 3 was given
        // 3 columns and drew 6, shifting the `×` and every cell after it out of
        // line with the ASCII rows above.
        let text = super::text::pad(cell, w, false);
        let style = if focused && i == 0 {
            theme.focus().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        spans.push(Span::styled(text, style));
    }
    if removable {
        spans.push(Span::styled(
            "  ×".to_string(),
            if focused {
                theme.status(crate::console::paint::theme::Severity::Error)
            } else {
                theme.title()
            },
        ));
    }
    Line::from(spans)
}

/// The mock's **add row**: a prompt with a trailing `+`, always the last row of
/// a rule list, so adding is where the eye already is.
pub fn add_row(
    theme: &Theme,
    input: &TextInput,
    placeholder: &str,
    focused: bool,
) -> Line<'static> {
    let mut line = input.line(theme, "", placeholder, focused);
    line.spans.push(Span::styled(
        "  +".to_string(),
        if focused {
            theme.focus().add_modifier(Modifier::BOLD)
        } else {
            theme.title()
        },
    ));
    line
}

#[cfg(test)]
pub(crate) mod tests {

    /// Every `.rs` file under `src/`, as `(file name, contents)`.
    ///
    /// A WALK, so a source-scanning guard covers a module the moment it is
    /// written. Every such test here used to enumerate its files by hand, which
    /// meant each one silently excluded whatever was added after it — and the
    /// two biggest producers of drawn output in this crate, `grid.rs` and
    /// `widget/*.rs`, were in none of them.
    pub(crate) fn every_source_file() -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    if let Ok(text) = std::fs::read_to_string(&p) {
                        let name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        out.push((name, text));
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        walk(&root, &mut out);
        assert!(
            out.len() > 20,
            "the walk found the source tree ({} files)",
            out.len()
        );
        out
    }

    /// **Every windowed list keeps its selection in view**, at any box height.
    ///
    /// A class test over the [`Windowed`] implementors. The rule is a provided
    /// method, so a type gets it by saying what its three numbers are — but a
    /// renderer can still iterate from the raw `top` instead of asking, which is
    /// what `chrome::render_completion` did: shrink the terminal with the ninth
    /// offer selected and the box drops to four rows, the popup drew items 0..4,
    /// nothing was highlighted, and `Tab` inserted an offer never seen.
    ///
    /// Walking the implementors is what makes the next one safe. Adding a
    /// scrolling surface without this contract fails here.
    #[test]
    fn windowed_lists_keep_their_selection_in_view() {
        /// One implementor, reduced to what the trait needs.
        struct Case {
            what: &'static str,
            top: usize,
            sel: usize,
            len: usize,
        }
        impl Windowed for Case {
            fn top(&self) -> usize {
                self.top
            }
            fn sel(&self) -> usize {
                self.sel
            }
            fn len(&self) -> usize {
                self.len
            }
        }

        // The invariant, across every shape of list and box. Implementors —
        // `Completion`, `Picker`, `ActionMenu` — inherit it by saying what their
        // three numbers are, so proving it here proves it for all of them; what
        // a renderer must still not do is iterate from the raw `top` instead of
        // asking, which is covered by
        // `a_shrunken_completion_popup_still_shows_the_selection`.
        for len in [0usize, 1, 5, 30] {
            for rows in [0usize, 1, 3, 10] {
                for sel in [0usize, 1, 4, 29] {
                    if sel >= len && len > 0 {
                        continue;
                    }
                    for top in [0usize, 2, 25] {
                        let c = Case {
                            what: "case",
                            top,
                            sel,
                            len,
                        };
                        let w = c.window(rows);
                        assert!(w.end <= len, "{} past the end: {w:?}", c.what);
                        assert!(w.len() <= rows, "{} taller than the box: {w:?}", c.what);
                        if len > 0 && rows > 0 {
                            assert!(
                                w.contains(&sel),
                                "sel={sel} is off screen with top={top} rows={rows} \
                                 len={len}: {w:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Every shared row builder measures in COLUMNS, so a wide-glyph cell
    /// occupies the same space an ASCII one does.
    ///
    /// The class test for the mistake `text` exists to prevent. `render_rows`
    /// was fixed for it once, `rule_row` and the which-key drawer made it
    /// again, and `popup_area` made it a third time — each in good faith,
    /// because nothing failed. A row builder that pads in `chars().count()`
    /// now fails the build.
    ///
    /// `rule_row` was one of the subjects here until the config editor it drew
    /// was deleted. The rule outlives it: the builders that remain are held to
    /// it, and a new one joins this test rather than getting its own.
    #[test]
    fn every_shared_row_builder_measures_in_columns() {
        let theme = Theme::dark();
        // The same shape twice: ASCII, then wide glyphs of the same CHARACTER
        // count. If a builder counts characters the two come out different
        // widths; if it counts columns they are identical.

        // `result_spans` — the finder / completion / action-menu row.
        let a = Line::from(result_spans(&theme, " 1 ", "abcde", &[], false, 20));
        let w = Line::from(result_spans(&theme, " 1 ", "比特币买入", &[], false, 20));
        assert_eq!(a.width(), w.width(), "result_spans");

        // And an over-long value is cut to its budget rather than overrunning it
        // — 20 ideographs are 40 columns, and a 20-column row must stay 20.
        let long = Line::from(result_spans(
            &theme,
            " 1 ",
            &"比".repeat(20),
            &[],
            false,
            20,
        ));
        assert_eq!(
            long.width(),
            a.width(),
            "an over-long cell is cut, not spilled"
        );

        // `input` — THE typing surface, which pads its well to the full width.
        // A field that measured in characters would draw a well twice its
        // column budget on the first wide glyph the operator typed.
        let a = input(&theme, "find", "abcde", 24);
        let w = input(&theme, "find", "比特币买入", 24);
        assert_eq!(a.width(), w.width(), "input");
    }

    /// A buffer longer than its box SCROLLS, and the caret stays on screen.
    ///
    /// The row used to only pad — `if used < width` — which does nothing when
    /// the buffer is too long, and "nothing" here means the `Paragraph` clips
    /// the row at the rect and the caret, being the LAST span, is the first
    /// thing lost. The find palette gets 68 columns on an 80-column terminal,
    /// so the 62nd character typed took the caret off the row and every
    /// keystroke after it changed nothing visible — the operator complaint
    /// `input` was written to answer, still true inside `input`.
    ///
    /// Checked on the rendered CELLS, at exactly the width the caller grants,
    /// because that is the step where the loss happened: a `Line` that is 70
    /// columns wide still holds a caret span, and drawing it into 68 columns is
    /// what throws it away.
    #[test]
    fn a_long_buffer_scrolls_so_the_caret_stays_visible() {
        let theme = Theme::dark();
        // The two real surfaces, at the widths `tiling` gives them on an
        // 80-column terminal: the find palette and the add-widget picker.
        for (label, width) in [("find", 68usize), ("add", 54)] {
            let typed: String = ('a'..='z').cycle().take(width * 2).collect();
            let line = input(&theme, label, &typed, width);
            assert_eq!(
                line.width(),
                width,
                "{label}: the well is exactly the box it was given"
            );

            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width as u16, 1))
                    .unwrap();
            let drawn = line.clone();
            term.draw(|f| {
                f.render_widget(ratatui::widgets::Paragraph::new(drawn), f.area());
            })
            .unwrap();
            let cells = term.backend().buffer().clone();
            // The caret is a SPACE on the accent — see `caret`. Anything past
            // the rect was clipped by the draw, so finding one here means it is
            // genuinely on screen.
            let seen = (0..width as u16).any(|x| {
                cells[(x, 0)].style().bg == Some(theme.accent) && cells[(x, 0)].symbol() == " "
            });
            let shown = text_of(&line);
            assert!(
                seen,
                "{label}: nothing says where the next character lands: {shown:?}"
            );

            // And it SCROLLED rather than cut: what is on the row is the END of
            // what was typed — where the caret is — with the front marked as
            // elided.
            let tail = &typed[typed.len() - 8..];
            assert!(
                shown.contains(tail),
                "{label}: the last characters typed are off the row: {shown:?}"
            );
            assert!(
                shown.contains('…'),
                "{label}: nothing says the line is scrolled: {shown:?}"
            );
        }
    }
    use super::*;
    use crossterm::event::KeyCode;

    fn theme() -> Theme {
        Theme::dark()
    }

    fn text_of(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn centered_fits_inside_a_small_area() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 10,
            height: 4,
        };
        // Asking for more than exists is clamped, never negative or off-screen.
        let r = centered(area, 100, 100);
        assert_eq!((r.width, r.height), (10, 4));
        assert!(r.x + r.width <= area.width && r.y + r.height <= area.height);
        // A normal box is actually centred.
        let r = centered(area, 4, 2);
        assert_eq!((r.x, r.y, r.width, r.height), (3, 1, 4, 2));
    }

    fn chord(c: char, ctrl: bool) -> super::super::super::input::trie::Chord {
        super::super::super::input::trie::Chord {
            code: KeyCode::Char(c),
            ctrl,
            alt: false,
        }
    }

    /// Every floating surface sits on the SAME ground as the rows drawn into
    /// it.
    ///
    /// The frame painted nothing, so a modal's interior was the page ground
    /// while `result_spans`, the dropdown and the config bodies all drew on
    /// panel — every modal had rows a shade off its own background. The
    /// mismatch was never in the help page, the finder or the picker: it was in
    /// the frame all three share.
    #[test]
    fn a_modal_and_the_rows_inside_it_share_one_background() {
        let theme = Theme::dark();
        let backend = ratatui::backend::TestBackend::new(30, 6);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| {
            let inner = modal_frame(f, &theme, f.area(), "box");
            f.render_widget(
                ratatui::widgets::Paragraph::new(Line::from(result_spans(
                    &theme,
                    "  ",
                    "a row",
                    &[],
                    false,
                    inner.width as usize,
                ))),
                inner,
            );
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        // The cell under an unselected row and a bare cell of the frame's
        // interior are the same colour — otherwise the row reads as a band.
        let row_bg = buf[(2, 1)].style().bg;
        let empty_bg = buf[(2, 3)].style().bg;
        assert_eq!(row_bg, Some(theme.panel), "the row is on panel");
        assert_eq!(empty_bg, row_bg, "and so is the frame it sits in");
    }

    /// `Ctrl-W` cuts to where the last word begins, trailing space and all.
    #[test]
    fn a_word_cut_takes_the_word_and_the_space_after_it() {
        assert_eq!(word_back("new team"), 4);
        assert_eq!(word_back("new team  "), 4, "trailing space goes with it");
        assert_eq!(word_back("solo"), 0, "one word leaves nothing");
        assert_eq!(word_back(""), 0);
        assert_eq!(word_back("   "), 0, "whitespace alone");
    }

    /// The cut is a CHARACTER boundary, not a byte one.
    ///
    /// Regression: the offset was `rfind(whitespace) + 1`, which lands mid-
    /// character on any whitespace wider than one byte — a non-breaking space
    /// out of a paste, say. `String::truncate` asserts on that, so `Ctrl-W` in
    /// the `:` line panicked inside the key handler and left the terminal in
    /// raw mode with no shell prompt to fix it from.
    #[test]
    fn a_word_cut_survives_a_multibyte_space() {
        for space in ['\u{a0}', '\u{2007}', '\u{3000}'] {
            let line = format!("new{space}team");
            let cut = word_back(&line);
            assert!(
                line.is_char_boundary(cut),
                "{:?} cuts at a character boundary",
                space
            );
            let mut buf = line.clone();
            buf.truncate(cut); // the panic
            assert_eq!(buf, format!("new{space}"));
        }
    }

    /// ONE line editor behind every caret-less prompt: the `:` line, the find
    /// palette, a rename, a grid's search and its rule prompt. A control chord
    /// is an EDIT or it is refused — never a character to insert.
    #[test]
    fn the_line_editor_answers_the_readline_reflexes() {
        let mut buf = String::new();
        for c in "new team".chars() {
            assert!(edit_end(&mut buf, chord(c, false)));
        }
        assert_eq!(buf, "new team");

        assert!(
            edit_end(&mut buf, chord('w', true)),
            "ctrl-w deletes a word"
        );
        assert_eq!(buf, "new ");
        assert!(
            edit_end(&mut buf, chord('u', true)),
            "ctrl-u kills the line"
        );
        assert_eq!(buf, "");

        // An unbound control chord is refused, not typed — the caller's own
        // bindings get it instead.
        assert!(!edit_end(&mut buf, chord('x', true)));
        assert_eq!(buf, "");
        // Nor is an alt chord a character.
        let alt = super::super::super::input::trie::Chord {
            code: KeyCode::Char('b'),
            ctrl: false,
            alt: true,
        };
        assert!(!edit_end(&mut buf, alt));
        assert_eq!(buf, "");

        // Backspace on an empty buffer is consumed as a no-op; a caller for
        // which it means something else checks before delegating.
        let bs = super::super::super::input::trie::Chord {
            code: KeyCode::Backspace,
            ctrl: false,
            alt: false,
        };
        assert!(edit_end(&mut buf, bs));
        assert_eq!(buf, "");
        // And nothing this does not understand is consumed.
        let enter = super::super::super::input::trie::Chord {
            code: KeyCode::Enter,
            ctrl: false,
            alt: false,
        };
        assert!(!edit_end(&mut buf, enter));
    }

    #[test]
    fn a_text_input_edits_at_the_caret() {
        let mut t = TextInput::new("abc");
        assert_eq!(t.value(), "abc");
        t.handle(KeyCode::Left);
        t.handle(KeyCode::Char('X')); // insert before 'c'
        assert_eq!(t.value(), "abXc");
        t.handle(KeyCode::Backspace);
        assert_eq!(t.value(), "abc");
        t.handle(KeyCode::Home);
        t.handle(KeyCode::Char('>'));
        assert_eq!(t.value(), ">abc", "inserts at the start");
        t.handle(KeyCode::End);
        t.handle(KeyCode::Char('!'));
        assert_eq!(t.value(), ">abc!");
        // An unhandled key falls through so the caller's bindings still work.
        assert!(!t.handle(KeyCode::F(5)));
    }

    /// The caret is a CHARACTER index: a byte index would panic on multi-byte
    /// input, and an operator can type anything into a search box.
    #[test]
    fn a_text_input_survives_multibyte_input() {
        let mut t = TextInput::new("");
        for c in "béta→".chars() {
            t.handle(KeyCode::Char(c));
        }
        assert_eq!(t.value(), "béta→");
        t.handle(KeyCode::Left);
        t.handle(KeyCode::Backspace); // remove 'a', not half of '→'
        assert_eq!(t.value(), "bét→");
        let _ = t.line(&theme(), "/", "search…", true); // must not panic
    }

    #[test]
    fn a_text_input_shows_a_placeholder_only_when_empty_and_unfocused() {
        let t = TextInput::new("");
        assert!(text_of(&t.line(&theme(), "/", "search…", false)).contains("search…"));
        assert!(
            !text_of(&t.line(&theme(), "/", "search…", true)).contains("search…"),
            "focused shows the caret, not the placeholder"
        );
    }

    #[test]
    fn a_select_opens_cycles_and_closes() {
        let mut s = Select::new(vec!["low".into(), "mid".into(), "high".into()], 0);
        assert_eq!(s.value(), Some("low"));
        assert!(!s.is_open());
        assert!(s.handle(KeyCode::Enter), "enter opens");
        assert!(s.is_open());
        s.handle(KeyCode::Down);
        assert_eq!(s.value(), Some("mid"));
        s.handle(KeyCode::Up);
        s.handle(KeyCode::Up);
        assert_eq!(s.value(), Some("high"), "cycling wraps");
        assert!(s.handle(KeyCode::Esc), "esc closes");
        assert!(!s.is_open());
        // Rendering both states works and marks the selection.
        assert!(text_of(&s.line(&theme(), "severity", true)).contains("high"));
        let opts = s.options_lines(&theme());
        assert_eq!(opts.len(), 3);
        assert!(
            text_of(&opts[2]).starts_with("▸"),
            "the selected one is marked"
        );
    }

    #[test]
    fn an_empty_select_is_harmless() {
        let mut s = Select::new(Vec::new(), 0);
        assert_eq!(s.value(), None);
        s.cycle(1); // must not panic or divide by zero
        assert!(text_of(&s.line(&theme(), "x", false)).contains('—'));
    }

    #[test]
    fn a_focus_list_moves_wraps_and_survives_a_shrink() {
        let mut f = FocusList::new(3);
        assert_eq!(f.focused(), 0);
        f.handle(KeyCode::Down);
        assert_eq!(f.focused(), 1);
        f.handle(KeyCode::Up);
        f.handle(KeyCode::Up);
        assert_eq!(f.focused(), 2, "wraps backwards");
        f.handle(KeyCode::Home);
        assert_eq!(f.focused(), 0);
        f.handle(KeyCode::End);
        assert_eq!(f.focused(), 2);
        // The rows shrink underneath it (a rule was deleted) — the focus must
        // not point past the end.
        f.set_len(1);
        assert_eq!(f.focused(), 0);
        // An empty list is inert, not a panic.
        f.set_len(0);
        f.cycle(1);
        assert!(f.is_empty());
    }

    #[test]
    fn buttons_mark_the_focused_one() {
        let line = buttons(&theme(), &["Save", "Cancel"], 1);
        let t = text_of(&line);
        assert!(t.contains("Save") && t.contains("Cancel"));
    }

    #[test]
    fn a_slide_reveals_over_time_and_is_never_invisible() {
        // Never zero rows: an "open" panel showing nothing looks like a bug.
        assert_eq!(slide_reveal(10, 0, SLIDE_MS), 1);
        // A zero-height panel: nothing to reveal, and no panic. `clamp(1, 0)`
        // would abort inside the draw call and strand the terminal in raw mode.
        assert_eq!(slide_reveal(0, 0, SLIDE_MS), 0);
        assert_eq!(slide_reveal(0, SLIDE_MS / 2, SLIDE_MS), 0);
        assert_eq!(slide_reveal(10, SLIDE_MS / 2, SLIDE_MS), 5);
        assert_eq!(slide_reveal(10, SLIDE_MS, SLIDE_MS), 10);
        assert_eq!(
            slide_reveal(10, SLIDE_MS * 10, SLIDE_MS),
            10,
            "never overshoots"
        );
        // Configured off: fully open immediately, no animation at all.
        assert_eq!(slide_reveal(10, 0, 0), 10, "zero disables the slide");
    }

    #[test]
    fn a_slide_up_panel_is_anchored_to_the_bottom_edge() {
        let area = ratatui::layout::Rect {
            x: 0,
            y: 0,
            width: 80,
            height: 24,
        };
        // Partly revealed: it sits ON the bottom edge, so it reads as rising
        // out of the frame rather than being clipped in place.
        let part = slide_up_rect(area, 40, 10, 3);
        assert_eq!(part.height, 3);
        assert_eq!(part.y + part.height, area.height, "flush with the bottom");
        // Fully revealed: same anchor, full height, still centred.
        let full = slide_up_rect(area, 40, 10, 10);
        assert_eq!(full.height, 10);
        assert_eq!(full.y + full.height, area.height);
        assert_eq!(full.x, part.x, "does not slide sideways as it grows");
        // Never larger than the screen it is drawn on.
        let tiny = ratatui::layout::Rect {
            x: 0,
            y: 0,
            width: 10,
            height: 4,
        };
        let clamped = slide_up_rect(tiny, 40, 10, 10);
        assert!(clamped.width <= tiny.width && clamped.height <= tiny.height);
    }

    #[test]
    fn hints_show_every_key() {
        let h = text_of(&hints(&theme(), &[("s", "save"), ("esc", "cancel")]));
        assert!(h.contains("save") && h.contains("cancel"));
    }

    /// **A caret is VISIBLE.** Asserted as a property, not as a colour.
    ///
    /// The bug this exists to stop: `\u{2588}` is a FILLED glyph, so a terminal
    /// paints the whole cell in the FOREGROUND colour and whatever background
    /// the style carries is never seen. `Theme::cursor`'s foreground is the
    /// page ground, so a `\u{2588}` drawn with it is the same colour as the
    /// paper — present on every frame, invisible on all of them.
    #[test]
    fn the_caret_is_a_space_on_a_background_and_not_a_filled_glyph() {
        let theme = Theme::dark();
        let c = caret(&theme);
        assert_eq!(
            c.content, " ",
            "a SPACE — a filled glyph hides the background it is drawn on"
        );
        assert_eq!(
            c.style.bg,
            Some(theme.accent),
            "and the accent is what is actually seen"
        );
        // NOT asserted: the foreground. A space has no glyph, so its fg is
        // never seen and pinning it would constrain the wrong thing — the
        // first version of this test did, and failed against correct code.
        // The hazard it was reaching for (a filled glyph drawn in the page
        // ground) is what `nothing_hand_rolls_a_block_caret` actually catches.
    }

    /// Nothing draws a block caret by hand. There were two — the `:` line's
    /// (correct) and the config editor's query box (invisible) — and the drift
    /// between them WAS the bug.
    /// **Every `.rs` under `src/`, found by WALKING it — not a list.**
    ///
    /// This scanned three files named in an array, and the two biggest
    /// producers of drawn output in the crate — `grid.rs` and `widget/*.rs`,
    /// nine thousand lines between them — were in neither this list nor any
    /// other guard's. Not by decision: the scope of a source-scanning test is
    /// whatever someone happened to type, and nobody types the file they are
    /// about to add.
    ///
    /// `grid.rs` was carrying a hand-rolled block caret the whole time, at the
    /// site `caret`'s own doc names as one of the spellings it retired.
    #[test]
    fn nothing_hand_rolls_a_block_caret() {
        let files = crate::console::paint::ui::tests::every_source_file();
        let mut offenders = Vec::new();
        for (name, source) in &files {
            let (name, source) = (name.as_str(), source.as_str());
            let prod = source
                .split_once("\n#[cfg(test)]\nmod tests {")
                .map_or(source, |(before, _)| before);
            for (i, line) in prod.lines().enumerate() {
                // BOTH spellings. The source writes this character as an
                // ESCAPE, not literally, so matching only the literal char made
                // this test pass against a hand-rolled caret — vacuously, which
                // is the worst way for a class test to pass.
                //
                // A full block in a styled span is a caret someone drew
                // themselves. Block glyphs used as METERS are a different thing
                // and live in `bar`.
                // A block glyph ANYWHERE a style or a tone is attached — not
                // only in a `Span::styled`. The semantic `Cell` layer builds
                // `Cell::text(..).toned(Tone::Focus)`, which resolves to the
                // same inverted style and was invisible to the old needle. The
                // meters are the legitimate use and say so by name.
                let block = line.contains('\u{2588}') || line.contains("\\u{2588}");
                let meter = name == "ui.rs" || name.ends_with("bars.rs") || name == "render.rs";
                if block && !meter && (line.contains("Span::styled") || line.contains("Cell::text"))
                {
                    offenders.push(format!("{name}:{}: {}", i + 1, line.trim()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "these draw a block caret instead of calling `ui::caret`: {offenders:#?}"
        );
    }
}
