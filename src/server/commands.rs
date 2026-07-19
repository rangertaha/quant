//! The command envelope. Every mutation goes through here.
//!
//! REST models CRUD on resources; a bot supervisor is a control plane. The
//! decisive case is bulk atomicity — "flatten everything" is the operation
//! reached for at the worst possible moment, and as three REST calls it is
//! three chances for the market to move and one of them to fail.

use serde::{Deserialize, Serialize};

/// Which targets a command applies to.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Selector {
    #[serde(default)]
    pub bots: Vec<String>,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
}

impl Selector {
    pub fn all() -> Self {
        Selector {
            all: true,
            ..Default::default()
        }
    }

    pub fn bots(names: &[&str]) -> Self {
        Selector {
            bots: names.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    /// Resolve against the bots that exist.
    pub fn resolve(&self, available: &[String]) -> Vec<String> {
        if self.all {
            return available.to_vec();
        }
        self.bots
            .iter()
            .filter(|n| available.contains(n))
            .cloned()
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        !self.all && self.bots.is_empty() && self.tags.is_empty() && self.status.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Pause,
    Resume,
    Flatten,
    Kill,
    Release,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub action: Action,
    #[serde(default)]
    pub select: Selector,
    #[serde(default)]
    pub reason: Option<String>,
    /// A timeout on `flatten` leaves you unsure whether it applied. With a key,
    /// the retry is safe; without one, retrying risks a second market sell.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Per-item, because partial success is real: one bot may be mid-flatten while
/// another is already stopped. A blanket 200 hiding a failed flatten is the
/// kind of thing discovered later, holding a position believed closed.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ItemResult {
    pub bot: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandResult {
    pub command_id: String,
    pub results: Vec<ItemResult>,
    pub dry_run: bool,
}

impl CommandResult {
    pub fn all_ok(&self) -> bool {
        self.results.iter().all(|r| r.ok)
    }

    pub fn is_mixed(&self) -> bool {
        !self.all_ok() && self.results.iter().any(|r| r.ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn available() -> Vec<String> {
        vec!["btc_sma".into(), "eth_mr".into(), "experiment".into()]
    }

    #[test]
    fn all_selects_everything() {
        assert_eq!(Selector::all().resolve(&available()).len(), 3);
    }

    #[test]
    fn named_bots_are_selected_in_order() {
        let s = Selector::bots(&["eth_mr", "btc_sma"]);
        assert_eq!(s.resolve(&available()), vec!["eth_mr", "btc_sma"]);
    }

    #[test]
    fn unknown_names_are_dropped_rather_than_erroring_the_batch() {
        let s = Selector::bots(&["btc_sma", "ghost"]);
        assert_eq!(s.resolve(&available()), vec!["btc_sma"]);
    }

    #[test]
    fn an_empty_selector_matches_nothing() {
        assert!(Selector::default().resolve(&available()).is_empty());
        assert!(Selector::default().is_empty());
    }

    #[test]
    fn a_command_round_trips_through_json() {
        let json = r#"{
            "action": "flatten",
            "select": {"all": true},
            "reason": "going to bed",
            "idempotency_key": "01J8X",
            "dry_run": false
        }"#;
        let cmd: Command = serde_json::from_str(json).unwrap();
        assert_eq!(cmd.action, Action::Flatten);
        assert!(cmd.select.all);
        assert_eq!(cmd.idempotency_key.as_deref(), Some("01J8X"));
    }

    #[test]
    fn minimal_commands_parse_with_defaults() {
        let cmd: Command = serde_json::from_str(r#"{"action":"pause"}"#).unwrap();
        assert_eq!(cmd.action, Action::Pause);
        assert!(!cmd.dry_run);
        assert!(cmd.select.is_empty());
    }

    #[test]
    fn mixed_outcomes_are_detectable() {
        let r = CommandResult {
            command_id: "c1".into(),
            dry_run: false,
            results: vec![
                ItemResult {
                    bot: "a".into(),
                    ok: true,
                    status: Some("PAUSED".into()),
                    code: None,
                },
                ItemResult {
                    bot: "b".into(),
                    ok: false,
                    status: None,
                    code: Some("COMMAND.INVALID_STATE".into()),
                },
            ],
        };
        assert!(!r.all_ok());
        assert!(r.is_mixed(), "must be reportable as 207 Multi-Status");
    }
}
