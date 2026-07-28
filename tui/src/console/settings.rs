//! Console **behaviour settings** — the operator's `console/settings.toml`.
//!
//! Sits beside `console/keybindings.toml` and follows the same rules: read if
//! present, defaults if not. A missing or malformed file is not an error — a
//! console that refused to start because a preferences file had a typo would be
//! a worse console. The file itself is written on first run by
//! [`super::config`], from the same defaults this module falls back to.
//!
//! Kept deliberately small. Anything here is a *preference*, never a safety
//! control: nothing in this file can widen what the console is allowed to do.

use std::path::Path;

use serde::Deserialize;

/// Every configurable console behaviour.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// The MOD KEY the window layer is bound to — `alt` or `ctrl`.
    ///
    /// First in the file because it is the setting most likely to need changing
    /// and the one that changes the most: every window command carries it, so a
    /// terminal that eats `Alt` chords makes the whole tiling layer unreachable
    /// until this is switched. An operator who has just discovered that should
    /// find it on the first line, not hunt for it.
    ///
    /// `alt` by default — i3's own `Mod1`, and a TUI otherwise barely uses it.
    /// `ctrl` is the escape hatch for a terminal that will not deliver Alt, with
    /// a real cost: the console's text editing owns `ctrl-w`, `ctrl-u`,
    /// `ctrl-n` and `ctrl-p` inside every prompt, and those keep their editing
    /// meaning while typing whatever the mod key is. So `ctrl-w` closes a pane
    /// in normal mode and still deletes a word on the `:` line.
    ///
    /// Only these two: `Super`/Mod4 never reaches a terminal application — the
    /// window manager takes it first, which is exactly why i3 can use it and
    /// this cannot. Offering it would be offering a setting that silently does
    /// nothing.
    pub mod_key: ModKey,
    /// How long a sliding panel takes to open, in milliseconds. `0` disables
    /// the animation — for a test, a screen reader, a slow terminal, or simply
    /// an operator who does not want motion.
    pub slide_ms: u128,
    /// DEPRECATED, and accepted only so an existing file still parses.
    ///
    /// It capped the find palette, which was a sliding panel and is now a
    /// centred float — so this stopped meaning anything. The one remaining
    /// share-of-the-screen knob is `theme.drawer_pct`, which caps the bottom
    /// drawer at a quarter.
    ///
    /// Kept rather than deleted because the struct is `deny_unknown_fields` and
    /// `default_file` wrote this key on first run: removing it would make every
    /// existing settings.json fail to parse, taking `slide_ms` down with it. It
    /// is reported on load, so an operator is told it does nothing instead of
    /// wondering why — a setting that silently no-ops is the failure this note
    /// exists to avoid.
    pub keys_height_pct: u16,
    /// The console's own database — see [`Database`].
    pub database: Database,
}

/// **The internal database**: one switch, and defaults for everything else.
///
/// SurrealDB is the console's own store, not an arbitrary server an operator
/// chose to point at. Making them fill in a URL, a namespace and a database
/// name to reach something the application already owns is asking a question
/// whose answer the application knows — so the only key that normally matters
/// is `enabled`.
///
/// The other three exist for the setup that differs (a non-default port, a
/// shared instance) and are documented as such. They are NOT the way to reach
/// an arbitrary SurrealDB: that is a `[[sources]]` entry of kind `surrealdb` in
/// `sources.toml`, which takes credentials as well. This is the internal one.
///
/// **No credentials here, on purpose.** The internal database is local; a
/// deployment that needs authentication is by definition not the internal-
/// database case and belongs in `sources.toml`, where `pass` NAMES an
/// environment variable. A password field in a preferences file is an
/// invitation to write a secret into a file at whatever mode the umask gave it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Database {
    /// Whether the console offers its own database as a data source.
    ///
    /// Off by default. A source that is offered but not running answers every
    /// query with a connection error, and a dropdown entry that always fails is
    /// worse than one that is not there — an operator turns this on when they
    /// have the database, which they know and the console does not.
    pub enabled: bool,
    /// Where it listens. SurrealDB's own default.
    pub url: String,
    pub namespace: String,
    pub database: String,
}

impl Default for Database {
    fn default() -> Self {
        Database {
            enabled: false,
            url: "http://127.0.0.1:8000".into(),
            namespace: "quant".into(),
            database: "console".into(),
        }
    }
}

/// Which modifier the window layer uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModKey {
    #[default]
    Alt,
    Ctrl,
}

impl ModKey {
    /// Every supported modifier. A list that is written down is one a new
    /// variant has to be added to — and `trie`'s conflict class test walks it,
    /// so a modifier whose generated keymap collides fails the build.
    pub const ALL: [ModKey; 2] = [ModKey::Alt, ModKey::Ctrl];

    /// The token `keybindings` spells it with — `alt-h`, `ctrl-h`.
    pub fn token(self) -> &'static str {
        match self {
            ModKey::Alt => "alt",
            ModKey::Ctrl => "ctrl",
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mod_key: ModKey::Alt,
            slide_ms: super::ui::SLIDE_MS,
            keys_height_pct: 75,
            database: Database::default(),
        }
    }
}

/// The defaults, as a file — see [`super::config`], which writes it on first
/// run. Held here rather than there so the template sits beside the struct it
/// has to keep agreeing with.
pub fn default_file() -> String {
    let d = Settings::default();
    // TOML, and the comments are the whole reason. A setting an operator cannot
    // find the meaning of is a setting they will not touch — and the meaning
    // belongs next to the value, not in documentation they would have to know
    // exists.
    //
    // The deprecated key is NOT written into a fresh file: it is accepted for
    // files that already have it, never offered to new ones.
    format!(
        "\
# Console behaviour. Every key is optional; anything absent uses the built-in
# default, so an empty file is a valid file.

# THE MOD KEY — which modifier the window layer uses: \"alt\" or \"ctrl\".
#
# First, because it is the one most likely to need changing. Every window
# command carries it (mod+h focus left, mod+v split, mod+f float), so a terminal
# that swallows Alt chords leaves the whole tiling layer unreachable until this
# is switched. Use `:keys` to see how a chord actually arrived.
#
# \"alt\" is i3's own Mod1 and a TUI barely uses it otherwise. \"ctrl\" is the
# escape hatch, and it costs something: ctrl-w / ctrl-u / ctrl-n / ctrl-p keep
# their text-editing meaning inside every prompt, so ctrl-w closes a pane in
# normal mode and still deletes a word on the `:` line.
#
# Super/Mod4 is not offered: the window manager takes it before a terminal
# application ever sees it, which is why i3 can use it and this cannot.
mod_key = \"{}\"

# How long a sliding panel takes to open, in milliseconds.
# 0 disables the animation — for a test, a screen reader, a slow terminal, or
# simply not wanting motion.
slide_ms = {}

# THE CONSOLE\'S OWN DATABASE.
#
# One switch. `enabled = true` puts \"{}\" in the data-source dropdown, so a
# grid can be pointed at it and queried from the SOURCE tab — write SurrealQL,
# read the response underneath it.
#
# Off by default: a source that is offered but not running answers every query
# with a connection error, and a dropdown entry that always fails is worse than
# one that is not there. Turn it on when you have the database.
[database]
enabled = {}

# The rest is only for a setup that differs — a non-default port, a shared
# instance. Absent, these are the defaults shown.
# url = \"{}\"
# namespace = \"{}\"
# database = \"{}\"
#
# This is the INTERNAL database. To reach some other SurrealDB, add a
# [[sources]] entry of kind \"surrealdb\" to sources.toml — that form takes
# credentials too, which deliberately have no home in this file.
",
        d.mod_key.token(),
        d.slide_ms,
        super::sources::INTERNAL_DB,
        d.database.enabled,
        d.database.url,
        d.database.namespace,
        d.database.database
    )
}

/// The settings file's path under a config directory.
pub fn path(config_dir: &Path) -> std::path::PathBuf {
    config_dir.join("console").join("settings.toml")
}

/// Load the settings, falling back to defaults for anything not set, and say
/// what could not be used.
///
/// Problems are RETURNED, like every other config loader here — they go to the
/// status line and the health board through `report_config_problems`. They used
/// to go to `eprintln!` and nowhere else, which put them in the worst possible
/// place: printed before the alternate screen opens, so an operator sees them
/// for the instant before the console paints over them and can never get them
/// back. The two cases that reached are exactly the two worth keeping — a whole
/// settings file being ignored, and a setting that silently does nothing.
///
/// Defaults rather than propagating: the console must still start.
pub fn load(config_dir: &Path) -> (Settings, Vec<String>) {
    // TOML if there is one, else the JSON an existing install already has —
    // see [`super::config::read`].
    let Some((p, text)) = super::config::read(config_dir, "settings") else {
        return (Settings::default(), Vec::new());
    };
    match text.parse::<Settings>() {
        Ok(s) => {
            let mut problems = Vec::new();
            if text.raw().contains("keys_height_pct") {
                problems.push(format!(
                    "{}: keys_height_pct no longer does anything — the find \
                     palette is a centred float now. The bottom drawer's share \
                     of the screen is theme.drawer_pct.",
                    p.display()
                ));
            }
            (s, problems)
        }
        Err(e) => (
            Settings::default(),
            vec![format!("{}: {e} — console defaults used", p.display())],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, body: &str) {
        let p = path(dir);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// An OBSOLETE key is reported, so the operator can find out later why the
    /// setting they wrote does nothing.
    ///
    /// It used to go to `eprintln!` and nowhere else — printed before the
    /// alternate screen opens, so it showed for the instant before the console
    /// painted over it and could never be got back. A setting that silently does
    /// nothing is the thing this message exists for, and it was in the one place
    /// the operator cannot look it up.
    #[test]
    fn an_obsolete_key_is_reported_rather_than_flashed() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "keys_height_pct = 75\n");
        let (s, problems) = load(dir.path());
        assert_eq!(s, Settings::default(), "it is ignored");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("keys_height_pct"), "{problems:?}");
        assert!(
            problems[0].contains("drawer_pct"),
            "and names what replaced it: {problems:?}"
        );
    }

    #[test]
    fn an_absent_file_is_the_defaults_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), (Settings::default(), Vec::new()));
        assert_eq!(Settings::default().slide_ms, super::super::ui::SLIDE_MS);
    }

    #[test]
    fn a_setting_overrides_its_default_and_the_rest_stand() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "slide_ms = 0\n");
        let (s, problems) = load(dir.path());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(s.slide_ms, 0, "animation configured off");
        assert_eq!(
            s.keys_height_pct,
            Settings::default().keys_height_pct,
            "an unset field keeps its default"
        );
        write(dir.path(), "");
        assert_eq!(
            load(dir.path()),
            (Settings::default(), Vec::new()),
            "empty = defaults"
        );
    }

    /// The mod key is configurable, and it is the FIRST thing in the file —
    /// the setting most likely to need changing, by an operator who has just
    /// discovered their terminal eats Alt chords and has no tiling layer.
    #[test]
    fn the_mod_key_is_configurable_and_leads_the_file() {
        assert_eq!(Settings::default().mod_key, ModKey::Alt, "i3's own Mod1");

        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "mod_key = \"ctrl\"\n");
        assert_eq!(load(dir.path()).0.mod_key, ModKey::Ctrl);
        write(dir.path(), "mod_key = \"alt\"\n");
        assert_eq!(load(dir.path()).0.mod_key, ModKey::Alt);

        // An unknown modifier is refused rather than silently defaulted, so a
        // typo does not look like it worked. Super/Mod4 is deliberately not an
        // option: the window manager takes it before a terminal application
        // sees it, so offering it would be offering a setting that does nothing.
        write(dir.path(), "mod_key = \"super\"\n");
        let (s, problems) = load(dir.path());
        assert_eq!(s, Settings::default(), "refused, defaults");
        assert_eq!(problems.len(), 1, "and SAID so: {problems:?}");

        // FIRST in the seeded file, ahead of every other key.
        let seeded = default_file();
        let keys: Vec<&str> = seeded
            .lines()
            .filter(|l| l.contains('=') && !l.trim_start().starts_with('#'))
            .collect();
        assert!(
            keys.first().is_some_and(|l| l.starts_with("mod_key")),
            "mod_key leads the file: {keys:?}"
        );
        // And it explains itself, which is why the file is TOML at all.
        assert!(seeded.contains("# THE MOD KEY"), "{seeded}");
    }

    /// An existing install keeps working. The files moved to TOML because they
    /// are hand-edited and JSON cannot carry a comment, but an operator with a
    /// working `settings.toml` must not have it silently ignored.
    #[test]
    fn a_json_file_from_before_the_move_is_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(dir.path()).with_extension("json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, r#"{ "slide_ms": 7 }"#).unwrap();
        assert_eq!(load(dir.path()).0.slide_ms, 7, "the old file still counts");

        // And TOML wins when both exist, so a migration is a rename away.
        write(dir.path(), "slide_ms = 9\n");
        assert_eq!(load(dir.path()).0.slide_ms, 9);
    }

    /// A typo must not stop the console starting — and must not pass silently
    /// either, or an operator would wonder why their setting does nothing.
    #[test]
    fn a_malformed_file_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        // A file that cannot be used is REPORTED, not just replaced — the whole
        // file is being ignored, which is the loudest thing this loader can
        // have to say.
        write(dir.path(), "slide_ms = = 3");
        let (s, problems) = load(dir.path());
        assert_eq!(s, Settings::default());
        assert_eq!(problems.len(), 1, "{problems:?}");
        // An unknown key is a typo, not a feature — refused, defaults used.
        write(dir.path(), "slyde_ms = 10\n");
        let (s, problems) = load(dir.path());
        assert_eq!(s, Settings::default());
        assert_eq!(problems.len(), 1, "{problems:?}");
    }
}
