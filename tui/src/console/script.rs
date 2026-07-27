//! Scripted console widgets — the console's plugin system.
//!
//! An operator drops a `.rhai` file in `~/.config/quant/console/widgets/`; once
//! **trusted** (`:widgets trust <name>`) it becomes a placeable widget of kind
//! `script:<name>`, on the SAME [`Widget`](super::widget::Widget) interface as
//! the built-ins. The script defines up to four functions:
//!
//! ```rhai
//! fn meta()       { #{ title: "My Widget", min_w: 20, min_h: 3 } }  // optional
//! fn data_needs() { ["/bots", "/account"] }                         // optional
//! fn view(data)   { [ #{ key: "r1", cells: ["a", "b"] } ] }         // required
//! fn on_key(key)  { if key == "r" { "consumed" } else { "ignored" } } // optional
//! ```
//!
//! `view` is pure: it receives a map of `route -> parsed-JSON` for exactly the
//! routes it declared in `data_needs`, and returns rows the renderer paints. A
//! row is `#{ key, cells }`; a cell is either a plain string or
//! `#{ text, align: "left"|"right", tone: "text"|"muted"|"ok"|"warn"|"danger" }`.
//!
//! **Security (plan.md §4).** A widget script (`view`/`meta`/`data_needs`/
//! `on_key`) is pure over the snapshot and may only swallow/ignore a key. A
//! LISTENER script (attached to a grid) can additionally return constrained
//! [`Action`]s: `notify` (a console alert), `write` (an entity create/update),
//! and view-reshaping `filter`/`hide`/`show` (its own grid's query + columns).
//! The write NEVER applies silently: the app raises an operator confirm, and the
//! server validates it under RBAC. The view-reshaping actions are display-only
//! and local (no confirm needed). Nothing a script can emit places an
//! order, arms money, or mints a reserved output type: those paths are
//! compiled-trusted-only and unreachable from here. The Rhai engine is
//! sandboxed (no filesystem/network in Rhai by default; `eval` disabled;
//! operation/stack/size limits) and a script is inert until its exact bytes are
//! trusted, so dropping or editing a file never auto-runs it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rhai::{Array, Dynamic, Engine, Map, Scope, AST};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::trie::Chord;
use super::widget::{Align, Cell, DataKey, KeyOutcome, Row, Snapshot, Widget, WidgetMeta};

/// Cap on Rhai operations per `view` call — bounds a runaway script without
/// starving a legitimate table build.
const MAX_OPS: u64 = 500_000;

/// A tighter cap for listener event hooks. They fire on EVERY key/alert, so a
/// small budget keeps them imperceptible and guarantees the UI thread is never
/// blocked for long. Combined with no filesystem/network access (Rhai default)
/// and `eval` disabled, a listener cannot hang or do blocking I/O — the worst a
/// bad hook can do is hit this cap and return no actions.
const MAX_LISTENER_OPS: u64 = 50_000;

/// The trust ledger: widget name -> SHA-256 (hex) of the exact file bytes the
/// operator trusted. A script loads only when its current bytes hash to the
/// recorded value, so editing a trusted file re-gates it (supply-chain
/// containment, plan.md §4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trust {
    hashes: BTreeMap<String, String>,
}

impl Trust {
    /// Where the ledger lives (`~/.config/quant/console/trusted.json`).
    pub fn path() -> PathBuf {
        crate::client::paths::config_dir()
            .join("console")
            .join("trusted.json")
    }

    /// Load the ledger, or an empty one if it is missing or malformed.
    pub fn load() -> Trust {
        Self::load_from(&Self::path())
    }

    fn load_from(path: &Path) -> Trust {
        let hashes = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
            .unwrap_or_default();
        Trust { hashes }
    }

    /// Persist the ledger (owner-only). Best-effort; a failure is non-fatal.
    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(&self.hashes) {
            let _ = crate::client::paths::write_owner_only(&path, text.as_bytes());
        }
    }

    /// Record the current bytes of `name` as trusted.
    pub fn trust(&mut self, name: &str, bytes: &[u8]) {
        self.hashes.insert(name.to_string(), hash_hex(bytes));
    }

    /// Is `name` trusted at exactly these bytes?
    pub fn is_trusted(&self, name: &str, bytes: &[u8]) -> bool {
        self.hashes.get(name).is_some_and(|h| *h == hash_hex(bytes))
    }
}

fn hash_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

/// A compiled, trusted script and its cached declarations.
struct Compiled {
    ast: AST,
    meta: WidgetMeta,
    needs: Vec<String>,
}

/// The registry of loaded script widgets, sharing one sandboxed engine for
/// `view` and a tighter-budget engine for listener event hooks.
pub struct Registry {
    engine: Arc<Engine>,
    event_engine: Arc<Engine>,
    /// Where the event engine's host functions push. Handed to every
    /// [`Listener`] so a `warn(...)` inside a hook reaches the same place the
    /// hook's return value does.
    event_sink: Collected,
    scripts: BTreeMap<String, Arc<Compiled>>,
    /// Human-readable notes about scripts that did not load (untrusted or a
    /// compile error), surfaced to the operator via `:widgets list`.
    skipped: Vec<String>,
}

impl Registry {
    /// An empty registry (no scripts) — the default before `load`.
    pub fn empty() -> Registry {
        let event_sink = Collected::default();
        Registry {
            engine: Arc::new(sandbox(MAX_OPS, None)),
            event_engine: Arc::new(sandbox(MAX_LISTENER_OPS, Some(event_sink.clone()))),
            event_sink,
            scripts: BTreeMap::new(),
            skipped: Vec::new(),
        }
    }

    /// Load every trusted `*.rhai` in `dir`. Untrusted or uncompilable files are
    /// skipped (recorded in [`Registry::skipped`]), never loaded.
    pub fn load(dir: &Path, trust: &Trust) -> Registry {
        let engine = Arc::new(sandbox(MAX_OPS, None));
        let event_sink = Collected::default();
        let event_engine = Arc::new(sandbox(MAX_LISTENER_OPS, Some(event_sink.clone())));
        let mut scripts = BTreeMap::new();
        let mut skipped = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => {
                // No widgets dir yet — a clean, empty registry.
                return Registry {
                    engine,
                    event_engine,
                    event_sink: event_sink.clone(),
                    scripts,
                    skipped,
                };
            }
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "rhai"))
            .collect();
        files.sort();
        for path in files {
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if !trust.is_trusted(name, &bytes) {
                skipped.push(format!("{name} (untrusted — `:widgets trust {name}`)"));
                continue;
            }
            let src = String::from_utf8_lossy(&bytes);
            match engine.compile(src.as_ref()) {
                Ok(ast) => {
                    let compiled = compile_meta(&engine, ast);
                    scripts.insert(name.to_string(), Arc::new(compiled));
                }
                Err(e) => skipped.push(format!("{name} (compile error: {e})")),
            }
        }
        Registry {
            engine,
            event_engine,
            event_sink: event_sink.clone(),
            scripts,
            skipped,
        }
    }

    /// Names of the loaded (trusted, compiled) script widgets.
    pub fn names(&self) -> Vec<String> {
        self.scripts.keys().cloned().collect()
    }

    /// Notes about scripts that did not load.
    pub fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// Build a widget instance for `script:<name>`, if loaded.
    pub fn build(&self, name: &str) -> Option<Box<dyn Widget>> {
        let compiled = self.scripts.get(name)?.clone();
        Some(Box::new(ScriptWidget {
            engine: self.engine.clone(),
            compiled,
        }))
    }

    /// A [`Listener`] over a trusted script, to attach to a grid widget, if the
    /// script is loaded.
    pub fn listener(&self, name: &str) -> Option<Listener> {
        let compiled = self.scripts.get(name)?.clone();
        Some(Listener {
            // Tighter-budget engine: event hooks fire per key/alert.
            engine: self.event_engine.clone(),
            compiled,
            // The SAME sink the engine's host functions push into. Safe to
            // share across listeners because `call` drains it immediately and
            // the console runs hooks one at a time.
            sink: self.event_sink.clone(),
        })
    }
}

/// A constrained action a listener hook may request. The outward power is
/// limited to a console notification and an entity WRITE — and the write only
/// takes effect after the operator confirms it (never silent) and is validated
/// server-side by RBAC. A script can never place an order, arm money, or mint a
/// reserved output type: those paths are compiled-trusted-only and unreachable.
///
/// The `SetFilters`/`HideColumns`/`ShowColumns` variants reshape the grid's own
/// VIEW (its row query and which columns show) — display-only, local, and
/// non-destructive, exactly what the operator can already do in edit mode, so
/// they apply immediately with no confirm. They touch no data and no money.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Notify {
        severity: String,
        message: String,
    },
    /// Create (`id` None) or update an entity of `type_name` with `props`.
    /// Gated by an operator confirm + server validation.
    Write {
        type_name: String,
        id: Option<String>,
        props: Value,
    },
    /// Replace the grid's row filters (the query) with these compact
    /// `col op value` expressions; empty clears all filters.
    SetFilters(Vec<String>),
    /// Hide these columns from the grid's view.
    HideColumns(Vec<String>),
    /// Show (un-hide) these columns.
    ShowColumns(Vec<String>),
    /// Slide up the key-bindings overlay. Read-only and dismissible, so unlike
    /// `Write` it needs no operator confirm — a script showing the operator
    /// which keys are live cannot change anything.
    ShowKeys,
}

/// A row handed to a listener hook: its stable key plus `(column, cell-text)`
/// pairs. Cheap to build; the listener converts it to a Rhai map internally so
/// callers (the grid) stay Rhai-free.
pub struct RowView<'a> {
    pub key: &'a str,
    pub fields: &'a [(String, String)],
}

impl RowView<'_> {
    fn to_map(&self) -> Map {
        let mut m = Map::new();
        m.insert("key".into(), Dynamic::from(self.key.to_string()));
        for (k, v) in self.fields {
            m.insert(k.as_str().into(), Dynamic::from(v.clone()));
        }
        m
    }
}

/// A trusted, sandboxed script attached to a grid widget as an event listener.
/// Its optional hooks — `on_cursor(row)`, `on_submit(rows)`, `on_config(cfg)`,
/// `on_alert(alert)`, `on_key(key, row)` — run read-only over the event and
/// return [`Action`]s the grid routes. Same engine/limits as widget scripts.
pub struct Listener {
    engine: Arc<Engine>,
    compiled: Arc<Compiled>,
    /// Actions raised by host-function calls during the current hook.
    sink: Collected,
}

impl Listener {
    fn call(&self, hook: &str, args: impl rhai::FuncArgs) -> Vec<Action> {
        // Only call a hook the script actually defines.
        if !self
            .compiled
            .ast
            .iter_functions()
            .any(|f| f.name == hook && f.params.len() == arity(hook))
        {
            return Vec::new();
        }
        let mut scope = Scope::new();
        let result = self
            .engine
            .call_fn::<Dynamic>(&mut scope, &self.compiled.ast, hook, args);
        // Drain whatever the hook raised by CALLING a host function. Drained
        // even on error: a script that warned and then failed still meant the
        // warning, and losing it would hide the reason it failed.
        let mut actions = match self.sink.lock() {
            Ok(mut g) => std::mem::take(&mut *g),
            Err(p) => std::mem::take(&mut *p.into_inner()),
        };
        // A hook error is contained: no returned actions, never a crash — but
        // whatever it raised before failing is already in `actions`.
        if let Ok(out) = result {
            actions.extend(parse_actions(out));
        }
        actions
    }

    pub fn on_cursor(&self, row: RowView) -> Vec<Action> {
        self.call("on_cursor", (row.to_map(),))
    }

    pub fn on_submit(&self, rows: &[RowView]) -> Vec<Action> {
        let arr: Array = rows.iter().map(|r| Dynamic::from_map(r.to_map())).collect();
        self.call("on_submit", (arr,))
    }

    pub fn on_config(&self, config: &Value) -> Vec<Action> {
        self.call("on_config", (json_to_dynamic(config),))
    }

    pub fn on_alert(&self, severity: &str, message: &str, row: RowView) -> Vec<Action> {
        let mut m = Map::new();
        m.insert("severity".into(), Dynamic::from(severity.to_string()));
        m.insert("message".into(), Dynamic::from(message.to_string()));
        m.insert("row".into(), Dynamic::from_map(row.to_map()));
        self.call("on_alert", (m,))
    }

    pub fn on_key(&self, key: &str, row: Option<RowView>) -> Vec<Action> {
        let row_map = row
            .map(|r| Dynamic::from_map(r.to_map()))
            .unwrap_or(Dynamic::UNIT);
        self.call("on_key", (key.to_string(), row_map))
    }
}

/// The declared arity of each listener hook.
fn arity(hook: &str) -> usize {
    match hook {
        "on_key" => 2,
        _ => 1,
    }
}

/// Parse a hook's return into actions: unit → none, a map → one, an array →
/// many. Consumes `out` without cloning it — a listener can return a value
/// nested thousands deep, and Rhai's `Clone` is recursive, so a `.clone()` here
/// would overflow the stack before any depth guard could run.
fn parse_actions(out: Dynamic) -> Vec<Action> {
    if out.is_unit() {
        return Vec::new();
    }
    if out.is::<Array>() {
        // Bounded exactly like the host-call path. It was not, and the two ways
        // of saying the same thing then behaved differently in the way that
        // matters: an array of notifies is one BLOCKING POST each, on the UI
        // thread, inside the run loop's effect drain — a hook returning a
        // computed notice per filtered row froze the console for as long as
        // that took, on every cursor move. `set_max_array_size` allows 50_000.
        return out
            .try_cast::<Array>()
            .map(|arr| {
                let over = arr.len() > MAX_COLLECTED;
                let mut acts: Vec<Action> = arr
                    .into_iter()
                    .take(MAX_COLLECTED.saturating_sub(usize::from(over)))
                    .filter_map(parse_action)
                    .collect();
                if over {
                    acts.push(dropped_notice());
                }
                acts
            })
            .unwrap_or_default();
    }
    parse_action(out).into_iter().collect()
}

fn parse_action(v: Dynamic) -> Option<Action> {
    // Convert the WHOLE return value ONCE, safely: `dynamic_to_json` consumes it
    // with a depth cap and iterative teardown, so NO part of a pathologically
    // deep listener return can overflow the host stack — neither the recursion
    // nor the eventual `Drop`. All logic below then reads the bounded JSON,
    // never a raw Rhai `Dynamic`, so no sibling/leftover key drops recursively.
    let obj = match dynamic_to_json(v) {
        Value::Object(m) => m,
        _ => return None,
    };
    // `#{ notify: #{ severity, message } }`. A present-but-malformed `notify`
    // commits to this branch (returns None) rather than falling through to a
    // sibling `write` — a `notify` key means "this is a notify".
    if obj.contains_key("notify") {
        // `?` here returns None (rejecting the whole action), never falling
        // through to a sibling write — the presence of `notify` is committal.
        let notify = obj.get("notify").and_then(Value::as_object)?;
        let severity = notify
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("low")
            .to_string();
        // `message` must be a scalar; a container is not a message.
        let message = match notify.get("message") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::Bool(b)) => b.to_string(),
            _ => String::new(),
        };
        if message.is_empty() {
            return None;
        }
        return Some(Action::Notify { severity, message });
    }
    // `#{ keys: true }` — slide up the bindings overlay. Committal like
    // `notify`: a `keys` key means "this is a keys action", so a malformed one
    // is rejected rather than falling through to a sibling write.
    if let Some(v) = obj.get("keys") {
        return match v {
            Value::Bool(true) => Some(Action::ShowKeys),
            _ => None,
        };
    }
    // `#{ write: #{ type, id?, props } }` — a gated entity write. Committal
    // like `notify` and `keys`: a `write` key means "this is a write", so a
    // malformed one is REFUSED rather than falling through to a sibling view
    // action. `#{ write: "note", filter: [] }` used to fall past this and be
    // read as "clear every filter" — persisted, wiping the operator's saved
    // filters on the strength of a key that says the opposite.
    if obj.contains_key("write") {
        let write = obj.get("write").and_then(Value::as_object)?;
        // A listener controls `type`/`id`; refuse anything that could escape the
        // `/entity/…` URL prefix (a `..` segment is collapsed by URL
        // normalization and would redirect a confirmed write, e.g. to `/orders`).
        let type_name = write.get("type").and_then(Value::as_str)?.to_string();
        if !safe_entity_ref(&type_name) {
            return None;
        }
        let id = write
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        if id.as_deref().is_some_and(|i| !safe_entity_ref(i)) {
            return None;
        }
        // props is already the depth-capped JSON sub-value (bounded to clone).
        let props = write.get("props").cloned().unwrap_or(Value::Null);
        return Some(Action::Write {
            type_name,
            id,
            props,
        });
    }
    // View-reshaping actions (display-only, no confirm): reshape the grid's own
    // row query and column visibility. `#{ filter: "col op val" | [..] | () }`,
    // `#{ hide: "col" | [..] }`, `#{ show: "col" | [..] }`.
    if let Some(f) = obj.get("filter") {
        return Some(Action::SetFilters(json_strings(f)?));
    }
    if let Some(h) = obj.get("hide") {
        return Some(Action::HideColumns(json_strings(h)?));
    }
    if let Some(s) = obj.get("show") {
        return Some(Action::ShowColumns(json_strings(s)?));
    }
    None
}

/// A JSON value as a list of strings, STRICTLY: a string → one; an array of
/// strings → those; `()`/null → the empty list (the documented "clear"). Any
/// other shape — a number, a bool, a map, or an array with a single non-string
/// element — yields `None`, which refuses the whole action.
///
/// Strictness is the point. Silently dropping a bad element would make
/// `#{ filter: 42 }` and `#{ filter: [1, 2] }` indistinguishable from an
/// explicit clear, so a listener that computed a value wrongly would WIPE (and
/// persist over) the operator's saved filters; and a mixed array would apply
/// half a query with no trace. Both are destructive, so neither is guessed at.
fn json_strings(v: &Value) -> Option<Vec<String>> {
    match v {
        Value::String(s) => Some(vec![s.clone()]),
        // `()` in Rhai converts to null — the explicit "clear" form.
        Value::Null => Some(Vec::new()),
        Value::Array(a) => a
            .iter()
            .map(|e| e.as_str().map(String::from))
            .collect::<Option<Vec<String>>>(),
        _ => None,
    }
}

/// A type/id string that cannot escape the `/entity/…` URL prefix: non-empty,
/// no path separators, no whole-segment `.`/`..` traversal, no control chars.
/// A `..` *inside* a segment (e.g. a SurrealDB range id `time:1..2`) is NOT a
/// dot-segment and stays on the entity API, so it is allowed. The Rhai op-cap
/// bounds *building* a value but not the host-side URL it lands in, so this is
/// the boundary that keeps a script write on the entity API.
fn safe_entity_ref(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.contains(['/', '\\'])
        && !s.chars().any(|c| c.is_control())
}

/// Cap on nesting depth when converting a Rhai value to JSON. The op-cap bounds
/// how much a listener can *build*, but a value nested thousands deep (e.g. a
/// `while` loop wrapping a map in a map) would overflow the UI thread's stack —
/// both this conversion AND Rhai's recursive `Drop` — so at this depth the
/// branch is truncated and its remainder is torn down iteratively.
const MAX_JSON_DEPTH: usize = 64;

/// Convert a Rhai value back to JSON (for a write action's props). Consumes `v`
/// (no clone) and never recurses deeper than [`MAX_JSON_DEPTH`].
fn dynamic_to_json(v: Dynamic) -> Value {
    dynamic_to_json_at(v, 0)
}

fn dynamic_to_json_at(v: Dynamic, depth: usize) -> Value {
    if depth >= MAX_JSON_DEPTH {
        // Pathologically deep — truncate, and dismantle the remainder without
        // recursing (a recursive Drop of the deep subtree would overflow).
        dismantle(v);
        return Value::Null;
    }
    if v.is_unit() {
        Value::Null
    } else if let Ok(b) = v.as_bool() {
        Value::Bool(b)
    } else if let Ok(i) = v.as_int() {
        Value::from(i)
    } else if let Ok(f) = v.as_float() {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    } else if v.is::<Map>() {
        // `is::<T>` first so `cast` never consumes-then-drops a mismatch
        // (dropping a deep array while probing for a map would itself recurse).
        let m = v.cast::<Map>();
        Value::Object(
            m.into_iter()
                .map(|(k, val)| (k.to_string(), dynamic_to_json_at(val, depth + 1)))
                .collect(),
        )
    } else if v.is::<Array>() {
        let a = v.cast::<Array>();
        Value::Array(
            a.into_iter()
                .map(|e| dynamic_to_json_at(e, depth + 1))
                .collect(),
        )
    } else {
        Value::String(dynamic_to_display(&v))
    }
}

/// Consume a Rhai value iteratively, breaking any nested maps/arrays onto an
/// explicit work-list so its (otherwise recursive) `Drop` runs at O(1) stack
/// depth — used to discard subtrees deeper than [`MAX_JSON_DEPTH`] safely.
fn dismantle(v: Dynamic) {
    let mut stack = vec![v];
    while let Some(d) = stack.pop() {
        if d.is::<Map>() {
            stack.extend(d.cast::<Map>().into_values());
        } else if d.is::<Array>() {
            stack.extend(d.cast::<Array>());
        }
        // Scalars (and the now-emptied containers) drop shallowly here.
    }
}

/// Actions a script raised by CALLING a host function, rather than by returning
/// a map. Shared with the engine's registered functions and drained after each
/// hook.
///
/// Two ways to say the same thing, deliberately. A return value is right when a
/// hook produces one outcome; a call is right when it produces several, or none,
/// or one deep inside a branch — `if x { warn("…") }` needs no plumbing to carry
/// the map back out. The collected actions are appended to whatever the hook
/// returns, so neither style is second class.
pub(crate) type Collected = std::sync::Arc<std::sync::Mutex<Vec<Action>>>;

/// How many host-called actions one hook may raise. A script looping `warn()`
/// would otherwise flood the notice log and the server notifier from inside its
/// operation budget. Excess is dropped with a single warning.
const MAX_COLLECTED: usize = 64;

/// Push a collected action, bounded — and say so, once, when the bound bites.
///
/// The warning the doc-comment above promised did not exist: excess actions
/// were dropped in silence, so a hook that raised 500 notices produced 64 and
/// the operator had no way to know the rest existed. The notice takes the last
/// slot rather than an extra one, so the bound stays a bound.
fn collect(sink: &Collected, action: Action) {
    let mut g = match sink.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    match g.len() {
        n if n + 1 < MAX_COLLECTED => g.push(action),
        n if n + 1 == MAX_COLLECTED => g.push(dropped_notice()),
        _ => {}
    }
}

/// The one notice that says the rest were dropped. Shared by both action paths
/// (host calls and a returned array) so they cannot word it differently.
fn dropped_notice() -> Action {
    Action::Notify {
        severity: "mid".into(),
        message: format!("script raised more than {MAX_COLLECTED} actions — the rest were dropped"),
    }
}

/// A sandboxed Rhai engine: no `eval`, bounded operations/stack/data sizes,
/// silent `print`/`debug`. Rhai has no filesystem or network access by default.
///
/// `sink` receives actions raised by the registered host functions below. They
/// are NATIVE for the same reason the bot host's helpers are: a script should
/// declare what it wants, not assemble it. Building a notify map in interpreted
/// Rhai costs operations from the script's own budget and gives every script a
/// different way to spell the same thing.
/// `sink` is `None` for the WIDGET engine, which has nowhere to put an action:
/// its `view` is a pure function of the snapshot and its `on_key` may only
/// consume or ignore. Registering the notify family there anyway gave every
/// widget script a `warn()` that compiled, ran, and pushed into an `Arc` no one
/// held the other end of — silence that reads exactly like success. Absent, the
/// call fails as an unknown function and the widget draws the error row it
/// draws for any other script fault.
fn sandbox(max_ops: u64, sink: Option<Collected>) -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(max_ops);
    engine.set_max_call_levels(32);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_string_size(64 * 1024);
    engine.set_max_array_size(50_000);
    engine.set_max_map_size(50_000);
    engine.disable_symbol("eval");
    // NO filesystem reach. `Engine::new` installs rhai's FileModuleResolver
    // unless the `no_module` feature is on, and it is not — so `import "…"`
    // read and EXECUTED any .rhai file on disk, including ones the trust ledger
    // had explicitly refused to load. That is a straight bypass of the
    // supply-chain containment: only the importing file's bytes are hashed, so
    // editing an imported file changed behaviour with no `:widgets trust`.
    // Both halves are needed — the dummy resolver so no path resolves, and the
    // disabled keyword so the failure is at compile time with a clear message
    // rather than at every call.
    engine.set_module_resolver(rhai::module_resolvers::DummyModuleResolver::new());
    engine.disable_symbol("import");
    engine.on_print(|_| {});
    engine.on_debug(|_, _, _| {});

    // `log(message)` — to the central log file only, never the notice log. A
    // script tracing its own behaviour must not be forced to shout at the
    // operator to do it. Available to EVERY script, sink or not: it needs no
    // destination in the console.
    engine.register_fn("log", move |message: &str| {
        if !message.is_empty() {
            tracing::info!(target: "console::script", "{message}");
        }
    });

    let Some(sink) = sink else {
        return engine;
    };

    // `notify(severity, message)` and the severity shorthands. An empty message
    // is dropped rather than raising a blank notice — the same rule the
    // returned-map form applies, so the two cannot disagree.
    let s = sink.clone();
    engine.register_fn("notify", move |severity: &str, message: &str| {
        if !message.is_empty() {
            collect(
                &s,
                Action::Notify {
                    severity: severity.to_string(),
                    message: message.to_string(),
                },
            );
        }
    });
    for (name, severity) in [
        ("info", "low"),
        ("warn", "mid"),
        ("alert", "high"),
        ("critical", "critical"),
    ] {
        let s = sink.clone();
        engine.register_fn(name, move |message: &str| {
            if !message.is_empty() {
                collect(
                    &s,
                    Action::Notify {
                        severity: severity.to_string(),
                        message: message.to_string(),
                    },
                );
            }
        });
    }

    // `keys()` — slide up the bindings overlay. Read-only, so no confirm.
    let s = sink.clone();
    engine.register_fn("keys", move || collect(&s, Action::ShowKeys));

    engine
}

/// Compute a script's cached `meta`/`data_needs` at load (defaults on error).
fn compile_meta(engine: &Engine, ast: AST) -> Compiled {
    let mut meta = WidgetMeta {
        min_w: 10,
        min_h: 1,
    };
    if fn_arity(&ast, "meta") == Some(0) {
        let mut scope = Scope::new();
        if let Ok(m) = engine.call_fn::<Map>(&mut scope, &ast, "meta", ()) {
            if let Some(w) = m.get("min_w").and_then(|v| v.as_int().ok()) {
                meta.min_w = w.clamp(1, 400) as u16;
            }
            if let Some(h) = m.get("min_h").and_then(|v| v.as_int().ok()) {
                meta.min_h = h.clamp(1, 400) as u16;
            }
        }
    }
    let mut needs = Vec::new();
    if fn_arity(&ast, "data_needs") == Some(0) {
        let mut scope = Scope::new();
        if let Ok(arr) = engine.call_fn::<Array>(&mut scope, &ast, "data_needs", ()) {
            for v in arr {
                if let Ok(s) = v.into_string() {
                    if !s.is_empty() && !needs.contains(&s) {
                        needs.push(s);
                    }
                }
            }
        }
    }
    Compiled { ast, meta, needs }
}

/// The declared arity of a top-level function, if present.
fn fn_arity(ast: &AST, name: &str) -> Option<usize> {
    ast.iter_functions()
        .find(|f| f.name == name)
        .map(|f| f.params.len())
}

/// A widget backed by a compiled, trusted script.
struct ScriptWidget {
    engine: Arc<Engine>,
    compiled: Arc<Compiled>,
}

impl Widget for ScriptWidget {
    fn meta(&self) -> WidgetMeta {
        self.compiled.meta.clone()
    }

    fn data_needs(&self) -> Vec<DataKey> {
        self.compiled
            .needs
            .iter()
            .map(|r| DataKey::Route(r.clone()))
            .collect()
    }

    fn view(&self, snap: &Snapshot) -> Vec<Row> {
        // Hand the script only the routes it declared, as a Rhai map.
        let mut data = Map::new();
        for route in &self.compiled.needs {
            if let Some(v) = snap.get(route) {
                data.insert(route.as_str().into(), json_to_dynamic(v));
            }
        }
        let mut scope = Scope::new();
        match self
            .engine
            .call_fn::<Dynamic>(&mut scope, &self.compiled.ast, "view", (data,))
        {
            Ok(out) => dynamic_to_rows(out),
            Err(e) => vec![error_row(&e.to_string())],
        }
    }

    fn on_key(&mut self, key: Chord, _snap: &Snapshot) -> KeyOutcome {
        if fn_arity(&self.compiled.ast, "on_key") != Some(1) {
            return KeyOutcome::Ignored;
        }
        let mut scope = Scope::new();
        let outcome = self.engine.call_fn::<Dynamic>(
            &mut scope,
            &self.compiled.ast,
            "on_key",
            (key.display(),),
        );
        match outcome {
            Ok(v) if consumed(&v) => KeyOutcome::Consumed,
            // A script may only swallow a key; it can never request an effect.
            _ => KeyOutcome::Ignored,
        }
    }
}

/// Did `on_key` ask to consume the key? (`true`, or the string `"consumed"`.)
fn consumed(v: &Dynamic) -> bool {
    if let Ok(b) = v.as_bool() {
        return b;
    }
    v.clone()
        .into_string()
        .map(|s| s.eq_ignore_ascii_case("consumed"))
        .unwrap_or(false)
}

/// A single danger-toned row reporting a script error.
fn error_row(msg: &str) -> Row {
    Row {
        key: "__err__".into(),
        cells: vec![Cell::text(format!("script error: {msg}")).toned(super::widget::Tone::Danger)],
    }
}

/// Convert a script's returned value into rows. Each element is a row map
/// `#{ key, cells }`; a malformed element is skipped rather than fatal.
fn dynamic_to_rows(out: Dynamic) -> Vec<Row> {
    let Ok(arr) = out.into_array() else {
        return Vec::new();
    };
    let mut rows = Vec::with_capacity(arr.len());
    for (i, item) in arr.into_iter().enumerate() {
        let Ok(map) = item.try_cast::<Map>().ok_or(()) else {
            continue;
        };
        let key = map
            .get("key")
            .and_then(|v| v.clone().into_string().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("row{i}"));
        let cells = map
            .get("cells")
            .and_then(|v| v.clone().try_cast::<Array>())
            .map(|cs| cs.into_iter().map(dynamic_to_cell).collect())
            .unwrap_or_default();
        rows.push(Row { key, cells });
    }
    rows
}

/// A cell is a plain string (left/text) or `#{ text, align, tone }`.
fn dynamic_to_cell(v: Dynamic) -> Cell {
    if let Ok(s) = v.clone().into_string() {
        return Cell::text(s);
    }
    let Ok(map) = v.try_cast::<Map>().ok_or(()) else {
        return Cell::text("—");
    };
    let text = map
        .get("text")
        .map(dynamic_to_display)
        .unwrap_or_else(|| "—".to_string());
    let align = match map.get("align").and_then(|v| v.clone().into_string().ok()) {
        Some(a) if a.eq_ignore_ascii_case("right") => Align::Right,
        _ => Align::Left,
    };
    let cell = Cell {
        text,
        align,
        tone: super::widget::Tone::Text,
    };
    match map.get("tone").and_then(|v| v.clone().into_string().ok()) {
        Some(t) => cell.toned(parse_tone(&t)),
        None => cell,
    }
}

fn parse_tone(s: &str) -> super::widget::Tone {
    use super::widget::Tone;
    match s.to_ascii_lowercase().as_str() {
        "muted" => Tone::Muted,
        "ok" => Tone::Ok,
        "warn" => Tone::Warn,
        "danger" => Tone::Danger,
        _ => Tone::Text,
    }
}

/// Render a scalar Dynamic as display text (for a cell's `text`).
fn dynamic_to_display(v: &Dynamic) -> String {
    if let Ok(s) = v.clone().into_string() {
        s
    } else if v.is_unit() {
        String::new()
    } else {
        v.to_string()
    }
}

/// Convert parsed JSON into a Rhai value for `view`'s data map.
fn json_to_dynamic(v: &Value) -> Dynamic {
    match v {
        Value::Null => Dynamic::UNIT,
        Value::Bool(b) => Dynamic::from_bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Dynamic::from_int(i)
            } else {
                Dynamic::from_float(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => Dynamic::from(s.clone()),
        Value::Array(a) => {
            let arr: Array = a.iter().map(json_to_dynamic).collect();
            Dynamic::from_array(arr)
        }
        Value::Object(o) => {
            let mut map = Map::new();
            for (k, val) in o {
                map.insert(k.as_str().into(), json_to_dynamic(val));
            }
            Dynamic::from_map(map)
        }
    }
}

#[cfg(test)]
mod tests {
    /// The trust ledger must contain the whole supply chain: a trusted script
    /// must not be able to pull in code the ledger never saw.
    #[test]
    fn a_script_cannot_import_another_file() {
        let engine = sandbox(MAX_OPS, None);
        let err = engine
            .compile(r#"import "/etc/passwd" as x; fn view(d) { [] }"#)
            .expect_err("import must not compile");
        assert!(
            !format!("{err}").is_empty(),
            "refused at compile time, not at every call"
        );
        // And even reached dynamically there is no resolver to serve it.
        assert!(engine.compile(r#"fn f() { import "x" as y; }"#).is_err());
    }

    /// A WIDGET script has nowhere to put a notice, so `warn()` must fail
    /// loudly rather than compile, run, and vanish.
    ///
    /// The view engine registered the notify family against a throwaway sink
    /// nobody held the other end of: `warn("stale data")` inside a `view`
    /// produced no notice, no log line and no error — silence indistinguishable
    /// from success, on a call the author had every reason to expect to work.
    /// `log()` still works, because it needs no destination in the console.
    #[test]
    fn a_widget_script_cannot_notify_and_is_told_so() {
        let engine = sandbox(MAX_OPS, None);
        let ast = engine
            .compile(r#"fn view(d) { warn("stale"); [] }"#)
            .expect("it compiles — the failure is at the call");
        let mut scope = Scope::new();
        let err = engine
            .call_fn::<Dynamic>(&mut scope, &ast, "view", (Map::new(),))
            .expect_err("warn is not a function here");
        assert!(
            format!("{err}").contains("warn"),
            "the error names the call: {err}"
        );
        // `log` needs no sink and still works.
        let ast = engine
            .compile(r#"fn view(d) { log("tracing"); [] }"#)
            .expect("compiles");
        let mut scope = Scope::new();
        assert!(engine
            .call_fn::<Dynamic>(&mut scope, &ast, "view", (Map::new(),))
            .is_ok());
    }

    /// The second trigger for the key overlay: a widget script asks for it.
    /// Read-only, so unlike a `write` it needs no operator confirm.
    #[test]
    fn a_listener_can_ask_for_the_key_overlay() {
        let engine = rhai::Engine::new();
        let show = |src: &str| -> Option<super::Action> {
            let v: rhai::Dynamic = engine.eval(src).expect("evaluates");
            super::parse_action(v)
        };
        assert!(matches!(
            show("#{ keys: true }"),
            Some(super::Action::ShowKeys)
        ));
        // Committal: a malformed `keys` is REFUSED rather than falling through
        // to a sibling write, exactly as `notify` behaves.
        assert!(show("#{ keys: 1 }").is_none());
        assert!(show(r#"#{ keys: "yes" }"#).is_none());
        assert!(show("#{ keys: false }").is_none());
    }

    use super::*;
    use crossterm::event::KeyCode;

    fn compile(src: &str) -> ScriptWidget {
        let engine = Arc::new(sandbox(MAX_OPS, None));
        let ast = engine.compile(src).expect("script compiles");
        let compiled = compile_meta(&engine, ast);
        ScriptWidget {
            engine,
            compiled: Arc::new(compiled),
        }
    }

    fn listener(src: &str) -> Listener {
        let sink = Collected::default();
        let engine = Arc::new(sandbox(MAX_LISTENER_OPS, Some(sink.clone())));
        let ast = engine.compile(src).expect("listener compiles");
        let compiled = compile_meta(&engine, ast);
        Listener {
            engine,
            compiled: Arc::new(compiled),
            sink,
        }
    }

    /// Host functions: a script SAYS what it wants instead of assembling a map.
    /// The call form and the return form reach the same place.
    #[test]
    fn a_listener_can_raise_notices_by_calling_host_functions() {
        let l = listener(
            r#"fn on_alert(a) {
                 info("looked");
                 warn("careful");
                 alert("bad");
                 critical("very bad");
                 notify("mid", "explicit");
                 log("to the file only");
                 info("");          // empty is dropped, not a blank notice
               }"#,
        );
        let acts = l.on_alert(
            "high",
            "fired",
            RowView {
                key: "r1",
                fields: &[],
            },
        );
        let notices: Vec<(String, String)> = acts
            .iter()
            .filter_map(|a| match a {
                Action::Notify { severity, message } => Some((severity.clone(), message.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            vec![
                ("low".to_string(), "looked".to_string()),
                ("mid".to_string(), "careful".to_string()),
                ("high".to_string(), "bad".to_string()),
                ("critical".to_string(), "very bad".to_string()),
                ("mid".to_string(), "explicit".to_string()),
            ],
            "in call order; `log` is not a notice and the empty one is dropped"
        );
    }

    /// A script that warns and THEN fails still delivers the warning — losing
    /// it would hide the reason it failed.
    #[test]
    fn actions_raised_before_a_hook_error_still_arrive() {
        let l = listener(
            r#"fn on_alert(a) {
                 warn("about to break");
                 throw "boom";
               }"#,
        );
        let acts = l.on_alert(
            "high",
            "fired",
            RowView {
                key: "r1",
                fields: &[],
            },
        );
        assert!(
            acts.iter().any(
                |a| matches!(a, Action::Notify { message, .. } if message == "about to break")
            ),
            "the warning survives the error: {acts:?}"
        );
    }

    /// The sink is bounded: a script looping `warn()` cannot flood the notice
    /// log from inside its operation budget.
    #[test]
    fn host_raised_actions_are_bounded() {
        let l = listener(
            r#"fn on_alert(a) {
                 let i = 0;
                 while i < 500 { warn("spam"); i += 1; }
               }"#,
        );
        let acts = l.on_alert(
            "high",
            "fired",
            RowView {
                key: "r1",
                fields: &[],
            },
        );
        assert_eq!(acts.len(), MAX_COLLECTED, "capped, not unbounded");
        // And the cap SAYS so. It used to drop in silence, so an operator saw
        // 64 notices with no way to know 436 more had existed.
        assert!(
            acts.iter().any(|a| matches!(
                a, Action::Notify { message, .. } if message.contains("the rest were dropped")
            )),
            "the drop is reported: {acts:?}"
        );
    }

    /// The RETURNED array is bounded exactly like the host-call path.
    ///
    /// It was not, and the difference was the one that hurts: each `notify`
    /// becomes one BLOCKING POST on the UI thread inside the run loop's effect
    /// drain, so a hook returning one notice per row froze the console for as
    /// long as that took — on every cursor move — while the same script written
    /// with `warn()` calls was capped at 64.
    #[test]
    fn a_returned_array_of_actions_is_bounded_too() {
        let l = listener(
            r#"fn on_cursor(row) {
                 let out = [];
                 let i = 0;
                 while i < 500 { out.push(#{ notify: #{ severity: "low", message: "n" } }); i += 1; }
                 out
               }"#,
        );
        let acts = l.on_cursor(RowView {
            key: "r1",
            fields: &[],
        });
        assert_eq!(acts.len(), MAX_COLLECTED, "capped, not 500");
        assert!(
            acts.iter().any(|a| matches!(
                a, Action::Notify { message, .. } if message.contains("the rest were dropped")
            )),
            "and it says so: {acts:?}"
        );
    }

    /// A `write` key that is not a map is REFUSED, not read as its sibling.
    ///
    /// `#{ write: "note", filter: [] }` fell past the write branch into the
    /// view-reshaping ones and was read as "clear every filter" — which
    /// persists, wiping the operator's saved filters on the strength of a key
    /// that said the opposite. `notify` and `keys` were already committal.
    #[test]
    fn a_malformed_write_is_refused_not_read_as_a_sibling_filter() {
        let l = listener(r#"fn on_cursor(row) { #{ write: "note", filter: [] } }"#);
        let acts = l.on_cursor(RowView {
            key: "r1",
            fields: &[],
        });
        assert!(
            acts.is_empty(),
            "nothing at all, not a filter wipe: {acts:?}"
        );
        // A well-formed write still works.
        let l = listener(
            r#"fn on_cursor(row) { #{ write: #{ type: "trader", props: #{ name: "a" } } } }"#,
        );
        let acts = l.on_cursor(RowView {
            key: "r1",
            fields: &[],
        });
        assert!(
            matches!(acts.as_slice(), [Action::Write { .. }]),
            "{acts:?}"
        );
    }

    #[test]
    fn listener_on_alert_returns_a_notify_action() {
        let l = listener(
            r#"fn on_alert(a) {
                if a.severity == "high" {
                    #{ notify: #{ severity: "critical", message: "escalate: " + a.message } }
                }
            }"#,
        );
        let acts = l.on_alert(
            "high",
            "halt",
            RowView {
                key: "r1",
                fields: &[],
            },
        );
        assert_eq!(
            acts,
            vec![Action::Notify {
                severity: "critical".into(),
                message: "escalate: halt".into()
            }]
        );
        // A non-matching severity → no action.
        let none = l.on_alert(
            "low",
            "x",
            RowView {
                key: "r1",
                fields: &[],
            },
        );
        assert!(none.is_empty());
    }

    #[test]
    fn listener_on_key_sees_key_and_row() {
        let l = listener(
            r#"fn on_key(key, row) {
                if key == "d" && row.state == "STOP" {
                    #{ notify: #{ severity: "mid", message: "deleting a stopped bot" } }
                }
            }"#,
        );
        let fields = vec![("state".to_string(), "STOP".to_string())];
        let acts = l.on_key(
            "d",
            Some(RowView {
                key: "b1",
                fields: &fields,
            }),
        );
        assert_eq!(acts.len(), 1);
        assert_eq!(
            acts[0],
            Action::Notify {
                severity: "mid".into(),
                message: "deleting a stopped bot".into()
            }
        );
    }

    #[test]
    fn listener_can_request_a_gated_write() {
        let l = listener(
            r#"fn on_submit(rows) { #{ write: #{ type: "note", props: #{ text: "hi", n: 3 } } } }"#,
        );
        let acts = l.on_submit(&[]);
        assert_eq!(acts.len(), 1);
        match &acts[0] {
            Action::Write {
                type_name,
                id,
                props,
            } => {
                assert_eq!(type_name, "note");
                assert!(id.is_none(), "no id → a create");
                assert_eq!(props["text"], "hi");
                assert_eq!(props["n"], 3);
            }
            other => panic!("expected Write, got {other:?}"),
        }
        // A write with no type is rejected (no action).
        let bad = listener(r#"fn on_submit(rows) { #{ write: #{ props: #{ text: "x" } } } }"#);
        assert!(bad.on_submit(&[]).is_empty());
    }

    #[test]
    fn listener_write_rejects_path_traversal_in_type_or_id() {
        // A `../` in `type`/`id` would be collapsed by URL normalization and
        // redirect a confirmed write off the entity API (e.g. to `/orders`);
        // such a write action must not form at all.
        let esc_type =
            listener(r#"fn on_submit(rows) { #{ write: #{ type: "../../orders", props: #{} } } }"#);
        assert!(
            esc_type.on_submit(&[]).is_empty(),
            "a traversal `type` yields no write action"
        );
        let esc_id = listener(
            r#"fn on_submit(rows) { #{ write: #{ type: "note", id: "../../plugins/x/override", props: #{} } } }"#,
        );
        assert!(
            esc_id.on_submit(&[]).is_empty(),
            "a traversal `id` yields no write action"
        );
        // A slash anywhere in the segment is refused too.
        let slash = listener(r#"fn on_submit(rows) { #{ write: #{ type: "a/b", props: #{} } } }"#);
        assert!(slash.on_submit(&[]).is_empty());
    }

    #[test]
    fn safe_entity_ref_accepts_normal_ids_rejects_escapes() {
        assert!(safe_entity_ref("note"));
        assert!(safe_entity_ref("position:abc123")); // SurrealDB-style id
        assert!(safe_entity_ref("time:1..2")); // range id — `..` inside a segment is fine
        assert!(!safe_entity_ref(""));
        assert!(!safe_entity_ref("."));
        assert!(!safe_entity_ref("..")); // a whole-segment traversal
        assert!(!safe_entity_ref("a/b"));
        assert!(!safe_entity_ref("..\\etc"));
        assert!(!safe_entity_ref("x/../y"));
        assert!(!safe_entity_ref("bad\nline"));
    }

    // Build a Rhai value nested `depth` deep by MOVING at each level (no clone,
    // no recursion) so the test harness itself never overflows.
    fn deep_value(depth: usize) -> Dynamic {
        let mut d = Dynamic::from(1_i64);
        for _ in 0..depth {
            let mut m = Map::new();
            m.insert("n".into(), d);
            d = Dynamic::from(m);
        }
        d
    }

    #[test]
    fn a_malformed_notify_does_not_fall_through_to_a_sibling_write() {
        // A `notify` key that isn't a map means "malformed notify" — the whole
        // return is rejected, not silently reinterpreted as the sibling write.
        let l = listener(
            r#"fn on_submit(rows) { #{ notify: "oops", write: #{ type: "note", props: #{} } } }"#,
        );
        assert!(
            l.on_submit(&[]).is_empty(),
            "a non-map notify rejects the return (no surprise write)"
        );
    }

    #[test]
    fn parse_action_survives_a_deep_value_under_any_key() {
        // A deep value hung off notify.message, off a write sibling, and off a
        // top-level sibling must all be consumed safely (capped + dismantled) —
        // NOT dropped recursively — so none overflows the host stack.
        // notify with a container message → no notify (message must be scalar).
        let mut notify = Map::new();
        notify.insert("severity".into(), Dynamic::from("low"));
        notify.insert("message".into(), deep_value(5000));
        let mut top = Map::new();
        top.insert("notify".into(), Dynamic::from(notify));
        assert!(
            parse_action(Dynamic::from(top)).is_none(),
            "a container message yields no notify (and does not overflow)"
        );

        // write with a deep sibling key + deep props → still a valid write.
        let mut write = Map::new();
        write.insert("type".into(), Dynamic::from("note"));
        write.insert("props".into(), deep_value(5000));
        write.insert("junk".into(), deep_value(5000));
        let mut top = Map::new();
        top.insert("write".into(), Dynamic::from(write));
        top.insert("junk".into(), deep_value(5000)); // deep top-level sibling
        match parse_action(Dynamic::from(top)) {
            Some(Action::Write {
                type_name, props, ..
            }) => {
                assert_eq!(type_name, "note");
                // props was capped, not dropped recursively; it is finite and
                // bounded by the depth cap (exact value offset by its position
                // under the top map — the point is it's finite, not 5000 deep).
                let mut depth = 0;
                let mut cur = &props;
                while let Some(next) = cur.get("n") {
                    depth += 1;
                    cur = next;
                }
                assert!(depth > 0 && depth <= MAX_JSON_DEPTH, "props depth {depth}");
            }
            other => panic!("expected a Write, got {other:?}"),
        }
    }

    #[test]
    fn dynamic_to_json_caps_depth_and_dismantles_the_rest() {
        // A listener can construct a value nested far deeper than the call/expr
        // limits (they cap literal/call depth, not runtime-constructed data).
        // Build one by MOVING at each level (no clone, no recursion) so the test
        // itself never overflows, then convert: the JSON must be capped at the
        // limit and the deep remainder dismantled iteratively — no host-stack
        // overflow in the conversion OR the drop. (Values so deep that Rhai's
        // OWN recursive construction/drop overflows remain a trusted-script
        // concern bounded by the engine's stack — our conversion adds nothing.)
        let mut d = Dynamic::from(1_i64);
        for _ in 0..5000 {
            let mut m = Map::new();
            m.insert("n".into(), d);
            d = Dynamic::from(m);
        }
        let json = dynamic_to_json(d);
        let mut depth = 0;
        let mut cur = &json;
        while let Some(next) = cur.get("n") {
            depth += 1;
            cur = next;
        }
        assert_eq!(
            depth, MAX_JSON_DEPTH,
            "converted depth is capped at the limit"
        );
        assert!(
            cur.is_null(),
            "the truncated tail is Null, not the deep subtree"
        );
    }

    #[test]
    fn dynamic_to_json_round_trips_shallow_values() {
        let l = listener(
            r#"fn on_submit(rows) {
                #{ write: #{ type: "note", props: #{ text: "hi", n: 3, ok: true, xs: [1, 2] } } }
            }"#,
        );
        let acts = l.on_submit(&[]);
        match &acts[0] {
            Action::Write { props, .. } => {
                assert_eq!(props["text"], "hi");
                assert_eq!(props["n"], 3);
                assert_eq!(props["ok"], true);
                assert_eq!(props["xs"], serde_json::json!([1, 2]));
            }
            other => panic!("expected Write, got {other:?}"),
        }
    }

    #[test]
    fn listener_can_reshape_the_grid_view() {
        // filter as a single compact expression, as an array, and cleared via ()
        let l = listener(r#"fn on_key(k, r) { #{ filter: "side eq long" } }"#);
        assert_eq!(
            l.on_key("f", None),
            vec![Action::SetFilters(vec!["side eq long".into()])]
        );
        let l = listener(r#"fn on_key(k, r) { #{ filter: ["a eq 1", "b gt 2"] } }"#);
        assert_eq!(
            l.on_key("f", None),
            vec![Action::SetFilters(vec!["a eq 1".into(), "b gt 2".into()])]
        );
        let l = listener(r#"fn on_key(k, r) { #{ filter: () } }"#);
        assert_eq!(l.on_key("f", None), vec![Action::SetFilters(vec![])]);
        // hide as a string, show as an array
        let l = listener(r#"fn on_key(k, r) { #{ hide: "pnl" } }"#);
        assert_eq!(
            l.on_key("d", None),
            vec![Action::HideColumns(vec!["pnl".into()])]
        );
        let l = listener(r#"fn on_key(k, r) { #{ show: ["pnl", "notes"] } }"#);
        assert_eq!(
            l.on_key("s", None),
            vec![Action::ShowColumns(vec!["pnl".into(), "notes".into()])]
        );
    }

    #[test]
    fn json_strings_is_strict_so_a_bad_value_cannot_look_like_a_clear() {
        // The accepted shapes.
        assert_eq!(
            json_strings(&serde_json::json!("x")),
            Some(vec!["x".to_string()])
        );
        assert_eq!(
            json_strings(&serde_json::json!(["a", "b"])),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        // `()` → null is the ONLY thing that means "clear".
        assert_eq!(json_strings(&Value::Null), Some(Vec::new()));
        assert_eq!(json_strings(&serde_json::json!([])), Some(Vec::new()));
        // Everything else is refused rather than silently emptied/truncated —
        // otherwise a miscomputed value would wipe the operator's filters.
        assert_eq!(json_strings(&serde_json::json!(5)), None);
        assert_eq!(json_strings(&serde_json::json!(true)), None);
        assert_eq!(json_strings(&serde_json::json!({"a": 1})), None);
        assert_eq!(json_strings(&serde_json::json!(["a", 3, "b"])), None);
    }

    #[test]
    fn a_non_string_filter_value_yields_no_action_at_all() {
        // A listener computing `#{ filter: <number> }` (e.g. from a numeric
        // column) must NOT be read as "clear all filters".
        for src in [
            r#"fn on_key(k, r) { #{ filter: 42 } }"#,
            r#"fn on_key(k, r) { #{ filter: [1, 2] } }"#,
            r#"fn on_key(k, r) { #{ filter: #{ a: 1 } } }"#,
            r#"fn on_key(k, r) { #{ filter: ["state eq STOP", 7] } }"#,
            r#"fn on_key(k, r) { #{ hide: 3 } }"#,
        ] {
            let l = listener(src);
            assert!(
                l.on_key("f", None).is_empty(),
                "a malformed view action produces nothing: {src}"
            );
        }
        // ...while the documented clear still works.
        let l = listener(r#"fn on_key(k, r) { #{ filter: () } }"#);
        assert_eq!(l.on_key("f", None), vec![Action::SetFilters(vec![])]);
    }

    #[test]
    fn listener_is_non_blocking_under_a_runaway_hook() {
        // An infinite loop hits the op cap and returns no actions — it does not
        // hang the UI thread.
        let l = listener(r#"fn on_key(key, row) { let x = 0; while true { x += 1; } }"#);
        let acts = l.on_key("j", None);
        assert!(acts.is_empty());
    }

    #[test]
    fn listener_missing_hook_is_a_no_op() {
        let l = listener(r#"fn view(d) { [] }"#);
        assert!(l
            .on_alert(
                "high",
                "x",
                RowView {
                    key: "r",
                    fields: &[]
                }
            )
            .is_empty());
    }

    #[test]
    fn view_builds_rows_from_declared_data() {
        let w = compile(
            r#"
            fn meta() { #{ min_w: 12, min_h: 2 } }
            fn data_needs() { ["/account"] }
            fn view(data) {
                let eq = data["/account"].equity;
                [ #{ key: "eq", cells: ["equity", #{ text: eq, align: "right", tone: "ok" }] } ]
            }
        "#,
        );
        assert_eq!(w.meta().min_w, 12);
        assert_eq!(w.data_needs(), vec![DataKey::Route("/account".into())]);
        let mut snap = Snapshot::default();
        snap.insert("/account", serde_json::json!({ "equity": "1000.00" }));
        let rows = w.view(&snap);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "eq");
        assert_eq!(rows[0].cells[1].text, "1000.00");
        assert_eq!(rows[0].cells[1].align, Align::Right);
        assert_eq!(rows[0].cells[1].tone, super::super::widget::Tone::Ok);
    }

    #[test]
    fn view_error_becomes_a_row_not_a_panic() {
        // Indexing a missing field raises a Rhai error; the widget must survive.
        let w = compile(r#"fn view(data) { data["/nope"].boom }"#);
        let rows = w.view(&Snapshot::default());
        assert_eq!(rows.len(), 1);
        assert!(rows[0].cells[0].text.starts_with("script error"));
    }

    #[test]
    fn on_key_can_only_consume_or_ignore() {
        let mut w =
            compile(r#"fn on_key(key) { if key == "r" { "consumed" } else { "ignored" } }"#);
        let snap = Snapshot::default();
        let r = Chord {
            code: KeyCode::Char('r'),
            ctrl: false,
            alt: false,
        };
        assert_eq!(w.on_key(r, &snap), KeyOutcome::Consumed);
        let x = Chord {
            code: KeyCode::Char('x'),
            ctrl: false,
            alt: false,
        };
        assert_eq!(w.on_key(x, &snap), KeyOutcome::Ignored);
    }

    #[test]
    fn missing_on_key_ignores() {
        let mut w = compile(r#"fn view(data) { [] }"#);
        let c = Chord {
            code: KeyCode::Char('j'),
            ctrl: false,
            alt: false,
        };
        assert_eq!(w.on_key(c, &Snapshot::default()), KeyOutcome::Ignored);
    }

    #[test]
    fn trust_is_bytes_exact() {
        let mut t = Trust::default();
        assert!(!t.is_trusted("w", b"fn view(d){[]}"));
        t.trust("w", b"fn view(d){[]}");
        assert!(t.is_trusted("w", b"fn view(d){[]}"));
        // Editing the file re-gates it.
        assert!(!t.is_trusted("w", b"fn view(d){[1]}"));
    }

    #[test]
    fn operation_limit_stops_a_runaway_script() {
        let w = compile(r#"fn view(data) { let x = 0; while true { x += 1; } [] }"#);
        // The op cap turns the infinite loop into an error row, not a hang.
        let rows = w.view(&Snapshot::default());
        assert_eq!(rows.len(), 1);
        assert!(rows[0].cells[0].text.starts_with("script error"));
    }
}
