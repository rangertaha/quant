//! `quant plugin config` — a two-pane terminal admin console: a left navigation
//! tree of PLUGINS / USERS / GROUPS, and the selected item's form or detail on
//! the right.
//!
//! **Plugins** open an editable form driven by the registry schema — one widget
//! per [`FieldKind`] (text `String`, textbox `Text`, number `Integer`/`Float`,
//! checkbox `Boolean`, dropdown `Enum`, comma list `StringList`) plus the
//! `enabled` toggle and Cancel / SAVE buttons; a `Secret` field is shown
//! read-only (secrets are edited separately, never through the plaintext config
//! path). **Users** and **Groups** show a read detail (their editing is a
//! follow-up stage).
//!
//! It is a CLIENT of a running `quant server`, which owns the embedded
//! config-override database and the auth store: it `GET`s the effective config
//! (file defaults ⊕ global ⊕ user overrides) from `/plugins/{name}/override` and
//! `PUT`s it back on save, and reads `/users` + `/groups` for the tree. The
//! endpoint + token are auto-discovered (see [`quant::paths::resolve_client`]),
//! so it "just works" against a server running for this user. The [`Screen`]
//! guard restores the terminal on every exit path — quit, error, or panic.

use std::collections::BTreeMap;
use std::io::{stdout, IsTerminal, Stdout, Write};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::{cursor, execute, queue};
use serde_json::Value;

use quant::core::{Error, Result};
use quant::server::plugins::{
    descriptor, registry, resolve_descriptor, validate, FieldKind, PluginConfig, PluginDescriptor,
    PluginSection,
};

/// A minimal authenticated HTTP client for the override endpoints, mirroring the
/// `quant tui` client: the bearer token comes from `QUANT_TOKEN`.
struct Client {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl Client {
    /// Resolve the endpoint the same way every client does: an explicit `--url`,
    /// then `QUANT_SERVER`, then a locally published session, then the default;
    /// the bearer comes from `QUANT_TOKEN` or the session. So `quant plugin
    /// config` "just works" against a server this user is running.
    fn resolve(url_flag: Option<&str>) -> Self {
        let ep = quant::paths::resolve_client(url_flag);
        Client {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("reqwest client builds with valid settings"),
            base: ep.base,
            token: ep.token,
        }
    }

    /// GET the effective config (file defaults ⊕ overrides) for `name`.
    async fn get_override(&self, name: &str) -> Result<PluginConfig> {
        let mut req = self
            .http
            .get(format!("{}/plugins/{name}/override", self.base));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.map_err(oops)?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Error::Other(anyhow::anyhow!(
                "401 — no valid credential. A local server publishes one \
                 automatically; otherwise set QUANT_TOKEN to the server's bearer token"
            )));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::Other(anyhow::anyhow!(
                "GET override failed: {status} {body}"
            )));
        }
        resp.json::<PluginConfig>().await.map_err(oops)
    }

    /// An authenticated GET returning the parsed JSON body, with the shared 401
    /// hint. Used by the user/group admin panes.
    async fn get_json(&self, path: &str) -> Result<Value> {
        let mut req = self.http.get(format!("{}{path}", self.base));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.map_err(oops)?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Error::Other(anyhow::anyhow!(
                "401 — no valid credential. A local server publishes one \
                 automatically; otherwise set QUANT_TOKEN to the server's bearer token"
            )));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::Other(anyhow::anyhow!(
                "GET {path} failed: {status} {body}"
            )));
        }
        resp.json::<Value>().await.map_err(oops)
    }

    /// The usernames known to the server, sorted.
    async fn list_users(&self) -> Result<Vec<String>> {
        let v = self.get_json("/users").await?;
        Ok(string_list(&v, "users"))
    }

    /// The group names known to the server, sorted.
    async fn list_groups(&self) -> Result<Vec<String>> {
        let v = self.get_json("/groups").await?;
        Ok(string_list(&v, "groups"))
    }

    /// One user's detail (groups, permissions, yubikeys).
    async fn get_user(&self, name: &str) -> Result<Value> {
        self.get_json(&format!("/users/{name}")).await
    }

    /// One group's granted permissions.
    async fn get_group(&self, name: &str) -> Result<Value> {
        self.get_json(&format!("/groups/{name}")).await
    }

    /// PUT `cfg` as the override for `name`. `Err(message)` is operator-facing
    /// feedback (a validation rejection from the server, or a transport failure).
    async fn put_override(
        &self,
        name: &str,
        cfg: &PluginConfig,
    ) -> std::result::Result<(), String> {
        let body = serde_json::json!({
            "enabled": cfg.plugin.enabled,
            "config": cfg.config,
            "secrets": cfg.secrets,
        });
        let mut req = self
            .http
            .put(format!("{}/plugins/{name}/override", self.base))
            .json(&body);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.map_err(|e| format!("PUT failed: {e}"))?;
        if resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        // Surface the server's `{code, message}` if present, else the raw body.
        let body = resp.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                let code = v.get("code").and_then(|c| c.as_str()).map(String::from);
                let message = v.get("message").and_then(|m| m.as_str()).map(String::from);
                match (code, message) {
                    (Some(c), Some(m)) => Some(format!("{c}: {m}")),
                    _ => None,
                }
            })
            .unwrap_or_else(|| format!("{status}: {body}"));
        Err(msg)
    }
}

/// A short kind label for the `plugin list` TYPE column: `data_source` collapses
/// to `DS`; the rest use their spaced name (`signal source`, `telemetry`, …).
fn kind_short(kind: quant::server::plugins::PluginKind) -> String {
    use quant::server::plugins::PluginKind;
    match kind {
        PluginKind::DataSource => "DS".to_string(),
        other => other.as_str().replace('_', " "),
    }
}

/// A plugin's kinds joined for display (`DS, broker` for a venue).
fn kinds_label(desc: &PluginDescriptor) -> String {
    desc.kinds
        .iter()
        .map(|k| kind_short(*k))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `quant plugin list` — every plugin in the registry, grouped by data-flow
/// direction (ingress / egress / process), with live status pulled from a
/// running server when one is reachable.
///
/// Columns: PLUGIN, KIND, DIR, INSTANCES, STATUS (enabled/disabled), ITEMS
/// (lifetime items processed). Instances is 1 today (multi-instance is task
/// #35); ITEMS is a live per-plugin counter, shown as `-` until that telemetry
/// is wired. STATUS is `-` when no server is reachable.
pub async fn list(url: Option<&str>) -> Result<()> {
    let mut plugins = registry();
    plugins.sort_by(|a, b| {
        a.primary_kind()
            .direction()
            .cmp(b.primary_kind().direction())
            .then(a.primary_kind().as_str().cmp(b.primary_kind().as_str()))
            .then(a.name.cmp(b.name))
    });

    // Live status (enabled per plugin) from the server, if reachable.
    let client = Client::resolve(url);
    let live = client.get_json("/plugins").await.ok();
    let online = live.is_some();
    let enabled = |name: &str| -> Option<bool> {
        live.as_ref()?
            .get("plugins")?
            .as_array()?
            .iter()
            .find(|p| p.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|p| p.get("enabled").and_then(Value::as_bool))
    };

    // A plugin's TYPE is its kinds joined (a venue is "DS, broker"); DIRECTION is
    // its distinct data-flow directions.
    let type_of = |d: &PluginDescriptor| {
        d.kinds
            .iter()
            .map(|k| kind_short(*k))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let dir_of = |d: &PluginDescriptor| d.directions().join(", ");

    // Column widths sized to the data (character counts, not bytes).
    let chars = |s: &str| s.chars().count();
    let name_w = plugins
        .iter()
        .map(|d| chars(d.name))
        .max()
        .unwrap_or(6)
        .max(6);
    let type_w = plugins
        .iter()
        .map(|d| chars(&type_of(d)))
        .max()
        .unwrap_or(4)
        .max(4);
    let dir_w = plugins
        .iter()
        .map(|d| chars(&dir_of(d)))
        .max()
        .unwrap_or(9)
        .max("DIRECTION".len());

    println!(
        "  {:<nw$}  {:<tw$}  {:<dw$}  {:<9}  {:<8}  ITEMS",
        "PLUGIN",
        "TYPE",
        "DIRECTION",
        "INSTANCES",
        "STATUS",
        nw = name_w,
        tw = type_w,
        dw = dir_w,
    );
    for d in &plugins {
        let status = match enabled(d.name) {
            Some(true) => "enabled",
            Some(false) => "disabled",
            None => "-",
        };
        // ITEMS is a per-plugin items-processed counter — a telemetry follow-up,
        // shown as `-` until wired.
        println!(
            "  {:<nw$}  {:<tw$}  {:<dw$}  {:<9}  {:<8}  -",
            d.name,
            type_of(d),
            dir_of(d),
            1, // single-instance today; multi-instance is task #35
            status,
            nw = name_w,
            tw = type_w,
            dw = dir_w,
        );
    }
    if !online {
        println!("\n  (no server reached — STATUS/ITEMS need a running `quant server`)");
    }
    println!("\nInspect:   quant plugin get <name>");
    println!("Configure: quant plugin config [name]");
    Ok(())
}

/// A field's kind as a short display label.
fn field_kind_label(k: &FieldKind) -> String {
    match k {
        FieldKind::String => "string".into(),
        FieldKind::Text => "text".into(),
        FieldKind::Integer => "integer".into(),
        FieldKind::Float => "float".into(),
        FieldKind::Boolean => "bool".into(),
        FieldKind::StringList => "list".into(),
        FieldKind::Enum(opts) => format!("enum[{}]", opts.join("|")),
        FieldKind::Secret => "secret".into(),
    }
}

/// Render a config `Value` for display.
fn render_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| x.to_string())
            })
            .collect::<Vec<_>>()
            .join(", "),
        Value::Null => "<unset>".into(),
        other => other.to_string(),
    }
}

/// `quant plugin get <plugin>` — the plugin's details: schema, current effective
/// config (file defaults ⊕ overrides, fetched from a running server), instances,
/// and which secrets are set. Talks to `quant server`; needs `QUANT_TOKEN`.
pub async fn show(name: &str, url: Option<&str>) -> Result<()> {
    // `name` may be an instance key (`coinbase.backup`) — resolve the schema from
    // its type.
    let Some(desc) = resolve_descriptor(name) else {
        let known: Vec<&str> = registry().iter().map(|d| d.name).collect();
        return Err(Error::Other(anyhow::anyhow!(
            "PLUGIN.UNKNOWN: no plugin named '{name}' — known: {}",
            known.join(", ")
        )));
    };
    let client = Client::resolve(url);
    let base = client.base.clone();
    let cfg = client.get_override(name).await.map_err(|e| {
        Error::Other(anyhow::anyhow!(
            "{e} (is `quant server` running at {base}? start it, or pass --url / QUANT_TOKEN)"
        ))
    })?;

    println!("Plugin:    {} ({})", desc.name, kinds_label(&desc));
    println!("Enabled:   {}", cfg.plugin.enabled);
    // Multi-instance is task #35; today each plugin is a single instance.
    println!("Instances: 1 (single-instance; multiple instances are task #35)");
    println!("\nConfiguration (effective: file defaults ⊕ overrides):");
    for f in &desc.fields {
        let value = if matches!(f.kind, FieldKind::Secret) {
            match cfg.secrets.get(f.key) {
                Some(n) => format!("<secret: {n}> (set)"),
                None => "<secret, not set>".into(),
            }
        } else {
            match cfg.config.get(f.key).or(f.default.as_ref()) {
                Some(v) => render_value(v),
                None => "<unset>".into(),
            }
        };
        let req = if f.required { "  *required" } else { "" };
        println!(
            "  {:<18} {:<10} {}{}",
            f.key,
            field_kind_label(&f.kind),
            value,
            req
        );
        if !f.help.is_empty() {
            println!("  {:<18} {:<10} — {}", "", "", f.help);
        }
    }
    Ok(())
}

/// `quant login <username>` — exchange a secret for a JWT session token.
///
/// Prompts for the secret (masked so it is not echoed or left in shell history),
/// POSTs it to the public `/login`, and prints the returned token to use as the
/// bearer.
pub async fn login(username: &str, url: Option<&str>) -> Result<()> {
    let secret = read_secret(&format!("Secret for {username}: "))?;
    // Discover the endpoint like every other client (flag → QUANT_SERVER →
    // session → default). Login itself is public, so only the base is needed.
    let base = quant::paths::resolve_client(url).base;
    let resp = reqwest::Client::new()
        .post(format!("{base}/login"))
        .json(&serde_json::json!({ "username": username, "secret": secret }))
        .send()
        .await
        .map_err(|e| Error::Other(anyhow::anyhow!("login request failed: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        // A bad credential is a flat 401 — no hint which of the two was wrong.
        return Err(Error::Other(anyhow::anyhow!(
            "login failed ({status}) — check the username and secret"
        )));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| Error::Other(anyhow::anyhow!("login response: {e}")))?;
    let token = body
        .get("token")
        .and_then(|t| t.as_str())
        .ok_or_else(|| Error::Other(anyhow::anyhow!("login response had no token")))?;
    println!("Logged in as {username}. Session token:\n\n{token}\n");
    println!("Use it as the bearer token:\n  export QUANT_TOKEN={token}");
    Ok(())
}

/// Read a line from the terminal without echoing it (a masked password prompt).
pub fn read_secret(prompt: &str) -> Result<String> {
    print!("{prompt}");
    std::io::stdout().flush().map_err(oops)?;
    if !stdout().is_terminal() {
        return Err(Error::Other(anyhow::anyhow!(
            "login needs an interactive terminal to read the secret"
        )));
    }
    enable_raw_mode().map_err(oops)?;
    let mut secret = String::new();
    let result = loop {
        match event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Err(Error::Other(anyhow::anyhow!("cancelled")))
                }
                KeyCode::Char(c) => {
                    secret.push(c);
                    print!("*");
                    let _ = std::io::stdout().flush();
                }
                KeyCode::Backspace if !secret.is_empty() => {
                    secret.pop();
                    print!("\u{8} \u{8}");
                    let _ = std::io::stdout().flush();
                }
                _ => {}
            },
            Ok(_) => {}
            Err(e) => break Err(oops(e)),
        }
    };
    disable_raw_mode().map_err(oops)?;
    println!();
    result.map(|()| secret)
}

/// The editable state of one field.
enum Editor {
    /// A text buffer: `String`, `Text`, `Integer`, `Float`, or a comma-joined
    /// `StringList`. The `kind` on the owning `Row` decides how it is parsed.
    Text(String),
    Bool(bool),
    Enum {
        options: Vec<String>,
        sel: usize,
    },
    /// A secret reference, read-only here (edited by name in the secret store).
    Secret(Option<String>),
}

/// One field row in the form.
struct Row {
    key: String,
    kind: FieldKind,
    help: String,
    required: bool,
    editor: Editor,
}

impl Row {
    /// A secret row is display-only; everything else can take focus and be edited.
    fn focusable(&self) -> bool {
        !matches!(self.editor, Editor::Secret(_))
    }
}

/// The whole form: the enabled toggle plus one row per schema field.
struct Form {
    name: String,
    enabled: bool,
    rows: Vec<Row>,
    /// Focus position: 0 is the `enabled` toggle, then the focusable rows in order.
    focus: usize,
    status: String,
}

/// The current textual value of a config field, for seeding an editor.
fn value_to_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

impl Form {
    /// Build the form from a descriptor and the plugin's current saved config.
    fn build(desc: &PluginDescriptor, cfg: &PluginConfig) -> Self {
        let rows = desc
            .fields
            .iter()
            .map(|f| {
                let cur = cfg.config.get(f.key);
                let editor = match &f.kind {
                    FieldKind::Boolean => Editor::Bool(
                        cur.and_then(Value::as_bool)
                            .or_else(|| f.default.as_ref().and_then(Value::as_bool))
                            .unwrap_or(false),
                    ),
                    FieldKind::Enum(opts) => {
                        let options: Vec<String> = opts.iter().map(|s| s.to_string()).collect();
                        let current = cur
                            .and_then(Value::as_str)
                            .or_else(|| f.default.as_ref().and_then(Value::as_str));
                        let sel = current
                            .and_then(|c| options.iter().position(|o| o == c))
                            .unwrap_or(0);
                        Editor::Enum { options, sel }
                    }
                    FieldKind::Secret => Editor::Secret(cfg.secrets.get(f.key).cloned()),
                    FieldKind::StringList => {
                        let joined = cur
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default();
                        Editor::Text(joined)
                    }
                    // String, Text, Integer, Float all edit as a text buffer.
                    _ => Editor::Text(value_to_text(cur.or(f.default.as_ref()))),
                };
                Row {
                    key: f.key.to_string(),
                    kind: f.kind.clone(),
                    help: f.help.to_string(),
                    required: f.required,
                    editor,
                }
            })
            .collect();

        Form {
            name: desc.name.to_string(),
            enabled: cfg.plugin.enabled,
            rows,
            focus: 0,
            status: String::new(),
        }
    }

    /// Row indices that can take focus (all non-secret rows), in order.
    fn focus_rows(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.focusable())
            .map(|(i, _)| i)
            .collect()
    }

    /// The number of focus positions: the enabled toggle plus the focusable rows.
    fn focus_count(&self) -> usize {
        1 + self.focus_rows().len()
    }

    /// The row the focus currently points at, or `None` when it is on `enabled`.
    fn focused_row_mut(&mut self) -> Option<&mut Row> {
        if self.focus == 0 {
            return None;
        }
        let idx = *self.focus_rows().get(self.focus - 1)?;
        self.rows.get_mut(idx)
    }

    /// Convert the form into a `PluginConfig`, parsing and type-checking each
    /// field. A number that does not parse, etc., is an `Err(message)`. Secret
    /// references are carried through unchanged; empty optional text is omitted.
    fn to_config(&self) -> std::result::Result<PluginConfig, String> {
        let mut config = BTreeMap::new();
        let mut secrets = BTreeMap::new();
        for row in &self.rows {
            match &row.editor {
                Editor::Secret(Some(name)) => {
                    secrets.insert(row.key.clone(), name.clone());
                }
                Editor::Secret(None) => {}
                Editor::Bool(b) => {
                    config.insert(row.key.clone(), Value::Bool(*b));
                }
                Editor::Enum { options, sel } => {
                    config.insert(row.key.clone(), Value::String(options[*sel].clone()));
                }
                Editor::Text(s) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        // A blank optional field is left unset rather than written
                        // as an empty string a required-ness check would misread.
                        continue;
                    }
                    let value = match row.kind {
                        FieldKind::Integer => {
                            Value::from(trimmed.parse::<i64>().map_err(|_| {
                                format!("{}: '{trimmed}' is not an integer", row.key)
                            })?)
                        }
                        FieldKind::Float => Value::from(
                            trimmed
                                .parse::<f64>()
                                .map_err(|_| format!("{}: '{trimmed}' is not a number", row.key))?,
                        ),
                        FieldKind::StringList => Value::Array(
                            trimmed
                                .split(',')
                                .map(|x| x.trim())
                                .filter(|x| !x.is_empty())
                                .map(|x| Value::String(x.to_string()))
                                .collect(),
                        ),
                        // String / Text keep the raw buffer (Text may hold newlines).
                        _ => Value::String(s.clone()),
                    };
                    config.insert(row.key.clone(), value);
                }
            }
        }
        Ok(PluginConfig {
            plugin: PluginSection {
                enabled: self.enabled,
            },
            config,
            secrets,
        })
    }
}

/// Pull `key`'s array-of-strings out of a JSON object, sorted. Missing/mistyped
/// yields an empty list — a server without multi-user auth simply lists nothing.
fn string_list(v: &Value, key: &str) -> Vec<String> {
    let mut out: Vec<String> = v
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// A selectable leaf in the left navigation tree.
#[derive(Clone, PartialEq)]
enum Node {
    Plugin(String),
    User(String),
    Group(String),
}

/// The right-pane content loaded for the selected node.
enum Pane {
    /// An editable plugin config form.
    Plugin { desc: PluginDescriptor, form: Form },
    /// A user's detail (read view): groups, permissions, enrolled keys.
    User(Value),
    /// A group's granted permissions (read view).
    Group(Value),
    /// A load error or empty-state note.
    Message(String),
}

/// The two-pane admin console: a left tree of plugins / users / groups, and the
/// selected item's form or detail on the right.
struct Console {
    client: Client,
    nodes: Vec<Node>,
    n_plugins: usize,
    n_users: usize,
    sel: usize,
    /// Focus is in the right pane (vs the left tree)?
    in_pane: bool,
    pane: Pane,
    scroll: usize,
    status: String,
    /// Only a plugin form can be dirty; set while editing, cleared on save.
    dirty: bool,
    /// Esc on a dirty form warns once before discarding.
    pending_cancel: bool,
}

impl Console {
    /// The section a display index falls in, for the left-pane headers.
    fn n_groups(&self) -> usize {
        self.nodes.len() - self.n_plugins - self.n_users
    }

    /// (Re)load the right pane for the current selection. Synchronous over the
    /// async client via `block_in_place`, like the save path.
    fn load_pane(&mut self) {
        self.scroll = 0;
        self.dirty = false;
        self.pending_cancel = false;
        let Some(node) = self.nodes.get(self.sel).cloned() else {
            self.pane = Pane::Message("nothing to configure".into());
            return;
        };
        let client = &self.client;
        let pane = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                match &node {
                    Node::Plugin(name) => match descriptor(name) {
                        Some(desc) => match client.get_override(name).await {
                            Ok(cfg) => {
                                let form = Form::build(&desc, &cfg);
                                Ok(Pane::Plugin { desc, form })
                            }
                            Err(e) => Err(e.to_string()),
                        },
                        None => Err(format!("unknown plugin '{name}'")),
                    },
                    Node::User(name) => client
                        .get_user(name)
                        .await
                        .map(Pane::User)
                        .map_err(|e| e.to_string()),
                    Node::Group(name) => client
                        .get_group(name)
                        .await
                        .map(Pane::Group)
                        .map_err(|e| e.to_string()),
                }
            })
        });
        self.pane = pane.unwrap_or_else(Pane::Message);
    }

    /// Move the tree selection by `delta`, clamped, then reload the pane.
    fn move_sel(&mut self, delta: isize) {
        if self.nodes.is_empty() {
            return;
        }
        let last = self.nodes.len() - 1;
        let next = (self.sel as isize + delta).clamp(0, last as isize) as usize;
        if next != self.sel {
            self.sel = next;
            self.load_pane();
        }
    }

    /// The number of focus stops in the right pane: a plugin form's fields plus
    /// its two buttons (Cancel, Save); other panes have none.
    fn pane_focus_count(&self) -> usize {
        match &self.pane {
            Pane::Plugin { form, .. } => form.focus_count() + 2,
            _ => 0,
        }
    }

    /// The current focus index within the right pane (a plugin form's focus).
    fn focused_field(&self) -> usize {
        match &self.pane {
            Pane::Plugin { form, .. } => form.focus,
            _ => 0,
        }
    }

    /// The help text for the focused field, shown in the footer while editing.
    fn focused_help(&self) -> Option<&str> {
        if !self.in_pane {
            return None;
        }
        let Pane::Plugin { form, .. } = &self.pane else {
            return None;
        };
        if form.focus == 0 {
            return Some("whether serve loads this plugin");
        }
        let rows = form.focus_rows();
        form.focus
            .checked_sub(1)
            .and_then(|f| rows.get(f))
            .and_then(|&i| form.rows.get(i))
            .map(|r| r.help.as_str())
    }
}

/// Open the two-pane admin console against a running server. `preselect` names a
/// plugin to start on; otherwise it opens on the first plugin. Needs the server
/// running (for the config store, and for the users/groups sections).
pub async fn run(preselect: Option<&str>, url: Option<&str>) -> Result<()> {
    if let Some(name) = preselect {
        if resolve_descriptor(name).is_none() {
            let known: Vec<&str> = registry().iter().map(|d| d.name).collect();
            return Err(Error::Other(anyhow::anyhow!(
                "PLUGIN.UNKNOWN: no plugin named '{name}' — known: {}",
                known.join(", ")
            )));
        }
    }
    if !stdout().is_terminal() {
        return Err(Error::Other(anyhow::anyhow!(
            "the config console needs an interactive terminal (stdout is not a TTY)"
        )));
    }

    let client = Client::resolve(url);
    let base = client.base.clone();

    // Plugins come from the compiled-in registry (no server needed to list them);
    // users and groups are fetched. A server without multi-user auth simply
    // returns none for those, leaving the sections empty.
    let mut plugins: Vec<String> = registry().iter().map(|d| d.name.to_string()).collect();
    plugins.sort();
    let users = client.list_users().await.unwrap_or_default();
    let groups = client.list_groups().await.unwrap_or_default();

    let mut nodes: Vec<Node> = Vec::new();
    nodes.extend(plugins.iter().cloned().map(Node::Plugin));
    nodes.extend(users.iter().cloned().map(Node::User));
    nodes.extend(groups.iter().cloned().map(Node::Group));

    let sel = preselect
        .and_then(|p| nodes.iter().position(|n| n == &Node::Plugin(p.to_string())))
        .unwrap_or(0);

    let mut console = Console {
        client,
        nodes,
        n_plugins: plugins.len(),
        n_users: users.len(),
        sel,
        in_pane: false,
        pane: Pane::Message("select an item".into()),
        scroll: 0,
        status: String::new(),
        dirty: false,
        pending_cancel: false,
    };

    let mut screen = Screen::enter()?;
    // First paint needs the pane loaded; do it after the connection is known good
    // (get failures surface as a Message pane, not a hard error, since the tree is
    // still navigable). `base` is captured for the empty-state hint.
    console.load_pane();
    if console.nodes.is_empty() {
        console.pane = Pane::Message(format!("no plugins, users, or groups (server: {base})"));
    }

    loop {
        render_console(&mut screen, &console)?;
        let Event::Key(k) = event::read().map_err(oops)? else {
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        if console_key(&mut console, k) {
            return Ok(());
        }
    }
}

/// Handle one key. Returns `true` when the console should exit.
fn console_key(c: &mut Console, k: crossterm::event::KeyEvent) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    // Both leave keys (Esc and Left) drive the discard confirmation, so neither
    // may clear the pending-cancel flag — else a second Left resets it and the
    // form soft-locks, re-warning instead of discarding.
    if !matches!(k.code, KeyCode::Esc | KeyCode::Left) {
        c.pending_cancel = false;
    }
    if ctrl && k.code == KeyCode::Char('c') {
        return true;
    }

    if !c.in_pane {
        // --- left tree focused ---
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Up => c.move_sel(-1),
            KeyCode::Down => c.move_sel(1),
            KeyCode::Enter | KeyCode::Tab | KeyCode::Right if c.pane_focus_count() > 0 => {
                c.in_pane = true;
                if let Pane::Plugin { form, .. } = &mut c.pane {
                    form.focus = 0;
                }
            }
            _ => {}
        }
        return false;
    }

    // --- right pane focused ---
    // Leaving the pane: Esc/Left. A dirty plugin form warns once, then discards.
    let leave = k.code == KeyCode::Esc || k.code == KeyCode::Left;
    if leave {
        if c.dirty && !c.pending_cancel {
            c.pending_cancel = true;
            c.status = "unsaved changes — Esc again to discard, or Ctrl-S to save".into();
            return false;
        }
        if c.dirty {
            c.load_pane(); // discard by reloading fresh from the server
        }
        c.in_pane = false;
        c.status.clear();
        return false;
    }

    let count = c.pane_focus_count();
    let Pane::Plugin { desc, form } = &mut c.pane else {
        // User/Group/Message panes are read-only in this stage.
        return false;
    };
    let save_idx = count - 1;
    let cancel_idx = count - 2;

    // Ctrl-S saves from anywhere in the pane.
    if ctrl && k.code == KeyCode::Char('s') {
        save_plugin(c);
        return false;
    }
    match k.code {
        KeyCode::Up => form.focus = form.focus.saturating_sub(1),
        KeyCode::Down | KeyCode::Tab => form.focus = (form.focus + 1).min(count - 1),
        KeyCode::Enter | KeyCode::Char(' ') if form.focus == cancel_idx => {
            // Cancel: discard edits, back to the tree.
            c.load_pane();
            c.in_pane = false;
        }
        KeyCode::Enter | KeyCode::Char(' ') if form.focus == save_idx => save_plugin(c),
        other => {
            // A field edit. desc is unused here but kept for future validation.
            let _ = desc;
            if form.focus < count - 2 && handle_edit(form, other) {
                c.dirty = true;
            }
        }
    }
    false
}

/// Validate and PUT the focused plugin form. Stays in the console on success
/// (status "saved"); shows the rejection and stays open otherwise.
fn save_plugin(c: &mut Console) {
    let Pane::Plugin { desc, form } = &mut c.pane else {
        return;
    };
    let name = form.name.clone();
    match form.validated(desc) {
        Err(msg) => c.status = msg,
        Ok(cfg) => {
            let result = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(c.client.put_override(&name, &cfg))
            });
            match result {
                Ok(()) => {
                    c.dirty = false;
                    c.pending_cancel = false;
                    c.status = format!("saved {name}");
                }
                Err(msg) => c.status = msg,
            }
        }
    }
}

/// Apply an edit key to the focused widget. Returns `true` if it changed a value,
/// so the caller can mark the form dirty.
fn handle_edit(form: &mut Form, code: KeyCode) -> bool {
    // The enabled toggle is focus 0.
    if form.focus == 0 {
        if code == KeyCode::Char(' ') {
            form.enabled = !form.enabled;
            form.status.clear();
            return true;
        }
        return false;
    }
    let Some(row) = form.focused_row_mut() else {
        return false;
    };
    let changed = match &mut row.editor {
        Editor::Bool(b) => {
            if code == KeyCode::Char(' ') {
                *b = !*b;
                true
            } else {
                false
            }
        }
        Editor::Enum { options, sel } => match code {
            KeyCode::Left => {
                *sel = (*sel + options.len() - 1) % options.len();
                true
            }
            KeyCode::Right | KeyCode::Char(' ') => {
                *sel = (*sel + 1) % options.len();
                true
            }
            _ => false,
        },
        Editor::Text(buf) => match code {
            KeyCode::Char(c) => {
                buf.push(c);
                true
            }
            KeyCode::Backspace => buf.pop().is_some(),
            // A textbox (Text kind) accepts newlines; other text fields do not.
            KeyCode::Enter if matches!(row.kind, FieldKind::Text) => {
                buf.push('\n');
                true
            }
            _ => false,
        },
        Editor::Secret(_) => false,
    };
    if changed {
        form.status.clear();
    }
    changed
}

impl Form {
    /// Validate the form and return the config to PUT. `Ok(cfg)` means every field
    /// type-checks, all required fields are present, and the schema validator
    /// passes; the caller PUTs it. `Err(message)` is operator-facing feedback shown
    /// while the form stays open — the form never closes on invalid input.
    fn validated(&self, desc: &PluginDescriptor) -> std::result::Result<PluginConfig, String> {
        let cfg = self.to_config()?;
        for field in &desc.fields {
            if !field.required {
                continue;
            }
            let present = cfg.config.contains_key(field.key) || cfg.secrets.contains_key(field.key);
            if !present {
                return Err(format!("{} is required", field.key));
            }
        }
        validate(desc, &cfg.config, &cfg.secrets)
            .map_err(|e| format!("{}: {}", e.code, e.message))?;
        Ok(cfg)
    }
}

// -- rendering ---------------------------------------------------------------

/// One line of right-pane content.
struct PaneLine {
    text: String,
    /// The focus stop this line represents, for highlight + auto-scroll.
    focus: Option<usize>,
    /// Render dimmed (titles, help, non-focusable detail).
    dim: bool,
}

impl PaneLine {
    fn plain(text: impl Into<String>) -> Self {
        PaneLine {
            text: text.into(),
            focus: None,
            dim: false,
        }
    }
    fn dim(text: impl Into<String>) -> Self {
        PaneLine {
            text: text.into(),
            focus: None,
            dim: true,
        }
    }
    fn focusable(text: impl Into<String>, idx: usize) -> Self {
        PaneLine {
            text: text.into(),
            focus: Some(idx),
            dim: false,
        }
    }
}

/// Truncate `s` to `max` characters (char-based; fine for our ASCII-plus-box
/// content) and print it at `(x, y)`.
pub(crate) fn put(out: &mut Stdout, x: u16, y: u16, s: &str, max: usize) -> Result<()> {
    let shown: String = s.chars().take(max).collect();
    queue!(out, cursor::MoveTo(x, y), Print(shown)).map_err(oops)
}

/// Build the scrollable body lines for the current pane (everything above the
/// fixed button row).
fn pane_body(c: &Console) -> Vec<PaneLine> {
    match &c.pane {
        Pane::Plugin { desc, form } => {
            let mut lines = vec![
                PaneLine::dim(format!("{} ({})", form.name, kinds_label(desc))),
                PaneLine::plain(String::new()),
                PaneLine::focusable(
                    format!("[{}] enabled", if form.enabled { 'x' } else { ' ' }),
                    0,
                ),
            ];
            let focus_of = form.focus_rows();
            for (i, row) in form.rows.iter().enumerate() {
                let idx = focus_of.iter().position(|&r| r == i).map(|p| p + 1);
                let text = format!(
                    "{:<16} {}{}",
                    row.key,
                    widget_str(row),
                    if row.required { "  *required" } else { "" }
                );
                lines.push(match idx {
                    Some(f) => PaneLine::focusable(text, f),
                    None => PaneLine::dim(text), // secret rows: shown, not editable
                });
            }
            lines
        }
        Pane::User(v) => {
            let g = string_list(v, "groups").join(", ");
            let p = string_list(v, "permissions").join(", ");
            let y = string_list(v, "yubikeys");
            let name = v.get("username").and_then(Value::as_str).unwrap_or("?");
            let mut lines = vec![
                PaneLine::dim(format!("user · {name}")),
                PaneLine::plain(String::new()),
                PaneLine::plain(format!("groups:       {g}")),
                PaneLine::plain(format!(
                    "permissions:  {}",
                    if p.is_empty() { "(none)".into() } else { p }
                )),
            ];
            if y.is_empty() {
                lines.push(PaneLine::plain("yubikeys:     (none enrolled)"));
            } else {
                lines.push(PaneLine::plain("yubikeys:"));
                for k in y {
                    lines.push(PaneLine::plain(format!("  {k}")));
                }
            }
            lines
        }
        Pane::Group(v) => {
            let name = v.get("group").and_then(Value::as_str).unwrap_or("?");
            let perms = string_list(v, "permissions");
            let mut lines = vec![
                PaneLine::dim(format!("group · {name}")),
                PaneLine::plain(String::new()),
            ];
            if perms.is_empty() {
                lines.push(PaneLine::plain("(no permissions granted)"));
            } else {
                lines.push(PaneLine::plain("permissions:"));
                for p in perms {
                    lines.push(PaneLine::plain(format!("  {p}")));
                }
            }
            lines
        }
        Pane::Message(m) => vec![PaneLine::dim(m.clone())],
    }
}

/// The two-pane admin console: a left tree, a right form/detail, buttons, status.
fn render_console(screen: &mut Screen, c: &Console) -> Result<()> {
    let out = &mut screen.out;
    let (cols_u, rows_u) = crossterm::terminal::size().map_err(oops)?;
    let (cols, rows) = (cols_u as usize, rows_u as usize);
    queue!(out, Clear(ClearType::All)).map_err(oops)?;

    if rows < 8 || cols < 40 {
        put(out, 0, 0, "terminal too small — enlarge the window", cols)?;
        out.flush().map_err(oops)?;
        return Ok(());
    }

    // Title bar.
    let title = " quant admin console ";
    queue!(
        out,
        cursor::MoveTo(0, 0),
        SetForegroundColor(Color::Black),
        crossterm::style::SetBackgroundColor(Color::Cyan),
        Print(title),
        ResetColor,
    )
    .map_err(oops)?;

    let left_w = (cols / 3).clamp(14, 26);
    let div_x = left_w as u16;
    let right_x = left_w as u16 + 2;
    let right_w = cols.saturating_sub(right_x as usize + 1); // leave a scrollbar col
    let body_top: u16 = 2;
    let buttons_y = rows as u16 - 3;
    let hints_y = rows as u16 - 2;
    let status_y = rows as u16 - 1;
    let body_h = (buttons_y - 1).saturating_sub(body_top) as usize; // rows for content

    // Vertical divider.
    for y in body_top..status_y {
        put(out, div_x, y, "│", 1)?;
    }

    render_left(out, c, left_w, body_top, body_h)?;
    render_right(out, c, right_x, right_w, body_top, body_h, buttons_y)?;

    // Key hints, plus the focused field's help while editing.
    let keys = if c.in_pane {
        "↑/↓ move · type/space edit · ←/→ dropdown · Ctrl-S save · ←/Esc back"
    } else {
        "↑/↓ select · ↵/→ open · q/Esc quit"
    };
    let hints = match c.focused_help() {
        Some(h) => format!("  {keys} · {h}"),
        None => format!("  {keys}"),
    };
    queue!(
        out,
        cursor::MoveTo(0, hints_y),
        SetForegroundColor(Color::DarkGrey),
        Print(hints.chars().take(cols).collect::<String>()),
        ResetColor,
    )
    .map_err(oops)?;
    if !c.status.is_empty() {
        let color = if c.status.starts_with("saved") {
            Color::Green
        } else {
            Color::Yellow
        };
        queue!(
            out,
            cursor::MoveTo(0, status_y),
            SetForegroundColor(color),
            Print(
                format!("  {}", c.status)
                    .chars()
                    .take(cols)
                    .collect::<String>()
            ),
            ResetColor,
        )
        .map_err(oops)?;
    }
    out.flush().map_err(oops)?;
    Ok(())
}

/// The left navigation tree: PLUGINS / USERS / GROUPS section headers and their
/// items, with the selected leaf highlighted (brightly when the tree has focus).
fn render_left(out: &mut Stdout, c: &Console, width: usize, top: u16, height: usize) -> Result<()> {
    // Flatten to display rows, tracking which node each maps to.
    let mut rows: Vec<(String, Option<usize>)> = Vec::new();
    let push_section =
        |label: &str, range: std::ops::Range<usize>, rows: &mut Vec<(String, Option<usize>)>| {
            rows.push((label.to_string(), None));
            for i in range {
                let name = match &c.nodes[i] {
                    Node::Plugin(n) | Node::User(n) | Node::Group(n) => n.clone(),
                };
                rows.push((format!("  {name}"), Some(i)));
            }
        };
    push_section("PLUGINS", 0..c.n_plugins, &mut rows);
    push_section("USERS", c.n_plugins..c.n_plugins + c.n_users, &mut rows);
    push_section(
        "GROUPS",
        c.n_plugins + c.n_users..c.n_plugins + c.n_users + c.n_groups(),
        &mut rows,
    );

    // Scroll so the selected row stays visible.
    let sel_row = rows
        .iter()
        .position(|(_, n)| *n == Some(c.sel))
        .unwrap_or(0);
    let scroll = sel_row.saturating_sub(height.saturating_sub(1));

    for (vy, (text, node)) in rows.iter().skip(scroll).take(height).enumerate() {
        let y = top + vy as u16;
        let selected = *node == Some(c.sel);
        if node.is_none() {
            queue!(
                out,
                cursor::MoveTo(0, y),
                SetForegroundColor(Color::DarkGrey),
                SetAttribute(Attribute::Bold)
            )
            .map_err(oops)?;
            put(out, 0, y, text, width)?;
            queue!(out, SetAttribute(Attribute::Reset), ResetColor).map_err(oops)?;
        } else if selected {
            // Bright reverse when the tree is focused; dim marker when the pane is.
            if c.in_pane {
                put(out, 0, y, &format!("› {}", text.trim_start()), width)?;
            } else {
                queue!(out, cursor::MoveTo(0, y), SetAttribute(Attribute::Reverse))
                    .map_err(oops)?;
                put(out, 0, y, &format!(" {text} "), width)?;
                queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
            }
        } else {
            put(out, 0, y, text, width)?;
        }
    }
    Ok(())
}

/// The right pane: the scrollable body (fields/detail) with a scrollbar, then the
/// fixed Cancel / SAVE buttons for a plugin form.
#[allow(clippy::too_many_arguments)]
fn render_right(
    out: &mut Stdout,
    c: &Console,
    x: u16,
    width: usize,
    top: u16,
    height: usize,
    buttons_y: u16,
) -> Result<()> {
    let lines = pane_body(c);

    // Auto-scroll so the focused field is visible (buttons live in the fixed
    // footer, so only field focus drives the body scroll).
    let focus_line = if c.in_pane {
        lines
            .iter()
            .position(|l| l.focus == Some(c.focused_field()))
    } else {
        None
    };
    let max_scroll = lines.len().saturating_sub(height);
    let scroll = focus_line
        .map(|f| f.saturating_sub(height.saturating_sub(1)))
        .unwrap_or(0)
        .min(max_scroll);

    for (vy, line) in lines.iter().skip(scroll).take(height).enumerate() {
        let y = top + vy as u16;
        let focused = c.in_pane && line.focus.is_some() && line.focus == Some(c.focused_field());
        if focused {
            queue!(out, cursor::MoveTo(x, y), SetAttribute(Attribute::Reverse)).map_err(oops)?;
            put(out, x, y, &format!(" {} ", line.text), width)?;
            queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
        } else if line.dim {
            queue!(
                out,
                cursor::MoveTo(x, y),
                SetForegroundColor(Color::DarkGrey)
            )
            .map_err(oops)?;
            put(out, x, y, &line.text, width)?;
            queue!(out, ResetColor).map_err(oops)?;
        } else {
            put(out, x, y, &line.text, width)?;
        }
    }

    // Scrollbar in the far-right column when the body overflows.
    if lines.len() > height {
        // The reserved scrollbar column is the one just past the text area (the
        // `+ 1` this code used landed one column off-screen, so it never showed).
        let bar_x = x + width as u16;
        let thumb = top as usize + scroll * height / lines.len().max(1);
        for vy in 0..height {
            let yy = top + vy as u16;
            let ch = if yy as usize == thumb { "█" } else { "░" };
            queue!(
                out,
                cursor::MoveTo(bar_x, yy),
                SetForegroundColor(Color::DarkGrey),
                Print(ch),
                ResetColor
            )
            .map_err(oops)?;
        }
    }

    // Buttons (plugin panes only), fixed at the bottom of the right pane.
    if let Pane::Plugin { .. } = &c.pane {
        let count = c.pane_focus_count();
        let cancel_focused = c.in_pane && c.focused_field() == count - 2;
        let save_focused = c.in_pane && c.focused_field() == count - 1;
        queue!(out, cursor::MoveTo(x, buttons_y)).map_err(oops)?;
        render_button(out, "  Cancel  ", cancel_focused)?;
        queue!(out, Print("   ")).map_err(oops)?;
        render_button(out, "   SAVE   ", save_focused)?;
    }
    Ok(())
}

fn render_button(out: &mut Stdout, label: &str, focused: bool) -> Result<()> {
    if focused {
        queue!(
            out,
            SetForegroundColor(Color::Black),
            crossterm::style::SetBackgroundColor(Color::Cyan),
            Print(format!("[{label}]")),
            ResetColor,
        )
        .map_err(oops)?;
    } else {
        queue!(out, Print(format!("[{label}]"))).map_err(oops)?;
    }
    Ok(())
}

/// The rendered value of a field's widget.
fn widget_str(row: &Row) -> String {
    match &row.editor {
        Editor::Text(s) => {
            // Show a textbox's first line inline; a caret marks the edit point.
            let shown = s.replace('\n', "⏎");
            format!("[ {shown}_ ]")
        }
        Editor::Bool(b) => format!("[{}]", if *b { 'x' } else { ' ' }),
        Editor::Enum { options, sel } => format!("‹ {} ›", options[*sel]),
        Editor::Secret(Some(name)) => format!("<secret: {name}> (set in the secret store)"),
        Editor::Secret(None) => "<unset> (set in the secret store)".to_string(),
    }
}

// -- terminal guard ----------------------------------------------------------

/// Restores the terminal on drop, on every exit path.
pub(crate) struct Screen {
    pub(crate) out: Stdout,
}

impl Screen {
    pub(crate) fn enter() -> Result<Self> {
        let mut out = stdout();
        enable_raw_mode().map_err(oops)?;
        execute!(out, EnterAlternateScreen, cursor::Hide).map_err(oops)?;
        Ok(Screen { out })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(self.out, cursor::Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

pub(crate) fn oops(e: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("terminal: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_list_extracts_sorts_and_tolerates_missing() {
        let v = serde_json::json!({ "users": ["carol", "alice", "bob"] });
        assert_eq!(string_list(&v, "users"), vec!["alice", "bob", "carol"]);
        // A missing or mistyped key yields an empty list (a server without
        // multi-user auth simply lists nothing).
        assert!(string_list(&v, "groups").is_empty());
        assert!(string_list(&serde_json::json!({ "users": 3 }), "users").is_empty());
    }

    /// Pick a plugin that has a rich field mix for the form tests.
    fn some_plugin() -> PluginDescriptor {
        // The registry always has at least one broker with typed fields.
        registry()
            .into_iter()
            .find(|d| {
                d.fields
                    .iter()
                    .any(|f| matches!(f.kind, FieldKind::Enum(_)))
                    || d.fields
                        .iter()
                        .any(|f| matches!(f.kind, FieldKind::Boolean))
            })
            .or_else(|| registry().into_iter().next())
            .expect("the registry is non-empty")
    }

    #[test]
    fn build_seeds_editors_from_current_config_then_defaults() {
        let desc = some_plugin();
        let cfg = PluginConfig::default();
        let form = Form::build(&desc, &cfg);
        assert_eq!(form.rows.len(), desc.fields.len());
        // Every non-secret field is focusable; the focus count includes `enabled`.
        let focusable = desc
            .fields
            .iter()
            .filter(|f| !matches!(f.kind, FieldKind::Secret))
            .count();
        assert_eq!(form.focus_count(), 1 + focusable);
    }

    #[test]
    fn to_config_parses_numbers_and_rejects_bad_ones() {
        // A synthetic form with one integer field exercises the parse path.
        let form = Form {
            name: "x".into(),
            enabled: true,
            rows: vec![Row {
                key: "n".into(),
                kind: FieldKind::Integer,
                help: String::new(),
                required: false,
                editor: Editor::Text("not-a-number".into()),
            }],
            focus: 0,
            status: String::new(),
        };
        assert!(form.to_config().is_err(), "a non-integer must be rejected");

        let ok = Form {
            rows: vec![Row {
                key: "n".into(),
                kind: FieldKind::Integer,
                help: String::new(),
                required: false,
                editor: Editor::Text("42".into()),
            }],
            ..form
        };
        let cfg = ok.to_config().expect("42 parses");
        assert_eq!(cfg.config.get("n"), Some(&Value::from(42)));
        assert!(cfg.plugin.enabled);
    }

    #[test]
    fn to_config_omits_blank_text_and_joins_lists() {
        let form = Form {
            name: "x".into(),
            enabled: false,
            rows: vec![
                Row {
                    key: "blank".into(),
                    kind: FieldKind::String,
                    help: String::new(),
                    required: false,
                    editor: Editor::Text("   ".into()),
                },
                Row {
                    key: "tags".into(),
                    kind: FieldKind::StringList,
                    help: String::new(),
                    required: false,
                    editor: Editor::Text("a, b ,, c".into()),
                },
            ],
            focus: 0,
            status: String::new(),
        };
        let cfg = form.to_config().unwrap();
        assert!(
            !cfg.config.contains_key("blank"),
            "a blank field is omitted"
        );
        assert_eq!(
            cfg.config.get("tags"),
            Some(&Value::Array(vec![
                Value::from("a"),
                Value::from("b"),
                Value::from("c"),
            ])),
            "the list splits, trims, and drops empties"
        );
        assert!(!cfg.plugin.enabled);
    }
}
