//! The storage abstraction shared across the system.
//!
//! In-process plugins — `quant-dag` task handlers and `quant-stream` operators —
//! receive a `&dyn DataStore` through their context, so they can persist to the
//! **central** embedded database without depending on a concrete DB crate. The
//! real implementation lives in `quant-store` (embedded SurrealDB, M1); the
//! [`MemStore`] here is a dependency-free stand-in for tests and early dev.
//!
//! Out-of-process MCP servers do **not** use this — they exchange structured
//! data over MCP and the host persists it (the embedded DB is single-writer).
//!
//! TEACHES (Rust): defining behavior as a trait so callers depend on the
//! abstraction, plus a simple `Mutex<HashMap>` implementation of it.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::error::Result;

/// A minimal document store: JSON documents keyed by `(table, id)`, plus a
/// backend query escape hatch (SurrealQL once the real backend lands).
#[async_trait]
pub trait DataStore: Send + Sync {
    /// Insert or replace a document.
    async fn put(&self, table: &str, id: &str, doc: &serde_json::Value) -> Result<()>;

    /// Fetch a document by key, or `None` if absent.
    async fn get(&self, table: &str, id: &str) -> Result<Option<serde_json::Value>>;

    /// Run a backend query. Implementations that can't (e.g. [`MemStore`]) return
    /// [`crate::Error::NotImplemented`].
    async fn query(&self, statement: &str, vars: &serde_json::Value) -> Result<serde_json::Value>;
}

/// An in-memory [`DataStore`] for tests and early development. Not persistent.
#[derive(Default)]
pub struct MemStore {
    inner: Mutex<HashMap<(String, String), serde_json::Value>>,
}

impl MemStore {
    pub fn new() -> Self {
        MemStore::default()
    }
}

#[async_trait]
impl DataStore for MemStore {
    async fn put(&self, table: &str, id: &str, doc: &serde_json::Value) -> Result<()> {
        let mut map = self.inner.lock().expect("store mutex poisoned");
        map.insert((table.to_string(), id.to_string()), doc.clone());
        Ok(())
    }

    async fn get(&self, table: &str, id: &str) -> Result<Option<serde_json::Value>> {
        let map = self.inner.lock().expect("store mutex poisoned");
        Ok(map.get(&(table.to_string(), id.to_string())).cloned())
    }

    async fn query(
        &self,
        _statement: &str,
        _vars: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        Err(crate::Error::NotImplemented(
            "MemStore::query (use the SurrealDB-backed store)",
        ))
    }
}
