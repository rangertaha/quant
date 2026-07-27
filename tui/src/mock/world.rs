//! The fake world the mock serves: an engine's worth of state, without an
//! engine.
//!
//! Three properties matter more than realism.
//!
//! **It moves.** A console rendering a frozen fixture exercises none of the
//! things a console is: refresh, cursor identity across a refetch, alert rules
//! firing on a crossing. Every tick nudges prices, positions, counters and
//! occasionally the run list.
//!
//! **It is seeded.** The same `--seed` replays the same series, so "the row was
//! wrong" is a thing you can reproduce tomorrow instead of a thing you saw once.
//!
//! **Writes stick.** Create, edit, delete, link and unlink mutate this state, so
//! the console's whole CRUD path round-trips against the mock exactly as it does
//! against the server. A mock that accepted writes and discarded them would
//! green-light the half of the code that sends and never the half that reads
//! back.
//!
//! The payload shapes are the contract, and the contract is the server's, not
//! this file's: every JSON key here is one `src/console/widget/builtins.rs`
//! reads. The tests at the bottom pin them, because a mock that drifts from the
//! widgets is worse than no mock — it renders blank and blames the widget.

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use super::journal::Level;

/// A log line the tick produced, for the caller to hand to the journal. Returned
/// rather than logged here so the world stays a pure state machine and the tick
/// is testable without a sink.
pub struct Event {
    pub level: Level,
    pub target: &'static str,
    pub message: String,
}

impl Event {
    fn new(level: Level, target: &'static str, message: impl Into<String>) -> Event {
        Event {
            level,
            target,
            message: message.into(),
        }
    }
}

/// A tiny deterministic PRNG (LCG), vendored for the same reason the mock
/// widget vendors one: a fixed, documented recurrence replays identically
/// forever, where a dependency's stream can change between versions.
///
/// Shared with the fault injector in `routes.rs` so injected failures replay
/// with the seed too — a mock whose data was reproducible but whose 503s were
/// not would only be half a reproduction.
pub struct Lcg(u64);

impl Lcg {
    pub fn new(seed: u64) -> Lcg {
        Lcg(seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1))
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
    /// A fraction in `[0, 1)`, from the HIGH bits — an LCG's low bits have short
    /// periods.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// An integer in `[0, n)`. `n == 0` yields 0 rather than dividing by zero.
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() >> 11) as usize % n
        }
    }
    /// A signed fraction in `(-1, 1)`.
    fn signed(&mut self) -> f64 {
        self.unit() * 2.0 - 1.0
    }
}

struct Bot {
    name: &'static str,
    instrument: &'static str,
    state: &'static str,
    position: f64,
    limit: f64,
    price: f64,
    proposed: u64,
    approved: u64,
    rejected: u64,
    fills: u64,
}

struct Broker {
    name: &'static str,
    connected: bool,
    paper: bool,
    credentials: bool,
}

struct Run {
    id: String,
    kind: &'static str,
    symbol: &'static str,
    total_return: f64,
}

struct PriceAlert {
    id: String,
    symbol: &'static str,
    op: &'static str,
    price: f64,
}

/// A configurable plugin, as the console's plugin form reads it: a descriptor
/// (what fields exist) plus the override (what they are currently set to).
struct Plugin {
    name: &'static str,
    kind: &'static str,
    enabled: bool,
    fields: Vec<FieldSpec>,
    config: Map<String, Value>,
}

struct FieldSpec {
    key: &'static str,
    /// `string` | `enum` | `boolean` | `secret`, the vocabulary
    /// `Form::field_from` understands.
    ty: &'static str,
    required: bool,
    options: &'static [&'static str],
    default: Option<&'static str>,
    /// Set for `secret` fields — the console renders the reference, read-only,
    /// and never the value.
    secret_ref: Option<&'static str>,
}

/// One entity record. `id` is `type:slug`, matching the server's SurrealDB-style
/// record ids, so the console's id handling (including the `:` in a URL path
/// segment) is exercised rather than dodged.
struct Entity {
    id: String,
    type_name: String,
    props: Map<String, Value>,
}

/// Everything the mock serves, and the only mutable state in the process.
pub struct World {
    rng: Lcg,
    tick: u64,
    pub kill_switch: bool,
    equity: f64,
    bots: Vec<Bot>,
    brokers: Vec<Broker>,
    runs: Vec<Run>,
    /// How many runs have ever been created — the source of their ids. The
    /// LIST is capped; the counter is not.
    runs_created: u64,
    price_alerts: Vec<PriceAlert>,
    plugins: Vec<Plugin>,
    entities: Vec<Entity>,
    /// `(from, edge, to)`. A set, so linking twice is idempotent the way the
    /// server's graph edge is.
    relations: BTreeSet<(String, String, String)>,
}

/// The entity schema. Static: the console reads it to build forms, pickers and
/// the relations modal, and every property kind it can render appears at least
/// once here so none of those paths goes untested for lack of a field to
/// exercise it.
///
/// The property KEYS are chosen with one constraint that is not obvious.
/// `widget::entity_label` labels a record with the first non-empty string
/// property it finds, and `props` is a `serde_json::Map` — a `BTreeMap` — so
/// "first" means alphabetically first, not first as written here. A type whose
/// enum key sorted ahead of its name key would label every one of its records
/// with the enum value: an instrument list reading "spot, spot, spot". So each
/// type's human name sorts ahead of its other string properties.
const SCHEMA: &str = r#"{"types":[
  {"name":"team",
   "properties":[
     {"key":"name","label":"Name","type":{"kind":"Text"},"required":true},
     {"key":"region","label":"Region","type":{"kind":"Enum","options":["us","eu","apac"]},"required":false},
     {"key":"active","label":"Active","type":{"kind":"Bool"},"required":false}],
   "relations":[{"edge":"employs","target_type":"trader"}]},
  {"name":"trader",
   "properties":[
     {"key":"name","label":"Name","type":{"kind":"Text"},"required":true},
     {"key":"team","label":"Team","type":{"kind":"Reference","target":"team"},"required":false},
     {"key":"tier","label":"Tier","type":{"kind":"Enum","options":["gold","silver","bronze"]},"required":false},
     {"key":"active","label":"Active","type":{"kind":"Bool"},"required":false}],
   "relations":[{"edge":"trades","target_type":"instrument"}]},
  {"name":"instrument",
   "properties":[
     {"key":"symbol","label":"Symbol","type":{"kind":"Text"},"required":true},
     {"key":"type","label":"Type","type":{"kind":"Enum","options":["spot","perp","prediction"]},"required":false},
     {"key":"venue","label":"Venue","type":{"kind":"Reference","target":"venue"},"required":false},
     {"key":"active","label":"Active","type":{"kind":"Bool"},"required":false}],
   "relations":[{"edge":"listed_on","target_type":"venue"}]},
  {"name":"venue",
   "properties":[
     {"key":"name","label":"Name","type":{"kind":"Text"},"required":true},
     {"key":"region","label":"Region","type":{"kind":"Enum","options":["us","eu","apac"]},"required":false},
     {"key":"live","label":"Live","type":{"kind":"Bool"},"required":false}],
   "relations":[{"edge":"lists","target_type":"instrument"}]}
]}"#;

impl World {
    /// Build the starting state. `live` connects one broker in real-money mode,
    /// which is how the console's red LIVE chrome and danger banner get
    /// exercised without a real venue anywhere near it.
    pub fn new(seed: u64, live: bool, kill_switch: bool) -> World {
        let mut w = World {
            rng: Lcg::new(seed),
            tick: 0,
            runs_created: 0,
            kill_switch,
            equity: 250_000.0,
            bots: vec![
                bot("momo-btc", "BTC-USD", "RUNNING", 0.75, 2.0, 64_120.0),
                bot("meanrev-eth", "ETH-USD", "RUNNING", -4.0, 12.0, 3_180.0),
                bot("band-sol", "SOL-USD", "RUNNING", 120.0, 400.0, 172.4),
                bot("carry-ada", "ADA-USD", "PAUSED", 0.0, 8_000.0, 0.61),
                bot("news-doge", "DOGE-USD", "STOPPED", 0.0, 50_000.0, 0.14),
            ],
            brokers: vec![
                Broker {
                    name: "coinbase",
                    connected: true,
                    paper: !live,
                    credentials: true,
                },
                Broker {
                    name: "kraken",
                    connected: true,
                    paper: true,
                    credentials: true,
                },
                Broker {
                    name: "binance",
                    connected: false,
                    paper: true,
                    credentials: false,
                },
                Broker {
                    name: "polymarket",
                    connected: false,
                    paper: true,
                    credentials: true,
                },
            ],
            runs: Vec::new(),
            price_alerts: vec![
                price_alert("alert-1", "BTC-USD", ">=", 70_000.0),
                price_alert("alert-2", "ETH-USD", "<=", 2_900.0),
                price_alert("alert-3", "SOL-USD", ">=", 200.0),
                price_alert("alert-4", "ADA-USD", "<=", 0.45),
            ],
            plugins: seed_plugins(),
            entities: Vec::new(),
            relations: BTreeSet::new(),
        };
        w.seed_runs();
        w.seed_entities();
        w
    }

    // --- reads ---------------------------------------------------------------

    pub fn account_json(&self) -> Value {
        let exposure: f64 = self.bots.iter().map(|b| b.position.abs() * b.price).sum();
        let allocated: f64 = self.bots.iter().map(|b| b.limit * b.price).sum();
        json!({
            "equity": dec(self.equity, 2),
            "allocated": dec(allocated, 2),
            "exposure": dec(exposure, 2),
            "kill_switch": self.kill_switch,
        })
    }

    pub fn brokers_json(&self) -> Value {
        json!({"brokers": self.brokers.iter().map(|b| json!({
            "name": b.name,
            "connected": b.connected,
            "paper": b.paper,
            "credentialsResolved": b.credentials,
        })).collect::<Vec<_>>()})
    }

    pub fn bots_json(&self) -> Value {
        json!({"bots": self.bots.iter().map(|b| json!({
            "name": b.name,
            "instrument": b.instrument,
            "state": b.state,
            "position": dec(b.position, 4),
        })).collect::<Vec<_>>()})
    }

    pub fn runs_json(&self) -> Value {
        // Newest first, the way the server's run store returns them.
        json!({"runs": self.runs.iter().rev().map(|r| json!({
            "id": r.id,
            "kind": r.kind,
            "symbol": r.symbol,
            "total_return": r.total_return,
        })).collect::<Vec<_>>()})
    }

    pub fn alerts_json(&self) -> Value {
        json!({"alerts": self.price_alerts.iter().map(|a| json!({
            "id": a.id,
            "symbol": a.symbol,
            "op": a.op,
            "price": dec(a.price, 2),
        })).collect::<Vec<_>>()})
    }

    /// Prometheus text exposition. The flow widget sums every `quant_*` line
    /// containing its needle, so the label sets here are what make those totals
    /// non-trivial — a single unlabelled counter would not exercise the sum.
    pub fn metrics_text(&self) -> String {
        let mut out = String::new();
        out.push_str("# HELP quant_orders_proposed_total Orders proposed by a bot.\n");
        out.push_str("# TYPE quant_orders_proposed_total counter\n");
        for b in &self.bots {
            out.push_str(&format!(
                "quant_orders_proposed_total{{bot=\"{}\"}} {}\n",
                b.name, b.proposed
            ));
        }
        out.push_str("# HELP quant_orders_approved_total Orders that passed the gate.\n");
        out.push_str("# TYPE quant_orders_approved_total counter\n");
        for b in &self.bots {
            out.push_str(&format!(
                "quant_orders_approved_total{{bot=\"{}\"}} {}\n",
                b.name, b.approved
            ));
        }
        out.push_str("# HELP quant_orders_rejected_total Orders the gate refused.\n");
        out.push_str("# TYPE quant_orders_rejected_total counter\n");
        for b in &self.bots {
            out.push_str(&format!(
                "quant_orders_rejected_total{{bot=\"{}\"}} {}\n",
                b.name, b.rejected
            ));
        }
        out.push_str("# HELP quant_fills_total Fills received from a venue.\n");
        out.push_str("# TYPE quant_fills_total counter\n");
        for b in &self.bots {
            out.push_str(&format!(
                "quant_fills_total{{bot=\"{}\"}} {}\n",
                b.name, b.fills
            ));
        }
        out
    }

    pub fn plugins_json(&self) -> Value {
        json!({"plugins": self.plugins.iter().map(|p| {
            let fields: Vec<Value> = p.fields.iter().map(|f| {
                let mut spec = json!({
                    "key": f.key,
                    "type": f.ty,
                    "required": f.required,
                });
                if !f.options.is_empty() {
                    spec["options"] = json!(f.options);
                }
                if let Some(d) = f.default {
                    spec["default"] = json!(d);
                }
                if let Some(r) = f.secret_ref {
                    spec["secretRef"] = json!(r);
                }
                spec
            }).collect();
            json!({
                "name": p.name,
                "kind": p.kind,
                "enabled": p.enabled,
                "fields": fields,
            })
        }).collect::<Vec<_>>()})
    }

    pub fn plugin_override_json(&self, name: &str) -> Option<Value> {
        let p = self.plugins.iter().find(|p| p.name == name)?;
        // `secrets` is always empty: the server never sends secret VALUES to a
        // client, and a mock that did would train the console to expect them.
        Some(json!({
            "enabled": p.enabled,
            "config": Value::Object(p.config.clone()),
            "secrets": {},
        }))
    }

    pub fn types_json(&self) -> Value {
        // A parse failure here is a typo in the constant above, and it would
        // otherwise surface as an empty picker with no explanation.
        serde_json::from_str(SCHEMA).expect("the built-in schema is valid JSON")
    }

    /// `{"entities": [...]}` for a known type, or `None` for a type the schema
    /// does not declare — answered as a 404 rather than an empty list, so a
    /// typo'd `table:<type>` says so instead of looking like no records.
    pub fn entities_of(&self, type_name: &str) -> Option<Value> {
        if !self.type_exists(type_name) {
            return None;
        }
        Some(json!({"entities": self
            .entities
            .iter()
            .filter(|e| e.type_name == type_name)
            .map(entity_json)
            .collect::<Vec<_>>()}))
    }

    /// The records linked to `id` on `edge`.
    pub fn related_json(&self, id: &str, edge: &str) -> Option<Value> {
        self.entities.iter().find(|e| e.id == id)?;
        let related: Vec<Value> = self
            .relations
            .iter()
            .filter(|(from, e, _)| from == id && e == edge)
            .filter_map(|(_, _, to)| self.entities.iter().find(|e| &e.id == to))
            .map(entity_json)
            .collect();
        Some(json!({ "related": related }))
    }

    // --- writes --------------------------------------------------------------

    /// Create a record. `Err` carries the status and the words the console will
    /// show in its status line.
    pub fn create_entity(
        &mut self,
        type_name: &str,
        props: &Value,
    ) -> Result<Value, (u16, String)> {
        if !self.type_exists(type_name) {
            return Err((404, format!("unknown entity type: {type_name}")));
        }
        let props = props
            .as_object()
            .cloned()
            .ok_or_else(|| (400, "expected a JSON object of properties".to_string()))?;
        self.check_required(type_name, &props)?;
        let id = self.fresh_id(type_name, &props);
        let e = Entity {
            id,
            type_name: type_name.to_string(),
            props,
        };
        let out = entity_json(&e);
        self.entities.push(e);
        Ok(out)
    }

    /// Update a record's properties. The console's form submits every field, so
    /// this merges rather than replaces — the same result for a form save, and
    /// the safer one for a partial write.
    pub fn update_entity(&mut self, id: &str, props: &Value) -> Result<Value, (u16, String)> {
        let props = props
            .as_object()
            .cloned()
            .ok_or_else(|| (400, "expected a JSON object of properties".to_string()))?;
        let type_name = self
            .entities
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.type_name.clone())
            .ok_or_else(|| (404, format!("no such record: {id}")))?;
        self.check_required(&type_name, &props)?;
        let e = self
            .entities
            .iter_mut()
            .find(|e| e.id == id)
            .expect("just found above");
        for (k, v) in props {
            e.props.insert(k, v);
        }
        Ok(entity_json(e))
    }

    /// Delete a record and every edge touching it — a dangling edge would make
    /// the relations modal render a record that is not there.
    pub fn delete_entity(&mut self, id: &str) -> Result<Value, (u16, String)> {
        let before = self.entities.len();
        self.entities.retain(|e| e.id != id);
        if self.entities.len() == before {
            return Err((404, format!("no such record: {id}")));
        }
        self.relations
            .retain(|(from, _, to)| from != id && to != id);
        Ok(json!({"deleted": id}))
    }

    /// Link (`add`) or unlink two records on an edge.
    pub fn relate(
        &mut self,
        from: &str,
        edge: &str,
        to: &str,
        add: bool,
    ) -> Result<Value, (u16, String)> {
        for id in [from, to] {
            if !self.entities.iter().any(|e| e.id == id) {
                return Err((404, format!("no such record: {id}")));
            }
        }
        if edge.is_empty() {
            return Err((400, "an edge name is required".to_string()));
        }
        let key = (from.to_string(), edge.to_string(), to.to_string());
        if add {
            self.relations.insert(key);
        } else {
            self.relations.remove(&key);
        }
        Ok(json!({"from": from, "edge": edge, "to": to, "linked": add}))
    }

    /// Save a plugin override. Secrets in the body are ignored on purpose: the
    /// server keeps them in its own encrypted store and the console sends `{}`.
    pub fn put_plugin_override(
        &mut self,
        name: &str,
        body: &Value,
    ) -> Result<Value, (u16, String)> {
        let p = self
            .plugins
            .iter_mut()
            .find(|p| p.name == name)
            .ok_or_else(|| (404, format!("no such plugin: {name}")))?;
        if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
            p.enabled = enabled;
        }
        if let Some(cfg) = body.get("config").and_then(Value::as_object) {
            for (k, v) in cfg {
                p.config.insert(k.clone(), v.clone());
            }
        }
        Ok(json!({
            "enabled": p.enabled,
            "config": Value::Object(p.config.clone()),
            "secrets": {},
        }))
    }

    /// Trip or release the kill switch. Not a route the console calls today —
    /// the mock exposes it so the safety chrome can be driven from a `curl`
    /// while the console is running.
    pub fn set_kill_switch(&mut self, tripped: bool) {
        self.kill_switch = tripped;
    }

    // --- the passage of time -------------------------------------------------

    /// Advance the world one tick and report what happened.
    ///
    /// The log lines returned describe the same state changes the routes will
    /// serve on the next fetch, which is the property that makes the log worth
    /// watching: a number that moved in the console has a line here saying why.
    pub fn tick(&mut self) -> Vec<Event> {
        self.tick += 1;
        let mut events = Vec::new();

        // Prices random-walk by a bounded fraction, so a series stays plausible
        // over a long session instead of wandering to zero.
        for b in &mut self.bots {
            let step = self.rng.signed() * 0.002;
            b.price = (b.price * (1.0 + step)).max(0.0001);
        }

        // Roughly every fourth tick one running bot proposes an order.
        if self.tick % 4 == 0 {
            let running: Vec<usize> = self
                .bots
                .iter()
                .enumerate()
                .filter(|(_, b)| b.state == "RUNNING")
                .map(|(i, _)| i)
                .collect();
            if !running.is_empty() {
                let i = running[self.rng.below(running.len())];
                let buy = self.rng.unit() > 0.5;
                let size = round4(self.bots[i].limit * (0.05 + self.rng.unit() * 0.2));
                let kill = self.kill_switch;
                let gate_refuses = self.rng.unit() < 0.08;
                let b = &mut self.bots[i];
                b.proposed += 1;
                let side = if buy { "BUY" } else { "SELL" };
                events.push(Event::new(
                    Level::Info,
                    "engine.bot",
                    format!(
                        "{} proposed {side} {size} {} @ {:.2}",
                        b.name, b.instrument, b.price
                    ),
                ));
                if kill {
                    b.rejected += 1;
                    events.push(Event::new(
                        Level::Error,
                        "engine.gate",
                        format!("{}: refused — kill switch is tripped", b.name),
                    ));
                } else if gate_refuses {
                    b.rejected += 1;
                    events.push(Event::new(
                        Level::Warn,
                        "engine.gate",
                        format!("{}: refused — order rate cap exceeded", b.name),
                    ));
                } else {
                    b.approved += 1;
                    b.fills += 1;
                    b.position += if buy { size } else { -size };
                    // Keep a position inside its limit; a bot that ratchets past
                    // its own cap is not a state the console should ever be
                    // asked to render.
                    b.position = b.position.clamp(-b.limit, b.limit);
                    let filled_at = b.price;
                    events.push(Event::new(
                        Level::Info,
                        "engine.broker",
                        format!(
                            "{}: filled {side} {size} {} @ {:.2} (position {})",
                            b.name,
                            b.instrument,
                            filled_at,
                            round4(b.position)
                        ),
                    ));
                }
            }
        }

        // Equity drifts with the book.
        self.equity += self.rng.signed() * 120.0;

        // A broker flaps now and then, so the reconnect path and the standby
        // rendering are both reachable without unplugging anything.
        if self.tick % 60 == 0 && !self.brokers.is_empty() {
            let i = self.rng.below(self.brokers.len());
            let b = &mut self.brokers[i];
            b.connected = !b.connected;
            events.push(if b.connected {
                Event::new(
                    Level::Info,
                    "engine.broker",
                    format!("{}: websocket reconnected", b.name),
                )
            } else {
                Event::new(
                    Level::Warn,
                    "engine.broker",
                    format!("{}: websocket closed, retrying", b.name),
                )
            });
        }

        // A finished run lands occasionally, so the runs widget is not static.
        if self.tick % 80 == 0 {
            let r = self.new_run();
            events.push(Event::new(
                Level::Info,
                "engine.run",
                format!(
                    "{} finished: {} {:+.2}%",
                    r.id,
                    r.symbol,
                    r.total_return * 100.0
                ),
            ));
            self.runs.push(r);
            // Bounded: a mock left running overnight should not grow a run list
            // no one will scroll to the bottom of.
            if self.runs.len() > 60 {
                self.runs.remove(0);
            }
        }

        events
    }

    // --- helpers -------------------------------------------------------------

    fn type_exists(&self, name: &str) -> bool {
        self.types_json()
            .get("types")
            .and_then(Value::as_array)
            .map(|ts| {
                ts.iter()
                    .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
            })
            .unwrap_or(false)
    }

    /// Reject a create/update missing a property the schema marks required —
    /// the console validates too, but a mock that accepts anything hides the
    /// day the console stops validating.
    fn check_required(
        &self,
        type_name: &str,
        props: &Map<String, Value>,
    ) -> Result<(), (u16, String)> {
        let types = self.types_json();
        let Some(t) = types
            .get("types")
            .and_then(Value::as_array)
            .and_then(|ts| {
                ts.iter()
                    .find(|t| t.get("name").and_then(Value::as_str) == Some(type_name))
            })
            .cloned()
        else {
            return Ok(());
        };
        for p in t
            .get("properties")
            .and_then(Value::as_array)
            .unwrap_or(&Vec::new())
        {
            let required = p.get("required").and_then(Value::as_bool).unwrap_or(false);
            let key = p.get("key").and_then(Value::as_str).unwrap_or("");
            if !required {
                continue;
            }
            let missing = match props.get(key) {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) => s.trim().is_empty(),
                Some(_) => false,
            };
            if missing {
                return Err((400, format!("{key} is required")));
            }
        }
        Ok(())
    }

    /// A `type:slug` id derived from the record's name, made unique. Mirrors the
    /// server's readable record ids, which is what makes an id in the console's
    /// detail pane recognizable.
    ///
    /// The naming properties are tried BY NAME before falling back to whatever
    /// string comes first. `props` is a `BTreeMap`, so the fallback is
    /// alphabetical order, and an instrument whose `type` is `"spot"` would
    /// otherwise be created as `instrument:spot` — with the next one
    /// `instrument:spot-2`, and no id anyone could read.
    fn fresh_id(&self, type_name: &str, props: &Map<String, Value>) -> String {
        let named = ["name", "symbol", "title", "label"]
            .iter()
            .find_map(|k| props.get(*k).and_then(Value::as_str));
        let stem = named
            .or_else(|| props.values().find_map(|v| v.as_str()))
            .map(slug)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "record".to_string());
        let mut id = format!("{type_name}:{stem}");
        let mut n = 2;
        while self.entities.iter().any(|e| e.id == id) {
            id = format!("{type_name}:{stem}-{n}");
            n += 1;
        }
        id
    }

    fn new_run(&mut self) -> Run {
        const KINDS: [&str; 3] = ["backtest", "sweep", "paper"];
        const SYMBOLS: [&str; 6] = [
            "BTC-USD", "ETH-USD", "SOL-USD", "ADA-USD", "DOGE-USD", "LTC-USD",
        ];
        // Monotonic, not `runs.len() + 1`: the list is capped at 60, so once it
        // filled, every run created afterwards was called `run-0061` — dozens
        // of rows sharing one id, which is what the Runs widget keys its cursor
        // and its row-addressed actions on.
        self.runs_created += 1;
        let n = self.runs_created;
        Run {
            id: format!("run-{n:04}"),
            kind: KINDS[self.rng.below(KINDS.len())],
            symbol: SYMBOLS[self.rng.below(SYMBOLS.len())],
            // Centred slightly above zero and rounded, so the runs widget shows
            // a mix of green and red without every row being a lottery ticket.
            total_return: round4(self.rng.signed() * 0.18 + 0.01),
        }
    }

    fn seed_runs(&mut self) {
        for _ in 0..14 {
            let r = self.new_run();
            self.runs.push(r);
        }
    }

    fn seed_entities(&mut self) {
        let teams = [("Macro", "us"), ("Systematic", "eu"), ("Flow", "apac")];
        for (name, region) in teams {
            self.push_entity(
                "team",
                json!({"name": name, "region": region, "active": true}),
            );
        }
        let venues = [
            ("Coinbase", "us", true),
            ("Kraken", "us", true),
            ("Binance", "apac", false),
            ("Polymarket", "us", true),
        ];
        for (name, region, live) in venues {
            self.push_entity(
                "venue",
                json!({"name": name, "region": region, "live": live}),
            );
        }
        let traders = [
            ("Ada Okafor", "gold", "team:macro"),
            ("Bo Lindqvist", "silver", "team:systematic"),
            ("Cai Wen", "gold", "team:systematic"),
            ("Dara Osei", "bronze", "team:flow"),
            ("Eli Navarro", "silver", "team:macro"),
            ("Fen Zhao", "bronze", "team:flow"),
        ];
        for (name, tier, team) in traders {
            self.push_entity(
                "trader",
                json!({"name": name, "tier": tier, "team": team, "active": true}),
            );
        }
        let instruments = [
            ("BTC-USD", "spot", "venue:coinbase"),
            ("ETH-USD", "spot", "venue:coinbase"),
            ("SOL-USD", "spot", "venue:kraken"),
            ("ADA-USD", "spot", "venue:kraken"),
            ("DOGE-USD", "spot", "venue:binance"),
            ("LTC-USD", "spot", "venue:binance"),
            ("BTC-PERP", "perp", "venue:binance"),
            ("ELECTION-2028", "prediction", "venue:polymarket"),
        ];
        for (symbol, ty, venue) in instruments {
            self.push_entity(
                "instrument",
                json!({"symbol": symbol, "type": ty, "venue": venue, "active": true}),
            );
        }

        // Seed edges so the relations modal opens onto something. Ids are the
        // slugs `push_entity` derives, asserted by the tests below.
        let edges = [
            ("team:macro", "employs", "trader:ada-okafor"),
            ("team:macro", "employs", "trader:eli-navarro"),
            ("team:systematic", "employs", "trader:bo-lindqvist"),
            ("team:systematic", "employs", "trader:cai-wen"),
            ("team:flow", "employs", "trader:dara-osei"),
            ("team:flow", "employs", "trader:fen-zhao"),
            ("trader:ada-okafor", "trades", "instrument:btc-usd"),
            ("trader:ada-okafor", "trades", "instrument:eth-usd"),
            ("trader:bo-lindqvist", "trades", "instrument:sol-usd"),
            ("trader:cai-wen", "trades", "instrument:btc-perp"),
            ("trader:dara-osei", "trades", "instrument:election-2028"),
            ("instrument:btc-usd", "listed_on", "venue:coinbase"),
            ("instrument:eth-usd", "listed_on", "venue:coinbase"),
            ("instrument:sol-usd", "listed_on", "venue:kraken"),
            ("instrument:btc-perp", "listed_on", "venue:binance"),
            ("instrument:election-2028", "listed_on", "venue:polymarket"),
            ("venue:coinbase", "lists", "instrument:btc-usd"),
            ("venue:coinbase", "lists", "instrument:eth-usd"),
            ("venue:kraken", "lists", "instrument:sol-usd"),
        ];
        for (from, edge, to) in edges {
            self.relations
                .insert((from.to_string(), edge.to_string(), to.to_string()));
        }
    }

    fn push_entity(&mut self, type_name: &str, props: Value) {
        let props = props.as_object().cloned().unwrap_or_default();
        let id = self.fresh_id(type_name, &props);
        self.entities.push(Entity {
            id,
            type_name: type_name.to_string(),
            props,
        });
    }
}

fn entity_json(e: &Entity) -> Value {
    json!({"id": e.id, "type": e.type_name, "props": Value::Object(e.props.clone())})
}

fn bot(
    name: &'static str,
    instrument: &'static str,
    state: &'static str,
    position: f64,
    limit: f64,
    price: f64,
) -> Bot {
    Bot {
        name,
        instrument,
        state,
        position,
        limit,
        price,
        proposed: 0,
        approved: 0,
        rejected: 0,
        fills: 0,
    }
}

fn price_alert(id: &str, symbol: &'static str, op: &'static str, price: f64) -> PriceAlert {
    PriceAlert {
        id: id.to_string(),
        symbol,
        op,
        price,
    }
}

fn seed_plugins() -> Vec<Plugin> {
    vec![
        Plugin {
            name: "coinbase",
            kind: "DataSource",
            enabled: true,
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    ty: "string",
                    required: true,
                    options: &[],
                    default: Some("https://api.exchange.coinbase.com"),
                    secret_ref: None,
                },
                FieldSpec {
                    key: "tier",
                    ty: "enum",
                    required: false,
                    options: &["public", "pro"],
                    default: Some("public"),
                    secret_ref: None,
                },
                FieldSpec {
                    key: "api_key",
                    ty: "secret",
                    required: false,
                    options: &[],
                    default: None,
                    secret_ref: Some("coinbase.api_key"),
                },
            ],
            config: Map::new(),
        },
        Plugin {
            name: "kraken",
            kind: "DataSource",
            enabled: true,
            fields: vec![FieldSpec {
                key: "base_url",
                ty: "string",
                required: true,
                options: &[],
                default: Some("https://api.kraken.com"),
                secret_ref: None,
            }],
            config: Map::new(),
        },
        Plugin {
            name: "polymarket",
            kind: "DataSource",
            enabled: false,
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    ty: "string",
                    required: true,
                    options: &[],
                    default: Some("https://clob.polymarket.com"),
                    secret_ref: None,
                },
                FieldSpec {
                    key: "private_key",
                    ty: "secret",
                    required: false,
                    options: &[],
                    default: None,
                    secret_ref: Some("polymarket.private_key"),
                },
            ],
            config: Map::new(),
        },
        Plugin {
            name: "news",
            kind: "DataSource",
            enabled: true,
            fields: vec![FieldSpec {
                key: "poll_seconds",
                ty: "string",
                required: false,
                options: &[],
                default: Some("300"),
                secret_ref: None,
            }],
            config: Map::new(),
        },
        Plugin {
            name: "influxdb",
            kind: "Telemetry",
            enabled: false,
            fields: vec![
                FieldSpec {
                    key: "url",
                    ty: "string",
                    required: true,
                    options: &[],
                    default: Some("http://127.0.0.1:8086"),
                    secret_ref: None,
                },
                FieldSpec {
                    key: "bucket",
                    ty: "string",
                    required: true,
                    options: &[],
                    default: Some("quant"),
                    secret_ref: None,
                },
                FieldSpec {
                    key: "token",
                    ty: "secret",
                    required: true,
                    options: &[],
                    default: None,
                    secret_ref: Some("influxdb.token"),
                },
            ],
            config: Map::new(),
        },
        Plugin {
            name: "webhook",
            kind: "Notifier",
            enabled: true,
            fields: vec![
                FieldSpec {
                    key: "url",
                    ty: "string",
                    required: true,
                    options: &[],
                    default: None,
                    secret_ref: None,
                },
                FieldSpec {
                    key: "min_severity",
                    ty: "enum",
                    required: false,
                    options: &["low", "mid", "high", "critical"],
                    default: Some("high"),
                    secret_ref: None,
                },
                FieldSpec {
                    key: "verbose",
                    ty: "boolean",
                    required: false,
                    options: &[],
                    default: None,
                    secret_ref: None,
                },
            ],
            config: Map::new(),
        },
    ]
}

/// A lowercase, hyphenated slug for an id. Runs of non-alphanumerics collapse to
/// one hyphen so `"Ada Okafor"` is `ada-okafor` and not `ada--okafor`.
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// Money and quantity, as a **string** — because that is what the server sends.
///
/// Every such field is a `rust_decimal::Decimal` there, and `Decimal`'s serde
/// impl writes a string (only the `serde-float` feature makes it a number). The
/// distinction is not cosmetic: the bots widget reads `position` with `sstr`,
/// which returns `—` for anything that is not a JSON string, so a number here
/// renders an em-dash in every row. It did, until running the console against
/// this mock showed an empty POSITION column.
fn dec(x: f64, places: usize) -> Value {
    Value::String(format!("{x:.places$}"))
}

fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

/// "12 bots", "23 entities" — the trailing note on an access-log line. One
/// place rather than a counter in every route arm, and empty for a payload that
/// is not a collection (there is nothing useful to say about `/account`).
pub fn summarize(body: &Value) -> String {
    for key in [
        "bots", "runs", "brokers", "alerts", "plugins", "entities", "related", "types", "logs",
    ] {
        if let Some(n) = body.get(key).and_then(Value::as_array).map(|a| a.len()) {
            return format!("{n} {key}");
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn world() -> World {
        World::new(7, false, false)
    }

    /// The payload contract. Every key asserted here is one
    /// `src/console/widget/builtins.rs` reads out of the snapshot; the two
    /// cannot be checked by the compiler (separate binaries), so they are
    /// checked here. A rename on either side fails this test, which is the
    /// point — the alternative is a widget that silently renders nothing.
    #[test]
    fn payloads_carry_exactly_the_keys_the_widgets_read() {
        let w = world();

        // The TYPE is as much of the contract as the key. `sstr` returns `—` for
        // a non-string and `as_f64` returns 0 for a non-number, so a field of
        // the wrong type renders as missing data rather than failing loudly.
        let str_field = |v: &Value, k: &str, what: &str| {
            assert!(
                v.get(k).and_then(Value::as_str).is_some(),
                "{what}.{k} must be a JSON string ({}), because the widget reads \
                 it with `sstr`",
                v.get(k).map(|x| x.to_string()).unwrap_or("absent".into()),
            );
        };
        let bool_field = |v: &Value, k: &str, what: &str| {
            assert!(
                v.get(k).and_then(Value::as_bool).is_some(),
                "{what}.{k} bool"
            );
        };

        let account = w.account_json();
        // Money is `Decimal` on the server, and `Decimal` serializes as a string.
        for k in ["equity", "allocated", "exposure"] {
            str_field(&account, k, "account");
        }
        bool_field(&account, "kill_switch", "account");

        let brokers = w.brokers_json();
        let b = &brokers["brokers"][0];
        str_field(b, "name", "broker");
        for k in ["connected", "paper", "credentialsResolved"] {
            bool_field(b, k, "broker");
        }

        let bots = w.bots_json();
        let bot = &bots["bots"][0];
        // `position` included: it is a quantity, so a string, and sending a
        // number here empties the POSITION column of every row.
        for k in ["name", "instrument", "state", "position"] {
            str_field(bot, k, "bot");
        }

        let runs = w.runs_json();
        let r = &runs["runs"][0];
        for k in ["id", "kind", "symbol"] {
            str_field(r, k, "run");
        }
        assert!(
            r["total_return"].is_f64(),
            "run.total_return is read with `as_f64`, not `sstr`"
        );

        let alerts = w.alerts_json();
        let a = &alerts["alerts"][0];
        for k in ["id", "symbol", "op"] {
            str_field(a, k, "alert");
        }
        // `price` goes through `snum`, which takes a string or a number; it is a
        // string here for the same reason the account fields are.
        assert!(a.get("price").is_some(), "alert.price");

        let plugins = w.plugins_json();
        let p = &plugins["plugins"][0];
        for k in ["name", "kind"] {
            str_field(p, k, "plugin");
        }
        bool_field(p, "enabled", "plugin");
        assert!(p["fields"].is_array(), "plugin.fields");

        let entities = w.entities_of("trader").expect("trader is a known type");
        let e = &entities["entities"][0];
        str_field(e, "id", "entity");
        assert!(e["props"].is_object(), "entity.props");
    }

    /// The schema drives the create/edit form, the reference picker and the
    /// relations modal. Each of those reads a different corner of it.
    #[test]
    fn the_schema_exercises_every_form_input_the_console_can_render() {
        let w = world();
        let types = w.types_json();
        let ts = types["types"].as_array().expect("types array");
        let kinds: BTreeSet<String> = ts
            .iter()
            .flat_map(|t| t["properties"].as_array().cloned().unwrap_or_default())
            .filter_map(|p| p["type"]["kind"].as_str().map(|s| s.to_string()))
            .collect();
        for want in ["Text", "Bool", "Enum", "Reference"] {
            assert!(kinds.contains(want), "no {want} property in the schema");
        }
        // A reference names a real target type, or the picker offers nothing.
        for t in ts {
            for p in t["properties"].as_array().unwrap_or(&Vec::new()) {
                if p["type"]["kind"] == "Reference" {
                    let target = p["type"]["target"].as_str().unwrap_or("");
                    assert!(w.type_exists(target), "reference target {target}");
                }
            }
            // Every relation edge points at a declared type, so the relations
            // modal can pre-fetch the link picker's records.
            for r in t["relations"].as_array().unwrap_or(&Vec::new()) {
                let target = r["target_type"].as_str().unwrap_or("");
                assert!(w.type_exists(target), "relation target {target}");
                assert!(!r["edge"].as_str().unwrap_or("").is_empty());
            }
        }
    }

    /// The flow widget sums `quant_*` lines by needle. If a counter is renamed
    /// or the exposition loses its trailing value, every total silently reads 0.
    #[test]
    fn metrics_parse_the_way_the_flow_widget_parses_them() {
        let mut w = world();
        for _ in 0..200 {
            w.tick();
        }
        let text = w.metrics_text();
        let total = |needle: &str| -> u64 {
            text.lines()
                .filter(|l| l.starts_with("quant_") && l.contains(needle))
                .filter_map(|l| l.rsplit_once(' ').and_then(|(_, v)| v.parse::<f64>().ok()))
                .map(|f| f as u64)
                .sum()
        };
        let proposed = total("proposed");
        assert!(proposed > 0, "200 ticks propose orders");
        assert_eq!(
            proposed,
            total("approved") + total("rejected"),
            "every proposal is either approved or rejected"
        );
        // HELP/TYPE lines must not be counted as samples.
        assert!(text.contains("# TYPE quant_fills_total counter"));
        assert!(total("fills") <= total("approved"));
    }

    /// The seed is the whole reason to prefer this over a live server for
    /// reproducing a bug.
    #[test]
    fn the_same_seed_replays_the_same_world() {
        let run = |seed: u64| {
            let mut w = World::new(seed, false, false);
            let mut log = Vec::new();
            for _ in 0..50 {
                for e in w.tick() {
                    log.push(e.message);
                }
            }
            (log, w.bots_json(), w.account_json())
        };
        let a = run(11);
        let b = run(11);
        assert_eq!(a.0, b.0, "the same events, in the same order");
        assert_eq!(a.1, b.1);
        assert_eq!(a.2, b.2);
        let c = run(12);
        assert_ne!(a.0, c.0, "a different seed is a different series");
    }

    #[test]
    fn the_world_moves_but_stays_inside_its_limits() {
        let mut w = world();
        let before = w.bots_json();
        for _ in 0..400 {
            w.tick();
        }
        assert_ne!(before, w.bots_json(), "something changed");
        for b in &w.bots {
            assert!(b.price > 0.0, "{} price stayed positive", b.name);
            assert!(
                b.position.abs() <= b.limit + f64::EPSILON,
                "{} held {} against a limit of {}",
                b.name,
                b.position,
                b.limit
            );
        }
        assert!(w.runs.len() <= 60, "the run list is bounded");
    }

    /// With the switch tripped, nothing gets approved — the state the console's
    /// danger banner exists to make visible.
    #[test]
    fn a_tripped_kill_switch_rejects_every_proposal() {
        let mut w = World::new(3, false, true);
        for _ in 0..200 {
            w.tick();
        }
        assert!(w.account_json()["kill_switch"] == json!(true));
        for b in &w.bots {
            assert_eq!(b.approved, 0, "{} was approved under a kill switch", b.name);
            assert_eq!(b.fills, 0);
        }
    }

    #[test]
    fn crud_round_trips_the_way_the_console_drives_it() {
        let mut w = world();
        // Create.
        let created = w
            .create_entity("trader", &json!({"name": "Zed Marsh", "tier": "gold"}))
            .expect("create");
        let id = created["id"].as_str().expect("an id").to_string();
        assert_eq!(id, "trader:zed-marsh", "a readable id, as the server makes");
        assert!(w.entities_of("trader").unwrap()["entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == json!(id)));

        // Edit.
        w.update_entity(&id, &json!({"name": "Zed Marsh", "tier": "silver"}))
            .expect("update");
        let after = w.entities_of("trader").unwrap();
        let e = after["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == json!(id))
            .expect("still there");
        assert_eq!(e["props"]["tier"], "silver");

        // Link, read back, unlink.
        w.relate(&id, "trades", "instrument:btc-usd", true)
            .expect("link");
        let related = w.related_json(&id, "trades").expect("related");
        assert_eq!(related["related"].as_array().unwrap().len(), 1);
        w.relate(&id, "trades", "instrument:btc-usd", false)
            .expect("unlink");
        assert!(w.related_json(&id, "trades").unwrap()["related"]
            .as_array()
            .unwrap()
            .is_empty());

        // Delete.
        w.delete_entity(&id).expect("delete");
        assert!(!w
            .entities_of("trader")
            .unwrap()
            .get("entities")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == json!(id)));
    }

    /// Deleting a record must take its edges with it, or the relations modal
    /// renders a link to a record that is gone.
    #[test]
    fn deleting_a_record_drops_the_edges_that_pointed_at_it() {
        let mut w = world();
        assert_eq!(
            w.related_json("team:macro", "employs").unwrap()["related"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        w.delete_entity("trader:ada-okafor").expect("delete");
        assert_eq!(
            w.related_json("team:macro", "employs").unwrap()["related"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "the edge went with the record"
        );
    }

    #[test]
    fn bad_writes_are_refused_with_words_the_console_can_show() {
        let mut w = world();
        let (status, msg) = w
            .create_entity("nonesuch", &json!({"name": "x"}))
            .expect_err("unknown type");
        assert_eq!(status, 404);
        assert!(msg.contains("nonesuch"), "{msg}");

        let (status, msg) = w
            .create_entity("trader", &json!({"tier": "gold"}))
            .expect_err("missing required name");
        assert_eq!(status, 400);
        assert!(msg.contains("name"), "{msg}");

        let (status, _) = w
            .update_entity("trader:ghost", &json!({"name": "x"}))
            .expect_err("no such record");
        assert_eq!(status, 404);

        let (status, _) = w
            .relate("trader:ghost", "trades", "instrument:btc-usd", true)
            .expect_err("no such record");
        assert_eq!(status, 404);

        assert!(
            w.entities_of("nonesuch").is_none(),
            "404, not an empty list"
        );
    }

    /// The plugin form reads the descriptor and writes the override; a secret is
    /// shown by reference and never round-tripped.
    #[test]
    fn plugin_overrides_save_and_read_back_without_secrets() {
        let mut w = world();
        let desc = w.plugins_json();
        let coinbase = desc["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "coinbase")
            .expect("coinbase");
        let secret = coinbase["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["type"] == "secret")
            .expect("a secret field, so the read-only rendering is exercised");
        assert!(secret.get("secretRef").is_some());
        assert!(secret.get("value").is_none(), "never the value");

        w.put_plugin_override(
            "coinbase",
            &json!({"enabled": false, "config": {"tier": "pro"}, "secrets": {"api_key": "leak"}}),
        )
        .expect("save");
        let over = w.plugin_override_json("coinbase").expect("override");
        assert_eq!(over["enabled"], json!(false));
        assert_eq!(over["config"]["tier"], "pro");
        assert_eq!(over["secrets"], json!({}), "secrets are never served back");

        assert!(w.plugin_override_json("nonesuch").is_none());
        assert_eq!(
            w.put_plugin_override("nonesuch", &json!({})).unwrap_err().0,
            404
        );
    }

    #[test]
    fn slugs_are_readable_and_ids_never_collide() {
        assert_eq!(slug("Ada Okafor"), "ada-okafor");
        assert_eq!(slug("BTC-USD"), "btc-usd");
        assert_eq!(slug("  ---  "), "");
        assert_eq!(slug("Élan"), "lan", "non-ascii drops rather than mangling");

        let mut w = world();
        let a = w.create_entity("team", &json!({"name": "Macro"})).unwrap();
        let b = w.create_entity("team", &json!({"name": "Macro"})).unwrap();
        assert_eq!(a["id"], "team:macro-2", "the seeded team:macro is taken");
        assert_eq!(b["id"], "team:macro-3");
    }

    /// Ids come from the record's NAME, not from whichever string property
    /// happens to sort first. `props` is a `BTreeMap`, so before this was tried
    /// by name an instrument `{symbol: "BTC-USD", type: "spot"}` was created as
    /// `instrument:spot`, and the next one as `instrument:spot-2`.
    #[test]
    fn ids_come_from_the_name_not_from_alphabetical_luck() {
        let mut w = world();
        let e = w
            .create_entity(
                "instrument",
                &json!({"symbol": "XRP-USD", "type": "spot", "venue": "venue:kraken"}),
            )
            .expect("create");
        assert_eq!(e["id"], "instrument:xrp-usd");
        // And the seeded records are addressable by the ids the edges use.
        for id in [
            "instrument:btc-usd",
            "trader:ada-okafor",
            "team:macro",
            "venue:coinbase",
        ] {
            assert!(
                w.entities.iter().any(|e| e.id == id),
                "seeded edges reference {id}"
            );
        }
    }

    /// The console labels a record with the first NON-EMPTY STRING property in
    /// `BTreeMap` order (`widget::entity_label`). A type whose enum key sorted
    /// ahead of its name key would render a list of enum values — "spot, spot,
    /// spot" — instead of symbols. Checked here because the widget lives in
    /// another binary and cannot import this one.
    #[test]
    fn every_type_labels_its_records_with_a_name_rather_than_an_enum() {
        let w = world();
        let expected: BTreeMap<&str, &str> = BTreeMap::from([
            ("team", "name"),
            ("trader", "name"),
            ("instrument", "symbol"),
            ("venue", "name"),
        ]);
        for e in &w.entities {
            let label_key = e
                .props
                .iter()
                .find(|(_, v)| v.as_str().is_some_and(|s| !s.is_empty()))
                .map(|(k, _)| k.as_str())
                .expect("every seeded record has a string property");
            assert_eq!(
                Some(&label_key),
                expected.get(e.type_name.as_str()),
                "{} would be labelled by its `{label_key}` property",
                e.id,
            );
        }
    }

    /// Run ids stay unique after the list hits its cap.
    ///
    /// Regression: the id came from `runs.len() + 1`, and the list is capped at
    /// 60 — so every run created after that was `run-0061`. The Runs widget
    /// keys its cursor and its row-addressed actions on that id, so dozens of
    /// rows became indistinguishable.
    #[test]
    fn run_ids_stay_unique_past_the_list_cap() {
        let mut w = World::new(7, false, false);
        for _ in 0..120 {
            let r = w.new_run();
            w.runs.push(r);
            if w.runs.len() > 60 {
                w.runs.remove(0);
            }
        }
        let ids: std::collections::BTreeSet<&str> =
            w.runs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids.len(), w.runs.len(), "every run has its own id");
    }
}
