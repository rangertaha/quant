//! A **mock streaming table** — a widget that generates its own data.
//!
//! Columns `ASSET / TREND / PRICE / LOW / HIGH / OPEN / CLOSE`, a fresh row
//! every half second. It needs no server, so it is the way to see the console
//! move without a running engine: demos, a layout you are designing, and
//! exercising the grid's own features (search, filters, highlight rules, alerts)
//! against data that actually changes.
//!
//! It is a **grid widget** like any other, so everything the substrate provides
//! works on it — which is the point of having a substrate.
//!
//! The walk is **seeded and deterministic**: the same seed replays the same
//! series, so a test can assert on generated data instead of hoping. Prices move
//! by a bounded step from the previous close, and the open/high/low/close of a
//! row are consistent with each other (`low <= open,close <= high`) — a mock
//! that emitted impossible bars would be a poor stand-in for a venue, and would
//! not exercise the same code paths.

use std::collections::{BTreeMap, VecDeque};

use serde_json::Value;

use crate::console::grid::{Column, Grid, GridCell, GridRow};
use crate::console::trie::Chord;

use super::*;

/// How often a new row arrives.
pub const TICK: std::time::Duration = std::time::Duration::from_millis(500);

/// How many rows are kept. Bounded so a console left running for a day does not
/// grow without limit — the oldest row falls off as a new one arrives.
const KEEP: usize = 500;

/// The instruments the mock streams.
const ASSETS: [&str; 6] = [
    "BTC-USD", "ETH-USD", "SOL-USD", "ADA-USD", "DOGE-USD", "LTC-USD",
];

/// One generated row.
#[derive(Debug, Clone)]
struct MockRow {
    seq: u64,
    asset: &'static str,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
}

impl MockRow {
    /// Up when it closed above its open — the TREND column.
    fn rising(&self) -> bool {
        self.close >= self.open
    }
}

/// A tiny deterministic PRNG (LCG), vendored for the same reason the signal
/// generator vendors one: a fixed, documented recurrence is reproducible, where
/// a dependency's stream can change between versions.
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Lcg {
        Lcg(seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1))
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
    /// A fraction in `[0, 1)` — taken from the HIGH bits, since an LCG's low
    /// bits have short periods.
    fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub struct MockWidget {
    grid: Grid,
    rows: VecDeque<MockRow>,
    rng: Lcg,
    /// Last close per asset, so each row continues that asset's walk rather
    /// than jumping randomly.
    last: BTreeMap<&'static str, f64>,
    seq: u64,
}

impl MockWidget {
    pub fn new(config: &BTreeMap<String, Value>) -> MockWidget {
        // A configurable seed keeps a demo reproducible; the default is fixed
        // for the same reason.
        let seed = config
            .get("seed")
            .and_then(Value::as_u64)
            .unwrap_or(0x5EED_1234);
        let mut w = MockWidget {
            grid: Grid::from_config(config),
            rows: VecDeque::new(),
            rng: Lcg::new(seed),
            last: BTreeMap::new(),
            seq: 0,
        };
        // Start with a screenful so the widget is never blank on first paint.
        for _ in 0..12 {
            w.push_row();
        }
        w
    }

    /// Generate one row, continuing that asset's walk.
    fn push_row(&mut self) {
        let asset = ASSETS[(self.rng.next_u64() % ASSETS.len() as u64) as usize];
        let base = *self.last.entry(asset).or_insert_with(|| {
            // A plausible opening level per asset, so the columns are not all
            // the same magnitude.
            match asset {
                "BTC-USD" => 60_000.0,
                "ETH-USD" => 3_000.0,
                "SOL-USD" => 150.0,
                "ADA-USD" => 0.45,
                "DOGE-USD" => 0.12,
                _ => 80.0,
            }
        });
        let open = base;
        // A bounded move: ±0.5% of the level, so the walk stays realistic and
        // cannot run away over a long session.
        let drift = (self.rng.next_unit() - 0.5) * 0.01 * open;
        let close = (open + drift).max(open * 0.5);
        // High/low bracket both ends, so the row is internally consistent.
        let spread = (self.rng.next_unit() * 0.004 + 0.0005) * open;
        let high = open.max(close) + spread * self.rng.next_unit();
        let low = (open.min(close) - spread * self.rng.next_unit()).max(0.000_001);
        self.last.insert(asset, close);
        self.seq += 1;
        self.rows.push_front(MockRow {
            seq: self.seq,
            asset,
            open,
            high,
            low,
            close,
        });
        while self.rows.len() > KEEP {
            self.rows.pop_back();
        }
    }

    /// Columns + rows for the grid (pure).
    pub(crate) fn data(&self) -> (Vec<Column>, Vec<GridRow>) {
        let columns = vec![
            gcol("asset", "asset", Align::Left),
            gcol("trend", "trend", Align::Left),
            gcol("price", "price", Align::Right), // numeric columns right-align
            gcol("low", "low", Align::Right),
            gcol("high", "high", Align::Right),
            gcol("open", "open", Align::Right),
            gcol("close", "close", Align::Right),
        ];
        let rows = self
            .rows
            .iter()
            .map(|r| {
                let up = r.rising();
                // TREND carries meaning through tone, not just a glyph.
                let trend = GridCell::text(if up { "▲ up" } else { "▼ down" }).toned(if up {
                    Tone::Ok
                } else {
                    Tone::Danger
                });
                GridRow {
                    // A stable identity so the cursor and selection survive the
                    // stream — the row a user selected must not slide out from
                    // under them as new rows arrive.
                    key: format!("row{}", r.seq),
                    cells: vec![
                        GridCell::text(r.asset),
                        trend,
                        GridCell::text(money(r.close)).valued(r.close).toned(if up {
                            Tone::Ok
                        } else {
                            Tone::Danger
                        }),
                        GridCell::text(money(r.low)).valued(r.low),
                        GridCell::text(money(r.high)).valued(r.high),
                        GridCell::text(money(r.open)).valued(r.open),
                        GridCell::text(money(r.close)).valued(r.close),
                    ],
                }
            })
            .collect();
        (columns, rows)
    }
}

/// Format a price with a sensible number of places for its magnitude — a
/// sub-dollar asset needs more precision than a five-figure one.
fn money(v: f64) -> String {
    if v >= 100.0 {
        format!("{v:.2}")
    } else if v >= 1.0 {
        format!("{v:.3}")
    } else {
        format!("{v:.5}")
    }
}

impl Widget for MockWidget {
    fn meta(&self) -> WidgetMeta {
        WidgetMeta {
            min_w: 40,
            min_h: 3,
        }
    }

    /// None: it generates its own data, so it needs no server and works with
    /// nothing running.
    fn data_needs(&self) -> Vec<DataKey> {
        Vec::new()
    }

    fn view(&self, _snap: &Snapshot) -> Vec<Row> {
        let (columns, rows) = self.data();
        self.grid.render(&columns, &rows)
    }

    fn on_key(&mut self, key: Chord, _snap: &Snapshot) -> KeyOutcome {
        let (columns, rows) = self.data();
        grid_key(&mut self.grid, key, &columns, &rows, "mock")
    }

    fn on_area(&mut self, w: u16, h: u16) {
        self.grid.set_area(w, h);
    }

    fn mode(&self) -> Option<&str> {
        self.grid.mode_chrome()
    }

    fn config_json(&self) -> Option<Value> {
        Some(self.grid.config_json())
    }

    /// It streams: a new row every [`TICK`].
    fn tick_interval(&self) -> Option<std::time::Duration> {
        Some(TICK)
    }

    fn on_tick(&mut self) {
        self.push_row();
    }

    /// Generated data is not money-path data.
    fn data_mode(&self, _snap: &Snapshot) -> DataMode {
        DataMode::Testing
    }

    fn poll(&mut self, _snap: &Snapshot) -> Vec<Request> {
        let (c, r) = self.data();
        grid_poll(&mut self.grid, &c, &r, "mock")
    }

    fn attach_scripts(&mut self, registry: &crate::console::script::Registry) {
        attach_grid(&mut self.grid, registry);
    }

    fn grid(&self) -> Option<&crate::console::grid::Grid> {
        Some(&self.grid)
    }
    fn grid_mut(&mut self) -> Option<&mut crate::console::grid::Grid> {
        Some(&mut self.grid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock() -> MockWidget {
        MockWidget::new(&BTreeMap::new())
    }

    #[test]
    fn it_has_the_requested_columns_in_order() {
        let (cols, _) = mock().data();
        let keys: Vec<&str> = cols.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["asset", "trend", "price", "low", "high", "open", "close"]
        );
    }

    /// It must not be blank on first paint, and a tick must add a row — that is
    /// the whole point of a streaming widget.
    #[test]
    fn it_starts_populated_and_streams_on_each_tick() {
        let mut w = mock();
        let (_, before) = w.data();
        assert!(!before.is_empty(), "populated before the first tick");
        assert_eq!(w.tick_interval(), Some(TICK), "half a second");

        w.on_tick();
        let (_, after) = w.data();
        assert_eq!(after.len(), before.len() + 1, "a tick adds one row");
        assert_ne!(after[0].key, before[0].key, "the new row is on top");
    }

    /// Every generated row must be internally consistent: a mock that emitted
    /// impossible bars would not exercise the same code paths as a real feed.
    #[test]
    fn every_generated_row_is_a_plausible_bar() {
        let mut w = mock();
        for _ in 0..500 {
            w.on_tick();
        }
        for r in &w.rows {
            assert!(r.low > 0.0, "a positive low: {r:?}");
            assert!(r.high >= r.low, "high >= low: {r:?}");
            assert!(r.open >= r.low && r.open <= r.high, "open inside: {r:?}");
            assert!(r.close >= r.low && r.close <= r.high, "close inside: {r:?}");
        }
    }

    /// Bounded memory: a console left running overnight must not grow forever.
    #[test]
    fn the_row_buffer_is_bounded() {
        let mut w = mock();
        for _ in 0..(KEEP * 2) {
            w.on_tick();
        }
        assert_eq!(w.rows.len(), KEEP, "the oldest rows fall off");
    }

    /// Seeded: the same seed replays the same series, so a demo is reproducible
    /// and a test can assert on generated data.
    #[test]
    fn the_same_seed_replays_the_same_series() {
        let cfg: BTreeMap<String, Value> =
            BTreeMap::from([("seed".to_string(), Value::from(99u64))]);
        let a = MockWidget::new(&cfg);
        let b = MockWidget::new(&cfg);
        let (_, ra) = a.data();
        let (_, rb) = b.data();
        let texts = |rows: &[GridRow]| -> Vec<String> {
            rows.iter()
                .map(|r| r.cells.iter().map(|c| c.text.clone()).collect())
                .collect()
        };
        assert_eq!(texts(&ra), texts(&rb));
        // A different seed diverges, or the seed would be doing nothing.
        let other = MockWidget::new(&BTreeMap::from([("seed".to_string(), Value::from(100u64))]));
        let (_, rc) = other.data();
        assert_ne!(texts(&ra), texts(&rc));
    }

    /// TREND agrees with the numbers, and carries its meaning as a tone.
    #[test]
    fn the_trend_column_matches_the_close_against_the_open() {
        let mut w = mock();
        for _ in 0..50 {
            w.on_tick();
        }
        let (_, rows) = w.data();
        for (row, src) in rows.iter().zip(w.rows.iter()) {
            let trend = &row.cells[1];
            if src.close >= src.open {
                assert!(trend.text.contains("up"), "{src:?}");
                assert_eq!(trend.tone, Tone::Ok);
            } else {
                assert!(trend.text.contains("down"), "{src:?}");
                assert_eq!(trend.tone, Tone::Danger);
            }
        }
    }
}
