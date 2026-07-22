//! Durable state: an append-only event store, and projections folded from it.
//!
//! The store is a **port** ([`EventStore`]) with the backend chosen at runtime
//! from `[state]` config — [`sqlite::EventLog`] by default, or
//! [`postgres::PgEventLog`] behind the `postgres` feature.
//!
//! **Status: built and tested, NOT yet wired into the live path.** The
//! `serve`/`paper` runner persists via `server::runs::RunStore` (a whole-artifact
//! JSON rewrite per bar), and nothing on startup calls [`Projection::restore`] to
//! reconstruct state from the log. So the "append-only log = source of truth /
//! crash-only recovery / replay reconstructs state" guarantees below hold of this
//! subsystem *in isolation* but are not yet the running system's recovery story —
//! wiring the live executor to `append` before the broker and to restore on boot
//! is a tracked follow-up.

pub mod event_store;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod projection;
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
