//! **Order identity and lifecycle** — the vocabulary an order needs to be
//! referred to after it is sent.
//!
//! Today [`Order`](crate::engine::broker::Order) is `{venue, symbol, side, qty}`
//! with **no id**, and `Broker::submit` returns a `Fill`. Both follow from the
//! same gap: an order cannot be named, so it cannot be cancelled, asked about,
//! or reconciled — and there is no way to express an order that ended WITHOUT
//! filling. That is why in-flight exposure is only ever released by a fill, and
//! why a gate that sends one unfilled order wedges believing it holds a
//! position it does not.
//!
//! This module supplies the two missing types. It is deliberately pure — no
//! I/O, no broker, no venue — so the vocabulary can be agreed before any
//! adapter changes.
//!
//! ## Why the id is ours, not the venue's
//!
//! [`OrderId`] is generated **before** submission. That makes it an
//! idempotency key: if the response is lost, a retry carries the same id and
//! the venue deduplicates instead of opening a second position. A
//! venue-assigned id arrives too late to protect the one case that needs
//! protecting — the request whose reply never came.
//!
//! It is also the correlation key. Every later update names the order, so a
//! stream of fills and rejects can be matched to what was sent without
//! guessing from symbol and quantity.

use std::fmt;

use chrono::{DateTime, Utc};

use crate::core::event::Side;
use crate::core::{Price, Quantity, Symbol};

/// A client-generated order identifier: the idempotency key on the way out,
/// the correlation key on the way back.
///
/// Opaque by design — callers construct it and compare it, never parse it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OrderId(String);

impl OrderId {
    /// Wrap an id the caller already has (a restart reading its own records,
    /// or a test that wants a stable value).
    pub fn new(id: impl Into<String>) -> OrderId {
        OrderId(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why an order stopped being in flight without filling completely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The venue refused it. Carries the venue's reason verbatim — a rejection
    /// nobody can read is a rejection nobody can act on.
    Rejected(String),
    /// Cancelled, by us or by the venue.
    Cancelled,
    /// Reached its time in force without filling.
    Expired,
}

impl Ended {
    /// A short, stable label for logs and metrics.
    pub fn as_str(&self) -> &'static str {
        match self {
            Ended::Rejected(_) => "rejected",
            Ended::Cancelled => "cancelled",
            Ended::Expired => "expired",
        }
    }
}

/// One thing the venue told us about an order.
///
/// This is the type the order-update ingress stream carries. Every variant
/// names the order it concerns, so a consumer never has to infer which order an
/// update belongs to.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderUpdate {
    /// The venue has the order. It is working, nothing has traded yet.
    Accepted { id: OrderId, ts: DateTime<Utc> },
    /// Some quantity traded; the order is still working.
    ///
    /// `qty` is the quantity of THIS execution, not the running total — a
    /// consumer that received a duplicate would otherwise double-count silently.
    /// Deduplicate on `(id, exec_id)`.
    Filled {
        id: OrderId,
        ts: DateTime<Utc>,
        exec_id: String,
        symbol: Symbol,
        side: Side,
        qty: Quantity,
        price: Price,
        fee: Price,
        /// Whether this execution completed the order.
        complete: bool,
    },
    /// The order is no longer working and will not fill further.
    Ended {
        id: OrderId,
        ts: DateTime<Utc>,
        reason: Ended,
        /// Quantity that never traded — exactly what must be released from
        /// in-flight exposure.
        unfilled: Quantity,
    },
    /// **We do not know.** The request timed out, or a resync found an order we
    /// have no record of, or our record has no counterpart at the venue.
    ///
    /// Not an error and not a terminal state: it is a demand for
    /// reconciliation. Treating it as "rejected" invents a fact, and treating
    /// it as "filled" invents a position. The only correct response is to ask
    /// the venue, exactly as a book is repaired after a sequence gap.
    Unknown {
        id: OrderId,
        ts: DateTime<Utc>,
        detail: String,
    },
}

impl OrderUpdate {
    /// The order this update concerns.
    pub fn id(&self) -> &OrderId {
        match self {
            OrderUpdate::Accepted { id, .. }
            | OrderUpdate::Filled { id, .. }
            | OrderUpdate::Ended { id, .. }
            | OrderUpdate::Unknown { id, .. } => id,
        }
    }

    pub fn ts(&self) -> DateTime<Utc> {
        match self {
            OrderUpdate::Accepted { ts, .. }
            | OrderUpdate::Filled { ts, .. }
            | OrderUpdate::Ended { ts, .. }
            | OrderUpdate::Unknown { ts, .. } => *ts,
        }
    }

    /// Whether the order is finished — no further updates are expected and any
    /// remaining in-flight exposure must be released.
    ///
    /// `Unknown` is deliberately NOT terminal: the whole point of that variant
    /// is that finishing it requires asking the venue.
    pub fn is_terminal(&self) -> bool {
        match self {
            OrderUpdate::Ended { .. } => true,
            OrderUpdate::Filled { complete, .. } => *complete,
            OrderUpdate::Accepted { .. } | OrderUpdate::Unknown { .. } => false,
        }
    }

    /// A short, stable label for logs, metrics and health Events.
    pub fn as_str(&self) -> &'static str {
        match self {
            OrderUpdate::Accepted { .. } => "accepted",
            OrderUpdate::Filled { complete, .. } => {
                if *complete {
                    "filled"
                } else {
                    "partial_fill"
                }
            }
            OrderUpdate::Ended { reason, .. } => reason.as_str(),
            OrderUpdate::Unknown { .. } => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn id() -> OrderId {
        OrderId::new("ord-1")
    }

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("a valid timestamp")
    }

    fn fill(complete: bool) -> OrderUpdate {
        OrderUpdate::Filled {
            id: id(),
            ts: now(),
            exec_id: "e1".into(),
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(1)),
            price: Price(dec!(100)),
            fee: Price(dec!(0.6)),
            complete,
        }
    }

    /// Every update names its order. A consumer must never have to infer which
    /// order an update belongs to from symbol and quantity.
    #[test]
    fn every_update_names_its_order() {
        let updates = [
            OrderUpdate::Accepted {
                id: id(),
                ts: now(),
            },
            fill(false),
            OrderUpdate::Ended {
                id: id(),
                ts: now(),
                reason: Ended::Cancelled,
                unfilled: Quantity(dec!(1)),
            },
            OrderUpdate::Unknown {
                id: id(),
                ts: now(),
                detail: "timeout".into(),
            },
        ];
        for u in &updates {
            assert_eq!(u.id(), &id(), "{u:?}");
            assert_eq!(u.ts(), now(), "{u:?}");
            assert!(!u.as_str().is_empty(), "{u:?}");
        }
    }

    /// Terminal means "release the in-flight exposure". A partial fill is NOT
    /// terminal — the rest of the order is still working — and getting this
    /// backwards would either strand exposure or release it early.
    #[test]
    fn terminality_matches_whether_more_can_still_happen() {
        assert!(!OrderUpdate::Accepted {
            id: id(),
            ts: now()
        }
        .is_terminal());
        assert!(!fill(false).is_terminal(), "a partial is still working");
        assert!(fill(true).is_terminal(), "a complete fill ends it");
        assert!(OrderUpdate::Ended {
            id: id(),
            ts: now(),
            reason: Ended::Rejected("insufficient funds".into()),
            unfilled: Quantity(dec!(1)),
        }
        .is_terminal());
    }

    /// `Unknown` is the one that must NOT be terminal. Treating it as finished
    /// is how a position gets invented or lost: "rejected" invents a fact,
    /// "filled" invents a position. It is a demand for reconciliation.
    #[test]
    fn unknown_is_not_terminal_because_it_demands_reconciliation() {
        let u = OrderUpdate::Unknown {
            id: id(),
            ts: now(),
            detail: "request timed out; venue state not observed".into(),
        };
        assert!(!u.is_terminal());
        assert_eq!(u.as_str(), "unknown");
    }

    /// A rejection carries the venue's own words. A reason nobody can read is a
    /// rejection nobody can act on.
    #[test]
    fn a_rejection_carries_the_venues_reason() {
        let reason = Ended::Rejected("POST_ONLY would cross".into());
        assert_eq!(reason.as_str(), "rejected");
        match reason {
            Ended::Rejected(why) => assert!(why.contains("POST_ONLY")),
            other => panic!("{other:?}"),
        }
    }

    /// A partial fill reports THIS execution, not a running total, and carries
    /// an execution id — a duplicate delivery on reconnect must be detectable
    /// rather than silently doubling the position.
    #[test]
    fn a_fill_reports_one_execution_and_can_be_deduplicated() {
        match fill(false) {
            OrderUpdate::Filled { qty, exec_id, .. } => {
                assert_eq!(qty, Quantity(dec!(1)));
                assert!(!exec_id.is_empty(), "dedup key present");
            }
            other => panic!("{other:?}"),
        }
    }
}
