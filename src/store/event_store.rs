//! The event store: the append-only log's port and vocabulary.
//!
//! State is a *projection* of this log — there is no trusted in-memory
//! bookkeeping to lose. The store is a **port** with a backend chosen at runtime
//! from config: SQLite by default ([`crate::store::sqlite::EventLog`]), or
//! PostgreSQL behind the `postgres` feature ([`crate::store::postgres`]). Both
//! speak the same async interface so [`crate::store::Projection`] folds either.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::core::Result;

/// One durable record. `seq` is assigned by the store and defines replay order.
#[derive(Debug, Clone, PartialEq)]
pub struct LoggedEvent {
    pub seq: i64,
    pub ts: DateTime<Utc>,
    pub bot: Option<String>,
    pub kind: String,
    pub payload: serde_json::Value,
}

/// The event kinds M3 records.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind")]
pub enum Record {
    /// Written *before* the broker is called. The client order id in here is
    /// what makes recovery possible if the process dies mid-flight.
    OrderSubmitted {
        client_order_id: String,
        symbol: String,
        side: String,
        qty: String,
    },
    OrderFilled {
        client_order_id: String,
        symbol: String,
        side: String,
        qty: String,
        price: String,
        fee: String,
    },
    OrderRejected {
        client_order_id: String,
        code: String,
        reason: String,
    },
    /// Reconciliation result. Recorded so state stays a projection of the log
    /// rather than of (log ⋈ venue) — without this, replay is not exact and
    /// the "replay reproduces state" test passes only when reconciliation was
    /// a no-op.
    PositionAdjusted {
        symbol: String,
        from_qty: String,
        to_qty: String,
        reason: String,
    },
    CommandApplied {
        action: String,
        detail: String,
    },
}

impl Record {
    pub fn kind(&self) -> &'static str {
        match self {
            Record::OrderSubmitted { .. } => "OrderSubmitted",
            Record::OrderFilled { .. } => "OrderFilled",
            Record::OrderRejected { .. } => "OrderRejected",
            Record::PositionAdjusted { .. } => "PositionAdjusted",
            Record::CommandApplied { .. } => "CommandApplied",
        }
    }
}

/// The append-only event log, backend-agnostic.
///
/// `async` because a network-backed backend (PostgreSQL) genuinely is, and the
/// runtime selects the backend at startup — so, like the data-source port, the
/// trait is made dyn-compatible with `async_trait`. The default `read_all` /
/// `is_empty` are expressed in terms of the required methods so a backend only
/// implements the primitives.
#[async_trait::async_trait]
pub trait EventStore: Send + Sync {
    /// Append and commit. Returns the assigned sequence number.
    ///
    /// This must complete **before** the broker is called. A crash between
    /// dispatching an order and logging it leaves a live order with no record.
    async fn append(
        &self,
        ts: DateTime<Utc>,
        bot: Option<&str>,
        record: &Record,
    ) -> Result<i64>;

    /// Every event from `after` (exclusive), in sequence order.
    async fn read_from(&self, after: i64) -> Result<Vec<LoggedEvent>>;

    /// The whole log from genesis.
    async fn read_all(&self) -> Result<Vec<LoggedEvent>> {
        self.read_from(0).await
    }

    /// Number of events recorded.
    async fn len(&self) -> Result<i64>;

    async fn is_empty(&self) -> Result<bool> {
        Ok(self.len().await? == 0)
    }

    /// Persist a snapshot of folded state at `seq` (replacing any prior one).
    async fn save_snapshot(&self, seq: i64, ts: DateTime<Utc>, state: &str) -> Result<()>;

    /// The newest snapshot, if any.
    async fn latest_snapshot(&self) -> Result<Option<(i64, String)>>;
}
