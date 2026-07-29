//! **Text measured in terminal columns**, not in characters.
//!
//! A terminal lays text out in cells, and a CJK ideograph or an emoji occupies
//! TWO of them. Every width in the console used to be `chars().count()`, and
//! padding used `{:>w$}`, which counts the same way — so the error did not
//! cancel: a `symbol` column holding `比特币` was measured as 3, given 3
//! columns, and drew 6. Everything to its right shifted, the column window
//! over-committed its budget and clipped the rightmost column off the pane, and
//! a wide error message truncated to `max` characters still overran the status
//! bar and pushed the clock off it — the exact regression that bar has a test
//! for.
//!
//! One place, so a fix or a new caller cannot disagree with the rest. The
//! measurement is ratatui's own (`Span::width`), so what the console budgets
//! for is by construction what ratatui will draw.

use ratatui::text::Span;

/// How many terminal columns `s` occupies.
pub fn cols(s: &str) -> usize {
    Span::raw(s).width()
}

/// The marker that says a string was cut. One column, wherever it is used.
const CUT: char = '…';

/// Cut to `max` COLUMNS, marking the cut with `…` so a truncated string never
/// reads as a complete one. A wide character is dropped whole rather than
/// leaving half of it (which the terminal cannot draw).
///
/// The candidate is measured **as a whole string, marker included**, which is
/// how every caller's budget is measured. It used to add up PER-CHARACTER
/// widths, and those are a different number: [`cols`] is a fold that carries
/// context across characters, so `U+26A0 U+FE0F` — a warning sign followed by
/// the variation selector that asks for its emoji form — is ONE two-column
/// cluster, while the per-character sum is `1 + 0 = 1`. Cutting `⚠️ down` to 3
/// admitted the sign, the selector and a space as "2 columns", appended the
/// marker, and returned four columns for a three-column budget. [`pad`] and
/// [`center`] then saw a cut that already filled the cell, added no padding,
/// and the row ran one column long — the wide-message-pushes-the-clock-off-the-
/// status-bar regression this module was written to end, still live for exactly
/// the strings `chrome`'s status bar names (emoji), and invisible to tests
/// because CJK is the one case where the two ways of counting agree.
///
/// The loop stops at the budget rather than at the end of the input, so the
/// work is bounded by `max` — a terminal width — not by the length of `s`.
pub fn truncate(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if cols(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    // Bytes of `out` that still fit ONCE THE MARKER IS ON THE END. Kept as a
    // length rather than a width so the answer is the prefix itself, never a
    // width that has to be trusted a second time.
    let mut kept = 0;
    for ch in s.chars() {
        out.push(ch);
        out.push(CUT);
        let fits = cols(&out) <= max;
        out.pop();
        if !fits {
            break;
        }
        kept = out.len();
    }
    out.truncate(kept);
    out.push(CUT);
    out
}

/// Cut to the LAST `max` COLUMNS, marking the cut with a LEADING `…`.
///
/// [`truncate`]'s mirror, for the one place where the interesting end is the
/// far one: a text field being typed into. Cutting an input's TAIL hides what
/// the operator just typed and the caret with it, which is the whole reason
/// [`ui::input`](super::ui::input) scrolls instead — see its own note.
///
/// Measured the same way [`truncate`] is, whole-string with the marker
/// included, for the same reason.
pub fn truncate_front(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if cols(s) <= max {
        return s.to_string();
    }
    // Grow the visible tail from the END. `start` is where it begins, in bytes;
    // it only moves while the candidate — marker and all — still fits.
    let mut start = s.len();
    for (i, _) in s.char_indices().rev() {
        let cand = format!("{CUT}{}", &s[i..]);
        if cols(&cand) > max {
            break;
        }
        start = i;
    }
    format!("{CUT}{}", &s[start..])
}

/// Pad to `width` columns, left- or right-aligned. Longer input is truncated,
/// so a cell can never overrun the space the layout gave it.
/// Centre `s` in `width` COLUMNS, cutting it if it does not fit.
///
/// The odd column goes to the RIGHT, so a label that cannot be centred exactly
/// sits one column left of centre rather than one right — which keeps it lined
/// up with left-aligned text above it, and every caller so far has such text
/// above it.
pub fn center(s: &str, width: usize) -> String {
    let cut = truncate(s, width);
    let slack = width.saturating_sub(cols(&cut));
    let left = slack / 2;
    format!("{}{}{}", " ".repeat(left), cut, " ".repeat(slack - left))
}

pub fn pad(s: &str, width: usize, right: bool) -> String {
    let cut = truncate(s, width);
    let pad = width.saturating_sub(cols(&cut));
    if right {
        format!("{}{}", " ".repeat(pad), cut)
    } else {
        format!("{}{}", cut, " ".repeat(pad))
    }
}

#[cfg(test)]
mod tests {

    /// Centring is in COLUMNS, and the odd column goes right.
    #[test]
    fn center_measures_in_columns_and_leans_left() {
        assert_eq!(center("SAVE", 4), "SAVE");
        assert_eq!(center("SAVE", 8), "  SAVE  ");
        // Odd slack: one column left, two right — a label that cannot be
        // centred exactly lines up with left-aligned text above it.
        assert_eq!(center("SAVE", 7), " SAVE  ");
        assert_eq!(center("", 3), "   ");
        // Wide characters take two columns each, so this is already full.
        assert_eq!(center("状態", 4), "状態");
        assert_eq!(center("状態", 6), " 状態 ");
        // And it never overruns: too long is cut, with the marker.
        let cut = center("a very long label", 6);
        assert_eq!(super::cols(&cut), 6, "{cut:?}");
        assert!(cut.contains('…'), "{cut:?}");
    }
    use super::*;

    #[test]
    fn width_is_columns_not_characters() {
        assert_eq!(cols("abc"), 3);
        assert_eq!(cols("比特币"), 6, "three ideographs, six columns");
        assert_eq!(cols(""), 0);
        // A combining accent adds no column of its own.
        assert_eq!(cols("e\u{301}"), 1);
    }

    #[test]
    fn truncate_counts_columns_and_never_splits_a_wide_char() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc", "short enough is untouched");
        assert_eq!(truncate("anything", 0), "");
        // 4 columns: the marker takes 1, leaving 3 — which fits ONE ideograph
        // (2 columns), not one and a half.
        let cut = truncate("比特币", 4);
        assert_eq!(cut, "比…");
        assert!(cols(&cut) <= 4, "and it fits the budget: {cut}");
    }

    /// A cut string fits its budget even when the input is a CLUSTER, not a
    /// character.
    ///
    /// The case CJK cannot catch. `cols` is a fold with context: `⚠` is one
    /// column and `U+FE0F` is zero, but `⚠️` — the two together — is one
    /// two-column emoji cluster. A fit loop that adds up per-character widths
    /// therefore admits two columns' worth of glyph for one column of budget,
    /// and the marker it appends pushes the result past `max`. For CJK the two
    /// counts agree, which is why every other test here passes on the broken
    /// version.
    ///
    /// Asserted as "never wider than asked" over a spread of budgets rather
    /// than as one expected string: the guarantee callers rely on is the
    /// budget, and `pad`/`center` compute their padding from it.
    #[test]
    fn a_cut_cluster_still_fits_the_budget() {
        for s in ["⚠️ down", "⚠️⚠️⚠️", "🇯🇵 tokyo", "e\u{301}\u{301}xceeded"] {
            for max in 1..=cols(s) {
                let cut = truncate(s, max);
                assert!(
                    cols(&cut) <= max,
                    "truncate({s:?}, {max}) = {cut:?} is {} columns",
                    cols(&cut)
                );
                // And what it fed the padders lines up with the cell they were
                // asked for — the overrun's actual symptom.
                assert_eq!(cols(&pad(s, max, false)), max, "pad({s:?}, {max})");
                assert_eq!(cols(&center(s, max)), max, "center({s:?}, {max})");
            }
        }
        // The specific report: three columns, and the warning sign is kept
        // whole with its selector rather than being counted as one column.
        assert_eq!(truncate("⚠️ down", 3), "⚠️…");
    }

    /// Cutting from the FRONT keeps the far end and marks the near one.
    #[test]
    fn truncate_front_keeps_the_end_and_marks_the_cut() {
        assert_eq!(truncate_front("abcdef", 4), "…def");
        assert_eq!(truncate_front("abc", 4), "abc", "short enough is untouched");
        assert_eq!(truncate_front("anything", 0), "");
        // The marker alone is the smallest honest answer.
        assert_eq!(truncate_front("abc", 1), "…");
        // Columns, not characters, and never half a wide glyph: 4 columns are
        // the marker plus ONE ideograph.
        assert_eq!(truncate_front("比特币", 4), "…币");
        // Clusters here too.
        for max in 1..=cols("⚠️ down") {
            let cut = truncate_front("⚠️ down", max);
            assert!(cols(&cut) <= max, "{cut:?} is {} columns", cols(&cut));
        }
    }

    #[test]
    fn pad_fills_to_the_column_width_either_way() {
        assert_eq!(pad("ab", 5, false), "ab   ");
        assert_eq!(pad("ab", 5, true), "   ab");
        // A wide string is padded by COLUMNS, so the cell lines up.
        assert_eq!(cols(&pad("比", 5, false)), 5);
        assert_eq!(cols(&pad("比特币", 5, true)), 5);
        // And a cell can never overrun its column.
        assert_eq!(cols(&pad("比特币", 4, false)), 4);
    }
}
