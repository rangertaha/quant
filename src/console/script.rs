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
//! **Security (plan.md §4).** Scripts are read-only in this version: `view`/
//! `meta`/`data_needs` are pure over the snapshot and `on_key` may only swallow
//! or ignore a key — a script cannot emit a [`Request`](super::widget::Request),
//! so it can never write an entity, arm money, or mint a reserved output type
//! (those paths are compiled-trusted-only and unreachable from here). The Rhai
//! engine is sandboxed (no filesystem/network in Rhai by default; `eval`
//! disabled; operation/stack/size limits) and a script is inert until its exact
//! bytes are trusted, so dropping or editing a file never auto-runs it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rhai::{Array, Dynamic, Engine, Map, Scope, AST};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::trie::Chord;
use super::widget::{Align, Cell, DataKey, KeyOutcome, Row, Snapshot, Widget, WidgetMeta};

/// Cap on Rhai operations per function call — bounds a runaway script without
/// starving a legitimate table build.
const MAX_OPS: u64 = 500_000;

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
        quant::paths::config_dir()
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
            let _ = quant::paths::write_owner_only(&path, text.as_bytes());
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

/// The registry of loaded script widgets, sharing one sandboxed engine.
pub struct Registry {
    engine: Arc<Engine>,
    scripts: BTreeMap<String, Arc<Compiled>>,
    /// Human-readable notes about scripts that did not load (untrusted or a
    /// compile error), surfaced to the operator via `:widgets list`.
    skipped: Vec<String>,
}

impl Registry {
    /// An empty registry (no scripts) — the default before `load`.
    pub fn empty() -> Registry {
        Registry {
            engine: Arc::new(sandbox()),
            scripts: BTreeMap::new(),
            skipped: Vec::new(),
        }
    }

    /// Load every trusted `*.rhai` in `dir`. Untrusted or uncompilable files are
    /// skipped (recorded in [`Registry::skipped`]), never loaded.
    pub fn load(dir: &Path, trust: &Trust) -> Registry {
        let engine = Arc::new(sandbox());
        let mut scripts = BTreeMap::new();
        let mut skipped = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => {
                // No widgets dir yet — a clean, empty registry.
                return Registry {
                    engine,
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
}

/// A sandboxed Rhai engine: no `eval`, bounded operations/stack/data sizes,
/// silent `print`/`debug`. Rhai has no filesystem or network access by default.
fn sandbox() -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(MAX_OPS);
    engine.set_max_call_levels(32);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_string_size(64 * 1024);
    engine.set_max_array_size(50_000);
    engine.set_max_map_size(50_000);
    engine.disable_symbol("eval");
    engine.on_print(|_| {});
    engine.on_debug(|_, _, _| {});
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
    use super::*;
    use crossterm::event::KeyCode;

    fn compile(src: &str) -> ScriptWidget {
        let engine = Arc::new(sandbox());
        let ast = engine.compile(src).expect("script compiles");
        let compiled = compile_meta(&engine, ast);
        ScriptWidget {
            engine,
            compiled: Arc::new(compiled),
        }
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
