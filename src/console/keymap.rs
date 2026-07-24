//! Key bindings as data — the UI's control surface is schema, like the UI.
//!
//! Two invariant classes of intent, per the design rule:
//!
//! - **Navigation** (`Intent::is_nav()`): movement and focus only. A nav
//!   binding can NEVER mutate anything — it moves the cursor through the
//!   graph.
//! - **Transformations** (`Intent::is_transform()`): everything else resolves
//!   to a [`GraphOp`](super::data::GraphOp) — create/update/delete a record,
//!   link/unlink an edge, write a plugin config. Keys are how the operator
//!   *applies graph transformations*; the active view supplies the operands
//!   (the selection).
//!
//! The default tables below are plain data. On startup the console overlays
//! any records of the `keybinding` entity type (props: `mode`, `key`,
//! `intent`) from the database — so the bindings themselves live in the same
//! meta-schema store the console edits, editable in the console, like
//! everything else. The hint bar and the `?` help overlay render from these
//! tables; they cannot drift from reality.

use crossterm::event::{KeyCode, KeyEvent};

/// What a key press MEANS — decoupled from which key it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    // -- navigation: side-effect-free, always safe --
    Up,
    Down,
    Left,
    Right,
    Enter,
    Back,
    FocusPane,
    Filter,
    /// Open the bottom search bar — fuzzy jump to any menu node.
    Command,
    /// Open the traversal deck on the selected record (push/pop columns).
    Traverse,
    Reload,
    Help,
    Quit,
    // -- transformations: each resolves to a GraphOp on the live graph --
    New,
    Edit,
    Delete,
    Relations,
    Link,
    Unlink,
    Save,
}

impl Intent {
    /// Pure movement/focus — can never mutate the graph.
    pub fn is_nav(self) -> bool {
        !self.is_transform()
    }

    /// Resolves (with the view's selection) to a graph transformation.
    pub fn is_transform(self) -> bool {
        matches!(
            self,
            Intent::New
                | Intent::Edit
                | Intent::Delete
                | Intent::Relations
                | Intent::Link
                | Intent::Unlink
                | Intent::Save
        )
    }

    /// The name used by `keybinding` records in the database.
    pub fn parse(s: &str) -> Option<Intent> {
        Some(match s {
            "up" => Intent::Up,
            "down" => Intent::Down,
            "left" => Intent::Left,
            "right" => Intent::Right,
            "enter" => Intent::Enter,
            "back" => Intent::Back,
            "focus-pane" => Intent::FocusPane,
            "filter" => Intent::Filter,
            "command" => Intent::Command,
            "traverse" => Intent::Traverse,
            "reload" => Intent::Reload,
            "help" => Intent::Help,
            "quit" => Intent::Quit,
            "new" => Intent::New,
            "edit" => Intent::Edit,
            "delete" => Intent::Delete,
            "relations" => Intent::Relations,
            "link" => Intent::Link,
            "unlink" => Intent::Unlink,
            "save" => Intent::Save,
            _ => return None,
        })
    }
}

/// The interaction mode the console is in — each has its own binding table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Tree,
    Records,
    Form,
    Relations,
    Sheet,
    /// The Miller-column traversal deck: push/pop panels over the entity graph.
    Deck,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "tree" => Mode::Tree,
            "records" => Mode::Records,
            "form" => Mode::Form,
            "relations" => Mode::Relations,
            "sheet" => Mode::Sheet,
            "deck" => Mode::Deck,
            _ => return None,
        })
    }
}

/// One binding: keys → intent, with the hint text the UI renders.
pub struct Binding {
    pub keys: &'static [KeyCode],
    pub intent: Intent,
    pub help: &'static str,
}

const TREE: &[Binding] = &[
    Binding {
        keys: &[KeyCode::F(1)],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char(':')],
        intent: Intent::Command,
        help: "search",
    },
    Binding {
        keys: &[KeyCode::Up, KeyCode::Char('k')],
        intent: Intent::Up,
        help: "up",
    },
    Binding {
        keys: &[KeyCode::Down, KeyCode::Char('j')],
        intent: Intent::Down,
        help: "down",
    },
    Binding {
        keys: &[KeyCode::Enter, KeyCode::Right, KeyCode::Tab],
        intent: Intent::FocusPane,
        help: "open",
    },
    Binding {
        keys: &[KeyCode::F(5)],
        intent: Intent::Reload,
        help: "reload",
    },
    Binding {
        keys: &[KeyCode::Char('?')],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char('q')],
        intent: Intent::Quit,
        help: "quit",
    },
];

const RECORDS: &[Binding] = &[
    Binding {
        keys: &[KeyCode::F(1)],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char(':')],
        intent: Intent::Command,
        help: "search",
    },
    Binding {
        keys: &[KeyCode::Up, KeyCode::Char('k')],
        intent: Intent::Up,
        help: "up",
    },
    Binding {
        keys: &[KeyCode::Down, KeyCode::Char('j')],
        intent: Intent::Down,
        help: "down",
    },
    Binding {
        keys: &[KeyCode::Enter, KeyCode::Char('e')],
        intent: Intent::Edit,
        help: "edit",
    },
    Binding {
        keys: &[KeyCode::Char('n')],
        intent: Intent::New,
        help: "new",
    },
    Binding {
        keys: &[KeyCode::Char('d')],
        intent: Intent::Delete,
        help: "delete",
    },
    Binding {
        keys: &[KeyCode::Char('r')],
        intent: Intent::Relations,
        help: "relations",
    },
    Binding {
        keys: &[KeyCode::Char('/')],
        intent: Intent::Filter,
        help: "filter",
    },
    Binding {
        keys: &[KeyCode::Char('t')],
        intent: Intent::Traverse,
        help: "traverse",
    },
    Binding {
        keys: &[KeyCode::Esc, KeyCode::Left],
        intent: Intent::Back,
        help: "tree",
    },
    Binding {
        keys: &[KeyCode::Char('?')],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char('q')],
        intent: Intent::Quit,
        help: "quit",
    },
];

const FORM: &[Binding] = &[
    Binding {
        keys: &[KeyCode::F(1)],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Up],
        intent: Intent::Up,
        help: "field ↑",
    },
    Binding {
        keys: &[KeyCode::Down, KeyCode::Tab],
        intent: Intent::Down,
        help: "field ↓",
    },
    Binding {
        keys: &[KeyCode::Left],
        intent: Intent::Left,
        help: "cycle ◂",
    },
    Binding {
        keys: &[KeyCode::Right],
        intent: Intent::Right,
        help: "cycle ▸",
    },
    Binding {
        keys: &[KeyCode::Enter],
        intent: Intent::Enter,
        help: "next/press",
    },
    Binding {
        keys: &[KeyCode::Esc],
        intent: Intent::Back,
        help: "cancel",
    },
];

const RELATIONS: &[Binding] = &[
    Binding {
        keys: &[KeyCode::F(1)],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char('?')],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Up],
        intent: Intent::Up,
        help: "edge ↑",
    },
    Binding {
        keys: &[KeyCode::Down],
        intent: Intent::Down,
        help: "edge ↓",
    },
    Binding {
        keys: &[KeyCode::Left],
        intent: Intent::Left,
        help: "pick ◂",
    },
    Binding {
        keys: &[KeyCode::Right],
        intent: Intent::Right,
        help: "pick ▸",
    },
    Binding {
        keys: &[KeyCode::Enter],
        intent: Intent::Enter,
        help: "confirm",
    },
    Binding {
        keys: &[KeyCode::Char('a')],
        intent: Intent::Link,
        help: "link",
    },
    Binding {
        keys: &[KeyCode::Char('x')],
        intent: Intent::Unlink,
        help: "unlink",
    },
    Binding {
        keys: &[KeyCode::Esc],
        intent: Intent::Back,
        help: "back",
    },
];

const SHEET: &[Binding] = &[
    Binding {
        keys: &[KeyCode::F(1)],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char(':')],
        intent: Intent::Command,
        help: "search",
    },
    Binding {
        keys: &[KeyCode::Up, KeyCode::Char('k')],
        intent: Intent::Up,
        help: "up",
    },
    Binding {
        keys: &[KeyCode::Down, KeyCode::Char('j')],
        intent: Intent::Down,
        help: "down",
    },
    Binding {
        keys: &[KeyCode::F(5)],
        intent: Intent::Reload,
        help: "reload",
    },
    Binding {
        keys: &[KeyCode::Char('?')],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char('q')],
        intent: Intent::Quit,
        help: "quit",
    },
];

const DECK: &[Binding] = &[
    Binding {
        keys: &[KeyCode::F(1)],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char(':')],
        intent: Intent::Command,
        help: "search",
    },
    Binding {
        keys: &[KeyCode::Up, KeyCode::Char('k')],
        intent: Intent::Up,
        help: "up",
    },
    Binding {
        keys: &[KeyCode::Down, KeyCode::Char('j')],
        intent: Intent::Down,
        help: "down",
    },
    Binding {
        keys: &[KeyCode::Enter, KeyCode::Right, KeyCode::Char('l')],
        intent: Intent::Enter,
        help: "push ▸",
    },
    Binding {
        keys: &[KeyCode::Left, KeyCode::Char('h')],
        intent: Intent::Left,
        help: "◂ pop",
    },
    Binding {
        keys: &[KeyCode::Esc],
        intent: Intent::Back,
        help: "◂ pop/exit",
    },
    Binding {
        keys: &[KeyCode::Char('?')],
        intent: Intent::Help,
        help: "help",
    },
    Binding {
        keys: &[KeyCode::Char('q')],
        intent: Intent::Quit,
        help: "quit",
    },
];

/// A database-supplied override: `mode` + `key` → `intent`, from records of
/// the `keybinding` entity type.
#[derive(Clone)]
pub struct Override {
    pub mode: Mode,
    pub key: KeyCode,
    pub intent: Intent,
}

/// Parse a `keybinding` record's `key` prop ("a", "enter", "f5", "esc"…).
pub fn parse_key(s: &str) -> Option<KeyCode> {
    Some(match s.to_lowercase().as_str() {
        "enter" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "backspace" => KeyCode::Backspace,
        f if f.starts_with('f') && f.len() > 1 => KeyCode::F(f[1..].parse().ok()?),
        c if c.chars().count() == 1 => KeyCode::Char(c.chars().next()?),
        _ => return None,
    })
}

/// The active keymap: defaults + database overrides.
#[derive(Default)]
pub struct Keymap {
    pub overrides: Vec<Override>,
}

impl Keymap {
    fn table(mode: Mode) -> &'static [Binding] {
        match mode {
            Mode::Tree => TREE,
            Mode::Records => RECORDS,
            Mode::Form => FORM,
            Mode::Relations => RELATIONS,
            Mode::Sheet => SHEET,
            Mode::Deck => DECK,
        }
    }

    /// Resolve a key press to an intent: database overrides first, then the
    /// default table for the mode.
    pub fn lookup(&self, mode: Mode, key: &KeyEvent) -> Option<Intent> {
        if let Some(ov) = self
            .overrides
            .iter()
            .find(|o| o.mode == mode && o.key == key.code)
        {
            return Some(ov.intent);
        }
        Self::table(mode)
            .iter()
            .find(|b| b.keys.contains(&key.code))
            .map(|b| b.intent)
    }

    /// The bottom-right ACTIONS slot: the mode's transform verbs (plus help),
    /// generated from the same table that answers key presses.
    pub fn action_hints(mode: Mode) -> String {
        let mut parts: Vec<String> = Self::table(mode)
            .iter()
            .filter(|b| b.intent.is_transform())
            .map(|b| format!("{} {}", key_name(b.keys[0]), b.help))
            .collect();
        parts.push("? help".to_string());
        parts.join(" · ")
    }

    /// The `?` help overlay: every mode's bindings, nav and transforms
    /// labelled — transforms are the graph operations.
    pub fn help_lines() -> Vec<String> {
        let mut out = Vec::new();
        for (name, mode) in [
            ("TREE", Mode::Tree),
            ("RECORDS", Mode::Records),
            ("FORM", Mode::Form),
            ("RELATIONS", Mode::Relations),
            ("DECK", Mode::Deck),
        ] {
            out.push(name.to_string());
            for b in Self::table(mode) {
                let class = if b.intent.is_transform() { "⟳" } else { " " };
                let keys: Vec<String> = b.keys.iter().map(|k| key_name(*k)).collect();
                out.push(format!("  {class} {:<12} {}", keys.join("/"), b.help));
            }
            out.push(String::new());
        }
        out.push("⟳ = a graph transformation; unmarked keys only navigate".into());
        out.push("1..9 jump to a menu section · : opens the search bar".into());
        out.push("overrides: records of the 'keybinding' type (mode, key, intent)".into());
        out
    }
}

/// A key's display name for hints.
pub fn key_name(k: KeyCode) -> String {
    match k {
        KeyCode::Enter => "Enter".into(),
        KeyCode::Esc => "Esc".into(),
        KeyCode::Tab => "Tab".into(),
        KeyCode::Up => "↑".into(),
        KeyCode::Down => "↓".into(),
        KeyCode::Left => "←".into(),
        KeyCode::Right => "→".into(),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Char(c) => c.to_string(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEventKind, KeyEventState, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    /// The design rule, as a test: every RECORDS-mode mutation key is a
    /// transform intent; every movement key is nav — the classes are disjoint
    /// and total.
    #[test]
    fn navigation_and_transformation_intents_are_disjoint() {
        for b in Keymap::table(Mode::Records) {
            assert_ne!(b.intent.is_nav(), b.intent.is_transform());
        }
        assert!(Intent::Down.is_nav());
        assert!(Intent::Delete.is_transform());
        assert!(Intent::Link.is_transform());
        assert!(Intent::Filter.is_nav(), "filtering only narrows the view");
    }

    #[test]
    fn defaults_resolve_vim_and_arrows_alike() {
        let km = Keymap::default();
        assert_eq!(
            km.lookup(Mode::Records, &key(KeyCode::Char('j'))),
            Some(Intent::Down)
        );
        assert_eq!(
            km.lookup(Mode::Records, &key(KeyCode::Down)),
            Some(Intent::Down)
        );
        assert_eq!(
            km.lookup(Mode::Records, &key(KeyCode::Char('n'))),
            Some(Intent::New)
        );
        assert_eq!(
            km.lookup(Mode::Form, &key(KeyCode::Char('n'))),
            None,
            "typing, not a binding"
        );
    }

    /// Bindings are DATA in the database: a keybinding record overrides the
    /// default table for its mode.
    #[test]
    fn database_overrides_win_over_defaults() {
        let km = Keymap {
            overrides: vec![Override {
                mode: Mode::Records,
                key: KeyCode::Char('x'),
                intent: Intent::Delete,
            }],
        };
        assert_eq!(
            km.lookup(Mode::Records, &key(KeyCode::Char('x'))),
            Some(Intent::Delete)
        );
        // Other modes are untouched.
        assert_eq!(
            km.lookup(Mode::Relations, &key(KeyCode::Char('x'))),
            Some(Intent::Unlink)
        );
    }

    #[test]
    fn keybinding_record_fields_parse() {
        assert_eq!(parse_key("enter"), Some(KeyCode::Enter));
        assert_eq!(parse_key("F5"), Some(KeyCode::F(5)));
        assert_eq!(parse_key("d"), Some(KeyCode::Char('d')));
        assert_eq!(parse_key("nope"), None);
        assert_eq!(Intent::parse("delete"), Some(Intent::Delete));
        assert_eq!(Mode::parse("records"), Some(Mode::Records));
    }

    /// The hint bar and help overlay come from the same tables that answer
    /// key presses.
    #[test]
    fn hints_and_help_render_from_the_tables() {
        let hints = Keymap::action_hints(Mode::Records);
        assert!(
            hints.contains("n new") && hints.contains("d delete"),
            "{hints}"
        );
        let help = Keymap::help_lines().join("\n");
        assert!(help.contains("⟳"), "transforms are marked");
        assert!(
            help.contains("keybinding"),
            "the override story is documented"
        );
    }
}
