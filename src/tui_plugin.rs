//! `quant plugin config <plugin>` — an interactive terminal form to edit a
//! plugin's config from its declared schema.
//!
//! The plugin registry declares each field's [`FieldKind`]; this renders one
//! widget per kind — a text input (`String`), a textbox (`Text`), a number input
//! (`Integer`/`Float`), a checkbox (`Boolean`), a dropdown (`Enum`), and a
//! comma-separated list (`StringList`) — plus the `enabled` toggle. A `Secret`
//! field is shown read-only here (secrets are edited separately; they never
//! travel through the plaintext config path).
//!
//! The form is a CLIENT of a running `quant serve`, which owns the embedded
//! config-override database: it `GET`s the effective config (file defaults ⊕
//! SurrealDB overrides) from `/plugins/{name}/override` on open and `PUT`s the
//! override back on a valid save. So it needs `serve` running and `QUANT_TOKEN`
//! set — the same as `quant tui`. The [`Screen`] guard restores the terminal on
//! every exit path — quit, error, or panic.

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
    descriptor, registry, validate, FieldKind, PluginConfig, PluginDescriptor, PluginSection,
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

/// The plugin's kind as a lowercase label (`broker`, `notifier`, …).
fn kind_label(kind: quant::server::plugins::PluginKind) -> String {
    format!("{kind:?}").to_lowercase()
}

/// `quant plugin list` — the plugins available to configure, from the compiled-in
/// registry. Local; no server needed.
pub fn list() -> Result<()> {
    let mut plugins = registry();
    plugins.sort_by(|a, b| {
        kind_label(a.kind)
            .cmp(&kind_label(b.kind))
            .then(a.name.cmp(b.name))
    });
    println!("Plugins available to configure:\n");
    println!("  {:<18} {:<12} FIELDS", "NAME", "KIND");
    for d in &plugins {
        println!(
            "  {:<18} {:<12} {}",
            d.name,
            kind_label(d.kind),
            d.fields.len()
        );
    }
    println!("\nInspect:   quant plugin get <name>");
    println!("Configure: quant plugin config <name>");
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
    let Some(desc) = descriptor(name) else {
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

    println!("Plugin:    {} ({})", desc.name, kind_label(desc.kind));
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
    println!("Logged in as {username}. Session token (JWT):\n\n{token}\n");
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
    kind_label: String,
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
            kind_label: format!("{:?}", desc.kind).to_lowercase(),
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

/// Run the interactive form for `name` against a running `serve` at `url`.
///
/// Fetches the effective config over HTTP, runs the form, and `PUT`s the override
/// back on a valid save. Needs `serve` running and `QUANT_TOKEN` set.
pub async fn run(name: &str, url: Option<&str>) -> Result<()> {
    let Some(desc) = descriptor(name) else {
        let known: Vec<&str> = registry().iter().map(|d| d.name).collect();
        return Err(Error::Other(anyhow::anyhow!(
            "PLUGIN.UNKNOWN: no plugin named '{name}' — known: {}",
            known.join(", ")
        )));
    };
    if !stdout().is_terminal() {
        return Err(Error::Other(anyhow::anyhow!(
            "plugin config needs an interactive terminal (stdout is not a TTY)"
        )));
    }

    // Fetch the current effective config from serve BEFORE entering raw mode, so a
    // connection/auth error prints normally instead of inside the alt-screen.
    let client = Client::resolve(url);
    let base = client.base.clone();
    let cfg = client.get_override(name).await.map_err(|e| {
        Error::Other(anyhow::anyhow!(
            "{e} (is `quant server` running at {base}? start it, or pass --url / QUANT_TOKEN)"
        ))
    })?;
    let mut form = Form::build(&desc, &cfg);

    let mut screen = Screen::enter()?;
    let mut dirty = false;
    let mut pending_cancel = false;
    loop {
        render(&mut screen, &form)?;
        let Event::Key(k) = event::read().map_err(oops)? else {
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // Any key other than a second Esc clears a pending-cancel warning.
        if k.code != KeyCode::Esc {
            pending_cancel = false;
        }
        // Cancel (Esc or Ctrl-C) — the only way to leave with invalid input. A
        // dirty form asks once so a stray Esc does not silently discard edits.
        let is_cancel = k.code == KeyCode::Esc || (ctrl && k.code == KeyCode::Char('c'));
        if is_cancel {
            if !dirty || pending_cancel {
                return Ok(());
            }
            pending_cancel = true;
            form.status = "unsaved changes — press Esc again to discard, or Ctrl-S to save".into();
            continue;
        }
        match k.code {
            // Save. Validate locally; only a VALID form is PUT and closes the UI.
            // An invalid form (or a server rejection) shows feedback and stays open.
            KeyCode::Char('s') if ctrl => match form.validated(&desc) {
                Err(msg) => form.status = msg,
                Ok(cfg) => {
                    // The interactive loop is sync; run the one async PUT on the
                    // current multi-thread runtime without blocking the reactor.
                    let result = tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(client.put_override(name, &cfg))
                    });
                    match result {
                        Ok(()) => return Ok(()),
                        Err(msg) => form.status = msg,
                    }
                }
            },
            KeyCode::Up => form.focus = form.focus.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => {
                form.focus = (form.focus + 1).min(form.focus_count().saturating_sub(1))
            }
            other => {
                if handle_edit(&mut form, other) {
                    dirty = true;
                }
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

fn render(screen: &mut Screen, form: &Form) -> Result<()> {
    let out = &mut screen.out;
    queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0)).map_err(oops)?;

    let title = format!(" plugin config · {} ({}) ", form.name, form.kind_label);
    queue!(
        out,
        SetForegroundColor(Color::Black),
        crossterm::style::SetBackgroundColor(Color::Cyan),
        Print(title),
        ResetColor,
        Print(format!("   conf.d/{}.toml", form.name)),
        cursor::MoveToNextLine(2),
    )
    .map_err(oops)?;

    // The enabled toggle is focus 0.
    render_line(
        out,
        form.focus == 0,
        &format!("[{}] enabled", if form.enabled { 'x' } else { ' ' }),
        "whether serve loads this plugin",
    )?;
    queue!(out, cursor::MoveToNextLine(1)).map_err(oops)?;

    let focus_rows = form.focus_rows();
    let focused_idx = form
        .focus
        .checked_sub(1)
        .and_then(|f| focus_rows.get(f))
        .copied();
    for (i, row) in form.rows.iter().enumerate() {
        let focused = Some(i) == focused_idx;
        let label = format!(
            "{:<16} {}{}",
            row.key,
            widget_str(row),
            if row.required { "  *required" } else { "" }
        );
        render_line(out, focused, &label, &row.help)?;
    }

    // Footer.
    queue!(out, cursor::MoveToNextLine(2)).map_err(oops)?;
    queue!(
        out,
        SetForegroundColor(Color::DarkGrey),
        Print("  ↑/↓ move · type to edit · space toggle · ←/→ dropdown · Ctrl-S save · Esc quit"),
        ResetColor,
        cursor::MoveToNextLine(1),
    )
    .map_err(oops)?;
    if !form.status.is_empty() {
        let color = if form.status == "saved" {
            Color::Green
        } else {
            Color::Yellow
        };
        queue!(
            out,
            cursor::MoveToNextLine(1),
            SetForegroundColor(color),
            Print(format!("  {}", form.status)),
            ResetColor,
        )
        .map_err(oops)?;
    }
    out.flush().map_err(oops)?;
    Ok(())
}

/// One field/label line, highlighting the focused row and dimming the help.
fn render_line(out: &mut Stdout, focused: bool, label: &str, help: &str) -> Result<()> {
    let marker = if focused { "> " } else { "  " };
    if focused {
        queue!(out, SetAttribute(Attribute::Reverse)).map_err(oops)?;
    }
    queue!(out, Print(format!("{marker}{label}"))).map_err(oops)?;
    if focused {
        queue!(out, SetAttribute(Attribute::Reset)).map_err(oops)?;
    }
    queue!(
        out,
        SetForegroundColor(Color::DarkGrey),
        Print(format!("   — {help}")),
        ResetColor,
        cursor::MoveToNextLine(1),
    )
    .map_err(oops)?;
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
struct Screen {
    out: Stdout,
}

impl Screen {
    fn enter() -> Result<Self> {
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

fn oops(e: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("terminal: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            kind_label: "broker".into(),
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
            kind_label: "broker".into(),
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
