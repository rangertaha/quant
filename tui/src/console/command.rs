//! The `:` **command registry** — one table of what the console can be told to
//! do, by name.
//!
//! Commands used to be a bare `match` on the verb, which meant three separate
//! problems: nothing could list them, an alias existed only as an extra match
//! pattern, and a key binding could not reach one. The table fixes all three at
//! once — it is the single source of truth for dispatch, for `:commands`, and
//! for what a `keybindings.toml` action may name.
//!
//! **Commands and bindings share one namespace.** A binding's action is looked
//! up here when it is not a built-in tree verb, so
//! `{"keys": "/", "action": "search"}` binds a key to the same code path `:search`
//! runs. One behaviour, two ways to reach it, no duplication to drift.

/// One command: how it is typed, what it takes, and what it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    /// The canonical name — what dispatch matches on and what a binding names.
    pub name: &'static str,
    /// Alternative spellings (`q` for `quit`). Aliases resolve to `name`, so
    /// dispatch never has to know they exist.
    pub aliases: &'static [&'static str],
    /// Argument shape for the usage message, empty when it takes none.
    pub args: &'static str,
    /// One line, shown by `:commands` and the key overlay.
    pub help: &'static str,
}

impl Command {
    /// `search <term>` — the usage line, built from the definition so it cannot
    /// disagree with what dispatch accepts.
    pub fn usage(&self) -> String {
        if self.args.is_empty() {
            self.name.to_string()
        } else {
            format!("{} {}", self.name, self.args)
        }
    }
}

/// Every command the console understands.
pub const ALL: &[Command] = &[
    Command {
        name: "quit",
        aliases: &["q", "q!"],
        args: "",
        help: "leave the console",
    },
    Command {
        name: "sources",
        aliases: &[],
        args: "[start|stop|restart NAME]",
        help: "list the data-source services, or drive one",
    },
    Command {
        name: "write",
        aliases: &["w"],
        args: "",
        help: "save the layout now",
    },
    Command {
        name: "wq",
        aliases: &["x"],
        args: "",
        help: "save the layout and leave",
    },
    Command {
        name: "close",
        aliases: &["bd"],
        args: "",
        help: "close the focused pane",
    },
    Command {
        name: "workspace",
        // `tab` is what this used to be called and what an operator with the
        // old name in their fingers will type; `ws` is the short form. Both
        // resolve here, so the console has ONE concept under three spellings
        // rather than two concepts that drift.
        aliases: &["tab", "ws"],
        args: "<1-9|name|next|prev|back>",
        help: "go to a workspace, creating the next one if it is not there",
    },
    Command {
        name: "rename",
        aliases: &[],
        args: "[tab|widget] [name]",
        help: "rename the focused tab or pane (Tab completes its current name)",
    },
    Command {
        name: "new",
        aliases: &[],
        args: "<type>",
        help: "create a record of <type>",
    },
    Command {
        name: "search",
        aliases: &["s"],
        args: "[term]",
        help: "search the focused widget; no term clears it",
    },
    Command {
        name: "find",
        aliases: &["f"],
        args: "[term]",
        help: "find a pane or widget and go to it",
    },
    Command {
        name: "events",
        aliases: &["health"],
        args: "",
        help: "show the health of every component",
    },
    Command {
        name: "keys",
        aliases: &[],
        args: "",
        help: "echo each key as the console saw it (diagnose a terminal eating a chord)",
    },
    Command {
        name: "fixed",
        aliases: &["fix"],
        args: "",
        help: "pin this container's layout — refuse layout changes",
    },
    Command {
        name: "dynamic",
        aliases: &["dyn"],
        args: "",
        help: "unpin this container's layout",
    },
    Command {
        name: "perf",
        aliases: &[],
        args: "[reset]",
        help: "show the console's own frame timings",
    },
    Command {
        name: "move",
        aliases: &[],
        args: "<1-9|next|prev|back>",
        help: "move this pane to another workspace",
    },
    Command {
        name: "theme",
        aliases: &[],
        args: "<key> <value> | clear",
        help: "override a theme token for this container and everything in it",
    },
    Command {
        name: "commands",
        aliases: &[],
        args: "",
        help: "list every command",
    },
    Command {
        name: "help",
        aliases: &[],
        args: "",
        help: "show the key bindings",
    },
];

/// Resolve a typed verb (or a binding's action name) to its command.
pub fn resolve(verb: &str) -> Option<&'static Command> {
    ALL.iter()
        .find(|c| c.name == verb || c.aliases.contains(&verb))
}

/// `(usage, help)` for every command, sorted — for `:commands` and the help
/// page's COMMANDS tab.
///
/// Takes the operator's [`Descriptions`] rather than reading `Command::help`
/// directly, so the two display sites cannot disagree about whether an override
/// applies. They are the ONLY places command help is shown; everything else
/// (completion, dispatch, usage errors) uses the name and the argument shape,
/// which are not the operator's to change.
pub fn listing(d: &Descriptions) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = ALL
        .iter()
        .map(|c| (c.usage(), d.help_for(c).to_string()))
        .collect();
    out.sort();
    out
}

/// The operator's command descriptions — `console/commands.toml`.
///
/// Only the one-line HELP is overridable. Names, aliases and argument shapes
/// are not: dispatch matches on the name and a `keybindings.toml` action names
/// it too, so letting a config file rename a command would break the binding
/// that reaches it and the usage message that explains it. Describing a command
/// differently is a note to yourself; renaming one is a fork.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Descriptions(std::collections::BTreeMap<String, String>);

impl Descriptions {
    /// The built-in help, with nothing overridden.
    pub fn builtin() -> Descriptions {
        Descriptions::default()
    }

    /// This command's help — the operator's, if they wrote one.
    pub fn help_for(&self, c: &Command) -> &str {
        self.0.get(c.name).map(String::as_str).unwrap_or(c.help)
    }

    /// Build from a name→help map, REPORTING names that are not commands.
    ///
    /// A typo'd name would otherwise be a line in a config file that does
    /// nothing, with the operator looking at the command it was meant to
    /// describe and wondering why their text is not there.
    pub fn from_map(map: std::collections::BTreeMap<String, String>) -> (Descriptions, Vec<String>) {
        let mut problems = Vec::new();
        let mut kept = std::collections::BTreeMap::new();
        for (name, help) in map {
            match resolve(&name) {
                // Resolved through an ALIAS: keep it under the canonical name,
                // since that is what `help_for` looks up. Refusing would make
                // `q = "..."` a silent no-op for describing `quit`.
                Some(c) => {
                    kept.insert(c.name.to_string(), help);
                }
                None => problems.push(format!("commands.{name}: not a command — ignored")),
            }
        }
        (Descriptions(kept), problems)
    }

    /// True when the operator has overridden nothing.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The commands file's path under a config directory.
pub fn path(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir.join("console").join("commands.toml")
}

/// The defaults, as a file — see [`super::config`], which writes it on first
/// run. Every command listed, commented out, with its built-in text: an
/// operator editing this file wants to see what they are changing from, and a
/// list they have to go and find elsewhere is one they will not edit.
pub fn default_file() -> String {
    let mut out = String::from(
        "# One-line descriptions for the `:` commands, shown by `:commands` and
         # on the COMMANDS tab of the help page (F1).
         #
         # Only the DESCRIPTION is yours to change. Names, aliases and argument
         # shapes are not: dispatch matches on the name and a keybinding action
         # names it too, so renaming one here would break the key that reaches it.
         #
         # Uncomment a line and write your own.

         [descriptions]
",
    );
    for c in ALL {
        out.push_str(&format!("# {} = {:?}\n", c.name, c.help));
    }
    out
}

/// Load the operator's descriptions, with anything unreadable reported rather
/// than swallowed.
pub fn load(config_dir: &std::path::Path) -> (Descriptions, Vec<String>) {
    let Some((p, text)) = super::config::read(config_dir, "commands") else {
        return (Descriptions::builtin(), Vec::new());
    };
    #[derive(serde::Deserialize, Default)]
    #[serde(default, deny_unknown_fields)]
    struct File {
        descriptions: std::collections::BTreeMap<String, String>,
    }
    match text.parse::<File>() {
        Ok(f) => Descriptions::from_map(f.descriptions),
        Err(e) => (
            Descriptions::builtin(),
            vec![format!("{}: {e} — built-in descriptions used", p.display())],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An operator's description replaces the built-in one, everywhere it is
    /// shown — and a name that is not a command is REPORTED, not swallowed.
    #[test]
    fn descriptions_override_by_name_and_report_what_they_cannot_match() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("close".into(), "shut this pane".to_string());
        // Through an alias: `q` is `quit`, and describing it by the spelling
        // you type is the obvious thing to try.
        map.insert("q".into(), "leave".to_string());
        map.insert("clsoe".into(), "typo".to_string());
        let (d, problems) = Descriptions::from_map(map);

        let close = resolve("close").expect("a command");
        assert_eq!(d.help_for(close), "shut this pane");
        let quit = resolve("quit").expect("a command");
        assert_eq!(d.help_for(quit), "leave", "resolved through the alias");
        let write = resolve("write").expect("a command");
        assert_eq!(d.help_for(write), write.help, "untouched keeps the built-in");

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("clsoe"), "{problems:?}");
        assert!(problems[0].contains("not a command"), "{problems:?}");

        // And the listing — the only place help is shown — carries it.
        let shown = listing(&d);
        assert!(
            shown.iter().any(|(u, h)| u == "close" && h == "shut this pane"),
            "{shown:?}"
        );
    }

    /// The shipped template PARSES — a default file that a fresh console
    /// writes and then refuses to read would break the console it just set up.
    #[test]
    fn the_template_parses_and_an_uncommented_line_takes_effect() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = path(dir.path());
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(&path, default_file()).expect("write");
        let (d, problems) = load(dir.path());
        assert!(problems.is_empty(), "{problems:?}");
        assert!(d.is_empty(), "every line is commented out");

        // Uncomment one and it applies.
        let live = default_file().replace("# close = ", "close = ");
        std::fs::write(&path, live).expect("write");
        let (d, problems) = load(dir.path());
        assert!(problems.is_empty(), "{problems:?}");
        let close = resolve("close").expect("a command");
        assert_eq!(d.help_for(close), close.help, "the built-in text, now explicit");
        assert!(!d.is_empty(), "and it is an override");
    }

    /// The shipped template lists EVERY command, so an operator editing it can
    /// see what they are changing from.
    #[test]
    fn the_template_lists_every_command() {
        let t = default_file();
        for c in ALL {
            assert!(
                t.contains(&format!("# {} =", c.name)),
                "{} is missing from commands.toml",
                c.name
            );
        }
        // Commented out: a template that took effect would freeze today's
        // wording into the operator's file, and a later improvement to the
        // built-in text would never reach anyone who had started the console.
        let (parsed, problems) = load(std::path::Path::new("/nonexistent"));
        assert!(parsed.is_empty() && problems.is_empty(), "absent file is fine");
    }

    #[test]
    fn an_alias_resolves_to_its_canonical_command() {
        assert_eq!(resolve("q").map(|c| c.name), Some("quit"));
        assert_eq!(resolve("quit").map(|c| c.name), Some("quit"));
        assert_eq!(resolve("s").map(|c| c.name), Some("search"));
        assert_eq!(resolve("nope"), None);
    }

    /// Names and aliases must be unique across the whole table, or one command
    /// would silently shadow another depending on table order.
    #[test]
    fn every_name_and_alias_is_unique() {
        let mut seen = std::collections::HashSet::new();
        for c in ALL {
            assert!(seen.insert(c.name), "duplicate name {}", c.name);
            for a in c.aliases {
                assert!(seen.insert(a), "alias {a} collides");
            }
        }
    }

    /// The usage line is derived from the definition, so a command cannot
    /// document arguments it does not take.
    #[test]
    fn usage_is_derived_from_the_definition() {
        let search = resolve("search").unwrap();
        assert_eq!(search.usage(), "search [term]");
        assert_eq!(resolve("quit").unwrap().usage(), "quit");
        // Every command says what it does — an unexplained one is unusable.
        for c in ALL {
            assert!(!c.help.is_empty(), "{} has no help", c.name);
        }
    }

    #[test]
    fn the_listing_is_stable_and_complete() {
        let l = listing(&Descriptions::builtin());
        assert_eq!(l.len(), ALL.len());
        let mut sorted = l.clone();
        sorted.sort();
        assert_eq!(l, sorted, "stable frame to frame");
    }
}
