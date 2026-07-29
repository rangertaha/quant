//! `quantui validate` — check a node's output against the contract.
//!
//! A node author's whole feedback loop, before any of it has to work inside a
//! terminal UI. Pipe a node at it:
//!
//! ```text
//! python3 services/gen.py --count 20 | quantui validate
//! quantui validate capture.jsonl
//! ```
//!
//! This exists because of how the *last* plugin layer failed. Its contract was
//! prose — "stdout is events", "a field's type is stable" — and the only way to
//! find out you had broken it was to place a widget and see an empty pane. The
//! reference producers in `services/` still do not match the design document
//! they are named in, and nothing was able to say so. Now something can, and it
//! says which line and which field.
//!
//! Deliberately a pure function over lines ([`validate`]) with a thin shell
//! around it. Nothing here spawns a process or opens a terminal, so every rule
//! is testable directly — the seam the old data layer never had.

use std::io::BufRead;
use std::path::Path;

use super::config::NodeConfig;
use super::schema::Schema;
use super::wire::{self, Inbox, Line};

/// The `id` the validator sends its `config.set` under.
///
/// Fixed rather than random so a node's reply is recognisable in a captured
/// stream and this module stays a pure function of its input — a random id
/// would make the report differ run to run for the same node.
pub const CONFIG_ID: &str = "validate-config";

/// Where the lines come from.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// A pipe: `gen.py | quantui validate`.
    Stdin,
    /// A captured stream, replayed.
    File(std::path::PathBuf),
    /// A node, run. `argv[0]` is the program.
    Run(Vec<String>),
}

impl Source {
    /// Work out what the operator meant from what they typed.
    ///
    /// `quantui validate` reads stdin. `quantui validate capture.jsonl` replays
    /// a capture. `quantui validate gen.py --count 5` RUNS the node and reads
    /// what it says — which is the case that matters, because the whole point
    /// is to check a node you are writing, and asking an author to redirect it
    /// to a file first is asking them to do the boring half by hand.
    ///
    /// The extension decides between replay and run, because that is the one
    /// signal that is always present: an executable bit is missing on Windows
    /// and on a fresh `git clone` often enough that keying off it would make
    /// the command behave differently for different people on the same file.
    pub fn from_args(args: &[String]) -> Source {
        match args.split_first() {
            None => Source::Stdin,
            Some((first, _)) if is_capture(first) => Source::File(first.into()),
            Some(_) => Source::Run(args.to_vec()),
        }
    }
}

/// Is this a captured stream rather than something to run?
fn is_capture(path: &str) -> bool {
    matches!(
        Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("jsonl" | "ndjson" | "json" | "log" | "txt")
    )
}

/// The process to spawn for an argv.
///
/// The interpreter comes from [`super::registry::command_for`] — the SAME
/// function that records it at `add` time. Two copies would mean `list` showing
/// one command and `run` executing another, which is the kind of divergence
/// nobody notices until it matters.
fn command_for(argv: &[String]) -> std::process::Command {
    let (script, args) = argv.split_first().expect("argv is never empty here");
    let full = super::registry::command_for(script, args);
    let (program, rest) = full.split_first().expect("never empty");
    let mut cmd = std::process::Command::new(program);
    cmd.args(rest);
    cmd
}

/// Start a node with every pipe captured, its stored config already sent.
///
/// **The one place a node is started.** [`super::manager`] runs nodes for real
/// and this module checks them; if the two spawned differently — a different
/// interpreter, a different config, stderr captured in one and inherited in the
/// other — then `quantui validate` would be checking something other than what
/// the console runs, which is the one thing it must never do.
///
/// stderr is PIPED rather than inherited: a node's diagnostics belong on its own
/// health board attributed to it, and a service writing to the console's real
/// stderr would paint over the terminal the UI is drawing in.
pub(crate) fn spawn_for(
    argv: &[String],
    config: &std::collections::BTreeMap<String, serde_json::Value>,
) -> std::io::Result<std::process::Child> {
    let mut child = command_for(argv)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    // Config FIRST, down the pipe the caller may then keep. A node reads its
    // configuration before it does anything else, so this cannot wait until
    // someone happens to want the handle.
    if let Some(w) = child.stdin.as_mut() {
        write_config(w, config);
    }
    Ok(child)
}

/// Start a node and stream its stdout straight through to ours.
///
/// **Streaming, not collected.** `run` is how an operator watches a feed, so a
/// line has to appear when the node emits it, not when the process ends — and a
/// service never ends. Each line is written and FLUSHED, so `quantui service
/// run gen | head` and `… | grep` behave the way anyone would expect rather
/// than sitting silent behind a full buffer.
///
/// Returns the child's exit code. A downstream reader closing the pipe (`head`)
/// is a normal end, not an error: it exits 0 and stops the node, which is what
/// closing a pipe means.
pub fn stream(
    argv: &[String],
    config: &std::collections::BTreeMap<String, serde_json::Value>,
) -> std::io::Result<i32> {
    use std::io::Write;

    let mut child = command_for(argv)
        .stdout(std::process::Stdio::piped())
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    send_config(&mut child, config);

    let out = child.stdout.take().expect("stdout was piped");
    let stdout = std::io::stdout();
    let mut w = stdout.lock();
    for line in std::io::BufReader::new(out).lines() {
        let Ok(line) = line else { break };
        // A broken pipe is `head` having seen enough. Stop the node and report
        // success: treating it as a failure would make every `| head` an error.
        if writeln!(w, "{line}").is_err() || w.flush().is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(0);
        }
    }
    Ok(child.wait()?.code().unwrap_or(0))
}

/// Write the stored config to a child's stdin, then close it.
///
/// Sent unconditionally rather than only when a file exists, so "started with
/// no configuration" and "started with an empty configuration" look the same to
/// the node — otherwise its behaviour depends on whether a file happens to be
/// on this machine.
///
/// Closing stdin matters: a node blocking on a read that will never come is
/// indistinguishable from one that has hung.
pub(crate) fn send_config(
    child: &mut std::process::Child,
    config: &std::collections::BTreeMap<String, serde_json::Value>,
) {
    // TAKEN and dropped, which CLOSES stdin. That is what THIS caller wants: a
    // validation run has nothing further to say, and a node waiting on a pipe
    // that will never carry another line should see EOF rather than block.
    //
    // The manager wants the opposite — it keeps the handle, because an action
    // chosen on a row is delivered down it — so the WRITING half is shared and
    // the OWNING half is each caller's own.
    if let Some(mut w) = child.stdin.take() {
        write_config(&mut w, config);
    }
}

/// Write the config line to a stdin the caller owns.
pub(crate) fn write_config(
    w: &mut impl std::io::Write,
    config: &std::collections::BTreeMap<String, serde_json::Value>,
) {
    let line = serde_json::json!({
        "id": CONFIG_ID,
        "event": "config.set",
        "data": config,
    });
    let _ = writeln!(w, "{line}");
    let _ = w.flush();
}

/// Read up to `limit` lines from `source`.
///
/// **The limit is not a convenience, it is the whole reason this terminates.**
/// A service is defined by not exiting; `gen.py` streams for as long as it is
/// left running. Reading to EOF would mean the validator only ever finishes for
/// nodes that are already well behaved, which is the opposite of who needs it.
/// So it reads its fill and then kills the child.
///
/// stderr is INHERITED rather than captured: "stdout is points, stderr is
/// diagnostics" is the rule being checked, so the author should see their own
/// diagnostics on their own terminal, interleaved, exactly as they will in
/// production. Capturing it would also need a second reader thread to avoid
/// deadlocking on a full pipe, for no gain.
pub fn read_lines(
    source: &Source,
    limit: usize,
    config: &std::collections::BTreeMap<String, serde_json::Value>,
) -> std::io::Result<Vec<String>> {
    match source {
        Source::Stdin => {
            let _ = config; // nothing to send config TO on a pipe
            let stdin = std::io::stdin();
            Ok(stdin.lock().lines().take(limit).collect::<Result<_, _>>()?)
        }
        Source::File(p) => {
            let f = std::fs::File::open(p)?;
            Ok(std::io::BufReader::new(f)
                .lines()
                .take(limit)
                .collect::<Result<_, _>>()?)
        }
        Source::Run(argv) => {
            let mut child = command_for(argv)
                .stdout(std::process::Stdio::piped())
                .stdin(std::process::Stdio::piped())
                .spawn()?;
            send_config(&mut child, config);
            let out = child.stdout.take().expect("stdout was piped");
            let lines: Vec<String> = std::io::BufReader::new(out)
                .lines()
                .take(limit)
                .collect::<Result<_, _>>()
                // A read error still leaves a child to clean up, so it cannot
                // return early: an orphaned process outliving the command that
                // spawned it is how a validator run leaves a feed running.
                .unwrap_or_default();
            let _ = child.kill();
            let _ = child.wait();
            Ok(lines)
        }
    }
}

/// One thing wrong, tied to the line it was on.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    /// 1-based, so it matches what an editor and `sed -n` say.
    pub line: usize,
    /// Fatal, or a warning the node can keep running through.
    pub fatal: bool,
    pub message: String,
}

/// What a stream turned out to be.
#[derive(Debug, Default, Clone)]
pub struct Report {
    pub problems: Vec<Problem>,
    /// The schema, if one arrived. `None` is itself the most common failure.
    pub schema: Option<Schema>,
    pub points: u64,
    pub lines: u64,
    /// Distinct series seen — a cardinality reading, because "tags are low
    /// cardinality, always" is a rule a node breaks by accident and pays for
    /// in a process that runs for weeks.
    pub series: std::collections::BTreeSet<String>,
    pub inbox: Inbox,
}

impl Report {
    /// Nothing fatal. Warnings do not fail the run: a banner on stdout is worth
    /// reporting and is not a reason to call a node broken.
    pub fn ok(&self) -> bool {
        !self.problems.iter().any(|p| p.fatal)
    }
}

/// How many distinct series it takes before cardinality is worth mentioning.
///
/// Not a limit — the bus caps retention separately. This is the point at which
/// an author should be told what they are building, because the failure mode is
/// gradual: unbounded series, unbounded rows, unbounded memory, weeks later.
const CARDINALITY_HINT: usize = 1_000;

/// Validate a stream of JSONL lines against the contract and the stored config.
///
/// The config is checked against the manifest only once the manifest arrives —
/// it cannot be checked before, because the manifest IS its schema. That is the
/// same order the console will follow at runtime: send what is stored, learn
/// what was declared, then reconcile.
pub fn validate(lines: impl IntoIterator<Item = String>, config: &NodeConfig) -> Report {
    let mut r = Report::default();
    let mut declared: Option<Schema> = None;

    for (i, raw) in lines.into_iter().enumerate() {
        let n = i + 1;
        r.lines += 1;
        let env = match r.inbox.read(&raw) {
            Line::Event(e) => e,
            Line::Noise(text) if text.is_empty() => continue,
            Line::Noise(text) => {
                // Not fatal, by the rule in §8: a script printing a banner on
                // start should not take down a pipeline.
                //
                // Well-formed JSON that is simply not an envelope gets its own
                // message. It is by far the most common way a node is wrong —
                // it emits its records bare, without the `{"event":…,"data":…}`
                // around them — and telling that author "not JSON" when they
                // are plainly looking at JSON sends them hunting for a syntax
                // error that is not there.
                let why = if serde_json::from_str::<serde_json::Value>(text.trim()).is_ok() {
                    "valid JSON, but not an envelope: it needs an `event` name and \
                     its payload under `data`"
                } else {
                    "not JSON, ignored"
                };
                r.problems.push(Problem {
                    line: n,
                    fatal: false,
                    message: format!("{why} — {}", super::truncate(text.trim(), 70)),
                });
                continue;
            }
        };

        match env.event.as_str() {
            "schema" => match serde_json::from_value::<Schema>(env.data) {
                Ok(s) => {
                    for p in s.problems() {
                        r.problems.push(Problem {
                            line: n,
                            fatal: true,
                            message: format!("schema: {p}"),
                        });
                    }
                    if wire::is_guarded(&s.measurement) {
                        r.problems.push(Problem {
                            line: n,
                            fatal: true,
                            message: format!(
                                "schema: `{}` is inside the namespace that guards the \
                                 money path — the bus refuses it at publish",
                                s.measurement
                            ),
                        });
                    }
                    // An identical re-send is a NO-OP, by design: a node may
                    // re-send its schema at any time, and treating that as a
                    // change would restart every pane bound to it.
                    match &declared {
                        Some(prev) if *prev == s => {}
                        Some(_) => r.problems.push(Problem {
                            line: n,
                            fatal: false,
                            message: "schema changed mid-stream — panes bound to it \
                                      will be reconciled against the new shape"
                                .into(),
                        }),
                        None => {}
                    }
                    declared = Some(s);
                }
                Err(e) => r.problems.push(Problem {
                    line: n,
                    fatal: true,
                    message: format!("schema does not parse: {e}"),
                }),
            },
            // Reserved, and their meaning is fixed. A node may send them.
            "error" => match serde_json::from_value::<wire::WireError>(env.data) {
                // An error answering OUR `config.set` is the node refusing the
                // stored configuration, which is a different and more useful
                // thing to report than "the node emitted an error": it means
                // this config and this node cannot run together.
                Ok(w) if env.reply_to.as_deref() == Some(CONFIG_ID) => {
                    r.problems.push(Problem {
                        line: n,
                        fatal: true,
                        message: format!(
                            "the node REFUSED the stored config{}: {} ({})",
                            w.path
                                .as_deref()
                                .map(|p| format!(" at {p}"))
                                .unwrap_or_default(),
                            w.message,
                            w.code
                        ),
                    });
                }
                Ok(_) => {}
                Err(e) => r.problems.push(Problem {
                    line: n,
                    fatal: true,
                    message: format!(
                        "an `error` must be a JSON-RPC error object \
                         {{code, message, data}}: {e}"
                    ),
                }),
            },
            "log" => {}
            // Anything else is a point.
            _ => {
                let Some(s) = &declared else {
                    r.problems.push(Problem {
                        line: n,
                        fatal: true,
                        message: format!(
                            "`{}` arrived before any schema — the first line must \
                             declare the shape, or nothing can be typed",
                            env.event
                        ),
                    });
                    continue;
                };
                match s.decode_point(&env.data) {
                    Ok(p) => {
                        r.points += 1;
                        r.series.insert(p.series_key());
                    }
                    Err(e) => r.problems.push(Problem {
                        line: n,
                        fatal: true,
                        message: e.to_string(),
                    }),
                }
            }
        }
    }

    if declared.is_none() {
        r.problems.push(Problem {
            line: 0,
            fatal: true,
            message: "no schema was ever sent — a node must declare its shape \
                      before anything can read it"
                .into(),
        });
    }
    // The config, against the manifest that declares it.
    if let Some(s) = &declared {
        for p in config.problems(s) {
            r.problems.push(Problem {
                line: 0,
                fatal: p.fatal,
                message: format!("config {}: {}", p.path, p.message),
            });
        }
    }
    if r.series.len() >= CARDINALITY_HINT {
        r.problems.push(Problem {
            line: 0,
            fatal: false,
            message: format!(
                "{} distinct series — tags are meant to be LOW cardinality; an id \
                 or a timestamp in a tag is unbounded rows in a process that runs \
                 for weeks (ids go in fields)",
                r.series.len()
            ),
        });
    }
    r.schema = declared;
    r
}

/// Render a report the way the command prints it.
pub fn render(r: &Report) -> String {
    let mut out = String::new();
    for p in &r.problems {
        let tag = if p.fatal { "error" } else { "warn " };
        if p.line == 0 {
            out.push_str(&format!("{tag}  {}\n", p.message));
        } else {
            out.push_str(&format!("{tag}  line {}: {}\n", p.line, p.message));
        }
    }
    if let Some(s) = &r.schema {
        let views: Vec<&str> = s.views().iter().map(view_name).collect();
        out.push_str(&format!(
            "\n{} — {} tag(s), {} field(s), {} param(s), {} action(s)\n",
            s.measurement,
            s.tags.len(),
            s.fields.len(),
            s.params.len(),
            s.actions.len()
        ));
        out.push_str(&format!("views: {}\n", views.join(" · ")));
    }
    out.push_str(&format!(
        "\n{} line(s), {} point(s), {} series",
        r.lines,
        r.points,
        r.series.len()
    ));
    if r.inbox.noise > 0 {
        out.push_str(&format!(", {} non-JSON", r.inbox.noise));
    }
    out.push('\n');
    out.push_str(if r.ok() { "OK\n" } else { "FAILED\n" });
    out
}

fn view_name(v: &super::schema::View) -> &'static str {
    use super::schema::View as V;
    match v {
        V::Grid => "grid",
        V::Json => "json",
        V::Sparkline => "sparkline",
        V::Bars => "bars",
        V::Gauge => "gauge",
        V::Heatmap => "heatmap",
        V::Text => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r#"{"event":"schema","data":{"measurement":"quote",
        "tags":[{"id":"symbol"}],
        "fields":[{"id":"last","type":"decimal","scale":2},{"id":"size","type":"float"}]}}"#;

    fn run(lines: &[&str]) -> Report {
        validate(
            lines.iter().map(|l| l.replace('\n', "").to_string()),
            &NodeConfig::default(),
        )
    }

    fn run_with(lines: &[&str], config: &str) -> Report {
        validate(
            lines.iter().map(|l| l.replace('\n', "").to_string()),
            &NodeConfig::parse(config).expect("config parses"),
        )
    }

    #[test]
    fn a_well_formed_stream_passes() {
        let r = run(&[
            SCHEMA,
            r#"{"event":"quote","data":{"tags":{"symbol":"BTC"},"fields":{"last":"1.00"}}}"#,
            r#"{"event":"quote","data":{"tags":{"symbol":"ETH"},"fields":{"last":"2.50"}}}"#,
        ]);
        assert!(r.ok(), "{:?}", r.problems);
        assert_eq!((r.points, r.series.len()), (2, 2));
        assert_eq!(r.schema.expect("declared").measurement, "quote");
    }

    /// The most common failure, and the one the old contract could not report.
    #[test]
    fn a_stream_with_no_schema_fails_and_says_why() {
        let r = run(&[r#"{"event":"quote","data":{"fields":{"last":"1.00"}}}"#]);
        assert!(!r.ok());
        assert!(
            r.problems
                .iter()
                .any(|p| p.message.contains("before any schema")),
            "{:?}",
            r.problems
        );
        assert!(r
            .problems
            .iter()
            .any(|p| p.message.contains("no schema was ever sent")));
    }

    /// The exact bug the deleted mock's contract test caught, now catchable
    /// before anything is drawn.
    #[test]
    fn a_decimal_sent_as_a_number_is_reported_with_its_line_and_field() {
        let r = run(&[
            SCHEMA,
            r#"{"event":"quote","data":{"tags":{"symbol":"BTC"},"fields":{"last":1.0}}}"#,
        ]);
        assert!(!r.ok());
        let p = &r.problems[0];
        assert_eq!(p.line, 2, "the line number is what makes this usable");
        assert!(p.message.contains("fields.last"), "{}", p.message);
        assert!(p.message.contains("STRING"), "{}", p.message);
    }

    /// A banner does not fail a node.
    #[test]
    fn non_json_warns_and_does_not_fail() {
        let r = run(&[
            "gen.py v1 seed=42",
            SCHEMA,
            r#"{"event":"quote","data":{"tags":{"symbol":"BTC"},"fields":{"last":"1.00"}}}"#,
        ]);
        assert!(r.ok(), "a banner is not a broken node: {:?}", r.problems);
        assert_eq!(r.inbox.noise, 1);
        assert!(r
            .problems
            .iter()
            .any(|p| !p.fatal && p.message.contains("gen.py")));
        assert!(
            r.problems.iter().any(|p| p.message.contains("not JSON")),
            "a banner is not JSON at all: {:?}",
            r.problems
        );
    }

    /// An identical re-send is a no-op; a changed one is worth saying.
    #[test]
    fn re_sending_the_same_schema_is_silent_but_a_change_is_not() {
        let same = run(&[SCHEMA, SCHEMA]);
        assert!(same.ok());
        assert!(
            same.problems.is_empty(),
            "an identical re-send must not read as drift, or every pane bound to \
             it would be reconciled for nothing: {:?}",
            same.problems
        );

        let changed = run(&[
            SCHEMA,
            r#"{"event":"schema","data":{"measurement":"quote","fields":[{"id":"last","type":"float"}]}}"#,
        ]);
        assert!(changed.ok(), "drift is not fatal");
        assert!(changed
            .problems
            .iter()
            .any(|p| p.message.contains("changed mid-stream")));
    }

    #[test]
    fn the_money_path_namespace_is_refused_at_the_schema() {
        let r = run(&[r#"{"event":"schema","data":{"measurement":"order","fields":[]}}"#]);
        assert!(!r.ok());
        assert!(r
            .problems
            .iter()
            .any(|p| p.message.contains("guards the money path")));
    }

    #[test]
    fn a_malformed_schema_is_reported_rather_than_ignored() {
        let r = run(&[r#"{"event":"schema","data":{"measurement":""}}"#]);
        assert!(!r.ok());
        assert!(r.problems.iter().any(|p| p.message.contains("no name")));

        let unparseable =
            run(&[r#"{"event":"schema","data":{"fields":[{"id":"x","type":"blob"}]}}"#]);
        assert!(!unparseable.ok());
        assert!(unparseable
            .problems
            .iter()
            .any(|p| p.message.contains("does not parse")));
    }

    /// The rule an author breaks by accident and pays for weeks later.
    #[test]
    fn high_cardinality_is_pointed_out() {
        let mut lines = vec![SCHEMA.to_string()];
        for i in 0..CARDINALITY_HINT {
            lines.push(format!(
                r#"{{"event":"quote","data":{{"tags":{{"symbol":"S{i}"}},"fields":{{"last":"1.00"}}}}}}"#
            ));
        }
        let r = validate(lines, &NodeConfig::default());
        assert!(r.ok(), "a hint, not a failure");
        assert!(
            r.problems
                .iter()
                .any(|p| p.message.contains("LOW cardinality")),
            "{:?}",
            r.problems.last()
        );
    }

    #[test]
    fn an_error_line_must_be_a_json_rpc_error_object() {
        let bad = run(&[SCHEMA, r#"{"event":"error","data":"something went wrong"}"#]);
        assert!(!bad.ok());
        assert!(bad.problems.iter().any(|p| p.message.contains("JSON-RPC")));

        let good = run(&[
            SCHEMA,
            r#"{"event":"error","ref":"01J8","data":{"code":"invalid_params","message":"no"}}"#,
        ]);
        assert!(good.ok(), "{:?}", good.problems);
    }

    /// What the operator typed decides what happens, and the rule has to be
    /// predictable: an extension is always present, an executable bit is not.
    #[test]
    fn the_source_is_read_off_the_arguments() {
        let s =
            |a: &[&str]| Source::from_args(&a.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(s(&[]), Source::Stdin, "no arguments is a pipe");
        assert_eq!(s(&["capture.jsonl"]), Source::File("capture.jsonl".into()));
        assert_eq!(
            s(&["out.NDJSON"]),
            Source::File("out.NDJSON".into()),
            "case-insensitive"
        );
        assert_eq!(
            s(&["gen.py", "--count", "5"]),
            Source::Run(vec!["gen.py".into(), "--count".into(), "5".into()]),
            "a node is RUN, with its arguments passed through"
        );
        assert_eq!(s(&["./node"]), Source::Run(vec!["./node".into()]));
    }

    /// A script runs through its interpreter, so a missing executable bit —
    /// which does not survive every checkout, and does not exist on Windows —
    /// is not the difference between working and not.
    #[test]
    fn a_script_is_run_through_its_interpreter() {
        let argv = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let py = command_for(&argv(&["gen.py", "--count", "5"]));
        assert_eq!(py.get_program(), "python3");
        let args: Vec<_> = py.get_args().collect();
        assert_eq!(args, ["gen.py", "--count", "5"]);

        let sh = command_for(&argv(&["run.sh"]));
        assert_eq!(sh.get_program(), "sh");

        let bare = command_for(&argv(&["./node", "-v"]));
        assert_eq!(bare.get_program(), "./node");
        assert_eq!(bare.get_args().collect::<Vec<_>>(), ["-v"]);
    }

    /// Reading a capture is the same code path as reading a pipe.
    #[test]
    fn a_capture_file_is_replayed() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("capture.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                SCHEMA.replace('\n', ""),
                r#"{"event":"quote","data":{"tags":{"symbol":"BTC"},"fields":{"last":"1.00"}}}"#
            ),
        )
        .expect("written");
        let lines = read_lines(&Source::File(path), 100, &Default::default()).expect("read");
        let r = validate(lines, &NodeConfig::default());
        assert!(r.ok(), "{:?}", r.problems);
        assert_eq!(r.points, 1);
    }

    /// The limit is what makes this terminate at all: a service does not exit.
    #[test]
    fn a_node_that_never_stops_is_still_validated_and_then_killed() {
        // `yes` streams forever. Nothing it says is JSON, which is also the
        // report we expect — the point here is that the command RETURNS.
        let src = Source::Run(vec!["yes".into(), r#"{"event":"x","data":{}}"#.into()]);
        let Ok(lines) = read_lines(&src, 20, &Default::default()) else {
            return; // no `yes` on this platform; the limit is tested by the file case
        };
        assert_eq!(lines.len(), 20, "it stops at the limit rather than at EOF");
    }

    /// The most common way a node is wrong: it emits its records BARE, with no
    /// envelope around them. Telling that author "not JSON" when they are
    /// plainly looking at JSON sends them hunting for a syntax error.
    #[test]
    fn bare_json_records_are_told_apart_from_a_syntax_error() {
        let r = run(&[SCHEMA, r#"{"ts":1785327094.6,"symbol":"AAPL","last":1.0}"#]);
        let m = &r.problems[0].message;
        assert!(m.contains("valid JSON, but not an envelope"), "{m}");
        assert!(
            m.contains("`event`") && m.contains("`data`"),
            "and what is missing: {m}"
        );
    }

    /// The manifest is the schema for the config file, so the config can only
    /// be judged once the manifest has arrived.
    #[test]
    fn the_stored_config_is_checked_against_the_manifest() {
        const WITH_PARAMS: &str = r#"{"event":"schema","data":{"measurement":"quote",
            "fields":[{"id":"last","type":"float"}],
            "params":[{"id":"venue","type":"enum","of":["XCME","XNAS"],"default":"XCME"}]}}"#;

        let good = run_with(&[WITH_PARAMS], "venue = \"XNAS\"");
        assert!(good.ok(), "{:?}", good.problems);

        let bad = run_with(&[WITH_PARAMS], "venue = \"kracken\"");
        assert!(!bad.ok());
        assert!(
            bad.problems
                .iter()
                .any(|p| p.message.contains("params.venue") && p.message.contains("kracken")),
            "{:?}",
            bad.problems
        );

        // A key the node does not declare is reported and NOT fatal — never
        // delete operator config behind their back.
        let orphan = run_with(&[WITH_PARAMS], "venue = \"XCME\"\nold = 1");
        assert!(orphan.ok(), "an unknown key does not fail the node");
        assert!(orphan
            .problems
            .iter()
            .any(|p| p.message.contains("params.old")));
    }

    /// A node refusing the config is worth saying differently from a node
    /// emitting an error: it means this config and this node cannot run
    /// together.
    #[test]
    fn a_node_refusing_the_config_is_reported_as_such() {
        let r = run(&[
            SCHEMA,
            &format!(
                r#"{{"event":"error","ref":"{CONFIG_ID}","data":{{"code":"invalid_params",
                   "message":"unknown venue","path":"params.venue"}}}}"#
            ),
        ]);
        assert!(!r.ok());
        let m = &r.problems[0].message;
        assert!(m.contains("REFUSED the stored config"), "{m}");
        assert!(m.contains("params.venue"), "and where: {m}");

        // An error NOT answering our id is the node's own business.
        let other = run(&[
            SCHEMA,
            r#"{"event":"error","ref":"something-else","data":{"code":"x","message":"y"}}"#,
        ]);
        assert!(other.ok(), "{:?}", other.problems);
    }

    /// The report is what an author reads; it has to name the shape it found.
    #[test]
    fn the_rendered_report_names_the_shape_and_the_verdict() {
        let r = run(&[
            SCHEMA,
            r#"{"event":"quote","data":{"tags":{"symbol":"BTC"},"fields":{"last":"1.00"}}}"#,
        ]);
        let out = render(&r);
        assert!(out.contains("quote — 1 tag(s), 2 field(s)"), "{out}");
        // Two numeric fields, so no gauge — the report shows what this shape
        // can actually be drawn as, which is the question an author has.
        assert!(out.contains("views:") && out.contains("sparkline"), "{out}");
        assert!(
            !out.contains("gauge"),
            "two numbers cannot be one gauge: {out}"
        );
        assert!(
            out.contains("1 line(s)") || out.contains("2 line(s)"),
            "{out}"
        );
        assert!(out.trim_end().ends_with("OK"), "{out}");

        let bad = run(&[r#"{"event":"quote","data":{}}"#]);
        assert!(render(&bad).trim_end().ends_with("FAILED"));
    }
}
