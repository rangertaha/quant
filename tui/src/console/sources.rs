//! The **data sources** a grid widget can read from.
//!
//! Loaded once at startup from `console/sources.toml`, alongside the other
//! console-local config. Two ship built in — a local SQLite file and an HTTP
//! endpoint — so the source dropdown is useful on a console that has never been
//! configured, and so the file is an override rather than a prerequisite.
//!
//! A source here is a NAME and how to reach it. What it returns is the query the
//! operator writes on the widget's SOURCE tab; this module only answers "what
//! can that query be run against".
//!
//! This is the CONFIGURATION half. The runtime half — the driver that actually
//! holds the connection — is [`super::source`], and [`Source::config`] is the
//! bridge. Keeping the two apart means a malformed config file is a parse
//! problem rather than a half-started service.
//!
//! Same contract as `settings.toml` and `theme.toml`: read if present, defaults
//! if not, and a malformed file warns rather than refusing to start. The file is
//! written on first run by [`super::config`] — loading never writes, so asking
//! what is configured cannot change what is configured.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use super::config_modal::{interval_of, interval_secs};
use super::source;

/// One configured data source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// What the dropdown shows and what a widget's `source` names.
    pub name: String,
    /// Which driver runs it. Must be one [`source::kinds`] offers; anything else
    /// is reported as a failed service naming the kind, rather than silently
    /// producing no data.
    #[serde(default)]
    pub kind: String,
    /// Where it lives: a file path for `sqlite`, a URL for `http`/`sse`.
    #[serde(default)]
    pub dsn: String,
    /// The query, for the drivers that take one. A widget may override it with
    /// what the operator types on the SOURCE tab.
    #[serde(default)]
    pub query: String,
    /// A bearer credential. Should NAME an environment variable
    /// (`"$QUANT_INFLUX_TOKEN"`) rather than hold a secret — a file in a user
    /// config directory sits at whatever mode the umask gave it, and an
    /// unresolved name fails visibly instead of sending an empty credential.
    #[serde(default)]
    pub token: String,
    /// How often a polling driver re-runs, as the same `1s`/`5m` spelling the
    /// widget's ⟳ field uses. Absent means the default interval.
    #[serde(default)]
    pub refresh: String,
    /// The namespace, for `surrealdb`. Not a secret.
    #[serde(default)]
    pub namespace: String,
    /// The database, for `surrealdb`. Not a secret.
    #[serde(default)]
    pub database: String,
    /// A username, for drivers that authenticate with a pair. A username is not
    /// a secret; the password beside it is, and must NAME an environment
    /// variable exactly as `token` must.
    #[serde(default)]
    pub user: String,
    /// A password. Should NAME an environment variable (`"$SURREAL_PASS"`) —
    /// never hold one. An unresolved name fails visibly instead of
    /// authenticating as nobody.
    #[serde(default)]
    pub pass: String,
}

impl Source {
    /// The runtime configuration this entry starts a service from.
    ///
    /// `query` and `refresh` are overridable per widget: two grids may read the
    /// same database with different SQL on different cadences, so the file's
    /// values are defaults rather than the last word.
    pub fn config(&self, query: Option<&str>, refresh: Option<&str>) -> source::Config {
        let query = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .unwrap_or(&self.query);
        // A blank override is not an override, exactly as for `query` above.
        // `or` alone kept a `Some("")`, which `interval_of` then read as "not
        // set" and answered with the GLOBAL default — so a source configured
        // `"refresh": "30s"` would have polled every second, thirty times the
        // rate the operator asked for, had any caller passed an empty string.
        // Today none does (the fetch layer filters blanks before it gets here),
        // which is exactly why this is worth closing now rather than after the
        // caller that does turns up.
        //
        // One parser, shared with the widget's ⟳ field — a second spelling of
        // "5m" here would eventually disagree with the one on screen.
        let refresh = refresh
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or(&self.refresh);
        let spelled = interval_of(Some(refresh));
        let secs = interval_secs(spelled).unwrap_or(1).max(1);
        source::Config {
            namespace: self.namespace.clone(),
            database: self.database.clone(),
            user: self.user.clone(),
            pass: self.pass.clone(),
            name: self.name.clone(),
            kind: self.kind.clone(),
            dsn: self.dsn.clone(),
            query: query.to_string(),
            token: self.token.clone(),
            every: Duration::from_secs(secs),
        }
    }

    /// Whether this build has a driver for it. A configured source whose kind
    /// nothing can run is worth saying so about at load time, not at 3am.
    pub fn is_runnable(&self) -> bool {
        source::kinds().contains(&self.kind.as_str())
    }

    /// Whether this entry has what its KIND actually needs to connect.
    ///
    /// Distinct from [`is_runnable`](Self::is_runnable), which asks only whether
    /// a driver exists for the kind. An entry can name a real driver and still
    /// be a placeholder — `{"name": "SurrealDB", "kind": "surrealdb", "dsn":
    /// ""}` is exactly that, and an earlier build seeded it into people's
    /// config. It looks like a configured source to every check that only asks
    /// about the kind, and it cannot connect to anything.
    ///
    /// This is what [`with_internal`] uses to decide whether an operator's
    /// entry really is a choice it should defer to.
    pub fn is_configured(&self) -> bool {
        let set = |v: &str| !v.trim().is_empty();
        match self.kind.as_str() {
            // Needs all three: a server, and which namespace/database on it.
            "surrealdb" => set(&self.dsn) && set(&self.namespace) && set(&self.database),
            // A URL or a file path.
            "http" | "sse" | "sqlite" => set(&self.dsn),
            // An unknown kind cannot be judged, and guessing would refuse
            // something that works.
            _ => true,
        }
    }
}

/// The cadence a seeded source polls at. Named once so [`builtin`] and
/// [`default_file`] cannot spell it differently — `config.rs` asserts the seeded
/// file parses back to exactly the built-ins, and two literals would eventually
/// drift.
const DEFAULT_REFRESH: &str = "1s";

/// The file's shape: `{"sources": [...]}`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SourcesFile {
    sources: Vec<Source>,
}

/// The sources a console has before anyone configures one.
///
/// Every entry here must be a kind [`source::build`] can actually construct —
/// asserted by a test. A dropdown offering a driver the binary does not have is
/// how "select a source, get an empty grid, with no error" happens; the previous
/// default list offered SurrealDB, which nothing could run.
pub fn builtin() -> Vec<Source> {
    vec![
        // Behind the same cargo feature as its DRIVER. Offered unconditionally,
        // a `--no-default-features` build listed SQLite in the dropdown and in
        // the seeded `sources.toml` while `source::build` returned `None` for
        // it — select it, get a failed service and an empty grid, which is
        // exactly the outcome this list's doc says it exists to prevent. The
        // guarding test asserted the property and therefore FAILED in that
        // build rather than preventing it.
        #[cfg(feature = "sqlite")]
        Source {
            name: "SQLite".into(),
            kind: "sqlite".into(),
            dsn: String::new(),
            query: String::new(),
            token: String::new(),
            refresh: DEFAULT_REFRESH.into(),
            ..Source::default()
        },
        Source {
            name: "Engine".into(),
            kind: "http".into(),
            // The engine's own address, for a console pointed at a running
            // `quant serve`. Empty by design: a default that guessed a port
            // would fail confusingly on a machine where nothing is listening.
            dsn: String::new(),
            query: String::new(),
            token: String::new(),
            refresh: DEFAULT_REFRESH.into(),
            ..Source::default()
        },
    ]
}

/// What the console's own database is called in the dropdown.
///
/// A constant because three places have to agree on it: the source this module
/// synthesises, the settings template that tells the operator what turning the
/// switch on will give them, and the guard that lets a `sources.toml` entry of
/// the same name win.
pub const INTERNAL_DB: &str = "SurrealDB";

/// The console's own database as a data source — or `None` when it is switched
/// off.
///
/// **Synthesised from `settings.toml`, not read from `sources.toml`.** It is
/// the application's own store, so making an operator write a URL, a namespace
/// and a database name to reach it is asking a question the application already
/// knows the answer to. The setting is one switch; see
/// [`settings::Database`](super::settings::Database).
///
/// An operator who defines a source of this name themselves WINS — see
/// [`with_internal`]. Their file is a setting, not a suggestion, and silently
/// shadowing an entry they wrote would make it one.
pub fn internal(db: &super::settings::Database) -> Option<Source> {
    db.enabled.then(|| Source {
        name: INTERNAL_DB.into(),
        kind: "surrealdb".into(),
        dsn: db.url.clone(),
        namespace: db.namespace.clone(),
        database: db.database.clone(),
        query: String::new(),
        // No credentials: the internal database is local, and a deployment that
        // needs authentication is by definition not this case and belongs in
        // `sources.toml`. See `settings::Database`.
        token: String::new(),
        refresh: DEFAULT_REFRESH.into(),
        ..Source::default()
    })
}

/// `configured` plus the internal database, when it is switched on and the
/// operator has not defined a source of that name themselves.
pub fn with_internal(
    mut configured: Vec<Source>,
    db: &super::settings::Database,
) -> (Vec<Source>, Vec<String>) {
    let mut problems = Vec::new();
    let Some(internal) = internal(db) else {
        return (configured, problems);
    };
    if let Some(theirs) = configured.iter_mut().find(|s| s.name == internal.name) {
        if theirs.is_configured() {
            // Theirs. A file that names a source means that source.
            return (configured, problems);
        }
        // An entry that CANNOT CONNECT is not a choice, it is a leftover — and
        // an earlier build seeded exactly this one, `dsn = ""`, into people's
        // config. Deferring to it meant the switch in settings.toml was
        // silently overridden by a placeholder the console itself had written,
        // and the operator got "no server configured" from a source they never
        // configured.
        //
        // Replaced, and SAID so: a file quietly not being used is the thing
        // that makes configuration feel arbitrary.
        problems.push(format!(
            "sources: `{}` is defined with nothing to connect to — using the              console's own database instead. Delete that entry, or fill in its              dsn/namespace/database.",
            theirs.name
        ));
        *theirs = internal;
        return (configured, problems);
    }
    configured.push(internal);
    (configured, problems)
}

/// The sources file's path under a config directory.
pub fn path(config_dir: &Path) -> std::path::PathBuf {
    config_dir.join("console").join("sources.toml")
}

/// The default file, written on first run: the built-ins, spelled out.
///
/// Seeded rather than merely defaulted-to because "configure a data source" has
/// to have somewhere to start. A console whose defaults live only in this
/// binary offers no file to open, so the operator's first move is to invent one
/// from documentation; a file that is already there and already correct turns
/// the same task into editing two lines.
pub fn default_file() -> String {
    let mut s = String::from(
        "# Data sources a grid widget can read from. Each is a NAME and how to reach it;
# what it returns is the query written on the widget's SOURCE tab.
#
# The console\'s OWN database is not listed here — it is one switch in
# settings.toml ([database] enabled). This file is for everything else.
#
# kind:    sqlite | http | surrealdb | sse
# dsn:     a file path for sqlite, a URL for http/sse/surrealdb
# query:   the default query; a widget may override it
# refresh: how often a polling driver re-runs — 1s 5s 30s 1m 5m 1h
# token:   NAMES an environment variable (\"$QUANT_INFLUX_TOKEN\"). Never put a
#          secret here: this file sits at whatever mode your umask gave it.
#
# surrealdb also takes:
#   namespace / database   which ones to run against; both required
#   user                   a username (not a secret)
#   pass                   NAMES an environment variable (\"$SURREAL_PASS\")
# It posts SurrealQL to the server\'s HTTP /sql endpoint, so dsn is
# \"http://127.0.0.1:8000\" — a ws:// RPC URL is refused by name.
",
    );
    for src in builtin() {
        s.push_str(&format!(
            "\n[[sources]]\nname = \"{}\"\nkind = \"{}\"\ndsn = \"\"\nquery = \"\"\nrefresh = \"{}\"\n",
            src.name, src.kind, src.refresh
        ));
        // A kind with required extra keys spells them out, blank. An operator
        // who has to read the header to find out that `namespace` exists is an
        // operator who selects the source and gets a config error.
        if src.kind == "surrealdb" {
            s.push_str("namespace = \"\"\ndatabase = \"\"\nuser = \"\"\npass = \"\"\n");
        }
    }
    s
}

/// Load the configured sources, falling back to [`builtin`].
///
/// A file that parses REPLACES the built-ins rather than adding to them: an
/// operator who lists their sources means that list, and silently appending two
/// they did not ask for would make the file a suggestion instead of a setting.
/// An empty list is honoured the same way — it means "none".
pub fn load(config_dir: &Path) -> Vec<Source> {
    load_reporting(config_dir).0
}

/// [`load`], plus what it could not use.
///
/// A `refresh` the interval parser cannot read falls back to the DEFAULT rate,
/// which is the right rate — but silently. `refresh = "5min"` (the unit is
/// `s|m|h`, so `min` is not one) polled every second, three hundred times what
/// the operator asked for, and nothing anywhere said the value had not been
/// understood. A fallback that is correct and unexplained is still a setting the
/// operator believes is in effect.
pub fn load_reporting(config_dir: &Path) -> (Vec<Source>, Vec<String>) {
    let Some((p, text)) = super::config::read(config_dir, "sources") else {
        return (builtin(), Vec::new());
    };
    match text.parse::<SourcesFile>() {
        Ok(f) => {
            let mut problems = Vec::new();
            let kept: Vec<Source> = f
                .sources
                .into_iter()
                .filter(|s| !s.name.trim().is_empty())
                .inspect(|s| {
                    let spelled = super::config_modal::interval_of(Some(&s.refresh));
                    if super::config_modal::interval_secs(spelled).is_none() {
                        problems.push(format!(
                            "sources.{}: refresh {:?} is not a duration like `30s`, \
                             `5m` or `1h` — polling every {} instead",
                            s.name, s.refresh, DEFAULT_REFRESH
                        ));
                    }
                })
                .collect();
            (kept, problems)
        }
        Err(e) => (
            builtin(),
            vec![format!(
                "{}: {e} — built-in data sources used",
                p.display()
            )],
        ),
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
        // SQLite is offered only when its DRIVER is compiled in, so the expected
        // list is feature-dependent — asserting it unconditionally is what made
        // this test FAIL on `--no-default-features` instead of guarding it.
        #[cfg(feature = "sqlite")]
        assert_eq!(names, ["SQLite", "Engine"]);
        #[cfg(not(feature = "sqlite"))]
        assert_eq!(names, ["Engine"], "no driver, no offer");
        // Whatever is offered, the engine is always there and every entry is
        // runnable — the property that matters in either build.
        assert!(names.contains(&"Engine"));
        assert!(got.iter().all(Source::is_runnable));
    }

    /// The dropdown and the driver registry must not drift apart. A default
    /// offering a kind the binary cannot construct is how "select a source, get
    /// an empty grid, with no error" happens — which is exactly what the
    /// previous `surrealdb` default did.
    #[test]
    fn every_built_in_source_has_a_driver_that_can_run_it() {
        for src in builtin() {
            assert!(
                src.is_runnable(),
                "`{}` is offered by default but `{}` is not a kind this build \
                 can run (have: {:?})",
                src.name,
                src.kind,
                source::kinds()
            );
            assert!(source::build(&src.config(None, None)).is_some());
        }
    }

    /// The file seeded on first run has to parse back into what produced it —
    /// a default config the loader rejects is worse than none.
    #[test]
    fn the_seeded_file_round_trips() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), &default_file());
        let got = load(dir.path());
        assert_eq!(
            got.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
            builtin().iter().map(|s| s.name.clone()).collect::<Vec<_>>()
        );
        assert_eq!(got[0].refresh, "1s");
    }

    #[test]
    fn a_widget_overrides_the_files_query_and_cadence() {
        let src = Source {
            name: "books".into(),
            kind: "sqlite".into(),
            dsn: "/var/lib/quant/books.db".into(),
            query: "SELECT 1".into(),
            token: String::new(),
            refresh: "30s".into(),
            ..Source::default()
        };
        // No override: the file's own values.
        let base = src.config(None, None);
        assert_eq!(base.query, "SELECT 1");
        assert_eq!(base.every, Duration::from_secs(30));
        // Two grids may read the same database differently.
        let mine = src.config(Some("SELECT 2"), Some("5m"));
        assert_eq!(mine.query, "SELECT 2");
        assert_eq!(mine.every, Duration::from_secs(300));
        assert_eq!(
            mine.dsn, "/var/lib/quant/books.db",
            "the DSN is not overridable"
        );
        // A blank override is not an override — an empty SOURCE tab must not
        // wipe the query the file configured. The same holds for the cadence:
        // `or` alone kept the empty string, which read as "not set" and fell to
        // the GLOBAL default, so a source configured 30s would have polled
        // thirty times as often.
        assert_eq!(src.config(Some("   "), None).query, "SELECT 1");
        assert_eq!(
            src.config(None, Some("")).every,
            Duration::from_secs(30),
            "a blank cadence keeps the file's, not the global default"
        );
        assert_eq!(src.config(None, Some("  ")).every, Duration::from_secs(30));
    }

    /// An interval the parser cannot read must not become zero: a source
    /// polling every 0s is a busy loop against whatever it reads.
    #[test]
    fn an_unparseable_interval_falls_back_rather_than_hammering() {
        let src = Source {
            name: "s".into(),
            kind: "http".into(),
            dsn: String::new(),
            query: String::new(),
            token: String::new(),
            refresh: "banana".into(),
            ..Source::default()
        };
        assert!(src.config(None, None).every >= Duration::from_secs(1));
        let zero = Source {
            refresh: "0s".into(),
            ..src
        };
        assert!(zero.config(None, None).every >= Duration::from_secs(1));
    }

    /// A credential is named, never held. The file lives in a user config
    /// directory at whatever mode the umask gave it.
    #[test]
    fn a_token_is_carried_through_as_a_reference_not_resolved_at_load() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(
            dir.path(),
            "[[sources]]\nname = \"influx\"\nkind = \"http\"\ntoken = \"$QUANT_INFLUX_TOKEN\"\n",
        );
        let got = load(dir.path());
        assert_eq!(got[0].token, "$QUANT_INFLUX_TOKEN");
        // Resolution happens in the driver, where an unset variable becomes a
        // visible failure naming it — not here, where it would be an empty
        // string indistinguishable from "no credential configured".
        assert_eq!(got[0].config(None, None).token, "$QUANT_INFLUX_TOKEN");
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

    /// An unreadable `refresh` is REPORTED, not silently defaulted.
    ///
    /// The fallback rate is right — it is the same default an unset `refresh`
    /// gets — but `refresh = "5min"` asked for five minutes and got one second,
    /// three hundred times the rate, with nothing saying the value had not been
    /// understood. A fallback that is correct and unexplained is still a setting
    /// the operator believes is in effect.
    #[test]
    fn an_unreadable_refresh_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(
            dir.path(),
            "[[sources]]\nname = \"books\"\nkind = \"http\"\nrefresh = \"5min\"\n",
        );
        let (got, problems) = load_reporting(dir.path());
        assert_eq!(got.len(), 1, "the source still loads");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("books"), "it names the source: {problems:?}");
        assert!(problems[0].contains("5min"), "and the value: {problems:?}");

        // A readable one says nothing.
        write(
            dir.path(),
            "[[sources]]\nname = \"books\"\nkind = \"http\"\nrefresh = \"5m\"\n",
        );
        assert!(load_reporting(dir.path()).1.is_empty(), "5m is fine");
        // And so does an absent one — that means the default, not a mistake.
        write(dir.path(), "[[sources]]\nname = \"books\"\nkind = \"http\"\n");
        assert!(load_reporting(dir.path()).1.is_empty(), "absent is fine");
    }

    /// A configured list REPLACES the built-ins. Appending to it would mean an
    /// operator could never remove a source they do not have.
    #[test]
    fn a_configured_list_is_the_whole_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        // `http` rather than `sqlite`: the point of this test is that a
        // configured list REPLACES the built-ins, which has nothing to do with
        // which drivers are compiled in.
        write(
            dir.path(),
            "[[sources]]\nname = \"books\"\nkind = \"http\"\ndsn = \"http://127.0.0.1:9/books\"\n",
        );
        let got = load(dir.path());
        assert_eq!(got.len(), 1, "no built-ins were added: {got:?}");
        assert_eq!(got[0].name, "books");
        assert_eq!(got[0].dsn, "http://127.0.0.1:9/books");
        assert!(got[0].is_runnable());

        // Including when it is empty — that means "none", not "defaults".
        write(dir.path(), "");
        assert!(load(dir.path()).is_empty());
    }

    #[test]
    fn a_nameless_source_is_dropped_and_a_bad_file_falls_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A source with no name could not be shown or selected.
        write(
            dir.path(),
            "[[sources]]\nname = \"  \"\n\n[[sources]]\nname = \"ok\"\nkind = \"sqlite\"\n",
        );
        let got = load(dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "ok");
        // `kind` and `dsn` are optional — a name alone is a usable entry.
        assert_eq!(got[0].dsn, "");

        write(dir.path(), "[[sources]]\nname = = broken");
        assert_eq!(load(dir.path()), builtin(), "a bad file is not fatal");
    }

    /// **The switch is the whole configuration.** Off, the console's own
    /// database is not offered at all; on, it arrives fully addressed — the
    /// operator never writes a URL, a namespace or a database name for a store
    /// the application already owns.
    #[test]
    fn the_internal_database_is_one_switch_and_needs_nothing_else() {
        use crate::console::settings::Database;

        let off = Database::default();
        assert!(!off.enabled, "off by default: an unrunnable entry is worse than none");
        assert!(internal(&off).is_none(), "not offered while switched off");

        let on = Database {
            enabled: true,
            ..Database::default()
        };
        let src = internal(&on).expect("offered once switched on");
        assert_eq!(src.name, INTERNAL_DB);
        assert_eq!(src.kind, "surrealdb");
        // Fully addressed, from the defaults — nothing left for the operator.
        assert!(!src.dsn.is_empty(), "it knows its own address");
        assert!(!src.namespace.is_empty(), "and its namespace");
        assert!(!src.database.is_empty(), "and its database");
        assert!(
            src.is_runnable(),
            "so selecting it cannot produce an unrunnable service"
        );
        // No credential is ever synthesised into a source — see
        // `settings::Database`, which deliberately has no password field.
        assert!(src.token.is_empty() && src.pass.is_empty());
    }

    /// A `sources.toml` entry of the same name WINS. An operator's file is a
    /// setting, not a suggestion, and silently shadowing what they wrote would
    /// make it one.
    #[test]
    fn an_operators_own_entry_of_the_same_name_is_not_shadowed() {
        use crate::console::settings::Database;
        let on = Database {
            enabled: true,
            ..Database::default()
        };
        // CONFIGURED — all three of the things a surrealdb source needs. An
        // entry missing any of them is a placeholder, not a choice; see below.
        let theirs = Source {
            name: INTERNAL_DB.into(),
            kind: "surrealdb".into(),
            dsn: "http://elsewhere:9999".into(),
            namespace: "theirs".into(),
            database: "theirs".into(),
            ..Source::default()
        };
        let (got, problems) = with_internal(vec![theirs], &on);
        assert_eq!(got.len(), 1, "not two entries with one name: {got:?}");
        assert_eq!(got[0].dsn, "http://elsewhere:9999", "theirs, not ours");
        assert!(problems.is_empty(), "and nothing to report: {problems:?}");
    }

    /// **A placeholder does not shadow the working one.**
    ///
    /// An earlier build seeded `{"name": "SurrealDB", "kind": "surrealdb",
    /// "dsn": ""}` into people's config. It names a real driver, so every check
    /// that asks only about the KIND treats it as configured — and it cannot
    /// connect to anything. Deferring to it meant the switch in settings.toml
    /// was silently overridden by a placeholder the console itself had written,
    /// and the operator got "no server configured" from a source they never
    /// configured.
    #[test]
    fn an_entry_with_nothing_to_connect_to_does_not_shadow_the_internal_one() {
        use crate::console::settings::Database;
        let on = Database {
            enabled: true,
            ..Database::default()
        };
        let placeholder = Source {
            name: INTERNAL_DB.into(),
            kind: "surrealdb".into(),
            dsn: String::new(),
            ..Source::default()
        };
        assert!(
            placeholder.is_runnable(),
            "the KIND is real — which is why kind alone is not enough to judge it"
        );
        assert!(!placeholder.is_configured(), "but it connects to nothing");

        let (got, problems) = with_internal(vec![placeholder], &on);
        assert_eq!(got.len(), 1, "still one entry: {got:?}");
        assert!(
            got[0].is_configured(),
            "and it is the one that can actually connect: {:?}",
            got[0]
        );
        assert!(
            problems.iter().any(|p| p.contains("nothing to connect to")),
            "and the operator is TOLD their entry was not used: {problems:?}"
        );
    }

    /// Switched on beside other sources, it JOINS them rather than replacing
    /// them — it is an addition to the file, not an override of it.
    #[test]
    fn switching_it_on_adds_to_the_configured_sources_rather_than_replacing_them() {
        use crate::console::settings::Database;
        let on = Database {
            enabled: true,
            ..Database::default()
        };
        let configured = vec![Source {
            name: "Engine".into(),
            kind: "http".into(),
            ..Source::default()
        }];
        let (got, _) = with_internal(configured.clone(), &on);
        let names: Vec<&str> = got.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Engine", INTERNAL_DB]);
        // And switched off it changes nothing at all.
        assert_eq!(
            with_internal(configured.clone(), &Database::default()).0,
            configured
        );
    }
}
