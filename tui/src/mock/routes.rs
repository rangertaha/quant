//! The route table — the console's whole contact surface with a server.
//!
//! Every route here exists because `src/console/` calls it. That is the
//! specification: the console's data layer (`console/data.rs`), the routes its
//! widgets declare in `data_needs`, and the three the app always fetches for the
//! safety chrome (`/account`, `/brokers`, `/entity/types`). Nothing else is
//! served, and an unknown path is a 404 rather than a friendly empty object — a
//! mock that answers everything cannot tell you that you typo'd a route.
//!
//! Two things here are NOT the server: `/logs`, which serves the mock's own log
//! ring, and `/mock/*`, a small control surface for driving the console's states
//! from a shell while it runs. Both are namespaced so they can never be mistaken
//! for part of the contract.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::http::{Request, Response};
use super::journal::{Journal, Level};
use super::world::{summarize, Lcg, World};

/// How the mock is configured to misbehave. Both default to off; both exist
/// because the console's error paths — the danger banner, the per-widget stale
/// rendering, the status-line message — are otherwise only reachable by killing
/// a real server at the right moment.
pub struct Faults {
    /// Delay added to every response.
    pub latency: Duration,
    /// Fraction of requests answered 503 instead of served, in `0.0..=1.0`.
    pub error_rate: f64,
    /// Gap between frames on `/events`.
    pub stream_every: Duration,
    /// Every Nth frame of `/events` is MALFORMED, in rotation: truncated JSON,
    /// an empty event name, a `null` payload, and a frame with no `data:` line
    /// — the four the stream parser has to survive (the CLI help lists the same
    /// four; this used to name an unknown event type and a missing field, which
    /// it has never sent). 0 disables it.
    ///
    /// A stream that is always well-formed only ever exercises the happy path,
    /// and the consumer bug worth catching is the one where a single bad frame
    /// takes the reader down with it. Periodic rather than random so it is
    /// reproducible without a seed.
    pub malformed_every: u64,
}

/// Everything a request needs: the world it reads and writes, the log it
/// narrates into, and the policy it is served under.
pub struct Server {
    world: Mutex<World>,
    journal: Journal,
    /// When set, a request must present this bearer token. Unset means no auth,
    /// which is the default: the point of the mock is to remove setup steps.
    token: Option<String>,
    faults: Faults,
    fault_rng: Mutex<Lcg>,
    access_log: bool,
}

impl Server {
    pub fn new(
        world: World,
        journal: Journal,
        token: Option<String>,
        faults: Faults,
        seed: u64,
        access_log: bool,
    ) -> Server {
        Server {
            world: Mutex::new(world),
            journal,
            token,
            faults,
            // Offset from the world's seed so the fault stream is independent of
            // the data stream, while still being fixed by `--seed`.
            fault_rng: Mutex::new(Lcg::new(seed ^ 0x5eed_fa17)),
            access_log,
        }
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Advance the world and log what happened. Called by the ticker thread.
    pub fn tick(&self) {
        let events = self.lock_world().tick();
        for e in events {
            self.journal.log(e.level, e.target, e.message);
        }
    }

    /// A poisoned world lock would mean a panic in a request handler. Taking the
    /// state anyway keeps the mock serving: a dev tool that dies silently mid-
    /// session costs more than a slightly suspect world.
    fn lock_world(&self) -> std::sync::MutexGuard<'_, World> {
        match self.world.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Serve one request: authenticate, inject the configured faults, dispatch,
    /// then log the exchange.
    pub fn handle(self: &Arc<Self>, req: &Request) -> Response {
        let started = Instant::now();
        let resp = self.authorize(req).unwrap_or_else(|| self.inject(req));
        if self.access_log {
            let level = match resp.status {
                200..=299 => Level::Debug,
                400..=499 => Level::Warn,
                _ => Level::Error,
            };
            let detail = detail_of(&resp);
            self.journal.log(
                level,
                "http",
                format!(
                    "{} {} → {} ({:.1}ms){}{}",
                    req.method,
                    req.path,
                    resp.status,
                    started.elapsed().as_secs_f64() * 1000.0,
                    if detail.is_empty() { "" } else { " " },
                    detail,
                ),
            );
        }
        resp
    }

    /// `Some(response)` when the request is rejected. Auth is checked before the
    /// fault injector so a 401 is never masked by an injected 503.
    fn authorize(&self, req: &Request) -> Option<Response> {
        let want = self.token.as_deref()?;
        match req.bearer.as_deref() {
            Some(got) if got == want => None,
            Some(_) => Some(Response::error(401, "mock: bad bearer token")),
            None => Some(Response::error(401, "mock: a bearer token is required")),
        }
    }

    fn inject(self: &Arc<Self>, req: &Request) -> Response {
        if !self.faults.latency.is_zero() {
            std::thread::sleep(self.faults.latency);
        }
        if self.faults.error_rate > 0.0 {
            let roll = match self.fault_rng.lock() {
                Ok(mut r) => r.unit(),
                Err(poisoned) => poisoned.into_inner().unit(),
            };
            if roll < self.faults.error_rate {
                return Response::error(503, "mock: injected failure (--error-rate)");
            }
        }
        self.dispatch(req)
    }

    /// `GET /events` — an SSE stream of the world as it moves.
    ///
    /// ONE RECORD PER FRAME, with a stable shape and a unique `id`.
    ///
    /// It used to rotate three payloads — a bots list, an alerts list, an
    /// account object — on the theory that a consumer could then be written
    /// against either the stream or the polled routes. It cannot: an SSE
    /// consumer fixes its columns from the first frame that carries records and
    /// lays every later frame against them, so two frames in three rendered as
    /// rows with every cell blank. Worse, each frame re-sent the WHOLE
    /// collection onto an append-only stream, so the same five bot names piled
    /// up under the same five row identities until the cursor could not be
    /// moved off the oldest copy.
    ///
    /// A stream is a sequence of events, so that is what this sends. The polled
    /// routes still serve the collections.
    ///
    /// Every `malformed_every`-th frame is deliberately broken and every 13th
    /// carries an `error` event: a stream that is always well-formed only ever
    /// tests the happy path.
    fn events_stream(self: &Arc<Self>) -> Response {
        let me = Arc::clone(self);
        let mut n: u64 = 0;
        Response::sse(Box::new(move || {
            std::thread::sleep(me.faults.stream_every);
            n += 1;
            let bad = me.faults.malformed_every > 0 && n % me.faults.malformed_every == 0;
            if bad {
                // Four ways a frame goes wrong, in rotation: truncated JSON, an
                // unknown event type, a null where an object belongs, and a
                // frame with no `data:` line at all.
                let which = (n / me.faults.malformed_every) % 4;
                me.journal.log(
                    Level::Warn,
                    "events",
                    format!("malformed frame #{n} (kind {which})"),
                );
                return Some(match which {
                    0 => format!("event: bot\ndata: {{\"name\": \"band{n}\", \"state\": \n\n"),
                    1 => format!("event: \ndata: {{\"seq\": {n}}}\n\n"),
                    2 => "event: bot\ndata: null\n\n".to_string(),
                    _ => format!("event: bot\nid: {n}\n\n"),
                });
            }
            if n % 13 == 0 {
                let body = serde_json::json!({
                    "seq": n,
                    "severity": "high",
                    "source": "mock",
                    "message": "simulated stream error",
                });
                me.journal.log(Level::Error, "events", "error frame");
                return Some(format!("event: error\ndata: {body}\n\n"));
            }
            // Ordinary traffic: one event, one row. Same keys every time, and
            // an `id` no other frame carries.
            let w = me.lock_world();
            let (kind, subject, detail, value) = match n % 3 {
                0 => (
                    "account",
                    "equity".to_string(),
                    "mark to market".to_string(),
                    w.account_json()
                        .get("equity")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                ),
                1 => {
                    let bots = w.bots_json();
                    let bots = bots.get("bots").and_then(|v| v.as_array());
                    let b = bots.and_then(|bs| bs.get((n as usize / 3) % bs.len().max(1)));
                    let name = b
                        .and_then(|b| b.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("bot")
                        .to_string();
                    let state = b
                        .and_then(|b| b.get("state"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string();
                    let pos = b
                        .and_then(|b| b.get("position"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    ("bot", name, state, pos)
                }
                _ => {
                    let alerts = w.alerts_json();
                    let alerts = alerts.get("alerts").and_then(|v| v.as_array());
                    let a = alerts.and_then(|as_| as_.get((n as usize / 3) % as_.len().max(1)));
                    let sym = a
                        .and_then(|a| a.get("symbol"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string();
                    let op = a
                        .and_then(|a| a.get("op"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string();
                    let px = a
                        .and_then(|a| a.get("price"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    ("alert", sym, op, px)
                }
            };
            let body = serde_json::json!({
                "id": format!("ev-{n:06}"),
                "seq": n,
                "kind": kind,
                "subject": subject,
                "detail": detail,
                "value": value,
            });
            drop(w);
            Some(format!("event: tick\ndata: {body}\n\n"))
        }))
    }

    fn dispatch(self: &Arc<Self>, req: &Request) -> Response {
        let seg = req.segments();
        match (req.method.as_str(), seg.as_slice()) {
            // --- the money-path monitor -------------------------------------
            ("GET", ["account"]) => Response::ok(&self.lock_world().account_json()),
            ("GET", ["brokers"]) => Response::ok(&self.lock_world().brokers_json()),
            ("GET", ["bots"]) => Response::ok(&self.lock_world().bots_json()),
            ("GET", ["runs"]) => Response::ok(&self.lock_world().runs_json()),
            ("GET", ["alerts"]) => Response::ok(&self.lock_world().alerts_json()),
            // A live event stream, for a consumer that would rather be pushed
            // to than poll. Fake data with real shapes, a few errors, and a
            // periodic malformed frame — see `Faults::malformed_every`.
            ("GET", ["events"]) => self.events_stream(),
            // Prometheus text, not JSON — the console's client special-cases it.
            ("GET", ["metrics"]) => Response::text(200, self.lock_world().metrics_text()),

            // --- plugins ----------------------------------------------------
            ("GET", ["plugins"]) => Response::ok(&self.lock_world().plugins_json()),
            ("GET", ["plugins", name, "override"]) => {
                match self.lock_world().plugin_override_json(name) {
                    Some(v) => Response::ok(&v),
                    None => Response::error(404, format!("no such plugin: {name}")),
                }
            }
            ("PUT", ["plugins", name, "override"]) => {
                result(self.lock_world().put_plugin_override(name, &req.json()))
            }

            // --- entities ---------------------------------------------------
            ("GET", ["entity", "types"]) => Response::ok(&self.lock_world().types_json()),
            ("GET", ["entity", "of", type_name]) => {
                match self.lock_world().entities_of(type_name) {
                    Some(v) => Response::ok(&v),
                    None => Response::error(404, format!("unknown entity type: {type_name}")),
                }
            }
            ("POST", ["entity", "of", type_name]) => {
                result(self.lock_world().create_entity(type_name, &req.json()))
            }
            ("PUT", ["entity", "record", id]) => {
                result(self.lock_world().update_entity(id, &req.json()))
            }
            ("DELETE", ["entity", "record", id]) => result(self.lock_world().delete_entity(id)),
            ("GET", ["entity", "record", id, "related", edge]) => {
                match self.lock_world().related_json(id, edge) {
                    Some(v) => Response::ok(&v),
                    None => Response::error(404, format!("no such record: {id}")),
                }
            }
            ("POST" | "DELETE", ["entity", "relate"]) => {
                let body = req.json();
                let get = |k: &str| {
                    body.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                let (from, edge, to) = (get("from"), get("edge"), get("to"));
                if from.is_empty() || to.is_empty() {
                    return Response::error(400, "from and to are required");
                }
                let add = req.method == "POST";
                result(self.lock_world().relate(&from, &edge, &to, add))
            }

            // --- notifications ----------------------------------------------
            // The console POSTs here when a grid alert rule fires. Logging it is
            // the whole behaviour: on a real server it fans out to the notifier.
            ("POST", ["notify"]) => {
                let body = req.json();
                let field = |k: &str| {
                    body.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                let severity = field("severity");
                self.journal.log(
                    Level::from_severity(&severity),
                    "console.alert",
                    format!(
                        "[{}] {}: {}",
                        if severity.is_empty() {
                            "mid".into()
                        } else {
                            severity
                        },
                        field("source"),
                        field("message"),
                    ),
                );
                Response::ok(&json!({"notified": true}))
            }

            // --- the mock's own surface (never part of the server contract) --
            ("GET", ["logs"]) => Response::ok(&self.journal.entries_json()),
            ("GET", ["health"]) => Response::ok(&json!({"status": "ok", "mock": true})),
            ("POST", ["mock", "kill-switch"]) => {
                let tripped = req
                    .json()
                    .get("tripped")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.lock_world().set_kill_switch(tripped);
                self.journal.log(
                    if tripped { Level::Error } else { Level::Info },
                    "mock.control",
                    if tripped {
                        "kill switch TRIPPED"
                    } else {
                        "kill switch released"
                    },
                );
                Response::ok(&json!({"kill_switch": tripped}))
            }

            // A path the console never calls is a typo, and saying so is more
            // use than an empty body that renders as "no data".
            ("GET" | "POST" | "PUT" | "DELETE", _) => Response::error(
                404,
                format!("mock: no route for {} {}", req.method, req.path),
            ),
            _ => Response::error(405, format!("mock: {} is not supported", req.method)),
        }
    }
}

/// Turn a world write's result into a response, keeping the world's own words
/// for the failure — they are what the console shows in its status line.
fn result(r: Result<Value, (u16, String)>) -> Response {
    match r {
        Ok(v) => Response::ok(&v),
        Err((status, message)) => Response::error(status, message),
    }
}

/// The trailing summary on an access-log line: "5 bots", "23 entities". Turns a
/// wall of identical 200s into something you can read a widget's problem out of.
fn detail_of(resp: &Response) -> String {
    if resp.status < 200 || resp.status > 299 {
        // For a failure, the message is the interesting part.
        return serde_json::from_slice::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(String::from))
            .unwrap_or_default();
    }
    serde_json::from_slice::<Value>(&resp.body)
        .ok()
        .map(|v| summarize(&v))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server as the binary builds it: behind the `Arc` the request path
    /// takes, because a route may outlive its request (an event stream does).
    fn server() -> Arc<Server> {
        Arc::new(Server::new(
            World::new(5, false, false),
            Journal::new(None, true),
            None,
            Faults {
                stream_every: Duration::from_millis(0),
                malformed_every: 17,
                latency: Duration::ZERO,
                error_rate: 0.0,
            },
            5,
            false,
        ))
    }

    /// A request built the way `http::read_request` would have produced it.
    fn req(method: &str, path: &str, body: Value) -> Request {
        Request::for_test(method, path, body)
    }

    fn body(resp: &Response) -> Value {
        serde_json::from_slice(&resp.body).expect("a JSON body")
    }

    /// The routes the console fetches on a tick. If any of these stops
    /// answering, the console shows its "server unreachable" banner and every
    /// widget goes blank — so they are enumerated rather than spot-checked.
    #[test]
    fn every_route_the_console_reads_answers_200() {
        let s = server();
        for path in [
            "/account",
            "/brokers",
            "/bots",
            "/runs",
            "/alerts",
            "/metrics",
            "/plugins",
            "/plugins/coinbase/override",
            "/entity/types",
            "/entity/of/trader",
            "/entity/of/instrument",
            "/entity/record/team:macro/related/employs",
            "/logs",
            "/health",
        ] {
            let resp = s.handle(&req("GET", path, Value::Null));
            assert_eq!(resp.status, 200, "GET {path}");
            assert!(!resp.body.is_empty(), "GET {path} returned an empty body");
        }
    }

    /// `/metrics` is the one route that is not JSON. The console's client
    /// switches on the path suffix and wraps the text as a JSON string; serving
    /// JSON here would make the flow widget parse zeros forever.
    #[test]
    fn metrics_is_served_as_prometheus_text() {
        let s = server();
        let resp = s.handle(&req("GET", "/metrics", Value::Null));
        assert!(
            resp.content_type.starts_with("text/plain"),
            "{}",
            resp.content_type
        );
        let text = String::from_utf8(resp.body).expect("utf-8");
        assert!(text.contains("quant_orders_proposed_total"), "{text}");
    }

    #[test]
    fn the_write_paths_round_trip_through_the_routes() {
        let s = server();
        // Create.
        let created = s.handle(&req(
            "POST",
            "/entity/of/trader",
            json!({"name": "Zed Marsh", "tier": "gold"}),
        ));
        assert_eq!(created.status, 200);
        let id = body(&created)["id"].as_str().expect("id").to_string();

        // Edit.
        let edited = s.handle(&req(
            "PUT",
            &format!("/entity/record/{id}"),
            json!({"name": "Zed Marsh", "tier": "bronze"}),
        ));
        assert_eq!(edited.status, 200);
        assert_eq!(body(&edited)["props"]["tier"], "bronze");

        // Link and unlink.
        let link = json!({"from": id, "edge": "trades", "to": "instrument:btc-usd"});
        assert_eq!(
            s.handle(&req("POST", "/entity/relate", link.clone()))
                .status,
            200
        );
        let related = s.handle(&req(
            "GET",
            &format!("/entity/record/{id}/related/trades"),
            Value::Null,
        ));
        assert_eq!(body(&related)["related"].as_array().unwrap().len(), 1);
        assert_eq!(s.handle(&req("DELETE", "/entity/relate", link)).status, 200);

        // Delete.
        assert_eq!(
            s.handle(&req("DELETE", &format!("/entity/record/{id}"), Value::Null))
                .status,
            200
        );
        // And it is gone from the list the console re-fetches.
        let list = s.handle(&req("GET", "/entity/of/trader", Value::Null));
        assert!(!body(&list)["entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == json!(id)));
    }

    /// The console reads `message` out of a non-2xx body and shows those words.
    #[test]
    fn failures_carry_a_message_the_console_can_display() {
        let s = server();
        for (method, path, body_json, want) in [
            ("GET", "/nope", Value::Null, 404),
            ("GET", "/entity/of/nonesuch", Value::Null, 404),
            ("GET", "/plugins/nonesuch/override", Value::Null, 404),
            (
                "POST",
                "/entity/of/trader",
                json!({"tier": "gold"}),
                400, // required `name` missing
            ),
            (
                "PUT",
                "/entity/record/trader:ghost",
                json!({"name": "x"}),
                404,
            ),
            ("PATCH", "/account", Value::Null, 405),
        ] {
            let resp = s.handle(&req(method, path, body_json));
            assert_eq!(resp.status, want, "{method} {path}");
            let msg = body(&resp);
            let msg = msg["message"].as_str().unwrap_or("");
            assert!(!msg.is_empty(), "{method} {path} had no message");
        }
    }

    #[test]
    fn a_token_is_demanded_only_when_one_is_configured() {
        let authed = Arc::new(Server::new(
            World::new(5, false, false),
            Journal::new(None, true),
            Some("s3cret".into()),
            Faults {
                stream_every: Duration::ZERO,
                malformed_every: 17,
                latency: Duration::ZERO,
                error_rate: 0.0,
            },
            5,
            false,
        ));
        let mut anon = req("GET", "/account", Value::Null);
        assert_eq!(authed.handle(&anon).status, 401);
        anon.set_bearer("wrong");
        assert_eq!(authed.handle(&anon).status, 401);
        anon.set_bearer("s3cret");
        assert_eq!(authed.handle(&anon).status, 200);
        // The default server takes anyone — no token, no setup.
        assert_eq!(
            server().handle(&req("GET", "/account", Value::Null)).status,
            200
        );
    }

    /// Injected failures are what the console's danger banner is for, and they
    /// replay with the seed like everything else.
    #[test]
    fn error_injection_is_proportional_and_deterministic() {
        let make = || {
            Arc::new(Server::new(
                World::new(5, false, false),
                Journal::new(None, true),
                None,
                Faults {
                    stream_every: Duration::ZERO,
                    malformed_every: 17,
                    latency: Duration::ZERO,
                    error_rate: 0.5,
                },
                5,
                false,
            ))
        };
        let statuses = |s: &Arc<Server>| {
            (0..200)
                .map(|_| s.handle(&req("GET", "/account", Value::Null)).status)
                .collect::<Vec<_>>()
        };
        let a = statuses(&make());
        let b = statuses(&make());
        assert_eq!(a, b, "the same seed injects the same failures");
        let failed = a.iter().filter(|s| **s == 503).count();
        assert!(
            (60..140).contains(&failed),
            "roughly half of 200 requests failed, got {failed}"
        );
        // And with the default (0.0) none do.
        assert!(statuses(&server()).iter().all(|s| *s == 200));
    }

    /// `/notify` is the console's only outbound alert path; the mock's answer is
    /// to log it, which is also how a developer confirms a grid rule fired.
    #[test]
    fn notify_is_logged_at_the_severity_it_was_sent_with() {
        let s = server();
        let resp = s.handle(&req(
            "POST",
            "/notify",
            json!({"severity": "critical", "source": "bots", "message": "position over cap"}),
        ));
        assert_eq!(resp.status, 200);
        let logs = s.journal().entries_json();
        let top = &logs["logs"][0];
        assert_eq!(top["level"], "ERROR", "critical maps to ERROR");
        assert_eq!(top["target"], "console.alert");
        assert!(
            top["message"]
                .as_str()
                .unwrap()
                .contains("position over cap"),
            "{top}"
        );
    }

    /// The control surface exists so the console's safety states can be driven
    /// without restarting it.
    #[test]
    fn the_kill_switch_can_be_tripped_and_released_while_running() {
        let s = server();
        assert_eq!(
            body(&s.handle(&req("GET", "/account", Value::Null)))["kill_switch"],
            json!(false)
        );
        s.handle(&req("POST", "/mock/kill-switch", json!({"tripped": true})));
        assert_eq!(
            body(&s.handle(&req("GET", "/account", Value::Null)))["kill_switch"],
            json!(true)
        );
        s.handle(&req("POST", "/mock/kill-switch", json!({"tripped": false})));
        assert_eq!(
            body(&s.handle(&req("GET", "/account", Value::Null)))["kill_switch"],
            json!(false)
        );
    }

    /// The ticker and the request handler share the world through one lock;
    /// serving while it advances is the normal case, not an edge case.
    #[test]
    fn ticking_and_serving_share_the_world_safely() {
        let s = std::sync::Arc::new(server());
        let ticker = {
            let s = std::sync::Arc::clone(&s);
            std::thread::spawn(move || {
                for _ in 0..200 {
                    s.tick();
                }
            })
        };
        for _ in 0..200 {
            assert_eq!(s.handle(&req("GET", "/bots", Value::Null)).status, 200);
        }
        ticker.join().expect("ticker finished");
    }

    /// `/events` streams frames with real shapes, some errors, and a periodic
    /// malformed one. The malformed frames are the POINT: a consumer that dies
    /// on the first bad frame is the bug this exists to find, and a stream that
    /// is always well-formed never asks the question.
    #[test]
    fn the_event_stream_carries_data_errors_and_broken_frames() {
        let s = server();
        let mut resp = s.handle(&req("GET", "/events", Value::Null));
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type, "text/event-stream");
        let mut sse = resp.stream.take().expect("an open stream");

        let frames: Vec<String> = (0..40).filter_map(|_| (sse.next)()).collect();
        assert_eq!(frames.len(), 40, "the stream does not end on its own");

        // Every frame is an SSE frame: an `event:` line, blank-line terminated.
        for f in &frames {
            assert!(f.starts_with("event:"), "{f:?}");
            assert!(f.ends_with("\n\n"), "frame is terminated: {f:?}");
        }

        // Ordinary frames carry parseable JSON in the shapes the widgets read.
        let ticks: Vec<&String> = frames
            .iter()
            .filter(|f| f.starts_with("event: tick"))
            .collect();
        assert!(ticks.len() > 20, "most frames are ordinary traffic");
        for f in &ticks {
            let data = f
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .expect("a data line");
            let v: Value = serde_json::from_str(data).expect("tick frames parse");
            assert!(v.get("seq").is_some() && v.get("kind").is_some(), "{v}");
        }

        // Errors arrive, in the severity vocabulary the console understands.
        let errors: Vec<&String> = frames
            .iter()
            .filter(|f| f.starts_with("event: error"))
            .collect();
        assert!(!errors.is_empty(), "the stream reports failures too");

        // And the malformed ones are there, one every `malformed_every`.
        //
        // "Malformed" is not the same as "bad JSON": the four kinds rotate
        // through a truncated payload, an EMPTY event name, a `null` where an
        // object belongs, and a frame with no data line at all. Two of those are
        // perfectly valid JSON — which is exactly why a consumer that only
        // guards its parser still breaks on them.
        let well_formed = |f: &String| -> bool {
            let named = f
                .lines()
                .find_map(|l| l.strip_prefix("event: "))
                .is_some_and(|e| !e.trim().is_empty());
            let payload = f
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .and_then(|d| serde_json::from_str::<Value>(d).ok());
            named && payload.is_some_and(|v| v.is_object())
        };
        let broken = frames.iter().filter(|f| !well_formed(f)).count();
        assert_eq!(broken, 40 / 17, "one bad frame every 17, and no more");
    }

    /// The cadence and the breakage are both configurable, and OFF is a
    /// supported setting — a consumer being demonstrated should not have to
    /// explain a broken frame.
    #[test]
    fn malformed_frames_can_be_turned_off() {
        let s = Arc::new(Server::new(
            World::new(5, false, false),
            Journal::new(None, true),
            None,
            Faults {
                stream_every: Duration::ZERO,
                malformed_every: 0,
                latency: Duration::ZERO,
                error_rate: 0.0,
            },
            5,
            false,
        ));
        let mut resp = s.handle(&req("GET", "/events", Value::Null));
        let mut sse = resp.stream.take().expect("a stream");
        for _ in 0..40 {
            let f = (sse.next)().expect("a frame");
            assert!(
                f.lines()
                    .find_map(|l| l.strip_prefix("event: "))
                    .is_some_and(|e| !e.trim().is_empty()),
                "every frame is named when breakage is off: {f:?}"
            );
            let data = f.lines().find_map(|l| l.strip_prefix("data: "));
            assert!(
                data.and_then(|d| serde_json::from_str::<Value>(d).ok())
                    .is_some_and(|v| v.is_object()),
                "and carries an object: {f:?}"
            );
        }
    }
}
