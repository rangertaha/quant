//! `quantui` — the operator console, as a library.
//!
//! A client, not an engine. It reads and writes through the control plane of a
//! running `quant serve`; nothing here can open the catalogue, the event store,
//! or the auth database, because the crate that knows how to do those things is
//! not a dependency (see Cargo.toml). The data sources that once read a
//! database or a stream directly are deleted; their replacement — plugin
//! processes speaking a point model over stdio — is designed but not built (see
//! `docs/planning/console-plugins.md`), and it keeps the same property: the
//! console talks to something else, it does not open storage itself.
//!
//! **Why a library at all**, for a crate whose product is a binary: without
//! one, `dead_code` cannot see `#[cfg(test)]` usage. Every item a module exposes
//! and only its own tests exercise reads as dead, which forces blanket
//! `allow(dead_code)` markers — and a blanket allow is a place a genuinely
//! unused item can hide. It also makes `cargo test -p quantui --lib` work, so a
//! filtered test run no longer has to name a binary target.
//!
//! **Know what that costs.** This block used to claim the lib makes the lint
//! "mean what it says again". It does the opposite, and the difference has
//! already hidden a real defect. For a library, `dead_code` treats every `pub`
//! item reachable from the crate root as live — nothing downstream has to exist
//! for that to hold — so making this a lib silenced the lint for the whole
//! public surface. It is the blanket allow it was written to avoid, spelled
//! differently.
//!
//! What that hid: the config editor computed a full map of click targets every
//! frame — tabs, buttons, the dropdown and its options — and the one caller
//! read a single field of it, so a config pane was mouse-dead from the day it
//! was placeable. The fields were `pub`, so nothing said a word. Narrowing two
//! of them to `pub(crate)` makes rustc name the defect outright.
//!
//! Measured, so the size of the gap is on record rather than a guess: making
//! `console` private and re-exporting what `main.rs` needs surfaces 98 distinct
//! dead-code warnings with tests compiled. Some are genuinely dead, some are
//! work built and not yet wired. Until that is triaged, treat "it compiles
//! without warnings" as saying nothing about whether a `pub` item is used.
//!
//! The binary is thin: `quantui` parses arguments and calls
//! [`console::layout::tiling::run`].

pub mod client;
pub mod console;
pub mod node;
pub mod term;

/// `v` held between `lo` and `hi`, whichever way round they arrive.
///
/// **Use this instead of [`Ord::clamp`]**, which PANICS when its `min` exceeds
/// its `max` — and `clippy.toml` refuses `Ord::clamp` so the choice is not left
/// to memory.
///
/// Three shipped crashes came from the same shape: a floor that is a literal
/// against a ceiling computed from the terminal or from the tree, with nothing
/// enforcing the ordering between them.
///
/// * `tile::resize_focused` — floor `MIN_PPT` against what one neighbour can
///   spare. Twenty-one panes in a split gives every one of them a weight below
///   the floor, so one keypress took the console down (8da416a).
/// * `chrome`'s completion popup — floor 12 against half the screen. A terminal
///   under 24 columns panicked inside the draw closure (7cb6455).
/// * `ui::slide_reveal` — `clamp(1, height)` with a height of zero.
///
/// Each was fixed by writing a guard and a comment at that one site, which
/// leaves the defence against the fourth as somebody remembering. Ordering the
/// bounds is what all three guards did; done here, once, it cannot be skipped.
///
/// Inverted bounds mean the range is empty, and `hi` wins: the ceiling is the
/// real constraint (there is nothing more to give) while the floor is a
/// preference. That is what each of the three hand-written guards chose.
pub fn clamped<T: Ord + Copy>(v: T, lo: T, hi: T) -> T {
    let lo = if lo < hi { lo } else { hi };
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

#[cfg(test)]
mod clamped_tests {
    use super::clamped;

    /// The one place `Ord::clamp` is allowed: proving the replacement agrees
    /// with it everywhere `clamp` itself is defined.
    #[allow(clippy::disallowed_methods)]
    #[test]
    fn clamped_matches_clamp_when_the_bounds_are_ordered() {
        for lo in 0i32..6 {
            for hi in lo..6 {
                for v in -2i32..8 {
                    assert_eq!(clamped(v, lo, hi), v.clamp(lo, hi), "v={v} {lo}..={hi}");
                }
            }
        }
    }

    /// And where `clamp` would panic, it answers — with the ceiling, because an
    /// empty range means there is nothing to give.
    #[test]
    fn inverted_bounds_yield_the_ceiling_rather_than_a_panic() {
        assert_eq!(
            clamped(70, 50, 47),
            47,
            "the neighbour had nothing to spare"
        );
        assert_eq!(clamped(0, 50, 47), 47);
        assert_eq!(clamped(30u16, 12, 0), 0, "a terminal with no room");
        assert_eq!(clamped(5usize, 1, 0), 0);
    }
}
