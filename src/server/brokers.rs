//! Read-only enumeration of the connectable brokers/accounts.
//!
//! Backs `GET /brokers`: the dashboard's Trading Panel needs to know which
//! broker/account it can point an order ticket at, and in what mode. Nothing
//! here mutates or contacts a venue — it reads the plugin config store, checks
//! whether a broker's credential secrets *resolve* (never the values), and folds
//! in the venues the running fleet is actually trading.
//!
//! Two sources are combined:
//!   1. The built-in **paper** (simulated) broker — always present. It is what
//!      the live runner executes through today, and the safe default for an
//!      order ticket.
//!   2. **Live** brokers — plugins that carry a concrete [`Broker`] impl. A
//!      registry entry is treated as broker-capable when its kind is
//!      [`PluginKind::Broker`] (future-proof) or its name is in
//!      [`LIVE_BROKER_PLUGINS`] (today's data-source-shaped entries that also
//!      ship a broker, i.e. `coinbase`). For each, `connected` reflects whether
//!      it is enabled with every credential secret resolving, or already active
//!      on the fleet.
//!
//! [`Broker`]: crate::engine::broker::Broker
//! [`PluginKind::Broker`]: crate::server::plugins::PluginKind

use serde_json::{json, Value};

use crate::core::Result;
use crate::server::plugins::{registry, FieldKind, PluginKind, PluginStore};

/// Plugin names that ship a live [`Broker`](crate::engine::broker::Broker) impl
/// but are registered under a non-broker kind today (`coinbase` is a
/// `DataSource` in the registry yet has `CoinbaseBroker`). Matched in addition
/// to any `PluginKind::Broker` entry, so a broker added to the registry proper
/// surfaces automatically without editing this list.
const LIVE_BROKER_PLUGINS: &[&str] = &["coinbase"];

/// One connectable broker/account, as the Trading Panel renders it.
#[derive(Debug, Clone, PartialEq)]
pub struct BrokerView {
    pub name: String,
    /// `"simulated"` for the paper broker, `"broker"` for a live venue plugin.
    pub kind: &'static str,
    /// Usable by the system right now: the paper broker always is; a live broker
    /// is when it is enabled with credentials resolving, or already active on the
    /// running fleet.
    pub connected: bool,
    /// Orders would fill against simulated prices rather than reach the venue.
    /// The paper broker is always paper; a live broker is paper until it is both
    /// enabled and credential-resolved (and even then, live submission is
    /// deliberately unbuilt — see `plugins::egress::broker::coinbase`).
    pub paper: bool,
    /// The plugin's `enabled` flag (always true for the paper broker).
    pub enabled: bool,
    /// Every credential (secret) field the broker declares binds to a secret
    /// that resolves in the store. Vacuously true for the paper broker.
    pub credentials_resolved: bool,
    /// A bot on the running fleet is trading this broker's venue.
    pub active: bool,
}

impl BrokerView {
    fn paper_default() -> Self {
        BrokerView {
            name: "paper".into(),
            kind: "simulated",
            connected: true,
            paper: true,
            enabled: true,
            credentials_resolved: true,
            active: true,
        }
    }
}

/// The venue string a broker plugin trades on, for matching against the fleet's
/// active venues. `None` for a plugin with no venue mapping.
fn plugin_venue(name: &str) -> Option<&'static str> {
    match name {
        "coinbase" => Some("coinbase"),
        _ => None,
    }
}

/// Build the broker list: the paper broker plus every broker-capable plugin.
///
/// `secret_present` reports whether a secret *name* resolves in the store (never
/// the value); `active_venues` are the venues bots on the running fleet trade.
pub fn enumerate(
    store: &PluginStore,
    secret_present: impl Fn(&str) -> bool,
    active_venues: &[String],
) -> Result<Vec<BrokerView>> {
    let mut out = vec![BrokerView::paper_default()];

    for desc in registry() {
        let is_broker =
            desc.kinds.contains(&PluginKind::Broker) || LIVE_BROKER_PLUGINS.contains(&desc.name);
        if !is_broker {
            continue;
        }

        let cfg = store.load(desc.name)?;

        // Credentials resolve when EVERY declared secret field binds to a
        // present secret. A broker with no secret fields is not treated as
        // credential-ready — a live venue that needs no key is not a case here.
        let secret_fields: Vec<&str> = desc
            .fields
            .iter()
            .filter(|f| matches!(f.kind, FieldKind::Secret))
            .map(|f| f.key)
            .collect();
        let credentials_resolved = !secret_fields.is_empty()
            && secret_fields.iter().all(|key| {
                cfg.secrets
                    .get(*key)
                    .map(|name| secret_present(name))
                    .unwrap_or(false)
            });

        let active = plugin_venue(desc.name)
            .map(|v| active_venues.iter().any(|a| a == v))
            .unwrap_or(false);

        let enabled = cfg.plugin.enabled;
        // Configured-and-ready OR already running counts as connected. Even so
        // the order path stays paper: live submission is deliberately unbuilt.
        let ready = enabled && credentials_resolved;
        out.push(BrokerView {
            name: desc.name.to_string(),
            kind: "broker",
            connected: ready || active,
            paper: !ready,
            enabled,
            credentials_resolved,
            active,
        });
    }

    Ok(out)
}

/// Render one broker for `GET /brokers`.
pub fn view_json(v: &BrokerView) -> Value {
    json!({
        "name": v.name,
        "kind": v.kind,
        "connected": v.connected,
        "paper": v.paper,
        "enabled": v.enabled,
        "credentialsResolved": v.credentials_resolved,
        "active": v.active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::plugins::{PluginConfig, PluginStore};

    #[test]
    fn the_paper_broker_is_always_present_and_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = PluginStore::new(dir.path());
        let views = enumerate(&store, |_| false, &[]).unwrap();
        let paper = &views[0];
        assert_eq!(paper.name, "paper");
        assert_eq!(paper.kind, "simulated");
        assert!(paper.connected && paper.paper);
    }

    #[test]
    fn a_broker_plugin_surfaces_and_is_paper_until_credentialed() {
        let dir = tempfile::tempdir().unwrap();
        let store = PluginStore::new(dir.path());
        let views = enumerate(&store, |_| false, &[]).unwrap();
        let cb = views
            .iter()
            .find(|v| v.name == "coinbase")
            .expect("coinbase listed");
        assert_eq!(cb.kind, "broker");
        assert!(!cb.credentials_resolved, "no secrets bound → not resolved");
        assert!(cb.paper, "an uncredentialed broker is paper");
        assert!(!cb.connected, "not configured and not on the fleet");
    }

    #[test]
    fn binding_every_credential_secret_makes_it_connected_and_live() {
        let dir = tempfile::tempdir().unwrap();
        let store = PluginStore::new(dir.path());
        // Bind coinbase's three secret fields to present secret names.
        let mut cfg = PluginConfig::default();
        cfg.secrets.insert("api_key".into(), "cb.key".into());
        cfg.secrets.insert("api_secret".into(), "cb.secret".into());
        cfg.secrets.insert("passphrase".into(), "cb.pass".into());
        store.save("coinbase", &cfg).unwrap();

        let present = |name: &str| matches!(name, "cb.key" | "cb.secret" | "cb.pass");
        let views = enumerate(&store, present, &[]).unwrap();
        let cb = views.iter().find(|v| v.name == "coinbase").unwrap();
        assert!(cb.credentials_resolved);
        assert!(cb.connected);
        assert!(!cb.paper, "fully credentialed → live-capable in the picker");
    }

    #[test]
    fn a_broker_active_on_the_fleet_is_connected_even_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let store = PluginStore::new(dir.path());
        let views = enumerate(&store, |_| false, &["coinbase".to_string()]).unwrap();
        let cb = views.iter().find(|v| v.name == "coinbase").unwrap();
        assert!(cb.active);
        assert!(cb.connected);
        // Still paper: no credentials, and live submission is unbuilt anyway.
        assert!(cb.paper);
    }

    #[test]
    fn view_json_carries_the_documented_shape() {
        let v = BrokerView::paper_default();
        let j = view_json(&v);
        for key in [
            "name",
            "kind",
            "connected",
            "paper",
            "enabled",
            "credentialsResolved",
            "active",
        ] {
            assert!(j.get(key).is_some(), "missing {key}");
        }
    }
}
