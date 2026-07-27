//! A **crypto market bar graph** — a diverging movers board, generated.
//!
//! ```text
//! ASSET     24H CHANGE            PRICE      MOVE
//! AVAX-USD          │████████▎    35.58    +4.65%
//! ADA-USD           │███████▉    0.47032   +4.52%
//! SOL-USD           │██████▉      146.60   +3.97%
//! ETH-USD           │█▏          3462.35   +0.65%
//! DOGE-USD      ████│            0.11720   -2.34%
//! BNB-USD    ███████│             564.65   -4.62%
//! BTC-USD ██████████│           59074.15   -5.99%
//! ```
//!
//! A movers board: the assets sorted by how far they have moved from their
//! session open, best at the top, the bar growing out of a centre axis — right
//! for a gainer, left for a loser. Bars are drawn against the largest move on
//! screen, so the board always uses its full width; a chart scaled to a fixed
//! percentage would be a row of stubs on a quiet day and clipped on a violent
//! one.
//!
//! It needs no server: like [`super::mock`] it walks its own prices from a seed,
//! so the console has something moving to look at with nothing running. The walk
//! is deterministic — the same seed replays the same series, so a test can
//! assert on it.
//!
//! It is a **grid widget** like every other, so the substrate's search, filters,
//! highlight rules, alerts and config editor all work on it. The bar is a column
//! like any other; what makes it a chart is that its text is drawn to a width
//! rather than read.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::console::grid::{Column, Grid, GridCell, GridRow};

use super::*;

/// How often the prices move.
pub const TICK: std::time::Duration = std::time::Duration::from_millis(1000);

/// The board's instruments and their session opens — plausible levels, so the
/// bars are not all the same magnitude and the price column has to align real
/// numbers of different widths.
const ASSETS: [(&str, f64); 8] = [
    ("BTC-USD", 62_840.0),
    ("ETH-USD", 3_440.0),
    ("SOL-USD", 141.0),
    ("BNB-USD", 592.0),
    ("XRP-USD", 0.62),
    ("ADA-USD", 0.45),
    ("DOGE-USD", 0.12),
    ("AVAX-USD", 34.0),
];

/// The widest a bar is drawn, and the narrowest it is worth drawing. The pane
/// decides between them — a chart that ignored its width either wasted two
/// thirds of a wide pane or overran a narrow one.
const BAR_MAX: usize = 32;
const BAR_MIN: usize = 6;

/// Eighth-width blocks, so a bar can end part way through a cell.
///
/// A terminal bar chart quantised to whole cells cannot tell 3% from 3.9% in a
/// twenty-column pane; the eighths give it three more bits of resolution for
/// free, and every terminal that can draw `█` can draw them.
const EIGHTHS: [&str; 8] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

/// A bar `frac` of the way across `width` columns, to the nearest eighth.
///
/// `frac` outside `[0, 1]` is clamped rather than trusted: it is a ratio of two
/// live numbers, and one bad tick must not draw past the column it was given.
/// A non-zero move always gets at least a sliver, so an asset that moved is
/// never drawn as one that did not.
fn bar(frac: f64, width: usize) -> String {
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

/// The axis a diverging bar grows out of.
const AXIS: &str = "│";

/// One row of a **diverging** bar: gainers grow right of a centre axis, losers
/// left, each `frac` of the way across `half` columns.
///
/// Diverging rather than left-anchored because the board is sorted best to
/// worst. Anchored left, a bar's LENGTH was `|change|` while its POSITION was
/// the signed change, so the biggest loser drew the longest bar at the bottom
/// of the board and the lengths did not run downhill with the rows — a chart
/// whose two dimensions disagreed about what it was ranking.
///
/// Every row is padded to the same total width, so the axis lines up down the
/// column whatever each row drew.
///
/// The losing side is drawn in whole cells. The eighths grow from the LEFT edge
/// of a cell, which is right for a bar extending rightward and wrong for one
/// extending leftward — and Unicode has no matching right-anchored set to pair
/// them with, so a partial cell there would draw a gap where the bar should
/// meet the axis.
fn diverging_bar(frac: f64, rising: bool, half: usize) -> String {
    if half == 0 {
        return String::new();
    }
    if rising {
        let b = bar(frac, half);
        let pad = half.saturating_sub(super::super::text::cols(&b));
        format!("{}{AXIS}{}{}", " ".repeat(half), b, " ".repeat(pad))
    } else {
        // Whole cells, and at least one for any move at all.
        let cells = if frac.is_finite() && frac > 0.0 {
            ((frac.clamp(0.0, 1.0) * half as f64).round() as usize).clamp(1, half)
        } else {
            0
        };
        format!(
            "{}{}{AXIS}{}",
            " ".repeat(half - cells),
            "█".repeat(cells),
            " ".repeat(half)
        )
    }
}

/// One instrument's live state.
#[derive(Debug, Clone)]
struct Mover {
    symbol: &'static str,
    /// Where the session started — the bar is measured from here.
    open: f64,
    last: f64,
}

impl Mover {
    /// Percent moved from the open. The number the board is sorted and drawn by.
    fn change(&self) -> f64 {
        if self.open == 0.0 {
            return 0.0;
        }
        (self.last - self.open) / self.open * 100.0
    }
    fn rising(&self) -> bool {
        self.last >= self.open
    }
}

pub struct BarsWidget {
    grid: Grid,
    movers: Vec<Mover>,
    rng: Lcg,
    /// Columns the pane last offered, so the bar can be sized to it.
    width: u16,
}

impl BarsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> BarsWidget {
        let seed = config
            .get("seed")
            .and_then(Value::as_u64)
            .unwrap_or(0xBA25_1234);
        let mut w = BarsWidget {
            grid: Grid::from_config(config),
            movers: ASSETS
                .iter()
                .map(|(symbol, open)| Mover {
                    symbol,
                    open: *open,
                    last: *open,
                })
                .collect(),
            rng: Lcg::new(seed),
            width: 0,
        };
        // Open the board already spread, then walk it forward. Started flat it
        // would draw eight assets that had each moved exactly nothing — a
        // market that has never once existed, and a first paint that reads as
        // broken rather than calm.
        for i in 0..w.movers.len() {
            let offset = (w.rng.next_unit() - 0.5) * 0.12; // ±6% of the open
            w.movers[i].last = w.movers[i].open * (1.0 + offset);
        }
        for _ in 0..24 {
            w.step();
        }
        w
    }

    /// Move every price one bounded step.
    fn step(&mut self) {
        for i in 0..self.movers.len() {
            let m = &self.movers[i];
            // ±0.4% of the level per tick: enough to see the board move, small
            // enough that the walk stays plausible over a long session.
            let drift = (self.rng.next_unit() - 0.5) * 0.008 * m.last;
            let next = (m.last + drift).max(m.open * 0.5);
            self.movers[i].last = next;
        }
    }

    /// How many columns EACH SIDE of the axis gets, given the pane.
    ///
    /// The other three columns need roughly 30; what is left is split between
    /// the two halves, within bounds — so a wide pane spends its room on
    /// resolution and a narrow one still draws a legible stub.
    fn bar_half(&self) -> usize {
        ((self.width as usize).saturating_sub(30) / 2).clamp(BAR_MIN, BAR_MAX)
    }

    /// Columns + rows for the grid (pure).
    pub(crate) fn data(&self) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("asset", "asset", Align::Left),
            gcol("change", "24h change", Align::Left),
            gcol("price", "price", Align::Right),
            gcol("move", "move", Align::Right),
        ];
        // Biggest mover first. Sorted by SIGNED change rather than magnitude, so
        // the board reads top-to-bottom as best to worst — which is the question
        // a movers board is asked.
        let mut sorted: Vec<&Mover> = self.movers.iter().collect();
        sorted.sort_by(|a, b| {
            b.change()
                .partial_cmp(&a.change())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        // Scaled to the biggest move ON SCREEN, so the board always fills its
        // width. Guarded against a flat market, where every move is zero and the
        // ratio would be 0/0.
        let peak = sorted
            .iter()
            .map(|m| m.change().abs())
            .fold(0.0f64, f64::max);
        let half = self.bar_half();
        let rows = sorted
            .iter()
            .map(|m| {
                let change = m.change();
                let rising = m.rising();
                let tone = if rising { Tone::Ok } else { Tone::Danger };
                let frac = if peak > 0.0 { change.abs() / peak } else { 0.0 };
                GridRow {
                    // The SYMBOL is the identity: the board reorders itself
                    // every tick, so a positional key would slide a different
                    // asset under the cursor once a second.
                    key: m.symbol.to_string(),
                    cells: vec![
                        GridCell::text(m.symbol),
                        GridCell::text(diverging_bar(frac, rising, half)).toned(tone),
                        // The bar's LENGTH is presentation; the value behind it
                        // is the move, so a rule like `change lt 0` compares
                        // what the operator can see rather than a string of
                        // block characters.
                        GridCell::text(money(m.last)).valued(m.last),
                        GridCell::text(format!("{change:+.2}%"))
                            .valued(change)
                            .toned(tone),
                    ],
                }
            })
            .collect();
        (columns, rows)
    }
}

/// A price with a sensible number of places for its magnitude — a sub-dollar
/// asset needs more precision than a five-figure one.
fn money(v: f64) -> String {
    if v >= 100.0 {
        format!("{v:.2}")
    } else if v >= 1.0 {
        format!("{v:.3}")
    } else {
        format!("{v:.5}")
    }
}

impl Widget for BarsWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 34,
            min_h: 3,
        }
    }

    /// None: it generates its own data, so it works with nothing running.
    fn data_needs(&self) -> Vec<DataKey> {
        Vec::new()
    }

    fn view(&self, _snap: &Snapshot) -> Vec<Row> {
        let (columns, rows) = self.data();
        self.grid.render(&columns, &rows)
    }

    /// The bar is sized to the pane, so the widget has to know how wide it is.
    fn on_area(&mut self, w: u16, h: u16) {
        self.width = w;
        self.grid.set_area(w, h);
    }

    fn tick_interval(&self) -> Option<std::time::Duration> {
        Some(TICK)
    }

    fn on_tick(&mut self) {
        self.step();
    }

    /// Generated data is not money-path data.
    fn data_mode(&self, _snap: &Snapshot) -> DataMode {
        DataMode::Testing
    }

    fn grid(&self) -> Option<&crate::console::grid::Grid> {
        Some(&self.grid)
    }
    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
    fn grid_data(&self, _snap: &Snapshot) -> Option<(Vec<Column>, Vec<GridRow>)> {
        Some(self.data())
    }
    fn grid_source(&self) -> String {
        "bars".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widget() -> BarsWidget {
        let mut w = BarsWidget::new(&BTreeMap::new());
        w.on_area(80, 12);
        w
    }

    /// A bar is a length, and the eighths are what make a short one readable.
    #[test]
    fn a_bar_is_drawn_to_the_nearest_eighth_of_a_cell() {
        assert_eq!(bar(1.0, 4), "████");
        assert_eq!(bar(0.5, 4), "██");
        assert_eq!(bar(0.0, 4), "", "nothing moved, nothing drawn");
        // A part cell rather than a rounded-away one.
        assert_eq!(bar(0.25, 2), "▌");
        // A move too small for a whole eighth still gets a sliver: an asset
        // that moved must never be drawn as one that did not.
        assert!(!bar(0.0001, 8).is_empty());
        // Never wider than the column it was given, whatever it is handed.
        for frac in [1.5, 100.0, f64::INFINITY, f64::NAN, -1.0] {
            assert!(
                super::super::super::text::cols(&bar(frac, 6)) <= 6,
                "{frac} overran the column"
            );
        }
        assert_eq!(bar(1.0, 0), "", "no room, no bar");
    }

    /// A diverging bar: gainers right of the axis, losers left, every row the
    /// same total width so the axis lines up down the column.
    #[test]
    fn the_bar_diverges_from_a_centred_axis() {
        // A full-length riser fills the right half and nothing else.
        assert_eq!(diverging_bar(1.0, true, 3), "   │███");
        // A full-length faller fills the left half, meeting the axis.
        assert_eq!(diverging_bar(1.0, false, 3), "███│   ");
        // Nothing moved: the axis alone, still the full width.
        assert_eq!(diverging_bar(0.0, true, 3), "   │   ");
        assert_eq!(diverging_bar(0.0, false, 3), "   │   ");
        // A faller too small for a whole cell still shows, and meets the axis.
        let sliver = diverging_bar(0.01, false, 4);
        assert!(sliver.ends_with(&format!("█{AXIS}    ")), "{sliver:?}");
        // Every row is the same width whatever it drew, or the axis wanders.
        let w = super::super::super::text::cols(&diverging_bar(1.0, true, 5));
        for (frac, up) in [(0.0, true), (0.3, true), (1.0, false), (0.7, false)] {
            assert_eq!(
                super::super::super::text::cols(&diverging_bar(frac, up, 5)),
                w,
                "{frac}/{up} is a different width"
            );
        }
        assert_eq!(diverging_bar(1.0, true, 0), "", "no room, no bar");
    }

    /// The board is scaled to the biggest mover on screen, so it always uses
    /// its width — a fixed scale is a row of stubs on a quiet day. And it is
    /// sorted best to worst, which the diverging axis is what makes readable.
    #[test]
    fn the_board_is_sorted_best_to_worst_and_scaled_to_its_biggest_mover() {
        let w = widget();
        let (_, rows) = w.data();
        assert_eq!(rows.len(), ASSETS.len());

        let moves: Vec<f64> = rows
            .iter()
            .map(|r| r.cells[3].num.expect("the move is a number"))
            .collect();
        for pair in moves.windows(2) {
            assert!(pair[0] >= pair[1], "sorted best to worst: {moves:?}");
        }
        // The biggest move by MAGNITUDE reaches the end of its half — that is
        // what "scaled to the biggest mover" means. It is at one end of the
        // board or the other, since the rows run from best to worst.
        let half = w.bar_half();
        let widest = |i: usize| {
            let bar = &rows[i].cells[1].text;
            let blocks = bar.chars().filter(|c| *c == '█').count();
            blocks
        };
        let ends = widest(0).max(widest(rows.len() - 1));
        assert_eq!(ends, half, "the biggest mover fills its half");
    }

    /// Direction is the bar's COLOUR, not a glyph — and the number beside it
    /// carries the value, so a filter or a highlight rule compares the move
    /// rather than a string of block characters.
    #[test]
    fn a_falling_asset_is_toned_danger_and_carries_its_value() {
        // Across several seeds, so the mapping is checked against boards that
        // actually differ — one seed's board could be all one direction and
        // prove only half of it.
        let (mut ups, mut downs) = (0, 0);
        for seed in 0..8u64 {
            let cfg: BTreeMap<String, Value> = [("seed".to_string(), Value::from(seed))]
                .into_iter()
                .collect();
            let mut w = BarsWidget::new(&cfg);
            w.on_area(80, 12);
            for r in &w.data().1 {
                let moved = r.cells[3].num.expect("a numeric move");
                let want = if moved >= 0.0 { Tone::Ok } else { Tone::Danger };
                assert_eq!(r.cells[1].tone, want, "{}: the bar's tone", r.key);
                assert_eq!(r.cells[3].tone, want, "{}: the move's tone", r.key);
                assert!(r.cells[2].num.is_some(), "{}: a numeric price", r.key);
                match want {
                    Tone::Ok => ups += 1,
                    _ => downs += 1,
                }
            }
        }
        // Both directions were actually seen, or the mapping above is only
        // half-tested.
        assert!(ups > 0 && downs > 0, "risers {ups}, fallers {downs}");
    }

    /// Keyed by SYMBOL. The board reorders itself every tick, so a positional
    /// key would slide a different asset under the cursor once a second.
    #[test]
    fn rows_are_keyed_by_asset_so_the_cursor_holds_as_the_board_reorders() {
        let mut w = widget();
        let before: Vec<String> = w.data().1.iter().map(|r| r.key.clone()).collect();
        for _ in 0..50 {
            w.on_tick();
        }
        let after: Vec<String> = w.data().1.iter().map(|r| r.key.clone()).collect();
        assert_ne!(before, after, "the board reordered as prices moved");
        let mut sorted_before = before.clone();
        let mut sorted_after = after.clone();
        sorted_before.sort();
        sorted_after.sort();
        assert_eq!(sorted_before, sorted_after, "the same assets throughout");
        assert_eq!(
            sorted_after.len(),
            ASSETS.len(),
            "every key is distinct — a duplicate would be two rows with one \
             identity, which the cursor cannot tell apart"
        );
    }

    /// Same seed, same board — a generated widget nobody can reproduce is one
    /// no test can assert on.
    #[test]
    fn the_same_seed_replays_the_same_board() {
        let seeded = |seed: u64| {
            let cfg: BTreeMap<String, Value> =
                [("seed".to_string(), Value::from(seed))].into_iter().collect();
            let mut w = BarsWidget::new(&cfg);
            w.on_area(80, 12);
            for _ in 0..20 {
                w.on_tick();
            }
            w.data()
                .1
                .iter()
                .map(|r| (r.key.clone(), r.cells[2].text.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(seeded(7), seeded(7));
        assert_ne!(seeded(7), seeded(8), "a different seed, a different walk");
    }

    /// The bar is sized to the PANE. A chart that ignored its width wasted two
    /// thirds of a wide pane or overran a narrow one.
    #[test]
    fn the_bar_is_sized_to_the_pane() {
        let mut w = widget();
        w.on_area(120, 12);
        let wide = w.bar_half();
        w.on_area(45, 12);
        let narrow = w.bar_half();
        assert!(wide > narrow, "{wide} vs {narrow}");
        assert!(narrow >= BAR_MIN && wide <= BAR_MAX);
        // Even at a width the pane cannot honour, nothing overruns.
        w.on_area(1, 3);
        for r in w.data().1 {
            let drawn = super::super::super::text::cols(&r.cells[1].text);
            assert_eq!(drawn, BAR_MIN * 2 + 1, "the floor, and no wider: {drawn}");
        }
    }
}
