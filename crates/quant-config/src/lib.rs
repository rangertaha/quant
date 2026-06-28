//! # quant-config
//!
//! Loads configuration by **layering** three sources, lowest priority first:
//!
//! 1. built-in [`Config::default`] values,
//! 2. the system file `/etc/quant/config.toml`,
//! 3. the per-user file in the OS config dir (Linux: `~/.config/quant/config.toml`),
//! 4. an explicit file passed on the command line via `-c/--config`.
//!
//! Later layers override earlier ones key-by-key (a deep merge), so a user file
//! can change just one setting without restating the whole config.
//!
//! ## What this crate teaches (Rust)
//! - `serde` with `#[serde(default)]` so missing fields fall back to defaults.
//! - Deep-merging `toml::Value` trees recursively (pattern matching on an enum).
//! - Resolving OS-specific paths with the `directories` crate.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Root configuration. Every field has a default so any layer may be partial.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Base directory for runtime data (DB file, logs, model cache).
    pub data_dir: PathBuf,
    pub surreal: SurrealConfig,
    pub mcp: McpConfig,
    pub llm: LlmConfig,
    pub risk: RiskConfig,
    pub api: ApiConfig,
    pub live: LiveConfig,
    pub nats: NatsConfig,
}

/// Messaging broker for agent communication (NATS / RobustMQ-mq9).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NatsConfig {
    /// Broker URL, e.g. `nats://127.0.0.1:4222`.
    pub url: String,
    /// Subject the agent serves request-reply on.
    pub subject: String,
    /// Subject the server publishes graph/run events to (for monitoring UIs).
    pub events_subject: String,
}

impl Default for NatsConfig {
    fn default() -> Self {
        NatsConfig {
            url: "nats://127.0.0.1:4222".into(),
            subject: "quant.agent.propose".into(),
            events_subject: "quant.events".into(),
        }
    }
}

/// Live-trading gates. Both are off-by-default; API credentials are read from the
/// environment (never the config file) to keep secrets out of version control.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveConfig {
    /// Master switch for the live path. When `false`, `quant live` refuses to run.
    pub enabled: bool,
    /// When `true` (the default), orders are constructed and logged but **never
    /// sent**. Real orders require `enabled = true`, `dry_run = false`, the risk
    /// kill switch off, and credentials present — all four.
    pub dry_run: bool,
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig {
            enabled: false,
            dry_run: true,
        }
    }
}

/// Bind address for the `serve` HTTP API (for a future web/desktop frontend).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ApiConfig {
    pub host: String,
    pub port: u16,
}

impl Default for ApiConfig {
    fn default() -> Self {
        ApiConfig {
            // Loopback by default — don't expose the API to the network unasked.
            host: "127.0.0.1".into(),
            port: 8088,
        }
    }
}

/// Embedded SurrealDB settings. No host/port — the DB runs *in-process*.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SurrealConfig {
    /// On-disk path for the embedded database files.
    pub path: PathBuf,
    /// SurrealDB namespace and database (its two-level logical grouping).
    pub namespace: String,
    pub database: String,
    /// Which embedded key/value backend to use.
    pub backend: SurrealBackend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurrealBackend {
    /// Pure-Rust embedded backend (no native dependency).
    SurrealKv,
    /// RocksDB-backed embedded backend (higher throughput, native build).
    RocksDb,
}

/// MCP wiring. `servers` is keyed by logical name (`"coinbase"`, `"kalshi"`, ...).
/// A user/local layer can **override** any field of any server (e.g. point it at
/// a sandbox binary, disable one, or inject credentials via `env`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct McpConfig {
    pub servers: HashMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    /// Skip this server entirely when `false`.
    pub enabled: bool,
    /// For `Stdio`: the executable to spawn (defaults to the in-repo `mcp-<name>`).
    pub command: String,
    pub args: Vec<String>,
    pub transport: McpTransport,
    /// For `Http` transport: the server URL.
    pub url: Option<String>,
    /// Extra environment for the spawned server (API keys, sandbox flags).
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Stdio,
    Http,
}

/// LLM provider selection. Default is the local, offline Llama backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// `"llama"` (local, default), `"anthropic"`, `"openai"`, ...
    pub provider: String,
    /// Path to a local GGUF model file (for the llama backend).
    pub model_path: Option<PathBuf>,
    /// Remote model id (for remote providers).
    pub model: Option<String>,
    pub temperature: f64,
    pub max_tokens: u32,
}

/// Hard risk limits enforced by the engine before any order is routed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RiskConfig {
    pub max_position_notional: Decimal,
    pub max_order_notional: Decimal,
    /// Reject agent proposals below this confidence.
    pub min_confidence: f64,
    /// When `true`, the engine refuses to place *any* live order.
    pub kill_switch: bool,
}

// --- Defaults -------------------------------------------------------------

impl Default for Config {
    fn default() -> Self {
        Config {
            data_dir: PathBuf::from("data"),
            surreal: SurrealConfig::default(),
            mcp: McpConfig::default(),
            llm: LlmConfig::default(),
            risk: RiskConfig::default(),
            api: ApiConfig::default(),
            live: LiveConfig::default(),
            nats: NatsConfig::default(),
        }
    }
}

impl Default for SurrealConfig {
    fn default() -> Self {
        SurrealConfig {
            path: PathBuf::from("data/quant.db"),
            namespace: "quant".into(),
            database: "quant".into(),
            backend: SurrealBackend::SurrealKv,
        }
    }
}

impl Default for McpServerConfig {
    fn default() -> Self {
        McpServerConfig {
            enabled: true,
            command: String::new(),
            args: Vec::new(),
            transport: McpTransport::Stdio,
            url: None,
            env: HashMap::new(),
        }
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        LlmConfig {
            // Deterministic, offline, no-model default so the agent works out of
            // the box. Set `provider = "ollama"` for a real local Llama model, or
            // `provider = "claude"` for Anthropic (key from $ANTHROPIC_API_KEY).
            provider: "heuristic".into(),
            model_path: None,
            model: None,
            temperature: 0.2,
            max_tokens: 1024,
        }
    }
}

impl Default for RiskConfig {
    fn default() -> Self {
        RiskConfig {
            max_position_notional: Decimal::new(10_000, 0),
            max_order_notional: Decimal::new(1_000, 0),
            min_confidence: 0.6,
            // Safe by default: live trading is OFF until explicitly enabled.
            kill_switch: true,
        }
    }
}

// --- Loading --------------------------------------------------------------

/// Standard config filename inside each config directory.
const FILE_NAME: &str = "config.toml";

impl Config {
    /// Load the layered configuration. `explicit` is the `-c/--config` path, if any.
    pub fn load(explicit: Option<&Path>) -> Result<Config> {
        // Start from defaults rendered as a `toml::Value` tree.
        let mut merged =
            toml::Value::try_from(Config::default()).context("serializing default config")?;

        for path in Self::layer_paths(explicit) {
            if path.exists() {
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("reading config {}", path.display()))?;
                let layer: toml::Value = toml::from_str(&text)
                    .with_context(|| format!("parsing config {}", path.display()))?;
                merge(&mut merged, layer);
                tracing::debug!(path = %path.display(), "merged config layer");
            }
        }

        merged.try_into().context("deserializing merged config")
    }

    /// The candidate file paths, lowest priority first.
    fn layer_paths(explicit: Option<&Path>) -> Vec<PathBuf> {
        let mut paths = vec![PathBuf::from("/etc/quant").join(FILE_NAME)];

        if let Some(dirs) = directories::ProjectDirs::from("", "", "quant") {
            paths.push(dirs.config_dir().join(FILE_NAME));
        }

        if let Some(p) = explicit {
            paths.push(p.to_path_buf());
        }

        paths
    }
}

/// Deep-merge `over` into `base`. Tables merge key-by-key; any other value
/// (string, int, array, ...) is replaced wholesale by the higher layer.
///
/// TEACHES (Rust): pattern matching on a `(enum, enum)` tuple, and that
/// `toml::Value` is itself a recursive enum.
fn merge(base: &mut toml::Value, over: toml::Value) {
    match (base, over) {
        (toml::Value::Table(base_tbl), toml::Value::Table(over_tbl)) => {
            for (key, over_val) in over_tbl {
                match base_tbl.get_mut(&key) {
                    Some(base_val) => merge(base_val, over_val),
                    None => {
                        base_tbl.insert(key, over_val);
                    }
                }
            }
        }
        (base_slot, over_val) => *base_slot = over_val,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe() {
        let cfg = Config::default();
        // Live trading must be disabled out of the box.
        assert!(cfg.risk.kill_switch);
        assert_eq!(cfg.llm.provider, "heuristic");
        assert_eq!(cfg.surreal.namespace, "quant");
    }

    #[test]
    fn higher_layer_overrides_one_key() {
        let mut base = toml::Value::try_from(Config::default()).unwrap();
        let layer: toml::Value = toml::from_str("[llm]\nprovider = \"anthropic\"\n").unwrap();
        merge(&mut base, layer);
        let cfg: Config = base.try_into().unwrap();
        assert_eq!(cfg.llm.provider, "anthropic");
        // Untouched keys keep their defaults.
        assert_eq!(cfg.llm.max_tokens, 1024);
    }
}
