//! Durable state: an append-only event store, and projections folded from it.
//!
//! The store is a **port** ([`EventStore`]) with the backend chosen at runtime
//! from `[state]` config — [`sqlite::EventLog`] by default, or
//! [`postgres::PgEventLog`] behind the `postgres` feature.
//!
//! **Status: wired into `serve` behind `[state].enabled` (default off), for the
//! paper path.** When enabled, `server::runner::run` opens the store, replays and
//! integrity-verifies the log on boot ([`Projection::restore_verified`]), records
//! a boot reconciliation so the log stays coherent across restarts (a restarted
//! paper session is flat, so each recovered position is reset to flat via a
//! `PositionAdjusted`), and appends every fill (`OrderSubmitted` + `OrderFilled`)
//! and gate rejection forward. `RunStore` still holds the dashboard artifact.
//!
//! **Still deferred (Phase 5, with the real broker):** the append happens *after*
//! the paper fill, not *before* dispatch — the crash-safety ordering only matters
//! for a network order that can outlive a crash; and the recovered state is not
//! yet SEEDED back into the running engine (the `Projection` is per-symbol, the
//! supervisor per-bot), so recovery reconciles to flat rather than resuming the
//! prior position against the venue. Both land when a real broker is registered.

pub mod auth;
pub mod entity;
pub mod event_store;
pub mod keyed_lock;
pub mod overrides;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod projection;
pub mod secret_crypto;
pub mod sqlite;

use std::path::Path;

use crate::config::StateConfig;
use crate::core::Result;

pub use event_store::{EventStore, LoggedEvent, Record};
pub use projection::{Projection, Snapshot};
pub use sqlite::EventLog;

#[cfg(feature = "postgres")]
pub use postgres::PgEventLog;

/// Open the event store the config selects, returning it behind the port so the
/// rest of the system is backend-agnostic. `data_dir` roots the default SQLite
/// path when `[state].path` is omitted.
///
/// Selecting the `postgres` backend in a binary built without the `postgres`
/// feature fails here with a clear message, mirroring the object-store backends
/// — not a panic at the first write.
pub async fn open_event_store(cfg: &StateConfig, data_dir: &Path) -> Result<Box<dyn EventStore>> {
    match cfg {
        StateConfig::Sqlite { path, .. } => {
            let path = path.clone().unwrap_or_else(|| data_dir.join("state.db"));
            Ok(Box::new(sqlite::EventLog::open(path).await?))
        }
        StateConfig::Postgres { url, .. } => {
            #[cfg(feature = "postgres")]
            {
                Ok(Box::new(postgres::PgEventLog::connect(url).await?))
            }
            #[cfg(not(feature = "postgres"))]
            {
                let _ = url;
                Err(crate::core::Error::Other(anyhow::anyhow!(
                    "STATE.BACKEND_UNAVAILABLE: config selects the postgres state backend, \
                     but this binary was built without the `postgres` feature (rebuild with \
                     --features postgres)"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn selector_opens_sqlite_at_the_default_path() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = StateConfig::Sqlite {
            enabled: true,
            path: None,
        };
        // Returns a working store behind the port; default path is <data_dir>/state.db.
        let store = open_event_store(&cfg, dir.path()).await.unwrap();
        assert_eq!(store.len().await.unwrap(), 0);
        assert!(dir.path().join("state.db").exists());
    }

    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn postgres_without_the_feature_fails_clearly() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = StateConfig::Postgres {
            enabled: true,
            url: "postgres://x@y/z".into(),
        };
        match open_event_store(&cfg, dir.path()).await {
            Err(e) => assert!(e.to_string().contains("STATE.BACKEND_UNAVAILABLE")),
            Ok(_) => panic!("postgres backend must fail without the feature"),
        }
    }
}
