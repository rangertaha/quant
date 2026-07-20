//! The append-only event log.
//!
//! Everything that influences a decision, and everything that results from
//! one, lands here in order. State is a *projection* of this log — there is no
//! trusted in-memory bookkeeping to lose.

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::core::{Error, Result};

/// One durable record. `seq` is assigned by the log and defines replay order.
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

pub struct EventStore {
    conn: Connection,
}

impl EventStore {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let conn = Connection::open(path).map_err(|e| Error::Other(e.into()))?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|e| Error::Other(e.into()))?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        // WAL for crash safety; FULL sync so a committed event survives power
        // loss. Losing the tail of this log means restarting with a position
        // you do not know about — the worst failure this system has.
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| Error::Other(e.into()))?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(|e| Error::Other(e.into()))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS events (
                 seq     INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts_ns   INTEGER NOT NULL,
                 bot     TEXT,
                 kind    TEXT NOT NULL,
                 payload TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS events_ts ON events(ts_ns);
             CREATE TABLE IF NOT EXISTS snapshots (
                 seq     INTEGER PRIMARY KEY,
                 ts_ns   INTEGER NOT NULL,
                 state   TEXT NOT NULL
             );",
        )
        .map_err(|e| Error::Other(e.into()))?;
        Ok(EventStore { conn })
    }

    /// Append and commit. Returns the assigned sequence number.
    ///
    /// This must complete **before** the broker is called. A crash between
    /// dispatching an order and logging it leaves a live order with no record.
    pub fn append(&self, ts: DateTime<Utc>, bot: Option<&str>, record: &Record) -> Result<i64> {
        let payload = serde_json::to_string(record).map_err(|e| Error::Other(e.into()))?;
        self.conn
            .execute(
                "INSERT INTO events (ts_ns, bot, kind, payload) VALUES (?1, ?2, ?3, ?4)",
                params![
                    ts.timestamp_nanos_opt().unwrap_or(0),
                    bot,
                    record.kind(),
                    payload
                ],
            )
            .map_err(|e| Error::Other(e.into()))?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Every event from `after` (exclusive), in sequence order.
    pub fn read_from(&self, after: i64) -> Result<Vec<LoggedEvent>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT seq, ts_ns, bot, kind, payload FROM events WHERE seq > ?1 ORDER BY seq",
            )
            .map_err(|e| Error::Other(e.into()))?;
        let rows = stmt
            .query_map([after], |row| {
                let ns: i64 = row.get(1)?;
                let payload: String = row.get(4)?;
                Ok(LoggedEvent {
                    seq: row.get(0)?,
                    ts: Utc.timestamp_nanos(ns),
                    bot: row.get(2)?,
                    kind: row.get(3)?,
                    payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
                })
            })
            .map_err(|e| Error::Other(e.into()))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| Error::Other(e.into()))
    }

    pub fn read_all(&self) -> Result<Vec<LoggedEvent>> {
        self.read_from(0)
    }

    pub fn len(&self) -> Result<i64> {
        self.conn
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .map_err(|e| Error::Other(e.into()))
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    pub fn save_snapshot(&self, seq: i64, ts: DateTime<Utc>, state: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO snapshots (seq, ts_ns, state) VALUES (?1, ?2, ?3)",
                params![seq, ts.timestamp_nanos_opt().unwrap_or(0), state],
            )
            .map_err(|e| Error::Other(e.into()))?;
        Ok(())
    }

    /// The newest snapshot, if any.
    pub fn latest_snapshot(&self) -> Result<Option<(i64, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq, state FROM snapshots ORDER BY seq DESC LIMIT 1")
            .map_err(|e| Error::Other(e.into()))?;
        let mut rows = stmt.query([]).map_err(|e| Error::Other(e.into()))?;
        match rows.next().map_err(|e| Error::Other(e.into()))? {
            Some(row) => Ok(Some((
                row.get(0).map_err(|e| Error::Other(e.into()))?,
                row.get(1).map_err(|e| Error::Other(e.into()))?,
            ))),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submitted(id: &str) -> Record {
        Record::OrderSubmitted {
            client_order_id: id.into(),
            symbol: "BTC-USD".into(),
            side: "Buy".into(),
            qty: "1".into(),
        }
    }

    #[test]
    fn events_are_returned_in_sequence_order() {
        let log = EventStore::in_memory().unwrap();
        for i in 0..5 {
            log.append(Utc::now(), Some("b"), &submitted(&format!("o{i}")))
                .unwrap();
        }
        let all = log.read_all().unwrap();
        assert_eq!(all.len(), 5);
        assert!(all.windows(2).all(|w| w[0].seq < w[1].seq));
    }

    #[test]
    fn read_from_is_exclusive() {
        let log = EventStore::in_memory().unwrap();
        let a = log.append(Utc::now(), None, &submitted("a")).unwrap();
        log.append(Utc::now(), None, &submitted("b")).unwrap();
        let after = log.read_from(a).unwrap();
        assert_eq!(after.len(), 1);
    }

    #[test]
    fn payloads_round_trip() {
        let log = EventStore::in_memory().unwrap();
        let rec = submitted("abc");
        log.append(Utc::now(), Some("bot1"), &rec).unwrap();
        let got = &log.read_all().unwrap()[0];
        assert_eq!(got.kind, "OrderSubmitted");
        assert_eq!(got.bot.as_deref(), Some("bot1"));
        let parsed: Record = serde_json::from_value(got.payload.clone()).unwrap();
        assert_eq!(parsed, rec);
    }

    #[test]
    fn snapshots_keep_only_the_newest() {
        let log = EventStore::in_memory().unwrap();
        log.save_snapshot(10, Utc::now(), "{\"a\":1}").unwrap();
        log.save_snapshot(20, Utc::now(), "{\"a\":2}").unwrap();
        let (seq, state) = log.latest_snapshot().unwrap().unwrap();
        assert_eq!(seq, 20);
        assert!(state.contains("\"a\":2"));
    }

    /// The log survives the process. This is the property the whole
    /// crash-recovery story rests on.
    #[test]
    fn a_log_reopened_from_disk_retains_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let log = EventStore::open(&path).unwrap();
            for i in 0..10 {
                log.append(Utc::now(), None, &submitted(&format!("o{i}")))
                    .unwrap();
            }
        } // dropped, as if the process died

        let reopened = EventStore::open(&path).unwrap();
        assert_eq!(reopened.len().unwrap(), 10);
    }
}
