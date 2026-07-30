//! **Row actions** — what `Enter` offers on a grid's selection.
//!
//! An action is a name, a label and an EVENT. Choosing one from the menu emits
//! that event with the rows (or the column) it was chosen on; whether anything
//! is listening is not the console's business. That is the whole point of the
//! shape: the console knows how to ask "what do you want to do with these
//! rows", and something else decides what the answer means.
//!
//! # Where they come from
//!
//! Two places, merged by `id`:
//!
//! * `console/actions.toml` — the DEFAULTS, offered on every grid. This half is
//!   live: the app loads it at startup.
//! * a pane's own `actions` config key — read by the grid from the pane's
//!   persisted config, so it survives a restart. There is no UI for it at the
//!   moment: the config editor that wrote that key was deleted with the data
//!   layer, and its replacement is a form GENERATED from a node's manifest
//!   (`docs/planning/console-plugins.md` §5). Until then the key is reachable
//!   only by editing the layout file.
//!
//! The pane's win. An operator who wants the standard "open" on most panes and
//! a different one here should not have to restate the rest, and an id that
//! appears in both is the natural way to say "not that one, this one".
//!
//! The merge is done by the app at menu time rather than baked into the pane
//! when it is built, so editing `actions.toml` reaches panes that are already
//! open.

use serde::Deserialize;
use serde_json::Value;

use crate::node::schema::{ActionSpec, ParamSpec};

/// One offer on the Enter menu.
///
/// `deny_unknown_fields`, like every other config struct in this layer. Without
/// it a misspelt key INSIDE an `[[action]]` block was accepted in silence:
/// `evnet = "row.open"` loaded as a valid action whose event fell back to the
/// id, so `Enter` emitted the wrong name, nothing was listening, and the
/// operator had a menu entry that did nothing and no diagnostic. The file-level
/// `deny_unknown_fields` does not reach into the elements of its `Vec<Action>`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// Stable name. Also how a widget REPLACES one of the defaults — same id,
    /// different label or event.
    pub id: String,
    /// What the menu shows. Defaults to the id, so `{ id = "open" }` is a
    /// complete action and the short form stays readable.
    #[serde(default)]
    pub label: Option<String>,
    /// The event emitted when it is chosen. Defaults to the id, for the same
    /// reason.
    #[serde(default)]
    pub event: Option<String>,
}

impl Action {
    /// What the menu shows.
    pub fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.id)
    }

    /// The event name emitted when it is chosen.
    pub fn event(&self) -> &str {
        self.event.as_deref().unwrap_or(&self.id)
    }

    /// Read one from a config entry, or `None` if it is not an action.
    ///
    /// An entry with no `id` is not an action — there would be nothing to merge
    /// it by and nothing to emit. Returning `None` routes it to the grid's
    /// `unparsed` bucket, which preserves it verbatim so a rewrite of the
    /// config does not delete something the operator typed.
    pub fn parse(v: &Value) -> Option<Action> {
        let a: Action = serde_json::from_value(v.clone()).ok()?;
        (!a.id.trim().is_empty()).then_some(a)
    }

    /// Back to config, in the short form where that is faithful.
    pub fn to_value(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("id".into(), Value::String(self.id.clone()));
        if let Some(l) = &self.label {
            m.insert("label".into(), Value::String(l.clone()));
        }
        if let Some(e) = &self.event {
            m.insert("event".into(), Value::String(e.clone()));
        }
        Value::Object(m)
    }
}

/// `own` overlaid on `defaults`: the widget's win by id, and the rest follow.
///
/// Order is the widget's own first, then the defaults it did not name — the
/// pane-specific offers sit at the top of the menu, where the operator is
/// looking, rather than under a list of generic ones.
pub fn merge(own: &[Action], defaults: &[Action]) -> Vec<Action> {
    let mut out: Vec<Action> = own.to_vec();
    for d in defaults {
        if !out.iter().any(|a| a.id == d.id) {
            out.push(d.clone());
        }
    }
    out
}

/// The actions file's path under a config directory.
pub fn path(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir.join("console").join("actions.toml")
}

/// The defaults, as a file — see [`super::super::config`], which writes it on first
/// run.
///
/// COMMENTED OUT, like every other template here. Actions change what `Enter`
/// does on every grid in the console, and a template that took effect would
/// change it for an operator who had never asked for it — including on panes
/// where `Enter` already means something (a record editor opens on it). Uncomment
/// a block and `Enter` becomes the menu.
pub fn default_file() -> String {
    "# Row actions: what `Enter` offers on a grid's selection.
#
# Each action emits an EVENT carrying the rows (or column) it was chosen on.
# The console does not interpret the event — something else decides what it
# means, or nothing does and choosing it is a no-op that says so.
#
# These are the DEFAULTS, offered on every grid. A pane can add its own or
# replace one of these by id, on the ACTIONS tab of its config editor.
#
# While every block here is commented out, `Enter` keeps whatever it already
# meant on each pane. Uncomment one and `Enter` becomes the menu.

# [[action]]
# id    = \"open\"
# label = \"Open\"
# event = \"row.open\"

# [[action]]
# id    = \"copy\"
# label = \"Copy\"
# event = \"row.copy\"

# `label` and `event` both default to `id`, so this is a whole action:
# [[action]]
# id = \"export\"
"
    .to_string()
}

/// Load the default actions, with anything unreadable reported rather than
/// swallowed.
pub fn load(config_dir: &std::path::Path) -> (Vec<Action>, Vec<String>) {
    let Some((p, text)) = super::super::config::read(config_dir, "actions") else {
        return (Vec::new(), Vec::new());
    };
    #[derive(Deserialize, Default)]
    #[serde(default, deny_unknown_fields)]
    struct File {
        action: Vec<Action>,
    }
    match text.parse::<File>() {
        Ok(f) => {
            let mut problems = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            let mut kept = Vec::new();
            for a in f.action {
                if a.id.trim().is_empty() {
                    problems.push("actions: an action with no `id` — ignored".to_string());
                    continue;
                }
                // A duplicate id would make the merge's "the widget's win" rule
                // ambiguous about WHICH default it beat.
                if seen.contains(&a.id) {
                    problems.push(format!("actions.{}: defined twice — ignored", a.id));
                    continue;
                }
                seen.push(a.id.clone());
                kept.push(a);
            }
            (kept, problems)
        }
        Err(e) => (
            Vec::new(),
            vec![format!("{}: {e} — no default actions", p.display())],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_action_defaults_its_label_and_event_to_its_id() {
        let a = Action::parse(&json!({"id": "export"})).expect("an action");
        assert_eq!(a.label(), "export");
        assert_eq!(a.event(), "export");
        // And the short form round-trips as the short form — a rewrite must not
        // turn what the operator typed into three keys they did not.
        assert_eq!(a.to_value(), json!({"id": "export"}));

        let b = Action::parse(&json!({"id": "o", "label": "Open", "event": "row.open"}))
            .expect("an action");
        assert_eq!((b.label(), b.event()), ("Open", "row.open"));
        assert_eq!(
            b.to_value(),
            json!({"id": "o", "label": "Open", "event": "row.open"})
        );
    }

    /// A misspelt key inside an action is REPORTED, not swallowed.
    #[test]
    fn a_misspelt_key_in_an_action_is_not_silently_accepted() {
        // Through the config file: the whole file is refused and said, which is
        // this layer's contract for anything it cannot read.
        let dir = tempfile::tempdir().expect("tempdir");
        let p = path(dir.path());
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, "[[action]]\nid = \"open\"\nevnet = \"row.open\"\n").expect("write");
        let (actions, problems) = load(dir.path());
        assert!(actions.is_empty(), "not loaded as a valid action");
        assert_eq!(problems.len(), 1, "{problems:?}");

        // And through a WIDGET's config: not an action, so the grid keeps the
        // entry verbatim in its `unparsed` bucket and raises a notice, rather
        // than emitting `open` where the operator wrote `row.open`.
        assert!(
            Action::parse(&json!({"id": "open", "evnet": "row.open"})).is_none(),
            "a misspelt key is not an action"
        );
    }

    #[test]
    fn an_entry_with_no_id_is_not_an_action() {
        assert!(Action::parse(&json!({"label": "Open"})).is_none());
        assert!(
            Action::parse(&json!({"id": "  "})).is_none(),
            "nor a blank one"
        );
        assert!(Action::parse(&json!("open")).is_none(), "nor a bare string");
    }

    /// The widget's own actions win by id, and its own come FIRST — the
    /// pane-specific offers belong at the top of the menu, not under a list of
    /// generic ones.
    #[test]
    fn a_widget_overrides_a_default_by_id_and_keeps_the_rest() {
        let defaults = vec![
            Action::parse(&json!({"id": "open", "label": "Open"})).expect("a"),
            Action::parse(&json!({"id": "copy", "label": "Copy"})).expect("a"),
        ];
        let own =
            vec![Action::parse(&json!({"id": "open", "label": "Open in browser"})).expect("a")];

        let merged = merge(&own, &defaults);
        assert_eq!(merged.len(), 2, "not three — the id replaced, not appended");
        assert_eq!(merged[0].label(), "Open in browser", "the widget's, first");
        assert_eq!(merged[1].label(), "Copy", "and the default it did not name");
    }

    #[test]
    fn the_shipped_template_parses_to_nothing_until_it_is_uncommented() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = path(dir.path());
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, default_file()).expect("write");
        let (actions, problems) = load(dir.path());
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            actions.is_empty(),
            "`Enter` keeps what it meant until an operator asks otherwise"
        );

        // Uncommented, it loads.
        let live = default_file()
            .replace(
                "# [[action]]\n# id    = \"open\"",
                "[[action]]\nid    = \"open\"",
            )
            .replace(
                "# label = \"Open\"\n# event = \"row.open\"",
                "label = \"Open\"\nevent = \"row.open\"",
            );
        std::fs::write(&p, live).expect("write");
        let (actions, problems) = load(dir.path());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert_eq!(actions[0].event(), "row.open");
    }

    /// A duplicate id makes "the widget's win" ambiguous about which default it
    /// beat, so the second is refused and SAID.
    #[test]
    fn a_duplicate_default_is_reported_rather_than_silently_shadowing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = path(dir.path());
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &p,
            "[[action]]\nid = \"open\"\n\n[[action]]\nid = \"open\"\nlabel = \"Other\"\n",
        )
        .expect("write");
        let (actions, problems) = load(dir.path());
        assert_eq!(actions.len(), 1, "the first stands");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("twice"), "{problems:?}");
    }
}

/// One entry on the menu, wherever it came from.
///
/// The two sources are flattened into this on the way in, so the menu, the form
/// and the caller all see one shape. A menu that branched on where an offer came
/// from would grow that branch in three places.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub id: String,
    pub label: String,
    /// The event emitted when it is chosen.
    pub event: String,
    /// What the form asks for. Empty means there is no form.
    pub params: Vec<ParamSpec>,
    /// Ask first. A destructive action has to say so — a default of "confirm
    /// everything" trains an operator to dismiss prompts.
    pub confirm: bool,
    /// The node whose manifest declared it, if one did. `None` for an offer out
    /// of `actions.toml`, which belongs to no node.
    pub node: Option<String>,
}

impl Offer {
    fn from_spec(node: &str, a: &ActionSpec) -> Offer {
        Offer {
            id: a.id.clone(),
            label: if a.label.trim().is_empty() {
                a.id.clone()
            } else {
                a.label.clone()
            },
            event: a.id.clone(),
            params: a.params.clone(),
            confirm: a.confirm,
            node: Some(node.to_string()),
        }
    }

    fn from_action(a: &Action) -> Offer {
        Offer {
            id: a.id.clone(),
            label: a.label().to_string(),
            event: a.event().to_string(),
            params: Vec::new(),
            confirm: false,
            node: None,
        }
    }

    /// What the menu draws to the right of the label — where this came from, so
    /// an operator can tell a feed's own verb from a console-wide one.
    pub fn detail(&self) -> String {
        match &self.node {
            Some(n) => n.clone(),
            None => String::new(),
        }
    }
}

/// Everything on offer for a row: the node's own actions, then the console's.
pub fn offers(node: Option<&str>, declared: &[ActionSpec], own: &[Action]) -> Vec<Offer> {
    let mut out: Vec<Offer> = match node {
        Some(n) => declared.iter().map(|a| Offer::from_spec(n, a)).collect(),
        None => Vec::new(),
    };
    // By ID, the same rule `action::merge` follows: a console-wide offer whose
    // id a node has already claimed is not shown twice, and the node's wins
    // because it is the one that knows what it does here.
    for a in own {
        if !out.iter().any(|o| o.id == a.id) {
            out.push(Offer::from_action(a));
        }
    }
    out
}
