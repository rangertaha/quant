//! Serialize read-modify-write on a keyed resource.
//!
//! Several stores update a file by reading it, merging, and writing it back.
//! That sequence is only correct if nothing else touches the same key in
//! between: two concurrent writers both read the old contents, both merge their
//! own rows, and the second write silently discards the first's — a lost
//! update, invisible until someone notices data missing.
//!
//! The catalogue had exactly that: two backfills for the same
//! `venue/symbol/timeframe/year` (two `/jobs` submissions, or a job plus a CLI
//! run) could each lose the other's chunk, and because backfill only re-fetches
//! ranges the gap report asks for, the loss stayed invisible until a later
//! `verify`.
//!
//! **Scope: one process.** This makes concurrent tasks and threads safe. Two
//! separate `quant` processes writing the same key still race — that needs an
//! OS file lock, and is tracked separately. Nothing here pretends otherwise.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A registry of per-key locks, created on demand.
#[derive(Default)]
pub struct KeyedLock {
    /// The map itself is guarded by a std mutex held only long enough to clone
    /// an `Arc` — never across an await, so it cannot deadlock with the async
    /// locks it hands out.
    keys: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl KeyedLock {
    pub fn new() -> KeyedLock {
        KeyedLock::default()
    }

    /// Acquire the lock for `key`, waiting if another task holds it.
    ///
    /// Hold the returned guard for the WHOLE read-modify-write, not just the
    /// write: releasing after the read is the same race with extra steps.
    pub async fn lock(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let entry = {
            let mut map = self.keys.lock().unwrap_or_else(|p| p.into_inner());
            // Drop locks nobody else holds, so a long-lived process that touches
            // many keys does not grow this map forever. `Arc::strong_count == 1`
            // means only the map holds it — no waiter, no holder.
            if map.len() > PRUNE_ABOVE {
                map.retain(|_, v| Arc::strong_count(v) > 1);
            }
            Arc::clone(map.entry(key.to_string()).or_default())
        };
        entry.lock_owned().await
    }
}

/// Only bother pruning once the map is larger than this — pruning is O(n), and
/// a handful of series is the normal case.
const PRUNE_ABOVE: usize = 256;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The point of the whole module: concurrent read-modify-write on ONE key
    /// must not interleave, because interleaving is how an update gets lost.
    #[tokio::test]
    async fn one_key_serializes_read_modify_write() {
        let locks = Arc::new(KeyedLock::new());
        // A "file": read it, pause (where the race used to open), write back.
        let cell = Arc::new(Mutex::new(0usize));
        let overlaps = Arc::new(AtomicUsize::new(0));
        let inside = Arc::new(AtomicUsize::new(0));

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let (locks, cell, overlaps, inside) = (
                locks.clone(),
                cell.clone(),
                overlaps.clone(),
                inside.clone(),
            );
            tasks.push(tokio::spawn(async move {
                let _g = locks.lock("venue/BTC-USD/1h/2024").await;
                if inside.fetch_add(1, Ordering::SeqCst) != 0 {
                    overlaps.fetch_add(1, Ordering::SeqCst);
                }
                let read = *cell.lock().unwrap();
                tokio::task::yield_now().await; // the window a lost update needs
                *cell.lock().unwrap() = read + 1;
                inside.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(
            overlaps.load(Ordering::SeqCst),
            0,
            "no two writers overlapped"
        );
        assert_eq!(*cell.lock().unwrap(), 8, "every update survived");
    }

    /// Different keys must NOT serialize against each other — a lock per series,
    /// not one global lock, or backfilling two symbols would be needlessly
    /// sequential.
    #[tokio::test]
    async fn different_keys_do_not_block_each_other() {
        let locks = KeyedLock::new();
        let a = locks.lock("series-a").await;
        // If this blocked on `a`, the timeout would fire.
        let b = tokio::time::timeout(std::time::Duration::from_secs(2), locks.lock("series-b"))
            .await
            .expect("a different key is not blocked by a held one");
        drop((a, b));
    }

    #[tokio::test]
    async fn unused_locks_are_pruned_so_the_map_cannot_grow_forever() {
        let locks = KeyedLock::new();
        for i in 0..(PRUNE_ABOVE + 50) {
            drop(locks.lock(&format!("key-{i}")).await);
        }
        let len = locks.keys.lock().unwrap().len();
        assert!(
            len <= PRUNE_ABOVE + 1,
            "released locks are reclaimed, got {len} entries"
        );
    }
}
