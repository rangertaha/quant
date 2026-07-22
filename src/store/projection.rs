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
use crate::store::event_store::{EventStore, Record};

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
    ///
    /// Fallible: a numeric field that does not parse as a `Decimal` is a corrupt
    /// log record, surfaced as `STORE.CORRUPT_PAYLOAD` (naming the seq and field)
    /// rather than silently coerced to zero. Coercing `qty`/`price`/`fee` to 0
    /// would replay "a fill happened" that moved neither the book nor cash — a
    /// permanent, uncaught divergence that `restore_verified` cannot catch
    /// (snapshot- and genesis-folds coerce identically, so they agree while both
    /// are wrong). This matches how a bad `side` and unparseable JSON are already
    /// refused loudly in this subsystem.
    pub fn apply(&mut self, seq: i64, record: &Record) -> Result<()> {
        self.seq = seq;
        let dec = |field: &str, s: &str| -> Result<Decimal> {
            s.parse::<Decimal>().map_err(|e| {
                Error::Other(anyhow::anyhow!(
                    "STORE.CORRUPT_PAYLOAD: event seq {seq} field {field:?} is not a valid \
                     decimal ({s:?}): {e}"
                ))
            })
        };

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
                // Validate the side FIRST, before touching any state. An
                // `if side == "Buy" { .. } else { SELL }` treats every
                // unrecognized value as a sell — so a venue casing change or a
                // schema drift silently INVERTS the book on replay. Parsing
                // explicitly, and doing it before `positions.entry(..).or_default()`,
                // means an unknown side neither mutates the book nor leaves a
                // phantom zero-qty position entry.
                let buy = match side.as_str() {
                    "Buy" => true,
                    "Sell" => false,
                    other => {
                        tracing::error!(side = other, "unknown fill side in log; skipping");
                        return Ok(());
                    }
                };
                let (qty, price, fee) = (dec("qty", qty)?, dec("price", price)?, dec("fee", fee)?);
                let notional = qty * price;
                self.orders_filled += 1;
                let entry = self.positions.entry(symbol.clone()).or_default();
                if buy {
                    *entry += qty;
                    self.cash -= notional;
                } else {
                    *entry -= qty;
                    self.cash += notional;
                }
                self.cash -= fee;
                self.fees_paid += fee;
            }

            Record::OrderRejected { .. } => self.orders_rejected += 1,

            // Reconciliation is recorded, so replaying the log reproduces the
            // post-reconciliation truth rather than diverging from it.
            Record::PositionAdjusted { symbol, to_qty, .. } => {
                self.positions
                    .insert(symbol.clone(), dec("to_qty", to_qty)?);
            }

            Record::CommandApplied { .. } => {}
        }
        Ok(())
    }

    /// Fold the whole log from genesis.
    pub async fn replay(log: &(impl EventStore + ?Sized)) -> Result<Self> {
        let mut p = Projection::default();
        for event in log.read_all().await? {
            let record: Record = serde_json::from_value(event.payload.clone())
                .map_err(|e| Error::Other(e.into()))?;
            p.apply(event.seq, &record)?;
        }
        Ok(p)
    }

    /// Restore from the newest snapshot, then replay only what followed.
    ///
    /// Recovery time is then bounded by the snapshot interval rather than by the
    /// age of the account — **but only via this method directly.**
    /// `restore_verified` folds from genesis as well (to prove the snapshot), so
    /// under verification the snapshot buys no time; the snapshot optimization
    /// pays off only once you trust snapshots enough to skip the genesis re-derive.
    ///
    /// A snapshot is a CACHE of a fold. `restore_verified` re-derives from
    /// genesis and refuses a mismatch — see its docs for why trusting one
    /// silently corrupts every subsequent restart.
    pub async fn restore(log: &(impl EventStore + ?Sized)) -> Result<Self> {
        let mut p = match log.latest_snapshot().await? {
            Some((_, state)) => serde_json::from_str(&state).map_err(|e| Error::Other(e.into()))?,
            None => Projection::default(),
        };
        for event in log.read_from(p.seq).await? {
            let record: Record = serde_json::from_value(event.payload.clone())
                .map_err(|e| Error::Other(e.into()))?;
            p.apply(event.seq, &record)?;
        }
        Ok(p)
    }

    /// Restore, then prove the snapshot agrees with replaying from genesis.
    ///
    /// A wrong snapshot is silently authoritative forever: every later restart
    /// inherits it, and nothing ever recomputes the truth. Verification is the
    /// difference between a cache and a second, unchecked source of state.
    pub async fn restore_verified(log: &(impl EventStore + ?Sized)) -> Result<Self> {
        let restored = Self::restore(log).await?;
        let genesis = Self::replay(log).await?;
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

    pub async fn save_snapshot(&self, log: &(impl EventStore + ?Sized)) -> Result<()> {
        let state = serde_json::to_string(self).map_err(|e| Error::Other(e.into()))?;
        log.save_snapshot(self.seq, chrono::Utc::now(), &state)
            .await
    }

    pub fn position(&self, symbol: &str) -> Decimal {
        self.positions.get(symbol).copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::EventLog;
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

    async fn log_with(records: &[Record]) -> EventLog {
        let log = EventLog::in_memory().await.unwrap();
        for r in records {
            log.append(Utc::now(), Some("bot"), r).await.unwrap();
        }
        log
    }

    #[tokio::test]
    async fn a_buy_increases_position_and_reduces_cash() {
        let log = log_with(&[fill("Buy", "2", "100", "1.2")]).await;
        let p = Projection::replay(&log).await.unwrap();
        assert_eq!(p.position("BTC-USD"), dec!(2));
        assert_eq!(p.cash, dec!(-201.2));
        assert_eq!(p.fees_paid, dec!(1.2));
        assert_eq!(p.orders_filled, 1);
    }

    /// A casing change or schema drift must not silently invert the book.
    #[tokio::test]
    async fn an_unknown_side_is_refused_rather_than_treated_as_a_sell() {
        for bad in ["BUY", "buy", "B", "garbage"] {
            let log = log_with(&[Record::OrderFilled {
                client_order_id: "o1".into(),
                symbol: "BTC-USD".into(),
                side: bad.into(),
                qty: "1".into(),
                price: "100".into(),
                fee: "0".into(),
            }])
            .await;
            let p = Projection::replay(&log).await.unwrap();
            assert_eq!(
                p.position("BTC-USD"),
                dec!(0),
                "{bad} must not move the book"
            );
            assert_eq!(p.cash, dec!(0));
            assert_eq!(p.orders_filled, 0);
        }
    }

    /// A numeric field that doesn't parse as a Decimal is a corrupt record —
    /// replay must FAIL loudly (STORE.CORRUPT_PAYLOAD), not silently coerce it to
    /// zero and report a fill that moved neither the book nor cash. This matches
    /// how a bad side and unparseable JSON are already refused.
    #[tokio::test]
    async fn a_corrupt_decimal_is_refused_not_coerced_to_zero() {
        // Non-numeric, empty, and out-of-Decimal-range values on qty/price/fee,
        // and a corrupt to_qty on the reconciliation record (also fallible).
        let cases = [
            fill("Buy", "not-a-number", "100", "0"),
            fill("Buy", "", "100", "0"),
            fill("Buy", "1e40", "100", "0"), // overflows Decimal's range
            fill("Buy", "1", "xxx", "0"),
            fill("Sell", "1", "100", "garbage"),
            Record::PositionAdjusted {
                symbol: "BTC-USD".into(),
                from_qty: "0".into(),
                to_qty: "not-a-decimal".into(),
                reason: "reconcile".into(),
            },
        ];
        for record in cases {
            let log = log_with(&[record]).await;
            let err = Projection::replay(&log)
                .await
                .expect_err("a corrupt decimal must fail replay");
            assert!(
                err.to_string().contains("STORE.CORRUPT_PAYLOAD"),
                "got {err}"
            );
        }
    }

    #[tokio::test]
    async fn a_round_trip_returns_to_flat() {
        let log = log_with(&[fill("Buy", "1", "100", "0"), fill("Sell", "1", "110", "0")]).await;
        let p = Projection::replay(&log).await.unwrap();
        assert_eq!(p.position("BTC-USD"), dec!(0));
        assert_eq!(p.cash, dec!(10));
    }

    /// **The M3 gate.** Replaying the log must reproduce state exactly.
    #[tokio::test]
    async fn replay_reproduces_state_exactly() {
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
        let log = log_with(&records).await;

        let a = Projection::replay(&log).await.unwrap();
        let b = Projection::replay(&log).await.unwrap();
        assert_eq!(a, b, "replay must be deterministic");
        assert_eq!(a.orders_filled, 50);
        assert_eq!(a.position("BTC-USD"), dec!(0));
    }

    /// A forged or corrupted snapshot must be REFUSED, not silently trusted.
    #[tokio::test]
    async fn a_corrupt_snapshot_is_detected() {
        let log = log_with(&[fill("Buy", "1", "100", "0")]).await;
        let good = Projection::replay(&log).await.unwrap();

        // A snapshot claiming a position the log does not support.
        let mut forged = good.clone();
        forged.positions.insert("BTC-USD".into(), dec!(999));
        let state = serde_json::to_string(&forged).unwrap();
        log.save_snapshot(forged.seq, Utc::now(), &state)
            .await
            .unwrap();

        assert_eq!(
            Projection::restore(&log).await.unwrap().position("BTC-USD"),
            dec!(999),
            "restore alone trusts the snapshot"
        );
        let err = Projection::restore_verified(&log)
            .await
            .expect_err("must refuse");
        assert!(err.to_string().contains("SNAPSHOT_MISMATCH"));
    }

    /// A snapshot is a cache of a fold. If it disagrees with replaying from
    /// genesis, every subsequent restart is silently corrupt.
    #[tokio::test]
    async fn a_snapshot_agrees_with_replay_from_genesis() {
        let log = log_with(&[
            fill("Buy", "3", "100", "0.5"),
            fill("Sell", "1", "120", "0.5"),
        ])
        .await;

        let mid = Projection::replay(&log).await.unwrap();
        mid.save_snapshot(&log).await.unwrap();

        // More activity after the snapshot.
        log.append(Utc::now(), None, &fill("Buy", "2", "90", "0.5"))
            .await
            .unwrap();

        let from_snapshot = Projection::restore(&log).await.unwrap();
        let from_genesis = Projection::replay(&log).await.unwrap();
        assert_eq!(
            from_snapshot, from_genesis,
            "snapshot + tail must equal a full replay"
        );
    }

    /// Reconciliation must be *in* the log, or state is a projection of
    /// (log join venue) and replay is not exact.
    #[tokio::test]
    async fn reconciliation_is_replayable() {
        let log = log_with(&[
            fill("Buy", "1", "100", "0"),
            Record::PositionAdjusted {
                symbol: "BTC-USD".into(),
                from_qty: "1".into(),
                to_qty: "0.5".into(),
                reason: "venue reported 0.5 after a stop triggered while down".into(),
            },
        ])
        .await;
        let p = Projection::replay(&log).await.unwrap();
        assert_eq!(p.position("BTC-USD"), dec!(0.5));

        // And it survives a re-fold.
        assert_eq!(Projection::replay(&log).await.unwrap(), p);
    }
}
