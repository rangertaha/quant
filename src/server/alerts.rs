//! Price-alert definitions, persisted to disk and managed over the API.
//!
//! An alert is a standing rule — "notify me when SYMBOL trades above/below a
//! price". This module is the *definition store*: create, list, and delete
//! rules, persisted under `<data_dir>/alerts/alerts.json` and reloaded on every
//! read. Writes are atomic (the same temp + fsync + rename discipline
//! [`crate::server::runs::RunStore`] uses) and mutations are serialized by a
//! process-wide lock, so concurrent handler calls cannot lose updates and a
//! reader never sees torn JSON.
//!
//! NOTE: server-side *firing* — evaluating live quotes against these
//! definitions and emitting a notification when one crosses — is out of scope
//! here and wires in when the quote stream exists. Until then the desktop app
//! evaluates crossings client-side against the prices it already streams; this
//! store only owns the durable definitions those evaluations read from.

use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::core::{Error, Result};

/// The comparison a price alert fires on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertOp {
    /// Fire when the price rises to or through the level.
    Above,
    /// Fire when the price falls to or through the level.
    Below,
}

impl AlertOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            AlertOp::Above => "above",
            AlertOp::Below => "below",
        }
    }
}

/// A stored price-alert definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub id: String,
    pub symbol: String,
    pub op: AlertOp,
    pub price: f64,
    /// An optional note shown when the alert fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Whether the alert is armed. Kept for a future enable/disable toggle; new
    /// alerts are created active.
    pub active: bool,
    pub created_at: DateTime<Utc>,
}

/// The fields a client supplies to create an alert. The id, `active`, and
/// `created_at` are minted server-side, never accepted from the body.
#[derive(Debug, Clone, Deserialize)]
pub struct NewAlert {
    pub symbol: String,
    pub op: AlertOp,
    pub price: f64,
    #[serde(default)]
    pub message: Option<String>,
}

impl NewAlert {
    /// Reject a nonsensical alert before it is persisted: a level must be a
    /// finite, positive price, and the symbol must not be blank. Without this a
    /// `{"price": -1}` or `{"price": NaN}` or empty-symbol alert is stored and
    /// served — a rule that can never fire correctly. Returns the reason for a
    /// `400`.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if !self.price.is_finite() || self.price <= 0.0 {
            return Err(format!(
                "price must be a positive, finite number (got {})",
                self.price
            ));
        }
        if self.symbol.trim().is_empty() {
            return Err("symbol must not be empty".into());
        }
        Ok(())
    }
}

/// Persists and reads alert definitions under `<data_dir>/alerts/`.
///
/// The whole set lives in one `alerts.json` array — there are few alerts and
/// they are read together, so a file per alert (as runs do) would buy nothing.
/// Every call reads or rewrites that file, so the on-disk copy is the source of
/// truth and a restart reloads it for free.
pub struct AlertStore {
    root: PathBuf,
}

/// Serializes every alert read-modify-write across the process.
///
/// The HTTP handlers construct a fresh `AlertStore` per request, so a lock on
/// the instance would exclude nothing — two instances over the same file must
/// still exclude each other, or two concurrent `POST /alerts` both read the
/// same set and the last writer silently drops the other's alert. One store
/// per process in practice, so a process-wide lock is coarse but correct.
static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take the process-wide write lock, surviving a poisoned mutex — the lock
/// guards no in-memory invariant (the file is the source of truth), so a
/// panicked earlier holder must not wedge every later alert mutation.
fn write_lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl AlertStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        AlertStore {
            root: data_dir.into().join("alerts"),
        }
    }

    fn file(&self) -> PathBuf {
        self.root.join("alerts.json")
    }

    /// Every stored alert, newest first. A missing store is an empty list, not
    /// an error — nothing has been created yet.
    pub fn list(&self) -> Result<Vec<Alert>> {
        let path = self.file();
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut alerts: Vec<Alert> = serde_json::from_slice(&bytes).map_err(json_err)?;
        alerts.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(alerts)
    }

    /// Persist the full set, creating the directory on first write. Atomic
    /// (temp + fsync + rename, as `RunStore` writes): a crash mid-write or a
    /// concurrent `list()` sees the old complete file or the new one, never
    /// torn JSON — a torn file would 500 every alert endpoint until repaired.
    fn save(&self, alerts: &[Alert]) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let bytes = serde_json::to_vec_pretty(alerts).map_err(json_err)?;
        crate::server::runs::write_atomic(&self.file(), &bytes)
    }

    /// Create and persist an alert, minting its id, `created_at`, and armed
    /// state. Returns the stored record.
    pub fn create(&self, new: NewAlert) -> Result<Alert> {
        let alert = Alert {
            id: format!("al_{}", uuid::Uuid::new_v4()),
            symbol: new.symbol,
            op: new.op,
            price: new.price,
            message: new.message.filter(|m| !m.trim().is_empty()),
            active: true,
            created_at: Utc::now(),
        };
        let _guard = write_lock();
        let mut alerts = self.list()?;
        alerts.push(alert.clone());
        self.save(&alerts)?;
        Ok(alert)
    }

    /// Delete an alert by id; `true` if one was removed, `false` if the id was
    /// unknown (a delete is idempotent — deleting a gone alert is not an error).
    pub fn delete(&self, id: &str) -> Result<bool> {
        let _guard = write_lock();
        let mut alerts = self.list()?;
        let before = alerts.len();
        alerts.retain(|a| a.id != id);
        let removed = alerts.len() != before;
        if removed {
            self.save(&alerts)?;
        }
        Ok(removed)
    }
}

fn json_err(e: serde_json::Error) -> Error {
    Error::Other(anyhow::anyhow!("alert JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_alert(symbol: &str, op: AlertOp, price: f64) -> NewAlert {
        NewAlert {
            symbol: symbol.into(),
            op,
            price,
            message: None,
        }
    }

    #[test]
    fn an_alert_round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = AlertStore::new(dir.path());
        let created = store
            .create(new_alert("BTC-USD", AlertOp::Above, 70_000.0))
            .unwrap();
        assert!(created.id.starts_with("al_"));
        assert!(created.active);

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0], created);
    }

    #[test]
    fn listing_an_empty_store_is_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = AlertStore::new(dir.path());
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn a_fresh_store_reloads_persisted_alerts() {
        let dir = tempfile::tempdir().unwrap();
        AlertStore::new(dir.path())
            .create(new_alert("ETH-USD", AlertOp::Below, 3_000.0))
            .unwrap();
        // A brand-new store over the same dir sees the persisted alert — the
        // on-disk file is the source of truth across restarts.
        let reloaded = AlertStore::new(dir.path()).list().unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].symbol, "ETH-USD");
        assert_eq!(reloaded[0].op, AlertOp::Below);
    }

    #[test]
    fn deleting_removes_one_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = AlertStore::new(dir.path());
        let a = store
            .create(new_alert("BTC-USD", AlertOp::Above, 70_000.0))
            .unwrap();
        store
            .create(new_alert("BTC-USD", AlertOp::Below, 60_000.0))
            .unwrap();

        assert!(store.delete(&a.id).unwrap(), "removed the first alert");
        assert_eq!(store.list().unwrap().len(), 1);
        // Deleting a gone alert is a no-op, not an error.
        assert!(!store.delete(&a.id).unwrap());
    }

    #[test]
    fn a_nonsensical_alert_is_refused() {
        // Non-positive / non-finite price and a blank symbol are rejected — a
        // rule that could never fire correctly must not be stored.
        let bad_price = |p: f64| NewAlert {
            symbol: "BTC-USD".into(),
            op: AlertOp::Above,
            price: p,
            message: None,
        };
        for p in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(bad_price(p).validate().is_err(), "price {p} rejected");
        }
        let blank = NewAlert {
            symbol: "   ".into(),
            op: AlertOp::Above,
            price: 1.0,
            message: None,
        };
        assert!(blank.validate().is_err(), "blank symbol rejected");
        // A well-formed alert passes.
        assert!(bad_price(70_000.0).validate().is_ok());
    }

    #[test]
    fn a_blank_message_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let store = AlertStore::new(dir.path());
        let created = store
            .create(NewAlert {
                symbol: "BTC-USD".into(),
                op: AlertOp::Above,
                price: 1.0,
                message: Some("   ".into()),
            })
            .unwrap();
        assert_eq!(created.message, None, "whitespace-only message is dropped");
    }

    #[test]
    fn concurrent_creates_lose_nothing() {
        // The handlers construct a fresh AlertStore per request and axum runs
        // them concurrently — an unserialized read-modify-write here means two
        // POSTs both read the same set and the last writer drops the other's
        // alert. Distinct instances over one dir mirror that exactly; the
        // process-wide write lock is what makes every create survive.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for i in 0..4 {
                        AlertStore::new(&path)
                            .create(new_alert("BTC-USD", AlertOp::Above, (t * 4 + i) as f64))
                            .unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(
            AlertStore::new(&path).list().unwrap().len(),
            32,
            "every concurrent create must survive"
        );
    }

    #[test]
    fn list_is_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = AlertStore::new(dir.path());
        let first = store
            .create(new_alert("BTC-USD", AlertOp::Above, 1.0))
            .unwrap();
        // created_at is minted from the clock; nudge to guarantee ordering even
        // if the two creates land in the same microsecond.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = store
            .create(new_alert("BTC-USD", AlertOp::Above, 2.0))
            .unwrap();
        let listed = store.list().unwrap();
        assert_eq!(listed[0].id, second.id, "newest first");
        assert_eq!(listed[1].id, first.id);
    }
}
