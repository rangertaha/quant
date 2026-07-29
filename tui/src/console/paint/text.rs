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

/// Cut to `max` COLUMNS, marking the cut with `…` so a truncated string never
/// reads as a complete one. A wide character is dropped whole rather than
/// leaving half of it (which the terminal cannot draw).
pub fn truncate(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if cols(s) <= max {
        return s.to_string();
    }
    // Room for the marker, which is itself one column.
    let budget = max - 1;
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = cols(ch.encode_utf8(&mut [0u8; 4]));
        if w + cw > budget {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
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
