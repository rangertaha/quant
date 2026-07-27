//! The **data sources** a grid widget can read from.
//!
//! Loaded once at startup from `console/sources.json`, alongside the other
//! console-local config. Two ship built in — SQLite and SurrealDB — so the
//! source dropdown is useful on a console that has never been configured, and
//! so the file is an override rather than a prerequisite.
//!
//! A source here is a NAME and how to reach it. What it returns is the SQL the
//! operator writes on the widget's SOURCE tab; this module only answers "what
//! can that query be run against".
//!
//! Same contract as `settings.json` and `theme.json`: read if present, defaults
//! if not, and a malformed file warns rather than refusing to start. The file is
//! written on first run by [`super::config`] — loading never writes, so asking
//! what is configured cannot change what is configured.

use std::path::Path;

use serde::Deserialize;

/// One configured data source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Source {
    /// What the dropdown shows and what a widget's `source` names.
    pub name: String,
    /// Which engine runs the query — `sqlite` | `surrealdb`.
    #[serde(default)]
    pub kind: String,
    /// Where it lives: a file path for SQLite, a URL for SurrealDB. Empty means
    /// the server's own default for that engine.
    #[serde(default)]
    pub dsn: String,
}

/// The file's shape: `{"sources": [...]}`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SourcesFile {
    sources: Vec<Source>,
}

/// The sources a console has before anyone configures one.
///
/// These are the two stores the system actually keeps queryable data in, so a
/// fresh console can point a grid at something real without an operator having
/// to discover a config file first.
pub fn builtin() -> Vec<Source> {
    vec![
        Source {
            name: "SQLite".into(),
            kind: "sqlite".into(),
            dsn: String::new(),
        },
        Source {
            name: "SurrealDB".into(),
            kind: "surrealdb".into(),
            dsn: String::new(),
        },
    ]
}

/// The sources file's path under a config directory.
pub fn path(config_dir: &Path) -> std::path::PathBuf {
    config_dir.join("console").join("sources.json")
}

/// The default file, written on first run: the built-ins, spelled out.
///
/// Seeded rather than merely defaulted-to because "configure a data source" has
/// to have somewhere to start. A console whose defaults live only in this
/// binary offers no file to open, so the operator's first move is to invent one
/// from documentation; a file that is already there and already correct turns
/// the same task into editing two lines.
pub fn default_file() -> String {
    let mut s = String::from("{\n  \"sources\": [\n");
    let all = builtin();
    for (i, src) in all.iter().enumerate() {
        let comma = if i + 1 < all.len() { "," } else { "" };
        s.push_str(&format!(
            "    {{\"name\": \"{}\", \"kind\": \"{}\", \"dsn\": \"\"}}{comma}\n",
            src.name, src.kind
        ));
    }
    s.push_str("  ]\n}\n");
    s
}

/// Load the configured sources, falling back to [`builtin`].
///
/// A file that parses REPLACES the built-ins rather than adding to them: an
/// operator who lists their sources means that list, and silently appending two
/// they did not ask for would make the file a suggestion instead of a setting.
/// An empty list is honoured the same way — it means "none".
pub fn load(config_dir: &Path) -> Vec<Source> {
    let p = path(config_dir);
    let Ok(text) = std::fs::read_to_string(&p) else {
        return builtin();
    };
    match serde_json::from_str::<SourcesFile>(&text) {
        Ok(f) => f
            .sources
            .into_iter()
            .filter(|s| !s.name.trim().is_empty())
            .collect(),
        Err(e) => {
            eprintln!("⚠ {}: {e} — built-in data sources used", p.display());
            builtin()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, body: &str) {
        let p = path(dir);
        std::fs::create_dir_all(p.parent().expect("has a parent")).expect("mkdir");
        std::fs::write(p, body).expect("write");
    }

    #[test]
    fn a_console_with_no_config_still_has_sources_to_offer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let got = load(dir.path());
        let names: Vec<&str> = got.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["SQLite", "SurrealDB"]);
        assert_eq!(got[0].kind, "sqlite");
        assert_eq!(got[1].kind, "surrealdb");
    }

    /// Loading never WRITES. Scaffolding the defaults is [`super::config`]'s
    /// job — a loader with a side effect is one that cannot be called to find
    /// out what is configured without changing what is configured.
    #[test]
    fn loading_does_not_scaffold() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(load(dir.path()), builtin());
        assert!(
            !path(dir.path()).exists(),
            "reading the sources wrote nothing"
        );
    }

    /// A config directory that cannot be written is not a reason to refuse to
    /// start: seeding is a convenience, and the built-ins are returned either
    /// way.
    #[test]
    fn an_unwritable_config_dir_still_yields_the_built_ins() {
        let got = load(Path::new("/proc/nonexistent-quant-console"));
        assert_eq!(got, builtin());
    }

    /// A configured list REPLACES the built-ins. Appending to it would mean an
    /// operator could never remove a source they do not have.
    #[test]
    fn a_configured_list_is_the_whole_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(
            dir.path(),
            r#"{"sources":[{"name":"books","kind":"sqlite","dsn":"/var/lib/quant/books.db"}]}"#,
        );
        let got = load(dir.path());
        assert_eq!(got.len(), 1, "no built-ins were added: {got:?}");
        assert_eq!(got[0].name, "books");
        assert_eq!(got[0].dsn, "/var/lib/quant/books.db");

        // Including when it is empty — that means "none", not "defaults".
        write(dir.path(), r#"{"sources":[]}"#);
        assert!(load(dir.path()).is_empty());
    }

    #[test]
    fn a_nameless_source_is_dropped_and_a_bad_file_falls_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A source with no name could not be shown or selected.
        write(
            dir.path(),
            r#"{"sources":[{"name":"  "},{"name":"ok","kind":"sqlite"}]}"#,
        );
        let got = load(dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "ok");
        // `kind` and `dsn` are optional — a name alone is a usable entry.
        assert_eq!(got[0].dsn, "");

        write(dir.path(), "{ not json");
        assert_eq!(load(dir.path()), builtin(), "a bad file is not fatal");
    }
}
