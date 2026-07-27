//! A **news feed** — headlines with sentiment, asset and source, generated.
//!
//! ```text
//! AGE  ASSET  SENTIMENT  SOURCE      HEADLINE
//! 12s  BTC    ▲ +0.62    CoinDesk    BTC clears resistance as spot volume builds
//! 48s  SOL    ▼ -0.44    The Block   SOL slides after validator outage report
//! 2m   ETH    · +0.05    Reuters     ETH holds range ahead of ETF decision
//! ```
//!
//! Headlines arrive on a cadence and the newest is on top, so the pane behaves
//! like a wire: an operator watches the top of it. It generates its own data
//! from a seed, so it needs no crawler and no server — the console has a news
//! pane to lay out and demo against with nothing running.
//!
//! **Sentiment and wording are drawn together.** A score is not sprinkled onto
//! a random headline: each headline comes out of a bullish, bearish or neutral
//! pool and takes its score from that pool's range, so a row reading "plunges
//! after outage" can never be tagged `+0.7`. A mock whose columns contradict
//! each other is worse than no mock — it teaches the operator to distrust the
//! column rather than the data.
//!
//! It is a **grid widget** like every other, so search, filters, highlight rules
//! and alerts work on it: `sentiment lt -0.5` is a real alert rule against this
//! pane, which is the point of generating data that is shaped like the real
//! thing.

use std::collections::{BTreeMap, VecDeque};

use serde_json::Value;

use crate::console::grid::{Column, Grid, GridCell, GridRow};

use super::*;

/// How often a headline arrives.
pub const TICK: std::time::Duration = std::time::Duration::from_millis(4000);

/// How many headlines are kept. Bounded so a console left running overnight
/// does not grow without limit — the oldest falls off as a new one arrives.
const KEEP: usize = 200;

/// The assets headlines are written about.
const ASSETS: [&str; 8] = ["BTC", "ETH", "SOL", "BNB", "XRP", "ADA", "DOGE", "AVAX"];

/// Where a headline came from. Real outlets, because a source column full of
/// `source-1`, `source-2` exercises none of the width the real names need.
const SOURCES: [&str; 6] = [
    "CoinDesk",
    "The Block",
    "Reuters",
    "Bloomberg",
    "Decrypt",
    "CoinTelegraph",
];

/// Headline templates by tone, `{}` taking the asset.
///
/// Kept beside the score ranges they belong to (see [`Slant::score_range`]) so
/// the two cannot drift: a template moved between pools takes its scoring with
/// it, where a separate table of scores would not notice it had moved.
const BULLISH: [&str; 6] = [
    "{} clears resistance as spot volume builds",
    "Institutional desks add {} exposure, filings show",
    "{} funding turns positive after week of outflows",
    "Analysts lift {} targets on ETF inflow streak",
    "{} network activity hits a three-month high",
    "Exchange {} balances fall to multi-year low",
];

const BEARISH: [&str; 6] = [
    "{} slides after validator outage report",
    "{} sell-off deepens as leveraged longs unwind",
    "Regulator opens inquiry touching {} custody",
    "{} outflows accelerate for a fourth straight day",
    "Whale wallet moves {} to exchanges, traders wary",
    "{} breaks support as liquidity thins",
];

const NEUTRAL: [&str; 6] = [
    "{} holds range ahead of ETF decision",
    "{} volumes steady into the weekly close",
    "Explainer: what the upgrade means for {}",
    "{} open interest little changed on the day",
    "Survey: desks split on {} direction into quarter end",
    "{} listing paperwork filed, no date set",
];

/// Which way a headline leans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slant {
    Bullish,
    Bearish,
    Neutral,
}

impl Slant {
    fn pool(self) -> &'static [&'static str; 6] {
        match self {
            Slant::Bullish => &BULLISH,
            Slant::Bearish => &BEARISH,
            Slant::Neutral => &NEUTRAL,
        }
    }

    /// The compound-score band this slant's headlines score in — the same
    /// `[-1, 1]` scale a real analyser reports on, so a rule written against
    /// this pane is a rule that would work against the live feed.
    fn score_range(self) -> (f64, f64) {
        match self {
            Slant::Bullish => (0.35, 0.92),
            Slant::Bearish => (-0.92, -0.35),
            Slant::Neutral => (-0.15, 0.15),
        }
    }

    /// The mark shown beside the score. A glyph AND a tone: a tone alone is
    /// lost on a terminal themed without colour, and a glyph alone reads as
    /// decoration.
    fn glyph(self) -> &'static str {
        match self {
            Slant::Bullish => "▲",
            Slant::Bearish => "▼",
            Slant::Neutral => "·",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Slant::Bullish => Tone::Ok,
            Slant::Bearish => Tone::Danger,
            Slant::Neutral => Tone::Muted,
        }
    }
}

/// One generated headline.
#[derive(Debug, Clone)]
struct Item {
    seq: u64,
    asset: &'static str,
    source: &'static str,
    headline: String,
    slant: Slant,
    score: f64,
}

pub struct NewsWidget {
    grid: Grid,
    items: VecDeque<Item>,
    rng: Lcg,
    seq: u64,
}

impl NewsWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> NewsWidget {
        let seed = config
            .get("seed")
            .and_then(Value::as_u64)
            .unwrap_or(0x_A845_1234);
        let mut w = NewsWidget {
            grid: {
                // It prepends: the newest headline goes on top, and a cursor
                // parked at the top should follow the wire rather than being
                // pushed down it by every arrival.
                let mut g = Grid::from_config(config);
                g.follow_stream();
                g
            },
            items: VecDeque::new(),
            rng: Lcg::new(seed),
            seq: 0,
        };
        // A screenful to start, so the pane is never blank on first paint.
        for _ in 0..14 {
            w.push_item();
        }
        w
    }

    /// Generate one headline, its wording and its score drawn together.
    fn push_item(&mut self) {
        let asset = ASSETS[self.rng.below(ASSETS.len())];
        let source = SOURCES[self.rng.below(SOURCES.len())];
        // Weighted towards the middle: a wire where every headline is a strong
        // call is not a wire, and the neutral rows are what make a
        // `sentiment lt -0.5` filter show something worth seeing.
        // 30 / 30 / 40 — the comment above says weighted towards the MIDDLE and
        // the arms said the opposite: 40/30/30 made 70% of headlines strong
        // calls and gave the sentiment column a positive mean, a mock market
        // permanently mildly bullish. Neutral is now the plurality and the mean
        // is ~0, which is what makes a `sentiment lt -0.5` filter show something
        // worth seeing rather than most of the wire.
        let slant = match self.rng.below(10) {
            0..=2 => Slant::Bullish,
            3..=5 => Slant::Bearish,
            _ => Slant::Neutral,
        };
        let pool = slant.pool();
        let template = pool[self.rng.below(pool.len())];
        let (lo, hi) = slant.score_range();
        let score = lo + self.rng.next_unit() * (hi - lo);
        self.seq += 1;
        self.items.push_front(Item {
            seq: self.seq,
            asset,
            source,
            headline: template.replace("{}", asset),
            slant,
            score,
        });
        while self.items.len() > KEEP {
            self.items.pop_back();
        }
    }

    /// How long ago an item arrived, in ticks — rendered as an age.
    ///
    /// Derived from the sequence rather than read from a clock, so the pane is
    /// reproducible: a test that asserted on wall-clock ages would pass on a
    /// fast machine and fail on a slow one.
    fn age(&self, item: &Item) -> String {
        let ticks = self.seq.saturating_sub(item.seq);
        let secs = ticks * TICK.as_secs().max(1);
        if secs < 60 {
            format!("{secs}s")
        } else if secs < 3600 {
            format!("{}m", secs / 60)
        } else {
            format!("{}h", secs / 3600)
        }
    }

    /// Columns + rows for the grid (pure).
    pub(crate) fn data(&self) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("age", "age", Align::Right),
            gcol("asset", "asset", Align::Left),
            gcol("sentiment", "sentiment", Align::Right),
            gcol("source", "source", Align::Left),
            // The HEADLINE is last because it is the only column with no
            // bound: put anywhere else, one long headline pushes every column
            // right of it off the pane.
            gcol("headline", "headline", Align::Left),
        ];
        let rows = self
            .items
            .iter()
            .map(|i| {
                let tone = i.slant.tone();
                GridRow {
                    // A stable identity, so the row an operator selected is not
                    // slid out from under them by the next arrival.
                    key: format!("news{}", i.seq),
                    cells: vec![
                        GridCell::text(self.age(i)),
                        GridCell::text(i.asset),
                        // The SCORE is the value behind the cell, so
                        // `sentiment lt -0.5` compares the number the operator
                        // can see rather than the glyph in front of it.
                        GridCell::text(format!("{} {:+.2}", i.slant.glyph(), i.score))
                            .valued(i.score)
                            .toned(tone),
                        GridCell::text(i.source),
                        GridCell::text(i.headline.clone()),
                    ],
                }
            })
            .collect();
        (columns, rows)
    }
}

impl Widget for NewsWidget {
    fn meta(&self) -> WidgetMeta {
        // The SHARED grid floor. This widget declared its own 40×3 — a
        // guess at how wide its columns happen to be — and a pane narrower
        // than the guess drew a placeholder instead of the data the grid
        // would have windowed to fit.
        WidgetMeta::grid()
    }

    /// None: it generates its own headlines, so it works with nothing running.
    fn data_needs(&self) -> Vec<DataKey> {
        Vec::new()
    }

    fn view(&self, _snap: &Snapshot) -> Vec<Row> {
        let (columns, rows) = self.data();
        self.grid.render(&columns, &rows)
    }

    fn tick_interval(&self) -> Option<std::time::Duration> {
        Some(TICK)
    }

    fn on_tick(&mut self) {
        self.push_item();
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
        "news".into()
    }
}

#[cfg(test)]
mod tests {

    /// The wire is weighted towards the MIDDLE, as its own comment says.
    ///
    /// The arms said the opposite — 40% bullish, 30% bearish, 30% neutral — so
    /// 70% of headlines were strong calls and the sentiment column had a
    /// positive mean: a mock market permanently mildly bullish, and a
    /// `sentiment lt -0.5` filter that showed most of the wire. The existing
    /// tests only checked that all three slants OCCUR, never their weights.
    #[test]
    fn the_generated_wire_is_weighted_towards_neutral() {
        // A large sample across several seeds, so this is about the weights and
        // not about one draw.
        let mut scores: Vec<f64> = Vec::new();
        for seed in 0..8u64 {
            let cfg: BTreeMap<String, Value> = [("seed".to_string(), Value::from(seed))]
                .into_iter()
                .collect();
            let mut w = NewsWidget::new(&cfg);
            for _ in 0..60 {
                w.on_tick();
            }
            scores.extend(w.items.iter().map(|i| i.score));
        }
        assert!(scores.len() >= 200, "enough sample: {}", scores.len());

        // NEUTRAL is the largest single group — that is what "weighted towards
        // the middle" means with three slants, and what leaves room for a
        // `sentiment lt -0.5` filter to select rather than to pass everything.
        let bull = scores.iter().filter(|s| **s >= 0.35).count();
        let bear = scores.iter().filter(|s| **s <= -0.35).count();
        let mid = scores.len() - bull - bear;
        assert!(
            mid > bull && mid > bear,
            "neutral leads: {mid} neutral, {bull} bullish, {bear} bearish"
        );
        // And no systematic DIRECTION, which is the defect: 40/30/30 gave the
        // sentiment column a positive mean, a mock market permanently mildly
        // bullish.
        let mean = scores.iter().sum::<f64>() / scores.len() as f64;
        assert!(
            mean.abs() < 0.06,
            "the wire has no built-in bias: mean {mean:.3}"
        );
        // Bullish and bearish are drawn evenly — within sampling noise.
        let skew = (bull as f64 - bear as f64).abs() / scores.len() as f64;
        assert!(skew < 0.10, "{bull} bullish vs {bear} bearish");
    }
    use super::*;

    fn widget() -> NewsWidget {
        let mut w = NewsWidget::new(&BTreeMap::new());
        w.on_area(100, 16);
        w
    }

    /// The whole point of generating the wording and the score together: a row
    /// reading "sell-off deepens" can never be tagged `+0.7`. Columns that
    /// contradict each other teach the operator to distrust the column.
    #[test]
    fn a_headlines_wording_and_its_score_always_agree() {
        for seed in 0..6u64 {
            let cfg: BTreeMap<String, Value> = [("seed".to_string(), Value::from(seed))]
                .into_iter()
                .collect();
            let mut w = NewsWidget::new(&cfg);
            for _ in 0..40 {
                w.on_tick();
            }
            for item in &w.items {
                let (lo, hi) = item.slant.score_range();
                assert!(
                    item.score >= lo && item.score <= hi,
                    "{:?} scored {} outside {lo}..{hi}",
                    item.slant,
                    item.score
                );
                // The wording came from that slant's pool, with the asset in it.
                let templates: Vec<String> = item
                    .slant
                    .pool()
                    .iter()
                    .map(|t| t.replace("{}", item.asset))
                    .collect();
                assert!(
                    templates.contains(&item.headline),
                    "{:?}: {:?} is not one of its own headlines",
                    item.slant,
                    item.headline
                );
            }
        }
    }

    /// The score is on the `[-1, 1]` scale a real analyser reports on, and it
    /// is carried as a NUMBER — so `sentiment lt -0.5` is a rule that works
    /// here and would work against the live feed.
    #[test]
    fn sentiment_is_a_number_a_rule_can_compare() {
        let w = widget();
        let (columns, rows) = w.data();
        let at = |key: &str| columns.iter().position(|c| c.key == key).expect(key);
        let s = at("sentiment");
        for r in &rows {
            let v = r.cells[s].num.expect("a numeric sentiment");
            assert!((-1.0..=1.0).contains(&v), "{v} is off the scale");
            // Glyph and tone agree with the sign, so a colourless terminal
            // still reads it.
            let text = &r.cells[s].text;
            match r.cells[s].tone {
                Tone::Ok => assert!(text.starts_with('▲') && v > 0.0, "{text}"),
                Tone::Danger => assert!(text.starts_with('▼') && v < 0.0, "{text}"),
                _ => assert!(text.starts_with('·'), "{text}"),
            }
        }
        // Every column the pane promises is actually there.
        for key in ["age", "asset", "sentiment", "source", "headline"] {
            let _ = at(key);
        }
    }

    /// Newest on top, bounded, and keyed by arrival — a wire an operator
    /// watches the top of.
    #[test]
    fn the_newest_headline_is_on_top_and_the_feed_is_bounded() {
        let mut w = widget();
        let first = w.data().1[0].key.clone();
        w.on_tick();
        let now = w.data().1[0].key.clone();
        assert_ne!(now, first, "the new headline went on top");

        for _ in 0..(KEEP * 2) {
            w.on_tick();
        }
        let rows = w.data().1;
        assert_eq!(rows.len(), KEEP, "the feed is bounded");
        let mut keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        let before = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), before, "every headline has its own identity");
    }

    /// Age is derived from the sequence, not a clock — a pane that read the
    /// wall clock could not be asserted on.
    #[test]
    fn age_counts_up_from_arrival() {
        let mut w = widget();
        let newest = |w: &NewsWidget| w.data().1[0].cells[0].text.clone();
        assert_eq!(newest(&w), "0s", "the top row just arrived");
        for _ in 0..15 {
            w.on_tick();
        }
        // The one that was on top has aged by fifteen ticks of four seconds.
        let rows = w.data().1;
        assert_eq!(rows[15].cells[0].text, "1m");
        assert_eq!(rows[0].cells[0].text, "0s", "and the newest is still new");
    }

    /// A wire that round-robins its assets is not a wire.
    ///
    /// Regression: the pick was `next_u64() % ASSETS.len()`, and bit `k` of
    /// this LCG has period `2^(k+1)` — so `% 8` read bits 0-2 and cycled with
    /// period EIGHT. The feed rotated its eight instruments in lockstep and
    /// every ninth headline was about the same asset as the one before it,
    /// which is neither what a wire looks like nor what a filter written
    /// against one would meet.
    #[test]
    fn the_feed_does_not_cycle_through_its_lists() {
        let mut w = widget();
        for _ in 0..64 {
            w.on_tick();
        }
        let assets: Vec<&str> = w.items.iter().map(|i| i.asset).collect();
        // The tell is exact periodicity at the list length: under the old
        // reduction, `assets[i] == assets[i + 8]` held for every i.
        let period = ASSETS.len();
        let repeats = assets
            .windows(period + 1)
            .filter(|win| win[0] == win[period])
            .count();
        assert!(
            repeats < assets.len() / 3,
            "the asset column cycles with period {period}: {assets:?}"
        );
        // And every asset still shows up — a fix that only ever picked one
        // would pass the test above.
        for a in ASSETS {
            assert!(assets.contains(&a), "{a} never appeared: {assets:?}");
        }
        // Same for the slants: all three leanings occur.
        for slant in [Slant::Bullish, Slant::Bearish, Slant::Neutral] {
            assert!(
                w.items.iter().any(|i| i.slant == slant),
                "{slant:?} never came up"
            );
        }
    }

    /// Same seed, same wire.
    #[test]
    fn the_same_seed_replays_the_same_feed() {
        let seeded = |seed: u64| {
            let cfg: BTreeMap<String, Value> =
                [("seed".to_string(), Value::from(seed))].into_iter().collect();
            let mut w = NewsWidget::new(&cfg);
            for _ in 0..10 {
                w.on_tick();
            }
            w.data()
                .1
                .iter()
                .map(|r| r.cells[4].text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(seeded(3), seeded(3));
        assert_ne!(seeded(3), seeded(4));
    }
}
