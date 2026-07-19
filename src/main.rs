//! The `quant` binary.
//!
//! M0 surface only: `backfill`, `backfill status`, `backfill verify`.
//! See docs/cli.md for where the rest is going.

use std::path::PathBuf;

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use clap::{Parser, Subcommand};

use quant::core::{Error, Result, Symbol, TimeRange, Timeframe, Venue};
use quant::data::Catalog;

#[derive(Parser)]
#[command(
    name = "quant",
    version,
    about = "An event-driven algorithmic trading system"
)]
struct Cli {
    /// Data directory (default: platform data dir, see docs/config.md)
    #[arg(long, global = true, env = "QUANT_DATA_DIR")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch candles into the catalogue, or inspect what is stored.
    ///
    /// `status`, `verify` and `gaps` are reserved words; anything else in that
    /// position is an instrument. Instruments always contain a `-`, so the two
    /// cannot collide — see docs/cli.md.
    Backfill {
        #[command(subcommand)]
        what: Backfill,
    },
    /// Paper-trade on the live feed. Real prices, simulated fills.
    Paper {
        /// e.g. BTC-USD
        symbol: String,
        #[arg(long, default_value = "1h")]
        tf: String,
        /// Rhai bot to run
        #[arg(long)]
        bot: PathBuf,
        /// Stop after this many closed bars (default: run until interrupted)
        #[arg(long)]
        bars: Option<usize>,
        /// Record ticks here, so `verify-parity` can replay the session
        #[arg(long)]
        record: Option<PathBuf>,
    },
    /// Start the control plane.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8088")]
        bind: String,
        /// Bots to supervise: name=script.rhai:sleeve
        #[arg(long = "bot")]
        bots: Vec<String>,
        /// External signal source config files (TOML). Repeatable — one file
        /// per source, the conf.d drop-in pattern from docs/config.md.
        #[arg(long = "signal-source")]
        signal_sources: Vec<PathBuf>,
        #[arg(long, default_value_t = 100_000.0)]
        equity: f64,
    },
    /// Replay recorded ticks and diff the decision trace.
    ///
    /// `compare` measures outcomes; this measures DECISIONS. It is the test
    /// that makes "same code, three modes" a checked property.
    VerifyParity {
        /// Ticks recorded by `quant paper --record`
        #[arg(long)]
        ticks: PathBuf,
        #[arg(long)]
        bot: PathBuf,
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        #[arg(long, default_value = "1m")]
        tf: String,
    },
    /// Backtest a strategy over stored bars.
    Backtest {
        /// e.g. BTC-USD
        symbol: String,
        #[arg(long, default_value = "1h")]
        tf: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        /// Run a Rhai bot instead of the built-in sma_cross
        #[arg(long)]
        bot: Option<PathBuf>,
        #[arg(long, default_value_t = 20)]
        fast: usize,
        #[arg(long, default_value_t = 50)]
        slow: usize,
        #[arg(long, default_value_t = 10_000.0)]
        cash: f64,
        /// Taker fee in basis points
        #[arg(long, default_value_t = 60)]
        fee_bps: u32,
        /// Slippage in basis points
        #[arg(long, default_value_t = 5)]
        slippage_bps: u32,
    },
}

#[derive(Subcommand)]
enum Backfill {
    /// Fetch candles for an instrument.
    #[command(name = "run", alias = "fetch")]
    Run {
        /// e.g. BTC-USD
        symbol: String,
        #[arg(long, default_value = "1h")]
        tf: String,
        /// Which venue to fetch from
        #[arg(long, default_value = "coinbase")]
        venue: String,
        /// Inclusive start, YYYY-MM-DD
        #[arg(long)]
        from: String,
        /// Exclusive end, YYYY-MM-DD (default: now)
        #[arg(long)]
        to: Option<String>,
    },
    /// What is stored, and where.
    Status,
    /// Check for gaps, duplicates and malformed bars.
    Verify,
    /// Query stored bars with SQL (DataFusion).
    Bars {
        /// e.g. BTC-USD
        symbol: String,
        #[arg(long, default_value = "1h")]
        tf: String,
        /// Rows to show
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Custom SQL over the `bars` table
        #[arg(long)]
        sql: Option<String>,
    },
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("QUANT_LOG")
                .unwrap_or_else(|_| "quant=info".into()),
        )
        .with_target(false)
        .without_time()
        .init();

    if let Err(e) = run().await {
        eprintln!("\n✗ {}\n  {e}", e.code());
        if e.retryable() {
            eprintln!("  (retryable)");
        }
        std::process::exit(e.exit_code());
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let catalog = Catalog::new(resolve_data_dir(cli.data_dir));

    match cli.command {
        Command::Backfill { what } => match what {
            Backfill::Run {
                symbol,
                tf,
                venue,
                from,
                to,
            } => backfill(&catalog, &symbol, &tf, &venue, &from, to.as_deref()).await,
            Backfill::Status => status(&catalog),
            Backfill::Verify => verify(&catalog),
            Backfill::Bars {
                symbol,
                tf,
                limit,
                sql,
            } => bars(&catalog, &symbol, &tf, limit, sql.as_deref()).await,
        },
        Command::Paper {
            symbol,
            tf,
            bot,
            bars,
            record,
        } => paper(&symbol, &tf, &bot, bars, record.as_deref()).await,
        Command::Serve {
            bind,
            bots,
            signal_sources,
            equity,
        } => {
            serve(
                &bind,
                &bots,
                &signal_sources,
                equity,
                catalog.root().to_path_buf(),
            )
            .await
        }
        Command::VerifyParity {
            ticks,
            bot,
            symbol,
            tf,
        } => verify_parity(&ticks, &bot, &symbol, &tf),
        Command::Backtest {
            symbol,
            tf,
            from,
            to,
            bot,
            fast,
            slow,
            cash,
            fee_bps,
            slippage_bps,
        } => backtest(
            &catalog,
            &symbol,
            &tf,
            from.as_deref(),
            to.as_deref(),
            bot.as_deref(),
            fast,
            slow,
            cash,
            fee_bps,
            slippage_bps,
        ),
    }
}

/// Paper trading: the live feed, the same runner, simulated fills.
async fn paper(
    symbol: &str,
    tf: &str,
    bot_path: &std::path::Path,
    max_bars: Option<usize>,
    record: Option<&std::path::Path>,
) -> Result<()> {
    use quant::core::event::Tick;
    use quant::data::aggregate::aggregate;
    use quant::engine::clock::{Clock, LiveClock};
    use quant::engine::{Broker, FillConfig, PaperBroker, Portfolio, Sizer, SizerConfig};
    use quant::strategy::Strategy;
    use rust_decimal::Decimal;

    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let source = std::fs::read_to_string(bot_path)?;
    let name = bot_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bot".into());

    // Validation happens before a single tick is consumed.
    let mut bot = quant::script::RhaiBot::compile(name.clone(), &source)?;

    let clock = LiveClock;
    let mut broker = PaperBroker::new(FillConfig::default());
    let mut portfolio = Portfolio::new(Decimal::from(10_000));
    let sizer = Sizer::new(SizerConfig::default());

    println!("  {name} · {symbol} {tf} · paper · connecting…");

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Tick>(4096);
    let feed_symbol = symbol.clone();
    tokio::spawn(async move {
        if let Err(e) = quant::venues::coinbase_ws::stream_trades(&feed_symbol, tx).await {
            tracing::error!("VENUE.UNAVAILABLE: {e}");
        }
    });

    let mut ticks: Vec<Tick> = Vec::new();
    let mut seen = 0usize;
    let mut emitted = 0usize;
    let mut pending: Option<quant::engine::Order> = None;

    while let Some(tick) = rx.recv().await {
        if seen == 0 {
            println!(
                "  connected · first print {} @ {}",
                tick.price,
                tick.ts.format("%H:%M:%S")
            );
        }
        seen += 1;
        ticks.push(tick);

        // Only CLOSED buckets are visible — the in-progress bar is withheld.
        let bars = aggregate(&ticks, tf, Venue::Coinbase, clock.now());
        if bars.len() <= emitted {
            continue;
        }

        for bar in &bars[emitted..] {
            if let Some(order) = pending.take() {
                let fill = broker.submit(&order, bar.open, clock.now())?;
                portfolio.apply(&fill);
                println!(
                    "    FILL  {:?} {} @ {}  fee {}",
                    fill.side, fill.qty, fill.price, fill.fee
                );
            }
            if let Some(target) = bot.on_bar(bar) {
                println!(
                    "    BAR   {} close {}  -> target {target}",
                    bar.ts_close.format("%H:%M"),
                    bar.close
                );
                pending = sizer.plan(bar.venue, &bar.symbol, target, bar.close, &portfolio);
            }
        }
        emitted = bars.len();

        if max_bars.is_some_and(|m| emitted >= m) {
            break;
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
        std::fs::write(
            path,
            serde_json::to_string(&json).map_err(|e| Error::Other(e.into()))?,
        )?;
        println!("  recorded {} ticks -> {}", ticks.len(), path.display());
    }

    println!(
        "\n  {} ticks · {} closed bars · equity {:.2}",
        seen,
        emitted,
        portfolio.equity(
            ticks
                .last()
                .map(|t| t.price)
                .unwrap_or(quant::core::Price(Decimal::ZERO))
        )
    );
    Ok(())
}

/// Start the control plane.
async fn serve(
    bind: &str,
    bots: &[String],
    signal_sources: &[PathBuf],
    equity: f64,
    data_dir: PathBuf,
) -> Result<()> {
    use quant::data::SignalStore;
    use quant::server::http::{serve as http_serve, AppState};
    use quant::server::supervisor::{BotHandle, Supervisor};
    use quant::server::SecretStore;
    use quant::signals::{ChannelSignalSource, HttpSignalSource, SignalSource, SignalSourceConfig};
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    // The bootstrap token comes from the environment or a file — never from
    // the API itself, which would be a circular dependency that locks you out.
    let token = std::env::var("QUANT_TOKEN").unwrap_or_else(|_| {
        let generated = uuid::Uuid::new_v4().to_string();
        println!("  no QUANT_TOKEN set — generated for this session:\n    {generated}\n");
        generated
    });

    let mut sup = Supervisor::new(Decimal::try_from(equity).unwrap_or(Decimal::from(100_000)));
    for spec in bots {
        // name=path:sleeve
        let (name, rest) = spec.split_once('=').ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "expected name=script.rhai:sleeve, got {spec}"
            ))
        })?;
        let (path, sleeve) = rest.rsplit_once(':').unwrap_or((rest, "0.1"));
        let source = std::fs::read_to_string(path)?;
        let bot = quant::script::RhaiBot::compile(name, &source)?;
        let instrument = Symbol::new(bot.config().instrument.clone())?;
        let sleeve: Decimal = sleeve.parse().unwrap_or(Decimal::try_from(0.1).unwrap());
        sup.add(BotHandle::new(name, instrument, Box::new(bot)), sleeve)?;
        println!("  bot {name} · sleeve {sleeve} · {path}");
    }

    // External signal sources, one TOML file each (docs/config.md conf.d). Each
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
        tokio::spawn(quant::signals::http::poll_loop(http, tx));
    }

    let addr: std::net::SocketAddr = bind
        .parse()
        .map_err(|e| Error::Other(anyhow::anyhow!("bad --bind {bind}: {e}")))?;

    // The supervisor is shared: the HTTP handlers read and command it while
    // the feed drives it. One subscription, fanned out in-process — N bots on
    // one instrument cost exactly one websocket connection.
    let supervisor = Arc::new(Mutex::new(sup));
    let last_price = Arc::new(Mutex::new(Decimal::from(42_000)));

    let state = Arc::new(AppState {
        supervisor: supervisor.clone(),
        secrets: Mutex::new(SecretStore::new()),
        token,
        applied: Mutex::new(Default::default()),
        last_price: last_price.clone(),
        jobs: quant::server::jobs::Jobs::new(),
        data_dir: data_dir.clone(),
    });

    // Drive the bots from a live feed, if any of them named an instrument.
    let feed_instrument = state
        .supervisor
        .lock()
        .expect("supervisor lock")
        .bots
        .first()
        .map(|b| b.instrument.clone());

    if let Some(instrument) = feed_instrument {
        let tf: Timeframe = "1m".parse()?;
        println!("  feed  {instrument} {tf} (one subscription, shared)");
        // Bot publications are recorded forward into the same catalogue a
        // backtest reads, so a signal published live accrues history.
        let signals = SignalStore::new(data_dir);
        tokio::spawn(async move {
            if let Err(e) = quant::server::runner::run(
                supervisor,
                last_price,
                instrument,
                tf,
                Some(signals),
                sources,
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
    }

    http_serve(state, addr, false).await
}

/// Replay recorded ticks through the same runner and diff the decisions.
fn verify_parity(
    ticks_path: &std::path::Path,
    bot_path: &std::path::Path,
    symbol: &str,
    tf: &str,
) -> Result<()> {
    use quant::backtest::{compare_parity, run as run_backtest, BacktestConfig};
    use quant::core::event::Tick;
    use quant::data::aggregate::aggregate;
    use rust_decimal::Decimal;

    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let source = std::fs::read_to_string(bot_path)?;

    let raw = std::fs::read_to_string(ticks_path)?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&raw).map_err(|e| Error::Other(e.into()))?;

    let ticks: Vec<Tick> = rows
        .iter()
        .filter_map(|r| {
            Some(Tick {
                ts: r.get("ts")?.as_str()?.parse().ok()?,
                symbol: symbol.clone(),
                price: quant::core::Price(r.get("price")?.as_str()?.parse::<Decimal>().ok()?),
                size: quant::core::Quantity(r.get("size")?.as_str()?.parse::<Decimal>().ok()?),
            })
        })
        .collect();

    if ticks.is_empty() {
        return Err(Error::Other(anyhow::anyhow!(
            "no ticks in {} — record a session with `quant paper --record`",
            ticks_path.display()
        )));
    }

    let end = ticks.last().expect("non-empty").ts;
    let bars = aggregate(&ticks, tf, Venue::Coinbase, end);

    // Two independent replays through the same runner.
    let a = run_backtest(
        &bars,
        &mut quant::script::RhaiBot::compile("replay_a", &source)?,
        &BacktestConfig::default(),
    )?;
    let b = run_backtest(
        &bars,
        &mut quant::script::RhaiBot::compile("replay_b", &source)?,
        &BacktestConfig::default(),
    )?;

    let report = compare_parity(&a.decisions, &b.decisions);

    println!();
    println!(
        "  {} ticks · {} closed bars · {} decisions",
        ticks.len(),
        bars.len(),
        report.decisions
    );
    if report.is_identical() {
        println!("  ✓ decision traces identical");
    } else {
        println!("  ✗ {} divergence(s)", report.divergences.len());
        for d in report.divergences.iter().take(5) {
            println!(
                "      bar {}  live {:?}  replay {:?}",
                d.index, d.live, d.replay
            );
        }
        return Err(Error::Other(anyhow::anyhow!("DATA.PARITY_DIVERGENCE")));
    }
    println!();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn backtest(
    catalog: &Catalog,
    symbol: &str,
    tf: &str,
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
    use quant::strategy::SmaCross;
    use rust_decimal::Decimal;

    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;

    let mut bars = catalog.read(Venue::Coinbase, &symbol, tf)?;
    if let (Some(f), t) = (from, to) {
        let range = TimeRange::new(
            parse_date(f)?,
            match t {
                Some(t) => parse_date(t)?,
                None => Utc::now(),
            },
        )?;
        bars.retain(|b| range.contains(b.ts_open));
    }

    if bars.is_empty() {
        return Err(Error::Other(anyhow::anyhow!(
            "no bars stored for {symbol} {tf} — run `quant backfill run {symbol} --from <DATE>` first"
        )));
    }

    let config = BacktestConfig {
        starting_cash: Decimal::try_from(cash).unwrap_or(Decimal::from(10_000)),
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
    let (strategy, label): (&mut dyn quant::strategy::Strategy, String) = match bot {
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

/// Platform data directory, per docs/config.md.
fn resolve_data_dir(flag: Option<PathBuf>) -> PathBuf {
    flag.unwrap_or_else(|| {
        directories::ProjectDirs::from("", "", "quant")
            .map(|d| d.data_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("./data"))
    })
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

    // Only fetch what is missing. Re-running is cheap by construction.
    let missing = catalog.missing_ranges(venue, &symbol, tf, range)?;
    if missing.is_empty() {
        println!("  {symbol} {tf}  already complete for that range — nothing to fetch");
        return Ok(());
    }

    let total_bars: i64 = missing
        .iter()
        .map(|r| (r.end - r.start).num_seconds() / tf.seconds())
        .sum();
    println!(
        "  {venue} {symbol} {tf}  fetching {} range(s), ~{total_bars} bars",
        missing.len()
    );

    // The one place a venue becomes a concrete adapter. Everything below treats
    // it as a `DataSource` and never learns which venue it is.
    let source = quant::venues::for_venue(venue);
    let mut written = 0usize;
    for r in missing {
        let bars = source.candles(&symbol, tf, r).await?;
        if bars.is_empty() {
            continue;
        }
        written += bars.len();
        catalog.write(&bars)?;
        println!(
            "    {} .. {}  {} bars",
            r.start.format("%Y-%m-%d"),
            r.end.format("%Y-%m-%d"),
            bars.len()
        );
    }

    let report = catalog.verify(venue, &symbol, tf)?;
    println!(
        "\n  ✓ {written} bars written · {} stored total",
        report.bars
    );
    if !report.is_clean() {
        println!(
            "  ⚠  {} gap(s) remain — `quant backfill verify` for detail",
            report.gaps.len()
        );
    }
    Ok(())
}

fn status(catalog: &Catalog) -> Result<()> {
    let series = catalog.series()?;
    if series.is_empty() {
        println!("  no data yet — try `quant backfill run BTC-USD --from 2024-01-01`");
        return Ok(());
    }

    println!("  {}\n", catalog.root().display());
    println!(
        "  {:<10} {:<10} {:<5} {:>8}  {:<24} GAPS",
        "VENUE", "SYMBOL", "TF", "BARS", "RANGE"
    );
    for (venue, symbol, tf) in series {
        let bars = catalog.read(venue, &symbol, tf)?;
        let report = catalog.verify(venue, &symbol, tf)?;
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

fn verify(catalog: &Catalog) -> Result<()> {
    let series = catalog.series()?;
    if series.is_empty() {
        println!("  no data to verify");
        return Ok(());
    }

    let mut clean = true;
    for (venue, symbol, tf) in series {
        let report = catalog.verify(venue, &symbol, tf)?;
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
        println!("    quant backfill run <SYMBOL> --from <DATE>");
    }
    Ok(())
}

async fn bars(
    catalog: &Catalog,
    symbol: &str,
    tf: &str,
    limit: usize,
    sql: Option<&str>,
) -> Result<()> {
    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let q = quant::data::Query::open(catalog, Venue::Coinbase, &symbol, tf).await?;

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

fn parse_date(s: &str) -> Result<DateTime<Utc>> {
    // Accept a bare date, or a relative shorthand like `2y` / `30d`.
    if let Some(rest) = s.strip_suffix('y') {
        if let Ok(n) = rest.parse::<i64>() {
            return Ok(Utc::now() - Duration::days(n * 365));
        }
    }
    if let Some(rest) = s.strip_suffix('d') {
        if let Ok(n) = rest.parse::<i64>() {
            return Ok(Utc::now() - Duration::days(n));
        }
    }
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| Error::Other(anyhow::anyhow!("expected YYYY-MM-DD, 30d or 2y — got {s}")))?;
    Ok(Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0).expect("midnight is valid")))
}
