//! Plugin config overrides in SurrealDB, layered over file defaults.
//!
//! The shipped/operator defaults for a plugin live in `conf.d/<name>.toml`
//! (`PluginStore`); a deployment's *overrides* live in SurrealDB. The effective
//! config a plugin sees is `file defaults ⊕ global ⊕ user:<id>` — a later layer
//! wins per field. The global layer is the operator's deployment-wide override
//! (admin, `ConfigGlobal`); each user may pin their own on top (`ConfigOwn`). See
//! [`Scope`]. `quant plugin config <plugin>` writes an override layer here; the
//! file is never rewritten, so the shipped default stays intact and recoverable.
//!
//! SurrealDB is embedded (the pure-Rust SurrealKV engine — no external server for
//! the default deploy), and the in-memory engine backs the tests. The whole
//! override document is stored as a JSON string in one record per plugin, so the
//! nested `serde_json::Value` config map round-trips exactly regardless of the
//! database's own value model.
//!
//! If SurrealDB is unreachable the caller falls back to file-only with a loud log
//! (see the wiring), so a missing database degrades rather than breaks.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use surrealdb::engine::local::Db;
use surrealdb::Surreal;

use crate::core::{Error, Result};
use crate::server::plugins::{PluginConfig, PluginStore};
use crate::store::secret_crypto::SecretCrypto;

/// One stored override **layer**. Unlike a full [`PluginConfig`], `enabled` is
/// optional: a layer may leave the plugin's enabled state to be inherited from
/// the layer below. This is what keeps a user who edits only `base_url` from
/// silently re-enabling a plugin an admin disabled deployment-wide — the user
/// layer carries `enabled: None` and the global `false` survives.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct Override {
    /// The plugin's enabled state, or `None` to inherit it from below.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Non-secret config field overrides.
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
    /// Secret-reference (name) overrides.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

// Deserialize is hand-written for backward compatibility: overrides written
// before the flat `Override` schema stored the enabled flag NESTED under
// `plugin: { enabled }` (they serialized a whole `PluginConfig`). Reading such a
// record with a plain derive would miss the top-level `enabled`, default it to
// `None`, and silently drop a deployment-wide disable on upgrade. Here a legacy
// nested `plugin.enabled` is folded in when the flat `enabled` is absent.
impl<'de> Deserialize<'de> for Override {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct LegacyPlugin {
            #[serde(default)]
            enabled: Option<bool>,
        }
        #[derive(Deserialize)]
        struct Wire {
            #[serde(default)]
            enabled: Option<bool>,
            /// The pre-flat-schema nesting; ignored when `enabled` is present.
            #[serde(default)]
            plugin: Option<LegacyPlugin>,
            #[serde(default)]
            config: BTreeMap<String, Value>,
            #[serde(default)]
            secrets: BTreeMap<String, String>,
        }
        let w = Wire::deserialize(deserializer)?;
        Ok(Override {
            enabled: w.enabled.or_else(|| w.plugin.and_then(|p| p.enabled)),
            config: w.config,
            secrets: w.secrets,
        })
    }
}

/// The table holding one override document per plugin, keyed by plugin name.
const OVERRIDE_TABLE: &str = "plugin_override";

/// The table holding one sealed secret per name.
const SECRET_TABLE: &str = "secret";

/// Which layer an override belongs to. The effective config a plugin sees is
/// `file defaults ⊕ global ⊕ user:<id>` — the global layer is the operator's
/// deployment-wide override, and each user may pin their own on top.
///
/// The global layer keeps the bare plugin name as its record id, so overrides
/// written before per-user scope existed remain valid global overrides (no
/// migration); a user layer is namespaced under `user:<id>:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The deployment-wide override, written by an admin (`ConfigGlobal`).
    Global,
    /// A single user's personal override, written by that user (`ConfigOwn`).
    User(String),
}

impl Scope {
    /// The SurrealDB record id for `name` in this scope.
    fn record_id(&self, name: &str) -> String {
        match self {
            Scope::Global => name.to_string(),
            Scope::User(user) => format!("user:{user}:{name}"),
        }
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Scope::Global => write!(f, "global"),
            Scope::User(user) => write!(f, "user:{user}"),
        }
    }
}

/// One stored override layer, as a JSON string (an [`Override`]). Records written
/// before the flat schema hold a whole `PluginConfig` shape; [`Override`]'s
/// hand-written `Deserialize` reads both.
#[derive(Debug, Serialize, Deserialize)]
struct OverrideRecord {
    json: String,
}

/// One sealed secret: the name plus the AEAD nonce and ciphertext (hex). The
/// plaintext value is NEVER stored — see [`SecretCrypto`].
#[derive(Debug, Serialize, Deserialize)]
struct SecretRecord {
    name: String,
    nonce: String,
    ct: String,
}

/// Reads file defaults and SurrealDB overrides, writes overrides, and seals /
/// opens secrets at rest.
pub struct ConfigStore {
    files: PluginStore,
    db: Surreal<Db>,
    /// The encryption key for secrets, from `QUANT_MASTER_KEY`. `None` disables
    /// secret storage (a missing key never falls back to plaintext).
    crypto: Option<SecretCrypto>,
}

fn surreal_err(e: surrealdb::Error) -> Error {
    Error::Other(anyhow::anyhow!("surrealdb: {e}"))
}

fn json_err(e: serde_json::Error) -> Error {
    Error::Other(anyhow::anyhow!("override json: {e}"))
}

/// Reject a plugin/instance name the DB override path must not store — the same
/// allowlist the `conf.d` filesystem store enforces, so a name (e.g. one with a
/// `:` or a trailing `.`) can never be written to a record id that the read path
/// then rejects, producing a write-only/orphan override.
fn check_name(name: &str) -> Result<()> {
    if crate::server::plugins::valid_plugin_name(name) {
        Ok(())
    } else {
        Err(Error::Other(anyhow::anyhow!(
            "CONFIG.BAD_NAME: invalid plugin/instance name '{name}'"
        )))
    }
}

/// Merge override layer `over` onto `base` in place: each present field wins.
/// `enabled` is applied ONLY when the layer set it (`Some`) — an override that
/// leaves `enabled` unset inherits the state below rather than forcing it on.
fn merge_override(base: &mut PluginConfig, over: Override) {
    for (k, v) in over.config {
        base.config.insert(k, v);
    }
    for (k, v) in over.secrets {
        base.secrets.insert(k, v);
    }
    if let Some(enabled) = over.enabled {
        base.plugin.enabled = enabled;
    }
}

impl ConfigStore {
    /// Open the store: file defaults from `config_dir/conf.d`, overrides in a
    /// persistent SurrealKV database under `db_path`. Namespace/database are fixed
    /// (`quant`/`config`) — one config store per data dir.
    pub async fn open(config_dir: impl AsRef<Path>, db_path: impl AsRef<Path>) -> Result<Self> {
        use surrealdb::engine::local::SurrealKv;
        let db = Surreal::new::<SurrealKv>(db_path.as_ref().to_path_buf())
            .await
            .map_err(surreal_err)?;
        db.use_ns("quant")
            .use_db("config")
            .await
            .map_err(surreal_err)?;
        Ok(ConfigStore {
            files: PluginStore::new(config_dir),
            db,
            crypto: SecretCrypto::from_env()?,
        })
    }

    /// The effective config for `name`: the file defaults with the global
    /// override merged on top and, when `user` is given, that user's personal
    /// override merged last. Layer order is `file ⊕ global ⊕ user:<id>`, so a
    /// later layer's fields win and its `enabled`/secret references replace an
    /// earlier layer's. `user = None` yields the shared (file ⊕ global) view.
    pub async fn load_effective(&self, name: &str, user: Option<&str>) -> Result<PluginConfig> {
        let mut cfg = self.files.load(name)?;
        if let Some(global) = self.load_override(&Scope::Global, name).await? {
            merge_override(&mut cfg, global);
        }
        if let Some(user) = user {
            if let Some(personal) = self
                .load_override(&Scope::User(user.to_string()), name)
                .await?
            {
                merge_override(&mut cfg, personal);
            }
        }
        Ok(cfg)
    }

    /// The override layer for `name` in `scope`, if one has been saved.
    pub async fn load_override(&self, scope: &Scope, name: &str) -> Result<Option<Override>> {
        check_name(name)?;
        let rec: Option<OverrideRecord> = self
            .db
            .select((OVERRIDE_TABLE, scope.record_id(name)))
            .await
            .map_err(surreal_err)?;
        rec.map(|r| serde_json::from_str(&r.json).map_err(json_err))
            .transpose()
    }

    /// Persist `over` as the override for `name` in `scope`, replacing any prior
    /// override in that scope. Other scopes are untouched — an admin editing the
    /// global layer never disturbs a user's personal override, and vice versa.
    pub async fn save_override(&self, scope: &Scope, name: &str, over: &Override) -> Result<()> {
        check_name(name)?;
        let rec = OverrideRecord {
            json: serde_json::to_string(over).map_err(json_err)?,
        };
        let _: Option<OverrideRecord> = self
            .db
            .upsert((OVERRIDE_TABLE, scope.record_id(name)))
            .content(rec)
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    /// The secret cipher, or a clear error when `QUANT_MASTER_KEY` is unset — the
    /// store never falls back to plaintext.
    fn crypto(&self) -> Result<&SecretCrypto> {
        self.crypto.as_ref().ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "SECRET.NO_MASTER_KEY: set QUANT_MASTER_KEY (base64 of 32 bytes) to manage secrets"
            ))
        })
    }

    /// Whether secret storage is available (a master key is configured).
    pub fn secrets_enabled(&self) -> bool {
        self.crypto.is_some()
    }

    /// Seal `value` under `name` and store it. The plaintext never touches disk in
    /// the clear (see [`SecretCrypto`]).
    pub async fn set_secret(&self, name: &str, value: &str) -> Result<()> {
        let (nonce, ct) = self.crypto()?.seal(name, value)?;
        let rec = SecretRecord {
            name: name.to_string(),
            nonce,
            ct,
        };
        let _: Option<SecretRecord> = self
            .db
            .upsert((SECRET_TABLE, name))
            .content(rec)
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    /// Open the secret named `name`, or `None` if it is not stored.
    pub async fn get_secret(&self, name: &str) -> Result<Option<String>> {
        let rec: Option<SecretRecord> = self
            .db
            .select((SECRET_TABLE, name))
            .await
            .map_err(surreal_err)?;
        match rec {
            Some(r) => Ok(Some(self.crypto()?.open(name, &r.nonce, &r.ct)?)),
            None => Ok(None),
        }
    }

    /// Remove a stored secret.
    pub async fn remove_secret(&self, name: &str) -> Result<()> {
        let _: Option<SecretRecord> = self
            .db
            .delete((SECRET_TABLE, name))
            .await
            .map_err(surreal_err)?;
        Ok(())
    }

    /// The names of the stored secrets (no values), for listing.
    pub async fn list_secret_names(&self) -> Result<Vec<String>> {
        let recs: Vec<SecretRecord> = self.db.select(SECRET_TABLE).await.map_err(surreal_err)?;
        Ok(recs.into_iter().map(|r| r.name).collect())
    }

    /// Every stored secret, decrypted, as `(name, value)` — for `serve` to seed
    /// its in-memory `SecretStore` at startup. Requires the master key.
    pub async fn load_all_secrets(&self) -> Result<Vec<(String, String)>> {
        let recs: Vec<SecretRecord> = self.db.select(SECRET_TABLE).await.map_err(surreal_err)?;
        let crypto = self.crypto()?;
        recs.into_iter()
            .map(|r| crypto.open(&r.name, &r.nonce, &r.ct).map(|v| (r.name, v)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An in-memory config store for tests (no persistence, no external server).
    async fn mem_store(config_dir: impl AsRef<Path>) -> ConfigStore {
        use surrealdb::engine::local::Mem;
        let db = Surreal::new::<Mem>(()).await.unwrap();
        db.use_ns("quant").use_db("config").await.unwrap();
        ConfigStore {
            files: PluginStore::new(config_dir),
            db,
            // A fixed test key (32 bytes of 0x07) — no real secret.
            crypto: Some(SecretCrypto::new(&[7u8; 32]).unwrap()),
        }
    }

    #[tokio::test]
    async fn an_override_merges_over_the_file_defaults() {
        let dir = tempfile::tempdir().unwrap();
        // A file default: coinbase enabled with one config value.
        let files = PluginStore::new(dir.path());
        let mut base = PluginConfig::default();
        base.config
            .insert("base_url".into(), json!("https://default"));
        base.config.insert("keep".into(), json!("from-file"));
        files.save("coinbase", &base).unwrap();

        let store = mem_store(dir.path()).await;
        // No override yet → effective == file defaults.
        let eff = store.load_effective("coinbase", None).await.unwrap();
        assert_eq!(eff.config.get("base_url"), Some(&json!("https://default")));

        // Save a global override that changes base_url and disables the plugin.
        let mut over = Override {
            enabled: Some(false),
            ..Default::default()
        };
        over.config
            .insert("base_url".into(), json!("https://override"));
        store
            .save_override(&Scope::Global, "coinbase", &over)
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let eff = store.load_effective("coinbase", None).await.unwrap();
        assert_eq!(
            eff.config.get("base_url"),
            Some(&json!("https://override")),
            "the override wins"
        );
        assert_eq!(
            eff.config.get("keep"),
            Some(&json!("from-file")),
            "a file field with no override is preserved"
        );
        assert!(
            !eff.plugin.enabled,
            "the override's enabled replaces the file's"
        );
    }

    #[tokio::test]
    async fn a_secret_seals_at_rest_and_opens_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = mem_store(dir.path()).await;
        assert!(store.get_secret("coinbase.key").await.unwrap().is_none());

        store.set_secret("coinbase.key", "abc123").await.unwrap();
        assert_eq!(
            store.get_secret("coinbase.key").await.unwrap().as_deref(),
            Some("abc123")
        );

        // Listing shows the name; loading all decrypts every value for serve.
        assert_eq!(
            store.list_secret_names().await.unwrap(),
            vec!["coinbase.key"]
        );
        assert_eq!(
            store.load_all_secrets().await.unwrap(),
            vec![("coinbase.key".to_string(), "abc123".to_string())]
        );

        store.remove_secret("coinbase.key").await.unwrap();
        assert!(store.get_secret("coinbase.key").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_saved_override_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = mem_store(dir.path()).await;
        let mut over = Override::default();
        over.config.insert("n".into(), json!(42));
        over.config.insert("tags".into(), json!(["a", "b"]));
        store
            .save_override(&Scope::Global, "kraken", &over)
            .await
            .unwrap();

        let got = store
            .load_override(&Scope::Global, "kraken")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.config.get("n"), Some(&json!(42)));
        assert_eq!(got.config.get("tags"), Some(&json!(["a", "b"])));
        // Re-saving replaces rather than appends.
        let mut over2 = Override::default();
        over2.config.insert("n".into(), json!(7));
        store
            .save_override(&Scope::Global, "kraken", &over2)
            .await
            .unwrap();
        let got = store
            .load_override(&Scope::Global, "kraken")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.config.get("n"), Some(&json!(7)));
        assert!(
            !got.config.contains_key("tags"),
            "the override was replaced"
        );
    }

    #[tokio::test]
    async fn a_user_override_layers_over_the_global_one() {
        let dir = tempfile::tempdir().unwrap();
        let files = PluginStore::new(dir.path());
        let mut base = PluginConfig::default();
        base.config.insert("region".into(), json!("file"));
        base.config.insert("depth".into(), json!(10));
        files.save("coinbase", &base).unwrap();

        let store = mem_store(dir.path()).await;
        // Global override changes region; a user override changes region again
        // and adds depth.
        let mut global = Override::default();
        global.config.insert("region".into(), json!("global"));
        store
            .save_override(&Scope::Global, "coinbase", &global)
            .await
            .unwrap();
        let mut personal = Override::default();
        personal.config.insert("region".into(), json!("alice"));
        personal.config.insert("depth".into(), json!(50));
        store
            .save_override(&Scope::User("alice".into()), "coinbase", &personal)
            .await
            .unwrap();

        // alice sees file ⊕ global ⊕ user: her region wins, her depth wins.
        let eff = store
            .load_effective("coinbase", Some("alice"))
            .await
            .unwrap();
        assert_eq!(
            eff.config.get("region"),
            Some(&json!("alice")),
            "user layer wins"
        );
        assert_eq!(eff.config.get("depth"), Some(&json!(50)));

        // A different user with no personal override sees file ⊕ global only.
        let eff = store.load_effective("coinbase", Some("bob")).await.unwrap();
        assert_eq!(
            eff.config.get("region"),
            Some(&json!("global")),
            "global for bob"
        );
        assert_eq!(
            eff.config.get("depth"),
            Some(&json!(10)),
            "file default for bob"
        );

        // The shared (no-user) view is file ⊕ global.
        let eff = store.load_effective("coinbase", None).await.unwrap();
        assert_eq!(eff.config.get("region"), Some(&json!("global")));
    }

    #[tokio::test]
    async fn a_user_override_without_enabled_does_not_re_enable_a_disabled_plugin() {
        let dir = tempfile::tempdir().unwrap();
        PluginStore::new(dir.path())
            .save("coinbase", &PluginConfig::default())
            .unwrap();
        let store = mem_store(dir.path()).await;

        // Admin disables the plugin deployment-wide.
        let global = Override {
            enabled: Some(false),
            ..Default::default()
        };
        store
            .save_override(&Scope::Global, "coinbase", &global)
            .await
            .unwrap();

        // A user tweaks only base_url (enabled left unset → inherit).
        let mut personal = Override::default();
        personal
            .config
            .insert("base_url".into(), json!("https://mine"));
        store
            .save_override(&Scope::User("alice".into()), "coinbase", &personal)
            .await
            .unwrap();

        // Alice's effective view keeps the plugin DISABLED (the global false
        // survives) while still seeing her base_url.
        let eff = store
            .load_effective("coinbase", Some("alice"))
            .await
            .unwrap();
        assert!(
            !eff.plugin.enabled,
            "user layer must not silently re-enable it"
        );
        assert_eq!(eff.config.get("base_url"), Some(&json!("https://mine")));

        // An explicit enabled=true in the user layer DOES win.
        let personal_on = Override {
            enabled: Some(true),
            ..Default::default()
        };
        store
            .save_override(&Scope::User("alice".into()), "coinbase", &personal_on)
            .await
            .unwrap();
        let eff = store
            .load_effective("coinbase", Some("alice"))
            .await
            .unwrap();
        assert!(eff.plugin.enabled, "an explicit enabled=true wins");
    }

    #[test]
    fn legacy_override_json_preserves_a_nested_enabled_false() {
        // A record written by the previous version (whole PluginConfig, enabled
        // nested under `plugin`). Its disable MUST survive deserialization into
        // the flat Override — not silently drop to None and re-enable the plugin.
        let legacy = r#"{"plugin":{"enabled":false},"config":{"base_url":"x"},"secrets":{}}"#;
        let over: Override = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            over.enabled,
            Some(false),
            "nested enabled=false is folded in"
        );
        assert_eq!(over.config.get("base_url"), Some(&json!("x")));

        // A new flat record round-trips, and an unset enabled stays None.
        let flat = serde_json::to_string(&Override {
            enabled: None,
            config: Default::default(),
            secrets: Default::default(),
        })
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Override>(&flat).unwrap().enabled,
            None
        );
        let on: Override = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(on.enabled, Some(true));
    }

    #[tokio::test]
    async fn a_bad_name_is_refused_on_both_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = mem_store(dir.path()).await;
        // A `:` in the name would produce a record id the filesystem read path
        // rejects — refuse it at the DB path too, so no write-only override forms.
        for bad in ["coinbase.a:b", "coinbase.", "../x", "a b"] {
            assert!(
                store
                    .save_override(&Scope::Global, bad, &Override::default())
                    .await
                    .is_err(),
                "save must reject '{bad}'"
            );
            assert!(
                store.load_override(&Scope::Global, bad).await.is_err(),
                "load must reject '{bad}'"
            );
        }
    }

    #[tokio::test]
    async fn scopes_are_isolated() {
        let dir = tempfile::tempdir().unwrap();
        PluginStore::new(dir.path())
            .save("kraken", &PluginConfig::default())
            .unwrap();
        let store = mem_store(dir.path()).await;

        let mut personal = Override::default();
        personal.config.insert("k".into(), json!("alice"));
        store
            .save_override(&Scope::User("alice".into()), "kraken", &personal)
            .await
            .unwrap();

        // alice's override does not appear as a global override, and bob has none.
        assert!(store
            .load_override(&Scope::Global, "kraken")
            .await
            .unwrap()
            .is_none());
        assert!(store
            .load_override(&Scope::User("bob".into()), "kraken")
            .await
            .unwrap()
            .is_none());
        assert!(store
            .load_override(&Scope::User("alice".into()), "kraken")
            .await
            .unwrap()
            .is_some());
    }
}
