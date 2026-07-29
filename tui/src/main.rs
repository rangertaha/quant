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

    #[command(subcommand)]
    command: Option<Command>,
}

/// Subcommands. Absent means "run the console", which is what the binary is
/// for — a tool that made its main job a subcommand would be one every operator
/// types four extra characters into forever.
#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Check a node against the plugin contract and report what is wrong.
    ///
    /// With no arguments it reads stdin, so a node can be piped at it. Given a
    /// `.jsonl`/`.ndjson` file it replays a capture. Given anything else it
    /// RUNS it — `quantui validate gen.py --count 5` — because the point is to
    /// check a node you are writing.
    Validate {
        /// A capture to replay, or a node to run and its arguments.
        #[arg(
            value_name = "FILE | COMMAND",
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        args: Vec<String>,

        /// Stop after this many lines.
        ///
        /// A service is defined by not exiting, so reading to EOF would only
        /// ever terminate for nodes that are already well behaved.
        #[arg(long, short = 'n', value_name = "N", default_value_t = 200)]
        limit: usize,

        /// The node's config file [default: <config>/console/nodes/<name>.toml].
        #[arg(long, value_name = "FILE")]
        node_config: Option<std::path::PathBuf>,

        /// Ignore any stored config and validate the node as it starts bare.
        #[arg(long, conflicts_with = "node_config")]
        no_config: bool,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    // Before anything reads a path: an explicit --config has to be in place
    // first, or the files loaded during startup would come from two directories.
    if let Some(dir) = cli.config {
        client::paths::set_config_dir(dir);
    }

    if let Some(Command::Validate {
        args,
        limit,
        node_config,
        no_config,
    }) = cli.command
    {
        std::process::exit(validate(&args, limit, node_config, no_config));
    }

    // The console owns the alternate screen and restores it on every exit path,
    // so by the time an error surfaces here the terminal is usable again and a
    // plain stderr line is readable.
    if let Err(e) = console::tiling::run(cli.url.as_deref(), cli.profile.as_deref()).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// `quantui validate` — returns the process exit code.
///
/// Non-zero when anything FATAL was found, so this is usable in CI and in a
/// pre-commit hook. Warnings do not fail it: a node printing a banner on stdout
/// is worth telling someone about and is not a reason to break their build.
fn validate(
    args: &[String],
    limit: usize,
    node_config: Option<std::path::PathBuf>,
    no_config: bool,
) -> i32 {
    use quantui::node::{config, validate as v};

    let source = v::Source::from_args(args);

    // The node's stored config, by the node's NAME — `gen.py`, `./bin/gen.py`
    // and `/usr/local/bin/gen.py` are one node with one configuration, so the
    // path it was launched by must not decide which file is read.
    let (config, config_from) = if no_config {
        (config::NodeConfig::default(), None)
    } else {
        let path = node_config.unwrap_or_else(|| {
            let name = match &source {
                v::Source::Run(a) => a.first().cloned().unwrap_or_default(),
                v::Source::File(p) => p.display().to_string(),
                v::Source::Stdin => String::new(),
            };
            config::path_for(&name)
        });
        match config::NodeConfig::load(&path) {
            Ok(c) => {
                let found = path.exists().then(|| path.display().to_string());
                (c, found)
            }
            Err(e) => {
                eprintln!("error: {e}");
                return 2;
            }
        }
    };
    if let Some(p) = &config_from {
        eprintln!("config: {p}");
    }

    // The STORED values, not the effective ones: declared defaults cannot be
    // applied yet, because the manifest that declares them has not arrived.
    // That is the real order and the console will follow it too — send what is
    // stored, learn what was declared, then reconcile.
    let lines = match v::read_lines(&source, limit, &config.values) {
        Ok(l) => l,
        Err(e) => {
            // Name what it tried to do. "No such file or directory" on its own
            // does not say whether it looked for a capture or a program.
            let what = match &source {
                v::Source::Stdin => "read stdin".to_string(),
                v::Source::File(p) => format!("read {}", p.display()),
                v::Source::Run(a) => format!("run `{}`", a.join(" ")),
            };
            eprintln!("error: could not {what}: {e}");
            return 2;
        }
    };
    let report = v::validate(lines, &config);
    print!("{}", v::render(&report));
    i32::from(!report.ok())
}

#[cfg(test)]
mod tests {
    use super::KEYS_HELP;
    use quantui::console::trie::{default_bindings_with, Chord};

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
        // Every chord that starts a default binding, as `Chord` values.
        let bound: Vec<Chord> = default_bindings_with("alt")
            .into_iter()
            .filter_map(|b| b.seq.first().copied())
            .collect();
        assert!(
            bound.len() > 10,
            "the defaults did not load: {}",
            bound.len()
        );

        // The help is `KEYS: <chord> <words> · <chord> <words> · …`, and a
        // chord may be a slash-separated group (`alt-v/alt-b`). Anything that
        // parses as a chord is a claim; prose words do not parse and are
        // skipped, which is what keeps this readable rather than a grammar.
        let mut checked = 0;
        for tok in KEYS_HELP.split_whitespace().flat_map(|t| t.split('/')) {
            let tok = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            // `g t` and `F1` are single keys; `q` in "(or :q)" is a command,
            // not a chord, and is covered by the command registry's own tests.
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
}
