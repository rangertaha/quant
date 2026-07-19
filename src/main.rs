//! The `quant` binary.
//!
//! M0 surface only: `backfill`, `backfill status`, `backfill verify`.
//! See docs/cli.md for where the rest is going.

use std::path::PathBuf;

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use clap::{Parser, Subcommand};

use quant::core::{Error, Result, Symbol, TimeRange, Timeframe, Venue};
use quant::data::Catalog;
use quant::venues::Coinbase;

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
                from,
                to,
            } => backfill(&catalog, &symbol, &tf, &from, to.as_deref()).await,
            Backfill::Status => status(&catalog),
            Backfill::Verify => verify(&catalog),
            Backfill::Bars {
                symbol,
                tf,
                limit,
                sql,
            } => bars(&catalog, &symbol, &tf, limit, sql.as_deref()).await,
        },
    }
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
    from: &str,
    to: Option<&str>,
) -> Result<()> {
    let symbol = Symbol::new(symbol)?;
    let tf: Timeframe = tf.parse()?;
    let range = TimeRange::new(
        parse_date(from)?,
        match to {
            Some(t) => parse_date(t)?,
            None => Utc::now(),
        },
    )?;

    // Only fetch what is missing. Re-running is cheap by construction.
    let missing = catalog.missing_ranges(Venue::Coinbase, &symbol, tf, range)?;
    if missing.is_empty() {
        println!("  {symbol} {tf}  already complete for that range — nothing to fetch");
        return Ok(());
    }

    let total_bars: i64 = missing
        .iter()
        .map(|r| (r.end - r.start).num_seconds() / tf.seconds())
        .sum();
    println!(
        "  {symbol} {tf}  fetching {} range(s), ~{total_bars} bars",
        missing.len()
    );

    let venue = Coinbase::new();
    let mut written = 0usize;
    for r in missing {
        let bars = venue.candles(&symbol, tf, r).await?;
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

    let report = catalog.verify(Venue::Coinbase, &symbol, tf)?;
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
