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
use crate::core::signal::SignalValue;
use crate::core::{Price, Result, Symbol, Timeframe, Venue};
use crate::data::aggregate::aggregate;
use crate::data::SignalStore;
use crate::engine::clock::{Clock, LiveClock};
use crate::engine::{BrokerRouter, FillConfig, PaperBroker};
use crate::server::supervisor::Supervisor;
use crate::signals::SignalSource;

/// What one closed bar produced.
#[derive(Debug, Default, PartialEq)]
pub struct BarOutcome {
    pub filled: Vec<(String, Decimal)>,
    pub rejected: Vec<(String, &'static str)>,
    /// Signals bots published this bar, already persisted (if a store was
    /// given) and observed forward. Surfaced for logging and tests.
    pub published: Vec<SignalValue>,
}

/// Feed one closed bar to every bot, then execute what risk allowed.
///
/// Split out from the async loop so it is testable without a network: the
/// interesting logic is here, and the loop below is only plumbing.
///
/// `signals`, when present, is where bot publications are **recorded forward**:
/// a bot-published signal accrues history on exactly the same Parquet path as a
/// venue's, so a bot subscribing to it later can be backtested. Recording
/// happens before fills are applied — the publication is a fact about the bar,
/// independent of whether any resulting order filled.
pub fn drive_bar(
    supervisor: &mut Supervisor,
    router: &mut BrokerRouter,
    bar: &crate::core::Bar,
    now: chrono::DateTime<chrono::Utc>,
    signals: Option<&SignalStore>,
) -> Result<BarOutcome> {
    let tick = supervisor.on_bar(bar);

    if let Some(store) = signals {
        if !tick.published.is_empty() {
            store.write(&tick.published)?;
        }
    }

    let mut outcome = BarOutcome {
        rejected: tick.rejections,
        published: tick.published,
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

/// Poll external signal sources, record what they produced, and observe it into
/// the supervisor.
///
/// Called once per drained feed batch, before the bars are driven, so a fresh
/// funding rate is in the book by the time a bot decides on the next bar. A
/// value the supervisor refuses — unregistered name, wrong type — is logged and
/// dropped, and only accepted values are persisted, so the history store never
/// records something no bot could legitimately read.
pub fn ingest_signals(
    supervisor: &mut Supervisor,
    sources: &mut [Box<dyn SignalSource>],
    signals: Option<&SignalStore>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let mut produced: Vec<SignalValue> = Vec::new();
    for source in sources.iter_mut() {
        match source.poll(now) {
            Ok(values) => produced.extend(values),
            Err(e) => tracing::warn!(source = source.name(), "signal source poll failed: {e}"),
        }
    }

    let mut accepted = Vec::with_capacity(produced.len());
    for value in produced {
        let name = value.name.clone();
        match supervisor.observe_signal(value.clone()) {
            Ok(()) => accepted.push(value),
            Err(e) => tracing::warn!(signal = %name, "{}: dropping source signal", e.code()),
        }
    }

    if let Some(store) = signals {
        if !accepted.is_empty() {
            store.write(&accepted)?;
        }
    }
    Ok(())
}

/// Subscribe once and drive the supervisor until the feed closes.
///
/// `signals`, when given, records bot publications forward so their history
/// accrues live — the same store a later backtest reads point-in-time.
/// `sources` are external signal feeds (see [`ingest_signals`]); their
/// producers run on their own tasks and hand values over channels drained here.
pub async fn run(
    state: Arc<Mutex<Supervisor>>,
    last_price: Arc<Mutex<Decimal>>,
    symbol: Symbol,
    tf: Timeframe,
    signals: Option<SignalStore>,
    mut sources: Vec<Box<dyn SignalSource>>,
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

        // Drain external signal feeds before deciding, so a value that arrived
        // since the last tick is in the book by the time a bot reads it. Done
        // under one lock, separate from the per-bar loop below.
        if !sources.is_empty() {
            let mut sup = state.lock().expect("supervisor lock");
            if let Err(e) = ingest_signals(&mut sup, &mut sources, signals.as_ref(), clock.now()) {
                tracing::error!("signal ingest failed: {e}");
            }
        }

        // Only CLOSED buckets are visible; the in-progress bar is withheld.
        let bars = aggregate(&ticks, tf, Venue::Coinbase, clock.now());
        if bars.len() <= emitted {
            continue;
        }

        for bar in &bars[emitted..] {
            let mut sup = state.lock().expect("supervisor lock");
            match drive_bar(&mut sup, &mut router, bar, clock.now(), signals.as_ref()) {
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
            let out = drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now(), None).unwrap();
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
            drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now(), None).unwrap();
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
            let out = drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now(), None).unwrap();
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
            if drive_bar(&mut sup, &mut empty, &bar(100.0, i), Utc::now(), None).is_err() {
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
            filled += drive_bar(&mut sup, &mut router, &bar(100.0, i), Utc::now(), None)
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

        let out = drive_bar(&mut sup, &mut broker, &other, Utc::now(), None).unwrap();
        assert_eq!(out, BarOutcome::default());
    }

    // -- signals through the runner ---------------------------------------

    use crate::core::signal::{SignalDatum, SignalName};
    use crate::core::SignalSpec;
    use crate::signals::SignalSource;
    use chrono::Duration;

    const PUBLISHER: &str = r#"
        fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                         indicators: #{ a: sma(1) },
                         publish: #{ regime: #{ kind: "text", staleness: "6h" } } } }
        fn on_bar(ctx) { ctx.publish("regime", "risk_off"); 1.0 }
    "#;

    /// A source that hands out one value the first time it is polled.
    struct OneShot {
        specs: Vec<SignalSpec>,
        value: Option<SignalValue>,
    }
    impl SignalSource for OneShot {
        fn name(&self) -> &str {
            "oneshot"
        }
        fn signals(&self) -> Vec<SignalSpec> {
            self.specs.clone()
        }
        fn poll(&mut self, _now: chrono::DateTime<Utc>) -> Result<Vec<SignalValue>> {
            Ok(self.value.take().into_iter().collect())
        }
    }

    /// **A bot publication is recorded forward into the signal store**, so a
    /// later backtest can read it point-in-time.
    #[test]
    fn a_bot_publication_is_persisted_to_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());

        let mut sup = Supervisor::new(dec!(100000));
        sup.register_signal_specs(&[SignalSpec::text("regime", Duration::hours(6)).unwrap()])
            .unwrap();
        sup.add(
            BotHandle::new(
                "pub",
                sym(),
                Box::new(RhaiBot::compile("pub", PUBLISHER).unwrap()),
            ),
            dec!(0.05),
        )
        .unwrap();
        let mut broker = router_with_sim();

        let out = drive_bar(
            &mut sup,
            &mut broker,
            &bar(100.0, 0),
            Utc::now(),
            Some(&store),
        )
        .unwrap();
        assert_eq!(out.published.len(), 1);

        let name = SignalName::new("regime").unwrap();
        let stored = store.read(&name).unwrap();
        assert_eq!(stored.len(), 1, "the publication was recorded");
        assert_eq!(stored[0].value, SignalDatum::Text("risk_off".into()));
    }

    /// **An external source's value is observed and recorded.**
    #[test]
    fn ingest_records_and_observes_an_external_signal() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());

        let mut sup = Supervisor::new(dec!(100000));
        sup.register_source_signals(
            "feed",
            &[SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
        )
        .unwrap();

        let name = SignalName::new("funding_rate").unwrap();
        let value = SignalValue::immediate(
            name.clone(),
            bar(100.0, 0).ts_close,
            SignalDatum::Float(0.01),
        )
        .unwrap();
        let mut sources: Vec<Box<dyn SignalSource>> = vec![Box::new(OneShot {
            specs: vec![SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
            value: Some(value),
        })];

        ingest_signals(&mut sup, &mut sources, Some(&store), Utc::now()).unwrap();

        // Observed into the book...
        assert!(sup.peek_signal(&name).is_some(), "value is in the book");
        // ...and recorded forward.
        assert_eq!(store.read(&name).unwrap().len(), 1);
    }

    /// A source producing a signal the supervisor never registered is dropped,
    /// and nothing is written for it.
    #[test]
    fn ingest_drops_an_unregistered_signal() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let mut sup = Supervisor::new(dec!(100000)); // registers nothing

        let name = SignalName::new("funding_rate").unwrap();
        let value = SignalValue::immediate(
            name.clone(),
            bar(100.0, 0).ts_close,
            SignalDatum::Float(0.01),
        )
        .unwrap();
        let mut sources: Vec<Box<dyn SignalSource>> = vec![Box::new(OneShot {
            specs: vec![SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
            value: Some(value),
        })];

        ingest_signals(&mut sup, &mut sources, Some(&store), Utc::now()).unwrap();
        assert!(
            sup.peek_signal(&name).is_none(),
            "unregistered value refused"
        );
        assert!(store.read(&name).unwrap().is_empty(), "nothing recorded");
    }

    /// **End to end through the channel adapter.** A producer sends a value over
    /// a channel; `ingest_signals` drains the `ChannelSignalSource`, observes it,
    /// and a subscribed bot reads it on the next bar — the exact path a deploy's
    /// HTTP source config produces.
    #[tokio::test]
    async fn a_channel_fed_source_reaches_a_bot_through_the_loop() {
        use crate::signals::ChannelSignalSource;

        const CONSUMER: &str = r#"
            fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                             indicators: #{ a: sma(1) },
                             subscribe: ["regime"] } }
            fn on_bar(ctx) {
                if ctx.signal("regime") == "risk_off" { 0.0 } else { 1.0 }
            }
        "#;

        let mut sup = Supervisor::new(dec!(100000));
        let spec = SignalSpec::text("regime", Duration::hours(6)).unwrap();
        sup.register_source_signals("feed", std::slice::from_ref(&spec))
            .unwrap();
        sup.add(
            BotHandle::new(
                "con",
                sym(),
                Box::new(RhaiBot::compile("con", CONSUMER).unwrap()),
            ),
            dec!(0.1),
        )
        .unwrap();
        let mut broker = router_with_sim();

        let (chan, tx) = ChannelSignalSource::new("feed", vec![spec], 8);
        let mut sources: Vec<Box<dyn SignalSource>> = vec![Box::new(chan)];

        // The producer publishes risk_off, available at bar 0's close.
        let b0 = bar(100.0, 0);
        tx.send(
            SignalValue::immediate(
                SignalName::new("regime").unwrap(),
                b0.ts_close,
                SignalDatum::Text("risk_off".into()),
            )
            .unwrap(),
        )
        .await
        .unwrap();

        // Bar 0: value ingested but not yet visible (the one-bar lag).
        ingest_signals(&mut sup, &mut sources, None, Utc::now()).unwrap();
        drive_bar(&mut sup, &mut broker, &b0, Utc::now(), None).unwrap();
        assert_eq!(sup.get("con").unwrap().last_target, Some(1.0));

        // Bar 1: risk_off is now visible, so the bot flattens.
        drive_bar(&mut sup, &mut broker, &bar(100.0, 1), Utc::now(), None).unwrap();
        assert_eq!(
            sup.get("con").unwrap().last_target,
            Some(0.0),
            "the channel-fed signal flattened the bot one bar later"
        );
    }
}
