//! # quant-store
//!
//! The single persistence layer, backed by an **embedded** SurrealDB (in-process,
//! no external server; pure-Rust SurrealKV backend). Other crates talk to [`Store`]
//! and never touch the DB directly, so the storage engine can change without
//! rippling outward.
//!
//! [`Store`] implements [`DataStore`] (so in-process plugins persist through it)
//! and [`MarketData`] (so the backtester can read candles from it).
//!
//! ## What this crate teaches (Rust)
//! - Async database access with an embedded engine.
//! - A private on-disk record shape ([`StoredCandle`]) using plain `f64`/`i64`,
//!   converted to/from the domain [`Candle`], to avoid serialization friction.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use quant_core::{
    Candle, DataStore, Error, MarketData, Result, Symbol, TimeRange, Timeframe, Venue,
};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use serde::{Deserialize, Serialize};
use surrealdb::engine::local::{Db, SurrealKv};
use surrealdb::Surreal;

/// Map any SurrealDB error into the domain error type.
fn db_err(e: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("surrealdb: {e}"))
}

/// Handle to the embedded database. Cheap to clone (the `Surreal` handle is
/// reference-counted internally).
pub struct Store {
    path: PathBuf,
    db: Surreal<Db>,
}

impl Store {
    /// Open (creating if needed) the embedded database at `path`.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let db = Surreal::new::<SurrealKv>(path.to_string_lossy().to_string())
            .await
            .map_err(db_err)?;
        db.use_ns("quant").use_db("quant").await.map_err(db_err)?;
        tracing::info!(path = %path.display(), "opened embedded SurrealDB");
        Ok(Store { path, db })
    }

    /// Where the database lives on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Persist a batch of candles (idempotent: re-running upserts the same rows).
    pub async fn save_candles(&self, candles: &[Candle]) -> Result<()> {
        for candle in candles {
            let stored = StoredCandle::from_candle(candle);
            self.db
                .query("UPSERT type::thing('candle', $id) CONTENT $doc")
                .bind(("id", stored.id()))
                .bind(("doc", stored))
                .await
                .map_err(db_err)?;
        }
        Ok(())
    }
}

#[async_trait]
impl DataStore for Store {
    async fn put(&self, table: &str, id: &str, doc: &serde_json::Value) -> Result<()> {
        self.db
            .query("UPSERT type::thing($tb, $id) CONTENT $doc")
            .bind(("tb", table.to_string()))
            .bind(("id", id.to_string()))
            .bind(("doc", doc.clone()))
            .await
            .map_err(db_err)?;
        Ok(())
    }

    async fn get(&self, table: &str, id: &str) -> Result<Option<serde_json::Value>> {
        // OMIT id: SurrealDB's record id is a non-JSON `RecordId`; drop it so the
        // row deserializes cleanly into a plain JSON value.
        let mut res = self
            .db
            .query("SELECT * OMIT id FROM type::thing($tb, $id)")
            .bind(("tb", table.to_string()))
            .bind(("id", id.to_string()))
            .await
            .map_err(db_err)?;
        let rows: Vec<serde_json::Value> = res.take(0).map_err(db_err)?;
        Ok(rows.into_iter().next())
    }

    async fn query(&self, statement: &str, vars: &serde_json::Value) -> Result<serde_json::Value> {
        let mut query = self.db.query(statement);
        if let Some(obj) = vars.as_object() {
            for (key, value) in obj {
                query = query.bind((key.clone(), value.clone()));
            }
        }
        let mut res = query.await.map_err(db_err)?;
        let rows: Vec<serde_json::Value> = res.take(0).map_err(db_err)?;
        Ok(serde_json::Value::Array(rows))
    }
}

#[async_trait]
impl MarketData for Store {
    async fn candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Candle>> {
        let mut res = self
            .db
            .query(
                "SELECT * FROM candle \
                 WHERE symbol = $symbol AND timeframe = $tf \
                 AND ts_unix >= $start AND ts_unix <= $end \
                 ORDER BY ts_unix",
            )
            .bind(("symbol", symbol.as_str().to_string()))
            .bind(("tf", tf_str(timeframe)))
            .bind(("start", range.start.timestamp()))
            .bind(("end", range.end.timestamp()))
            .await
            .map_err(db_err)?;
        let rows: Vec<StoredCandle> = res.take(0).map_err(db_err)?;
        rows.iter().map(StoredCandle::to_candle).collect()
    }
}

/// On-disk candle representation: plain numeric/string fields that SurrealDB
/// stores cleanly. Converted to/from the domain [`Candle`].
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredCandle {
    venue: String,
    symbol: String,
    timeframe: String,
    ts_unix: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
}

impl StoredCandle {
    fn from_candle(c: &Candle) -> Self {
        StoredCandle {
            venue: venue_str(c.venue),
            symbol: c.symbol.as_str().to_string(),
            timeframe: tf_str(c.timeframe),
            ts_unix: c.ts.timestamp(),
            open: c.open.to_f64().unwrap_or(0.0),
            high: c.high.to_f64().unwrap_or(0.0),
            low: c.low.to_f64().unwrap_or(0.0),
            close: c.close.to_f64().unwrap_or(0.0),
            volume: c.volume.to_f64().unwrap_or(0.0),
        }
    }

    fn to_candle(&self) -> Result<Candle> {
        let ts: DateTime<Utc> = DateTime::from_timestamp(self.ts_unix, 0)
            .ok_or_else(|| Error::Invalid(format!("bad ts_unix {}", self.ts_unix)))?;
        let dec = |x: f64| rust_decimal::Decimal::from_f64(x).unwrap_or_default();
        Ok(Candle {
            venue: parse_venue(&self.venue),
            symbol: Symbol::new(&self.symbol),
            timeframe: parse_tf(&self.timeframe),
            ts,
            open: dec(self.open),
            high: dec(self.high),
            low: dec(self.low),
            close: dec(self.close),
            volume: dec(self.volume),
        })
    }

    /// Deterministic record id so re-backfilling upserts instead of duplicating.
    fn id(&self) -> String {
        let sym = sanitize(&self.symbol);
        format!("{}_{}_{}_{}", self.venue, sym, self.timeframe, self.ts_unix)
    }
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

fn venue_str(v: Venue) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|x| x.as_str().map(String::from))
        .unwrap_or_else(|| "coinbase".into())
}

fn parse_venue(s: &str) -> Venue {
    serde_json::from_value(serde_json::Value::String(s.to_string())).unwrap_or(Venue::Coinbase)
}

fn tf_str(t: Timeframe) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|x| x.as_str().map(String::from))
        .unwrap_or_else(|| "m1".into())
}

fn parse_tf(s: &str) -> Timeframe {
    serde_json::from_value(serde_json::Value::String(s.to_string())).unwrap_or(Timeframe::M1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use rust_decimal::Decimal;

    /// A unique, freshly-cleaned temp dir per test (SurrealKV is single-process
    /// per directory, so concurrent tests must not share one).
    fn temp_path(label: &str) -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("quant-store-test-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    fn sample(symbol: &str, ts: DateTime<Utc>, close: i64) -> Candle {
        Candle {
            venue: Venue::Coinbase,
            symbol: Symbol::new(symbol),
            timeframe: Timeframe::M1,
            ts,
            open: Decimal::from(close),
            high: Decimal::from(close),
            low: Decimal::from(close),
            close: Decimal::from(close),
            volume: Decimal::from(1),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn candle_round_trip() {
        let store = Store::open(temp_path("candles")).await.unwrap();
        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let candles = vec![
            sample("BTC-USD", t0, 100),
            sample("BTC-USD", t0 + Duration::minutes(1), 101),
        ];
        store.save_candles(&candles).await.unwrap();

        let range = TimeRange {
            start: t0 - Duration::minutes(1),
            end: t0 + Duration::minutes(5),
        };
        let read = store
            .candles(&Symbol::new("BTC-USD"), Timeframe::M1, range)
            .await
            .unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].close, Decimal::from(100));
        assert_eq!(read[1].close, Decimal::from(101));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn datastore_put_get() {
        let store = Store::open(temp_path("kv")).await.unwrap();
        store
            .put("kv", "a", &serde_json::json!({"x": 1}))
            .await
            .unwrap();
        let got = store.get("kv", "a").await.unwrap().unwrap();
        assert_eq!(got.get("x").and_then(|v| v.as_i64()), Some(1));
    }
}
