//! Drives a supervisor from one live feed.
//!
//! **One subscription, fanned out inside the process.** N bots on the same
//! instrument cost exactly one websocket connection — opening one per bot
//! would burn venue rate limits receiving identical data, and would give each
//! bot a slightly different view of the market after any reconnect.

use std::sync::{Arc, Mutex};

use rust_decimal::Decimal;
use tokio::sync::mpsc;

use crate::core::event::Tick;
use crate::core::{Price, Result, Symbol, Timeframe, Venue};
use crate::data::aggregate::aggregate;
use crate::engine::clock::{Clock, LiveClock};
use crate::engine::{BrokerRouter, FillConfig, PaperBroker};
use crate::server::supervisor::Supervisor;

/// What one closed bar produced.
#[derive(Debug, Default, PartialEq)]
pub struct BarOutcome {
    pub filled: Vec<(String, Decimal)>,
    pub rejected: Vec<(String, &'static str)>,
}

/// Feed one closed bar to every bot, then execute what risk allowed.
///
/// Split out from the async loop so it is testable without a network: the
/// interesting logic is here, and the loop below is only plumbing.
pub fn drive_bar(
    supervisor: &mut Supervisor,
    router: &mut BrokerRouter,
    bar: &crate::core::Bar,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<BarOutcome> {
    let tick = supervisor.on_bar(bar);
    let mut outcome = BarOutcome {
        rejected: tick.rejections,
        ..Default::default()
    };

    for (bot, order) in tick.orders {
        // Routed by the order's venue. An unconfigured venue errors rather
        // than silently dropping — a dropped order is indistinguishable from a
        // strategy that chose not to trade.
        let fill = router.submit(&order, bar.close, now)?;
        let signed = match fill.side {
            crate::core::event::Side::Buy => fill.qty.0,
            crate::core::event::Side::Sell => -fill.qty.0,
        };
        supervisor.apply_fill(&bot, signed);
        outcome.filled.push((bot, signed));
    }
    Ok(outcome)
}

/// Subscribe once and drive the supervisor until the feed closes.
pub async fn run(
    state: Arc<Mutex<Supervisor>>,
    last_price: Arc<Mutex<Decimal>>,
    symbol: Symbol,
    tf: Timeframe,
) -> Result<()> {
    let clock = LiveClock;
    let mut router = BrokerRouter::new();
    router.register(
        Venue::Coinbase,
        Box::new(PaperBroker::new(FillConfig::default())),
    );

    let (tx, mut rx) = mpsc::channel::<Tick>(4096);
    let feed_symbol = symbol.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::venues::coinbase_ws::stream_trades(&feed_symbol, tx).await {
            tracing::error!("VENUE.UNAVAILABLE: {e}");
        }
    });

    let mut ticks: Vec<Tick> = Vec::new();
    let mut emitted = 0usize;

    while let Some(tick) = rx.recv().await {
        *last_price.lock().expect("price lock") = tick.price.0;
        ticks.push(tick);

        // Only CLOSED buckets are visible; the in-progress bar is withheld.
        let bars = aggregate(&ticks, tf, Venue::Coinbase, clock.now());
        if bars.len() <= emitted {
            continue;
        }

        for bar in &bars[emitted..] {
            let mut sup = state.lock().expect("supervisor lock");
            match drive_bar(&mut sup, &mut router, bar, clock.now()) {
                Ok(outcome) => {
                    for (bot, qty) in &outcome.filled {
                        tracing::info!(bot = %bot, qty = %qty, price = %bar.close, "fill");
                    }
                    for (bot, code) in &outcome.rejected {
                        tracing::warn!(bot = %bot, code = %code, "order refused");
                    }
                }
                Err(e) => tracing::error!("bar failed: {e}"),
            }
        }
        emitted = bars.len();
    }
    let _ = Price(Decimal::ZERO);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Bar, Quantity};
    use crate::engine::SimulatedBroker;
    use crate::script::RhaiBot;
    use crate::server::supervisor::BotHandle;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    const LONG: &str = r#"
        fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                         indicators: #{ a: sma(2) } } }
        fn on_bar(ctx) { 1.0 }
    "#;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    fn bar(close: f64, i: i64) -> Bar {
        let p = Price(Decimal::try_from(close).unwrap());
        Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::H1,
            Utc.timestamp_opt(1_704_117_600 + i * 3600, 0).unwrap(),
            p,
            p,
            p,
            p,
            Quantity(Decimal::ONE),
        )
    }

    fn router_with_sim() -> BrokerRouter {
        let mut r = BrokerRouter::new();
        r.register(
            Venue::Coinbase,
            Box::new(SimulatedBroker::new(FillConfig {
                fee_bps: 0,
                slippage_bps: 0,
            })),
        );
        r
    }

    fn supervisor_with(n: usize, sleeve: Decimal) -> Supervisor {
        let mut s = Supervisor::new(dec!(100000));
        for i in 0..n {
            let name = format!("bot{i}");
            s.add(
                BotHandle::new(
                    name.clone(),
                    sym(),
                    Box::new(RhaiBot::compile(name, LONG).unwrap()),
                ),
                sleeve,
            )
            .unwrap();
        }
        s
    }

    /// **One bar reaches every bot.** This is the shared-subscription property:
    /// N bots on one instrument see identical data from one feed.
    #[test]
    fn one_bar_drives_every_bot() {
        let mut sup = supervisor_with(3, dec!(0.05));
        let mut broker = router_with_sim();

        let mut filled = Vec::new();
        for i in 0..4 {
            let out = drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now()).unwrap();
            filled.extend(out.filled);
        }

        let names: Vec<&str> = filled.iter().map(|(n, _)| n.as_str()).collect();
        for expected in ["bot0", "bot1", "bot2"] {
            assert!(
                names.contains(&expected),
                "{expected} never traded: {names:?}"
            );
        }
    }

    /// Fills update the originating bot's book, so per-bot attribution holds.
    #[test]
    fn fills_are_attributed_to_the_bot_that_asked() {
        let mut sup = supervisor_with(2, dec!(0.05));
        let mut broker = router_with_sim();
        for i in 0..4 {
            drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now()).unwrap();
        }
        assert!(sup.get("bot0").unwrap().position > Decimal::ZERO);
        assert!(sup.get("bot1").unwrap().position > Decimal::ZERO);
    }

    /// Orders refused by risk are reported, not silently dropped — otherwise
    /// the operator cannot tell a quiet strategy from a blocked one.
    #[test]
    fn refused_orders_are_reported() {
        // Two bots at 40% each: together far past the 30% concentration cap.
        let mut sup = supervisor_with(2, dec!(0.4));
        let mut broker = router_with_sim();

        let mut rejected = Vec::new();
        for i in 0..4 {
            let out = drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now()).unwrap();
            rejected.extend(out.rejected);
        }
        assert!(!rejected.is_empty(), "the cap must refuse something");
    }

    /// **Many brokers, one engine.** A venue with no broker registered ERRORS
    /// rather than silently dropping the order — a dropped order is
    /// indistinguishable from a strategy that chose not to trade.
    #[test]
    fn an_order_for_an_unconfigured_venue_is_refused() {
        let mut sup = supervisor_with(1, dec!(0.05));
        let mut empty = BrokerRouter::new();

        let mut failed = false;
        for i in 0..4 {
            if drive_bar(&mut sup, &mut empty, &bar(100.0, i), Utc::now()).is_err() {
                failed = true;
            }
        }
        assert!(failed, "an unrouted order must surface as an error");
    }

    #[test]
    fn a_registered_venue_routes_successfully() {
        let mut sup = supervisor_with(1, dec!(0.05));
        let mut router = router_with_sim();
        let mut filled = 0;
        for i in 0..4 {
            filled += drive_bar(&mut sup, &mut router, &bar(100.0, i), Utc::now())
                .unwrap()
                .filled
                .len();
        }
        assert!(filled > 0);
    }

    #[test]
    fn a_bar_for_another_instrument_is_ignored() {
        let mut sup = supervisor_with(2, dec!(0.05));
        let mut broker = router_with_sim();
        let mut other = bar(100.0, 0);
        other.symbol = Symbol::new("ETH-USD").unwrap();

        let out = drive_bar(&mut sup, &mut broker, &other, Utc::now()).unwrap();
        assert_eq!(out, BarOutcome::default());
    }
}
