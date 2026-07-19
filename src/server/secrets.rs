//! Credential storage, managed over the API.
//!
//! **Write-only.** Values can be set, listed by name, and deleted; they can
//! never be read back. A read endpoint turns any authentication weakness into
//! total compromise, which is why AWS Secrets Manager, Vault and GitHub
//! Actions all behave the same way.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::core::Result;

/// A credential. Redacts on `Debug` — most leaks are a stray log line, not an
/// attacker.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(v: impl Into<String>) -> Self {
        Secret(v.into())
    }

    /// Deliberately awkward to call, so it is greppable in review.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Identifies *which* credential is loaded without revealing it — useful
    /// when it is unclear whether the paper or live key is active.
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(self.0.as_bytes());
        format!("sha256:{:x}", digest)[..17].to_string()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret(***)")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "***")
    }
}

impl serde::Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str("***")
    }
}

/// What `GET /secrets` returns — never a value.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SecretInfo {
    pub name: String,
    pub set: bool,
    pub fingerprint: String,
}

#[derive(Default)]
pub struct SecretStore {
    entries: BTreeMap<String, Secret>,
}

impl SecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.entries.insert(name.into(), Secret::new(value));
    }

    pub fn get(&self, name: &str) -> Option<&Secret> {
        self.entries.get(name)
    }

    pub fn remove(&mut self, name: &str) -> bool {
        self.entries.remove(name).is_some()
    }

    /// Names and fingerprints only.
    pub fn list(&self) -> Vec<SecretInfo> {
        self.entries
            .iter()
            .map(|(name, secret)| SecretInfo {
                name: name.clone(),
                set: true,
                fingerprint: secret.fingerprint(),
            })
            .collect()
    }

    /// Load from a file of `name = value` lines. Real config lives outside the
    /// repo — see docs/reference/config.md.
    pub fn load_file(path: &std::path::Path) -> Result<Self> {
        let mut store = Self::new();
        if !path.exists() {
            return Ok(store);
        }
        for line in std::fs::read_to_string(path)?.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                store.set(k.trim(), v.trim().trim_matches('"'));
            }
        }
        Ok(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_prints_its_value() {
        let s = Secret::new("super-secret-key");
        assert_eq!(format!("{s:?}"), "Secret(***)");
        assert_eq!(format!("{s}"), "***");
        assert!(!format!("{s:?}").contains("super"));
    }

    /// A struct holding a Secret must not leak it through a derived Debug —
    /// this is the stray `tracing::debug!` that causes most credential leaks.
    #[test]
    fn a_containing_struct_does_not_leak_it_either() {
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Creds {
            key: Secret,
        }
        let c = Creds {
            key: Secret::new("hunter2"),
        };
        assert!(!format!("{c:?}").contains("hunter2"));
    }

    #[test]
    fn serializing_a_secret_emits_a_placeholder() {
        let json = serde_json::to_string(&Secret::new("abc")).unwrap();
        assert_eq!(json, "\"***\"");
    }

    #[test]
    fn listing_returns_names_and_fingerprints_but_no_values() {
        let mut s = SecretStore::new();
        s.set("coinbase.live.key", "abcdef");
        let listed = s.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "coinbase.live.key");
        assert!(listed[0].fingerprint.starts_with("sha256:"));
        let json = serde_json::to_string(&listed).unwrap();
        assert!(!json.contains("abcdef"), "value must never appear: {json}");
    }

    #[test]
    fn fingerprints_identify_which_credential_is_loaded() {
        let a = Secret::new("paper-key");
        let b = Secret::new("live-key");
        assert_ne!(a.fingerprint(), b.fingerprint());
        assert_eq!(a.fingerprint(), Secret::new("paper-key").fingerprint());
    }

    #[test]
    fn rotation_replaces_in_place() {
        let mut s = SecretStore::new();
        s.set("k", "old");
        let before = s.get("k").unwrap().fingerprint();
        s.set("k", "new");
        assert_ne!(s.get("k").unwrap().fingerprint(), before);
        assert_eq!(s.list().len(), 1, "rotation must not duplicate");
    }

    #[test]
    fn secrets_load_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.toml");
        std::fs::write(&path, "# comment\ncoinbase.key = \"abc\"\n\nother = def\n").unwrap();
        let s = SecretStore::load_file(&path).unwrap();
        assert_eq!(s.get("coinbase.key").unwrap().expose(), "abc");
        assert_eq!(s.get("other").unwrap().expose(), "def");
    }

    #[test]
    fn a_missing_secrets_file_is_not_an_error() {
        let s = SecretStore::load_file(std::path::Path::new("/nonexistent/secrets")).unwrap();
        assert!(s.list().is_empty());
    }
}
