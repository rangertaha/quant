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

/// What the currently-VISIBLE widgets need: routes to poll, and sources to run.
///
/// ONE walk for both. The rule about what counts as visible — only the focused
/// child of a Tabbed/Stacked split is descended, so hidden tabs cost nothing —
/// is subtle enough that a second copy for sources would eventually disagree
/// with this one about which widgets are live.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Needs {
    pub routes: Vec<String>,
    /// The sources wanted, each with the widget's own overrides.
    pub sources: Vec<SourceNeed>,
}

/// A source a widget wants, and how THAT widget wants it read.
///
/// The name alone was not enough: `sources.json` holds defaults, and the SOURCE
/// tab lets an operator give one widget its own SQL and its own interval. Asking
/// only for the name silently dropped both, so an operator could write a query,
/// save it, watch it on screen, and have the driver run the file's empty one.
#[derive(Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceNeed {
    pub name: String,
    /// The widget's SQL, if it set any.
    pub query: Option<String>,
    /// The widget's ⟳ interval, if it set one.
    pub refresh: Option<String>,
}

pub fn visible_needs(tree: &Tile) -> Needs {
    needs_of(std::iter::once(tree))
}

/// What EVERY layer's panes need — the tiling tree and each float.
///
/// A floated pane is still a pane. Asked of the tree alone, floating the only
/// reader of a source made it vanish from the wanted set: the supervisor
/// cancelled the service and its rows were dropped, so the float redrew empty —
/// and a route-fed float froze on its last snapshot. `sync_store` walks every
/// layer for exactly this reason and said so; the data lifecycle did not.
pub fn needs_of<'a>(layers: impl Iterator<Item = &'a Tile>) -> Needs {
    let mut routes = BTreeSet::new();
    let mut sources = BTreeSet::new();
    for root in layers {
        collect(root, &mut routes, &mut sources);
    }
    Needs {
        routes: routes.into_iter().collect(),
        sources: sources.into_iter().collect(),
    }
}

/// The routes half, for callers that only poll.
pub fn visible_routes(tree: &Tile) -> Vec<String> {
    visible_needs(tree).routes
}

fn collect(t: &Tile, routes: &mut BTreeSet<String>, sources: &mut BTreeSet<SourceNeed>) {
    match t {
        Tile::Leaf { widget, .. } => {
            if let Some(w) = widget::build(&widget.kind, &widget.config) {
                let text = |k: &str| {
                    widget
                        .config
                        .get(k)
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                };
                for need in w.data_needs() {
                    match need {
                        DataKey::Route(r) => {
                            routes.insert(r);
                        }
                        DataKey::Source(name) => {
                            sources.insert(SourceNeed {
                                name,
                                query: text("sql"),
                                refresh: text("refresh"),
                            });
                        }
                    }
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
                    collect(c, routes, sources);
                }
            } else {
                for c in children {
                    collect(c, routes, sources);
                }
            }
        }
    }
}

/// One completed fetch, tagged with the generation it was spawned under so a
/// stale result from a pre-reconnect client can be recognized and dropped.
struct Fetched {
    route: String,
    /// The payload, or what went wrong. The error used to be dropped on the
    /// floor with `.ok()`, which made an authentication failure INVISIBLE: with
    /// no valid token every route 401s, `drain` reports nothing changed, and on
    /// a cold start the "reconnecting…" banner never fires either (it needs a
    /// previous success). The operator got empty widgets and silence.
    data: Result<Value, String>,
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
    /// The most recent fetch failure not yet reported, and the last one that
    /// WAS — so a route failing every poll is said once rather than repainting
    /// the status line three times a second.
    /// The failure not yet reported, and the last one that WAS — each with the
    /// ROUTE it came from.
    ///
    /// The route matters: "has it recovered since?" is a question about one
    /// route. A single `recovered` flag set by any route's success made a
    /// permanently-broken route re-report on EVERY cycle as long as some other
    /// route was fine — which is the repaint this suppression exists to prevent,
    /// arrived at from the other direction.
    error: Option<(String, String)>,
    /// The last message reported PER ROUTE.
    ///
    /// A single slot could only remember one route, and every message is
    /// route-prefixed so two routes never produce the same one — so with a
    /// server down and `/account` and `/runs` both failing, each poll found a
    /// different pair than the one remembered and reported it. The status line
    /// was repainted every cycle with alternating errors, each clobbered before
    /// it could be read: the exact repaint the suppression exists to prevent,
    /// reached with two dead routes instead of one.
    reported: std::collections::BTreeMap<String, String>,
}

impl Fetcher {
    pub(crate) fn new(client: Client) -> Fetcher {
        let (tx, rx) = unbounded_channel();
        Fetcher {
            client,
            tx,
            rx,
            in_flight: HashSet::new(),
            gen: 0,
            error: None,
            reported: std::collections::BTreeMap::new(),
        }
    }

    /// Swap in a freshly-resolved client (after a reconnect): bump the
    /// generation (so any still-running OLD-client tasks are dropped on
    /// arrival) and clear the in-flight set so requests re-fire immediately
    /// with the new client/token.
    pub(crate) fn set_client(&mut self, client: Client) {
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
                let data = client
                    .fetch_route(&route)
                    .await
                    .map_err(|e| format!("{route}: {e}"));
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
            match f.data {
                Ok(data) => {
                    // THIS route recovered, so its next failure is a new outage.
                    // Only its own — another route's success says nothing about
                    // whether this one is still broken.
                    self.reported.remove(&f.route);
                    snap.insert(f.route, data);
                    changed = true;
                }
                Err(e) => self.error = Some((f.route.clone(), e)),
            }
        }
        changed
    }

    /// A fetch failure worth telling the operator about, if one has arrived
    /// since the last DIFFERENT one. `None` while nothing is failing, or while
    /// the same thing keeps failing — the caller shows this on the status line,
    /// which must not be repainted three times a second by one dead route.
    ///
    /// A success does not CLEAR it — the reachability banner already says when
    /// the server came back, and an error that scrolled past unread is worse
    /// than a stale one — but it does mean the next identical failure is a new
    /// outage rather than the same one still going, and a new outage is said
    /// again. Otherwise a recurring failure was announced once per process and
    /// then silent for the session.
    pub fn take_error(&mut self) -> Option<String> {
        let (route, message) = self.error.take()?;
        if self.reported.get(&route) == Some(&message) {
            return None;
        }
        self.reported.insert(route, message.clone());
        Some(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::tile::SplitLayout;
    use serde_json::json;

    /// TWO routes failing at once do not defeat the suppression.
    ///
    /// Regression: `reported` held one route, and every message is
    /// route-prefixed so two routes never produce the same one — so with a server
    /// down each poll found a different pair than the one remembered and reported
    /// it. The status line was repainted every cycle with alternating errors, each
    /// clobbered before it could be read: the very repaint the suppression exists
    /// to prevent. Both earlier tests used a single route.
    #[test]
    fn two_routes_failing_at_once_are_each_said_once() {
        let mut f = Fetcher::new(Client::for_test("http://127.0.0.1:1"));
        let acct = || Some(("/account".to_string(), "/account: no JSON".to_string()));
        let runs = || Some(("/runs".to_string(), "/runs: no JSON".to_string()));

        // Each is announced once.
        f.error = acct();
        assert!(f.take_error().is_some(), "the first route");
        f.error = runs();
        assert!(f.take_error().is_some(), "the second route");

        // And then NEITHER repaints, however they interleave.
        for _ in 0..5 {
            f.error = acct();
            assert_eq!(f.take_error(), None, "/account is not repainted");
            f.error = runs();
            assert_eq!(f.take_error(), None, "/runs is not repainted");
        }

        // One recovering re-arms only ITSELF.
        let mut snap = Snapshot::default();
        f.tx.send(Fetched {
            gen: f.gen,
            route: "/runs".into(),
            data: Ok(json!({"runs": []})),
        })
        .expect("send");
        f.drain(&mut snap);
        f.error = runs();
        assert!(f.take_error().is_some(), "/runs broke again, so it is said");
        f.error = acct();
        assert_eq!(
            f.take_error(),
            None,
            "/account never recovered, so it is still the same outage"
        );
    }

    /// A route that breaks, recovers and breaks AGAIN is reported again.
    ///
    /// Regression: `reported` was never cleared by anything, so an identical
    /// error was announced once per PROCESS. After any other status message
    /// overwrote the line, a route failing every three-second cycle left the
    /// operator with an empty widget and no text for the rest of the session.
    #[test]
    fn a_second_outage_is_reported_even_with_the_same_message() {
        let mut f = Fetcher::new(Client::for_test("http://127.0.0.1:1"));
        let boom = || "/account did not answer with JSON".to_string();

        let fail = || Some(("/account".to_string(), boom()));
        // First outage: said.
        f.error = fail();
        assert_eq!(f.take_error().as_deref(), Some(boom().as_str()));
        // Still failing: said once, not three times a second.
        f.error = fail();
        assert_eq!(f.take_error(), None, "the same outage is not repainted");

        // It RECOVERS, then breaks again with the same message. That is a new
        // outage and the operator is told.
        let mut snap = Snapshot::default();
        f.tx.send(Fetched {
            gen: f.gen,
            route: "/account".into(),
            data: Ok(json!({"ok": true})),
        })
        .expect("send");
        f.drain(&mut snap);
        f.error = fail();
        assert_eq!(
            f.take_error().as_deref(),
            Some(boom().as_str()),
            "a second outage is said again"
        );
        // And once again suppressed while it keeps failing.
        f.error = fail();
        assert_eq!(f.take_error(), None);

        // ANOTHER route succeeding says nothing about this one. Without the
        // route on the record, a single `recovered` flag made a permanently
        // broken route re-report on every cycle as long as anything else was
        // fine — the repaint this suppression exists to prevent, reached from
        // the other side.
        f.tx.send(Fetched {
            gen: f.gen,
            route: "/runs".into(),
            data: Ok(json!({"runs": []})),
        })
        .expect("send");
        f.drain(&mut snap);
        f.error = fail();
        assert_eq!(
            f.take_error(),
            None,
            "another route's success must not re-announce this one"
        );
    }

    /// A failed fetch is REPORTED, and the same failure is reported once.
    ///
    /// Regression: `client.fetch_route(..).await.ok()` threw the error away, so
    /// with an expired token every route 401d and the console said nothing —
    /// empty widgets, no banner (the reconnect one needs a previous success),
    /// no status line.
    #[test]
    fn a_failed_fetch_is_reported_once_per_distinct_error() {
        let mut f = Fetcher::new(Client::resolve(Some("http://127.0.0.1:1")));
        let mut snap = Snapshot::default();
        assert_eq!(f.take_error(), None, "nothing has failed yet");

        f.tx.send(Fetched {
            route: "/bots".into(),
            data: Err("/bots: 401 Unauthorized: token expired".into()),
            gen: f.gen,
        })
        .expect("queued");
        assert!(!f.drain(&mut snap), "a failure changes no data");
        assert_eq!(
            f.take_error().as_deref(),
            Some("/bots: 401 Unauthorized: token expired")
        );

        // The same thing failing again does not repaint the status line.
        f.tx.send(Fetched {
            route: "/bots".into(),
            data: Err("/bots: 401 Unauthorized: token expired".into()),
            gen: f.gen,
        })
        .expect("queued");
        f.drain(&mut snap);
        assert_eq!(f.take_error(), None, "same error, said once");

        // A DIFFERENT one is news.
        f.tx.send(Fetched {
            route: "/runs".into(),
            data: Err("/runs: server unreachable".into()),
            gen: f.gen,
        })
        .expect("queued");
        f.drain(&mut snap);
        assert_eq!(f.take_error().as_deref(), Some("/runs: server unreachable"));
    }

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

    /// One walk, both ingresses. A widget reading a data source must not also
    /// be counted as a route to poll, and the visibility rule must be the same
    /// for both — a second traversal would eventually disagree about which
    /// widgets are live.
    #[test]
    fn one_walk_separates_routes_from_sources_and_honours_visibility() {
        use crate::console::tile::WidgetSpec;
        let mut src = WidgetSpec::new("source");
        src.config
            .insert("source".into(), serde_json::json!("books"));
        let mut hidden = WidgetSpec::new("source");
        hidden
            .config
            .insert("source".into(), serde_json::json!("ledger"));

        let mut t = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(
                    SplitLayout::Cols,
                    vec![Tile::leaf("bots"), Tile::leaf_named(None, src)],
                ),
                Tile::leaf_named(None, hidden),
            ],
        );
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 0;
        }
        let needs = visible_needs(&t);
        assert_eq!(needs.routes, vec!["/bots".to_string()]);
        assert_eq!(
            needs.sources.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["books"],
            "the hidden tab's source is not started just by existing"
        );
        // The thin wrapper agrees with the walk it delegates to.
        assert_eq!(visible_routes(&t), needs.routes);

        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1;
        }
        let needs = visible_needs(&t);
        assert!(needs.routes.is_empty());
        assert_eq!(
            needs.sources.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["ledger"]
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
                data: Ok(json!({"bots": []})),
                gen: 0,
            })
            .unwrap();
        let mut snap = Snapshot::default();
        assert!(fetcher.drain(&mut snap), "a result changed the snapshot");
        assert!(snap.get("/bots").is_some());
        assert!(fetcher.in_flight.is_empty(), "in-flight cleared on drain");
        // A failed fetch clears in-flight but does not change the data.
        fetcher.in_flight.insert("/runs".to_string());
        fetcher
            .tx
            .send(Fetched {
                route: "/runs".into(),
                data: Err("boom".into()),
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
                data: Ok(json!({"entities": ["stale"]})),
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
                data: Ok(json!({"bots": ["stale"]})),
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

    /// **The pane's ⟳ interval reaches the driver.**
    ///
    /// The widget stores `refresh` as a spelling (`30s`), the driver sleeps a
    /// `Duration`, and four things sit between them: the need collector here,
    /// `Source::config`, `interval_of` and `interval_secs`. A break anywhere
    /// along that chain leaves a pane whose ⟳ field says one thing and whose
    /// poller does another — visible only by watching a clock, which is why it
    /// is asserted here instead.
    #[test]
    fn the_panes_refresh_interval_reaches_the_drivers_sleep() {
        use crate::console::sources::Source;
        use crate::console::tile::WidgetSpec;

        let mut spec = WidgetSpec::new("data");
        spec.config
            .insert("source".into(), serde_json::json!("books"));
        spec.config.insert("sql".into(), serde_json::json!("SELECT 1"));
        spec.config.insert("refresh".into(), serde_json::json!("30s"));
        let tree = Tile::Leaf {
            id: 1,
            name: None,
            widget: spec,
        };

        let mut routes = BTreeSet::new();
        let mut sources = BTreeSet::new();
        collect(&tree, &mut routes, &mut sources);
        let need = sources
            .iter()
            .find(|n| n.name == "books")
            .expect("the pane asked for its source");
        assert_eq!(need.refresh.as_deref(), Some("30s"), "the SPELLING survives");
        assert_eq!(need.query.as_deref(), Some("SELECT 1"));

        // And the spelling becomes the driver's sleep.
        let src = Source {
            name: "books".into(),
            kind: "http".into(),
            dsn: "http://x".into(),
            ..Default::default()
        };
        let cfg = src.config(need.query.as_deref(), need.refresh.as_deref());
        assert_eq!(
            cfg.every,
            std::time::Duration::from_secs(30),
            "the driver sleeps what the ⟳ field says, not the default"
        );
        assert_eq!(cfg.query, "SELECT 1", "and runs the pane's own query");
    }
}
