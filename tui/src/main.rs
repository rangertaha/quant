//! `quantui` — the operator console.
//!
//! The argument parsing and nothing else; everything the console does lives in
//! the library (see `lib.rs`), so it can be tested without a binary target.
//!
//! One command, because there is one thing to run. The console is an i3-style
//! tiling window manager over panes: the operator builds the view they want out
//! of them rather than choosing between prebuilt screens. The older
//! single-purpose TUIs that used to ship alongside it — a fixed bot table and a
//! plugin config form, both hand-drawn in raw crossterm — were removed rather
//! than ported: their content belongs in a pane.

use clap::Parser;

use quantui::node::Kind;
use quantui::{client, console};

/// The one-line key summary at the foot of `--help`.
///
/// A CONST rather than a literal in the attribute so a test can read it. It
/// advertised a `Ctrl-w` window leader long after the defaults became single
/// Alt chords, so the very first thing a new operator tried — the one binding
/// they had been told about — did nothing, and nothing in the build noticed.
/// `the_help_text_only_advertises_real_bindings` now walks it.
const KEYS_HELP: &str = "KEYS: alt-d add widget \u{b7} alt-v/alt-b split \u{b7} \
                         alt-h/j/k/l focus \u{b7} g t tab \u{b7} F1 help \u{b7} \
                         alt-q close \u{b7} alt-Q (or :q) quit";

#[derive(Parser, Debug)]
#[command(
    name = "quantui",
    version,
    about = "The operator console for quant",
    long_about = "The i3-style tiling operator console for a running `quant serve`.\n\n\
                  The server endpoint is discovered automatically: an explicit --url, \
                  then QUANT_SERVER, then a session file published by a server running \
                  as this user, then http://127.0.0.1:8088. The bearer token comes from \
                  QUANT_TOKEN or that same session file.",
    after_help = KEYS_HELP
)]
struct Cli {
    /// Server URL [default: session/QUANT_SERVER/localhost]
    #[arg(long, value_name = "URL")]
    url: Option<String>,

    /// Config directory holding `console/` [default: the per-user config dir].
    /// Missing files in it are created with their defaults on startup.
    #[arg(long, value_name = "DIR")]
    config: Option<std::path::PathBuf>,

    /// Layout profile — an independent, separately-saved workspace. Run several
    /// consoles at once, one per profile. Keybindings and theme stay shared.
    /// [default: the unnamed default layout]
    #[arg(long, short = 'p', value_name = "NAME")]
    profile: Option<String>,

    /// Run the bundled synthetic feed `services/gen.py`, for development.
    ///
    /// A flag rather than a registered node, because a generator of invented
    /// prices starting by itself is right on a laptop and wrong everywhere
    /// else. Nothing fake ever appears in a normal run: without this, the
    /// console starts only the nodes an operator registered and enabled.
    ///
    /// Registered nodes start either way — this ADDS the bundled one for the
    /// life of the process without writing it to the registry. `services/news.py`
    /// is registered the ordinary way when it is wanted, with
    /// `quantui service add`.
    #[arg(long)]
    dev: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

/// Subcommands. Absent means "run the console", which is what the binary is
/// for — a tool that made its main job a subcommand would be one every operator
/// types four extra characters into forever.
#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Manage TASK nodes — run once, produce, stop. Exiting is the result.
    #[command(subcommand)]
    Task(Verb),

    /// Manage SERVICE nodes — stay up. Exiting is a fault.
    #[command(subcommand)]
    Service(Verb),

    /// Check a stream against the plugin contract, from a pipe or a capture.
    ///
    /// For a node you have registered, `quantui service validate <name>` reads
    /// its stored command and config. This is the unregistered case: a pipe
    /// (`gen.py | quantui validate`) or a captured file.
    Validate {
        /// A capture to replay, or a node to run and its arguments.
        #[arg(
            value_name = "FILE | COMMAND",
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        args: Vec<String>,

        #[command(flatten)]
        read: ReadOpts,
    },
}

/// How much to read, and with what configuration.
#[derive(clap::Args, Debug, Clone)]
struct ReadOpts {
    /// Stop after this many lines.
    ///
    /// A service is defined by not exiting, so reading to EOF would only ever
    /// terminate for nodes that are already well behaved.
    #[arg(long, short = 'n', value_name = "N", default_value_t = 200)]
    limit: usize,

    /// A file of params to send instead of the node's stored ones.
    #[arg(long, value_name = "FILE")]
    node_config: Option<std::path::PathBuf>,

    /// Send no configuration — check the node as it starts bare.
    #[arg(long, conflicts_with = "node_config")]
    no_config: bool,
}

/// What to do with a node. The same six for a task and for a service, because
/// they are one kind of thing with one difference: what exiting means.
#[derive(clap::Subcommand, Debug)]
enum Verb {
    /// Register a script, with any arguments it should always be started with.
    Add {
        /// The script or program.
        #[arg(value_name = "SCRIPT")]
        script: String,
        /// Arguments it is always started with.
        #[arg(
            value_name = "ARGS",
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        args: Vec<String>,
        /// Replace an existing registration of the same name.
        #[arg(long)]
        force: bool,
    },
    /// Check a registered node against the contract, with its stored config.
    Validate {
        /// A registered name, or a script to check without registering it.
        #[arg(value_name = "NAME | SCRIPT")]
        target: String,
        #[command(flatten)]
        read: ReadOpts,
    },
    /// Start a node and stream what it says to stdout.
    Run {
        /// A registered name, or a script to run without registering it.
        #[arg(value_name = "NAME | SCRIPT")]
        target: String,
        #[command(flatten)]
        read: ReadOpts,
    },
    /// Forget a node.
    Remove {
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Let the console start it.
    Enable {
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Keep it registered, but do not start it.
    Disable {
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Show every registered node of this kind.
    List,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    // Before anything reads a path: an explicit --config has to be in place
    // first, or the files loaded during startup would come from two directories.
    if let Some(dir) = cli.config {
        client::paths::set_config_dir(dir);
    }

    match cli.command {
        Some(Command::Task(v)) => std::process::exit(node_verb(Kind::Task, v)),
        Some(Command::Service(v)) => std::process::exit(node_verb(Kind::Service, v)),
        Some(Command::Validate { args, read }) => {
            let source = quantui::node::validate::Source::from_args(&args);
            let name = source_name(&source);
            std::process::exit(match load_config(&name, &read) {
                Ok(c) => validate(&source, &c, read.limit),
                Err(code) => code,
            });
        }
        None => {}
    }

    // The console owns the alternate screen and restores it on every exit path,
    // so by the time an error surfaces here the terminal is usable again and a
    // plain stderr line is readable.
    if let Err(e) =
        console::layout::tiling::run(cli.url.as_deref(), cli.profile.as_deref(), cli.dev).await
    {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// The name a source is configured under.
fn source_name(source: &quantui::node::validate::Source) -> String {
    use quantui::node::validate::Source;
    match source {
        Source::Run(a) => a.first().cloned().unwrap_or_default(),
        Source::File(p) => p.display().to_string(),
        Source::Stdin => String::new(),
    }
}

/// The params to send: an explicit file, nothing, or the node's stored ones.
///
/// By the node's NAME, never by the path it was launched from — `gen.py`,
/// `./bin/gen.py` and `/usr/local/bin/gen.py` are one node with one
/// configuration, and keying off the path would give it a different one
/// depending on how it was started.
fn load_config(name: &str, read: &ReadOpts) -> Result<quantui::node::NodeConfig, i32> {
    use quantui::node::{registry, NodeConfig};

    if read.no_config {
        return Ok(NodeConfig::default());
    }
    if let Some(path) = &read.node_config {
        return match NodeConfig::load(path) {
            Ok(c) => {
                eprintln!("config: {}", path.display());
                Ok(c)
            }
            Err(e) => {
                eprintln!("error: {e}");
                Err(2)
            }
        };
    }
    match registry::load(name) {
        Ok(Some(e)) => {
            eprintln!("config: {}", registry::path_for(name).display());
            Ok(e.config())
        }
        // Not registered is not an error: checking a script before adding it is
        // the normal first thing anyone does.
        Ok(None) => Ok(NodeConfig::default()),
        Err(e) => {
            eprintln!("error: {e}");
            Err(2)
        }
    }
}

/// Validate a source and return the process exit code.
///
/// Non-zero when anything FATAL was found, so this is usable in CI and in a
/// pre-commit hook. Warnings do not fail it: a node printing a banner on stdout
/// is worth telling someone about and is not a reason to break their build.
fn validate(
    source: &quantui::node::validate::Source,
    config: &quantui::node::NodeConfig,
    limit: usize,
) -> i32 {
    use quantui::node::validate as v;

    // The STORED values, not the effective ones: declared defaults cannot be
    // applied yet, because the manifest that declares them has not arrived.
    // That is the real order and the console will follow it too — send what is
    // stored, learn what was declared, then reconcile.
    let lines = match v::read_lines(source, limit, &config.values) {
        Ok(l) => l,
        Err(e) => {
            // Name what it tried to do. "No such file or directory" on its own
            // does not say whether it looked for a capture or a program.
            eprintln!("error: could not {}: {e}", describe(source));
            return 2;
        }
    };
    let report = v::validate(lines, config);
    print!("{}", v::render(&report));
    i32::from(!report.ok())
}

fn describe(source: &quantui::node::validate::Source) -> String {
    use quantui::node::validate::Source;
    match source {
        Source::Stdin => "read stdin".to_string(),
        Source::File(p) => format!("read {}", p.display()),
        Source::Run(a) => format!("run `{}`", a.join(" ")),
    }
}

/// `quantui task|service <verb>`.
///
/// `kind` is checked against what is registered on every verb but `add`:
/// operating on the wrong kind silently is worse than being told the noun does
/// not match, and the two nouns exist precisely so the difference is visible.
fn node_verb(kind: Kind, verb: Verb) -> i32 {
    use quantui::node::{registry, validate as v};

    match verb {
        Verb::Add {
            script,
            args,
            force,
        } => {
            let name = registry::name_of(&script);
            match registry::load(&name) {
                Ok(Some(existing)) if !force => {
                    eprintln!(
                        "error: `{name}` is already registered as a {} ({}). \
                         Use --force to replace it.",
                        existing.kind,
                        existing.command.join(" ")
                    );
                    1
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    2
                }
                // Replacing KEEPS the params. The registration is what the
                // operator asked to change; their answers to the node's
                // questions are not, and silently clearing them is the class
                // this codebase keeps paying for.
                Ok(existing) => {
                    let params = existing.map(|e| e.params).unwrap_or_default();
                    let entry = registry::Entry {
                        kind,
                        command: registry::command_for(&script, &args),
                        enabled: true,
                        params,
                    };
                    match registry::save(&name, &entry) {
                        Ok(p) => {
                            println!("added {kind} `{name}` -> {}", entry.command.join(" "));
                            println!("{}", p.display());
                            0
                        }
                        Err(e) => {
                            eprintln!("error: {e}");
                            2
                        }
                    }
                }
            }
        }

        Verb::Validate { target, read } => {
            let (source, config) = match resolve(kind, &target, &read) {
                Ok(x) => x,
                Err(code) => return code,
            };
            validate(&source, &config, read.limit)
        }

        Verb::Run { target, read } => {
            let (source, config) = match resolve(kind, &target, &read) {
                Ok(x) => x,
                Err(code) => return code,
            };
            let v::Source::Run(argv) = &source else {
                eprintln!("error: `{target}` is a capture, not something to run");
                return 1;
            };
            match v::stream(argv, &config.values) {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("error: could not run `{}`: {e}", argv.join(" "));
                    2
                }
            }
        }

        // A file that does not PARSE can still be removed. Refusing would mean
        // the one command that fixes a broken registration is the one command
        // that requires it to be valid, leaving an operator to find the file
        // themselves — and `list` has just told them it is broken.
        Verb::Remove { name } => match registry::load(&name) {
            Ok(None) => {
                eprintln!("error: no node called `{name}`");
                1
            }
            Ok(Some(e)) if e.kind != kind => {
                eprintln!("error: `{name}` is a {}, not a {kind}", e.kind);
                1
            }
            Ok(Some(_)) | Err(_) => match registry::remove(&name) {
                // Says what went, because this takes the operator's stored
                // answers with it. They asked for it — but they should be able
                // to see afterwards exactly what was lost.
                Ok(Some(p)) => {
                    println!("removed {kind} `{name}` ({})", p.display());
                    0
                }
                Ok(None) => {
                    eprintln!("error: no node called `{name}`");
                    1
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    2
                }
            },
        },

        Verb::Enable { name } => set_enabled(kind, &name, true),
        Verb::Disable { name } => set_enabled(kind, &name, false),

        Verb::List => {
            let mut any = false;
            for (name, parsed) in registry::all() {
                match parsed {
                    Ok(e) if e.kind == kind => {
                        println!("{}", e.summary(&name));
                        any = true;
                    }
                    Ok(_) => {}
                    // A file that does not parse is SHOWN. Skipping it would
                    // make a node the operator registered simply not appear,
                    // which reads as "I never added it".
                    Err(e) => {
                        println!("{name:<16} {:<8} {e}", "broken");
                        any = true;
                    }
                }
            }
            if !any {
                println!("no {kind}s registered");
            }
            0
        }
    }

    // `resolve` and `set_enabled` are below.
}

/// A registered name, or a script to use without registering it.
///
/// Checking a script before adding it is the normal first thing anyone does, so
/// an unregistered target is not an error — it is run as given.
fn resolve(
    kind: Kind,
    target: &str,
    read: &ReadOpts,
) -> Result<(quantui::node::validate::Source, quantui::node::NodeConfig), i32> {
    use quantui::node::{registry, validate as v, NodeConfig};

    match registry::load(target) {
        Ok(Some(e)) if e.kind != kind => {
            eprintln!("error: `{target}` is a {}, not a {kind}", e.kind);
            Err(1)
        }
        Ok(Some(e)) => {
            if !e.enabled {
                // Warned, not refused: running a disabled node is exactly what
                // an operator does while working out why they disabled it.
                eprintln!("note: `{target}` is disabled; running it anyway");
            }
            let config = if read.no_config {
                NodeConfig::default()
            } else if let Some(p) = &read.node_config {
                NodeConfig::load(p).map_err(|err| {
                    eprintln!("error: {err}");
                    2
                })?
            } else {
                e.config()
            };
            Ok((v::Source::Run(e.command.clone()), config))
        }
        Ok(None) => {
            let source = v::Source::from_args(&[target.to_string()]);
            let config = load_config(&source_name(&source), read)?;
            Ok((source, config))
        }
        Err(e) => {
            eprintln!("error: {e}");
            Err(2)
        }
    }
}

fn set_enabled(kind: Kind, name: &str, enabled: bool) -> i32 {
    use quantui::node::registry;
    match registry::load(name) {
        Ok(None) => {
            eprintln!("error: no node called `{name}`");
            1
        }
        Ok(Some(e)) if e.kind != kind => {
            eprintln!("error: `{name}` is a {}, not a {kind}", e.kind);
            1
        }
        Ok(Some(mut e)) => {
            if e.enabled == enabled {
                println!(
                    "{kind} `{name}` is already {}",
                    if enabled { "enabled" } else { "disabled" }
                );
                return 0;
            }
            e.enabled = enabled;
            match registry::save(name, &e) {
                Ok(_) => {
                    println!(
                        "{} {kind} `{name}`",
                        if enabled { "enabled" } else { "disabled" }
                    );
                    0
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    2
                }
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::KEYS_HELP;
    use quantui::console::input::trie::{default_bindings_with, Chord};

    /// **`--help` only advertises chords that are actually bound.**
    ///
    /// The summary line is the first and often only place an operator learns
    /// the keys, and it is a string literal nothing referenced — so when the
    /// window leader changed from `Ctrl-w` to single Alt chords, every chord it
    /// named went stale at once and the build was silent about it. Someone
    /// following the help got nothing and reasonably concluded the console was
    /// broken.
    ///
    /// Parsed with `Chord::parse`, the same parser `keybindings.toml` uses, so
    /// this cannot pass on a spelling the console would not itself accept.
    #[test]
    fn the_help_text_only_advertises_real_bindings() {
        let bound: Vec<Chord> = default_bindings_with("alt")
            .into_iter()
            .filter_map(|b| b.seq.first().copied())
            .collect();
        assert!(
            bound.len() > 10,
            "the defaults did not load: {}",
            bound.len()
        );

        let mut checked = 0;
        for tok in KEYS_HELP.split_whitespace().flat_map(|t| t.split('/')) {
            let tok = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            if tok.is_empty() || tok.len() < 2 || !tok.contains('-') {
                continue;
            }
            let Some(chord) = Chord::parse(tok) else {
                panic!("`--help` names `{tok}`, which is not even a parseable chord");
            };
            assert!(
                bound.contains(&chord),
                "`--help` advertises `{tok}`, which no default binding starts with — \
                 an operator following the help would press it and get nothing"
            );
            checked += 1;
        }
        assert!(
            checked >= 6,
            "only {checked} chords checked; the help line's shape changed and this \
             test is no longer reading it"
        );
    }

    /// Every subcommand is reachable and its arguments parse.
    ///
    /// A CLI defined by derive macros can compile with a shape that panics at
    /// runtime — clap validates argument conflicts and positional ordering when
    /// it BUILDS the command, not when the file compiles.
    #[test]
    fn the_command_tree_is_well_formed() {
        use clap::CommandFactory;
        super::Cli::command().debug_assert();
    }

    /// The six verbs exist under both nouns, because a task and a service are
    /// one kind of thing with one difference.
    #[test]
    fn both_nouns_offer_the_same_verbs() {
        use clap::CommandFactory;
        let cmd = super::Cli::command();
        let verbs = |noun: &str| -> Vec<String> {
            let sub = cmd
                .get_subcommands()
                .find(|s| s.get_name() == noun)
                .unwrap_or_else(|| panic!("`{noun}` is a subcommand"));
            let mut v: Vec<String> = sub
                .get_subcommands()
                .map(|s| s.get_name().to_string())
                .collect();
            v.sort();
            v
        };
        let expected = [
            "add", "disable", "enable", "list", "remove", "run", "validate",
        ];
        assert_eq!(verbs("task"), expected);
        assert_eq!(
            verbs("service"),
            expected,
            "the two nouns must not drift apart"
        );
    }
}
