//! The `quant` binary.
//!
//! Commands: `data run/status/verify/bars` (alias `backfill`), `server` (alias
//! `serve`), `tui`, `bot validate/test/paper/live/…`, `plugin list/get/config`,
//! `user`, `group`, `tasks list/status`, `login`, `logout`, `status`, `mcp`,
//! `docs`. (`test`/`paper`/`live` now live under `bot`.) A `--completions <shell>`
//! flag prints a completion script. See docs/cli/index.md for the full reference.

use std::io::IsTerminal;
use std::path::PathBuf;

use chrono::Utc;
use clap::{Parser, Subcommand};

use quant::cli::{parse_bot_spec, parse_date};
use quant::core::{Error, Result, Symbol, TimeRange, Timeframe, Venue};
use quant::data::Catalog;

mod console;
mod tui;
mod tui_plugin;

/// The `quant` wordmark in ASCII (figlet, "slant"). Shown at the top of `--help`
/// and printed when the control plane starts. Raw string so the backslashes and
/// backtick in the art stay literal.
const WORDMARK: &str = r"                           __
  ____ ___  ______ _____  / /_
 / __ `/ / / / __ `/ __ \/ __/
/ /_/ / /_/ / /_/ / / / / /_
\__, /\__,_/\__,_/_/ /_/\__/
  /_/";

/// Print the startup banner: wordmark, version, and one-line tagline. Colour is
/// used only when stdout is a terminal, so a redirected log or a pipe stays
/// free of escape codes.
fn print_banner() {
    let v = env!("CARGO_PKG_VERSION");
    if std::io::stdout().is_terminal() {
        println!("\n\x1b[36;1m{WORDMARK}\x1b[0m");
        println!("  \x1b[2mv{v} · event-driven algorithmic trading\x1b[0m\n");
    } else {
        println!("\n{WORDMARK}\n  v{v} · event-driven algorithmic trading\n");
    }
}

/// Reused across commands so the timeframe help lists the valid values in one
/// place. `Timeframe`'s own `FromStr` still does the parsing and error.
const TF_HELP: &str = "Bar interval: 1m, 5m, 15m, 1h, 6h, 1d";
const SYMBOL_HELP: &str = "Instrument, e.g. BTC-USD (base-quote, always hyphenated)";
const DATE_HELP: &str = "Date as YYYY-MM-DD";

#[derive(Parser)]
#[command(
    name = "quant",
    version,
    before_help = WORDMARK,
    about = concat!("v", env!("CARGO_PKG_VERSION"), " · event-driven algorithmic trading"),
    long_about = concat!(
        "quant v",
        env!("CARGO_PKG_VERSION"),
        " — an event-driven algorithmic trading platform.\n\n",
        "One binary takes a strategy from historical backtest, to paper trading ",
        "on the live feed, to a supervised control plane — the same script ",
        "unchanged in every mode. Market data lives in a local Parquet ",
        "catalogue; no server is required for backtesting or paper trading."
    ),
    propagate_version = true,
    arg_required_else_help = true,
    after_help = "ENVIRONMENT:\n\
        \x20 QUANT_DATA_DIR   catalogue + state location (see --data-dir)\n\
        \x20 QUANT_LOG        tracing filter, e.g. quant=debug (default quant=info)\n\
        \x20 QUANT_TOKEN      bootstrap bearer token for `server`\n\n\
        Run `quant <command> --help` for the details of any command."
)]
struct Cli {
    /// Platform data directory
    #[arg(long, global = true, env = "QUANT_DATA_DIR", value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// Config file [default: $QUANT_CONFIG or <config_dir>/config.toml]
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Log level: a bare level (trace|debug|info|warn|error) or a full filter
    /// directive (quant=debug,tower=warn). Wins over [observability].log_level
    /// and $QUANT_LOG.
    #[arg(long, global = true, value_name = "LEVEL")]
    log_level: Option<String>,

    /// Central log file [default: <data_dir>/logs/quant.log]. Use "" to disable.
    #[arg(long, global = true, value_name = "FILE")]
    log_file: Option<String>,

    /// Shell completions
    #[arg(long, value_enum, value_name = "SHELL")]
    completions: Option<clap_complete::Shell>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Fetch or inspect market data in the local catalogue.
    ///
    /// `run` fetches; `status`, `verify`, and `bars` inspect. These verbs are
    /// reserved words — anything else in that position is read as an instrument,
    /// and since instruments always contain a `-`, the two cannot collide.
    #[command(
        visible_alias = "backfill",
        subcommand_required = true,
        arg_required_else_help = true
    )]
    Data {
        #[command(subcommand)]
        what: Backfill,
    },

    /// Start the control plane (HTTP API supervising live bots).
    ///
    /// The 24/7 deployment mode. Reads and every mutation go over HTTP; jobs
    /// (backfill, verify) are submitted to `POST /jobs`. Set QUANT_TOKEN to pin
    /// the bearer token, or one is generated and printed at startup.
    #[command(
        visible_alias = "serve",
        after_help = "EXAMPLE:\n\
        \x20 QUANT_TOKEN=secret quant server \\\n\
        \x20   --bot btc=strategies/btc_sma.rhai:0.5 \\\n\
        \x20   --signal-source strategies/signals/funding_rate.toml"
    )]
    Server {
        /// Address to listen on. A non-loopback bind is refused without TLS.
        #[arg(long, default_value = "127.0.0.1:8088", value_name = "ADDR")]
        bind: String,
        /// A bot to supervise, as name=script.rhai:sleeve. Repeatable.
        #[arg(long = "bot", value_name = "SPEC")]
        bots: Vec<String>,
        /// An external HTTP-polling signal source TOML file (conf.d drop-in).
        /// Repeatable.
        #[arg(long = "signal-source", value_name = "FILE")]
        signal_sources: Vec<PathBuf>,
        /// A websocket signal source TOML file (conf.d drop-in). Repeatable.
        #[arg(long = "ws-signal-source", value_name = "FILE")]
        ws_signal_sources: Vec<PathBuf>,
        /// A webhook signal source TOML file (conf.d drop-in): values arrive by
        /// POST /signals/<name> rather than being fetched. Repeatable.
        #[arg(long = "webhook-signal", value_name = "FILE")]
        webhook_signals: Vec<PathBuf>,
        /// Total account equity the sizer allocates against
        #[arg(long, default_value_t = 100_000.0, value_name = "AMOUNT")]
        equity: f64,
    },

    /// Full-screen terminal UI for a running `quant server`.
    ///
    /// A full-screen application over the control plane: it takes over the
    /// terminal on the alternate screen, shows a persistent header / bot table /
    /// footer, and restores the screen exactly on exit. Reads are `/bots` and
    /// `/account`; the only actions are the reversible ones — pause and resume
    /// the selected bot. Flatten and kill are intentionally not bound to a
    /// keystroke here. Needs `QUANT_TOKEN` set to the server's bearer token.
    /// Full-screen operator console: settings, types, objects, plugins —
    /// every view generated from the entity/plugin schemas.
    #[command(
        visible_alias = "app",
        after_help = "EXAMPLE:\n\
        \x20 quant console\n\n\
        KEYS: Ctrl-w n add widget \u{b7} Ctrl-w s/v split \u{b7} Ctrl-w h/j/k/l focus \u{b7} gt tab \u{b7} F1 help \u{b7} Ctrl-w q close \u{b7} Ctrl-w Q (or :q) quit"
    )]
    Console {
        /// Server URL [default: session/QUANT_SERVER/localhost]
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Layout profile — an independent, separately-saved workspace. Run
        /// several consoles at once, one per profile. Keybindings, theme, and
        /// widget scripts stay shared. [default: the unnamed default layout]
        #[arg(long, short = 'p', value_name = "NAME")]
        profile: Option<String>,
    },
    #[command(after_help = "EXAMPLE:\n\
        \x20 QUANT_TOKEN=secret quant tui --url http://127.0.0.1:8088\n\n\
        KEYS: ↑/↓ select · p pause · u resume · r refresh · q quit")]
    Tui {
        /// Server URL [default: local session, else http://127.0.0.1:8088].
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Seconds between refreshes.
        #[arg(long, default_value_t = 2.0, value_name = "SECS")]
        interval: f64,
    },

    /// Manage plugins, configurations, and credentials.
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },

    /// Log in to a running server and obtain a session token.
    ///
    /// Prompts for your secret (masked), exchanges it at `POST /login`, and prints
    /// the session token to use as the bearer (`export QUANT_TOKEN=<token>`).
    Login {
        /// Your username.
        #[arg(value_name = "USERNAME")]
        username: String,
        /// Server URL [default: local session, else http://127.0.0.1:8088].
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },

    /// Run an MCP server — placeholder for future work.
    ///
    /// Will expose the control plane to AI agents/tools over MCP. Not implemented
    /// yet; today it reports that and exits.
    Mcp,

    /// Manage bots — validate, inspect, and drive their lifecycle.
    Bot {
        #[command(subcommand)]
        cmd: BotCmd,
    },

    /// (hidden) Lock the control plane — PLACEHOLDER for future work.
    #[command(hide = true)]
    Lock,

    /// Manage users (multi-user auth; local auth.db).
    ///
    /// Works offline — including creating the first admin. Needs
    /// `QUANT_AUTH_PEPPER` (the same value the server uses).
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },

    /// Manage groups and permissions (multi-user auth).
    ///
    /// Local `auth.db`; needs `QUANT_AUTH_PEPPER`.
    Group {
        #[command(subcommand)]
        cmd: GroupCmd,
    },

    /// Show a quick status snapshot from a server.
    Status {
        /// Server URL [default: local session, else http://127.0.0.1:8088].
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },

    /// Log out — forget the local session token (placeholder).
    ///
    /// Token storage is not wired yet; this explains how to clear `QUANT_TOKEN`.
    Logout,

    /// Background jobs/tasks on a running server.
    Tasks {
        #[command(subcommand)]
        cmd: TasksCmd,
    },

    /// Serve the API reference — the OpenAPI spec and a browsable viewer.
    ///
    /// Renders the same embedded spec `quant server` exposes at `/docs`, so the
    /// reference is available without a running control plane. The raw spec is
    /// at `/openapi.yaml` for any OpenAPI tooling.
    #[command(after_help = "EXAMPLE:\n\
        \x20 quant docs                       # then open http://127.0.0.1:8090\n\
        \x20 quant docs --bind 127.0.0.1:0    # any free port")]
    Docs {
        /// Address to bind the docs server
        #[arg(long, default_value = "127.0.0.1:8090", value_name = "ADDR")]
        bind: String,
    },
}

/// `quant plugin ...` subcommands.
#[derive(Subcommand, Debug)]
enum PluginCmd {
    /// List every plugin, grouped by direction, with live status from a server.
    ///
    /// Reads the compiled-in registry (no server needed to list); STATUS/ITEMS
    /// are filled in from a running `quant server` when one is reachable.
    List {
        /// Server URL [default: local session, else http://127.0.0.1:8088].
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },
    /// Show a plugin's schema, config, and instances.
    ///
    /// Talks to a running `quant server` for the config — needs `QUANT_TOKEN`.
    Get {
        /// The plugin name (see `quant plugin list`).
        plugin: String,
        /// Server URL [default: local session, else http://127.0.0.1:8088].
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },
    /// Open the two-pane admin console: a left tree of plugins, users, and
    /// groups; the selected item's form on the right. An optional plugin name
    /// pre-selects it. Talks to a running `quant server`.
    Config {
        /// A plugin name to pre-select (optional; the console lists everything).
        plugin: Option<String>,
        /// Server URL [default: local session, else http://127.0.0.1:8088].
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },
}

/// `quant bot ...` subcommands. `validate` is real; the lifecycle/store ops are
/// placeholders until a bot store lands (bots are ephemeral `--bot` flags today).
#[derive(Subcommand, Debug)]
enum BotCmd {
    /// List configured bots.
    List,
    /// Show a bot's recent log.
    Log { name: String },
    /// Validate a bot script: compile it and print its config.
    Validate {
        /// Path to the Rhai bot script.
        script: PathBuf,
    },
    /// Create a bot.
    Create { name: String },
    /// Update a bot.
    Update { name: String },
    /// Delete a bot.
    Delete { name: String },
    /// Show a bot's fills.
    Fill { name: String },
    /// Train a bot (ML — future).
    Train { name: String },
    /// Backtest a bot's script over stored bars (no network, no server).
    Test {
        #[arg(value_name = "SYMBOL", help = SYMBOL_HELP)]
        symbol: String,
        #[arg(long, default_value = "1h", value_name = "TF", help = TF_HELP)]
        tf: String,
        /// Venue the stored bars were backfilled under.
        #[arg(long, default_value = "coinbase", value_name = "VENUE")]
        venue: String,
        /// Inclusive start [default: earliest stored]
        #[arg(long, value_name = "DATE", help = DATE_HELP)]
        from: Option<String>,
        /// Exclusive end [default: latest stored]
        #[arg(long, value_name = "DATE", help = DATE_HELP)]
        to: Option<String>,
        /// Rhai script to run [default: the built-in sma_cross]
        #[arg(long, value_name = "FILE")]
        bot: Option<PathBuf>,
        /// Fast MA period (built-in strategy only)
        #[arg(long, default_value_t = 20, value_name = "N")]
        fast: usize,
        /// Slow MA period (built-in strategy only)
        #[arg(long, default_value_t = 50, value_name = "N")]
        slow: usize,
        /// Starting cash, in quote currency
        #[arg(long, default_value_t = 10_000.0, value_name = "AMOUNT")]
        cash: f64,
        /// Taker fee, in basis points
        #[arg(long, default_value_t = 60, value_name = "BPS")]
        fee_bps: u32,
        /// Slippage assumption, in basis points
        #[arg(long, default_value_t = 5, value_name = "BPS")]
        slippage_bps: u32,
    },
    /// Paper-trade a bot's script against the live feed.
    Paper {
        #[arg(value_name = "SYMBOL", help = SYMBOL_HELP)]
        symbol: String,
        #[arg(long, default_value = "1h", value_name = "TF", help = TF_HELP)]
        tf: String,
        /// Live feed to trade against, e.g. `coinbase`, `binance`, `polymarket_us`.
        #[arg(long, default_value = "coinbase", value_name = "VENUE")]
        venue: String,
        /// Rhai script to paper-trade
        #[arg(long, value_name = "FILE")]
        bot: PathBuf,
        /// Stop after this many closed bars [default: run until interrupted]
        #[arg(long, value_name = "N")]
        bars: Option<usize>,
        /// Record ticks here so the parity job can replay the session
        #[arg(long, value_name = "FILE")]
        record: Option<PathBuf>,
    },
    /// Arm a bot for LIVE-money execution (gated; real execution deferred).
    Live {
        /// Address to listen on. A non-loopback bind is refused without TLS.
        #[arg(long, default_value = "127.0.0.1:8088", value_name = "ADDR")]
        bind: String,
        /// Acknowledge that this arms REAL-money trading.
        #[arg(long)]
        i_understand_real_money: bool,
    },
    /// Pause a bot.
    Pause { name: String },
    /// Flatten a bot's positions.
    Flat { name: String },
    /// Kill a bot.
    Kill { name: String },
}

/// `quant user ...` subcommands (multi-user auth; local `auth.db`).
#[derive(Subcommand, Debug)]
enum UserCmd {
    /// Create a user (prompts for their secret) in the given groups.
    Create {
        username: String,
        /// A group to add the user to. Repeatable.
        #[arg(long = "group", value_name = "GROUP")]
        groups: Vec<String>,
    },
    /// List users and their groups.
    List,
    /// Delete a user.
    Delete { username: String },
    /// Enroll a YubiKey public ID for a user.
    Enroll { username: String, public_id: String },
    /// Rotate a user's secret (prompts for the new one).
    Passwd { username: String },
}

/// `quant group ...` subcommands (multi-user auth; local `auth.db`).
#[derive(Subcommand, Debug)]
enum GroupCmd {
    /// List groups.
    List,
    /// Show a group's permissions.
    Show { group: String },
    /// Create a group.
    Create { name: String },
    /// Grant a permission to a group.
    Grant { group: String, permission: String },
    /// Revoke a permission from a group.
    Revoke { group: String, permission: String },
}

/// `quant tasks ...` subcommands — stored runs (backtest/paper/live sessions).
#[derive(Subcommand, Debug)]
enum TasksCmd {
    /// List stored runs.
    List,
    /// Show a stored run's summary.
    Status { id: String },
    /// Submit a job to a running server.
    Exec {
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum Backfill {
    /// Fetch candles for an instrument, filling only what is missing.
    #[command(
        name = "run",
        visible_aliases = ["fetch", "fill"],
        after_help = "EXAMPLE:\n\
        \x20 quant data run BTC-USD --from 2023-01-01 --to 2024-01-01\n\
        \x20 quant data run BTC-USD --venue kraken --from 2024-01-01\n\
        \x20 quant data fill --bot strategies/btc_sma.rhai --from 2024-01-01"
    )]
    Run {
        /// Instrument to fetch. Omit when `--bot` supplies it from the script.
        #[arg(value_name = "SYMBOL", help = SYMBOL_HELP)]
        symbol: Option<String>,
        /// Download exactly what this bot needs: its `instrument` and `timeframe`
        /// come from the script's `config()`, so the historical data matches what
        /// it will trade. `--tf`/SYMBOL override the script if also given.
        #[arg(long, value_name = "FILE")]
        bot: Option<PathBuf>,
        #[arg(long, value_name = "TF", help = TF_HELP)]
        tf: Option<String>,
        /// Candle source: coinbase | kraken | binance | massive.
        #[arg(long, default_value = "coinbase", value_name = "VENUE")]
        venue: String,
        /// Inclusive start
        #[arg(long, value_name = "DATE", help = DATE_HELP)]
        from: String,
        /// Exclusive end [default: now]
        #[arg(long, value_name = "DATE", help = DATE_HELP)]
        to: Option<String>,
    },
    /// Show what is stored, and where.
    Status,
    /// Check stored bars for gaps, duplicates, and malformed OHLC.
    Verify,
    /// Query stored bars with SQL (DataFusion).
    #[command(after_help = "EXAMPLE:\n\
        \x20 quant data bars BTC-USD --sql \"SELECT * FROM bars ORDER BY ts_open DESC LIMIT 5\"")]
    Bars {
        #[arg(value_name = "SYMBOL", help = SYMBOL_HELP)]
        symbol: String,
        #[arg(long, default_value = "1h", value_name = "TF", help = TF_HELP)]
        tf: String,
        /// Venue the stored bars were backfilled under.
        #[arg(long, default_value = "coinbase", value_name = "VENUE")]
        venue: String,
        /// Rows to show
        #[arg(long, default_value_t = 10, value_name = "N")]
        limit: usize,
        /// Custom SQL over the `bars` table
        #[arg(long, value_name = "SQL")]
        sql: Option<String>,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    // Load [observability] early so it can drive the log filter and metrics
    // BEFORE tracing is initialized. A parse error is reported to stderr for
    // EVERY command (not just `serve`, which re-loads with `?`) then defaults
    // are used — so a config typo is never silently dropped, whichever
    // subcommand is run.
    let obs = match quant::config::Config::load(cli.config.as_deref(), &resolve_config_dir()) {
        Ok(cfg) => cfg.observability,
        Err(e) => {
            eprintln!("⚠ config: {e} — using defaults");
            Default::default()
        }
    };

    // Level precedence: --log-level > [observability].log_level > QUANT_LOG >
    // the built-in default. A bare level is expanded to `quant=<level>` so it
    // does not switch on every dependency's logging.
    let directive =
        quant::observability::resolve_filter(cli.log_level.as_deref(), obs.log_level.as_deref());
    let make_filter = || {
        tracing_subscriber::EnvFilter::try_new(&directive)
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("quant=info"))
    };

    // The central log file: --log-file > [observability].log_file >
    // <data_dir>/logs/quant.log. An explicit "" disables it. The terminal layer
    // stays terse (no timestamp/target — it is read live); the FILE layer
    // carries timestamps, levels, and targets, because it is what someone reads
    // afterwards to troubleshoot.
    let log_file_setting = cli
        .log_file
        .clone()
        .or_else(|| obs.log_file.clone())
        .unwrap_or_else(|| {
            quant::observability::default_log_file(cli.data_dir.clone())
                .to_string_lossy()
                .into_owned()
        });
    // The file layer writes through a NON-BLOCKING sink: a `debug!` on the money
    // path or in a feed loop must never perform disk I/O on the thread that
    // logged it, or observability would stall the very dataflow it observes.
    // `_log_guard` flushes the writer thread when main returns.
    let (log_file, _log_guard) = match (log_file_setting.is_empty(), ()) {
        (true, ()) => (None, None),
        (false, ()) => {
            match quant::observability::open_log_file(std::path::Path::new(&log_file_setting)) {
                Some(f) => {
                    let (sink, guard) = quant::observability::spawn_log_writer(f);
                    (Some(sink), Some(guard))
                }
                None => (None, None),
            }
        }
    };

    {
        use tracing_subscriber::layer::SubscriberExt as _;
        use tracing_subscriber::util::SubscriberInitExt as _;
        use tracing_subscriber::Layer as _;
        let terminal = tracing_subscriber::fmt::layer()
            .with_target(false)
            .without_time()
            .with_filter(make_filter());
        let file_layer = log_file.map(|f| {
            tracing_subscriber::fmt::layer()
                .with_writer(f)
                .with_ansi(false)
                .with_target(true)
                .with_filter(make_filter())
        });
        tracing_subscriber::registry()
            .with(terminal)
            .with(file_layer)
            .init();
    }
    if !log_file_setting.is_empty() {
        tracing::debug!(file = %log_file_setting, filter = %directive, "logging initialized");
    }

    if obs.metrics {
        quant::observability::set_enabled(true);
        // The counters are live; `serve` installs the Prometheus recorder and
        // exposes them at GET /metrics. A one-shot CLI has no scrape endpoint.
        tracing::info!("observability: engine metrics counters enabled");
    }

    if let Err(e) = run(cli).await {
        eprintln!("\n✗ {}\n  {e}", e.code());
        if e.retryable() {
            eprintln!("  (retryable)");
        }
        std::process::exit(e.exit_code());
    }
}

/// `quant bot live` — arm live-money execution. GATED: it never places real orders
/// today. It requires the explicit acknowledgement flag, then refuses because the
/// real-broker execution path is not wired (Phase 5) — reporting what is missing
/// rather than silently running paper under a "live" label or trading for real.
async fn live(bind: &str, acknowledged: bool) -> Result<()> {
    if !acknowledged {
        return Err(Error::Other(anyhow::anyhow!(
            "LIVE.NOT_ARMED: live trading places REAL orders. Re-run with \
             --i-understand-real-money to acknowledge. Use `quant bot paper` for a \
             live-feed dry run."
        )));
    }
    Err(Error::Other(anyhow::anyhow!(
        "LIVE.NOT_WIRED: real-broker execution is not wired yet — no live venue \
         orders are placed (bind {bind} unused). Arming lands with the real-broker \
         + YubiKey-2FA work (docs/planning/auth-multiuser-2fa.md). Run `quant bot paper`."
    )))
}

/// Open the local auth store, or a clear error when the pepper is unset.
async fn open_auth_store(auth_dir: &std::path::Path) -> Result<quant::store::auth::AuthStore> {
    let pepper = std::env::var("QUANT_AUTH_PEPPER")
        .ok()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "AUTH.NO_PEPPER: set QUANT_AUTH_PEPPER (the same value the server uses) \
                 to manage users and groups"
            ))
        })?;
    quant::store::auth::AuthStore::open(auth_dir.join("auth.db"), pepper).await
}

/// `quant user ...` — manage users in the local auth database.
async fn user_cmd(auth_dir: &std::path::Path, cmd: UserCmd) -> Result<()> {
    let store = open_auth_store(auth_dir).await?;
    match cmd {
        UserCmd::Create { username, groups } => {
            let secret = tui_plugin::read_secret(&format!("Secret for {username}: "))?;
            let grefs: Vec<&str> = groups.iter().map(String::as_str).collect();
            store
                .create_user(chrono::Utc::now(), &username, &secret, &grefs)
                .await?;
            let g = if grefs.is_empty() {
                "(no groups)".to_string()
            } else {
                grefs.join(", ")
            };
            println!("created user '{username}' in {g}");
            Ok(())
        }
        UserCmd::List => {
            for name in store.list_users().await? {
                if let Some(u) = store.get(&name).await? {
                    let g = if u.groups.is_empty() {
                        "-".into()
                    } else {
                        u.groups.join(",")
                    };
                    println!(
                        "  {:<16} groups: {:<24} yubikeys: {}",
                        u.username,
                        g,
                        u.yubikeys.len()
                    );
                }
            }
            Ok(())
        }
        UserCmd::Delete { username } => {
            if store.delete_user(&username).await? {
                println!("deleted '{username}'");
            } else {
                println!("no such user '{username}'");
            }
            Ok(())
        }
        UserCmd::Enroll {
            username,
            public_id,
        } => {
            store.enroll_yubikey(&username, &public_id).await?;
            println!("enrolled YubiKey '{public_id}' for '{username}'");
            Ok(())
        }
        UserCmd::Passwd { username } => {
            let secret = tui_plugin::read_secret(&format!("New secret for {username}: "))?;
            store.set_token(&username, &secret).await?;
            println!("rotated secret for '{username}' — the old token no longer works");
            Ok(())
        }
    }
}

/// `quant group ...` — manage groups and permissions in the local auth database.
async fn group_cmd(auth_dir: &std::path::Path, cmd: GroupCmd) -> Result<()> {
    use quant::store::auth::Permission;
    let store = open_auth_store(auth_dir).await?;
    match cmd {
        GroupCmd::List => {
            for g in store.list_groups().await? {
                println!("  {g}");
            }
            Ok(())
        }
        GroupCmd::Show { group } => {
            println!("Group '{group}' permissions:");
            for p in store.group_permissions(&group).await? {
                let tag = if p.requires_2fa() { "  (2FA)" } else { "" };
                println!("  {}{tag}", p.as_str());
            }
            Ok(())
        }
        GroupCmd::Create { name } => {
            store.create_group(&name).await?;
            println!("created group '{name}'");
            Ok(())
        }
        GroupCmd::Grant { group, permission } => {
            let p: Permission = permission.parse()?;
            store.grant(&group, p).await?;
            println!("granted {} to '{group}'", p.as_str());
            Ok(())
        }
        GroupCmd::Revoke { group, permission } => {
            let p: Permission = permission.parse()?;
            store.revoke(&group, p).await?;
            println!("revoked {} from '{group}'", p.as_str());
            Ok(())
        }
    }
}

/// `quant bot ...` — `validate` is real; the rest report how they will map once a
/// bot store (and the deferred pieces) land.
fn bot_cmd(cmd: BotCmd) -> Result<()> {
    if let BotCmd::Validate { script } = &cmd {
        let source = std::fs::read_to_string(script)
            .map_err(|e| Error::Other(anyhow::anyhow!("read {}: {e}", script.display())))?;
        let name = script
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("bot")
            .to_string();
        // compile() parses + type-checks + runs config(), so a bad script fails here.
        let bot = quant::script::RhaiBot::compile(name, &source)?;
        println!("✓ {} is valid", script.display());
        println!("  config: {:?}", bot.config());
        return Ok(());
    }
    let note = match cmd {
        BotCmd::List => "bots are ephemeral `--bot` flags today; needs a bot store",
        BotCmd::Log { .. } => "needs log capture; see the server logs / dashboard",
        BotCmd::Create { .. } | BotCmd::Update { .. } | BotCmd::Delete { .. } => {
            "needs a bot store to persist scripts + deploy config"
        }
        BotCmd::Fill { .. } => "read fills from the server /account or a run artifact",
        BotCmd::Train { .. } => "ML training is future work (docs/planning/training.md)",
        BotCmd::Test { .. } | BotCmd::Paper { .. } | BotCmd::Live { .. } => {
            unreachable!("test/paper/live are handled directly in the Bot dispatch")
        }
        BotCmd::Pause { .. } => "control plane: POST /commands (pause) on the running server",
        BotCmd::Flat { .. } => "control plane: POST /commands (flatten)",
        BotCmd::Kill { .. } => "control plane: POST /commands (kill)",
        BotCmd::Validate { .. } => unreachable!("handled above"),
    };
    Err(Error::Other(anyhow::anyhow!("BOT.NOT_IMPLEMENTED: {note}")))
}

/// `quant status` — a quick account snapshot from a running server.
async fn status_cmd(url: Option<&str>) -> Result<()> {
    // Discover the endpoint + token (flag → QUANT_SERVER → session → default).
    let ep = quant::paths::resolve_client(url);
    let base = ep.base;
    // Bounded: a hung/black-holing server must not leave the CLI hanging with
    // no way out (the TUI client learned this the hard way — see tui.rs).
    let http = quant::net::http_client(quant::net::Profile::Control);
    let mut req = http.get(format!("{base}/account"));
    if let Some(t) = &ep.token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.map_err(|e| {
        Error::Other(anyhow::anyhow!(
            "status request failed: {e} (is `quant server` running at {base}?)"
        ))
    })?;
    if !resp.status().is_success() {
        return Err(Error::Other(anyhow::anyhow!(
            "status: {} — no valid credential. A local server publishes one \
             automatically; otherwise set QUANT_TOKEN or pass --url",
            resp.status()
        )));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| Error::Other(anyhow::anyhow!("status body: {e}")))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&body).unwrap_or_default()
    );
    Ok(())
}

/// `quant tasks ...` — stored runs (backtest/paper/live sessions).
async fn tasks_cmd(catalog: &Catalog, cmd: TasksCmd) -> Result<()> {
    use quant::server::runs::RunStore;
    let store = RunStore::new(catalog.root());
    match cmd {
        TasksCmd::List => {
            let runs = store.list()?;
            if runs.is_empty() {
                println!(
                    "no runs stored yet — produce one with `quant bot test` or `quant bot paper`"
                );
                return Ok(());
            }
            println!(
                "  {:<34} {:<8} {:<10} {:>12} {:>9}",
                "ID", "KIND", "SYMBOL", "END EQUITY", "RETURN"
            );
            for r in runs {
                println!(
                    "  {:<34} {:<8} {:<10} {:>12.2} {:>8.2}%",
                    r.id,
                    format!("{:?}", r.kind).to_lowercase(),
                    r.symbol,
                    r.ending_equity,
                    r.total_return * 100.0
                );
            }
            Ok(())
        }
        TasksCmd::Status { id } => match store.list()?.into_iter().find(|r| r.id == id) {
            Some(r) => {
                println!("Run {}", r.id);
                println!("  kind:       {:?}", r.kind);
                println!("  symbol:     {} {}", r.symbol, r.timeframe);
                println!("  created:    {}", r.created);
                println!("  end equity: {:.2}", r.ending_equity);
                println!("  return:     {:.2}%", r.total_return * 100.0);
                Ok(())
            }
            None => Err(Error::Other(anyhow::anyhow!(
                "no run '{id}' — try `quant tasks list`"
            ))),
        },
        TasksCmd::Exec { url } => {
            let base = quant::paths::resolve_client(url.as_deref()).base;
            Err(Error::Other(anyhow::anyhow!(
                "TASKS.NOT_IMPLEMENTED: submit a job via POST {base}/jobs — CLI job \
                 submission is not wired yet"
            )))
        }
    }
}

/// Choose the CLI catalogue backend from an optional loaded config.
///
/// The CLI must read/write the SAME storage backend `serve` does — otherwise an
/// operator with `[storage] backend = "s3"` backfills to the local data dir while
/// `serve` reads an empty cloud store, a split brain. A LOCAL backend delegates to
/// `Catalog::new` (identical layout), so the zero-config path is unchanged.
///
/// Crucially, a CONFIGURED backend that fails to build — a cloud backend missing
/// its feature (`requires building with --features aws`) or a bad bucket/region —
/// is a HARD error, never a silent fall back to the local dir: that fallback
/// reintroduces the split brain while reporting success, and `serve` errors loudly
/// on the identical failure. `Storage::from_config` for a local backend always
/// builds, so the `?` only fires on a real cloud misconfiguration.
fn catalog_from_config(
    cfg: Option<quant::config::Config>,
    data_dir: std::path::PathBuf,
) -> Result<Catalog> {
    match cfg {
        Some(cfg) => Ok(Catalog::with_storage(&quant::data::Storage::from_config(
            &cfg.storage,
            &data_dir,
        )?)),
        // No usable config (absent, or a parse error already reported in `main`):
        // the zero-config local default.
        None => Ok(Catalog::new(data_dir)),
    }
}

async fn run(cli: Cli) -> Result<()> {
    // `--completions` short-circuits: print the script and exit, no command or
    // catalogue needed.
    if let Some(shell) = cli.completions {
        completions(shell);
        return Ok(());
    }
    // No subcommand (and no completions): show help rather than erroring.
    let Some(command) = cli.command else {
        use clap::CommandFactory;
        let _ = Cli::command().print_help();
        println!();
        return Ok(());
    };

    // Capture the explicit config path (the `--config` flag) before `cli` is
    // partially moved below, so every config load in this command sees it.
    let config_path = cli.config.clone();
    let data_dir = resolve_data_dir(cli.data_dir);
    // The local data dir for the auth database (SQLite is local even when the
    // catalogue storage is cloud), captured before `data_dir` may move below.
    let auth_dir = data_dir.clone();
    // Honor [storage] so the CLI catalogue reads and writes the SAME backend
    // `serve` does (see `catalog_from_config`).
    let cfg = quant::config::Config::load(config_path.as_deref(), &resolve_config_dir()).ok();
    let catalog = catalog_from_config(cfg, data_dir)?;

    match command {
        Command::Data { what } => match what {
            Backfill::Run {
                symbol,
                bot,
                tf,
                venue,
                from,
                to,
            } => {
                // Resolve the instrument + timeframe, letting a bot's config supply
                // them so `data fill --bot foo.rhai` downloads exactly what foo
                // trades. Explicit SYMBOL / --tf still win over the script.
                let (bot_symbol, bot_tf) = match &bot {
                    Some(path) => {
                        let src = std::fs::read_to_string(path)?;
                        let cfg = quant::script::RhaiBot::compile("bot", &src)?
                            .config()
                            .clone();
                        (Some(cfg.instrument), Some(cfg.timeframe))
                    }
                    None => (None, None),
                };
                let (symbol, tf) = resolve_fill_target(symbol, tf, bot_symbol, bot_tf)?;
                backfill(&catalog, &symbol, &tf, &venue, &from, to.as_deref()).await
            }
            Backfill::Status => status(&catalog).await,
            Backfill::Verify => verify(&catalog).await,
            Backfill::Bars {
                symbol,
                tf,
                venue,
                limit,
                sql,
            } => bars(&catalog, &symbol, &tf, &venue, limit, sql.as_deref()).await,
        },
        Command::Server {
            bind,
            bots,
            signal_sources,
            ws_signal_sources,
            webhook_signals,
            equity,
        } => {
            serve(
                &bind,
                &bots,
                &signal_sources,
                &ws_signal_sources,
                &webhook_signals,
                equity,
                catalog.root().to_path_buf(),
                config_path,
            )
            .await
        }
        Command::Tui { url, interval } => tui::run(url.as_deref(), interval).await,
        Command::Console { url, profile } => {
            console::tiling::run(url.as_deref(), profile.as_deref()).await
        }
        Command::Plugin { cmd } => match cmd {
            PluginCmd::List { url } => tui_plugin::list(url.as_deref()).await,
            PluginCmd::Get { plugin, url } => tui_plugin::show(&plugin, url.as_deref()).await,
            PluginCmd::Config { plugin, url } => {
                tui_plugin::run(plugin.as_deref(), url.as_deref()).await
            }
        },
        Command::Login { username, url } => tui_plugin::login(&username, url.as_deref()).await,
        Command::Mcp => Err(Error::Other(anyhow::anyhow!(
            "MCP.NOT_IMPLEMENTED: the MCP server is a placeholder for future work \
             (exposing the control plane to AI agents/tools over MCP)."
        ))),
        Command::Bot { cmd } => match cmd {
            BotCmd::Test {
                symbol,
                tf,
                venue,
                from,
                to,
                bot,
                fast,
                slow,
                cash,
                fee_bps,
                slippage_bps,
            } => {
                backtest(
                    &catalog,
                    &symbol,
                    &tf,
                    &venue,
                    from.as_deref(),
                    to.as_deref(),
                    bot.as_deref(),
                    fast,
                    slow,
                    cash,
                    fee_bps,
                    slippage_bps,
                )
                .await
            }
            BotCmd::Paper {
                symbol,
                tf,
                venue,
                bot,
                bars,
                record,
            } => {
                paper(
                    &catalog,
                    &symbol,
                    &tf,
                    &venue,
                    &bot,
                    bars,
                    record.as_deref(),
                )
                .await
            }
            BotCmd::Live {
                bind,
                i_understand_real_money,
            } => live(&bind, i_understand_real_money).await,
            other => bot_cmd(other),
        },
        Command::Lock => Err(Error::Other(anyhow::anyhow!(
            "LOCK.NOT_IMPLEMENTED: control-plane lock is a placeholder for future work"
        ))),
        Command::User { cmd } => user_cmd(&auth_dir, cmd).await,
        Command::Group { cmd } => group_cmd(&auth_dir, cmd).await,
        Command::Status { url } => status_cmd(url.as_deref()).await,
        Command::Logout => {
            println!(
                "Logout: session tokens are not stored locally yet. Clear your \
                 bearer token with:\n  unset QUANT_TOKEN\n(To revoke a token \
                 server-side, an admin rotates it: `quant user passwd <you>`.)"
            );
            Ok(())
        }
        Command::Tasks { cmd } => tasks_cmd(&catalog, cmd).await,
        Command::Docs { bind } => quant::server::docs::serve(&bind).await,
    }
}

/// Print a shell completion script to stdout.
///
/// Generated from the same `Cli` definition the parser uses, so completions can
/// never drift from the real flags — adding an argument updates them for free.
fn completions(shell: clap_complete::Shell) {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    let name = cmd.get_name().to_string();
    clap_complete::generate(shell, &mut cmd, name, &mut std::io::stdout());
}

/// Paper trading: the live feed, the same runner, simulated fills.
async fn paper(
    catalog: &Catalog,
    symbol: &str,
    tf: &str,
    venue: &str,
    bot_path: &std::path::Path,
    max_bars: Option<usize>,
    record: Option<&std::path::Path>,
) -> Result<()> {
    use quant::core::event::{Side, Tick};
    use quant::data::aggregate::aggregate;
    use quant::engine::clock::{Clock, LiveClock};
    use quant::engine::{
        Broker, FillConfig, Gate, GateLimits, PaperBroker, Portfolio, ProvisionalState, Sizer,
        SizerConfig, Verdict,
    };
    use quant::plugins::process::strategy::Strategy;
    use quant::server::runs::{
        DecisionPoint, EquityPoint, RunArtifact, RunFill, RunKind, RunStore,
    };
    use rust_decimal::prelude::ToPrimitive;
    use rust_decimal::Decimal;

    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let venue: Venue = venue.parse()?;
    let source = std::fs::read_to_string(bot_path)?;
    let name = bot_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bot".into());

    // Validation happens before a single tick is consumed.
    let mut bot = quant::script::RhaiBot::compile(name.clone(), &source)?;

    let clock = LiveClock;
    let mut broker = PaperBroker::new(FillConfig::default());
    let starting_cash = Decimal::from(10_000);
    let mut portfolio = Portfolio::new(starting_cash);
    let sizer = Sizer::new(SizerConfig::default());

    // THE SAME GATE the backtest and live serve use. Paper is the bridge between
    // them, so a strategy that trades gated in a backtest and gated live must be
    // gated here too — otherwise paper results reflect a broker path that neither
    // of the other two has, and the comparison is meaningless. Single-strategy
    // limits: one bot, so the concentration cap is relaxed exactly as `quant bot test`
    // relaxes it (per-bot caps don't compose only when there are several bots).
    let gate = Gate::with_limits(GateLimits::single_strategy());
    let mut day_start_equity = starting_cash;
    let mut current_day: Option<chrono::NaiveDate> = None;

    println!("  {name} · {symbol} {tf} · paper · connecting…");

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Tick>(4096);
    let feed_symbol = symbol.clone();
    // Reconnect on a dropped socket: a routine venue reset must not end the whole
    // paper session. An unsupported venue returns immediately (no feed to retry).
    tokio::spawn(async move {
        quant::plugins::ingress::data_source::stream_trades_resilient(venue, &feed_symbol, tx)
            .await;
    });

    // `ticks` keeps the FULL session history (for the venue reconciliation,
    // `--record`, and the closing price). `agg` is a SEPARATE aggregation buffer,
    // pruned past the last closed bar each batch so `aggregate` stays O(recent
    // ticks) rather than re-scanning the whole session every tick (O(n²)) — the
    // same pruning the live runner uses, proven to yield the identical bars.
    let mut ticks: Vec<Tick> = Vec::new();
    let mut agg: Vec<Tick> = Vec::new();
    let mut seen = 0usize;
    let mut emitted = 0usize;
    let mut total_bars = 0usize;

    // Accumulate the SAME series a backtest produces, so this session writes an
    // identically-shaped run artifact the dashboard renders like any other.
    let mut equity_curve: Vec<Decimal> = Vec::new();
    let mut equity: Vec<EquityPoint> = Vec::new();
    let mut fills: Vec<RunFill> = Vec::new();
    let mut decisions: Vec<DecisionPoint> = Vec::new();
    let (mut trades, mut round_trips, mut wins, mut bars_in_market) =
        (0usize, 0usize, 0usize, 0usize);
    let mut fees = Decimal::ZERO;
    // Equity at the currently-open trip's entry, so a win is scored against the
    // trip's own entry — as the backtest does — not the fixed session start.
    let mut entry_equity: Option<Decimal> = None;

    // Value the account in its base currency for the gate. Seeded with the
    // USD-pegged stablecoins (USDT/USDC → USD 1:1), so every USD-denominated
    // Coinbase product (`*-USD`, `*-USDT`, `*-USDC`) values correctly with no
    // rate feed. A held position in a genuinely foreign quote (EUR, ETH-BTC)
    // makes `equity_in` `None` — a mark we cannot value must not trade, so `mark`
    // errors (RISK.UNVALUABLE_MARK) and the session stops. Mirrors the live loop.
    let fx = quant::core::FxRates::with_usd_pegged();
    let mark = |p: &quant::engine::Portfolio, price: quant::core::Price| -> Result<Decimal> {
        p.equity_in(|_| price, &fx).ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "RISK.UNVALUABLE_MARK: cannot value the account at the current mark \
                 (missing FX rate)"
            ))
        })
    };

    while let Some(tick) = rx.recv().await {
        if seen == 0 {
            println!(
                "  connected · first print {} @ {}",
                tick.price,
                tick.ts.format("%H:%M:%S")
            );
        }
        seen += 1;
        agg.push(tick.clone());
        ticks.push(tick);

        // Only CLOSED buckets are visible — the in-progress bar is withheld.
        // Aggregate over the PRUNED buffer, so this is O(recent ticks), not
        // O(whole session) — the O(n²) the live runner already avoids.
        let bars = aggregate(&agg, tf, venue, clock.now());
        if bars.len() <= emitted {
            continue;
        }

        for bar in &bars[emitted..] {
            // Roll the daily-loss anchor at the UTC boundary, as the backtest
            // and live paths do, so the gate's DailyLoss halt measures against
            // the day's opening equity — marked at the close, matching live's
            // mark_to_market (the backtest, on its next-open time-domain,
            // anchors at the day's first open instead).
            let day = bar.ts_close.date_naive();
            if current_day != Some(day) {
                day_start_equity = mark(&portfolio, bar.close)?;
                current_day = Some(day);
            }

            // Decide, gate, and FILL AT THE CLOSE in the SAME bar — the real-time
            // model the live/server recorder uses: you act on the just-closed bar
            // at ~its price, with no next-bar look-ahead problem live. This is the
            // deliberate difference from the backtest, which defers the fill to the
            // next bar's open to avoid look-ahead in HISTORICAL replay.
            if let Some(target) = bot.on_bar(bar) {
                println!(
                    "    BAR   {} close {}  -> target {target}",
                    bar.ts_close.format("%H:%M"),
                    bar.close
                );
                decisions.push(DecisionPoint {
                    ts: bar.ts_close,
                    target,
                });

                if let Some(mut order) =
                    sizer.plan(bar.venue, &bar.symbol, target, bar.close, &portfolio)
                {
                    // Gate through the same risk checks the backtest and live serve
                    // apply. Reduce resizes; Reject drops the order (surfaced) so
                    // paper never reaches the broker by an ungated path.
                    let mut state = ProvisionalState {
                        equity: mark(&portfolio, bar.close)?,
                        day_start_equity,
                        exposure: [(
                            bar.symbol.as_str().to_string(),
                            portfolio.position(&bar.symbol).qty * bar.close.0,
                        )]
                        .into_iter()
                        .collect(),
                        ..Default::default()
                    };
                    // One strategy per paper session, so the bot's own position is
                    // the portfolio position for this symbol.
                    let bot_position = portfolio.position(&bar.symbol).qty;
                    let approved = match gate
                        .evaluate(&[(order.clone(), bar.close.0, bot_position)], &mut state)[0]
                    {
                        Verdict::Allow => Some(order),
                        Verdict::Reduce(q) => {
                            order.qty = quant::core::Quantity(q);
                            Some(order)
                        }
                        Verdict::Reject(code) => {
                            println!("    RISK  {code} — order rejected");
                            None
                        }
                    };

                    if let Some(order) = approved {
                        let position_before = portfolio.position(&bar.symbol).qty;
                        let was_flat = position_before.is_zero();
                        // Execution price is this bar's close ± slippage.
                        let fill = broker.submit(&order, bar.close, clock.now())?;
                        portfolio.apply(&fill);
                        trades += 1;
                        fees += fill.fee.0;
                        let after = portfolio.position(&bar.symbol).qty;
                        // A round trip completes on a return to flat OR a sign flip;
                        // a win is scored against the trip's ENTRY equity, marked at
                        // the fill's execution price — mirroring the live recorder
                        // (server/runner.rs::fold_fill_scored). Flat-only detection
                        // would undercount trips for short-capable strategies.
                        let flipped = !was_flat
                            && !after.is_zero()
                            && (after > Decimal::ZERO) != (position_before > Decimal::ZERO);
                        let closed = !was_flat && after.is_zero();
                        if closed || flipped {
                            round_trips += 1;
                            if let Some(entry) = entry_equity.take() {
                                if portfolio.equity(|_| fill.price) > entry {
                                    wins += 1;
                                }
                            }
                        }
                        if !after.is_zero() && (was_flat || flipped || entry_equity.is_none()) {
                            entry_equity = Some(portfolio.equity(|_| fill.price));
                        }
                        fills.push(RunFill {
                            ts: fill.ts,
                            side: match fill.side {
                                Side::Buy => "buy".into(),
                                Side::Sell => "sell".into(),
                            },
                            qty: fill.qty.0.to_f64().unwrap_or(0.0),
                            price: fill.price.0.to_f64().unwrap_or(0.0),
                            fee: fill.fee.0.to_f64().unwrap_or(0.0),
                        });
                        println!(
                            "    FILL  {:?} {} @ {}  fee {}",
                            fill.side, fill.qty, fill.price, fill.fee
                        );
                    }
                }
            }

            // Mark-to-market at the close, one point per bar — the curve the
            // metrics and the dashboard both read. Same base-currency valuation
            // as the gate above (halts on an unvaluable mark).
            let eq = mark(&portfolio, bar.close)?;
            equity_curve.push(eq);
            equity.push(EquityPoint {
                ts: bar.ts_close,
                equity: eq.to_f64().unwrap_or(0.0),
            });
            if !portfolio.position(&bar.symbol).qty.is_zero() {
                bars_in_market += 1;
            }
        }
        total_bars += bars.len() - emitted;
        emitted = bars.len();

        if max_bars.is_some_and(|m| total_bars >= m) {
            break;
        }

        // Prune the aggregation buffer past the last closed bar — keep only the
        // still-forming bar's ticks so the next `aggregate` stays cheap. The full
        // history for reconciliation / `--record` lives in `ticks`.
        if let Some(last) = bars.last() {
            let cutoff = last.ts_close;
            agg.retain(|t| t.ts >= cutoff);
            emitted = 0;
        }
    }

    if let Some(path) = record {
        let json: Vec<_> = ticks
            .iter()
            .map(|t| {
                serde_json::json!({
                    "ts": t.ts.to_rfc3339(),
                    "price": t.price.0.to_string(),
                    "size": t.size.0.to_string(),
                })
            })
            .collect();
        // The tick recording is a SECONDARY artifact (it feeds the parity job).
        // Warn on failure rather than abort — like the reconcile and run-artifact
        // writes below — so a mistyped `--record` path (e.g. a missing parent
        // dir) does not discard the completed session's primary run artifact.
        match serde_json::to_string(&json)
            .map_err(|e| Error::Other(e.into()))
            .and_then(|s| std::fs::write(path, s).map_err(Error::from))
        {
            Ok(()) => println!("  recorded {} ticks -> {}", ticks.len(), path.display()),
            Err(e) => eprintln!("  ⚠  could not write --record file {}: {e}", path.display()),
        }
    }

    let last_price = ticks
        .last()
        .map(|t| t.price)
        .unwrap_or(quant::core::Price(Decimal::ZERO));
    println!(
        "\n  {} ticks · {} closed bars · equity {:.2}",
        seen,
        total_bars,
        portfolio.equity(|_| last_price)
    );

    // Reconcile the session's locally-aggregated bars against the venue's
    // official candles (DATA.BAR_MISMATCH): a dropped tick makes a local bar
    // silently disagree with the venue's, and every downstream decision inherits
    // the error. Best-effort and networked — a fetch failure warns rather than
    // failing the session, since reconciliation is a check, not the trade path.
    if total_bars > 0 {
        if let Err(e) = reconcile_session(&symbol, tf, &ticks, clock.now(), venue).await {
            eprintln!("  ⚠  reconciliation skipped: {e}");
        }
    }

    // Write the run artifact, identically shaped to a backtest's, so the paper
    // session shows up in the dashboard beside them. Skipped if no bar closed —
    // there is nothing to render.
    if !equity_curve.is_empty() {
        let metrics = quant::backtest::Metrics::compute(
            &equity_curve,
            trades,
            round_trips,
            wins,
            fees,
            bars_in_market,
            // Seconds in a Julian year over the bar length — the same annualiser
            // the backtest uses.
            31_557_600.0 / tf.seconds() as f64,
        );
        let run_id = format!(
            "paper_{}_{}",
            symbol.as_str().to_lowercase().replace('-', ""),
            Utc::now().format("%Y%m%dT%H%M%S")
        );
        let artifact = RunArtifact::from_session(
            &run_id,
            RunKind::Paper,
            symbol.as_str(),
            tf.as_str(),
            Utc::now(),
            equity,
            fills,
            decisions,
            &metrics,
        );
        match RunStore::new(catalog.root()).write(&artifact) {
            Ok(()) => println!("  run saved · {run_id}  (view in `quant server` dashboard)"),
            Err(e) => eprintln!("  ⚠  could not save run artifact: {e}"),
        }
    }
    Ok(())
}

/// Re-aggregate a paper session's ticks and compare the result against the
/// venue's official candles, reporting any `DATA.BAR_MISMATCH`. Best-effort: it
/// fetches over the network, so the caller treats a failure as a warning, not a
/// session error.
///
/// The most-recently-closed bar is excluded from the comparison — the venue may
/// not have published its official candle yet, which would otherwise read as a
/// false `MissingOfficial` every session.
async fn reconcile_session(
    symbol: &Symbol,
    tf: Timeframe,
    ticks: &[quant::core::event::Tick],
    now: chrono::DateTime<Utc>,
    venue: Venue,
) -> Result<()> {
    use quant::data::aggregate::aggregate;
    use quant::data::reconcile::{reconcile, MismatchKind};

    let all = aggregate(ticks, tf, venue, now);
    // Drop the freshest bar (see the doc comment). Fewer than two closed bars
    // leaves nothing to reconcile.
    let local = &all[..all.len().saturating_sub(1)];
    if local.is_empty() {
        return Ok(());
    }

    let start = local.first().expect("non-empty").ts_open;
    let end = local.last().expect("non-empty").ts_close;
    let official = quant::plugins::ingress::data_source::for_venue(venue)?
        .candles(symbol, tf, TimeRange::new(start, end)?)
        .await?;

    // A few bps of tolerance absorbs venue rounding; a real dropped tick moves
    // an OHLC field far more than that.
    const TOLERANCE_BPS: f64 = 5.0;
    let mismatches = reconcile(local, &official, TOLERANCE_BPS);

    if mismatches.is_empty() {
        println!(
            "  ✓ reconciled · {} bars match the venue's candles",
            local.len()
        );
        return Ok(());
    }

    println!(
        "  ⚠  DATA.BAR_MISMATCH · {} of {} bars disagree with the venue (> {TOLERANCE_BPS:.0} bps)",
        mismatches.len(),
        local.len()
    );
    for m in mismatches.iter().take(5) {
        let when = m.ts_open.format("%Y-%m-%d %H:%M");
        match &m.kind {
            MismatchKind::MissingOfficial => {
                println!("      {when}  local bar has no official candle");
            }
            MismatchKind::MissingLocal => {
                println!("      {when}  official candle we never built (feed gap?)");
            }
            MismatchKind::FieldDiverged {
                field,
                local,
                official,
                bps,
            } => {
                println!(
                    "      {when}  {} {local} vs venue {official}  ({bps:.1} bps)",
                    field.as_str(),
                );
            }
        }
    }
    if mismatches.len() > 5 {
        println!("      … and {} more", mismatches.len() - 5);
    }
    Ok(())
}

/// Start the control plane.
#[allow(clippy::too_many_arguments)]
async fn serve(
    bind: &str,
    bots: &[String],
    signal_sources: &[PathBuf],
    ws_signal_sources: &[PathBuf],
    webhook_signals: &[PathBuf],
    equity: f64,
    data_dir: PathBuf,
    config_path: Option<PathBuf>,
) -> Result<()> {
    print_banner();

    use quant::data::SignalStore;
    use quant::plugins::ingress::signal_source::{
        ChannelSignalSource, HttpSignalSource, SignalSource, SignalSourceConfig,
        WebhookSignalSource, WebhookSignalSourceConfig, WebhookSink, WsSignalSource,
        WsSignalSourceConfig,
    };
    use quant::server::http::{serve as http_serve, AppState, BarsCache};
    use quant::server::supervisor::{BotHandle, Supervisor};
    use quant::server::SecretStore;
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    // The bootstrap token comes from the environment or a file — never from
    // the API itself, which would be a circular dependency that locks you out.
    // An *empty* QUANT_TOKEN (a common shell mistake: `QUANT_TOKEN= quant server`)
    // must NOT disable auth — treat empty as absent and generate one, so the
    // control plane is never silently open.
    let token = std::env::var("QUANT_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            let generated = uuid::Uuid::new_v4().to_string();
            println!("  no QUANT_TOKEN set — generated for this session:\n    {generated}\n");
            generated
        });

    // Validate the starting equity like backtest --cash: a non-positive or
    // out-of-range --equity must be a named error, never a silent 100,000
    // default. A non-positive equity is worse than unusable here — the
    // daily-loss and concentration checks short-circuit to Allow at equity <= 0
    // (risk/checks.rs), silently disabling them for the whole live session.
    let sup_equity = quant::backtest::validate_starting_balance(equity, "--equity")?;
    let mut sup = Supervisor::new(sup_equity);
    // Portfolio limits from `[risk]`, applied before anything can trade. Live
    // previously had NO knob: it always used the built-in 30% concentration cap
    // while a single-strategy backtest relaxes it to 100%, so a bot with a
    // sleeve above 30% backtested fully invested and then had every live order
    // REJECTED (the check rejects, it does not clip) — it never took a position
    // at all. Defaults are unchanged: this makes the decision available, not
    // different.
    {
        let risk = quant::config::Config::load(config_path.as_deref(), &resolve_config_dir())
            .map(|c| c.risk)
            .unwrap_or_default();
        let limits = risk.limits();
        if limits != quant::engine::GateLimits::default() {
            println!(
                "  risk · concentration {} · daily loss {} · {} orders/s (from [risk])",
                limits.max_concentration, limits.max_daily_loss, limits.max_orders_per_second
            );
        }
        sup.set_limits(limits);
    }
    // Each bot's (name, published specs, subscribed names) — collected so the
    // signal contract can be registered and cycle-checked once, after every bot
    // is added.
    let mut bot_contracts: Vec<(
        String,
        Vec<quant::core::SignalSpec>,
        Vec<quant::core::SignalName>,
    )> = Vec::new();
    for spec in bots {
        let parsed = parse_bot_spec(spec)?;
        let source = std::fs::read_to_string(&parsed.path)?;
        let bot = quant::script::RhaiBot::compile(&parsed.name, &source)?;
        let instrument = Symbol::new(bot.config().instrument.clone())?;
        // Capture the signal contract before the bot moves into its handle.
        let publishes = bot.config().publishes.clone();
        let subscribes = bot.config().subscribe.clone();
        sup.add(
            BotHandle::new(&parsed.name, instrument, Box::new(bot)),
            parsed.sleeve,
        )?;
        bot_contracts.push((parsed.name.clone(), publishes, subscribes));
        println!(
            "  bot {} · sleeve {} · {}",
            parsed.name, parsed.sleeve, parsed.path
        );
    }
    // Register what each bot PUBLISHES and reject a publish/subscribe cycle
    // before any tick flows. (See `wire_bot_signals`.)
    wire_bot_signals(&mut sup, &bot_contracts)?;

    // External signal sources, one TOML file each (docs/operate/config.md conf.d). Each
    // becomes a producer task feeding a channel the runner drains. A disabled
    // source is still parsed and validated, so `enabled = false` never becomes
    // the way a config error hides.
    let mut sources: Vec<Box<dyn SignalSource>> = Vec::new();
    for path in signal_sources {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Other(anyhow::anyhow!("reading {}: {e}", path.display())))?;
        let cfg: SignalSourceConfig = toml::from_str(&text).map_err(|e| {
            Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: {}: {e}",
                path.display()
            ))
        })?;
        let http = HttpSignalSource::from_config(&cfg)?; // validates even if disabled
        if !cfg.enabled {
            println!("  signal {} · SKIP (disabled)", cfg.name);
            continue;
        }
        // Register the spec so bots may subscribe and the ingested value
        // validates, then split into the drained side (a ChannelSignalSource the
        // runner polls) and the produced side (a poll loop on its own task).
        sup.register_source_signals(&cfg.name, std::slice::from_ref(&http.spec))?;
        let (chan, tx) = ChannelSignalSource::new(cfg.name.clone(), vec![http.spec.clone()], 256);
        sources.push(Box::new(chan));
        println!("  signal {} · {} · every {}", cfg.name, cfg.url, cfg.poll);
        tokio::spawn(quant::plugins::ingress::signal_source::http::poll_loop(
            http, tx,
        ));
    }

    // Websocket signal sources, same conf.d shape but push instead of poll: each
    // holds a socket open and feeds the channel the runner drains. Identical
    // registration to the HTTP block above — only the producer task differs.
    for path in ws_signal_sources {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Other(anyhow::anyhow!("reading {}: {e}", path.display())))?;
        let cfg: WsSignalSourceConfig = toml::from_str(&text).map_err(|e| {
            Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: {}: {e}",
                path.display()
            ))
        })?;
        let ws = WsSignalSource::from_config(&cfg)?; // validates even if disabled
        if !cfg.enabled {
            println!("  signal {} · SKIP (disabled)", cfg.name);
            continue;
        }
        sup.register_source_signals(&cfg.name, std::slice::from_ref(&ws.spec))?;
        let (chan, tx) = ChannelSignalSource::new(cfg.name.clone(), vec![ws.spec.clone()], 256);
        sources.push(Box::new(chan));
        println!("  signal {} · {} · streaming", cfg.name, cfg.url);
        tokio::spawn(quant::plugins::ingress::signal_source::ws::stream_loop(
            ws, tx,
        ));
    }

    // Webhook signal sources: values arrive by POST /signals/<name>, so there is
    // no producer task — the HTTP handler is the producer. Each still registers a
    // spec and a drained ChannelSignalSource exactly as above; its sink (the
    // source that parses a request, plus the channel sender) goes into the map
    // the handler looks the name up in.
    let mut webhooks = std::collections::HashMap::new();
    for path in webhook_signals {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Other(anyhow::anyhow!("reading {}: {e}", path.display())))?;
        let cfg: WebhookSignalSourceConfig = toml::from_str(&text).map_err(|e| {
            Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: {}: {e}",
                path.display()
            ))
        })?;
        let hook = WebhookSignalSource::from_config(&cfg)?; // validates even if disabled
        if !cfg.enabled {
            println!("  signal {} · SKIP (disabled)", cfg.name);
            continue;
        }
        let spec = hook.spec.clone();
        sup.register_source_signals(&cfg.name, std::slice::from_ref(&spec))?;
        let (chan, tx) = ChannelSignalSource::new(cfg.name.clone(), vec![spec.clone()], 256);
        sources.push(Box::new(chan));
        println!(
            "  signal {} · POST /signals/{} · webhook",
            cfg.name, cfg.name
        );
        webhooks.insert(spec.name.clone(), WebhookSink { source: hook, tx });
    }

    let addr: std::net::SocketAddr = bind
        .parse()
        .map_err(|e| Error::Other(anyhow::anyhow!("bad --bind {bind}: {e}")))?;

    // The supervisor is shared: the HTTP handlers read and command it while
    // the feed drives it. One subscription, fanned out in-process — N bots on
    // one instrument cost exactly one websocket connection.
    let supervisor = Arc::new(Mutex::new(sup));
    let last_price = Arc::new(Mutex::new(Decimal::from(42_000)));

    // The live-event bus: the feed runner pings it each bar, `GET /events`
    // streams the pings, and the dashboard refetches. A clone goes to the
    // runner; the sender in `AppState` is what SSE subscribers attach to.
    let (events_tx, _events_rx) = tokio::sync::broadcast::channel::<String>(256);

    // Load config.toml from the CONFIG dir (not the data dir) and build the
    // shared object store. A missing file falls back to the local default rooted
    // at the data dir, so the zero-config run is unchanged.
    let config_dir = resolve_config_dir();
    let config = quant::config::Config::load(config_path.as_deref(), &config_dir)?;
    let storage = quant::data::Storage::from_config(&config.storage, &data_dir)?;

    // Wire the alert bus if [notifier] is enabled: gate rejections at/above the
    // threshold flow to a log notifier always, plus a webhook when
    // QUANT_NOTIFIER_WEBHOOK holds a POST URL (read by name so the webhook
    // token stays out of config.toml). The bus's worker drains off the hot path.
    if config.notifier.enabled {
        use quant::core::status::Severity;
        use quant::plugins::egress::notifier::{
            LogNotifier, NotificationBus, Notifier, WebhookNotifier,
        };
        let threshold: Severity = config.notifier.threshold.parse()?;
        let mut notifiers: Vec<Box<dyn Notifier>> = vec![Box::new(LogNotifier::new(threshold))];
        match std::env::var("QUANT_NOTIFIER_WEBHOOK") {
            Ok(url) if !url.is_empty() => {
                notifiers.push(Box::new(WebhookNotifier::new("webhook", url, threshold)));
                println!("  notifier · log + webhook · threshold {threshold}");
            }
            _ => println!(
                "  notifier · log · threshold {threshold} (set QUANT_NOTIFIER_WEBHOOK for push)"
            ),
        }
        let (bus, worker) = NotificationBus::new(notifiers, 256);
        tokio::spawn(worker);
        supervisor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set_notifier(bus);
    }

    // Wire the InfluxDB telemetry export if [influxdb] is enabled: account
    // numbers, orders, and money-path metrics are mirrored into an InfluxDB v2
    // bucket for Grafana. The write token is read by name from
    // QUANT_INFLUXDB_TOKEN (never config); enabled-but-no-token disables export
    // with a warning rather than authenticating with an empty token. The bus's
    // worker drains off the hot path; a full queue or dead InfluxDB drops points.
    let telemetry = if config.influxdb.enabled {
        match quant::config::InfluxDbConfig::token() {
            Some(token) => {
                use quant::plugins::egress::influxdb::{InfluxDbEgress, TelemetryBus};
                let sink = InfluxDbEgress::new(
                    &config.influxdb.url,
                    &config.influxdb.org,
                    &config.influxdb.bucket,
                    token,
                );
                let (bus, worker) = TelemetryBus::new(sink, 4096);
                tokio::spawn(worker);
                println!(
                    "  influx · telemetry -> {} bucket {}",
                    config.influxdb.url, config.influxdb.bucket
                );
                Some(Arc::new(bus))
            }
            None => {
                eprintln!(
                    "⚠ [influxdb].enabled but QUANT_INFLUXDB_TOKEN is unset — telemetry export disabled"
                );
                None
            }
        }
    } else {
        None
    };

    // Install the Prometheus recorder so the money-path counters (turned on in
    // `main` when [observability].metrics is set) become scrapable at
    // GET /metrics. Only `serve` does this — a one-shot CLI has nothing to
    // scrape. `None` leaves that route a 404.
    let metrics = if quant::observability::is_enabled() {
        let handle = quant::observability::install_prometheus();
        if handle.is_some() {
            println!("  metrics · GET /metrics (Prometheus, authenticated)");
        }
        handle
    } else {
        None
    };

    // Open the plugin-config override store (file defaults from conf.d ⊕
    // SurrealDB overrides). serve OWNS the embedded database — the CLI
    // `quant plugin config` form reaches it through GET/PUT
    // /plugins/{name}/override rather than opening the single-process DB itself.
    // A failure to open disables the override routes (they 503) but never stops
    // serve; file defaults still load.
    let config_store = match quant::store::overrides::ConfigStore::open(
        &config_dir,
        data_dir.join("config-overrides"),
    )
    .await
    {
        Ok(store) => {
            println!("  config · plugin overrides in SurrealDB (embedded)");
            Some(Arc::new(store))
        }
        Err(e) => {
            eprintln!("⚠ config override store unavailable: {e} — file defaults only");
            None
        }
    };

    // The entity/profile database behind /entity/* (types, records,
    // relationships — the store the auto-CRUD UI renders from). A failure to
    // open disables those routes (503) but never stops serve.
    let entity_store =
        match quant::store::entity::EntityStore::open(data_dir.join("entities")).await {
            Ok(store) => {
                println!("  entity · profile/meta-schema store in SurrealDB (embedded)");
                Some(std::sync::Arc::new(store))
            }
            Err(e) => {
                eprintln!("⚠ entity store unavailable: {e} — /entity routes disabled");
                None
            }
        };

    // Seed the entity types declared in config (`[[entity.types]]`) — an
    // idempotent upsert, so a fresh server (or a test box) has schema types
    // available immediately without a manual API call, and a restart updates
    // them in place. Only the schema is seeded, never records. A failed type
    // logs a warning but never stops serve.
    if let Some(store) = &entity_store {
        let mut seeded = 0usize;
        for def in &config.entity.types {
            match store.define_type(def).await {
                Ok(()) => seeded += 1,
                Err(e) => eprintln!("⚠ entity type '{}' from config not seeded: {e}", def.name),
            }
        }
        if seeded > 0 {
            println!("  entity · seeded {seeded} type(s) from config");
        }
    }

    // Seed the in-memory secret store from the encrypted-at-rest store, so a
    // restart restores every secret the operator set. Requires QUANT_MASTER_KEY;
    // without it there is nothing at rest to load.
    let mut secret_store = SecretStore::new();
    if let Some(store) = &config_store {
        if store.secrets_enabled() {
            match store.load_all_secrets().await {
                Ok(secrets) => {
                    let n = secrets.len();
                    for (name, value) in secrets {
                        secret_store.set(&name, &value);
                    }
                    if n > 0 {
                        println!("  secrets · loaded {n} from the encrypted store");
                    }
                }
                Err(e) => eprintln!("⚠ could not load secrets from the encrypted store: {e}"),
            }
        }
    }

    // Multi-user auth (SQLite RBAC). Active only when QUANT_AUTH_PEPPER is set —
    // the pepper keys the token HMAC and must be stable across restarts, so it is
    // the operator's to manage (env). Without it, only the break-glass QUANT_TOKEN
    // authenticates, exactly as before this feature. JWT login additionally needs
    // QUANT_JWT_SECRET; API tokens + bootstrap work without it.
    // The token-HMAC pepper: an explicit QUANT_AUTH_PEPPER wins; otherwise a
    // per-user pepper is auto-generated and persisted on first run. This keeps
    // the auth store always available so local session discovery works with
    // zero config (the console auto-connects) — without it, the protected
    // routes would demand a token no one had published.
    let auth = match quant::paths::resolve_or_create_pepper() {
        Ok((pepper, created)) => {
            if created {
                println!(
                    "  auth · generated a local server pepper at {} (owner-only)",
                    quant::paths::pepper_path().display()
                );
            }
            match quant::store::auth::AuthStore::open(data_dir.join("auth.db"), pepper).await {
                Ok(store) => {
                    let n = store.count_users().await.unwrap_or(0);
                    println!("  auth · multi-user enabled ({n} user(s); QUANT_TOKEN is break-glass admin)");
                    Some(Arc::new(store))
                }
                Err(e) => {
                    eprintln!("⚠ auth store unavailable: {e} — QUANT_TOKEN only");
                    None
                }
            }
        }
        Err(e) => {
            eprintln!("⚠ could not resolve auth pepper: {e} — QUANT_TOKEN only");
            None
        }
    };
    // JWT session tokens: 1-hour TTL. `None` when QUANT_JWT_SECRET is unset.
    let jwt = quant::server::jwt::Jwt::from_env(3600).map(Arc::new);
    if jwt.is_some() {
        println!("  auth · JWT login at POST /login");
    }
    // Yubico OTP validator: the second factor for safety-critical ops. `None`
    // unless QUANT_YUBICO_CLIENT_ID + QUANT_YUBICO_SECRET_KEY are set; the
    // validator URL is QUANT_YUBICO_VERIFY_URL or the public YubiCloud. A
    // malformed secret is fatal (fail closed) rather than a silently-absent 2FA.
    let yubico = {
        let url = std::env::var("QUANT_YUBICO_VERIFY_URL").ok();
        match quant::server::yubico::Yubico::from_env(url.as_deref()) {
            Ok(y) => y.map(Arc::new),
            Err(e) => return Err(e),
        }
    };
    if yubico.is_some() {
        println!("  auth · 2FA enabled (YubiKey OTP on safety-critical operations)");
    }
    // Local session discovery: publish a named-admin token to the per-user
    // session file so a same-host client connects without the operator copying a
    // token by hand. Seeds/rotates the OS-username admin (see the helper).
    let session_publish = publish_local_session(&auth, addr).await;

    let state = Arc::new(AppState {
        supervisor: supervisor.clone(),
        secrets: Mutex::new(secret_store),
        token,
        applied: Mutex::new(Default::default()),
        bars_cache: Mutex::new(BarsCache::default()),
        last_price: last_price.clone(),
        latest_quotes: Arc::new(Mutex::new(std::collections::HashMap::new())),
        jobs: quant::server::jobs::Jobs::new(),
        data_dir: data_dir.clone(),
        storage,
        // Plugin `conf.d/` drop-ins live under the config dir, alongside
        // config.toml — not the data dir.
        config_dir,
        config_store,
        entity_store,
        auth,
        jwt,
        yubico,
        webhooks,
        events: events_tx.clone(),
        metrics,
    });

    // `serve` drives ONE live feed today. A fleet spanning multiple instruments
    // would silently mis-serve — only the first instrument gets a feed, and an
    // immediate signal reaction would size a bot on another instrument at the
    // feed symbol's price. Reject that loudly rather than mislead; a
    // single-instrument fleet (many bots, one instrument) is fine. Multi-feed is
    // tracked separately.
    {
        let sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
        let mut instruments: Vec<&str> = sup.bots.iter().map(|b| b.instrument.as_str()).collect();
        instruments.sort();
        instruments.dedup();
        if instruments.len() > 1 {
            return Err(Error::Other(anyhow::anyhow!(
                "serve drives a single feed, but the fleet spans {} instruments ({}). \
                 Deploy bots on one instrument per `serve` until multi-feed lands.",
                instruments.len(),
                instruments.join(", ")
            )));
        }
    }

    // Drive the bots from a live feed, if any of them named an instrument.
    let feed_instrument = state
        .supervisor
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .bots
        .first()
        .map(|b| b.instrument.clone());

    if let Some(instrument) = feed_instrument {
        let tf: Timeframe = "1m".parse()?;
        println!("  feed  {instrument} {tf} (one subscription, shared)");

        // L1 quote feed → the cache `GET /quote` serves and which server-side
        // alert-crossing evaluation reads. Coinbase is the feed venue (bots are
        // pinned to it); an unsupported venue logs once and does not retry. A
        // dropped socket reconnects. Quotes are keyed by uppercased symbol, how
        // `/quote` looks them up.
        let quote_cache = state.latest_quotes.clone();
        let quote_symbol = instrument.clone();
        let alert_store = quant::server::alerts::AlertStore::new(data_dir.clone());
        let alert_events = events_tx.clone();
        tokio::spawn(async move {
            let (qtx, mut qrx) = tokio::sync::mpsc::channel::<quant::core::Quote>(256);
            // Alert evaluation runs on its OWN task, fed a (symbol, mid) per quote,
            // so its file I/O — list, and the fsync in mark_triggered — can never
            // stall the quote-cache updates GET /quote serves. The channel is
            // best-effort: if a burst of fires backs it up, quotes are dropped from
            // ALERT eval only (a rare missed crossing), never from the cache.
            let (atx, mut arx) = tokio::sync::mpsc::channel::<(String, f64)>(256);
            tokio::spawn(async move {
                use quant::server::alerts::AlertMonitor;
                let mut monitor = AlertMonitor::new();
                // Reload the cached definitions only when the file actually changes
                // (create/delete/fire all rewrite it atomically -> a new change
                // key), so a brand-new alert is visible on the very next quote — no
                // blind window — without re-reading the file on every tick. Capture
                // the key BEFORE the content: if a write lands between the two, the
                // key is then older than the content, so the next quote reloads
                // (redundantly) — never the reverse, which would pair a fresh key
                // with stale content and mask the write indefinitely.
                let mut last_key = alert_store.change_key();
                let mut alerts = alert_store.list().unwrap_or_default();
                while let Some((symbol, price)) = arx.recv().await {
                    let key = alert_store.change_key();
                    if key != last_key {
                        last_key = key;
                        alerts = alert_store.list().unwrap_or_default();
                    }
                    // Owned copies so the `alerts` borrow is released before a fire
                    // rewrites the file (which the next quote reloads).
                    let fired: Vec<(String, String, Option<String>)> = monitor
                        .observe(&symbol, price, &alerts)
                        .into_iter()
                        .map(|a| {
                            (
                                a.id.clone(),
                                format!("{} {} {}", a.symbol, a.op.as_str(), a.price),
                                a.message.clone(),
                            )
                        })
                        .collect();
                    if fired.is_empty() {
                        continue;
                    }
                    for (id, desc, message) in &fired {
                        // Fire-once: disarm and stamp. A lost write just means the
                        // rule may re-fire on a later crossing — never a panic.
                        match alert_store.mark_triggered(id, chrono::Utc::now()) {
                            Ok(true) => match message {
                                Some(m) => {
                                    tracing::info!(alert = %id, "price alert fired: {desc} — {m}")
                                }
                                None => tracing::info!(alert = %id, "price alert fired: {desc}"),
                            },
                            Ok(false) => {} // already disarmed by a concurrent fire
                            Err(e) => {
                                tracing::warn!(alert = %id, "alert fired but could not be recorded: {e}")
                            }
                        }
                    }
                    // The fire bumped the file mtime, so the next quote reloads and
                    // drops the disarmed rules; nudge any dashboard to refetch now.
                    let _ = alert_events.send(String::from("alerts"));
                }
            });
            tokio::spawn(async move {
                use rust_decimal::prelude::ToPrimitive;
                while let Some(q) = qrx.recv().await {
                    let key = q.symbol.as_str().to_uppercase();
                    let symbol = q.symbol.as_str().to_string();
                    // Only a valid TWO-sided quote drives alert evaluation. A venue
                    // can send 0 for a missing side; the resulting mid (0, or half
                    // the live side) would falsely cross a Below alert and disarm
                    // it. Require both sides positive before forwarding; the cache
                    // still records the raw quote for GET /quote.
                    let two_sided = q.bid.0 > rust_decimal::Decimal::ZERO
                        && q.ask.0 > rust_decimal::Decimal::ZERO;
                    let price = q.mid().0.to_f64().filter(|p| p.is_finite() && *p > 0.0);
                    quote_cache.lock().expect("quotes lock").insert(key, q);
                    if two_sided {
                        if let Some(price) = price {
                            // Best-effort: drop rather than block the cache if eval lags.
                            let _ = atx.try_send((symbol, price));
                        }
                    }
                }
            });
            quant::plugins::ingress::data_source::stream_quotes_resilient(
                quant::core::Venue::Coinbase,
                &quote_symbol,
                qtx,
            )
            .await;
        });

        // Bot publications are recorded forward into the same catalogue a
        // backtest reads, so a signal published live accrues history.
        let runs = quant::server::runs::RunStore::new(data_dir.clone());
        // Durable event store, opened only when [state] is enabled (default off).
        // Enabling it but failing to open is a hard error — an operator who asked
        // for durability must not silently run without it.
        let state_store = if config.state.enabled() {
            let store = quant::store::open_event_store(&config.state, &data_dir).await?;
            println!("  state  durable event store enabled");
            Some(store)
        } else {
            None
        };
        let signals = SignalStore::new(data_dir);
        let feed_events = events_tx.clone();
        let routing_config = config.routing.clone();
        tokio::spawn(async move {
            if let Err(e) = quant::server::runner::run(
                supervisor,
                last_price,
                instrument,
                tf,
                Some(signals),
                sources,
                Some(runs),
                Some(feed_events),
                state_store,
                routing_config,
                telemetry,
            )
            .await
            {
                tracing::error!("feed stopped: {e}");
            }
        });
    } else if !sources.is_empty() {
        // Sources are drained by the feed loop, which only starts when a bot
        // names an instrument. Configured sources with no bot to drive would
        // fill their channels and stall — say so rather than fail silently.
        println!(
            "  ⚠  {} signal source(s) configured but no bot names an instrument — \
             the feed that drains them will not start",
            sources.len()
        );
        // And CLOSE the channels by dropping the receiving halves: otherwise
        // `POST /signals/:name` happily returns `accepted: true` for the first
        // 256 pushes (the channel capacity) that nothing will ever read, and
        // only then starts failing. Dropped, the very first push gets an honest
        // 503 DATA.SINK_UNAVAILABLE.
        drop(sources);
    }

    http_serve(state, addr, false, session_publish).await
}

/// Publish a local session so a same-host client auto-discovers this server
/// without the operator copying a bearer token by hand.
///
/// Named-admin only (the token honors RBAC + 2FA): this needs the multi-user
/// auth store, so without `QUANT_AUTH_PEPPER` it returns `None` and the operator
/// uses `QUANT_TOKEN` manually as before. A superuser also gets `None` — root
/// runs from explicit config, not auto-seeded magic. On first run (empty store)
/// the OS-username user is seeded as an admin; on later runs its token is rotated
/// if it exists, else nothing is published (explicit user management is left
/// untouched). The minted token lives only in the session file and memory.
async fn publish_local_session(
    auth: &Option<std::sync::Arc<quant::store::auth::AuthStore>>,
    addr: std::net::SocketAddr,
) -> Option<quant::paths::SessionPublish> {
    if quant::paths::is_superuser() {
        return None;
    }
    let auth = auth.as_ref()?;
    // Fail fast if the address is already taken (typically a server already
    // running for this user). Seeding/rotating the token here — which bumps the
    // epoch and thus revokes the running server's outstanding JWTs — before we
    // know we can bind would silently break that healthy server. If the probe
    // cannot bind, publish nothing and let `serve`'s own bind surface the error.
    match std::net::TcpListener::bind(addr) {
        Ok(probe) => drop(probe),
        Err(_) => return None,
    }
    let username = quant::paths::os_username();
    let token = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    match auth.count_users().await {
        Ok(0) => {
            if let Err(e) = auth.create_user(now, &username, &token, &["admins"]).await {
                eprintln!("⚠ could not seed local admin '{username}': {e}");
                return None;
            }
            println!("  auth · seeded local admin '{username}' (member of admins)");
        }
        Ok(_) => match auth.get(&username).await {
            // Only rotate/publish for an actual ADMIN matching the OS user. A
            // non-admin user who merely shares the login name (e.g. a limited
            // `deploy` account) must not have their token silently rotated every
            // boot, nor be advertised as a session that cannot do admin work.
            Ok(Some(user)) if user.groups.iter().any(|g| g == "admins") => {
                if let Err(e) = auth.set_token(&username, &token).await {
                    eprintln!("⚠ could not rotate token for '{username}': {e}");
                    return None;
                }
            }
            // No matching admin (other users only, or a non-admin namesake):
            // respect explicit user management and publish nothing.
            _ => return None,
        },
        Err(e) => {
            eprintln!("⚠ could not read auth store: {e}");
            return None;
        }
    }
    Some(quant::paths::SessionPublish {
        path: quant::paths::session_path(),
        token,
    })
}

#[allow(clippy::too_many_arguments)]
async fn backtest(
    catalog: &Catalog,
    symbol: &str,
    tf: &str,
    venue: &str,
    from: Option<&str>,
    to: Option<&str>,
    bot: Option<&std::path::Path>,
    fast: usize,
    slow: usize,
    cash: f64,
    fee_bps: u32,
    slippage_bps: u32,
) -> Result<()> {
    use quant::backtest::{run as run_backtest, BacktestConfig};
    use quant::engine::{FillConfig, SizerConfig};
    use quant::plugins::process::strategy::SmaCross;

    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let venue: Venue = venue.parse()?;

    let mut bars = catalog.read(venue, &symbol, tf).await?;
    // Apply the `--from`/`--to` window (tested in cli::resolve_window). None means
    // no window; the resolver handles a `--to` without `--from` correctly.
    if let Some(range) = quant::cli::resolve_window(from, to, Utc::now())? {
        bars.retain(|b| range.contains(b.ts_open));
    }

    if bars.is_empty() {
        return Err(Error::Other(anyhow::anyhow!(
            "no bars stored for {symbol} {tf} on {venue} — run \
             `quant data run {symbol} --venue {venue} --from <DATE>` first"
        )));
    }

    let config = BacktestConfig {
        starting_cash: quant::backtest::validate_cash(cash)?,
        fill: FillConfig {
            fee_bps,
            slippage_bps,
        },
        sizer: SizerConfig::default(),
        // The same gate live uses. Single-strategy limits relax the portfolio
        // concentration cap — a lone strategy deploying its allocation is not
        // the "several bots stack into one instrument" failure that cap
        // exists for — while every check remains in place.
        enforce_risk: true,
        limits: quant::engine::GateLimits::single_strategy(),
    };

    // Same runner either way — the strategy is the only thing that varies.
    let mut compiled;
    let mut scripted;
    let (strategy, label): (&mut dyn quant::plugins::process::strategy::Strategy, String) =
        match bot {
            Some(path) => {
                let source = std::fs::read_to_string(path)?;
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "bot".into());
                scripted = quant::script::RhaiBot::compile(name.clone(), &source)?;
                (&mut scripted, format!("{name}.rhai"))
            }
            None => {
                compiled = SmaCross::new(fast, slow);
                (&mut compiled, format!("sma_cross({fast},{slow})"))
            }
        };

    let started = std::time::Instant::now();
    let result = run_backtest(&bars, strategy, &config)?;
    let elapsed = started.elapsed();

    let m = &result.metrics;
    let first = bars.first().expect("non-empty");
    let last = bars.last().expect("non-empty");

    println!();
    println!(
        "  {} {} · {} · {} bars · {} .. {} · {:.2?}",
        symbol,
        tf,
        label,
        m.bars,
        first.ts_open.format("%Y-%m-%d"),
        last.ts_close.format("%Y-%m-%d"),
        elapsed
    );
    println!();
    println!(
        "     return   {:>9.2}%        Sharpe     {:>8.2}",
        m.total_return * 100.0,
        m.sharpe
    );
    println!(
        "     max DD   {:>9.2}%        trades     {:>8}",
        m.max_drawdown * 100.0,
        m.trades
    );
    println!(
        "     equity   {:>9.0}         win rate   {:>7.0}%",
        m.ending_equity,
        m.win_rate * 100.0
    );
    println!(
        "     fees     {:>9.2}         in market  {:>7.0}%",
        m.fees,
        m.time_in_market * 100.0
    );
    if m.gross_pnl.abs() > f64::EPSILON {
        println!(
            "                                costs      {:>7.0}% of gross",
            m.cost_ratio * 100.0
        );
    }

    let warnings = m.warnings();
    if !warnings.is_empty() {
        println!();
        for w in warnings {
            println!("  ⚠  {w}");
        }
    }

    // Persist a run artifact so the dashboard (M8) can render this backtest.
    // Identically shaped to a paper or live run — one page renders all three.
    let run_id = format!(
        "bt_{}_{}",
        symbol.as_str().to_lowercase().replace('-', ""),
        Utc::now().format("%Y%m%dT%H%M%S")
    );
    let artifact = quant::server::runs::RunArtifact::from_backtest(
        &run_id,
        symbol.as_str(),
        tf.as_str(),
        Utc::now(),
        &bars,
        &result,
    );
    let store = quant::server::runs::RunStore::new(catalog.root());
    match store.write(&artifact) {
        Ok(()) => println!("  run saved · {run_id}  (view in `quant server` dashboard)"),
        Err(e) => eprintln!("  ⚠  could not save run artifact: {e}"),
    }
    println!();
    Ok(())
}

/// Platform data directory (bars, runs, state), per docs/operate/config.md.
fn resolve_data_dir(flag: Option<PathBuf>) -> PathBuf {
    // Platform- and scope-aware (quant::paths): `--data-dir`/`QUANT_DATA_DIR`
    // wins; else a superuser gets the system dir (`/var/lib/quant`) and every
    // other user their per-user dir. Windows/macOS are always per-user.
    quant::paths::data_dir(flag)
}

/// Platform **config** directory (`config.toml`, `conf.d/` drop-ins), per
/// docs/operate/config.md — distinct from the data dir (XDG_CONFIG_HOME vs
/// XDG_DATA_HOME on Linux). Config lives here; passing the data dir instead
/// silently ignored an operator's `config.toml` at the documented location.
/// `QUANT_CONFIG` still overrides the file path inside `Config::load`. A
/// superuser gets `/etc/quant`; every other user the per-user config dir.
fn resolve_config_dir() -> PathBuf {
    quant::paths::config_dir()
}

/// Register every bot's published-signal specs on `sup` and reject a
/// publish/subscribe cycle across the deployed set — the signal wiring `serve`
/// performs at boot, extracted so it is unit-testable without booting the server.
///
/// Both halves are load-bearing and coupled. Without registration the bot-to-bot
/// signal feature is silently dead: a publication is dropped as an unknown signal
/// (never entering the book or persisting) and a subscription reads `()` forever.
/// But registering *without* the cycle check would turn a cyclic config (A
/// publishes what B subscribes and vice-versa) from silently-inert into
/// silently-live — the startup-order-dependent nondeterminism `SignalGraph`
/// exists to reject. `contracts` is `(bot name, published specs, subscribed names)`.
fn wire_bot_signals(
    sup: &mut quant::server::supervisor::Supervisor,
    contracts: &[(
        String,
        Vec<quant::core::SignalSpec>,
        Vec<quant::core::SignalName>,
    )],
) -> Result<()> {
    use quant::plugins::ingress::signal_source::published::SignalGraph;
    let mut graph = SignalGraph::new();
    // Which bot first claimed each published name. `register_signal_specs` alone
    // cannot catch a cross-bot collision: every bot registers under the single
    // "bots" owner, and the registry's owner-reload allowance silently MERGES a
    // second bot that publishes the same name with an identical spec (only a
    // *differing* spec errors). Two live publishers writing one signal slot is
    // ambiguous — last-writer-per-bar wins by iteration order — so reject it
    // explicitly, naming both bots.
    let mut claimed: std::collections::BTreeMap<quant::core::SignalName, &str> =
        std::collections::BTreeMap::new();
    for (name, publishes, subscribes) in contracts {
        for s in publishes {
            if let Some(prev) = claimed.insert(s.name.clone(), name.as_str()) {
                return Err(Error::Other(anyhow::anyhow!(
                    "VALIDATION.DUPLICATE_NAME: signal '{}' is published by both \
                     '{prev}' and '{name}' — one signal has one publisher",
                    s.name
                )));
            }
        }
        sup.register_signal_specs(publishes)?;
        let publish_names: Vec<_> = publishes.iter().map(|s| s.name.clone()).collect();
        graph.add_bot(name.clone(), &publish_names, subscribes);
    }
    graph.validate()
}

/// Resolve the (instrument, timeframe) a backfill targets, letting a bot's
/// config supply what the CLI omits so `data fill --bot foo.rhai` fetches exactly
/// what `foo` trades. An explicit SYMBOL / `--tf` still wins over the script; the
/// timeframe defaults to `1h` when neither the CLI nor a bot names one. Errors if
/// no instrument can be determined at all.
fn resolve_fill_target(
    symbol: Option<String>,
    tf: Option<String>,
    bot_symbol: Option<String>,
    bot_tf: Option<String>,
) -> Result<(String, String)> {
    let symbol = symbol.or(bot_symbol).ok_or_else(|| {
        quant::core::Error::Other(anyhow::anyhow!(
            "no instrument: pass a SYMBOL or --bot <script> whose config names one"
        ))
    })?;
    let tf = tf.or(bot_tf).unwrap_or_else(|| "1h".to_string());
    Ok((symbol, tf))
}

async fn backfill(
    catalog: &Catalog,
    symbol: &str,
    tf: &str,
    venue: &str,
    from: &str,
    to: Option<&str>,
) -> Result<()> {
    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let venue: Venue = venue.parse()?;
    let range = TimeRange::new(
        parse_date(from)?,
        match to {
            Some(t) => parse_date(t)?,
            None => Utc::now(),
        },
    )?;

    // The one place a venue becomes a concrete adapter. Everything below treats
    // it as a `DataSource` and never learns which venue it is.
    let source = quant::plugins::ingress::data_source::for_venue(venue)?;
    // The SAME resilient chunked fetch the `/jobs` backfill uses (retry on a
    // transient 429, persist per chunk so an interruption resumes) — one path, so
    // the CLI and the server job cannot diverge. `backfill_range` computes the
    // missing ranges and short-circuits when the range is already stored.
    let written = quant::server::backfill::backfill_range(
        catalog,
        &*source,
        venue,
        &symbol,
        tf,
        range,
        |_frac, msg| println!("    {msg}"),
    )
    .await?;

    let report = catalog.verify(venue, &symbol, tf).await?;
    println!(
        "\n  ✓ {written} bars written · {} stored total",
        report.bars
    );
    if !report.is_clean() {
        println!(
            "  ⚠  {} gap(s) remain — `quant data verify` for detail",
            report.gaps.len()
        );
    }
    Ok(())
}

async fn status(catalog: &Catalog) -> Result<()> {
    let series = catalog.series().await?;
    if series.is_empty() {
        println!("  no data yet — try `quant data run BTC-USD --from 2024-01-01`");
        return Ok(());
    }

    println!("  {}\n", catalog.root().display());
    println!(
        "  {:<10} {:<10} {:<5} {:>8}  {:<24} GAPS",
        "VENUE", "SYMBOL", "TF", "BARS", "RANGE"
    );
    for (venue, symbol, tf) in series {
        let bars = catalog.read(venue, &symbol, tf).await?;
        let report = catalog.verify(venue, &symbol, tf).await?;
        let range = match (bars.first(), bars.last()) {
            (Some(a), Some(b)) => format!(
                "{} .. {}",
                a.ts_open.format("%Y-%m-%d"),
                b.ts_close.format("%Y-%m-%d")
            ),
            _ => "—".into(),
        };
        println!(
            "  {:<10} {:<10} {:<5} {:>8}  {:<24} {}",
            venue.as_str(),
            symbol.as_str(),
            tf.as_str(),
            bars.len(),
            range,
            if report.gaps.is_empty() {
                "—".to_string()
            } else {
                format!("{}", report.gaps.len())
            }
        );
    }
    Ok(())
}

async fn verify(catalog: &Catalog) -> Result<()> {
    let series = catalog.series().await?;
    if series.is_empty() {
        println!("  no data to verify");
        return Ok(());
    }

    let mut clean = true;
    for (venue, symbol, tf) in series {
        let report = catalog.verify(venue, &symbol, tf).await?;
        if report.is_clean() {
            println!("  ✓ {venue} {symbol} {tf}  {} bars", report.bars);
            continue;
        }
        clean = false;
        println!(
            "  ✗ {venue} {symbol} {tf}  {} bars · {} gap(s) · {} duplicate(s) · {} malformed",
            report.bars,
            report.gaps.len(),
            report.duplicates,
            report.malformed
        );
        for gap in report.gaps.iter().take(10) {
            println!(
                "      DATA.GAP_DETECTED  {} .. {}  ({} bars)",
                gap.after.format("%Y-%m-%d %H:%M"),
                gap.before.format("%Y-%m-%d %H:%M"),
                gap.missing_bars
            );
        }
        if report.gaps.len() > 10 {
            println!("      … and {} more", report.gaps.len() - 10);
        }
    }

    if !clean {
        println!("\n  Gaps are often genuine venue outages. Re-run backfill to refill:");
        println!("    quant data run <SYMBOL> --from <DATE>");
    }
    Ok(())
}

async fn bars(
    catalog: &Catalog,
    symbol: &str,
    tf: &str,
    venue: &str,
    limit: usize,
    sql: Option<&str>,
) -> Result<()> {
    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let venue: Venue = venue.parse()?;
    let q = quant::data::Query::open(catalog, venue, &symbol, tf).await?;

    let sql = sql.map(str::to_string).unwrap_or_else(|| {
        format!(
            "SELECT to_timestamp_seconds(ts_open) AS open_at, \
                    to_timestamp_seconds(ts_close) AS close_at, \
                    open, high, low, close, volume \
             FROM bars ORDER BY ts_open LIMIT {limit}"
        )
    });
    q.show(&sql).await
}

// Date and metric-formatting helpers moved to `quant::cli` (tested there);
// `parse_date`, `fmt_metric`, `fmt_delta`, and `fmt_signed_money` are imported
// at the top of this file. `--cash` validation lives in `quant::backtest::
// validate_cash` (tested there), shared with the HTTP compute job.

#[cfg(test)]
mod tests {
    use super::*;
    use quant::core::signal::SignalName;
    use quant::core::SignalSpec;
    use quant::server::supervisor::Supervisor;

    /// `data fill` resolves the instrument/timeframe from the CLI first, then a
    /// bot's config, then the `1h` default — and errors when nothing names one.
    #[test]
    fn fill_target_resolves_cli_over_bot_over_default() {
        // Explicit SYMBOL + --tf win over the bot's config.
        let (s, tf) = resolve_fill_target(
            Some("BTC-USD".into()),
            Some("5m".into()),
            Some("ETH-USD".into()),
            Some("1h".into()),
        )
        .unwrap();
        assert_eq!((s.as_str(), tf.as_str()), ("BTC-USD", "5m"));

        // Bot supplies both when the CLI omits them.
        let (s, tf) =
            resolve_fill_target(None, None, Some("ETH-USD".into()), Some("15m".into())).unwrap();
        assert_eq!((s.as_str(), tf.as_str()), ("ETH-USD", "15m"));

        // Timeframe falls back to 1h when neither CLI nor bot names one.
        let (_, tf) = resolve_fill_target(Some("BTC-USD".into()), None, None, None).unwrap();
        assert_eq!(tf, "1h");

        // No instrument anywhere is an error, not a silent empty symbol.
        assert!(resolve_fill_target(None, Some("1h".into()), None, None).is_err());
    }

    /// Regression: a CONFIGURED cloud backend that cannot build must ERROR, not
    /// silently fall back to the local data dir — otherwise the CLI writes to a
    /// different backend than `serve` reads (split brain) while reporting success.
    #[test]
    fn a_configured_cloud_backend_that_cannot_build_errors_instead_of_falling_back_to_local() {
        use quant::config::{Config, StorageConfig};
        // The default test build has neither the `aws` nor `gcp` feature, so an
        // s3 backend cannot build.
        let cfg = Config {
            storage: StorageConfig::S3 {
                bucket: "some-bucket".into(),
                region: None,
                prefix: None,
                endpoint: None,
            },
            ..Default::default()
        };
        let err = match catalog_from_config(Some(cfg), std::env::temp_dir()) {
            Ok(_) => {
                panic!("a configured-but-unbuildable cloud backend must not fall back to local")
            }
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("--features aws"),
            "the real cloud misconfiguration is surfaced, got: {err}"
        );

        // No config → the zero-config local default still works.
        assert!(catalog_from_config(None, std::env::temp_dir()).is_ok());
        // A local backend always builds (never errors).
        assert!(catalog_from_config(
            Some(Config {
                storage: StorageConfig::Local { path: None },
                ..Default::default()
            }),
            std::env::temp_dir()
        )
        .is_ok());
    }
    use rust_decimal_macros::dec;

    fn spec(name: &str) -> SignalSpec {
        SignalSpec::text(name, chrono::Duration::hours(6)).unwrap()
    }
    fn sig(name: &str) -> SignalName {
        SignalName::new(name).unwrap()
    }

    /// `paper` aggregates over a PRUNED buffer (O(recent ticks)) instead of the
    /// whole session every tick (O(n²)). This replicates its emit + prune + count
    /// loop over a fixed tick stream and asserts it yields the SAME closed bars —
    /// and the same total count — as aggregating the entire history at once.
    #[test]
    fn paper_pruned_aggregation_matches_the_full_aggregation() {
        use chrono::{TimeZone, Utc};
        use quant::core::event::Tick;
        use quant::core::{Price, Quantity, Symbol, Timeframe, Venue};
        use quant::data::aggregate::aggregate;
        use rust_decimal::Decimal;
        let sym = Symbol::new("BTC-USD").unwrap();
        let tf = Timeframe::H1;
        let base = 1_704_117_600i64; // hour-aligned
        let tick = |sec: i64, px: i64| Tick {
            ts: Utc.timestamp_opt(base + sec, 0).unwrap(),
            symbol: sym.clone(),
            price: Price(Decimal::from(px)),
            size: Quantity(Decimal::ONE),
        };
        // Ticks across four hourly buckets; each later bucket's first tick closes
        // the previous one.
        let stream = [
            tick(10, 100),
            tick(1800, 110),
            tick(3500, 105), // bucket 0
            tick(3700, 120),
            tick(7100, 130), // bucket 1 (closes 0)
            tick(7300, 140), // bucket 2 (closes 1)
            tick(11000, 90), // bucket 3 (closes 2)
        ];
        let now = stream.last().unwrap().ts;

        // Reference: every closed bar from aggregating the WHOLE stream at once.
        let reference = aggregate(&stream, tf, Venue::Coinbase, now);

        // paper's pruned path: emit new bars, then prune the buffer past the last
        // closed bar (emitted resets to 0), counting bars via `total_bars`.
        let (mut agg, mut emitted, mut total_bars) = (Vec::<Tick>::new(), 0usize, 0usize);
        let mut got = Vec::new();
        for t in &stream {
            agg.push(t.clone());
            let bars = aggregate(&agg, tf, Venue::Coinbase, t.ts);
            if bars.len() <= emitted {
                continue;
            }
            got.extend_from_slice(&bars[emitted..]);
            total_bars += bars.len() - emitted;
            emitted = bars.len();
            if let Some(last) = bars.last() {
                let cutoff = last.ts_close;
                agg.retain(|x| x.ts >= cutoff);
                emitted = 0;
            }
        }
        assert_eq!(got, reference, "pruned aggregation must match the full");
        assert_eq!(total_bars, reference.len(), "the bar count must be exact");
    }

    /// Regression test: `test`/`backtest` and `backfill bars` used to hardcode
    /// `Venue::Coinbase`, silently ignoring the venue the caller's data was
    /// actually backfilled under (ONLY `backfill run` and `paper` accepted
    /// `--venue`). Both now parse it, default to `coinbase` so existing
    /// invocations are unaffected.
    #[test]
    fn backtest_and_bars_accept_a_venue_flag() {
        use clap::Parser;

        let cli = Cli::parse_from(["quant", "bot", "test", "BTC-USD", "--venue", "kraken"]);
        match cli.command {
            Some(Command::Bot {
                cmd: BotCmd::Test { venue, .. },
            }) => assert_eq!(venue, "kraken"),
            other => panic!("expected bot test, got {other:?}"),
        }

        let cli = Cli::parse_from(["quant", "bot", "test", "BTC-USD"]);
        match cli.command {
            Some(Command::Bot {
                cmd: BotCmd::Test { venue, .. },
            }) => assert_eq!(venue, "coinbase", "default is unchanged"),
            other => panic!("expected bot test, got {other:?}"),
        }

        // `data` is the command; `backfill` still works as an alias.
        let cli = Cli::parse_from(["quant", "data", "bars", "BTC-USD", "--venue", "binance"]);
        match cli.command {
            Some(Command::Data {
                what: Backfill::Bars { venue, .. },
            }) => assert_eq!(venue, "binance"),
            other => panic!("expected Data::Bars, got {other:?}"),
        }
        // The alias resolves to the same variant.
        let aliased = Cli::parse_from(["quant", "backfill", "verify"]);
        assert!(matches!(
            aliased.command,
            Some(Command::Data {
                what: Backfill::Verify
            })
        ));
    }

    #[test]
    fn wire_bot_signals_registers_publishes_and_accepts_an_acyclic_set() {
        // A publishes "regime", B subscribes to it — a valid one-way contract.
        let mut sup = Supervisor::new(dec!(100000));
        let contracts = vec![
            ("A".to_string(), vec![spec("regime")], vec![]),
            ("B".to_string(), vec![], vec![sig("regime")]),
        ];
        wire_bot_signals(&mut sup, &contracts).expect("acyclic contract wires cleanly");
        // The published spec is now registered, so an observed value validates
        // instead of being dropped as unknown — the exact gap serve left open.
        let v = quant::core::signal::SignalValue::immediate(
            sig("regime"),
            chrono::DateTime::<chrono::Utc>::from_timestamp(1_700_000_000, 0).unwrap(),
            quant::core::signal::SignalDatum::Text("risk_off".into()),
        )
        .unwrap();
        assert!(
            sup.validate_signal(&v).is_ok(),
            "the published signal is registered and validates"
        );
    }

    #[test]
    fn wire_bot_signals_rejects_two_bots_publishing_the_same_name() {
        // Two bots publishing "regime" with an IDENTICAL spec would be silently
        // merged by the registry (shared "bots" owner + reload allowance), so
        // wire_bot_signals must reject the collision explicitly — one signal has
        // one publisher, else last-writer-per-bar wins by iteration order.
        let mut sup = Supervisor::new(dec!(100000));
        let contracts = vec![
            ("A".to_string(), vec![spec("regime")], vec![]),
            ("B".to_string(), vec![spec("regime")], vec![]),
        ];
        let err = wire_bot_signals(&mut sup, &contracts)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("DUPLICATE_NAME") && err.contains('A') && err.contains('B'),
            "names both publishers: {err}"
        );
    }

    #[test]
    fn wire_bot_signals_rejects_a_publish_subscribe_cycle() {
        // A publishes x & subscribes y; B publishes y & subscribes x — a cycle,
        // which must be refused at boot rather than run nondeterministically.
        let mut sup = Supervisor::new(dec!(100000));
        let contracts = vec![
            ("A".to_string(), vec![spec("x")], vec![sig("y")]),
            ("B".to_string(), vec![spec("y")], vec![sig("x")]),
        ];
        assert!(
            wire_bot_signals(&mut sup, &contracts).is_err(),
            "a two-bot cycle is rejected"
        );
    }
}
