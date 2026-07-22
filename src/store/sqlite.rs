//! SQLite event store — the default backend.
//!
//! One file, WAL journaling, `synchronous = FULL` so a committed event survives
//! power loss. Losing the tail of this log means restarting with a position you
//! do not know about — the worst failure this system has, so durability is
//! chosen over throughput here.

use std::str::FromStr;

use chrono::{DateTime, TimeZone, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

use crate::core::{Error, Result};
use crate::store::event_store::{EventStore, LoggedEvent, Record};

/// Map any backend error into the crate error type.
fn db<E: std::error::Error + Send + Sync + 'static>(e: E) -> Error {
    Error::Other(e.into())
}

/// A SQLite-backed [`EventStore`].
pub struct EventLog {
    pool: SqlitePool,
}

impl EventLog {
    /// Open (creating if absent) the log at `path`.
    pub async fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full);
        let pool = SqlitePoolOptions::new()
            .connect_with(opts)
            .await
            .map_err(db)?;
        Self::init(pool).await
    }

    /// An ephemeral in-memory log — for tests. A `:memory:` database lives and
    /// dies with its connection, so the pool must hold exactly one connection
    /// and never reap it — otherwise sqlx's idle/lifetime reaper would silently
    /// drop the connection (and the whole database with it), and the next call
    /// would transparently open a fresh, empty `:memory:` db. `idle_timeout` /
    /// `max_lifetime` are pinned to `None` and `min_connections(1)` keeps it up.
    pub async fn in_memory() -> Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:").map_err(db)?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .map_err(db)?;
        Self::init(pool).await
    }

    async fn init(pool: SqlitePool) -> Result<Self> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS events (
                 seq     INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts_ns   INTEGER NOT NULL,
                 bot     TEXT,
                 kind    TEXT NOT NULL,
                 payload TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .map_err(db)?;
        sqlx::query("CREATE INDEX IF NOT EXISTS events_ts ON events(ts_ns)")
            .execute(&pool)
            .await
            .map_err(db)?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS snapshots (
                 seq     INTEGER PRIMARY KEY,
                 ts_ns   INTEGER NOT NULL,
                 state   TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .map_err(db)?;
        Ok(EventLog { pool })
    }
}

#[async_trait::async_trait]
impl EventStore for EventLog {
    async fn append(&self, ts: DateTime<Utc>, bot: Option<&str>, record: &Record) -> Result<i64> {
        let payload = serde_json::to_string(record).map_err(|e| Error::Other(e.into()))?;
        let res =
            sqlx::query("INSERT INTO events (ts_ns, bot, kind, payload) VALUES (?1, ?2, ?3, ?4)")
                .bind(ts.timestamp_nanos_opt().unwrap_or(0))
                .bind(bot)
                .bind(record.kind())
                .bind(payload)
                .execute(&self.pool)
                .await
                .map_err(db)?;
        Ok(res.last_insert_rowid())
    }

    async fn read_from(&self, after: i64) -> Result<Vec<LoggedEvent>> {
        let rows = sqlx::query(
            "SELECT seq, ts_ns, bot, kind, payload FROM events WHERE seq > ?1 ORDER BY seq",
        )
        .bind(after)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|row| {
                let ns: i64 = row.try_get("ts_ns").map_err(db)?;
                let seq: i64 = row.try_get("seq").map_err(db)?;
                let payload: String = row.try_get("payload").map_err(db)?;
                // A corrupt payload is a durability failure — surface it naming the
                // offending seq, not a silent `Null` that folds into an opaque
                // "invalid type: null" deserialize error somewhere downstream.
                let payload = serde_json::from_str(&payload).map_err(|e| {
                    Error::Other(anyhow::anyhow!(
                        "STORE.CORRUPT_PAYLOAD: event seq {seq} has unparseable JSON: {e}"
                    ))
                })?;
                Ok(LoggedEvent {
                    seq,
                    ts: Utc.timestamp_nanos(ns),
                    bot: row.try_get("bot").map_err(db)?,
                    kind: row.try_get("kind").map_err(db)?,
                    payload,
                })
            })
            .collect()
    }

    async fn len(&self) -> Result<i64> {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        Ok(n)
    }

    async fn save_snapshot(&self, seq: i64, ts: DateTime<Utc>, state: &str) -> Result<()> {
        sqlx::query("INSERT OR REPLACE INTO snapshots (seq, ts_ns, state) VALUES (?1, ?2, ?3)")
            .bind(seq)
            .bind(ts.timestamp_nanos_opt().unwrap_or(0))
            .bind(state)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        // A snapshot *replaces* any prior one (only the newest is ever read), so
        // drop older rows — otherwise the table grows unbounded as a long-running
        // process snapshots at ever-higher seqs.
        sqlx::query("DELETE FROM snapshots WHERE seq < ?1")
            .bind(seq)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn latest_snapshot(&self) -> Result<Option<(i64, String)>> {
        let row = sqlx::query("SELECT seq, state FROM snapshots ORDER BY seq DESC LIMIT 1")
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;
        match row {
            Some(row) => Ok(Some((
                row.try_get("seq").map_err(db)?,
                row.try_get("state").map_err(db)?,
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

    #[tokio::test]
    async fn events_are_returned_in_sequence_order() {
        let log = EventLog::in_memory().await.unwrap();
        for i in 0..5 {
            log.append(Utc::now(), Some("b"), &submitted(&format!("o{i}")))
                .await
                .unwrap();
        }
        let all = log.read_all().await.unwrap();
        assert_eq!(all.len(), 5);
        assert!(all.windows(2).all(|w| w[0].seq < w[1].seq));
    }

    /// A payload corrupted on disk is a durability failure that must surface —
    /// naming the seq — not be silently coerced to `Null`, which would hide the
    /// data loss and later fail as an opaque deserialize error elsewhere.
    #[tokio::test]
    async fn a_corrupt_payload_errors_naming_the_seq() {
        let log = EventLog::in_memory().await.unwrap();
        log.append(Utc::now(), Some("b"), &submitted("x"))
            .await
            .unwrap();
        // Corrupt the stored JSON directly, as a disk fault would.
        sqlx::query("UPDATE events SET payload = ?1 WHERE seq = 1")
            .bind("{ not json")
            .execute(&log.pool)
            .await
            .unwrap();

        let err = log.read_all().await.unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("STORE.CORRUPT_PAYLOAD"), "got {msg}");
        assert!(msg.contains("seq 1"), "names the offending seq: {msg}");
    }

    #[tokio::test]
    async fn read_from_is_exclusive() {
        let log = EventLog::in_memory().await.unwrap();
        let a = log.append(Utc::now(), None, &submitted("a")).await.unwrap();
        log.append(Utc::now(), None, &submitted("b")).await.unwrap();
        let after = log.read_from(a).await.unwrap();
        assert_eq!(after.len(), 1);
    }

    #[tokio::test]
    async fn payloads_round_trip() {
        let log = EventLog::in_memory().await.unwrap();
        let rec = submitted("abc");
        log.append(Utc::now(), Some("bot1"), &rec).await.unwrap();
        let got = &log.read_all().await.unwrap()[0];
        assert_eq!(got.kind, "OrderSubmitted");
        assert_eq!(got.bot.as_deref(), Some("bot1"));
        let parsed: Record = serde_json::from_value(got.payload.clone()).unwrap();
        assert_eq!(parsed, rec);
    }

    #[tokio::test]
    async fn snapshots_keep_only_the_newest() {
        let log = EventLog::in_memory().await.unwrap();
        log.save_snapshot(10, Utc::now(), "{\"a\":1}")
            .await
            .unwrap();
        log.save_snapshot(20, Utc::now(), "{\"a\":2}")
            .await
            .unwrap();
        let (seq, state) = log.latest_snapshot().await.unwrap().unwrap();
        assert_eq!(seq, 20);
        assert!(state.contains("\"a\":2"));
    }

    /// The older snapshot row is deleted, not merely shadowed: after two saves
    /// the table holds exactly one row, so it cannot grow unbounded.
    #[tokio::test]
    async fn save_snapshot_prunes_older_rows() {
        let log = EventLog::in_memory().await.unwrap();
        log.save_snapshot(10, Utc::now(), "{\"a\":1}")
            .await
            .unwrap();
        log.save_snapshot(20, Utc::now(), "{\"a\":2}")
            .await
            .unwrap();

        let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM snapshots")
            .fetch_one(&log.pool)
            .await
            .unwrap();
        assert_eq!(count, 1, "only the newest snapshot row is kept");

        let (seq, _) = log.latest_snapshot().await.unwrap().unwrap();
        assert_eq!(seq, 20);
    }

    /// The log survives the process. This is the property the whole
    /// crash-recovery story rests on.
    #[tokio::test]
    async fn a_log_reopened_from_disk_retains_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let log = EventLog::open(&path).await.unwrap();
            for i in 0..10 {
                log.append(Utc::now(), None, &submitted(&format!("o{i}")))
                    .await
                    .unwrap();
            }
        } // dropped, as if the process died

        let reopened = EventLog::open(&path).await.unwrap();
        assert_eq!(reopened.len().await.unwrap(), 10);
    }
}
