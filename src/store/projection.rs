//! State, folded from the event log.
//!
//! Replay is a **fold, never a re-execution**. It applies recorded outcomes to
//! projections; it does not invoke strategies, the sizer, risk, or execution.
//! Without that rule, restarting after 90 days of logged bars would re-run the
//! pipeline and emit thousands of historical orders at current prices.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::core::{Error, Result};
use crate::store::log::{EventStore, Record};

/// Everything derivable from the log.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Projection {
    /// Last applied sequence number.
    pub seq: i64,
    /// Net position per instrument.
    pub positions: BTreeMap<String, Decimal>,
    /// Realized cash movement, net of fees.
    pub cash: Decimal,
    pub fees_paid: Decimal,
    pub orders_submitted: u64,
    pub orders_filled: u64,
    pub orders_rejected: u64,
}

/// A serialized projection at a point in the log.
pub type Snapshot = Projection;

impl Projection {
    /// Apply one record. The only place state changes.
    pub fn apply(&mut self, seq: i64, record: &Record) {
        self.seq = seq;
        let dec = |s: &str| s.parse::<Decimal>().unwrap_or_default();

        match record {
            Record::OrderSubmitted { .. } => self.orders_submitted += 1,

            Record::OrderFilled {
                symbol,
                side,
                qty,
                price,
                fee,
                ..
            } => {
                self.orders_filled += 1;
                let (qty, price, fee) = (dec(qty), dec(price), dec(fee));
                let notional = qty * price;
                // An `if side == "Buy" { .. } else { SELL }` treats every
                // unrecognized value as a sell — so a venue casing change or a
                // schema drift silently INVERTS the book on replay, with no
                // error anywhere. Parse explicitly and refuse the unknown.
                let entry = self.positions.entry(symbol.clone()).or_default();
                match side.as_str() {
                    "Buy" => {
                        *entry += qty;
                        self.cash -= notional;
                    }
                    "Sell" => {
                        *entry -= qty;
                        self.cash += notional;
                    }
                    other => {
                        tracing::error!(side = other, "unknown fill side in log; skipping");
                        self.orders_filled -= 1;
                        return;
                    }
                }
                self.cash -= fee;
                self.fees_paid += fee;
            }

            Record::OrderRejected { .. } => self.orders_rejected += 1,

            // Reconciliation is recorded, so replaying the log reproduces the
            // post-reconciliation truth rather than diverging from it.
            Record::PositionAdjusted { symbol, to_qty, .. } => {
                self.positions.insert(symbol.clone(), dec(to_qty));
            }

            Record::CommandApplied { .. } => {}
        }
    }

    /// Fold the whole log from genesis.
    pub fn replay(log: &EventStore) -> Result<Self> {
        let mut p = Projection::default();
        for event in log.read_all()? {
            let record: Record = serde_json::from_value(event.payload.clone())
                .map_err(|e| Error::Other(e.into()))?;
            p.apply(event.seq, &record);
        }
        Ok(p)
    }

    /// Restore from the newest snapshot, then replay only what followed.
    ///
    /// Recovery time is then bounded by the snapshot interval rather than by
    /// the age of the account.
    ///
    /// A snapshot is a CACHE of a fold. `restore_verified` re-derives from
    /// genesis and refuses a mismatch — see its docs for why trusting one
    /// silently corrupts every subsequent restart.
    pub fn restore(log: &EventStore) -> Result<Self> {
        let mut p = match log.latest_snapshot()? {
            Some((_, state)) => serde_json::from_str(&state).map_err(|e| Error::Other(e.into()))?,
            None => Projection::default(),
        };
        for event in log.read_from(p.seq)? {
            let record: Record = serde_json::from_value(event.payload.clone())
                .map_err(|e| Error::Other(e.into()))?;
            p.apply(event.seq, &record);
        }
        Ok(p)
    }

    /// Restore, then prove the snapshot agrees with replaying from genesis.
    ///
    /// A wrong snapshot is silently authoritative forever: every later restart
    /// inherits it, and nothing ever recomputes the truth. Verification is the
    /// difference between a cache and a second, unchecked source of state.
    pub fn restore_verified(log: &EventStore) -> Result<Self> {
        let restored = Self::restore(log)?;
        let genesis = Self::replay(log)?;
        if restored != genesis {
            return Err(Error::Other(anyhow::anyhow!(
                "DATA.SNAPSHOT_MISMATCH: snapshot disagrees with replay from genesis \
                 (snapshot seq {}, genesis seq {})",
                restored.seq,
                genesis.seq
            )));
        }
        Ok(restored)
    }

    pub fn save_snapshot(&self, log: &EventStore) -> Result<()> {
        let state = serde_json::to_string(self).map_err(|e| Error::Other(e.into()))?;
        log.save_snapshot(self.seq, chrono::Utc::now(), &state)
    }

    pub fn position(&self, symbol: &str) -> Decimal {
        self.positions.get(symbol).copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn fill(side: &str, qty: &str, price: &str, fee: &str) -> Record {
        Record::OrderFilled {
            client_order_id: "o1".into(),
            symbol: "BTC-USD".into(),
            side: side.into(),
            qty: qty.into(),
            price: price.into(),
            fee: fee.into(),
        }
    }

    fn log_with(records: &[Record]) -> EventStore {
        let log = EventStore::in_memory().unwrap();
        for r in records {
            log.append(Utc::now(), Some("bot"), r).unwrap();
        }
        log
    }

    #[test]
    fn a_buy_increases_position_and_reduces_cash() {
        let log = log_with(&[fill("Buy", "2", "100", "1.2")]);
        let p = Projection::replay(&log).unwrap();
        assert_eq!(p.position("BTC-USD"), dec!(2));
        assert_eq!(p.cash, dec!(-201.2));
        assert_eq!(p.fees_paid, dec!(1.2));
        assert_eq!(p.orders_filled, 1);
    }

    /// A casing change or schema drift must not silently invert the book.
    #[test]
    fn an_unknown_side_is_refused_rather_than_treated_as_a_sell() {
        for bad in ["BUY", "buy", "B", "garbage"] {
            let log = log_with(&[Record::OrderFilled {
                client_order_id: "o1".into(),
                symbol: "BTC-USD".into(),
                side: bad.into(),
                qty: "1".into(),
                price: "100".into(),
                fee: "0".into(),
            }]);
            let p = Projection::replay(&log).unwrap();
            assert_eq!(
                p.position("BTC-USD"),
                dec!(0),
                "{bad} must not move the book"
            );
            assert_eq!(p.cash, dec!(0));
            assert_eq!(p.orders_filled, 0);
        }
    }

    #[test]
    fn a_round_trip_returns_to_flat() {
        let log = log_with(&[fill("Buy", "1", "100", "0"), fill("Sell", "1", "110", "0")]);
        let p = Projection::replay(&log).unwrap();
        assert_eq!(p.position("BTC-USD"), dec!(0));
        assert_eq!(p.cash, dec!(10));
    }

    /// **The M3 gate.** Replaying the log must reproduce state exactly.
    #[test]
    fn replay_reproduces_state_exactly() {
        let mut records = Vec::new();
        for i in 0..50 {
            records.push(Record::OrderSubmitted {
                client_order_id: format!("o{i}"),
                symbol: "BTC-USD".into(),
                side: "Buy".into(),
                qty: "1".into(),
            });
            records.push(fill(
                if i % 2 == 0 { "Buy" } else { "Sell" },
                "1",
                "100",
                "0.6",
            ));
        }
        let log = log_with(&records);

        let a = Projection::replay(&log).unwrap();
        let b = Projection::replay(&log).unwrap();
        assert_eq!(a, b, "replay must be deterministic");
        assert_eq!(a.orders_filled, 50);
        assert_eq!(a.position("BTC-USD"), dec!(0));
    }

    /// A forged or corrupted snapshot must be REFUSED, not silently trusted.
    #[test]
    fn a_corrupt_snapshot_is_detected() {
        let log = log_with(&[fill("Buy", "1", "100", "0")]);
        let good = Projection::replay(&log).unwrap();

        // A snapshot claiming a position the log does not support.
        let mut forged = good.clone();
        forged.positions.insert("BTC-USD".into(), dec!(999));
        let state = serde_json::to_string(&forged).unwrap();
        log.save_snapshot(forged.seq, Utc::now(), &state).unwrap();

        assert_eq!(
            Projection::restore(&log).unwrap().position("BTC-USD"),
            dec!(999),
            "restore alone trusts the snapshot"
        );
        let err = Projection::restore_verified(&log).expect_err("must refuse");
        assert!(err.to_string().contains("SNAPSHOT_MISMATCH"));
    }

    /// A snapshot is a cache of a fold. If it disagrees with replaying from
    /// genesis, every subsequent restart is silently corrupt.
    #[test]
    fn a_snapshot_agrees_with_replay_from_genesis() {
        let log = log_with(&[
            fill("Buy", "3", "100", "0.5"),
            fill("Sell", "1", "120", "0.5"),
        ]);

        let mid = Projection::replay(&log).unwrap();
        mid.save_snapshot(&log).unwrap();

        // More activity after the snapshot.
        log.append(Utc::now(), None, &fill("Buy", "2", "90", "0.5"))
            .unwrap();

        let from_snapshot = Projection::restore(&log).unwrap();
        let from_genesis = Projection::replay(&log).unwrap();
        assert_eq!(
            from_snapshot, from_genesis,
            "snapshot + tail must equal a full replay"
        );
    }

    /// Reconciliation must be *in* the log, or state is a projection of
    /// (log join venue) and replay is not exact.
    #[test]
    fn reconciliation_is_replayable() {
        let log = log_with(&[
            fill("Buy", "1", "100", "0"),
            Record::PositionAdjusted {
                symbol: "BTC-USD".into(),
                from_qty: "1".into(),
                to_qty: "0.5".into(),
                reason: "venue reported 0.5 after a stop triggered while down".into(),
            },
        ]);
        let p = Projection::replay(&log).unwrap();
        assert_eq!(p.position("BTC-USD"), dec!(0.5));

        // And it survives a re-fold.
        assert_eq!(Projection::replay(&log).unwrap(), p);
    }
}
