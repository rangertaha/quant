//! **Middleware** — layers wrapped around the action-event seam.
//!
//! [`super::super::widget::action`] gave the console a way to SAY what the operator did with a
//! selection; nothing consumed it. A layer here is the other half: something
//! that sits in the path of every published event and does something with it.
//!
//! # The shape
//!
//! One trait, [`Middleware`], with one required method. A layer sees an event
//! and returns it, and returning `None` SWALLOWS it — the stack folds, outermost
//! first, exactly the way an HTTP middleware stack does, so it needs no
//! explaining. This is the event-side half of the `Middleware` trait in
//! `docs/planning/architecture-elm.md`; when the Elm loop lands, that trait's
//! `before`/`after` wrap `update` and this one keeps wrapping the seam.
//!
//! A layer may observe and it may swallow. It may **not rewrite an event into a
//! different one** — a layer that changed the event under a listener would make
//! "what happened" depend on which layers were configured, which is exactly the
//! property that makes a middleware stack debuggable when it holds. The
//! signature returns the event so a layer can decorate an envelope (a sequence
//! number, a timestamp); the rule is about the event's identity, and the tests
//! below hold it for the layers that ship.
//!
//! # Why the file sink is the first one
//!
//! Because an action event is *evidence*. `Enter` on a grid says "do this to
//! these rows" and the console publishes it to a snapshot key that a listener
//! may or may not be reading. The in-memory log is bounded at 200 and dies with
//! the process, so the question an operator actually asks afterwards — "what did
//! I fire, and when?" — has no answer at all. A file has one.
//!
//! # Rules the sink follows
//!
//! * **JSON Lines**, one event per line. Append-only, and a partial line at the
//!   tail of a killed process costs one record rather than the file.
//! * **Bounded.** It rotates at a size and keeps a fixed number of files. An
//!   unbounded log in a long-lived TUI is a disk-full waiting for a slow week,
//!   and it is the class this codebase keeps finding.
//! * **Never fatal.** A full disk, a read-only directory, a vanished parent —
//!   all are REPORTED through [`Middleware::problems`] and land on the health
//!   board. Losing the audit trail must not take the console with it.
//! * **Off unless configured.** Writing the operator's activity to disk is not a
//!   default anyone asked for.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

/// A layer in the path of every published action event.
///
/// Implement [`Middleware::event`]. Everything else has a default, so a new
/// layer inherits the contract rather than having to remember it.
pub trait Middleware {
    /// What the layer is called, for diagnostics and the health board.
    fn name(&self) -> &str;

    /// See an event. Return it to pass it on, or `None` to swallow it.
    ///
    /// Do not return a DIFFERENT event: see the module header.
    fn event(&mut self, event: Value) -> Option<Value>;

    /// Anything the layer needs to say since the last time it was asked.
    ///
    /// Drained, not accumulated — a layer failing on every event must produce
    /// one report per drain, not a list that grows until the console renders a
    /// wall of the same sentence.
    fn problems(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// A stack of layers, folded outermost-first over each event.
#[derive(Default)]
pub struct Stack {
    layers: Vec<Box<dyn Middleware>>,
}

impl Stack {
    pub fn new() -> Stack {
        Stack::default()
    }

    /// Add a layer. The first pushed is the outermost — it sees an event first.
    pub fn push(&mut self, layer: Box<dyn Middleware>) {
        self.layers.push(layer);
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// Run an event through every layer. `None` means a layer swallowed it, and
    /// the layers BELOW that one never see it — which is what swallowing means.
    pub fn event(&mut self, event: Value) -> Option<Value> {
        self.layers
            .iter_mut()
            .try_fold(event, |ev, layer| layer.event(ev))
    }

    /// Drain every layer's diagnostics, each tagged with the layer that raised
    /// it so a report names the thing to fix.
    pub fn problems(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for layer in &mut self.layers {
            let name = layer.name().to_string();
            out.extend(layer.problems().into_iter().map(|p| format!("{name}: {p}")));
        }
        out
    }
}

impl std::fmt::Debug for Stack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.layers.iter().map(|l| l.name()).collect();
        f.debug_struct("Stack").field("layers", &names).finish()
    }
}

/// How much a rotated log may occupy in total: `max_bytes * (keep + 1)`.
const DEFAULT_MAX_BYTES: u64 = 1_048_576;
const DEFAULT_KEEP: usize = 3;

/// `[log]` in `console/middleware.toml` — the file sink's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogConfig {
    /// Off unless an operator turns it on.
    #[serde(default)]
    pub enabled: bool,
    /// Where to write. Relative paths resolve under the data directory, so the
    /// common case is a bare filename and the log lands with the rest of the
    /// console's state rather than in whatever directory it was started from.
    #[serde(default)]
    pub path: Option<String>,
    /// Rotate once the file passes this size.
    #[serde(default)]
    pub max_bytes: Option<u64>,
    /// How many rotated files to keep beside the live one.
    #[serde(default)]
    pub keep: Option<usize>,
}

/// The whole middleware config file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub log: LogConfig,
}

/// The middleware file's path under a config directory.
pub fn path(config_dir: &Path) -> PathBuf {
    config_dir.join("console").join("middleware.toml")
}

/// The template, seeded on first run by [`super::super::config`].
///
/// Commented out, like the rest. Recording what an operator does to a file they
/// did not ask for is a decision they should make, not one that happens to them
/// on upgrade.
pub fn default_file() -> String {
    "# Middleware: layers in the path of every action event.\n\
     #\n\
     # An action event is what `Enter` on a grid publishes — see actions.toml.\n\
     # The console does not interpret them; these layers are what DOES something\n\
     # with them.\n\
     #\n\
     # `log` appends every event to a file as JSON Lines, so \"what did I fire,\n\
     # and when\" has an answer after the console exits. It is OFF by default:\n\
     # the in-memory log is bounded and dies with the process, which is the\n\
     # right default for activity nobody asked to have recorded.\n\
     \n\
     # [log]\n\
     # enabled   = true\n\
     # # Relative paths resolve under the data directory.\n\
     # path      = \"console/actions.jsonl\"\n\
     # # Rotate at this size, keeping `keep` files beside the live one. Total\n\
     # # disk is max_bytes * (keep + 1).\n\
     # max_bytes = 1048576\n\
     # keep      = 3\n"
        .to_string()
}

/// Read the config, with anything unreadable reported rather than swallowed.
pub fn load(config_dir: &Path) -> (Config, Vec<String>) {
    let Some((p, text)) = super::super::config::read(config_dir, "middleware") else {
        return (Config::default(), Vec::new());
    };
    match text.parse::<Config>() {
        Ok(c) => (c, Vec::new()),
        Err(e) => (
            Config::default(),
            vec![format!("{}: {e} — no middleware", p.display())],
        ),
    }
}

/// Build the configured stack. `data_dir` resolves a relative log path.
pub fn build(cfg: &Config, data_dir: &Path) -> Stack {
    let mut stack = Stack::new();
    if cfg.log.enabled {
        stack.push(Box::new(FileSink::from_config(&cfg.log, data_dir)));
    }
    stack
}

/// Appends every event to a rotating JSON Lines file.
///
/// See the module header for why each rule is here. The short version: this is
/// an audit trail, so it must survive a crash, must not fill a disk, and must
/// never be the reason the console stops.
pub struct FileSink {
    path: PathBuf,
    max_bytes: u64,
    keep: usize,
    problems: Vec<String>,
    /// Set after the first failure so a broken path reports once rather than
    /// once per keystroke. Cleared by a write that succeeds, so a transient
    /// failure is reported again if it comes back.
    quiet: bool,
}

impl FileSink {
    /// A sink writing to `path`, with the defaults for size and retention.
    pub fn new(path: impl Into<PathBuf>) -> FileSink {
        FileSink {
            path: path.into(),
            max_bytes: DEFAULT_MAX_BYTES,
            keep: DEFAULT_KEEP,
            problems: Vec::new(),
            quiet: false,
        }
    }

    /// Rotate at `max_bytes`, keeping `keep` files beside the live one.
    ///
    /// `keep = 0` means no rotation at all: the file grows without bound. That
    /// is a thing an operator can legitimately want when something else is
    /// managing the file (logrotate, a tmpfs), so it is allowed — but it is not
    /// reachable by accident, because an ABSENT `keep` takes the bounded
    /// default rather than zero.
    pub fn bounded(mut self, max_bytes: u64, keep: usize) -> FileSink {
        self.max_bytes = max_bytes;
        self.keep = keep;
        self
    }

    fn from_config(cfg: &LogConfig, data_dir: &Path) -> FileSink {
        let named = cfg.path.as_deref().unwrap_or("console/actions.jsonl");
        let p = Path::new(named);
        let path = if p.is_absolute() {
            p.to_path_buf()
        } else {
            data_dir.join(p)
        };
        FileSink::new(path).bounded(
            cfg.max_bytes.unwrap_or(DEFAULT_MAX_BYTES),
            cfg.keep.unwrap_or(DEFAULT_KEEP),
        )
    }

    /// Where it writes — for `:health` and for the tests.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Roll `p` → `p.1` → `p.2` … dropping the oldest, if the live file has
    /// grown past its limit.
    ///
    /// Best effort by design: if a rename fails the sink keeps appending to the
    /// file it has. An oversized log is a much smaller problem than an action
    /// that went unrecorded because rotation could not proceed.
    fn rotate_if_needed(&self) {
        if self.keep == 0 {
            return;
        }
        let Ok(md) = std::fs::metadata(&self.path) else {
            return;
        };
        if md.len() < self.max_bytes {
            return;
        }
        let numbered = |i: usize| {
            let mut s = self.path.clone().into_os_string();
            s.push(format!(".{i}"));
            PathBuf::from(s)
        };
        // Oldest first, so nothing is overwritten before it has been moved.
        let _ = std::fs::remove_file(numbered(self.keep));
        for i in (1..self.keep).rev() {
            let _ = std::fs::rename(numbered(i), numbered(i + 1));
        }
        let _ = std::fs::rename(&self.path, numbered(1));
    }

    fn append(&mut self, line: &str) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)?;
            }
        }
        self.rotate_if_needed();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        // One write, so two events cannot interleave into one line.
        f.write_all(format!("{line}\n").as_bytes())
    }
}

impl Middleware for FileSink {
    fn name(&self) -> &str {
        "log"
    }

    fn event(&mut self, event: Value) -> Option<Value> {
        // A sink OBSERVES. The event goes on to the next layer and to the
        // snapshot whether or not the write worked — a failed audit write must
        // not also delete the thing it failed to record.
        let line = event.to_string();
        match self.append(&line) {
            Ok(()) => self.quiet = false,
            Err(e) => {
                if !self.quiet {
                    self.problems.push(format!(
                        "{}: {e} — actions are not being recorded",
                        self.path.display()
                    ));
                    self.quiet = true;
                }
            }
        }
        Some(event)
    }

    fn problems(&mut self) -> Vec<String> {
        std::mem::take(&mut self.problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(p: &Path) -> Vec<Value> {
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("a JSON line"))
            .collect()
    }

    #[test]
    fn the_sink_appends_one_json_line_per_event() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("actions.jsonl");
        let mut sink = FileSink::new(&p);
        sink.event(json!({"event": "row.open", "rows": ["a"]}));
        sink.event(json!({"event": "row.copy", "rows": ["b", "c"]}));

        let got = lines(&p);
        assert_eq!(got.len(), 2, "one line each, appended");
        assert_eq!(got[0]["event"], "row.open");
        assert_eq!(got[1]["rows"], json!(["b", "c"]));
        assert!(sink.problems().is_empty());
    }

    /// The event reaches the snapshot whether or not the file write worked, and
    /// the layer says so ONCE rather than once per keystroke.
    #[test]
    fn a_failing_write_is_reported_once_and_does_not_swallow_the_event() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A path whose parent is a FILE: `create_dir_all` cannot succeed.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "not a directory").expect("write");
        let mut sink = FileSink::new(blocker.join("actions.jsonl"));

        for _ in 0..5 {
            assert!(
                sink.event(json!({"event": "row.open"})).is_some(),
                "the event still goes on to the snapshot"
            );
        }
        let problems = sink.problems();
        assert_eq!(problems.len(), 1, "said once, not five times: {problems:?}");
        assert!(problems[0].contains("not being recorded"), "{problems:?}");
        assert!(sink.problems().is_empty(), "and drained, not accumulated");
    }

    /// The log is BOUNDED. This is the class the codebase keeps finding: a
    /// long-lived TUI appending to a file with no limit is a disk-full waiting
    /// for a slow week.
    #[test]
    fn the_log_rotates_and_keeps_a_fixed_number_of_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("actions.jsonl");
        // Tiny limit, so one event per file.
        let mut sink = FileSink::new(&p).bounded(10, 2);
        for i in 0..8 {
            sink.event(json!({"i": i}));
        }

        assert!(p.exists(), "the live file");
        let rotated: Vec<PathBuf> = (1..=4)
            .map(|i| dir.path().join(format!("actions.jsonl.{i}")))
            .filter(|q| q.exists())
            .collect();
        assert_eq!(
            rotated.len(),
            2,
            "keep = 2 beside the live one: {rotated:?}"
        );

        // And the ones kept are the RECENT ones — a rotation that kept the
        // oldest would answer "what did I just do" with last week's file. Said
        // as the ORDERING rather than as indices: the rotation runs before the
        // append, so exactly which event lands in which file depends on the byte
        // sizes, and pinning those would make the test about `serde_json`'s
        // spacing rather than about the log staying in order.
        let live = lines(&p);
        assert_eq!(live.last().expect("an event")["i"], 7, "newest is live");
        let prev = lines(&dir.path().join("actions.jsonl.1"));
        let oldest = lines(&dir.path().join("actions.jsonl.2"));
        let i = |v: &Value| v["i"].as_u64().expect("an index");
        assert!(
            i(oldest.last().expect("an event")) < i(prev.first().expect("an event")),
            "`.2` is older than `.1`"
        );
        assert!(
            i(prev.last().expect("an event")) < i(live.first().expect("an event")),
            "and `.1` is older than the live file"
        );
    }

    /// `keep = 0` is an operator saying "something else manages this file", not
    /// an accident — an ABSENT `keep` takes the bounded default.
    #[test]
    fn rotation_is_only_disabled_by_asking_for_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = LogConfig {
            enabled: true,
            path: Some("a.jsonl".into()),
            max_bytes: Some(10),
            keep: None,
        };
        let sink = FileSink::from_config(&cfg, dir.path());
        assert_eq!(sink.keep, DEFAULT_KEEP, "absent means bounded");

        let mut sink = FileSink::new(dir.path().join("b.jsonl")).bounded(10, 0);
        for i in 0..5 {
            sink.event(json!({"i": i}));
        }
        assert_eq!(lines(&dir.path().join("b.jsonl")).len(), 5, "no rotation");
        assert!(!dir.path().join("b.jsonl.1").exists());
    }

    /// A relative path lands in the data directory, not in whatever directory
    /// the console happened to be started from.
    #[test]
    fn a_relative_log_path_resolves_under_the_data_directory() {
        let data = Path::new("/var/lib/quant");
        let cfg = LogConfig {
            enabled: true,
            path: Some("console/actions.jsonl".into()),
            ..LogConfig::default()
        };
        assert_eq!(
            FileSink::from_config(&cfg, data).path(),
            Path::new("/var/lib/quant/console/actions.jsonl")
        );

        // And the default path is relative too, for the same reason.
        let cfg = LogConfig {
            enabled: true,
            ..LogConfig::default()
        };
        assert!(
            FileSink::from_config(&cfg, data)
                .path()
                .starts_with("/var/lib/quant"),
            "the default is not CWD-relative"
        );

        // An absolute path is taken as given.
        let cfg = LogConfig {
            enabled: true,
            path: Some("/tmp/elsewhere.jsonl".into()),
            ..LogConfig::default()
        };
        assert_eq!(
            FileSink::from_config(&cfg, data).path(),
            Path::new("/tmp/elsewhere.jsonl")
        );
    }

    /// Swallowing stops the fold: the layers BELOW never see it.
    #[test]
    fn a_layer_that_swallows_stops_the_ones_below_it() {
        struct Swallow;
        impl Middleware for Swallow {
            fn name(&self) -> &str {
                "swallow"
            }
            fn event(&mut self, _: Value) -> Option<Value> {
                None
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("actions.jsonl");
        let mut stack = Stack::new();
        stack.push(Box::new(Swallow));
        stack.push(Box::new(FileSink::new(&p)));

        assert!(stack.event(json!({"event": "row.open"})).is_none());
        assert!(!p.exists(), "the sink below never saw it");

        // Outermost first: with the sink on top it records, then the swallow
        // stops it reaching the snapshot.
        let mut stack = Stack::new();
        stack.push(Box::new(FileSink::new(&p)));
        stack.push(Box::new(Swallow));
        assert!(stack.event(json!({"event": "row.open"})).is_none());
        assert_eq!(lines(&p).len(), 1, "the sink above did see it");
    }

    /// Diagnostics name the layer that raised them.
    #[test]
    fn the_stack_tags_a_problem_with_its_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").expect("write");
        let mut stack = Stack::new();
        stack.push(Box::new(FileSink::new(blocker.join("a.jsonl"))));
        stack.event(json!({"event": "e"}));

        let problems = stack.problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].starts_with("log: "), "{problems:?}");
    }

    #[test]
    fn the_shipped_template_builds_nothing_until_it_is_uncommented() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = path(dir.path());
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, default_file()).expect("write");

        let (cfg, problems) = load(dir.path());
        assert!(problems.is_empty(), "{problems:?}");
        assert!(!cfg.log.enabled, "recording is not a default");
        assert!(
            build(&cfg, dir.path()).is_empty(),
            "and no layers are built"
        );

        // Uncommented, it builds the sink.
        let live = default_file().replace("# [log]\n# enabled   = true", "[log]\nenabled = true");
        std::fs::write(&p, live).expect("write");
        let (cfg, problems) = load(dir.path());
        assert!(problems.is_empty(), "{problems:?}");
        assert!(cfg.log.enabled);
        assert!(!build(&cfg, dir.path()).is_empty());
    }

    /// A misspelt key is REPORTED, not silently ignored — the contract every
    /// config struct in this layer follows.
    #[test]
    fn a_misspelt_key_is_reported_rather_than_swallowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = path(dir.path());
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, "[log]\nenabled = true\nmax_byes = 10\n").expect("write");

        let (cfg, problems) = load(dir.path());
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(!cfg.log.enabled, "and nothing half-applied");
    }
}
