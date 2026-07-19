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

    // And new exposure is still refused.
    let mut allowed = Vec::new();
    for i in 0..4 {
        allowed.extend(s.on_bar(&bar(100.0, i)).orders);
    }
    assert!(
        allowed.is_empty(),
        "the kill switch must still block new exposure, got {:?}",
        allowed.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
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
