//! The console's **config files** — where they live, and what they say when
//! nobody has said otherwise.
//!
//! Seven files under `<config>/console/`, all optional and all following the same
//! contract: read if present, defaults if not, and a malformed one warns rather
//! than refusing to start.
//!
//! | File | Holds | Written by |
//! |---|---|---|
//! | `settings.toml` | console behaviour | [`super::settings`] |
//! | `widgets.toml` | which widgets can be placed | [`super::widget::kind`] |
//! | `theme.toml` | colours and the frame | [`super::paint::theme`] |
//! | `keybindings.toml` | key → action overlay | [`super::input::trie`] |
//! | `commands.toml` | the operator's words for what a command does | [`super::input::command`] |
//! | `actions.toml` | what `Enter` offers on a grid's selection | [`super::widget::action`] |
//! | `middleware.toml` | layers in the path of every action event | [`super::input::middleware`] |
//!
//! **They are SEEDED on first run.** A console whose defaults live only in the
//! binary offers nothing to open: the operator's first move is to invent a file
//! from documentation, and the first thing they get wrong is its shape. A file
//! that is already there and already correct turns the same task into editing a
//! line. Seeding never changes what the console does — every default written
//! here is the value it would have used anyway, which is the invariant the tests
//! below hold.
//!
//! One table, not one seeding routine per module: a copy of "write it if it is
//! missing" per file is that many places for the rule to drift. [`all`] is the
//! table; a new config file is one entry there and nothing else.

use std::path::{Path, PathBuf};

/// Read a console config file, preferring TOML and accepting the JSON an
/// existing install already has.
///
/// **The files are TOML** because they are HAND-EDITED and JSON cannot carry a
/// comment. Nobody ever chose JSON — `serde_json` was already a dependency for
/// the wire format, so config cost nothing — and the tell was that
/// `theme::default_file` carried a comment IN THE SOURCE apologising that it
/// could not put one in the file. Being able to explain a setting where the
/// operator will actually read it is the point.
///
/// TOML rather than something else: already a dependency, already what the
/// ENGINE's config uses, and already familiar from Cargo. Its weak spot is deep
/// nesting and every one of these files is shallow, so it never bites.
///
/// No flag day. An operator with a working `settings.toml` keeps it working:
/// `.toml` wins if present, `.json` is read if not, and nothing here ever
/// rewrites either. Only `.toml` is ever SEEDED, so new installs get the format
/// that can explain itself and old ones are left alone.
pub fn read(config_dir: &Path, stem: &str) -> Option<(PathBuf, Text)> {
    let dir = config_dir.join("console");
    let toml = dir.join(format!("{stem}.toml"));
    if let Ok(text) = std::fs::read_to_string(&toml) {
        return Some((toml, Text::Toml(text)));
    }
    let json = dir.join(format!("{stem}.json"));
    let text = std::fs::read_to_string(&json).ok()?;
    Some((json, Text::Json(text)))
}

/// A config file's contents, tagged with how to parse it.
///
/// Tagged by the EXTENSION it was found under rather than sniffed from the
/// content: a file named `.toml` that happens to parse as JSON is still a
/// mistake worth reporting, and guessing would make the error message depend on
/// the typo rather than on the name.
pub enum Text {
    Toml(String),
    Json(String),
}

impl Text {
    /// Deserialize into `T`, reporting which parser refused it.
    pub fn parse<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
        match self {
            Text::Toml(t) => toml::from_str(t).map_err(|e| e.to_string()),
            Text::Json(t) => serde_json::from_str(t).map_err(|e| e.to_string()),
        }
    }

    /// The raw text, for a caller that parses it itself.
    pub fn raw(&self) -> &str {
        match self {
            Text::Toml(t) | Text::Json(t) => t,
        }
    }
}

/// One config file: where it goes, the text to write when it is absent, and
/// enough about it that a consumer never has to re-type the list.
///
/// `stem` and `template` are here because the list was being hand-copied. Three
/// places had to enumerate "all the config files" — the parser class test, the
/// empty-on-purpose class test, and the startup health re-check — and each kept
/// its own array, so `commands`, `actions` and `middleware` were seeded and read
/// while being checked by none of them. The registry now carries what its
/// consumers need, and they iterate it.
pub struct File {
    pub path: PathBuf,
    pub default: String,
    /// The file name without its extension — what [`read`] takes.
    pub stem: &'static str,
    /// EMPTY ON PURPOSE: shipped entirely commented out, so it is a starting
    /// point to uncomment rather than a set of values it pins.
    ///
    /// An active line pins the value: a later change to the built-in default
    /// would never reach an operator who had started the console once, and they
    /// would have no way to know why. `theme.toml` shipped
    /// `border_type = "plain"` uncommented and did exactly that.
    pub template: bool,
}

/// Every console config file, in the order they are reported.
pub fn all(config_dir: &Path) -> Vec<File> {
    vec![
        File {
            path: super::settings::path(config_dir),
            default: super::settings::default_file(),
            stem: "settings",
            template: false,
        },
        File {
            path: super::paint::theme::path(config_dir),
            default: super::paint::theme::default_file(),
            stem: "theme",
            template: true,
        },
        // `sources.toml` is gone with the driver-per-kind data layer. Its
        // replacement is a DIRECTORY — one file per node, named for it — so
        // that adding, copying and deleting one is a file operation and "which
        // nodes do I have" is an `ls`. See docs/planning/console-plugins.md.
        //
        // Not seeded as an empty list in the meantime: a config file that
        // describes a subsystem which does not exist is worse than no file,
        // because an operator will fill it in and wonder why nothing happens.
        //
        // Not a template — it is asserted elsewhere to bind nothing, which is a
        // stronger statement than being commented out.
        // The WIDGET CATALOGUE — what `alt-d` offers. Not a template: every
        // other seeded file ships commented out so it pins nothing, but a
        // commented-out catalogue offers nothing to place at all.
        File {
            path: super::widget::kind::path(config_dir),
            default: super::widget::kind::default_file(),
            stem: "widgets",
            template: false,
        },
        File {
            path: super::input::trie::path(config_dir),
            default: super::input::trie::default_file(),
            stem: "keybindings",
            template: false,
        },
        File {
            path: super::input::command::path(config_dir),
            default: super::input::command::default_file(),
            stem: "commands",
            template: true,
        },
        File {
            path: super::widget::action::path(config_dir),
            default: super::widget::action::default_file(),
            stem: "actions",
            template: true,
        },
        File {
            path: super::input::middleware::path(config_dir),
            default: super::input::middleware::default_file(),
            stem: "middleware",
            template: true,
        },
    ]
}

/// Whether this file — or its JSON predecessor — is already there.
///
/// Seeding checks BOTH spellings. An operator upgrading with a working
/// `settings.toml` must not find a `settings.toml` appear beside it and quietly
/// take precedence: they would edit the file they know and watch nothing
/// happen, which is the worst outcome available from a format migration.
fn already_configured(path: &Path) -> bool {
    path.exists() || path.with_extension("json").exists()
}

/// Write every config file that is missing. Returns the ones created.
///
/// Best effort in every direction: a read-only or unreachable config directory
/// is not a reason to refuse to start, and the built-in defaults apply either
/// way — this only ever affects whether there is a file to EDIT.
pub fn ensure(config_dir: &Path) -> Vec<PathBuf> {
    let mut made = Vec::new();
    for f in all(config_dir) {
        if already_configured(&f.path) {
            continue;
        }
        let Some(dir) = f.path.parent() else { continue };
        if std::fs::create_dir_all(dir).is_err() {
            continue;
        }
        if std::fs::write(&f.path, &f.default).is_ok() {
            made.push(f.path);
        }
    }
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First run leaves every file behind, and a second run changes nothing.
    #[test]
    fn a_fresh_config_directory_is_scaffolded_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let made = ensure(dir.path());
        assert_eq!(
            made.len(),
            all(dir.path()).len(),
            "every file in the registry written"
        );
        for f in all(dir.path()) {
            assert!(f.path.exists(), "{} exists", f.path.display());
        }
        assert!(
            ensure(dir.path()).is_empty(),
            "a second run writes nothing — an operator's edits are theirs"
        );
    }

    /// What is seeded must LOAD as the defaults. A template that drifted from
    /// the built-ins would silently change the console on its second run — the
    /// one failure mode that makes scaffolding worse than nothing.
    #[test]
    fn every_seeded_file_parses_back_to_the_built_in_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        ensure(dir.path());

        assert_eq!(
            super::super::settings::load(dir.path()).0,
            super::super::settings::Settings::default()
        );
        // The theme's fields are all optional, so the seeded file must leave the
        // built-in palette exactly as it was.
        let seeded = super::super::paint::theme::load(dir.path());
        let built_in = super::super::paint::theme::default_theme();
        assert_eq!(seeded.accent, built_in.accent);
        assert_eq!(seeded.bg, built_in.bg);
        assert_eq!(seeded.border_type, built_in.border_type);
        assert_eq!(seeded.borders, built_in.borders);

        // The WIDGET CATALOGUE is the one seeded file that is not a template,
        // so it is also the one where "seeding changes nothing" has to be
        // checked against the list itself rather than against a parse: what it
        // writes must be exactly what the console offers with no file at all.
        let (seeded, said) = super::super::widget::kind::load(dir.path());
        assert!(said.is_empty(), "the seeded catalogue complained: {said:?}");
        let (built_in, _) = super::super::widget::kind::load(&dir.path().join("no-such-directory"));
        assert_eq!(
            seeded, built_in,
            "the seeded catalogue is not the built-in one"
        );

        // The keybindings file is an OVERLAY: seeding one that rebound anything
        // would be the scaffold quietly changing the keys.
        let text =
            std::fs::read_to_string(super::super::input::trie::path(dir.path())).expect("read");
        assert!(
            super::super::input::trie::load_bindings(&text).is_empty(),
            "the seeded overlay binds nothing: {text}"
        );
    }

    /// A TOML config file is checked with the TOML parser.
    ///
    /// Regression: the startup health re-check called `serde_json::from_str` on
    /// `settings` and `theme` — both of which are TOML and are seeded by
    /// `ensure` — so on every run after the first they were reported `Down`
    /// with "not JSON: expected value at line 1 column 1" while loading
    /// perfectly. A board that calls a working file broken trains the operator
    /// to ignore it.
    #[test]
    fn a_seeded_toml_file_is_readable_by_the_parser_its_name_implies() {
        let dir = tempfile::tempdir().expect("tempdir");
        ensure(dir.path());
        // From the REGISTRY, not a hand-typed list. The list was copied into
        // three places and every one of them was missing the files added most
        // recently — which are exactly the ones least likely to have been tried.
        for stem in all(dir.path()).into_iter().map(|f| f.stem) {
            let (path, text) =
                read(dir.path(), stem).unwrap_or_else(|| panic!("{stem} was seeded"));
            assert!(
                matches!(text, Text::Toml(_)),
                "{stem} is TOML, so it must not be read as JSON: {path:?}"
            );
            assert!(
                text.parse::<toml::Value>().is_ok(),
                "{stem} parses with its own parser: {path:?}"
            );
            // And the mistake the re-check made: it does NOT parse as JSON, so
            // anything checking it that way reports a working file as broken.
            assert!(
                serde_json::from_str::<serde_json::Value>(text.raw()).is_err(),
                "{stem}: this is why the JSON check was always wrong"
            );
        }
    }

    /// The templates that are EMPTY ON PURPOSE contain no active setting.
    ///
    /// Four of the seeded files exist to be read and uncommented, not to take
    /// effect: theme, commands, actions and middleware. Their own docs say so,
    /// and the reason is that an active line PINS the value — a later change to
    /// the built-in default would never reach an operator who had started the
    /// console once, and they would have no way to know why.
    ///
    /// `theme.toml` shipped `border_type = "plain"` uncommented, which pinned it
    /// exactly that way. The round-trip test above could not catch it: it compares
    /// the seeded file against the built-in default, and they agreed — the pinning
    /// only bites when the default LATER changes.
    ///
    /// `keybindings.toml` and `settings.toml` are deliberately not in this
    /// list: the first is asserted to bind nothing by the test above, and the
    /// second ships two active keys whose values ARE the built-in defaults and
    /// are round-tripped against them.
    #[test]
    fn the_empty_on_purpose_templates_have_no_active_setting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let templates = all(dir.path())
            .into_iter()
            .filter(|f| f.template)
            .map(|f| (f.stem, f.default));
        let mut checked = 0;
        for (name, text) in templates {
            checked += 1;
            for (n, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                // A bare section header carries no value, so it pins nothing.
                if line.starts_with('[') && line.ends_with(']') {
                    continue;
                }
                panic!(
                    "{name}.toml line {}: `{line}` is active, which pins it — \
                     comment it out",
                    n + 1
                );
            }
        }
        assert!(checked >= 4, "the registry lost its templates");
    }

    /// Every seeded file parses — an operator opening one should find a starting
    /// point, not a parse error to fix first.
    #[test]
    fn every_default_is_valid_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        for f in all(dir.path()) {
            assert_eq!(
                f.path.extension().and_then(|e| e.to_str()),
                Some("toml"),
                "{} is seeded as TOML",
                f.path.display()
            );
            toml::from_str::<toml::Value>(&f.default)
                .unwrap_or_else(|e| panic!("{} is not TOML: {e}", f.path.display()));
        }
    }

    /// The point of the move: these files are HAND-EDITED, and the format was
    /// chosen so they can explain themselves where the operator will read it.
    /// A seeded file with no comment in it is a missed opportunity, not a
    /// stylistic preference — `theme::default_file` used to carry a comment in
    /// the SOURCE apologising that JSON could not hold one.
    #[test]
    fn every_seeded_file_explains_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        for f in all(dir.path()) {
            assert!(
                f.default.lines().any(|l| l.trim_start().starts_with('#')),
                "{} carries no comment — the reason for TOML",
                f.path.display()
            );
        }
    }

    /// An existing install is not broken by the move. `.toml` wins, `.json` is
    /// still read, and seeding leaves an operator's `.json` alone rather than
    /// dropping a `.toml` beside it that would silently take precedence — they
    /// would edit the file they know and watch nothing happen.
    #[test]
    fn a_json_install_keeps_working_and_is_not_shadowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let json = super::super::settings::path(dir.path()).with_extension("json");
        std::fs::create_dir_all(json.parent().expect("parent")).expect("mkdir");
        std::fs::write(&json, r#"{ "slide_ms": 42 }"#).expect("write");

        let made = ensure(dir.path());
        assert!(
            !made.iter().any(|p| p.file_stem() == json.file_stem()),
            "no settings.toml was dropped beside the operator's settings.json"
        );
        assert_eq!(
            super::super::settings::load(dir.path()).0.slide_ms,
            42,
            "and their file is still the one being read"
        );
    }

    /// A config directory that cannot be written is not fatal.
    /// The table in this module's header lists EVERY file [`all`] seeds.
    ///
    /// A class test, because the drift already happened: the header said "four
    /// files" and named four while `all` had grown to six. A table that is wrong
    /// about what the console reads is worse than no table — it is the first
    /// place someone looks for the name of a file to create, and it sent them to
    /// a file that does not exist while omitting two that do.
    #[test]
    fn the_header_table_names_every_file_that_is_seeded() {
        let source = include_str!("config.rs");
        let header: String = source
            .lines()
            .take_while(|l| l.starts_with("//!"))
            .collect::<Vec<_>>()
            .join("\n");
        let dir = std::path::Path::new("/tmp");
        let files = all(dir);
        for f in &files {
            let name = f.path.file_name().expect("a file name").to_string_lossy();
            assert!(
                header.contains(&format!("`{name}`")),
                "`{name}` is seeded but not in the header table"
            );
        }
        // And the count in the prose matches, so the sentence and the table
        // cannot disagree either.
        let n = files.len();
        let word = [
            "", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight",
        ]
        .get(n)
        .copied()
        .unwrap_or("");
        assert!(
            !word.is_empty() && header.contains(&format!("{word} files under")),
            "the header should open with \"{word} files under\" for {n} files"
        );
    }

    /// The ARCHITECTURE doc's config table names every file too.
    ///
    /// Same class as the module-header test above, one level out. That table is
    /// where someone reads what the console configures before they open any
    /// code, and it had drifted two files and a whole file format behind: it
    /// said "Four optional files" and listed four `.json` names while `all`
    /// returned seven `.toml` ones.
    #[test]
    fn the_architecture_doc_names_every_file_that_is_seeded() {
        let doc = include_str!("../../docs/architecture.md");
        // The TABLE, not the whole document. Prose elsewhere mentions several of
        // these files, so a whole-document search passed while the table itself
        // was two rows short — which is the thing an operator actually reads.
        let table: String = doc
            .lines()
            .skip_while(|l| !l.starts_with("| File | Holds |"))
            .take_while(|l| l.starts_with('|'))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!table.is_empty(), "the config table is still in the doc");
        let dir = std::path::Path::new("/tmp");
        for f in all(dir) {
            let name = f.path.file_name().expect("a file name").to_string_lossy();
            assert!(
                table.contains(&format!("`{name}`")),
                "`{name}` is seeded but is not a row in the doc's config table"
            );
        }
        // And no reference to the format they were migrated OFF, which is what
        // made the stale table actively misleading rather than merely short.
        for stale in [
            "`settings.json`",
            "`theme.json`",
            "`sources.json`",
            "`keybindings.json`",
        ] {
            assert!(
                !doc.contains(stale),
                "{stale} is the pre-TOML spelling — the doc sends the operator to \
                 a file the console only reads as a fallback"
            );
        }
    }

    /// Every command a seeded TEMPLATE names must resolve in the real registry.
    ///
    /// This is the class behind a whole family of bugs, not one instance. The
    /// templates are hand-written strings that DUPLICATE the command registry —
    /// `keybindings.toml` names actions, `commands.toml` names commands to
    /// describe, and every file's comments point at `:verbs` — and nothing
    /// linked the two. So `:sources` and `:new` could be deleted from
    /// [`super::super::input::command::ALL`] while a fresh install went on seeding a
    /// keybinding for them: the operator presses the key, nothing happens, and
    /// the file they were told to read says it should. Worse, an unknown
    /// binding action is only reported when the KEY IS PRESSED, so the seeded
    /// lie is silent until someone trips over it.
    ///
    /// Now removing a command fails the build here instead of shipping.
    ///
    /// Deliberately a test and not a generator: the templates are prose as much
    /// as they are config, and prose is worth writing by hand. What must not be
    /// by hand is the CHECK that the prose is still true.
    #[test]
    fn no_seeded_template_names_a_command_that_does_not_exist() {
        // What an action may name: a `:` command (by any spelling — an alias
        // resolves), or one of the tree verbs the window layer handles itself.
        // The verb list is DERIVED from the built-in bindings rather than
        // re-typed here, or this test would be a third copy of the same list
        // and free to drift exactly like the templates did.
        let verbs: std::collections::HashSet<String> =
            super::super::input::trie::default_bindings_with("alt")
                .into_iter()
                .flat_map(|b| {
                    let first = b.action.split_whitespace().next().unwrap_or("").to_string();
                    [b.action, first]
                })
                .collect();
        let is_action = |name: &str| {
            super::super::input::command::resolve(name).is_some() || verbs.contains(name)
        };
        // `key = "value"`, with any trailing comment ignored — the templates
        // show their examples as commented-out config, which is exactly the
        // form that goes stale unnoticed.
        let value_of = |line: &str, key: &str| -> Option<String> {
            let (k, v) = line.split_once('=')?;
            (k.trim() == key).then_some(())?;
            let v = v.trim_start();
            let rest = v.strip_prefix('"')?;
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        };

        let dir = std::path::Path::new("/tmp");
        let mut checked = 0usize;
        for f in all(dir) {
            let file = f
                .path
                .file_name()
                .expect("a file name")
                .to_string_lossy()
                .to_string();
            let mut in_descriptions = false;
            for (n, line) in f.default.lines().enumerate() {
                let at = format!("{file} line {}", n + 1);
                // A commented-out example is still a claim about what exists.
                let bare = line.trim().trim_start_matches('#').trim();

                // 1. A binding's action — `action = "close"`.
                if let Some(v) = value_of(bare, "action") {
                    let verb = v.split_whitespace().next().unwrap_or(&v);
                    checked += 1;
                    assert!(
                        is_action(verb),
                        "{at}: action `{verb}` is neither a `:` command nor a tree verb \
                         — this template seeds a key that does nothing"
                    );
                }

                // 2. A pane kind — `kind = "table"`. The authoritative list is
                //    `kind::catalog`, and a template naming anything else seeds
                //    a pane that draws as missing.
                if let Some(v) = value_of(bare, "kind") {
                    checked += 1;
                    assert!(
                        super::super::widget::kind::is_known(&v),
                        "{at}: `{v}` is not a pane kind this console can place"
                    );
                }

                // 3. `commands.toml`'s description keys, which are command
                //    names — the loader reports an unknown one at runtime, and
                //    a SEEDED file must never be the thing that trips it.
                if bare.starts_with("[descriptions]") {
                    in_descriptions = true;
                } else if in_descriptions {
                    if let Some((k, _)) = bare.split_once('=') {
                        let k = k.trim();
                        let is_name = !k.is_empty()
                            && k.chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '!');
                        if is_name {
                            checked += 1;
                            assert!(
                                super::super::input::command::resolve(k).is_some(),
                                "{at}: `{k}` is described in commands.toml but is not a command"
                            );
                        }
                    }
                }

                // 4. A command named in PROSE — the templates spell one as
                //    `` `:verb` ``, so the backtick is what makes this precise
                //    enough to run over free text without matching every colon
                //    in a sentence.
                for m in line.split("`:").skip(1) {
                    let verb: String = m
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                        .collect();
                    // `` `:` `` on its own is the concept, not a command.
                    if verb.is_empty() {
                        continue;
                    }
                    checked += 1;
                    assert!(
                        super::super::input::command::resolve(&verb).is_some(),
                        "{at}: this template tells the operator about `:{verb}`, \
                         which is not a command"
                    );
                }
            }
        }
        // The scan finding nothing would make every assertion above vacuous,
        // which is the failure mode a class test has that a normal one does not.
        assert!(
            checked >= 8,
            "the scan matched {checked} names — it has stopped reading the templates"
        );
    }

    #[test]
    fn an_unwritable_directory_is_survivable() {
        assert!(ensure(Path::new("/proc/nonexistent-quant-console")).is_empty());
    }
}
