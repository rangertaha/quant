//! The async fetch layer (build stage 3d-ii, diagram 7). The UI thread never
//! blocks: it gathers the VISIBLE widgets' data needs, hands them to the
//! [`Fetcher`] which runs each route on the tokio pool, and folds results back
//! into the [`Snapshot`] via a channel. One fetch in-flight per route (dedup)
//! means a slow tick can't race an SSE nudge — the review's refetch race (3.2)
//! cannot occur.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use super::data::Client;
use super::tile::Tile;
use super::widget::{self, DataKey, Snapshot};

/// The routes the currently-VISIBLE widgets need (perf: hidden tabs fetch
/// nothing — only the focused child of a Tabbed/Stacked split is descended).
pub fn visible_routes(tree: &Tile) -> Vec<String> {
    let mut set = BTreeSet::new();
    collect(tree, &mut set);
    set.into_iter().collect()
}

fn collect(t: &Tile, set: &mut BTreeSet<String>) {
    match t {
        Tile::Leaf { widget, .. } => {
            if let Some(w) = widget::build(&widget.kind, &widget.config) {
                for DataKey::Route(r) in w.data_needs() {
                    set.insert(r);
                }
            }
        }
        Tile::Split {
            layout,
            children,
            focused,
            ..
        } => {
            if layout.orientation() == super::tile::Orientation::Stack {
                if let Some(c) = children.get(*focused) {
                    collect(c, set);
                }
            } else {
                for c in children {
                    collect(c, set);
                }
            }
        }
    }
}

/// One completed fetch, tagged with the generation it was spawned under so a
/// stale result from a pre-reconnect client can be recognized and dropped.
struct Fetched {
    route: String,
    data: Option<Value>,
    gen: u64,
}

/// Runs route fetches off the UI thread and folds results into the snapshot.
pub struct Fetcher {
    client: Client,
    tx: UnboundedSender<Fetched>,
    rx: UnboundedReceiver<Fetched>,
    in_flight: HashSet<String>,
    /// Bumped on every `set_client` (reconnect). A `Fetched` from an older
    /// generation is ignored, so an old client's slow response can never
    /// overwrite fresh data nor corrupt the current in-flight bookkeeping.
    gen: u64,
}

impl Fetcher {
    pub fn new(client: Client) -> Fetcher {
        let (tx, rx) = unbounded_channel();
        Fetcher {
            client,
            tx,
            rx,
            in_flight: HashSet::new(),
            gen: 0,
        }
    }

    /// Swap in a freshly-resolved client (after a reconnect): bump the
    /// generation (so any still-running OLD-client tasks are dropped on
    /// arrival) and clear the in-flight set so requests re-fire immediately
    /// with the new client/token.
    pub fn set_client(&mut self, client: Client) {
        self.client = client;
        self.invalidate();
    }

    /// Discard any in-flight fetch: bump the generation (so a pending result
    /// lands stale and is dropped) and clear the in-flight set so the next
    /// request re-fires. Used after a write so a forced refresh isn't deduped
    /// by a pre-write GET already in flight (which would show pre-write data).
    pub fn invalidate(&mut self) {
        self.gen += 1;
        self.in_flight.clear();
    }

    pub fn request(&mut self, routes: &[String]) {
        for route in routes {
            if self.in_flight.contains(route) {
                continue;
            }
            self.in_flight.insert(route.clone());
            let client = self.client.clone();
            let tx = self.tx.clone();
            let route = route.clone();
            let gen = self.gen;
            tokio::spawn(async move {
                let data = client.fetch_route(&route).await.ok();
                let _ = tx.send(Fetched { route, data, gen });
            });
        }
    }

    /// Fold every ready result into `snap`; returns whether anything changed
    /// (so the caller can mark the frame dirty). A failed fetch just clears its
    /// in-flight flag, leaving the last-good value in place. A result from a
    /// superseded generation is discarded without touching `in_flight` or
    /// `snap` (its route may already have a fresh fetch pending).
    pub fn drain(&mut self, snap: &mut Snapshot) -> bool {
        let mut changed = false;
        while let Ok(f) = self.rx.try_recv() {
            if f.gen != self.gen {
                continue;
            }
            self.in_flight.remove(&f.route);
            if let Some(data) = f.data {
                snap.insert(f.route, data);
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::tile::SplitLayout;
    use serde_json::json;

    #[test]
    fn visible_routes_skip_hidden_tabs() {
        // Tabbed[ tab0: bots, tab1: runs ] focused on tab0 → only /bots.
        let mut t = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::leaf("bots"), Tile::leaf("runs")],
        );
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 0;
        }
        assert_eq!(visible_routes(&t), vec!["/bots".to_string()]);
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1;
        }
        assert_eq!(visible_routes(&t), vec!["/runs".to_string()]);
    }

    #[test]
    fn visible_routes_gather_all_panes_of_a_split() {
        // Cols[ bots, runs ] — both visible → both routes, deduped + sorted.
        let t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("bots"), Tile::leaf("runs"), Tile::leaf("bots")],
        );
        assert_eq!(
            visible_routes(&t),
            vec!["/bots".to_string(), "/runs".to_string()]
        );
    }

    #[test]
    fn drain_folds_results_and_reports_change() {
        // The channel works without a running runtime; send directly.
        let client = Client::resolve(Some("http://127.0.0.1:1"));
        let mut fetcher = Fetcher::new(client);
        fetcher.in_flight.insert("/bots".to_string());
        fetcher
            .tx
            .send(Fetched {
                route: "/bots".into(),
                data: Some(json!({"bots": []})),
                gen: 0,
            })
            .unwrap();
        let mut snap = Snapshot::default();
        assert!(fetcher.drain(&mut snap), "a result changed the snapshot");
        assert!(snap.get("/bots").is_some());
        assert!(fetcher.in_flight.is_empty(), "in-flight cleared on drain");
        // A failed fetch (data: None) clears in-flight but doesn't change data.
        fetcher.in_flight.insert("/runs".to_string());
        fetcher
            .tx
            .send(Fetched {
                route: "/runs".into(),
                data: None,
                gen: 0,
            })
            .unwrap();
        assert!(!fetcher.drain(&mut snap), "a failed fetch is no change");
        assert!(fetcher.in_flight.is_empty());
    }

    #[test]
    fn set_client_clears_in_flight_for_reconnect() {
        let mut fetcher = Fetcher::new(Client::resolve(Some("http://127.0.0.1:1")));
        fetcher.in_flight.insert("/bots".to_string());
        // Swapping to a freshly-resolved client (server restart) clears in-flight
        // so requests re-fire with the new client/token instead of being deduped.
        fetcher.set_client(Client::resolve(Some("http://127.0.0.1:2")));
        assert!(fetcher.in_flight.is_empty());
    }

    #[test]
    fn invalidate_bumps_generation_so_a_pre_write_get_is_dropped() {
        // After a write, invalidate() must clear in-flight AND drop the result
        // of a GET that was already running (it would carry pre-write data).
        let mut fetcher = Fetcher::new(Client::resolve(Some("http://127.0.0.1:1")));
        fetcher.in_flight.insert("/entity/of/trader".to_string());
        fetcher.invalidate();
        assert!(
            fetcher.in_flight.is_empty(),
            "in-flight cleared for a re-fire"
        );
        fetcher
            .tx
            .send(Fetched {
                route: "/entity/of/trader".into(),
                data: Some(json!({"entities": ["stale"]})),
                gen: 0, // the pre-write GET
            })
            .unwrap();
        let mut snap = Snapshot::default();
        assert!(
            !fetcher.drain(&mut snap),
            "the pre-write result is discarded"
        );
        assert!(snap.get("/entity/of/trader").is_none());
    }

    #[test]
    fn drain_drops_a_stale_generation_result() {
        // A slow OLD-client task (gen 0) that lands after a reconnect (gen 1)
        // must not overwrite fresh data nor disturb the current in-flight set.
        let mut fetcher = Fetcher::new(Client::resolve(Some("http://127.0.0.1:1")));
        fetcher.set_client(Client::resolve(Some("http://127.0.0.1:2"))); // gen → 1
        fetcher.in_flight.insert("/bots".to_string()); // a fresh gen-1 fetch is pending
        fetcher
            .tx
            .send(Fetched {
                route: "/bots".into(),
                data: Some(json!({"bots": ["stale"]})),
                gen: 0, // spawned before the reconnect
            })
            .unwrap();
        let mut snap = Snapshot::default();
        assert!(
            !fetcher.drain(&mut snap),
            "a stale-gen result is not applied"
        );
        assert!(snap.get("/bots").is_none(), "stale data did not land");
        assert!(
            fetcher.in_flight.contains("/bots"),
            "stale drain left the pending fresh fetch intact"
        );
    }
}
