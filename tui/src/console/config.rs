//! The console's **config files** — where they live, and what they say when
//! nobody has said otherwise.
//!
//! Four files under `<config>/console/`, all optional and all following the same
//! contract: read if present, defaults if not, and a malformed one warns rather
//! than refusing to start.
//!
//! | File | Holds | Written by |
//! |---|---|---|
//! | `settings.json` | console behaviour | [`super::settings`] |
//! | `theme.json` | colours and the frame | [`super::theme`] |
//! | `sources.json` | the data sources a grid can read | [`super::sources`] |
//! | `keybindings.json` | key → action overlay | [`super::trie`] |
//!
//! **They are SEEDED on first run.** A console whose defaults live only in the
//! binary offers nothing to open: the operator's first move is to invent a file
//! from documentation, and the first thing they get wrong is its shape. A file
//! that is already there and already correct turns the same task into editing a
//! line. Seeding never changes what the console does — every default written
//! here is the value it would have used anyway, which is the invariant the tests
//! below hold.
//!
//! One table, not one seeding routine per module: four copies of "write it if it
//! is missing" is four places for the rule to drift.

use std::path::{Path, PathBuf};

/// One config file: where it goes, and the text to write when it is absent.
pub struct File {
    pub path: PathBuf,
    pub default: String,
}

/// Every console config file, in the order they are reported.
pub fn all(config_dir: &Path) -> Vec<File> {
    vec![
        File {
            path: super::settings::path(config_dir),
            default: super::settings::default_file(),
        },
        File {
            path: super::theme::path(config_dir),
            default: super::theme::default_file(),
        },
        File {
            path: super::sources::path(config_dir),
            default: super::sources::default_file(),
        },
        File {
            path: super::trie::path(config_dir),
            default: super::trie::default_file(),
        },
    ]
}

/// Write every config file that is missing. Returns the ones created.
///
/// Best effort in every direction: a read-only or unreachable config directory
/// is not a reason to refuse to start, and the built-in defaults apply either
/// way — this only ever affects whether there is a file to EDIT.
pub fn ensure(config_dir: &Path) -> Vec<PathBuf> {
    let mut made = Vec::new();
    for f in all(config_dir) {
        if f.path.exists() {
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
        assert_eq!(made.len(), all(dir.path()).len(), "all four written");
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
            super::super::settings::load(dir.path()),
            super::super::settings::Settings::default()
        );
        assert_eq!(
            super::super::sources::load(dir.path()),
            super::super::sources::builtin()
        );
        // The theme's fields are all optional, so the seeded file must leave the
        // built-in palette exactly as it was.
        let seeded = super::super::theme::load(dir.path());
        let built_in = super::super::theme::Theme::dark();
        assert_eq!(seeded.accent, built_in.accent);
        assert_eq!(seeded.bg, built_in.bg);
        assert_eq!(seeded.border_type, built_in.border_type);
        assert_eq!(seeded.borders, built_in.borders);

        // The keybindings file is an OVERLAY: seeding one that rebound anything
        // would be the scaffold quietly changing the keys.
        let text = std::fs::read_to_string(super::super::trie::path(dir.path())).expect("read");
        assert!(
            super::super::trie::load_bindings(&text).is_empty(),
            "the seeded overlay binds nothing: {text}"
        );
    }

    /// Every seeded file is valid JSON — an operator opening one should find a
    /// starting point, not a parse error to fix first.
    #[test]
    fn every_default_is_valid_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        for f in all(dir.path()) {
            serde_json::from_str::<serde_json::Value>(&f.default)
                .unwrap_or_else(|e| panic!("{} is not JSON: {e}", f.path.display()));
        }
    }

    /// A config directory that cannot be written is not fatal.
    #[test]
    fn an_unwritable_directory_is_survivable() {
        assert!(ensure(Path::new("/proc/nonexistent-quant-console")).is_empty());
    }
}
