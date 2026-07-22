//! The command envelope. Every mutation goes through here.
//!
//! REST models CRUD on resources; a bot supervisor is a control plane. The
//! decisive case is bulk atomicity — "flatten everything" is the operation
//! reached for at the worst possible moment, and as three REST calls it is
//! three chances for the market to move and one of them to fail.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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

    /// Selector dimensions parsed but NOT yet implemented by `resolve`. A command
    /// that sets one must be refused rather than silently ignoring it: dropping a
    /// `status: "running"` narrowing would OVER-select — flattening a paused bot
    /// the operator meant to exclude — on the most safety-critical endpoint.
    pub fn uses_unsupported(&self) -> bool {
        !self.tags.is_empty() || self.status.is_some()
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

/// The command surface, for a UI to build an action form from — the actions
/// (with the scope and destructiveness a form needs for selectors and
/// confirmations), the target selector, and the common options. The selector
/// and options use the same `FieldSpec` field shape as the plugin and job
/// schemas, so a client learns one field format across all three.
pub fn schema() -> Value {
    use crate::server::jobs::param;
    use crate::server::plugins::{field_schema_json, FieldKind};

    let actions = json!([
        { "action": "pause",   "scope": "bots",   "destructive": false,
          "help": "Stop new entries; keep managing open positions" },
        { "action": "resume",  "scope": "bots",   "destructive": false,
          "help": "Resume a paused bot" },
        { "action": "flatten", "scope": "bots",   "destructive": true,
          "help": "Close positions for the selected bots" },
        { "action": "kill",    "scope": "global", "destructive": true,
          "help": "Engage the kill switch — halts every bot at once" },
        { "action": "release", "scope": "global", "destructive": false,
          "help": "Release the kill switch" },
    ]);

    let selector = [
        param(
            "all",
            FieldKind::Boolean,
            false,
            Some(json!(false)),
            "Apply to every bot",
        ),
        param(
            "bots",
            FieldKind::StringList,
            false,
            None,
            "Named bots (multi-select from GET /bots)",
        ),
        param(
            "tags",
            FieldKind::StringList,
            false,
            None,
            "Bots carrying any of these tags",
        ),
        param(
            "status",
            FieldKind::String,
            false,
            None,
            "Bots in this lifecycle state",
        ),
    ];
    let options = [
        param(
            "reason",
            FieldKind::String,
            false,
            None,
            "Audit note, recorded with the command",
        ),
        param(
            "idempotency_key",
            FieldKind::String,
            false,
            None,
            "Dedupe key so a retried flatten is a no-op, not a second market sell",
        ),
        param(
            "dry_run",
            FieldKind::Boolean,
            false,
            Some(json!(false)),
            "Report what would happen without applying it",
        ),
    ];

    json!({
        "actions": actions,
        "selector": {
            "help": "Which bots a scope=bots action applies to; global actions ignore it",
            "fields": selector.iter().map(field_schema_json).collect::<Vec<_>>(),
        },
        "options": options.iter().map(field_schema_json).collect::<Vec<_>>(),
    })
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

    /// Whether any item failed — a partial (mixed) OR a total failure. Drives the
    /// non-200 status: a fully-failed command (every item rejected) must not read
    /// as success at the status line any more than a mixed one may.
    pub fn any_failed(&self) -> bool {
        self.results.iter().any(|r| !r.ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tags`/`status` are parsed and advertised but not honored by `resolve`, so
    /// a command that sets one must be refused (else the narrowing is dropped and
    /// a flatten over-selects). This flags them so the handler can reject.
    #[test]
    fn unsupported_selector_dimensions_are_detected() {
        assert!(Selector {
            status: Some("running".into()),
            ..Default::default()
        }
        .uses_unsupported());
        assert!(Selector {
            tags: vec!["x".into()],
            ..Default::default()
        }
        .uses_unsupported());
        assert!(!Selector::all().uses_unsupported());
        assert!(!Selector::bots(&["a", "b"]).uses_unsupported());
    }

    /// The command schema is form-ready: five actions with scope/destructive
    /// metadata, a selector with a bot list, and the common options.
    #[test]
    fn schema_is_form_ready() {
        let s = schema();

        let actions = s["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 5);
        let kill = actions.iter().find(|a| a["action"] == "kill").unwrap();
        assert_eq!(kill["scope"], "global");
        assert_eq!(kill["destructive"], true);

        let sel = s["selector"]["fields"].as_array().unwrap();
        let bots = sel.iter().find(|f| f["key"] == "bots").unwrap();
        assert_eq!(bots["type"], "list", "a bot list is a multi-select");
        assert!(sel.iter().any(|f| f["key"] == "all"));

        let opts: Vec<_> = s["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["key"].as_str().unwrap())
            .collect();
        assert!(opts.contains(&"dry_run") && opts.contains(&"idempotency_key"));
    }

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
        assert!(r.any_failed());
    }

    #[test]
    fn a_fully_failed_command_is_not_success() {
        // Every item rejected (e.g. pausing bots that are all already paused).
        // is_mixed is false (nothing succeeded), but any_failed must be true so
        // the handler returns 207, not a 200 that reads as full success.
        let r = CommandResult {
            command_id: "c1".into(),
            dry_run: false,
            results: vec![
                ItemResult {
                    bot: "a".into(),
                    ok: false,
                    status: None,
                    code: Some("COMMAND.INVALID_STATE".into()),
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
        assert!(!r.is_mixed(), "nothing succeeded, so it is not 'mixed'");
        assert!(
            r.any_failed(),
            "but a total failure must not read as success"
        );
    }
}
