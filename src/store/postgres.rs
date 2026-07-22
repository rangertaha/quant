//! PostgreSQL event store — behind the `postgres` feature.
//!
//! The same append-only [`EventStore`] contract as [`crate::store::sqlite`],
//! against a Postgres server selected by `[state] backend = "postgres"` in
//! config. The SQL differs by dialect only (`BIGSERIAL`, `$n` placeholders,
//! `RETURNING`, `ON CONFLICT`); the semantics are identical, so a projection
//! folds either backend the same way.
//!
//! Durability is the server's job here (synchronous commit); unlike the
//! single-file SQLite backend there are no journal pragmas to set.

use chrono::{DateTime, TimeZone, Utc};
use sqlx::{PgPool, Row};

use crate::core::{Error, Result};
use crate::store::event_store::{EventStore, LoggedEvent, Record};

fn db<E: std::error::Error + Send + Sync + 'static>(e: E) -> Error {
    Error::Other(e.into())
}

/// A fixed key for the append advisory lock. Any constant works; it only has to
/// be the same for every appender against this log.
const APPEND_LOCK: i64 = 0x0071_7561_6e74_016c; // "quant\x01l"

/// A PostgreSQL-backed [`EventStore`].
pub struct PgEventLog {
    pool: PgPool,
}

impl PgEventLog {
    /// Connect to the server at `url` (e.g. `postgres://user:pw@host/db`) and
    /// ensure the schema exists.
    pub async fn connect(url: &str) -> Result<Self> {
        let pool = PgPool::connect(url).await.map_err(db)?;
        Self::init(pool).await
    }

    async fn init(pool: PgPool) -> Result<Self> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS events (
                 seq     BIGSERIAL PRIMARY KEY,
                 ts_ns   BIGINT NOT NULL,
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
                 seq     BIGINT PRIMARY KEY,
                 ts_ns   BIGINT NOT NULL,
                 state   TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .map_err(db)?;
        Ok(PgEventLog { pool })
    }
}

#[async_trait::async_trait]
impl EventStore for PgEventLog {
    async fn append(&self, ts: DateTime<Utc>, bot: Option<&str>, record: &Record) -> Result<i64> {
        let payload = serde_json::to_string(record).map_err(|e| Error::Other(e.into()))?;

        // Serialize appends so BIGSERIAL commit order matches seq order.
        //
        // `seq` is drawn from a sequence at INSERT time, but Postgres does not
        // guarantee that a lower `seq` becomes *visible* before a higher one: two
        // concurrent appenders can commit out of seq order. A tailing projection
        // reading `WHERE seq > $last` between those commits would see the higher
        // seq, advance past it, and never observe the lower-seq event that
        // committed a moment later — permanently dropping it (e.g. a lost
        // OrderSubmitted). A transaction-scoped advisory lock makes the whole
        // draw-and-commit atomic across appenders; it is uncontended in the
        // single-writer case (SQLite gets the same guarantee for free via WAL).
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(APPEND_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let row = sqlx::query(
            "INSERT INTO events (ts_ns, bot, kind, payload) VALUES ($1, $2, $3, $4) RETURNING seq",
        )
        .bind(ts.timestamp_nanos_opt().unwrap_or(0))
        .bind(bot)
        .bind(record.kind())
        .bind(payload)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let seq = row.try_get("seq").map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(seq)
    }

    async fn read_from(&self, after: i64) -> Result<Vec<LoggedEvent>> {
        let rows = sqlx::query(
            "SELECT seq, ts_ns, bot, kind, payload FROM events WHERE seq > $1 ORDER BY seq",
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
                // offending seq, not a silent `Null`.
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
        sqlx::query(
            "INSERT INTO snapshots (seq, ts_ns, state) VALUES ($1, $2, $3)
             ON CONFLICT (seq) DO UPDATE SET ts_ns = EXCLUDED.ts_ns, state = EXCLUDED.state",
        )
        .bind(seq)
        .bind(ts.timestamp_nanos_opt().unwrap_or(0))
        .bind(state)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        // Only the newest snapshot is ever read; drop older rows so the table
        // does not grow unbounded (mirrors the SQLite backend).
        sqlx::query("DELETE FROM snapshots WHERE seq < $1")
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

    /// End-to-end against a real server. Ignored by default — it needs a
    /// Postgres reachable at `QUANT_TEST_PG_URL`. Run with:
    ///   QUANT_TEST_PG_URL=postgres://... cargo test --features postgres -- --ignored
    #[tokio::test]
    #[ignore = "needs a live PostgreSQL server (set QUANT_TEST_PG_URL)"]
    async fn round_trips_against_a_live_server() {
        let url = std::env::var("QUANT_TEST_PG_URL").expect("QUANT_TEST_PG_URL");
        let log = PgEventLog::connect(&url).await.unwrap();
        let seq = log
            .append(Utc::now(), Some("b"), &submitted("a"))
            .await
            .unwrap();
        let after = log.read_from(seq - 1).await.unwrap();
        assert!(after.iter().any(|e| e.seq == seq));
    }
}
