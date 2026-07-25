//! The live feed service — a venue websocket becomes a dataflow source.
//!
//! [`LiveFeed`] wraps the existing resilient venue streamer
//! (`data_source::stream_trades_resilient`: reconnects on dropped sockets,
//! returns immediately for unsupported venues) and maps each core
//! [`Tick`](crate::core::event::Tick) into a `tick` Event — price and size as
//! **scaled integers** (×1e6, banker's rounding — round-half-to-even, the
//! Decimal default — no floats near money), tagged with the symbol and venue,
//! timestamped in nanoseconds.
//!
//! This is the LIVE half of "replay is just a source": swap a `replay_source`
//! record for a `live_feed` record in the database and the same graph runs on
//! live data — still zero money, because nothing downstream sends. Live lanes
//! are exactly why the frontier's bounded-lateness heartbeat exists: enable it
//! (`Runtime::with_lateness`) when live feeds are in play.

use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::core::event::Tick;
use crate::core::{Symbol, Venue};
use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::Ports;
use crate::dataflow::service::{Service, ServiceIo};

/// Scale for prices/quantities on the Event bus (matches `FRAC_ONE`).
const SCALE: i64 = 1_000_000;

/// Map a core tick to a bus Event. `None` if the price does not fit the scaled
/// range — dropped with a warning rather than distorted.
pub fn tick_to_event(t: &Tick) -> Option<Event> {
    // checked_mul: a venue price near Decimal::MAX must refuse cleanly, not
    // panic the feed task on multiplication overflow.
    let scale =
        |d: Decimal| -> Option<i64> { d.checked_mul(Decimal::from(SCALE))?.round().to_i64() };
    let px = scale(t.price.0)?;
    let qty = scale(t.size.0)?;
    let ts = t.ts.timestamp_nanos_opt()?;
    Some(
        Event::new("tick", ts)
            .tag("symbol", t.symbol.as_str())
            .field("px", Value::Int(px))
            .field("qty", Value::Int(qty)),
    )
}

/// A live venue feed as a dataflow source service.
pub struct LiveFeed {
    venue: Venue,
    symbol: Symbol,
}

impl LiveFeed {
    pub fn new(venue: Venue, symbol: Symbol) -> Self {
        LiveFeed { venue, symbol }
    }
}

impl Service for LiveFeed {
    fn ports(&self) -> Ports {
        Ports::new(&[], &["tick"])
    }

    fn spawn(
        self: Box<Self>,
        io: ServiceIo,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let emit = io.emit;
        let venue = self.venue;
        let symbol = self.symbol.clone();
        tokio::spawn(async move {
            // The resilient streamer reconnects forever; it lives in its own
            // task and is aborted on shutdown (it holds no state worth a drain
            // — the venue is the source of truth for market data).
            let (ttx, mut trx) = tokio::sync::mpsc::channel::<Tick>(4096);
            let streamer = tokio::spawn(async move {
                crate::plugins::ingress::data_source::stream_trades_resilient(venue, &symbol, ttx)
                    .await;
            });
            loop {
                tokio::select! {
                    maybe = trx.recv() => {
                        let Some(tick) = maybe else { break };
                        let Some(ev) = tick_to_event(&tick) else {
                            tracing::warn!("FEED.UNSCALABLE_TICK: dropped");
                            continue;
                        };
                        if emit.send(ev).await.is_err() {
                            break;
                        }
                    }
                    _ = shutdown.changed() => break,
                }
            }
            streamer.abort();
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity};
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    #[test]
    fn a_tick_maps_to_an_exactly_scaled_event() {
        let t = Tick {
            ts: chrono::Utc
                .timestamp_opt(1_704_117_600, 500_000_000)
                .unwrap(),
            symbol: Symbol::new("BTC-USD").unwrap(),
            price: Price(dec!(42123.456789)),
            size: Quantity(dec!(0.25)),
        };
        let ev = tick_to_event(&t).unwrap();
        assert_eq!(ev.measurement, "tick");
        assert_eq!(ev.tags["symbol"], "BTC-USD");
        // 42123.456789 × 1e6, half-up → 42123456789.
        assert_eq!(ev.get_int("px"), Some(42_123_456_789));
        assert_eq!(ev.get_int("qty"), Some(250_000));
        assert_eq!(ev.ts, 1_704_117_600_500_000_000, "nanosecond timestamp");
    }

    /// The rounding is banker's (round-half-to-even) — pinned so the doc
    /// claim stays true: an exact sub-scale midpoint rounds to the EVEN unit.
    #[test]
    fn scaling_uses_bankers_rounding() {
        let mk = |p: Decimal| Tick {
            ts: chrono::Utc.timestamp_opt(1, 0).unwrap(),
            symbol: Symbol::new("BTC-USD").unwrap(),
            price: Price(p),
            size: Quantity(dec!(1)),
        };
        // 0.0000005 × 1e6 = 0.5 → rounds to 0 (even), not 1.
        assert_eq!(
            tick_to_event(&mk(dec!(0.0000005))).unwrap().get_int("px"),
            Some(0)
        );
        // 0.0000015 × 1e6 = 1.5 → rounds to 2 (even).
        assert_eq!(
            tick_to_event(&mk(dec!(0.0000015))).unwrap().get_int("px"),
            Some(2)
        );
    }

    #[test]
    fn an_unscalable_price_is_refused_not_distorted() {
        let t = Tick {
            ts: chrono::Utc.timestamp_opt(1, 0).unwrap(),
            symbol: Symbol::new("BTC-USD").unwrap(),
            price: Price(Decimal::MAX),
            size: Quantity(dec!(1)),
        };
        assert!(
            tick_to_event(&t).is_none(),
            "out of range → dropped, not bent"
        );
    }

    #[test]
    fn the_live_feed_declares_source_ports() {
        let f = LiveFeed::new(Venue::Coinbase, Symbol::new("BTC-USD").unwrap());
        let p = f.ports();
        assert!(p.inputs.is_empty(), "a pure source");
        assert_eq!(p.outputs, vec!["tick"]);
    }
}
