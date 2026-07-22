//! Plugin config overrides in SurrealDB, layered over file defaults.
//!
//! The shipped/operator defaults for a plugin live in `conf.d/<name>.toml`
//! (`PluginStore`); a deployment's *overrides* live in SurrealDB. The effective
//! config a plugin sees is `file defaults ⊕ overrides` — the override wins per
//! field. `quant plugin config <plugin>` writes the override layer here; the file
//! is never rewritten, so the shipped default stays intact and recoverable.
//!
//! SurrealDB is embedded (the pure-Rust SurrealKV engine — no external server for
//! the default deploy), and the in-memory engine backs the tests. The whole
//! override document is stored as a JSON string in one record per plugin, so the
//! nested `serde_json::Value` config map round-trips exactly regardless of the
//! database's own value model.
//!
//! If SurrealDB is unreachable the caller falls back to file-only with a loud log
//! (see the wiring), so a missing database degrades rather than breaks.

use std::path::Path;

use serde::{Deserialize, Serialize};
use surrealdb::engine::local::Db;
use surrealdb::Surreal;

use crate::core::{Error, Result};
use crate::server::plugins::{PluginConfig, PluginStore};

/// The table holding one override document per plugin, keyed by plugin name.
const OVERRIDE_TABLE: &str = "plugin_override";

/// One stored override: the whole `PluginConfig` as a JSON string.
#[derive(Debug, Serialize, Deserialize)]
struct OverrideRecord {
    json: String,
}

/// Reads file defaults and SurrealDB overrides, and writes overrides.
pub struct ConfigStore {
    files: PluginStore,
    db: Surreal<Db>,
}

fn surreal_err(e: surrealdb::Error) -> Error {
    Error::Other(anyhow::anyhow!("surrealdb: {e}"))
}

fn json_err(e: serde_json::Error) -> Error {
    Error::Other(anyhow::anyhow!("override json: {e}"))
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
        })
    }

    /// The effective config for `name`: the file defaults with the SurrealDB
    /// override merged on top — the override's fields win, and an override's
    /// `enabled`/secret references replace the file's.
    pub async fn load_effective(&self, name: &str) -> Result<PluginConfig> {
        let mut cfg = self.files.load(name)?;
        if let Some(over) = self.load_override(name).await? {
            for (k, v) in over.config {
                cfg.config.insert(k, v);
            }
            for (k, v) in over.secrets {
                cfg.secrets.insert(k, v);
            }
            cfg.plugin = over.plugin;
        }
        Ok(cfg)
    }

    /// The override document for `name`, if one has been saved.
    pub async fn load_override(&self, name: &str) -> Result<Option<PluginConfig>> {
        let rec: Option<OverrideRecord> = self
            .db
            .select((OVERRIDE_TABLE, name))
            .await
            .map_err(surreal_err)?;
        rec.map(|r| serde_json::from_str(&r.json).map_err(json_err))
            .transpose()
    }

    /// Persist `cfg` as the override for `name`, replacing any prior override.
    pub async fn save_override(&self, name: &str, cfg: &PluginConfig) -> Result<()> {
        let rec = OverrideRecord {
            json: serde_json::to_string(cfg).map_err(json_err)?,
        };
        let _: Option<OverrideRecord> = self
            .db
            .upsert((OVERRIDE_TABLE, name))
            .content(rec)
            .await
            .map_err(surreal_err)?;
        Ok(())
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
        let eff = store.load_effective("coinbase").await.unwrap();
        assert_eq!(eff.config.get("base_url"), Some(&json!("https://default")));

        // Save an override that changes base_url and disables the plugin.
        let mut over = PluginConfig::default();
        over.plugin.enabled = false;
        over.config
            .insert("base_url".into(), json!("https://override"));
        store
            .save_override("coinbase", &over)
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let eff = store.load_effective("coinbase").await.unwrap();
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
    async fn a_saved_override_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = mem_store(dir.path()).await;
        let mut over = PluginConfig::default();
        over.config.insert("n".into(), json!(42));
        over.config.insert("tags".into(), json!(["a", "b"]));
        store.save_override("kraken", &over).await.unwrap();

        let got = store.load_override("kraken").await.unwrap().unwrap();
        assert_eq!(got.config.get("n"), Some(&json!(42)));
        assert_eq!(got.config.get("tags"), Some(&json!(["a", "b"])));
        // Re-saving replaces rather than appends.
        let mut over2 = PluginConfig::default();
        over2.config.insert("n".into(), json!(7));
        store.save_override("kraken", &over2).await.unwrap();
        let got = store.load_override("kraken").await.unwrap().unwrap();
        assert_eq!(got.config.get("n"), Some(&json!(7)));
        assert!(
            !got.config.contains_key("tags"),
            "the override was replaced"
        );
    }
}
