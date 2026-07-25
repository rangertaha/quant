//! Top-level configuration: `config.toml`.
//!
//! One file for the process-level surfaces. **Consumed today:** `[storage]` (the
//! object-store backend), honored on EVERY catalogue path — the CLI commands
//! (`backfill`/`test`/`paper`/`bars`), `serve`'s HTTP read/query routes, and
//! `serve`'s background jobs (`backfill`/`verify`/`reconcile` in
//! `server/jobs/data.rs`) all build their catalogue via `Catalog::with_storage`,
//! so a cloud backend reads and writes the same store (no split brain). A local
//! backend delegates to `Catalog::new` (identical layout), so the zero-config
//! path is unchanged. Run *results* (`RunStore`) remain local by design. Also
//! consumed: `[observability]` (logging + metrics), `[state]` (when
//! `enabled`, `serve` opens the durable event store, replays + verifies it on
//! boot, and records the money path forward — see `store`), and `[routing]`
//! (per-symbol venue load-balancing, applied to the live `BrokerRouter` — see
//! `engine::routing`; empty by default, so every order goes to its own venue),
//! and `[influxdb]` (when `enabled`, `serve` mirrors live telemetry — account
//! numbers, orders, money-path metrics — into an InfluxDB v2 bucket, best-effort
//! off the hot path; the token is read from `QUANT_INFLUXDB_TOKEN`), and
//! `[entity]` (type definitions seeded — idempotently upserted — into the
//! entity store on boot, so a fresh server has schema types without a manual
//! API call). `[data].dir` and `[account]` are parsed and validated but **not yet wired** —
//! reserved for their phases (the data dir is currently resolved from the
//! `--data-dir` flag / `QUANT_DATA_DIR`, not this file). The plugin `conf.d`
//! drop-ins (`server/plugins.rs`) stay as they are. See
//! `docs/planning/data-platform.md` and `docs/operate/config.md`.
//!
//! **Precedence** (lowest to highest): built-in defaults ⊕ the file ⊕
//! environment overrides (the `apply_env` layer — `QUANT_DATA_DIR` and friends).
//! CLI flags apply last, in `main.rs`, since they are parsed there. A missing
//! file is not an error — defaults stand, so the zero-config local run is
//! unchanged.
//!
//! One deliberate exception: the tracing filter. `[observability].log_level`
//! from the file wins over the `QUANT_LOG` environment variable (which itself
//! wins over the `quant=info` default) — `QUANT_LOG` is tracing's own env layer,
//! not part of `apply_env`, so an operator who pins `log_level` in the file is
//! not silently overridden by a stray `QUANT_LOG` in the shell. See
//! `ObservabilityConfig::log_level`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::core::{Error, Result};

/// The whole configuration, as parsed from `config.toml` (every section
/// optional; `#[serde(default)]` fills the rest with the defaults below).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub data: DataConfig,
    pub storage: StorageConfig,
    pub state: StateConfig,
    pub account: AccountConfig,
    pub observability: ObservabilityConfig,
    pub notifier: NotifierConfig,
    pub routing: RoutingConfig,
    pub influxdb: InfluxDbConfig,
    pub entity: EntityConfig,
    pub risk: RiskConfig,
}

/// Portfolio risk limits for the LIVE gate.
///
/// These exist because the live gate previously had no knob at all: it always
/// used the built-in 30% concentration cap, while a single-strategy backtest
/// relaxes that cap to 100% (a lone strategy deploying its whole allocation is
/// not the failure the portfolio cap exists to catch). The consequence was a
/// trap — a bot given a sleeve above 30% backtests fully invested, and live
/// every one of its orders is REJECTED (the check rejects, it does not clip),
/// so the bot never takes a position at all.
///
/// Setting these makes the difference an explicit operator decision instead of
/// a silent asymmetry. Defaults are the previous built-in live values, so an
/// existing deployment is unchanged.
///
/// TOML: `[risk]` with `max_concentration`, `max_daily_loss`,
/// `max_orders_per_second`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RiskConfig {
    /// Max fraction of equity in ONE instrument, across every bot (0.30 = 30%).
    /// Raise it when running a single strategy whose sleeve exceeds it.
    pub max_concentration: f64,
    /// Max fraction of the day's starting equity that may be lost before the
    /// gate halts opening orders (0.05 = 5%).
    pub max_daily_loss: f64,
    /// Max orders admitted per second, across every bot.
    pub max_orders_per_second: u32,
}

impl Default for RiskConfig {
    fn default() -> Self {
        // The engine's own defaults — changing them here would silently change
        // every existing deployment's risk posture.
        let d = crate::engine::GateLimits::default();
        RiskConfig {
            max_concentration: d.max_concentration.try_into().unwrap_or(0.30),
            max_daily_loss: d.max_daily_loss.try_into().unwrap_or(0.05),
            max_orders_per_second: d.max_orders_per_second,
        }
    }
}

impl RiskConfig {
    /// The engine limits these settings describe. A non-finite or negative
    /// value falls back to the built-in default rather than disabling a check.
    pub fn limits(&self) -> crate::engine::GateLimits {
        let d = crate::engine::GateLimits::default();
        let frac = |v: f64, fallback| {
            if v.is_finite() && v > 0.0 {
                rust_decimal::Decimal::try_from(v).unwrap_or(fallback)
            } else {
                fallback
            }
        };
        crate::engine::GateLimits {
            max_concentration: frac(self.max_concentration, d.max_concentration),
            max_daily_loss: frac(self.max_daily_loss, d.max_daily_loss),
            max_orders_per_second: if self.max_orders_per_second > 0 {
                self.max_orders_per_second
            } else {
                d.max_orders_per_second
            },
        }
    }
}

/// Entity/profile **types** to seed into the store on startup — so a fresh
/// server (or a test environment) has schema types available immediately,
/// without a manual API call. Each `[[entity.types]]` is a full type
/// definition; seeding is idempotent (an upsert), so editing config and
/// restarting updates the type in place and never duplicates it. Only the
/// schema is seeded — never records. Off by default (no types).
///
/// TOML:
/// ```toml
/// [[entity.types]]
/// name = "position"
/// kind = "asset"           # group | person | place | thing | asset
///
/// [[entity.types.properties]]
/// key = "symbol"
/// label = "Symbol"
/// type = { kind = "text" }   # text | number | date | bool | enum | reference
/// required = true
///
/// [[entity.types.properties]]
/// key = "qty"
/// label = "Quantity"
/// type = { kind = "number" }
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EntityConfig {
    /// Type definitions upserted into the entity store on startup.
    pub types: Vec<crate::store::entity::TypeDef>,
}

/// InfluxDB v2 connection, shared by the egress telemetry sink and the ingress
/// query client. Off by default. When `enabled`, `serve` mirrors live telemetry
/// (account numbers, orders, money-path metrics) into the `bucket`. The write /
/// query token is read by name from `QUANT_INFLUXDB_TOKEN` — NEVER from this
/// file, which is safe to paste into an issue.
///
/// TOML: `[influxdb]` with `enabled = true`, `url`, `org`, `bucket`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InfluxDbConfig {
    /// Enable the egress telemetry export in `serve`.
    pub enabled: bool,
    /// Server root, e.g. `http://localhost:8086`.
    pub url: String,
    /// The v2 organization.
    pub org: String,
    /// The bucket telemetry is written to (and the default ingress query bucket).
    pub bucket: String,
}

impl Default for InfluxDbConfig {
    fn default() -> Self {
        InfluxDbConfig {
            enabled: false,
            url: "http://localhost:8086".into(),
            org: String::new(),
            bucket: "quant".into(),
        }
    }
}

impl InfluxDbConfig {
    /// The write/query token, read by name from the environment (never stored in
    /// config). `None` when unset — the caller then keeps telemetry disabled
    /// rather than authenticating with an empty token.
    pub fn token() -> Option<String> {
        std::env::var("QUANT_INFLUXDB_TOKEN")
            .ok()
            .filter(|t| !t.is_empty())
    }
}

/// Order-routing / venue load-balancing. Empty by default: every order goes to
/// the broker for its own venue (the single-venue path). Each `[[routing.route]]`
/// makes one symbol's orders load-balance across `venues` by the named `policy`
/// (`round-robin` default, or `weighted`/`lowest-cost`/`best-price`). The policy
/// and eligible venues come from THIS operator config, never strategy code, so a
/// bot still cannot choose its own venue. `weights` configures the `weighted`
/// policy (per-venue, global across routes). A route referencing a venue with no
/// registered broker simply fails over to the next eligible one at submit time.
///
/// TOML:
/// ```toml
/// [[routing.route]]
/// symbol = "BTC-USD"
/// policy = "weighted"
/// venues = ["coinbase", "kraken"]
/// [routing.weights]
/// coinbase = 3
/// kraken = 1
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoutingConfig {
    /// One entry per symbol whose orders load-balance across venues.
    pub route: Vec<RouteConfig>,
    /// Per-venue weights for the `weighted` policy, keyed by venue name.
    pub weights: std::collections::BTreeMap<String, u32>,
}

/// A single symbol's load-balancing route.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteConfig {
    /// The symbol whose orders this route load-balances, e.g. `"BTC-USD"`.
    pub symbol: String,
    /// The routing policy name (default `round-robin`).
    #[serde(default = "default_routing_policy")]
    pub policy: String,
    /// The venues the policy may choose among, by venue name.
    pub venues: Vec<String>,
}

fn default_routing_policy() -> String {
    "round-robin".into()
}

/// Metrics + logging, off by default so a plain run stays quiet.
///
/// `log_level` drives the tracing filter (precedence: this > the `QUANT_LOG`
/// environment variable > the built-in `quant=info` default). `metrics` enables
/// the engine's money-path counters (orders proposed/approved/rejected-by-code,
/// fills); `serve` then installs a Prometheus recorder and exposes them at an
/// authenticated `GET /metrics`. When `metrics` is false the counters are never
/// touched.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ObservabilityConfig {
    /// A `tracing_subscriber::EnvFilter` directive, e.g. `"quant=debug,info"`,
    /// or a bare level (`"debug"`, expanded to `quant=debug`). `None` falls back
    /// to `QUANT_LOG`, then the default. The `--log-level` CLI flag wins over
    /// all of them.
    pub log_level: Option<String>,
    /// Enable the engine metrics counters.
    pub metrics: bool,
    /// Central log file. Every command and the server append here — one place to
    /// read when troubleshooting, with timestamps and targets that the terminal
    /// output omits. `None` uses `<data_dir>/logs/quant.log`; set
    /// `log_file = ""` to disable file logging entirely.
    pub log_file: Option<String>,
}

/// Alert routing, off by default. When `enabled`, the supervisor pushes gate
/// rejections at or above `threshold` (`info`|`warn`|`error`|`critical`) onto a
/// notification bus — a log notifier always, plus a webhook notifier when the
/// `QUANT_NOTIFIER_WEBHOOK` env var holds a POST URL (read by name, never stored
/// in this file, so a Slack/Discord webhook token stays out of `config.toml`).
///
/// The default threshold is `critical`: every gate rejection is at least
/// `Error` severity (a routine `RISK.RATE_LIMIT` or `RISK.GLOBAL_CONCENTRATION`
/// included), so an `error` default would page on ordinary throttling — an alert
/// storm. `critical` pages only the account-level halts (`DAILY_LOSS_HALT`,
/// `KILL_SWITCH`, `UNVALUABLE_MARK`); lower it to `error` for verbose alerting.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifierConfig {
    pub enabled: bool,
    pub threshold: String,
}

impl Default for NotifierConfig {
    fn default() -> Self {
        NotifierConfig {
            enabled: false,
            threshold: "critical".into(),
        }
    }
}

/// The durable event store (`state.db`). Off by default: `serve`/`paper` persist
/// via `RunStore`, and `enabled = true` additionally opens this append-only event
/// log, replays + integrity-verifies it on boot, and records the money path
/// (orders submitted/filled/rejected) forward. `sqlite` is the default backend
/// and needs no services; `postgres` requires the `postgres` build feature and a
/// reachable server, selected here at runtime — mirroring `[storage]`.
///
/// TOML: `[state]` with `enabled = true`, `backend = "sqlite"|"postgres"`, and
/// the backend's own field (`path` / `url`).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase", deny_unknown_fields)]
pub enum StateConfig {
    /// Single-file SQLite. `path` defaults to `<data_dir>/state.db` when omitted.
    Sqlite {
        #[serde(default)]
        enabled: bool,
        #[serde(default)]
        path: Option<PathBuf>,
    },
    /// PostgreSQL (requires the `postgres` feature). Credentials live in the URL
    /// or the server's own auth — never elsewhere in this file.
    Postgres {
        #[serde(default)]
        enabled: bool,
        url: String,
    },
}

impl Default for StateConfig {
    fn default() -> Self {
        StateConfig::Sqlite {
            enabled: false,
            path: None,
        }
    }
}

impl StateConfig {
    /// Whether the event store should be wired into the live path. When false
    /// (the default), the backend selection is inert — nothing opens `state.db`.
    pub fn enabled(&self) -> bool {
        match self {
            StateConfig::Sqlite { enabled, .. } | StateConfig::Postgres { enabled, .. } => *enabled,
        }
    }
}

/// Account-level settings. Today just the reporting currency; multi-currency
/// valuation (per-currency balances + an FX source) lands with the Forex phase
/// (docs/planning/multi-asset.md), at which point this drives equity conversion.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccountConfig {
    /// Base / reporting currency for account equity across instruments.
    pub base_currency: String,
}

impl Default for AccountConfig {
    fn default() -> Self {
        AccountConfig {
            base_currency: "USD".into(),
        }
    }
}

/// Where the catalogue and state live on the local machine.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DataConfig {
    /// Intended override for the platform data dir. **Not yet consumed** — the
    /// data dir is resolved from `--data-dir` / `QUANT_DATA_DIR` today; wiring
    /// this in (below the flag/env in precedence) is a follow-up.
    pub dir: Option<PathBuf>,
}

/// The object-storage backend the catalogue and plugins write through. `local`
/// is the default and needs no services; `s3`/`gcs` require the `aws`/`gcp`
/// build features and are selected here at runtime.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase", deny_unknown_fields)]
pub enum StorageConfig {
    /// Local filesystem. `path` defaults to the data dir when omitted.
    Local {
        #[serde(default)]
        path: Option<PathBuf>,
    },
    /// AWS S3 (requires the `aws` feature). Credentials resolve from the
    /// environment / instance role, never from this file.
    S3 {
        bucket: String,
        #[serde(default)]
        region: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default)]
        endpoint: Option<String>,
    },
    /// Google Cloud Storage (requires the `gcp` feature).
    Gcs {
        bucket: String,
        #[serde(default)]
        prefix: Option<String>,
    },
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig::Local { path: None }
    }
}

impl Config {
    /// Load configuration, applying the precedence chain.
    ///
    /// The file is looked up at, in order: `explicit` (a `--config` flag),
    /// `$QUANT_CONFIG`, then `<config_dir>/config.toml`. A missing file yields
    /// the defaults. Environment overrides are applied last.
    pub fn load(explicit: Option<&Path>, config_dir: &Path) -> Result<Self> {
        let path = explicit
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("QUANT_CONFIG").map(PathBuf::from))
            .unwrap_or_else(|| config_dir.join("config.toml"));

        let mut cfg = if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            toml::from_str(&text)
                .map_err(|e| Error::Other(anyhow::anyhow!("config {}: {e}", path.display())))?
        } else {
            Config::default()
        };
        cfg.apply_env();
        Ok(cfg)
    }

    /// Environment overrides for the most operational knobs, so a deployment can
    /// set them without a file. Keeps the surface tiny on purpose.
    fn apply_env(&mut self) {
        if let Some(dir) = std::env::var_os("QUANT_DATA_DIR") {
            self.data.dir = Some(PathBuf::from(dir));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(None, dir.path()).unwrap();
        assert!(cfg.data.dir.is_none());
        assert!(matches!(cfg.storage, StorageConfig::Local { path: None }));
    }

    #[test]
    fn parses_local_and_s3() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [data]
            dir = "/srv/quant"
            [storage]
            backend = "s3"
            bucket = "my-bars"
            region = "us-east-1"
            prefix = "catalog"
            "#,
        )
        .unwrap();
        let cfg = Config::load(Some(&f), dir.path()).unwrap();
        assert_eq!(cfg.data.dir.as_deref(), Some(Path::new("/srv/quant")));
        match cfg.storage {
            StorageConfig::S3 {
                bucket,
                region,
                prefix,
                ..
            } => {
                assert_eq!(bucket, "my-bars");
                assert_eq!(region.as_deref(), Some("us-east-1"));
                assert_eq!(prefix.as_deref(), Some("catalog"));
            }
            other => panic!("expected S3, got {other:?}"),
        }
    }

    /// `[risk]` must default to the engine's own live limits (so an existing
    /// deployment's risk posture is unchanged), parse an operator's overrides,
    /// and refuse to DISABLE a check through a nonsense value.
    #[test]
    fn risk_limits_default_to_the_engine_and_parse_overrides() {
        use crate::engine::GateLimits;
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(None, dir.path()).unwrap();
        assert_eq!(
            cfg.risk.limits(),
            GateLimits::default(),
            "an absent [risk] must not change anything"
        );

        // An operator running ONE strategy with a 0.5 sleeve raises the cap —
        // the trap this section exists to escape.
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [risk]
            max_concentration = 0.60
            max_orders_per_second = 25
            "#,
        )
        .unwrap();
        let limits = Config::load(Some(&f), dir.path()).unwrap().risk.limits();
        assert_eq!(
            limits.max_concentration,
            rust_decimal::Decimal::try_from(0.60).unwrap()
        );
        assert_eq!(limits.max_orders_per_second, 25);
        assert_eq!(
            limits.max_daily_loss,
            GateLimits::default().max_daily_loss,
            "an unset field keeps the engine default"
        );

        // A nonsense value falls back rather than DISABLING a check — a zero or
        // negative cap must never read as "no limit".
        std::fs::write(
            &f,
            r#"
            [risk]
            max_concentration = 0.0
            max_daily_loss = -1.0
            max_orders_per_second = 0
            "#,
        )
        .unwrap();
        assert_eq!(
            Config::load(Some(&f), dir.path()).unwrap().risk.limits(),
            GateLimits::default(),
            "a nonsense value falls back to the default, it does not disable the check"
        );
    }

    #[test]
    fn entity_types_default_empty_and_parse_from_config() {
        use crate::store::entity::{EntityKind, PropType};
        // Default: no seed types.
        let dir = tempfile::tempdir().unwrap();
        assert!(Config::load(None, dir.path())
            .unwrap()
            .entity
            .types
            .is_empty());

        // A full type definition parses into a TypeDef ready for define_type.
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [[entity.types]]
            name = "position"
            kind = "asset"

            [[entity.types.properties]]
            key = "symbol"
            label = "Symbol"
            type = { kind = "text" }
            required = true

            [[entity.types.properties]]
            key = "side"
            label = "Side"
            type = { kind = "enum", options = ["long", "short"] }
            "#,
        )
        .unwrap();
        let cfg = Config::load(Some(&f), dir.path()).unwrap();
        assert_eq!(cfg.entity.types.len(), 1);
        let t = &cfg.entity.types[0];
        assert_eq!(t.name, "position");
        assert_eq!(t.kind, EntityKind::Asset);
        assert_eq!(t.properties.len(), 2);
        assert_eq!(t.properties[0].key, "symbol");
        assert!(t.properties[0].required);
        assert!(matches!(t.properties[0].ptype, PropType::Text));
        assert!(matches!(
            &t.properties[1].ptype,
            PropType::Enum { options } if options == &["long".to_string(), "short".to_string()]
        ));
    }

    #[test]
    fn state_defaults_to_sqlite_and_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(None, dir.path()).unwrap();
        assert!(matches!(
            cfg.state,
            StateConfig::Sqlite {
                enabled: false,
                path: None
            }
        ));
        // Off by default — nothing opens state.db on a zero-config run.
        assert!(!cfg.state.enabled());
    }

    #[test]
    fn parses_postgres_state_backend() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [state]
            backend = "postgres"
            url = "postgres://quant@db/quant"
            "#,
        )
        .unwrap();
        let cfg = Config::load(Some(&f), dir.path()).unwrap();
        match cfg.state {
            StateConfig::Postgres { url, enabled } => {
                assert_eq!(url, "postgres://quant@db/quant");
                assert!(
                    !enabled,
                    "enabled defaults to false even when a backend is set"
                );
            }
            other => panic!("expected Postgres, got {other:?}"),
        }
    }

    #[test]
    fn state_enabled_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [state]
            enabled = true
            backend = "sqlite"
            "#,
        )
        .unwrap();
        let cfg = Config::load(Some(&f), dir.path()).unwrap();
        assert!(cfg.state.enabled());
        assert!(matches!(
            cfg.state,
            StateConfig::Sqlite {
                enabled: true,
                path: None
            }
        ));
    }

    #[test]
    fn observability_defaults_to_off() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(None, dir.path()).unwrap();
        assert!(cfg.observability.log_level.is_none());
        assert!(!cfg.observability.metrics);
    }

    #[test]
    fn parses_observability_section() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [observability]
            log_level = "quant=debug"
            metrics = true
            "#,
        )
        .unwrap();
        let cfg = Config::load(Some(&f), dir.path()).unwrap();
        assert_eq!(cfg.observability.log_level.as_deref(), Some("quant=debug"));
        assert!(cfg.observability.metrics);
    }

    #[test]
    fn routing_defaults_to_empty() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(None, dir.path()).unwrap();
        assert!(cfg.routing.route.is_empty());
        assert!(cfg.routing.weights.is_empty());
    }

    #[test]
    fn parses_a_routing_section() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [[routing.route]]
            symbol = "BTC-USD"
            policy = "weighted"
            venues = ["coinbase", "kraken"]

            [[routing.route]]
            symbol = "ETH-USD"
            venues = ["coinbase", "kraken"]

            [routing.weights]
            coinbase = 3
            kraken = 1
            "#,
        )
        .unwrap();
        let cfg = Config::load(Some(&f), dir.path()).unwrap();
        assert_eq!(cfg.routing.route.len(), 2);
        assert_eq!(cfg.routing.route[0].symbol, "BTC-USD");
        assert_eq!(cfg.routing.route[0].policy, "weighted");
        assert_eq!(cfg.routing.route[0].venues, vec!["coinbase", "kraken"]);
        // Policy defaults to round-robin when omitted.
        assert_eq!(cfg.routing.route[1].policy, "round-robin");
        assert_eq!(cfg.routing.weights.get("coinbase"), Some(&3));
    }

    #[test]
    fn influxdb_defaults_to_disabled_local() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(None, dir.path()).unwrap();
        assert!(!cfg.influxdb.enabled);
        assert_eq!(cfg.influxdb.url, "http://localhost:8086");
        assert_eq!(cfg.influxdb.bucket, "quant");
    }

    #[test]
    fn parses_an_influxdb_section() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        std::fs::write(
            &f,
            r#"
            [influxdb]
            enabled = true
            url = "http://influx:8086"
            org = "acme"
            bucket = "trading"
            "#,
        )
        .unwrap();
        let cfg = Config::load(Some(&f), dir.path()).unwrap();
        assert!(cfg.influxdb.enabled);
        assert_eq!(cfg.influxdb.url, "http://influx:8086");
        assert_eq!(cfg.influxdb.org, "acme");
        assert_eq!(cfg.influxdb.bucket, "trading");
    }

    #[test]
    fn rejects_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        std::fs::write(&f, "nonsense = true\n").unwrap();
        assert!(Config::load(Some(&f), dir.path()).is_err());
    }
}
