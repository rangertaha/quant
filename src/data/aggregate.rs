//! Tick → bar aggregation.
//!
//! A **pure function** of its inputs: no clock, no I/O, no `&mut self`. That
//! is what makes it identical in every mode and directly testable — bucket
//! boundaries, late ticks, empty buckets and partial bars are exactly the
//! logic that would otherwise run only in paper and live, exercised by no
//! backtest, and silently disagree with the venue's own candles.

use chrono::{DateTime, Utc};

use crate::core::event::Tick;
use crate::core::{Bar, Price, Quantity, Timeframe, Venue};

/// Fold ticks into **closed** bars.
///
/// `now` bounds completeness: a bucket is only emitted once `now` has passed
/// its close. Emitting the in-progress bucket would hand a strategy a bar
/// containing prices from the future relative to its own decision — the same
/// lookahead the `ts_open`/`ts_close` split exists to prevent, arriving by a
/// different door.
///
/// **Precondition: `ticks` is a SINGLE instrument.** Every emitted bar is stamped
/// with the first tick's symbol; a mixed-symbol slice would fold unrelated prices
/// into one bar's OHLC. A `debug_assert` catches a violating caller in debug
/// builds. `ts` ties keep arrival order (stable sort), so two trades at the exact
/// same instant fold in the order received.
pub fn aggregate(ticks: &[Tick], tf: Timeframe, venue: Venue, now: DateTime<Utc>) -> Vec<Bar> {
    if ticks.is_empty() {
        return Vec::new();
    }
    debug_assert!(
        ticks.iter().all(|t| t.symbol == ticks[0].symbol),
        "aggregate() requires a single-symbol tick slice; got a mixed-symbol one"
    );

    // Venues deliver out of order after a reconnect; sort rather than trust.
    // Stable so `ts` ties keep arrival order.
    let mut sorted: Vec<&Tick> = ticks.iter().collect();
    sorted.sort_by_key(|t| t.ts);

    let mut bars: Vec<Bar> = Vec::new();
    let mut bucket: Option<(DateTime<Utc>, Price, Price, Price, Price, Quantity)> = None;

    let symbol = sorted[0].symbol.clone();
    for tick in &sorted {
        let start = tf.bucket_start(tick.ts);

        match &mut bucket {
            Some((open_ts, _, high, low, close, vol)) if *open_ts == start => {
                if tick.price > *high {
                    *high = tick.price;
                }
                if tick.price < *low {
                    *low = tick.price;
                }
                *close = tick.price;
                vol.0 += tick.size.0;
            }
            _ => {
                if let Some((ts, o, h, l, c, v)) = bucket.take() {
                    bars.push(Bar::new(venue, symbol.clone(), tf, ts, o, h, l, c, v));
                }
                bucket = Some((
                    start, tick.price, tick.price, tick.price, tick.price, tick.size,
                ));
            }
        }
    }

    if let Some((ts, o, h, l, c, v)) = bucket {
        bars.push(Bar::new(venue, symbol, tf, ts, o, h, l, c, v));
    }

    // Drop any bucket that has not closed yet.
    bars.retain(|b| b.ts_close <= now);
    bars
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Symbol;
    use chrono::TimeZone;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    const T0: i64 = 1_704_117_600; // 2024-01-01T14:00:00Z, an exact hour
    const H: i64 = 3_600;

    fn tick(secs: i64, price: Decimal, size: Decimal) -> Tick {
        Tick {
            ts: Utc.timestamp_opt(secs, 0).unwrap(),
            symbol: Symbol::new("BTC-USD").unwrap(),
            price: Price(price),
            size: Quantity(size),
        }
    }

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).unwrap()
    }

    #[test]
    fn no_ticks_produce_no_bars() {
        assert!(aggregate(&[], Timeframe::H1, Venue::Coinbase, at(T0)).is_empty());
    }

    #[test]
    fn ohlc_comes_from_arrival_order_not_magnitude() {
        let ticks = vec![
            tick(T0 + 10, dec!(100), dec!(1)),
            tick(T0 + 20, dec!(110), dec!(1)),
            tick(T0 + 30, dec!(90), dec!(1)),
            tick(T0 + 40, dec!(105), dec!(1)),
        ];
        let bars = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, at(T0 + H));
        assert_eq!(bars.len(), 1);
        let b = &bars[0];
        assert_eq!(b.open, Price(dec!(100)), "first tick");
        assert_eq!(b.high, Price(dec!(110)));
        assert_eq!(b.low, Price(dec!(90)));
        assert_eq!(b.close, Price(dec!(105)), "last tick");
        assert_eq!(b.volume, Quantity(dec!(4)));
    }

    #[test]
    fn bars_align_to_epoch_bucket_boundaries() {
        let ticks = vec![tick(T0 + 1234, dec!(100), dec!(1))];
        let bars = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, at(T0 + H));
        assert_eq!(bars[0].ts_open.timestamp(), T0);
        assert_eq!(bars[0].ts_close.timestamp(), T0 + H);
    }

    /// The property that keeps live bars comparable with venue candles: the
    /// aggregator must use the same boundary function the catalogue does.
    #[test]
    fn bucket_boundaries_match_the_timeframe_helper() {
        let ticks = vec![tick(T0 + 59, dec!(100), dec!(1))];
        let bars = aggregate(&ticks, Timeframe::M1, Venue::Coinbase, at(T0 + 120));
        assert_eq!(
            bars[0].ts_open,
            Timeframe::M1.bucket_start(at(T0 + 59)),
            "aggregation and the catalogue must agree on boundaries"
        );
    }

    #[test]
    fn ticks_spanning_buckets_produce_separate_bars() {
        let ticks = vec![
            tick(T0 + 10, dec!(100), dec!(1)),
            tick(T0 + H + 10, dec!(200), dec!(2)),
            tick(T0 + 2 * H + 10, dec!(300), dec!(3)),
        ];
        let bars = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, at(T0 + 3 * H));
        assert_eq!(bars.len(), 3);
        assert_eq!(bars[0].close, Price(dec!(100)));
        assert_eq!(bars[1].close, Price(dec!(200)));
        assert_eq!(bars[2].close, Price(dec!(300)));
    }

    /// **An unclosed bucket must never be emitted.** Handing a strategy the
    /// in-progress bar is lookahead arriving by a different door.
    #[test]
    fn the_in_progress_bucket_is_withheld() {
        let ticks = vec![
            tick(T0 + 10, dec!(100), dec!(1)),
            tick(T0 + H + 10, dec!(200), dec!(1)), // current bucket, still open
        ];
        // `now` is inside the second bucket.
        let bars = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, at(T0 + H + 30));
        assert_eq!(bars.len(), 1, "only the closed bucket");
        assert_eq!(bars[0].ts_open.timestamp(), T0);
    }

    /// After a reconnect a venue can replay ticks out of order.
    #[test]
    fn out_of_order_ticks_are_sorted_before_folding() {
        let ordered = vec![
            tick(T0 + 10, dec!(100), dec!(1)),
            tick(T0 + 20, dec!(110), dec!(1)),
            tick(T0 + 30, dec!(105), dec!(1)),
        ];
        let mut shuffled = ordered.clone();
        shuffled.swap(0, 2);

        let a = aggregate(&ordered, Timeframe::H1, Venue::Coinbase, at(T0 + H));
        let b = aggregate(&shuffled, Timeframe::H1, Venue::Coinbase, at(T0 + H));
        assert_eq!(a, b, "arrival order must not change the bar");
    }

    /// A quiet bucket produces no bar at all — it is a gap, not a zero-volume
    /// bar. `verify` reports it, rather than the strategy silently trading a
    /// fabricated price.
    #[test]
    fn a_bucket_with_no_ticks_is_a_gap_not_an_empty_bar() {
        let ticks = vec![
            tick(T0 + 10, dec!(100), dec!(1)),
            tick(T0 + 2 * H + 10, dec!(200), dec!(1)), // skips one hour
        ];
        let bars = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, at(T0 + 3 * H));
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[1].ts_open.timestamp(), T0 + 2 * H);
    }

    #[test]
    fn every_aggregated_bar_is_well_formed() {
        let ticks: Vec<Tick> = (0..500)
            .map(|i| {
                let p = 100.0 + (i as f64 / 7.0).sin() * 20.0;
                tick(T0 + i * 7, Decimal::try_from(p).unwrap(), dec!(0.1))
            })
            .collect();
        let bars = aggregate(&ticks, Timeframe::M15, Venue::Coinbase, at(T0 + 10 * H));
        assert!(!bars.is_empty());
        for b in &bars {
            assert!(b.is_well_formed(), "malformed: {b:?}");
        }
    }

    #[test]
    fn volume_sums_across_the_bucket() {
        let ticks = vec![
            tick(T0 + 1, dec!(100), dec!(0.5)),
            tick(T0 + 2, dec!(100), dec!(0.25)),
            tick(T0 + 3, dec!(100), dec!(0.25)),
        ];
        let bars = aggregate(&ticks, Timeframe::H1, Venue::Coinbase, at(T0 + H));
        assert_eq!(bars[0].volume, Quantity(dec!(1.0)));
    }

    /// Aggregation is a pure function: same input, same output, always.
    #[test]
    fn aggregation_is_deterministic() {
        let ticks: Vec<Tick> = (0..200)
            .map(|i| tick(T0 + i * 11, Decimal::from(100 + i % 17), dec!(0.1)))
            .collect();
        let a = aggregate(&ticks, Timeframe::M5, Venue::Coinbase, at(T0 + 10 * H));
        let b = aggregate(&ticks, Timeframe::M5, Venue::Coinbase, at(T0 + 10 * H));
        assert_eq!(a, b);
    }
}
