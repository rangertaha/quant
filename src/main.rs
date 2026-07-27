//! The `quant` binary.
//!
//! Commands: `data status/verify/bars` (alias `backfill`), `bot
//! validate/test/…`, `status`, `mcp`. A `--completions <shell>` flag prints a
//! completion script. See docs/cli/index.md for the full reference.

use std::path::PathBuf;

use chrono::Utc;
use clap::{Parser, Subcommand};

use quant::core::{Error, Result, Symbol, Timeframe, Venue};
use quant::data::Catalog;

/// The `quant` wordmark in ASCII (figlet, "slant"). Shown at the top of
/// `--help`. Raw string so the backslashes and backtick in the art stay
/// literal.
const WORDMARK: &str = r"                           __
  ____ ___  ______ _____  / /_
 / __ `/ / / / __ `/ __ \/ __/
/ /_/ / /_/ / /_/ / / / / /_
\__, /\__,_/\__,_/_/ /_/\__/
  /_/";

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
        "One binary inspects the stored market data and backtests a strategy ",
        "over it — the same script the live system runs, unchanged. Market data ",
        "lives in a local Parquet catalogue; nothing else is required."
    ),
    propagate_version = true,
    arg_required_else_help = true,
    after_help = "ENVIRONMENT:\n\
        \x20 QUANT_DATA_DIR   catalogue + state location (see --data-dir)\n\
        \x20 QUANT_LOG        tracing filter, e.g. quant=debug (default quant=info)\n\n\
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
    /// Inspect market data in the local catalogue.
    ///
    /// `status`, `verify`, and `bars` inspect what is stored. These verbs are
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

    /// Run an MCP server — placeholder for future work.
    ///
    /// Will expose the platform to AI agents/tools over MCP. Not implemented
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

}

/// `quant bot ...` subcommands. `validate` and `test` are real; the
/// lifecycle/store ops are placeholders until a bot store lands.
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

#[derive(Subcommand, Debug)]
enum Backfill {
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
/// rather than trading for real.
async fn live(bind: &str, acknowledged: bool) -> Result<()> {
    if !acknowledged {
        return Err(Error::Other(anyhow::anyhow!(
            "LIVE.NOT_ARMED: live trading places REAL orders. Re-run with \
             --i-understand-real-money to acknowledge."
        )));
    }
    Err(Error::Other(anyhow::anyhow!(
        "LIVE.NOT_WIRED: real-broker execution is not wired yet — no live venue \
         orders are placed (bind {bind} unused). Arming lands with the real-broker \
         + YubiKey-2FA work (docs/planning/auth-multiuser-2fa.md)."
    )))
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
        BotCmd::List => "needs a bot store to enumerate deployed bots",
        BotCmd::Log { .. } => "needs log capture; see the server logs / dashboard",
        BotCmd::Create { .. } | BotCmd::Update { .. } | BotCmd::Delete { .. } => {
            "needs a bot store to persist scripts + deploy config"
        }
        BotCmd::Fill { .. } => "read fills from the server /account or a run artifact",
        BotCmd::Train { .. } => "ML training is future work (docs/planning/training.md)",
        BotCmd::Test { .. } | BotCmd::Live { .. } => {
            unreachable!("test/live are handled directly in the Bot dispatch")
        }
        BotCmd::Pause { .. } => "control plane: POST /commands (pause) on the running server",
        BotCmd::Flat { .. } => "control plane: POST /commands (flatten)",
        BotCmd::Kill { .. } => "control plane: POST /commands (kill)",
        BotCmd::Validate { .. } => unreachable!("handled above"),
    };
    Err(Error::Other(anyhow::anyhow!("BOT.NOT_IMPLEMENTED: {note}")))
}


/// Choose the CLI catalogue backend from an optional loaded config.
///
/// The CLI must read/write the storage backend `[storage]` names — otherwise an
/// operator with `backend = "s3"` writes to the local data dir while everything
/// else reads an empty cloud store, a split brain. A LOCAL backend delegates to
/// `Catalog::new` (identical layout), so the zero-config path is unchanged.
///
/// Crucially, a CONFIGURED backend that fails to build — a cloud backend missing
/// its feature (`requires building with --features aws`) or a bad bucket/region —
/// is a HARD error, never a silent fall back to the local dir: that fallback
/// reintroduces the split brain while reporting success.
/// `Storage::from_config` for a local backend always builds, so the `?` only
/// fires on a real cloud misconfiguration.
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
    // Honor [storage] so the CLI catalogue reads and writes the backend the
    // config names (see `catalog_from_config`).
    let cfg = quant::config::Config::load(config_path.as_deref(), &resolve_config_dir()).ok();
    let catalog = catalog_from_config(cfg, data_dir)?;

    match command {
        Command::Data { what } => match what {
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
        Command::Mcp => Err(Error::Other(anyhow::anyhow!(
            "MCP.NOT_IMPLEMENTED: the MCP server is a placeholder for future work \
             (exposing the platform to AI agents/tools over MCP)."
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
            BotCmd::Live {
                bind,
                i_understand_real_money,
            } => live(&bind, i_understand_real_money).await,
            other => bot_cmd(other),
        },
        Command::Lock => Err(Error::Other(anyhow::anyhow!(
            "LOCK.NOT_IMPLEMENTED: control-plane lock is a placeholder for future work"
        ))),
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
    use quant::engine::strategy::SmaCross;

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
            "no bars stored for {symbol} {tf} on {venue} — check \
             `quant data status` for what the catalogue holds"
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
    let (strategy, label): (&mut dyn quant::engine::strategy::Strategy, String) =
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

async fn status(catalog: &Catalog) -> Result<()> {
    let series = catalog.series().await?;
    if series.is_empty() {
        println!("  no data yet — the catalogue is empty");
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
        println!("\n  Gaps are often genuine venue outages — refill the range to close them.");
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

// Date and metric-formatting helpers moved to `quant::cli` (tested there).
// `--cash` validation lives in `quant::backtest::validate_cash` (tested there).

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a CONFIGURED cloud backend that cannot build must ERROR, not
    /// silently fall back to the local data dir — otherwise the CLI writes to a
    /// different backend than the config names (split brain) while reporting
    /// success.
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

    /// Regression test: `bot test` and `data bars` used to hardcode
    /// `Venue::Coinbase`, silently ignoring the venue the caller's data was
    /// actually stored under. Both now parse it, defaulting to `coinbase` so
    /// existing invocations are unaffected.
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
}
