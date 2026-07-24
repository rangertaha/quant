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

/// One completed fetch.
struct Fetched {
    route: String,
    data: Option<Value>,
}

/// Runs route fetches off the UI thread and folds results into the snapshot.
pub struct Fetcher {
    client: Client,
    tx: UnboundedSender<Fetched>,
    rx: UnboundedReceiver<Fetched>,
    in_flight: HashSet<String>,
}

impl Fetcher {
    pub fn new(client: Client) -> Fetcher {
        let (tx, rx) = unbounded_channel();
        Fetcher {
            client,
            tx,
            rx,
            in_flight: HashSet::new(),
        }
    }

    /// Spawn a fetch for each route not already in flight (dedup). Never blocks.
    /// Swap in a freshly-resolved client (after a reconnect) and clear the
    /// in-flight set so requests re-fire immediately with the new client/token.
    /// Results from tasks spawned on the OLD client still drain harmlessly.
    pub fn set_client(&mut self, client: Client) {
        self.client = client;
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
            tokio::spawn(async move {
                let data = client.fetch_route(&route).await.ok();
                let _ = tx.send(Fetched { route, data });
            });
        }
    }

    /// Fold every ready result into `snap`; returns whether anything changed
    /// (so the caller can mark the frame dirty). A failed fetch just clears its
    /// in-flight flag, leaving the last-good value in place.
    pub fn drain(&mut self, snap: &mut Snapshot) -> bool {
        let mut changed = false;
        while let Ok(f) = self.rx.try_recv() {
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
}
