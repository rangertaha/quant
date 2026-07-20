//! M3 gate: crash recovery.
//!
//! The property: the process may be killed at any moment, and restarting must
//! reproduce state exactly. That is only true if every order is logged and
//! fsynced BEFORE the broker is called, and if replay is a fold rather than a
//! re-execution.

use chrono::Utc;
use rust_decimal_macros::dec;

use quant::store::log::Record;
use quant::store::{EventStore, Projection};

fn submitted(i: usize) -> Record {
    Record::OrderSubmitted {
        client_order_id: format!("cli_{i}"),
        symbol: "BTC-USD".into(),
        side: "Buy".into(),
        qty: "0.1".into(),
    }
}

fn filled(i: usize, side: &str) -> Record {
    Record::OrderFilled {
        client_order_id: format!("cli_{i}"),
        symbol: "BTC-USD".into(),
        side: side.into(),
        qty: "0.1".into(),
        price: "42000".into(),
        fee: "2.52".into(),
    }
}

/// **The M3 gate.** Kill the process mid-session; restart; state matches.
#[test]
fn state_survives_an_abrupt_death() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");

    let before = {
        let log = EventStore::open(&path).unwrap();
        for i in 0..40 {
            log.append(Utc::now(), Some("btc_sma"), &submitted(i))
                .unwrap();
            log.append(
                Utc::now(),
                Some("btc_sma"),
                &filled(i, if i % 2 == 0 { "Buy" } else { "Sell" }),
            )
            .unwrap();
        }
        Projection::replay(&log).unwrap()
        // The log is dropped here without any shutdown sequence — as if the
        // process had been killed.
    };

    let after = {
        let log = EventStore::open(&path).unwrap();
        Projection::replay(&log).unwrap()
    };

    assert_eq!(before, after, "replayed state must match exactly");
    assert_eq!(after.orders_filled, 40);
    assert_eq!(after.position("BTC-USD"), dec!(0));
    // Assert CASH too. An alternating buy/sell fixture leaves position at zero
    // even if the sign convention were inverted wholesale — cash would not
    // survive that.
    assert_eq!(after.fees_paid, dec!(100.8), "40 fills x 2.52");
    assert_eq!(after.cash, dec!(-100.8), "flat, so only fees moved cash");
}

/// A crash *between* logging an order and it filling must leave a recoverable
/// record — not an untracked live order.
#[test]
fn an_order_logged_but_never_filled_is_still_known_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");

    {
        let log = EventStore::open(&path).unwrap();
        log.append(Utc::now(), Some("b"), &submitted(1)).unwrap();
        log.append(Utc::now(), Some("b"), &filled(1, "Buy"))
            .unwrap();
        // Submitted, then death before any fill arrives.
        log.append(Utc::now(), Some("b"), &submitted(2)).unwrap();
    }

    let p = Projection::replay(&EventStore::open(&path).unwrap()).unwrap();
    assert_eq!(p.orders_submitted, 2);
    assert_eq!(p.orders_filled, 1);
    assert_eq!(
        p.orders_submitted - p.orders_filled,
        1,
        "the in-flight order must be visible so recovery can resolve it"
    );
}

/// A snapshot is a cache of a fold. If it disagrees with replaying from
/// genesis, every subsequent restart is silently corrupt — so it is verified,
/// not trusted.
#[test]
fn a_snapshot_is_verified_against_replay_from_genesis() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let log = EventStore::open(&path).unwrap();

    for i in 0..20 {
        log.append(Utc::now(), Some("b"), &filled(i, "Buy"))
            .unwrap();
    }
    Projection::replay(&log)
        .unwrap()
        .save_snapshot(&log)
        .unwrap();

    for i in 20..30 {
        log.append(Utc::now(), Some("b"), &filled(i, "Sell"))
            .unwrap();
    }

    let restored = Projection::restore(&log).unwrap();
    let genesis = Projection::replay(&log).unwrap();
    assert_eq!(
        restored, genesis,
        "snapshot + tail must equal a full replay"
    );
}

/// Reconciliation is itself an event, so replay reproduces the
/// post-reconciliation truth. Without this, state is a projection of
/// (log join venue) and the replay test passes only when reconciliation was a
/// no-op — green exactly when the failure it should catch is absent.
#[test]
fn reconciliation_survives_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");

    {
        let log = EventStore::open(&path).unwrap();
        log.append(Utc::now(), Some("b"), &filled(1, "Buy"))
            .unwrap();
        // A stop triggered at the venue while the process was down.
        log.append(
            Utc::now(),
            None,
            &Record::PositionAdjusted {
                symbol: "BTC-USD".into(),
                from_qty: "0.1".into(),
                to_qty: "0".into(),
                reason: "venue reports flat; stop filled while process was down".into(),
            },
        )
        .unwrap();
    }

    let p = Projection::replay(&EventStore::open(&path).unwrap()).unwrap();
    assert_eq!(
        p.position("BTC-USD"),
        dec!(0),
        "venue truth must win, and persist"
    );
}

/// Replaying twice must produce identical state — determinism at the store
/// layer, not just in the backtest loop.
/// An asymmetric fixture: 3 buys, 1 sell. A symmetric one leaves position at
/// zero even under an inverted sign convention, so it proves less than it
/// appears to.
#[test]
fn replay_gets_the_direction_right_not_just_the_magnitude() {
    let log = EventStore::in_memory().unwrap();
    for _ in 0..3 {
        log.append(Utc::now(), Some("b"), &filled(0, "Buy"))
            .unwrap();
    }
    log.append(Utc::now(), Some("b"), &filled(0, "Sell"))
        .unwrap();

    let p = Projection::replay(&log).unwrap();
    assert_eq!(p.position("BTC-USD"), dec!(0.2), "3 buys - 1 sell of 0.1");
    // 3 buys at 42000 cost 12600; 1 sell returns 4200; fees 4 x 2.52.
    assert_eq!(p.cash, dec!(-8410.08));
}

#[test]
fn replay_is_deterministic() {
    let log = EventStore::in_memory().unwrap();
    for i in 0..100 {
        log.append(
            Utc::now(),
            Some("b"),
            &filled(i, if i % 3 == 0 { "Sell" } else { "Buy" }),
        )
        .unwrap();
    }
    assert_eq!(
        Projection::replay(&log).unwrap(),
        Projection::replay(&log).unwrap()
    );
}
