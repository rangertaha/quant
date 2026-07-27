//! Console **behaviour settings** — the operator's `console/settings.json`.
//!
//! Sits beside `console/keybindings.json` and follows the same rules: read if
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
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            slide_ms: super::ui::SLIDE_MS,
            keys_height_pct: 75,
        }
    }
}

/// The defaults, as a file — see [`super::config`], which writes it on first
/// run. Held here rather than there so the template sits beside the struct it
/// has to keep agreeing with.
pub fn default_file() -> String {
    let d = Settings::default();
    // The deprecated key is NOT written into a fresh file — it is accepted for
    // the files that already have it, not offered to new ones.
    format!("{{\n  \"slide_ms\": {}\n}}\n", d.slide_ms)
}

/// The settings file's path under a config directory.
pub fn path(config_dir: &Path) -> std::path::PathBuf {
    config_dir.join("console").join("settings.json")
}

/// Load the settings, falling back to defaults for anything not set.
///
/// A parse failure warns on stderr and yields defaults rather than propagating:
/// the console must still start. Silence would be worse — an operator whose
/// settings are being ignored deserves to know why.
pub fn load(config_dir: &Path) -> Settings {
    let p = path(config_dir);
    let Ok(text) = std::fs::read_to_string(&p) else {
        return Settings::default();
    };
    match serde_json::from_str::<Settings>(&text) {
        Ok(s) => {
            if text.contains("keys_height_pct") {
                eprintln!(
                    "⚠ {}: keys_height_pct no longer does anything — the find \
                     palette is a centred float now. The bottom drawer's share \
                     of the screen is theme.drawer_pct.",
                    p.display()
                );
            }
            s
        }
        Err(e) => {
            eprintln!("⚠ {}: {e} — console defaults used", p.display());
            Settings::default()
        }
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

    #[test]
    fn an_absent_file_is_the_defaults_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Settings::default());
        assert_eq!(Settings::default().slide_ms, super::super::ui::SLIDE_MS);
    }

    #[test]
    fn a_setting_overrides_its_default_and_the_rest_stand() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), r#"{ "slide_ms": 0 }"#);
        let s = load(dir.path());
        assert_eq!(s.slide_ms, 0, "animation configured off");
        assert_eq!(
            s.keys_height_pct,
            Settings::default().keys_height_pct,
            "an unset field keeps its default"
        );
        write(dir.path(), "{}");
        assert_eq!(load(dir.path()), Settings::default(), "empty = defaults");
    }

    /// A typo must not stop the console starting — and must not pass silently
    /// either, or an operator would wonder why their setting does nothing.
    #[test]
    fn a_malformed_file_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "{ not json");
        assert_eq!(load(dir.path()), Settings::default());
        // An unknown key is a typo, not a feature — refused, defaults used.
        write(dir.path(), r#"{ "slyde_ms": 10 }"#);
        assert_eq!(load(dir.path()), Settings::default());
    }
}
