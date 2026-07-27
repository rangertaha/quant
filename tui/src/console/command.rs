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
        args: "<1-9|name>",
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
        name: "move",
        aliases: &[],
        args: "<1-9>",
        help: "move this pane to workspace <n>",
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

/// `(usage, help)` for every command, sorted — for `:commands`.
pub fn listing() -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = ALL.iter().map(|c| (c.usage(), c.help)).collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let l = listing();
        assert_eq!(l.len(), ALL.len());
        let mut sorted = l.clone();
        sorted.sort();
        assert_eq!(l, sorted, "stable frame to frame");
    }
}
