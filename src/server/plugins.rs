//! Plugin configuration — schema, validation, and the `conf.d` store.
//!
//! Realizes the model in [docs/operate/config.md](../../docs/operate/config.md): every plugin
//! declares its config as a [`FieldSpec`] list; values default from the plugin's
//! `conf.d/<name>.toml` drop-in and are overridable via the API. A `Secret`
//! field holds the *name* of an entry in the [`SecretStore`](super::secrets),
//! resolved by name at construction — the credential material lives only in the
//! secret store, never in `conf.d`.
//!
//! This is enforced on the `config` map: [`validate`] rejects any secret-typed
//! key there (`FieldKind::Secret` never `accepts` a config value), and
//! `descriptor_json` echoes only the reference name and a `secretSet` boolean,
//! never material. It is NOT enforced on the `secrets` map, whose values are
//! opaque operator-supplied strings *intended* to be reference names: the store
//! cannot tell a name from a pasted credential, and binding a name whose secret
//! is not set yet is a supported state (surfaced as `requiredUnset`). So
//! "`conf.d` is safe to paste into an issue" holds only when the operator
//! follows the convention of supplying names, not material.
//!
//! This is the first slice: the schema, validation (unknown/typed/enum), and a
//! read/write conf.d store behind `GET/PUT /plugins`. Startup fail-fast wiring,
//! the full precedence chain, and connectivity health are deferred — see
//! docs/planning/desktop-app-plan.md.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::core::{Error, Result};

/// The extension point a plugin implements. Purely descriptive here — it labels
/// the plugin in the UI and groups the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind {
    DataSource,
    /// A news feed source (RSS / Atom / news-site feeds) — a data source of a
    /// different shape than market OHLCV/book data.
    News,
    Broker,
    SignalSource,
    Notifier,
    /// A telemetry egress sink (e.g. InfluxDB) — pushes account/order/metric
    /// series out to an external time-series store.
    Telemetry,
    Strategy,
    RiskCheck,
    Job,
    Indicator,
}

impl PluginKind {
    /// Which direction data flows for this kind — the axis the console and
    /// `plugin list` group by. Ingress brings data in; egress sends it out;
    /// process kinds run inside the engine.
    pub fn direction(self) -> &'static str {
        match self {
            PluginKind::DataSource | PluginKind::News | PluginKind::SignalSource => "ingress",
            PluginKind::Broker | PluginKind::Notifier | PluginKind::Telemetry => "egress",
            PluginKind::Strategy
            | PluginKind::RiskCheck
            | PluginKind::Job
            | PluginKind::Indicator => "process",
        }
    }
}

impl PluginKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PluginKind::DataSource => "data_source",
            PluginKind::News => "news",
            PluginKind::Broker => "broker",
            PluginKind::SignalSource => "signal_source",
            PluginKind::Notifier => "notifier",
            PluginKind::Telemetry => "telemetry",
            PluginKind::Strategy => "strategy",
            PluginKind::RiskCheck => "risk_check",
            PluginKind::Job => "job",
            PluginKind::Indicator => "indicator",
        }
    }
}

/// The type of one config field.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    String,
    /// A multi-line string — Rhai bot source, a JSON blob — the UI renders as a
    /// textarea rather than a single-line input.
    Text,
    Integer,
    Float,
    Boolean,
    /// A list of strings — e.g. a command's selected bot names or tags. The UI
    /// renders a multi-select / tag input.
    StringList,
    Enum(Vec<&'static str>),
    /// A credential reference. The stored value is the *name* of a secret in the
    /// `SecretStore`, never the material.
    Secret,
}

impl FieldKind {
    /// The wire type string the API/UI uses. Integer and Float collapse to
    /// `number` — the distinction only matters for validation.
    fn wire(&self) -> &'static str {
        match self {
            FieldKind::String => "string",
            FieldKind::Text => "text",
            FieldKind::Integer | FieldKind::Float => "number",
            FieldKind::Boolean => "boolean",
            FieldKind::StringList => "list",
            FieldKind::Enum(_) => "enum",
            FieldKind::Secret => "secret",
        }
    }

    fn accepts(&self, v: &Value) -> bool {
        match self {
            FieldKind::String | FieldKind::Text => v.is_string(),
            FieldKind::StringList => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            FieldKind::Integer => v.is_i64() || v.is_u64(),
            FieldKind::Float => v.is_number(),
            FieldKind::Boolean => v.is_boolean(),
            FieldKind::Enum(opts) => v.as_str().map(|s| opts.contains(&s)).unwrap_or(false),
            // Secrets never travel through the `config` map.
            FieldKind::Secret => false,
        }
    }
}

/// One declared config field.
#[derive(Debug, Clone)]
pub struct FieldSpec {
    pub key: &'static str,
    pub kind: FieldKind,
    pub required: bool,
    pub default: Option<Value>,
    pub help: &'static str,
}

impl FieldSpec {
    fn is_secret(&self) -> bool {
        matches!(self.kind, FieldKind::Secret)
    }
}

/// A plugin and its declared config schema. A plugin may fill several roles —
/// a venue is typically both a `DataSource` (ingress) and a `Broker` (egress),
/// sharing one credential config — so `kinds` is a list, the first being primary.
#[derive(Debug, Clone)]
pub struct PluginDescriptor {
    pub name: &'static str,
    pub kinds: &'static [PluginKind],
    pub fields: Vec<FieldSpec>,
}

impl PluginDescriptor {
    fn field(&self, key: &str) -> Option<&FieldSpec> {
        self.fields.iter().find(|f| f.key == key)
    }

    /// The primary (first-declared) kind — used where a single label is needed.
    pub fn primary_kind(&self) -> PluginKind {
        self.kinds
            .first()
            .copied()
            .unwrap_or(PluginKind::DataSource)
    }

    /// The distinct data-flow directions this plugin spans (a data-source+broker
    /// venue spans both `ingress` and `egress`).
    pub fn directions(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for k in self.kinds {
            let d = k.direction();
            if !out.contains(&d) {
                out.push(d);
            }
        }
        out
    }
}

// --- validation ----------------------------------------------------------

/// A configuration rejection, carrying the status code the API surfaces.
#[derive(Debug, PartialEq)]
pub struct ConfigError {
    pub code: &'static str,
    pub message: String,
}

impl ConfigError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        ConfigError {
            code,
            message: message.into(),
        }
    }
}

/// Validate a proposed override against a descriptor.
///
/// Checks, in order: no unknown fields, no secret field in the `config` map
/// (secrets are set by name in `secrets`), correct type, and enum membership.
/// Required-field presence is a startup concern (fail-fast) and is reported by
/// [`descriptor_json`] as `requiredUnset`, not rejected here — a partial edit is
/// allowed to leave a required field for a later call.
pub fn validate(
    desc: &PluginDescriptor,
    config: &BTreeMap<String, Value>,
    secrets: &BTreeMap<String, String>,
) -> std::result::Result<(), ConfigError> {
    for (key, value) in config {
        let Some(field) = desc.field(key) else {
            return Err(ConfigError::new(
                "PLUGIN.UNKNOWN_FIELD",
                format!("{}: unknown field '{key}'", desc.name),
            ));
        };
        if field.is_secret() {
            return Err(ConfigError::new(
                "PLUGIN.BAD_CONFIG",
                format!(
                    "{}: '{key}' is a secret — set it by name in [secrets]",
                    desc.name
                ),
            ));
        }
        if !field.kind.accepts(value) {
            return Err(ConfigError::new(
                "PLUGIN.BAD_CONFIG",
                format!("{}: '{key}' expects {}", desc.name, field.kind.wire()),
            ));
        }
    }

    for key in secrets.keys() {
        match desc.field(key) {
            None => {
                return Err(ConfigError::new(
                    "PLUGIN.UNKNOWN_FIELD",
                    format!("{}: unknown secret field '{key}'", desc.name),
                ))
            }
            Some(field) if !field.is_secret() => {
                return Err(ConfigError::new(
                    "PLUGIN.BAD_CONFIG",
                    format!("{}: '{key}' is not a secret field", desc.name),
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

// --- persisted config (conf.d/<name>.toml) -------------------------------

/// The on-disk shape of `conf.d/<name>.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginConfig {
    #[serde(default)]
    pub plugin: PluginSection,
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
    /// field key → secret name (values live in the `SecretStore`).
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSection {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for PluginSection {
    fn default() -> Self {
        PluginSection { enabled: true }
    }
}

/// Reads and writes the `conf.d/` drop-in directory.
pub struct PluginStore {
    dir: PathBuf,
}

impl PluginStore {
    /// `config_dir` is the platform config directory; drop-ins live in its
    /// `conf.d/` subdirectory (docs/operate/config.md).
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        PluginStore {
            dir: config_dir.as_ref().join("conf.d"),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.toml"))
    }

    /// Reject a name that could escape `conf.d/` when joined into a path.
    ///
    /// Every caller today passes a static registry name (the HTTP layer resolves
    /// `descriptor(&name)` before touching the store), so this never fires — it
    /// is defense-in-depth against a future caller that threads an untrusted
    /// `:name` straight through to `load`/`save`. A bare `[A-Za-z0-9_-]` name
    /// cannot contain `/`, `\`, or `..`.
    fn checked(name: &str) -> Result<()> {
        if valid_plugin_name(name) {
            Ok(())
        } else {
            Err(Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: invalid plugin name '{name}'"
            )))
        }
    }

    /// Load a plugin's saved config, or defaults if it has no drop-in yet. A
    /// malformed file is an error, not a silent default — a typo that reverted a
    /// setting is exactly what must not pass unnoticed.
    pub fn load(&self, name: &str) -> Result<PluginConfig> {
        Self::checked(name)?;
        let path = self.path(name);
        if !path.exists() {
            return Ok(PluginConfig::default());
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| Error::Other(anyhow::anyhow!("read {}: {e}", path.display())))?;
        toml::from_str(&text)
            .map_err(|e| Error::Other(anyhow::anyhow!("parse {}: {e}", path.display())))
    }

    /// Persist a plugin's config to its drop-in, creating `conf.d/` if needed.
    ///
    /// Written atomically — to a `.tmp` sibling, then renamed over the target —
    /// because [`load`](Self::load) hard-errors on malformed TOML: a torn write
    /// from a crash mid-`write` would otherwise brick that plugin's config until
    /// hand-repaired. `rename` within the same directory is atomic, so a reader
    /// sees either the old file or the complete new one, never a partial.
    pub fn save(&self, name: &str, cfg: &PluginConfig) -> Result<()> {
        Self::checked(name)?;
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| Error::Other(anyhow::anyhow!("mkdir {}: {e}", self.dir.display())))?;
        let text = toml::to_string_pretty(cfg)
            .map_err(|e| Error::Other(anyhow::anyhow!("serialize {name}: {e}")))?;
        let path = self.path(name);
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)
            .map_err(|e| Error::Other(anyhow::anyhow!("write {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &path)
            .map_err(|e| Error::Other(anyhow::anyhow!("rename {}: {e}", path.display())))
    }
}

// --- JSON for the API ----------------------------------------------------

/// Render a plugin's effective state for `GET /plugins`.
///
/// `secret_present` reports whether a referenced secret name resolves in the
/// `SecretStore` — so the UI can show a credential is bound without ever seeing
/// it. Secret *values* never appear.
pub fn descriptor_json(
    desc: &PluginDescriptor,
    cfg: &PluginConfig,
    secret_present: impl Fn(&str) -> bool,
) -> Value {
    let fields: Vec<Value> = desc
        .fields
        .iter()
        .map(|f| {
            let mut field = json!({
                "key": f.key,
                "type": f.kind.wire(),
                "required": f.required,
                "help": f.help,
            });
            let obj = field.as_object_mut().expect("object");
            if let FieldKind::Enum(opts) = &f.kind {
                obj.insert("options".into(), json!(opts));
            }
            if f.is_secret() {
                let name = cfg.secrets.get(f.key).cloned();
                let present = name.as_deref().map(&secret_present).unwrap_or(false);
                obj.insert("secretRef".into(), json!(name));
                obj.insert("secretSet".into(), json!(present));
                if f.required && !present {
                    obj.insert("requiredUnset".into(), json!(true));
                }
            } else {
                let value = cfg.config.get(f.key).cloned().or_else(|| f.default.clone());
                obj.insert("value".into(), value.clone().unwrap_or(Value::Null));
                obj.insert("default".into(), f.default.clone().unwrap_or(Value::Null));
                if f.required && value.is_none() {
                    obj.insert("requiredUnset".into(), json!(true));
                }
            }
            field
        })
        .collect();

    json!({
        "name": desc.name,
        "kind": desc.primary_kind().as_str(),
        "kinds": desc.kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
        "enabled": cfg.plugin.enabled,
        "fields": fields,
    })
}

/// Render one field's schema as JSON — key, type, whether it's required, help,
/// default, and (for an enum) its options.
///
/// The shape a UI builds a form control from, WITHOUT any bound config value or
/// secret state: it describes the field, not a stored configuration. Shared by
/// the plugin descriptors and the job-parameter schemas, so a client learns one
/// field format for both.
pub fn field_schema_json(f: &FieldSpec) -> Value {
    let mut field = json!({
        "key": f.key,
        "type": f.kind.wire(),
        "required": f.required,
        "help": f.help,
        "default": f.default.clone().unwrap_or(Value::Null),
    });
    if let FieldKind::Enum(opts) = &f.kind {
        field
            .as_object_mut()
            .expect("object")
            .insert("options".into(), json!(opts));
    }
    field
}

// --- the registry --------------------------------------------------------

/// Every configurable plugin and its schema.
///
/// Hand-written, like [`crate::data::udwf::registry`] — adding a plugin is
/// adding an entry here. (The `inventory`-based discovery in docs/guide/extending.md
/// remains aspirational; a table is the real mechanism today.)
pub fn registry() -> Vec<PluginDescriptor> {
    vec![
        PluginDescriptor {
            name: "coinbase",
            kinds: &[PluginKind::DataSource, PluginKind::Broker],
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("https://api.exchange.coinbase.com")),
                    help: "REST base URL for candles and instruments.",
                },
                FieldSpec {
                    key: "rate_limit_rps",
                    kind: FieldKind::Integer,
                    required: false,
                    default: Some(json!(10)),
                    help: "Client-side request cap, requests per second.",
                },
                FieldSpec {
                    key: "api_key",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the API key (live/broker only).",
                },
                FieldSpec {
                    key: "api_secret",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the API secret.",
                },
                FieldSpec {
                    key: "passphrase",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the API passphrase.",
                },
            ],
        },
        PluginDescriptor {
            name: "kraken",
            kinds: &[PluginKind::DataSource],
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("https://api.kraken.com")),
                    help: "REST base URL.",
                },
                FieldSpec {
                    key: "api_key",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the API key.",
                },
                FieldSpec {
                    key: "api_secret",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the API secret.",
                },
            ],
        },
        PluginDescriptor {
            name: "binance",
            kinds: &[PluginKind::DataSource],
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("https://data-api.binance.vision")),
                    help: "REST base URL for klines and instruments.",
                },
                FieldSpec {
                    key: "rate_limit_rps",
                    kind: FieldKind::Integer,
                    required: false,
                    default: Some(json!(20)),
                    help: "Client-side request cap, requests per second.",
                },
                FieldSpec {
                    key: "api_key",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the API key (live/broker only).",
                },
                FieldSpec {
                    key: "api_secret",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the API secret.",
                },
            ],
        },
        PluginDescriptor {
            name: "polymarket",
            kinds: &[PluginKind::DataSource, PluginKind::Broker],
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("https://clob.polymarket.com")),
                    help: "Polymarket CLOB REST base URL.",
                },
                FieldSpec {
                    key: "api_key",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the CLOB API key (trading only).",
                },
                FieldSpec {
                    key: "api_secret",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the CLOB API secret.",
                },
                FieldSpec {
                    key: "passphrase",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the CLOB API passphrase.",
                },
                FieldSpec {
                    key: "address",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the funder/proxy wallet address.",
                },
            ],
        },
        PluginDescriptor {
            name: "kalshi",
            kinds: &[PluginKind::DataSource],
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("https://api.elections.kalshi.com")),
                    help: "Kalshi REST base URL (the websocket book feed is fixed).",
                },
                FieldSpec {
                    key: "api_key_id",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the Kalshi API key id (RSA signing).",
                },
                FieldSpec {
                    key: "private_key",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the RSA private key (PEM).",
                },
            ],
        },
        PluginDescriptor {
            name: "massive",
            kinds: &[PluginKind::DataSource],
            fields: vec![
                FieldSpec {
                    key: "base_url",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("https://api.polygon.io")),
                    help: "Polygon.io REST base URL (the 'massive' aggregator).",
                },
                FieldSpec {
                    key: "api_key",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the Polygon.io API key (bearer).",
                },
            ],
        },
        PluginDescriptor {
            name: "news",
            kinds: &[PluginKind::News],
            fields: vec![
                FieldSpec {
                    key: "feeds",
                    kind: FieldKind::StringList,
                    required: false,
                    default: None,
                    help: "RSS / Atom feed URLs and news-site article URLs to crawl.",
                },
                FieldSpec {
                    key: "poll_secs",
                    kind: FieldKind::Integer,
                    required: false,
                    default: Some(json!(300)),
                    help: "How often to poll each feed, in seconds.",
                },
            ],
        },
        PluginDescriptor {
            name: "webhook",
            kinds: &[PluginKind::Notifier],
            fields: vec![
                FieldSpec {
                    key: "url",
                    kind: FieldKind::String,
                    required: true,
                    default: None,
                    help: "Endpoint to POST notifications to.",
                },
                FieldSpec {
                    key: "threshold",
                    // Must match `Severity::from_str` (core/status.rs) exactly:
                    // "warning" is not a valid severity ("warn" is), and
                    // "error" was missing entirely — either would reject the
                    // value once this stored config is actually consumed by a
                    // notifier instance (that wiring is a documented follow-up
                    // in plugins/egress/notifier/mod.rs), including the
                    // descriptor's own default.
                    kind: FieldKind::Enum(vec!["info", "warn", "error", "critical"]),
                    required: false,
                    default: Some(json!("warn")),
                    help: "Minimum severity to deliver.",
                },
            ],
        },
        PluginDescriptor {
            name: "influxdb",
            kinds: &[PluginKind::Telemetry],
            fields: vec![
                FieldSpec {
                    key: "enabled",
                    kind: FieldKind::Boolean,
                    required: false,
                    default: Some(json!(false)),
                    help: "Mirror live telemetry (account, orders, metrics) to InfluxDB.",
                },
                FieldSpec {
                    key: "url",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("http://localhost:8086")),
                    help: "InfluxDB v2 server root.",
                },
                FieldSpec {
                    key: "org",
                    kind: FieldKind::String,
                    required: false,
                    default: None,
                    help: "The InfluxDB v2 organization.",
                },
                FieldSpec {
                    key: "bucket",
                    kind: FieldKind::String,
                    required: false,
                    default: Some(json!("quant")),
                    help: "Bucket telemetry is written to.",
                },
                FieldSpec {
                    key: "token",
                    kind: FieldKind::Secret,
                    required: false,
                    default: None,
                    help: "Secret name for the write token (also QUANT_INFLUXDB_TOKEN).",
                },
            ],
        },
    ]
}

/// Look up one descriptor by exact name.
pub fn descriptor(name: &str) -> Option<PluginDescriptor> {
    registry().into_iter().find(|d| d.name == name)
}

/// Resolve the schema for a plugin **instance key**: an exact type name
/// (`coinbase`, the singleton instance) or `<type>.<instance>` (a named instance,
/// e.g. `coinbase.backup`). The schema always comes from the *type* — a second
/// Coinbase feed validates against the Coinbase schema — while storage keys by
/// the full instance key. This is the config prerequisite for running multiple
/// instances of one plugin type (task #35).
pub fn resolve_descriptor(instance_key: &str) -> Option<PluginDescriptor> {
    descriptor(instance_key).or_else(|| {
        instance_key
            .split_once('.')
            .and_then(|(ty, _)| descriptor(ty))
    })
}

/// The type portion of an instance key (`coinbase.backup` → `coinbase`); an
/// exact type name returns itself.
pub fn instance_type(instance_key: &str) -> &str {
    instance_key
        .split_once('.')
        .map(|(ty, _)| ty)
        .unwrap_or(instance_key)
}

/// Whether `name` is a valid plugin / instance key. A `.` separates an instance
/// (`coinbase.backup`), but a leading/trailing dot or a `..` segment is refused,
/// and the allowlist is `[A-Za-z0-9_.-]` — which also excludes `/`, `:`, and
/// whitespace. This is the ONE gate every storage path (the `conf.d` filesystem
/// store AND the SurrealDB override store) must run so a name can never escape
/// its directory or produce a record id that reads back differently than it was
/// written.
pub fn valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn coinbase() -> PluginDescriptor {
        descriptor("coinbase").unwrap()
    }

    #[test]
    fn registry_names_are_unique() {
        let mut names: Vec<_> = registry().iter().map(|d| d.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len(), "duplicate plugin name in registry");
    }

    #[test]
    fn plugin_name_allows_instance_keys_but_blocks_traversal() {
        // Singletons and instance keys are accepted.
        assert!(PluginStore::checked("coinbase").is_ok());
        assert!(PluginStore::checked("coinbase.backup").is_ok());
        assert!(PluginStore::checked("influxdb.prod-2").is_ok());
        // Path-traversal shapes are rejected.
        for bad in [
            "",
            ".hidden",
            "trailing.",
            "a..b",
            "../etc",
            "a/b",
            "..",
            ".",
        ] {
            assert!(PluginStore::checked(bad).is_err(), "must reject '{bad}'");
        }
    }

    #[test]
    fn instance_keys_resolve_to_the_type_schema() {
        // An exact type name resolves to itself.
        assert_eq!(resolve_descriptor("coinbase").unwrap().name, "coinbase");
        // A named instance resolves to the TYPE's schema (a second Coinbase feed
        // validates against the Coinbase fields).
        let d = resolve_descriptor("coinbase.backup").expect("instance resolves to type");
        assert_eq!(d.name, "coinbase");
        assert_eq!(instance_type("coinbase.backup"), "coinbase");
        assert_eq!(instance_type("coinbase"), "coinbase");
        // An unknown type — even with an instance suffix — is still unknown.
        assert!(resolve_descriptor("nosuch.instance").is_none());
        assert!(resolve_descriptor("nosuch").is_none());
    }

    #[test]
    fn unknown_field_is_rejected() {
        let mut cfg = BTreeMap::new();
        cfg.insert("nope".to_string(), json!(1));
        let err = validate(&coinbase(), &cfg, &BTreeMap::new()).unwrap_err();
        assert_eq!(err.code, "PLUGIN.UNKNOWN_FIELD");
    }

    #[test]
    fn wrong_type_is_bad_config() {
        let mut cfg = BTreeMap::new();
        cfg.insert("rate_limit_rps".to_string(), json!("ten"));
        let err = validate(&coinbase(), &cfg, &BTreeMap::new()).unwrap_err();
        assert_eq!(err.code, "PLUGIN.BAD_CONFIG");
    }

    #[test]
    fn a_secret_field_cannot_be_set_through_config() {
        let mut cfg = BTreeMap::new();
        cfg.insert("api_key".to_string(), json!("plaintext-would-leak"));
        let err = validate(&coinbase(), &cfg, &BTreeMap::new()).unwrap_err();
        assert_eq!(err.code, "PLUGIN.BAD_CONFIG");
    }

    #[test]
    fn a_non_secret_field_cannot_be_set_through_secrets() {
        let mut secrets = BTreeMap::new();
        secrets.insert("base_url".to_string(), "some.name".to_string());
        let err = validate(&coinbase(), &BTreeMap::new(), &secrets).unwrap_err();
        assert_eq!(err.code, "PLUGIN.BAD_CONFIG");
    }

    #[test]
    fn enum_membership_is_enforced() {
        let webhook = descriptor("webhook").unwrap();
        let mut cfg = BTreeMap::new();
        cfg.insert("threshold".to_string(), json!("loud"));
        assert_eq!(
            validate(&webhook, &cfg, &BTreeMap::new()).unwrap_err().code,
            "PLUGIN.BAD_CONFIG"
        );
        cfg.insert("threshold".to_string(), json!("critical"));
        assert!(validate(&webhook, &cfg, &BTreeMap::new()).is_ok());
    }

    /// Regression test: the webhook notifier's `threshold` enum/default used
    /// to be `["info", "warning", "critical"]` / `"warning"` — "warning" is not
    /// a valid `Severity` ("warn" is), "error" was missing entirely, and the
    /// descriptor's OWN default wasn't even a value it would accept. Every
    /// enum choice, and the default, must parse as a real `Severity` — this
    /// stored config is read through that exact parser once the (currently
    /// unwired) notifier-instantiation follow-up lands.
    #[test]
    fn threshold_enum_and_default_match_severity_from_str() {
        use crate::core::Severity;
        use std::str::FromStr;

        let webhook = descriptor("webhook").unwrap();
        let threshold = webhook.field("threshold").unwrap();
        let FieldKind::Enum(choices) = &threshold.kind else {
            panic!("threshold must be an enum field");
        };
        for choice in choices {
            assert!(
                Severity::from_str(choice).is_ok(),
                "{choice:?} must be a real Severity"
            );
        }
        let default = threshold.default.as_ref().unwrap().as_str().unwrap();
        assert!(
            Severity::from_str(default).is_ok(),
            "the descriptor's own default {default:?} must itself be a valid Severity"
        );
    }

    #[test]
    fn valid_override_passes() {
        let mut cfg = BTreeMap::new();
        cfg.insert("base_url".to_string(), json!("https://example.test"));
        cfg.insert("rate_limit_rps".to_string(), json!(5));
        let mut secrets = BTreeMap::new();
        secrets.insert("api_key".to_string(), "coinbase.live.key".to_string());
        assert!(validate(&coinbase(), &cfg, &secrets).is_ok());
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let store = PluginStore::new(dir.path());
        let mut cfg = PluginConfig::default();
        cfg.plugin.enabled = false;
        cfg.config
            .insert("base_url".to_string(), json!("https://example.test"));
        cfg.secrets
            .insert("api_key".to_string(), "coinbase.live.key".to_string());
        store.save("coinbase", &cfg).unwrap();

        let back = store.load("coinbase").unwrap();
        assert!(!back.plugin.enabled);
        assert_eq!(
            back.config.get("base_url").unwrap(),
            &json!("https://example.test")
        );
        assert_eq!(back.secrets.get("api_key").unwrap(), "coinbase.live.key");
    }

    #[test]
    fn loading_an_absent_plugin_yields_enabled_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let store = PluginStore::new(dir.path());
        let cfg = store.load("coinbase").unwrap();
        assert!(cfg.plugin.enabled);
        assert!(cfg.config.is_empty());
    }

    /// Defense-in-depth: a name that could escape `conf.d/` is refused, so a
    /// future caller wiring an untrusted `:name` through cannot traverse.
    #[test]
    fn a_name_that_could_traverse_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = PluginStore::new(dir.path());
        // Traversal shapes stay refused (note: `foo.bar` is now a valid instance
        // key, so it is NOT in this list — a single interior dot is allowed).
        for bad in ["../evil", "a/b", "..", ".hidden", "trailing.", "a..b", ""] {
            assert!(store.load(bad).is_err(), "load must reject {bad:?}");
            assert!(
                store.save(bad, &PluginConfig::default()).is_err(),
                "save must reject {bad:?}"
            );
        }
        // A normal registry name and a dotted instance key both load fine.
        assert!(store.load("coinbase").is_ok());
        assert!(store.load("coinbase.backup").is_ok());
    }

    #[test]
    fn json_hides_secret_values_and_shows_binding() {
        let mut cfg = PluginConfig::default();
        cfg.secrets
            .insert("api_key".to_string(), "coinbase.live.key".to_string());
        let present = |name: &str| name == "coinbase.live.key";
        let v = descriptor_json(&coinbase(), &cfg, present);

        let fields = v["fields"].as_array().unwrap();
        let api_key = fields.iter().find(|f| f["key"] == "api_key").unwrap();
        assert_eq!(api_key["type"], "secret");
        assert_eq!(api_key["secretRef"], "coinbase.live.key");
        assert_eq!(api_key["secretSet"], true);
        // No value/default keys carry secret material.
        assert!(api_key.get("value").is_none());

        let base = fields.iter().find(|f| f["key"] == "base_url").unwrap();
        assert_eq!(base["value"], "https://api.exchange.coinbase.com");
    }
}
