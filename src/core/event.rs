//! The event stream, and its total order.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::core::signal::SignalValue;
use crate::core::types::{Bar, Price, Quantity, Symbol, Venue};

/// A fill returned by a broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    pub ts: DateTime<Utc>,
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Quantity,
    pub price: Price,
    /// Fee, in quote currency. Carried explicitly — a fee is not free and a
    /// backtest that omits it flatters every strategy.
    pub fee: Price,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

/// Anything that can influence a decision.
///
/// TEACHES (Rust): this is `PartialEq` but deliberately **not** `Eq`. A
/// `SignalValue` can carry an `f64`, and `f64` has no total equality — the
/// compiler will not let us claim otherwise. Rather than work around it (a
/// hand-written `Eq`, or storing floats as bits), the type states the truth.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Bar(Bar),
    Order(Fill),
    Signal(SignalValue),
}

impl Event {
    /// The event timestamp.
    ///
    /// For a bar this is `ts_close`, never `ts_open` — see `Bar`'s docs. Using
    /// the bucket start would expose a whole bar of future data.
    ///
    /// For a signal this is `ts_available`, never `ts_event` — see
    /// `SignalValue`'s docs. Ordering on `ts_event` would place a figure into
    /// the stream at the moment it *describes* rather than the moment it could
    /// have been read, handing every bot the contents of a publication that had
    /// not happened yet. Both cases are the same mistake in different clothes:
    /// the timestamp that orders an event is *when it became knowable*, not
    /// what period it labels.
    pub fn ts(&self) -> DateTime<Utc> {
        match self {
            Event::Bar(b) => b.ts_close,
            Event::Order(f) => f.ts,
            Event::Signal(s) => s.ts_available,
        }
    }

    /// Tie-break rank for events sharing a timestamp.
    ///
    /// `Fill` sorts before `Bar` so a strategy always observes its resulting
    /// position before deciding on the bar that arrives at the same instant.
    /// `Signal` sorts after `Bar` so that within one timestamp a bot decides on
    /// the bar first and a signal published from that decision lands after it —
    /// which is what makes the one-bar publish/consume lag in docs/bots/index.md hold
    /// regardless of bot iteration order.
    ///
    /// Without a defined total order, "deterministic" has no meaning.
    pub fn rank(&self) -> u8 {
        match self {
            Event::Order(_) => 0,
            Event::Bar(_) => 1,
            Event::Signal(_) => 2,
        }
    }

    /// Final tiebreak for two events sharing a timestamp AND a rank.
    ///
    /// Primarily the instrument symbol (bar/fill) or signal name: two H1 bars for
    /// BTC-USD and ETH-USD both close at 15:00:00 with rank 1, and without a
    /// tiebreak their order would fall to the input `Vec`'s arrival order — the
    /// exact non-determinism `sort_events` removes. But one symbol is *not* one
    /// bar per instant: a bot on M15 **and** H1 gets both bars closing at the top
    /// of the hour, and the same symbol streamed from two venues collides too. So
    /// bars extend the key with `(timeframe, venue)`; there is exactly one bar per
    /// `(symbol, timeframe, venue)` per bucket, which makes this a genuine total
    /// order for the realistic stream. Non-bar events carry no timeframe/venue and
    /// default those components — a fill and a signal are already separated from a
    /// bar by `rank`, and two same-name/same-ts signals are inherently ambiguous.
    fn tiebreak(&self) -> (&str, i64, Venue) {
        match self {
            Event::Bar(b) => (b.symbol.as_str(), b.timeframe.seconds(), b.venue),
            Event::Order(f) => (f.symbol.as_str(), 0, Venue::Coinbase),
            Event::Signal(s) => (s.name.as_str(), 0, Venue::Coinbase),
        }
    }
}

/// Sort a mixed event stream into its canonical total order: by event time, then
/// by rank (fill < bar < signal), then by symbol/name (and, for bars,
/// timeframe + venue) so co-timestamped same-rank events — two symbols' bars, or
/// one symbol's M15 and H1 bars, at one instant — order deterministically
/// regardless of the input's arrival order.
pub fn sort_events(events: &mut [Event]) {
    events.sort_by(|a, b| {
        (a.ts(), a.rank())
            .cmp(&(b.ts(), b.rank()))
            .then_with(|| a.tiebreak().cmp(&b.tiebreak()))
    });
}

/// A single trade print from a venue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tick {
    pub ts: DateTime<Utc>,
    pub symbol: Symbol,
    pub price: Price,
    pub size: Quantity,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::signal::{SignalDatum, SignalName};
    use crate::core::{Timeframe, Venue};
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    /// A bar whose CLOSE lands on `close_secs`.
    fn bar_closing_at(close_secs: i64) -> Event {
        Event::Bar(Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::H1,
            t(close_secs - 3_600),
            Price(dec!(100)),
            Price(dec!(100)),
            Price(dec!(100)),
            Price(dec!(100)),
            Quantity(dec!(1)),
        ))
    }

    fn fill_at(secs: i64) -> Event {
        Event::Order(Fill {
            ts: t(secs),
            symbol: sym(),
            side: Side::Buy,
            qty: Quantity(dec!(1)),
            price: Price(dec!(100)),
            fee: Price(dec!(0)),
        })
    }

    fn signal(ts_event: i64, ts_available: i64) -> Event {
        Event::Signal(
            SignalValue::new(
                SignalName::new("funding_rate").unwrap(),
                t(ts_event),
                t(ts_available),
                SignalDatum::Float(0.01),
            )
            .unwrap(),
        )
    }

    /// The property the honesty of a signal-driven backtest rests on.
    ///
    /// A figure *for* 08:00 published at 08:05 must enter the stream at 08:05.
    /// Ordering it at 08:00 would hand every bot the contents of a publication
    /// that had not happened yet.
    #[test]
    fn a_signal_is_ordered_by_when_it_became_knowable() {
        let s = signal(1_000, 1_300);
        assert_eq!(s.ts(), t(1_300), "ts_available orders it, not ts_event");
    }

    #[test]
    fn a_bar_is_ordered_by_its_close() {
        assert_eq!(bar_closing_at(3_600).ts(), t(3_600));
    }

    /// A late-published signal must not overtake the bar it would have
    /// influenced. Sorted by ts_event it would land before the 08:00 bar;
    /// sorted by ts_available it correctly lands after.
    #[test]
    fn a_late_signal_lands_after_the_bar_it_did_not_precede() {
        let mut events = vec![
            signal(3_600, 5_400), // refers to 01:00, published 01:30
            bar_closing_at(3_600),
        ];
        sort_events(&mut events);

        assert!(
            matches!(events[0], Event::Bar(_)),
            "the bar the bot could actually see comes first"
        );
        assert!(matches!(events[1], Event::Signal(_)));
    }

    /// Fill(0) < Bar(1) < Signal(2), all at one instant.
    #[test]
    fn events_sharing_a_timestamp_have_a_defined_order() {
        let mut events = vec![signal(3_600, 3_600), bar_closing_at(3_600), fill_at(3_600)];
        sort_events(&mut events);

        assert!(matches!(events[0], Event::Order(_)), "position first");
        assert!(matches!(events[1], Event::Bar(_)), "then the decision");
        assert!(
            matches!(events[2], Event::Signal(_)),
            "a signal published from that decision lands after it"
        );
    }

    /// Sorting must not depend on the order events happened to arrive in, or
    /// replay would reproduce a different sequence than the live run.
    #[test]
    fn the_total_order_is_independent_of_arrival_order() {
        let canonical = {
            let mut e = vec![fill_at(3_600), bar_closing_at(3_600), signal(3_600, 3_600)];
            sort_events(&mut e);
            e
        };
        let reversed = {
            let mut e = vec![signal(3_600, 3_600), bar_closing_at(3_600), fill_at(3_600)];
            sort_events(&mut e);
            e
        };
        assert_eq!(canonical, reversed);
    }

    /// Two instruments' bars closing at the SAME instant (same ts, same rank)
    /// must order deterministically by symbol, not by the input Vec's order —
    /// otherwise live and replay could process them in different sequences.
    #[test]
    fn co_timestamped_same_rank_events_order_by_symbol_not_arrival() {
        let btc = |secs: i64| bar_closing_at(secs); // BTC-USD
        let eth = |secs: i64| {
            Event::Bar(Bar::new(
                Venue::Coinbase,
                Symbol::new("ETH-USD").unwrap(),
                Timeframe::H1,
                t(secs - 3_600),
                Price(dec!(100)),
                Price(dec!(100)),
                Price(dec!(100)),
                Price(dec!(100)),
                Quantity(dec!(1)),
            ))
        };
        let order_of = |mut e: Vec<Event>| {
            sort_events(&mut e);
            e.iter()
                .map(|ev| ev.tiebreak().0.to_string())
                .collect::<Vec<_>>()
        };
        // Both input orders must yield the same canonical (BTC before ETH) order.
        assert_eq!(
            order_of(vec![btc(3_600), eth(3_600)]),
            vec!["BTC-USD", "ETH-USD"]
        );
        assert_eq!(
            order_of(vec![eth(3_600), btc(3_600)]),
            vec!["BTC-USD", "ETH-USD"]
        );
    }

    /// One symbol on two timeframes closes at the same instant (top of the hour:
    /// an M15 bucket and an H1 bucket both end). Same ts, same rank, same symbol —
    /// only `(timeframe, venue)` separates them, so the order must be deterministic
    /// regardless of arrival order. Without the timeframe in the key this fell
    /// back to the input Vec's order and live vs. replay could diverge.
    #[test]
    fn one_symbols_bars_on_two_timeframes_at_one_instant_order_deterministically() {
        // Both close at t(3_600): H1 opened at 02:00-prev, M15 opened 15m before.
        let h1 = bar_closing_at(3_600); // Timeframe::H1
        let m15 = Event::Bar(Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::M15,
            t(3_600 - 900),
            Price(dec!(100)),
            Price(dec!(100)),
            Price(dec!(100)),
            Price(dec!(100)),
            Quantity(dec!(1)),
        ));
        assert_eq!(h1.ts(), m15.ts(), "both bars close at the same instant");

        let tfs = |mut e: Vec<Event>| {
            sort_events(&mut e);
            e.iter().map(|ev| ev.tiebreak().1).collect::<Vec<_>>()
        };
        // M15 (900s) sorts before H1 (3600s); the two arrival orders agree.
        assert_eq!(tfs(vec![h1.clone(), m15.clone()]), vec![900, 3_600]);
        assert_eq!(tfs(vec![m15, h1]), vec![900, 3_600]);
    }

    /// The same symbol+timeframe streamed from two venues at one instant is
    /// separated by the venue component of the key.
    #[test]
    fn one_symbol_from_two_venues_at_one_instant_orders_by_venue() {
        let mk = |venue: Venue| {
            Event::Bar(Bar::new(
                venue,
                sym(),
                Timeframe::H1,
                t(0),
                Price(dec!(100)),
                Price(dec!(100)),
                Price(dec!(100)),
                Price(dec!(100)),
                Quantity(dec!(1)),
            ))
        };
        // Venue derives Ord by declaration order; whatever it is, it must be stable.
        let venues = |mut e: Vec<Event>| {
            sort_events(&mut e);
            e.iter().map(|ev| ev.tiebreak().2).collect::<Vec<_>>()
        };
        let a = venues(vec![mk(Venue::Coinbase), mk(Venue::Kraken)]);
        let b = venues(vec![mk(Venue::Kraken), mk(Venue::Coinbase)]);
        assert_eq!(a, b, "venue tiebreak is arrival-order independent");
    }
}
