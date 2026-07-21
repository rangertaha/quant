//! M5 gate: multiple bots, distinct sleeves, one feed, atomic flatten.

use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use quant::core::{Bar, Price, Quantity, Symbol, Timeframe, Venue};
use quant::script::RhaiBot;
use quant::server::supervisor::{BotHandle, BotState, Supervisor};

fn always_long() -> &'static str {
    r#"
    fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                     indicators: #{ a: sma(2) } } }
    fn on_bar(ctx) { 1.0 }
    "#
}

fn always_flat() -> &'static str {
    r#"
    fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                     indicators: #{ a: sma(2) } } }
    fn on_bar(ctx) { 0.0 }
    "#
}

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

/// Sleeves are deliberately below the 30% global concentration cap.
///
/// A sleeve LARGER than the global cap makes a bot permanently unfillable: it
/// would emit an order every bar and have it refused every bar. Validation
/// should catch that at submission (VALIDATION.SLEEVE_EXCEEDS_GLOBAL_CAP)
/// rather than letting it surface as an inexplicable stream of rejections —
/// see `a_sleeve_larger_than_the_global_cap_can_never_fill` below.
fn three_bots() -> Supervisor {
    let mut s = Supervisor::new(dec!(100000));
    s.add(
        BotHandle::new(
            "alpha",
            sym(),
            Box::new(RhaiBot::compile("alpha", always_long()).unwrap()),
        ),
        dec!(0.2),
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "beta",
            sym(),
            Box::new(RhaiBot::compile("beta", always_long()).unwrap()),
        ),
        dec!(0.05),
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "gamma",
            sym(),
            Box::new(RhaiBot::compile("gamma", always_flat()).unwrap()),
        ),
        dec!(0.1),
    )
    .unwrap();
    s
}

/// **The M5 gate, part one.** Three bots run concurrently with distinct
/// sleeves off one feed.
#[test]
fn three_bots_run_concurrently_with_distinct_sleeves() {
    let mut s = three_bots();
    assert_eq!(s.allocator.sleeve("alpha"), dec!(0.2));
    assert_eq!(s.allocator.sleeve("beta"), dec!(0.05));
    assert_eq!(s.allocator.sleeve("gamma"), dec!(0.1));
    assert_eq!(s.allocator.total_allocated(), dec!(0.35));

    // Bots emit only on a CHANGE of target, so accumulate across bars rather
    // than inspecting a single tick.
    let mut names: Vec<String> = Vec::new();
    for i in 0..4 {
        for (n, _) in s.on_bar(&bar(100.0, i)).orders {
            names.push(n);
        }
    }
    let names: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
    assert!(names.contains(&"alpha"), "alpha should want a position");
    assert!(names.contains(&"beta"));
    assert!(!names.contains(&"gamma"), "gamma targets flat");
}

/// Bots iterate in a fixed order, so which bot hits a shared limit first is
/// reproducible rather than dependent on insertion order.
#[test]
fn bot_iteration_order_is_deterministic() {
    let run = || {
        let mut s = three_bots();
        let mut names = Vec::new();
        for i in 0..3 {
            for (n, _) in s.on_bar(&bar(100.0, i)).orders {
                names.push(n);
            }
        }
        names
    };
    assert_eq!(run(), run());
}

/// Per-bot limits do not compose. Two bots each inside their own sleeve must
/// not collectively breach the portfolio-level concentration cap.
#[test]
fn portfolio_risk_stops_bots_stacking_into_one_instrument() {
    let mut s = Supervisor::new(dec!(100000));
    // Two bots, 40% each — together 80% of equity in one instrument, well past
    // the 30% global cap.
    s.add(
        BotHandle::new(
            "a",
            sym(),
            Box::new(RhaiBot::compile("a", always_long()).unwrap()),
        ),
        dec!(0.4),
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "b",
            sym(),
            Box::new(RhaiBot::compile("b", always_long()).unwrap()),
        ),
        dec!(0.4),
    )
    .unwrap();

    let mut orders = Vec::new();
    let mut rejections = Vec::new();
    for i in 0..4 {
        let tick = s.on_bar(&bar(100.0, i));
        orders.extend(tick.orders);
        rejections.extend(tick.rejections);
    }

    assert!(
        !rejections.is_empty(),
        "the second bot must be refused: allowed {:?}",
        orders.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    assert!(rejections
        .iter()
        .any(|(_, code)| *code == "RISK.GLOBAL_CONCENTRATION"));
}

/// **The M5 gate, part two.** Flatten-all closes every position in one pass.
#[test]
fn flatten_all_closes_every_position_in_one_decision() {
    let mut s = three_bots();
    s.apply_fill("alpha", dec!(10));
    s.apply_fill("beta", dec!(5));
    // gamma stays flat.

    let orders = s.flatten_all(Price(dec!(100)));

    assert_eq!(
        orders.len(),
        2,
        "only bots holding a position need an order"
    );
    for (name, order) in &orders {
        assert_eq!(order.side, quant::core::event::Side::Sell, "{name} is long");
    }
    assert_eq!(s.get("alpha").unwrap().state, BotState::Flattening);
    assert_eq!(s.get("beta").unwrap().state, BotState::Flattening);
    assert_eq!(
        s.get("gamma").unwrap().state,
        BotState::Stopped,
        "an already-flat bot is done, not flattening"
    );
}

/// Flatten works with the kill switch engaged — that is exactly when it is
/// needed. The carve-out is computed from the exposure delta, not the name.
#[test]
fn flatten_works_while_the_kill_switch_is_engaged() {
    let mut s = three_bots();
    s.kill_switch = true;
    s.apply_fill("alpha", dec!(10));

    let orders = s.flatten_all(Price(dec!(100)));
    assert_eq!(orders.len(), 1);

    // `on_bar` now EXECUTES the flatten: alpha's reducing close is emitted (and
    // re-emitted each bar until it fills, since this test never applies the fill),
    // permitted even under the kill switch — reducing orders are exempt, which is
    // exactly why flatten works during an incident. What must NEVER appear is a
    // NEW long (a Buy): the kill switch still blocks opening exposure.
    let mut emitted = Vec::new();
    for i in 0..4 {
        emitted.extend(s.on_bar(&bar(100.0, i)).orders);
    }
    assert!(
        !emitted.is_empty(),
        "the flatten close must execute even with the kill switch engaged"
    );
    for (name, order) in &emitted {
        assert_eq!(
            order.side,
            quant::core::event::Side::Sell,
            "{name} opened new (long) exposure under the kill switch"
        );
    }
}

#[test]
fn a_short_position_flattens_by_buying() {
    let mut s = three_bots();
    s.apply_fill("alpha", dec!(-4));
    let orders = s.flatten_all(Price(dec!(100)));
    assert_eq!(orders[0].1.side, quant::core::event::Side::Buy);
    assert_eq!(orders[0].1.qty, Quantity(dec!(4)));
}

#[test]
fn paused_bots_stop_deciding_but_keep_their_position() {
    let mut s = three_bots();
    s.apply_fill("alpha", dec!(10));
    s.pause(&["alpha".into()]);

    let mut allowed = Vec::new();
    for i in 0..4 {
        allowed.extend(s.on_bar(&bar(100.0, i)).orders);
    }
    assert!(!allowed.iter().any(|(n, _)| n == "alpha"));
    assert_eq!(
        s.get("alpha").unwrap().position,
        dec!(10),
        "position retained"
    );
}

#[test]
fn sleeves_cannot_be_over_allocated() {
    let mut s = Supervisor::new(dec!(100000));
    s.add(
        BotHandle::new(
            "a",
            sym(),
            Box::new(RhaiBot::compile("a", always_long()).unwrap()),
        ),
        dec!(0.6),
    )
    .unwrap();
    let err = s.add(
        BotHandle::new(
            "b",
            sym(),
            Box::new(RhaiBot::compile("b", always_long()).unwrap()),
        ),
        dec!(0.5),
    );
    assert!(err.is_err(), "0.6 + 0.5 exceeds the fee-headroom cap");
}

/// A sleeve larger than the global concentration cap makes a bot permanently
/// unfillable — it emits an order every bar and is refused every bar.
///
/// This is worth pinning because the failure is silent and confusing: nothing
/// is "broken", the bot simply never trades. Validation should reject the
/// configuration at submission instead.
#[test]
fn a_sleeve_larger_than_the_global_cap_can_never_fill() {
    let mut s = Supervisor::new(dec!(100000));
    // 40% sleeve, 30% global cap: target(1.0) is 40% of equity.
    s.add(
        BotHandle::new(
            "greedy",
            sym(),
            Box::new(RhaiBot::compile("g", always_long()).unwrap()),
        ),
        dec!(0.4),
    )
    .unwrap();

    let mut orders = Vec::new();
    let mut rejections = Vec::new();
    for i in 0..4 {
        let tick = s.on_bar(&bar(100.0, i));
        orders.extend(tick.orders);
        rejections.extend(tick.rejections);
    }

    assert!(orders.is_empty(), "it can never fill");
    assert!(rejections
        .iter()
        .any(|(_, c)| *c == "RISK.GLOBAL_CONCENTRATION"));
}

// ---------------------------------------------------------------------------
// Signals wired through the live loop
// ---------------------------------------------------------------------------

use chrono::Duration;
use quant::core::signal::{SignalDatum, SignalName, SignalValue};
use quant::core::SignalSpec;

fn name(s: &str) -> SignalName {
    SignalName::new(s).unwrap()
}

/// A bot that flattens whenever an external `regime` signal reads `risk_off`.
///
/// `sma(1)` converges on the first bar, so the script runs from bar 0 and the
/// tests do not have to warm an indicator before exercising signals.
fn regime_aware() -> &'static str {
    r#"
    fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                     indicators: #{ a: sma(1) },
                     subscribe: ["regime"] } }
    fn on_bar(ctx) {
        if ctx.signal("regime") == "risk_off" { 0.0 } else { 1.0 }
    }
    "#
}

/// **An external signal reaches a running bot and changes its decision.**
#[test]
fn a_subscribed_bot_reads_an_external_signal() {
    let mut s = Supervisor::new(dec!(100000));
    s.register_source_signals(
        "feed",
        &[SignalSpec::text("regime", Duration::hours(6)).unwrap()],
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "risk",
            sym(),
            Box::new(RhaiBot::compile("risk", regime_aware()).unwrap()),
        ),
        dec!(0.2),
    )
    .unwrap();

    // No signal yet: the bot wants to be long, so it emits a buy.
    let tick = s.on_bar(&bar(100.0, 0));
    assert_eq!(tick.orders.len(), 1, "long with no regime signal");
    assert_eq!(s.get("risk").unwrap().last_target, Some(1.0));

    // A risk_off regime becomes available at the first bar's close, so it is
    // visible from the second bar (the one-bar lag). The bot should now flatten.
    let regime = SignalValue::immediate(
        name("regime"),
        bar(100.0, 0).ts_close,
        SignalDatum::Text("risk_off".into()),
    )
    .unwrap();
    s.observe_signal(regime).unwrap();

    s.on_bar(&bar(100.0, 1));
    assert_eq!(
        s.get("risk").unwrap().last_target,
        Some(0.0),
        "risk_off flattens the bot"
    );
}

/// **The one-bar lag, end to end.** A value observed at a bar's close must not
/// be visible to a decision on that same close.
#[test]
fn an_external_signal_is_not_visible_on_the_bar_it_arrives() {
    let mut s = Supervisor::new(dec!(100000));
    s.register_source_signals(
        "feed",
        &[SignalSpec::text("regime", Duration::hours(6)).unwrap()],
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "risk",
            sym(),
            Box::new(RhaiBot::compile("risk", regime_aware()).unwrap()),
        ),
        dec!(0.2),
    )
    .unwrap();

    // Observe risk_off available exactly at bar 0's close, then decide on bar 0.
    let b0 = bar(100.0, 0);
    s.observe_signal(
        SignalValue::immediate(
            name("regime"),
            b0.ts_close,
            SignalDatum::Text("risk_off".into()),
        )
        .unwrap(),
    )
    .unwrap();

    s.on_bar(&b0);
    assert_eq!(
        s.get("risk").unwrap().last_target,
        Some(1.0),
        "a value available at this close is not readable on this close"
    );
}

/// A signal past its freshness budget is not staged — the bot reads the safe
/// default rather than acting on a stale figure.
#[test]
fn a_stale_signal_is_not_staged() {
    let mut s = Supervisor::new(dec!(100000));
    // Budget of one hour.
    s.register_source_signals(
        "feed",
        &[SignalSpec::text("regime", Duration::hours(1)).unwrap()],
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "risk",
            sym(),
            Box::new(RhaiBot::compile("risk", regime_aware()).unwrap()),
        ),
        dec!(0.2),
    )
    .unwrap();

    // risk_off refers to bar 0's close; by bar 3 it is three hours old.
    s.observe_signal(
        SignalValue::immediate(
            name("regime"),
            bar(100.0, 0).ts_close,
            SignalDatum::Text("risk_off".into()),
        )
        .unwrap(),
    )
    .unwrap();

    let _ = s.on_bar(&bar(100.0, 1)); // still fresh here (1h old) → flat
    assert_eq!(s.get("risk").unwrap().last_target, Some(0.0));

    let _ = s.on_bar(&bar(100.0, 3)); // 3h old, past the 1h budget → not staged
    assert_eq!(
        s.get("risk").unwrap().last_target,
        Some(1.0),
        "a stale regime is dropped, so the bot goes long again"
    );
}

/// **Bot-to-bot, end to end.** A publisher sets `regime`; a consumer reads it —
/// but only on the bar after it was published.
#[test]
fn one_bot_publishes_a_signal_another_consumes() {
    let publisher = r#"
        fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                         indicators: #{ a: sma(1) },
                         publish: #{ regime: #{ kind: "text", staleness: "6h" } } } }
        fn on_bar(ctx) { ctx.publish("regime", "risk_off"); 1.0 }
    "#;

    let mut s = Supervisor::new(dec!(100000));
    // The publisher's declared signal must be registered so the consumer can
    // subscribe and so the published value validates.
    s.register_signal_specs(&[SignalSpec::text("regime", Duration::hours(6)).unwrap()])
        .unwrap();

    // "aaa" sorts before "zzz", so the publisher runs first each bar — but the
    // lag must make that irrelevant.
    s.add(
        BotHandle::new(
            "aaa_pub",
            sym(),
            Box::new(RhaiBot::compile("p", publisher).unwrap()),
        ),
        dec!(0.1),
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "zzz_con",
            sym(),
            Box::new(RhaiBot::compile("c", regime_aware()).unwrap()),
        ),
        dec!(0.1),
    )
    .unwrap();

    // Bar 0: publisher emits risk_off at this close; consumer cannot see it yet.
    let tick = s.on_bar(&bar(100.0, 0));
    assert_eq!(
        tick.published.len(),
        1,
        "the publication is surfaced to persist"
    );
    assert_eq!(tick.published[0].name, name("regime"));
    assert_eq!(
        s.get("zzz_con").unwrap().last_target,
        Some(1.0),
        "consumer has not seen the signal on the publishing bar"
    );

    // Bar 1: now the consumer reads risk_off and flattens.
    s.on_bar(&bar(100.0, 1));
    assert_eq!(
        s.get("zzz_con").unwrap().last_target,
        Some(0.0),
        "one bar later, the published signal is visible and flattens the consumer"
    );
}

/// An out-of-band value for a signal no source registered is refused, so a
/// stray feed cannot inject an unknown signal into the book.
#[test]
fn an_unregistered_external_signal_is_refused() {
    let mut s = Supervisor::new(dec!(100000));
    let stray = SignalValue::immediate(
        name("regime"),
        bar(100.0, 0).ts_close,
        SignalDatum::Text("x".into()),
    )
    .unwrap();
    let err = s.observe_signal(stray).expect_err("must refuse");
    assert_eq!(err.code(), "VALIDATION.UNKNOWN_SIGNAL");
}

// ---------------------------------------------------------------------------
// on_signal — immediate reaction
// ---------------------------------------------------------------------------

/// A bot that flattens the instant funding goes above a threshold, without
/// waiting for a bar.
fn funding_reactive() -> &'static str {
    r#"
    fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                     indicators: #{ a: sma(1) },
                     subscribe: ["funding_rate"] } }
    fn on_bar(ctx) { 1.0 }
    fn on_signal(ctx, sig) {
        if sig.name == "funding_rate" && sig.value > 0.01 { 0.0 }
    }
    "#
}

/// **on_signal produces orders through the same sizing and risk path as a
/// bar.** A subscribed bot reacts to a signal arrival immediately, between bars.
#[test]
fn on_signal_reacts_immediately_and_is_risk_gated() {
    let mut s = Supervisor::new(dec!(100000));
    s.register_source_signals(
        "feed",
        &[SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
    )
    .unwrap();
    s.add(
        BotHandle::new(
            "react",
            sym(),
            Box::new(RhaiBot::compile("react", funding_reactive()).unwrap()),
        ),
        dec!(0.2),
    )
    .unwrap();

    // Warm the bot long with a bar, and apply the fill so it holds a position
    // to flatten (the supervisor decides; the runner fills, so we fill by hand).
    s.on_bar(&bar(100.0, 0));
    assert_eq!(s.get("react").unwrap().last_target, Some(1.0));
    s.apply_fill("react", dec!(200));

    // A low funding rate does not trip the handler — no change.
    let low = SignalValue::immediate(
        name("funding_rate"),
        bar(100.0, 1).ts_close,
        SignalDatum::Float(0.005),
    )
    .unwrap();
    let tick = s.on_signal(&low, Price(dec!(100)));
    assert!(tick.orders.is_empty(), "below threshold, no reaction");
    assert_eq!(s.get("react").unwrap().last_target, Some(1.0));

    // A spike trips it: the bot flattens immediately, and the order is real.
    let spike = SignalValue::immediate(
        name("funding_rate"),
        bar(100.0, 2).ts_close,
        SignalDatum::Float(0.02),
    )
    .unwrap();
    let tick = s.on_signal(&spike, Price(dec!(100)));
    assert_eq!(
        s.get("react").unwrap().last_target,
        Some(0.0),
        "the funding spike flattened the bot between bars"
    );
    assert_eq!(tick.orders.len(), 1, "the reaction produced an order");
}

/// A bot not subscribed to the arriving signal is never fired.
#[test]
fn on_signal_only_fires_subscribed_bots() {
    let mut s = Supervisor::new(dec!(100000));
    s.register_source_signals(
        "feed",
        &[SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
    )
    .unwrap();
    // always_long subscribes to nothing.
    s.add(
        BotHandle::new(
            "plain",
            sym(),
            Box::new(RhaiBot::compile("plain", always_long()).unwrap()),
        ),
        dec!(0.2),
    )
    .unwrap();

    let spike = SignalValue::immediate(
        name("funding_rate"),
        bar(100.0, 0).ts_close,
        SignalDatum::Float(0.02),
    )
    .unwrap();
    let tick = s.on_signal(&spike, Price(dec!(100)));
    assert!(tick.orders.is_empty(), "an unsubscribed bot never reacts");
    assert_eq!(s.get("plain").unwrap().last_target, None);
}
