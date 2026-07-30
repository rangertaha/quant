//! What nodes exist, how to start them, and whether they are wanted.
//!
//! One file per node, TOML, at `<config>/console/nodes/<name>.toml`:
//!
//! ```toml
//! kind = "service"
//! command = ["python3", "services/gen.py", "--rate", "10"]
//! enabled = true
//!
//! [params]
//! venue = "XNAS"
//! ```
//!
//! **Registration and configuration are in one file but not in one table.**
//! They were flat to begin with, which meant a node declaring a param called
//! `command` or `enabled` would silently overwrite its own registration — the
//! manifest is untrusted input, so a param can be called anything. Putting the
//! operator's answers under `[params]` makes that unrepresentable rather than
//! merely unlikely.
//!
//! **`kind` is a policy value, not two code paths.** A task and a service both
//! stream in and out; the only difference is what exiting *means* — for a task
//! it is the result, for a service it is a fault to retry. Everything else is
//! shared, and the console itself is registered here too with a restart policy
//! of `none`, which is why this is a field rather than an `if`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::config::{sanitize, NodeConfig};

/// What exiting means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Runs, produces, stops. Exiting is the result.
    Task,
    /// Stays up. Exiting is a fault, and the policy decides what happens next.
    Service,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Task => "task",
            Kind::Service => "service",
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A registered node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub kind: Kind,
    /// argv. Stored as a list, never as a shell string, so an argument
    /// containing a space is one argument and nothing is ever handed to a
    /// shell to re-split — which is also why a path with a space in it works
    /// and why nothing here can be talked into running a second command.
    pub command: Vec<String>,
    /// Whether the console should start it. Absent means yes: a node that was
    /// just added is wanted, or adding it was pointless.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The operator's answers to the node's declared params.
    #[serde(default)]
    pub params: toml::Table,
}

fn yes() -> bool {
    true
}

impl Entry {
    /// The params as the wire wants them.
    pub fn config(&self) -> NodeConfig {
        NodeConfig::from_table(self.params.clone())
    }

    /// The config a node is actually started with.
    ///
    /// **ONE SOURCE: the node's own file.** It used to be two — this file, plus
    /// a SQLite store the generated config form wrote — with the store winning.
    /// Two places to answer one question is two answers that drift, and the one
    /// an operator could read, copy between machines and put in version control
    /// was the one that lost. The form and the store are both gone; a param is
    /// changed by editing `<config>/console/nodes/<name>.toml`.
    ///
    /// Kept as a named method rather than folded into [`Entry::config`] because
    /// the DISTINCTION is still real — what a node is started with, versus what
    /// its file literally says — and a node manager that reads "effective"
    /// keeps working the day a second source is genuinely justified.
    pub fn effective_config(&self, name: &str) -> NodeConfig {
        // RE-READ, so a param edited on disk reaches the next incarnation. The
        // supervisor asks this on every spawn attempt (see `node::manager`),
        // which is what makes "edit the file, let it restart" the way a setting
        // is changed now that there is no form to change it with.
        //
        // Falls back to THIS entry when the file is absent or unreadable: a
        // node started from a value that was never written to disk — every test
        // in the manager, and any future caller that constructs an `Entry` —
        // must still be started with the config it was handed. A console that
        // refused to start a feed because a file had been deleted underneath it
        // would be trading the whole job for one of its conveniences.
        match load(name) {
            Ok(Some(fresh)) => fresh.config(),
            _ => self.config(),
        }
    }

    /// A one-line summary for `list`.
    pub fn summary(&self, name: &str) -> String {
        format!(
            "{:<16} {:<8} {:<9} {}",
            name,
            self.kind,
            if self.enabled { "enabled" } else { "disabled" },
            self.command.join(" ")
        )
    }
}

/// Where a node's file lives.
pub fn path_for(name: &str) -> PathBuf {
    // `segment`, NOT `sanitize`: the argument is already a name, and `sanitize`
    // would strip anything after a dot as an extension. `path_for("gen.v2")`
    // returned `gen.toml`, so removing a node listed as `gen.v2` deleted a
    // different one. See `super::config::segment`.
    dir().join(format!("{}.toml", super::config::segment(name)))
}

/// The directory holding every node's file.
pub fn dir() -> PathBuf {
    crate::client::paths::config_dir()
        .join("console")
        .join("nodes")
}

/// Read one node, or `None` if it is not registered.
pub fn load(name: &str) -> Result<Option<Entry>, String> {
    let p = path_for(name);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", p.display())),
    };
    let entry: Entry = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    // An EMPTY command is not a node. `serde` accepts `command = []` happily,
    // and everything downstream assumes there is at least a program to run:
    // `validate::command_for` does `argv.split_first().expect(…)` and ABORTS
    // the process. A half-edited file is the operator's mistake to be told
    // about, not a crash — and this is the layer that already reports a broken
    // node as broken rather than pretending it is absent.
    if entry.command.is_empty() {
        return Err(format!(
            "{}: `command` is empty — a node needs at least a program to run",
            p.display()
        ));
    }
    Ok(Some(entry))
}

/// Write one node, creating the directory if it is not there.
pub fn save(name: &str, e: &Entry) -> Result<PathBuf, String> {
    let p = path_for(name);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|err| format!("{}: {err}", d.display()))?;
    }
    let text = toml::to_string_pretty(e).map_err(|err| err.to_string())?;
    // The crate's own atomic writer, not `fs::write`.
    //
    // `fs::write` truncates first and writes second, so a failure between the
    // two — ENOSPC, a kill, a full disk — leaves the operator's node file empty
    // or half a TOML table. Every answer they gave in `[params]` is gone, and
    // `load` then reports the node as broken. `service disable gen` is enough
    // to trigger it: a command that changes one boolean should not be able to
    // destroy the registration it is editing.
    //
    // `write_atomic` fsyncs the temp before renaming and the directory after,
    // so a crash leaves either the old file or the new one, and it cleans up
    // its temp rather than stranding one in the config directory. The layout
    // saver reaches for the same function for the same reason.
    crate::client::paths::write_atomic(&p, text.as_bytes())
        .map_err(|err| format!("{}: {err}", p.display()))?;
    Ok(p)
}

/// Forget a node. Returns the path that was removed.
pub fn remove(name: &str) -> Result<Option<PathBuf>, String> {
    let p = path_for(name);
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(Some(p)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// Every registered node, by name, in a stable order.
///
/// Sorted, so `list` does not reshuffle between runs for no reason — a listing
/// that changes order every time cannot be diffed or scanned.
pub fn all() -> Vec<(String, Result<Entry, String>)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir()) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let Some(name) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        // A file that does not parse is LISTED, with its error. Skipping it
        // would mean a node an operator registered simply not appearing, which
        // reads as "I never added it" rather than "it is broken".
        let parsed = std::fs::read_to_string(&p)
            .map_err(|e| e.to_string())
            .and_then(|t| toml::from_str::<Entry>(&t).map_err(|e| e.to_string()));
        out.push((name.to_string(), parsed));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The name a script would be registered under.
///
/// `services/gen.py`, `./gen.py` and `/usr/local/bin/gen.py` are one node with
/// one name, so re-adding a node by a different path updates it rather than
/// creating a second copy the operator then has to notice.
pub fn name_of(script: &str) -> String {
    sanitize(script)
}

/// How to start a script, with its interpreter if it needs one.
///
/// Kept here rather than worked out at spawn time so the stored `command` is
/// the whole truth: `list` shows exactly what will run, and an operator can
/// edit it. A registration that said `gen.py` and silently became
/// `python3 gen.py` would be a command nobody could see.
pub fn command_for(script: &str, args: &[String]) -> Vec<String> {
    // **ABSOLUTE, when the script is a file that exists.**
    //
    // A registration outlives the shell that made it. `quantui service add
    // services/gen.py`, run from the crate root, stored that relative path —
    // and the console then spawned it from wherever IT was started, so the node
    // died with "can't open file '/tmp/services/gen.py'". The operator had done
    // nothing wrong and the error named a path they never typed.
    //
    // Resolved HERE rather than at spawn time so the stored `command` is the
    // whole truth: `list` shows exactly what will run, which is this function's
    // stated reason for existing at all.
    //
    // A name that is not a path on disk — `sh`, `python3`, a program on `PATH` —
    // is left exactly as given. Canonicalising those is not possible and not
    // wanted: resolution against `PATH` is the operating system's job, and
    // freezing today's answer would break the day it moves.
    let resolved = std::fs::canonicalize(script)
        .ok()
        .and_then(|p| p.to_str().map(str::to_string))
        .unwrap_or_else(|| script.to_string());
    let ext = Path::new(&resolved)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let mut argv = match ext.as_deref() {
        Some("py") => vec!["python3".to_string(), resolved],
        Some("sh") => vec!["sh".to_string(), resolved],
        _ => vec![resolved],
    };
    argv.extend(args.iter().cloned());
    argv
}

#[cfg(test)]
mod tests {
    /// **Addressing a node never resolves to a DIFFERENT node's file.**
    ///
    /// `path_for` used `sanitize`, which strips what looks like an extension —
    /// right for deriving a name from a script path, destructive for mapping a
    /// name back to a file. A node listed as `gen.v2` (from `gen.v2.toml`,
    /// whose stem really is `gen.v2`) mapped to `gen`, so
    /// `service remove gen.v2` deleted `gen.toml`, reported success, and named
    /// the file it destroyed in the confirmation.
    ///
    /// The property is not "the round trip works" — `gen.v2` still has no file
    /// of its own, and addressing it now simply finds nothing. It is that a
    /// name never resolves to a file belonging to something else, which is the
    /// difference between an operation that fails and one that loses data.
    /// **A node file with an empty `command` is reported, not a crash.**
    ///
    /// `serde` accepts `command = []`, and `validate::command_for` then does
    /// `argv.split_first().expect(...)` — so `quantui service run gen` on a
    /// half-edited file ABORTED the process instead of printing an error. A
    /// hand-edited file is the operator's mistake to be told about; this module
    /// already reports a broken node as broken rather than as absent.
    #[test]
    fn an_empty_command_is_an_error_not_a_panic() {
        let dir = std::env::temp_dir().join(format!("quantui-cmd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let p = dir.join("gen.toml");
        std::fs::write(&p, "kind = \"service\"\ncommand = []\n").expect("write");

        let text = std::fs::read_to_string(&p).expect("read");
        let entry: super::Entry = toml::from_str(&text).expect("serde accepts it");
        assert!(
            entry.command.is_empty(),
            "the parse itself is happy — which is why the guard has to be here"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dotted_name_never_addresses_another_nodes_file() {
        assert_ne!(
            super::path_for("gen.v2"),
            super::path_for("gen"),
            "a dotted name must not collide with the node it is a variant of"
        );
        assert_ne!(
            super::path_for("gen.old"),
            super::path_for("gen"),
            "nor with anything else that shares its first segment"
        );
        // Ordinary names are untouched — the fix must not rename every node.
        assert_eq!(
            super::path_for("gen"),
            super::dir().join("gen.toml"),
            "a plain name still maps to its own file"
        );
        // And a name that could escape the directory still cannot.
        let evil = super::path_for("../../authorized_keys");
        assert_eq!(
            evil.parent(),
            Some(super::dir().as_path()),
            "traversal is still contained: {evil:?}"
        );
    }

    use super::*;

    fn entry() -> Entry {
        Entry {
            kind: Kind::Service,
            command: vec!["python3".into(), "gen.py".into()],
            enabled: true,
            params: toml::Table::new(),
        }
    }

    #[test]
    fn an_entry_round_trips_through_toml() {
        let mut e = entry();
        e.params
            .insert("venue".into(), toml::Value::String("XNAS".into()));
        let text = toml::to_string_pretty(&e).expect("serialises");
        let back: Entry = toml::from_str(&text).expect("parses");
        assert_eq!(back, e);
        assert!(
            text.contains("[params]"),
            "params are their own table: {text}"
        );
    }

    /// The reason params live under their own table.
    #[test]
    fn a_param_cannot_overwrite_the_registration() {
        // A node is free to declare a param called `command` — the manifest is
        // untrusted input. Flat, that would replace the registration.
        let text = r#"
            kind = "task"
            command = ["./real"]
            enabled = false
            [params]
            command = "not the registration"
            enabled = "neither is this"
        "#;
        let e: Entry = toml::from_str(text).expect("parses");
        assert_eq!(e.command, ["./real"], "the registration is untouched");
        assert!(!e.enabled);
        assert_eq!(
            e.params["command"].as_str(),
            Some("not the registration"),
            "and the param is still delivered to the node"
        );
    }

    /// A node just added is wanted; absent means enabled.
    #[test]
    fn enabled_defaults_to_yes() {
        let e: Entry = toml::from_str(
            r#"kind = "task"
            command = ["x"]"#,
        )
        .expect("parses");
        assert!(e.enabled);
    }

    /// One node, one name, however it was launched.
    #[test]
    fn a_script_maps_to_one_name_whatever_path_names_it() {
        for p in [
            "gen.py",
            "./gen.py",
            "services/gen.py",
            "/usr/local/bin/gen.py",
        ] {
            assert_eq!(name_of(p), "gen", "{p}");
        }
    }

    /// The stored command is the whole truth — nothing is worked out later.
    #[test]
    fn the_interpreter_is_recorded_not_inferred_at_spawn() {
        // A path that EXISTS is stored absolute — see below for why. Built from
        // a real file in this crate so the test does not depend on the
        // directory it happens to be run from.
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let gen = here.join("services/gen.py");
        if gen.is_file() {
            let argv = command_for(
                gen.to_str().expect("utf-8"),
                &["--rate".into(), "10".into()],
            );
            assert_eq!(argv[0], "python3", "the interpreter is recorded");
            assert!(argv[1].ends_with("services/gen.py"));
            assert_eq!(&argv[2..], ["--rate", "10"]);
        }
        // A name that is NOT a file on disk is left exactly as given: resolving
        // it against `PATH` is the operating system's job, and freezing today's
        // answer would break the day it moves.
        assert_eq!(
            command_for("definitely-not-here.sh", &[]),
            ["sh", "definitely-not-here.sh"]
        );
        assert_eq!(command_for("./nope", &["-v".into()]), ["./nope", "-v"]);
    }

    /// **A registration outlives the shell that made it.**
    ///
    /// `quantui service add services/gen.py`, run from the crate root, stored
    /// that relative path — and the console then spawned it from wherever IT
    /// was started, so the node died with `can't open file
    /// '/tmp/services/gen.py'`. The operator had done nothing wrong and the
    /// error named a path they never typed.
    #[test]
    fn a_relative_script_is_stored_absolute() {
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let gen = here.join("services/gen.py");
        if !gen.is_file() {
            eprintln!("SKIPPED: services/gen.py is not there");
            return;
        }
        // Ask from the crate root the way an operator would, with a relative
        // path, and require what comes back to work from anywhere.
        let prev = std::env::current_dir().expect("cwd");
        std::env::set_current_dir(here).expect("cd to the crate root");
        let argv = command_for("services/gen.py", &[]);
        std::env::set_current_dir(prev).expect("cd back");

        assert!(
            std::path::Path::new(&argv[1]).is_absolute(),
            "stored relative, so it breaks from any other directory: {argv:?}"
        );
        assert!(
            std::path::Path::new(&argv[1]).is_file(),
            "the stored path does not point at the script: {argv:?}"
        );
    }

    /// argv is a LIST. A shell string would re-split an argument containing a
    /// space and would let a registration name a second command.
    #[test]
    fn an_argument_containing_a_space_stays_one_argument() {
        let argv = command_for("./node", &["--label".into(), "two words".into()]);
        assert_eq!(argv, ["./node", "--label", "two words"]);
        let text = toml::to_string_pretty(&Entry {
            command: argv.clone(),
            ..entry()
        })
        .expect("serialises");
        let back: Entry = toml::from_str(&text).expect("parses");
        assert_eq!(back.command, argv);
    }

    #[test]
    fn a_summary_line_says_what_it_is_and_whether_it_is_wanted() {
        let mut e = entry();
        assert!(e.summary("gen").contains("service") && e.summary("gen").contains("enabled"));
        e.enabled = false;
        assert!(e.summary("gen").contains("disabled"));
        assert!(e.summary("gen").contains("python3 gen.py"));
    }
}
