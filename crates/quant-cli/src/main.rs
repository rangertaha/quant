//! # quant — the command-line tool
//!
//! Wires the crates together behind subcommands: `backtest`, `strategies`,
//! `indicators`, `config`, `ingest`, `forward`, `agent`, `serve`, and `live`
//! (which is heavily gated and defaults to a safe dry-run).
//!
//! TEACHES (Rust): a `clap` derive CLI, `#[tokio::main]` for async `main`, and
//! wiring library crates behind a thin binary.

use anyhow::Result;
use chrono::{Duration, Utc};
use clap::{Parser, Subcommand};
use futures::StreamExt;
use quant_bus::MessageTransport;
use quant_core::{
    Broker, Candle, Ctx, DataStore, MarketData, MarketEvent, MarketStream, OrderRequest, OrderSize,
    OrderType, Portfolio, Side, Symbol, TimeRange, Timeframe, Venue,
};
use quant_engine::PaperBroker;
use quant_strategy::StrategyRegistry;
use quant_ta::IndicatorRegistry;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use std::path::PathBuf;

/// AI-driven quantitative trading system.
#[derive(Parser)]
#[command(name = "quant", version, about)]
struct Cli {
    /// Explicit config file (overrides /etc/quant and the user config dir).
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Increase log verbosity (-v debug, -vv trace).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the resolved (layered) configuration.
    Config,
    /// List available strategies.
    Strategies,
    /// List available technical-analysis indicators.
    Indicators,
    /// Backtest a strategy over generated sample data (real, offline).
    Backtest {
        #[arg(long, default_value = "sma-cross")]
        strategy: String,
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        /// Fraction of equity to deploy per position (1.0 = full).
        #[arg(long, default_value_t = 1.0)]
        fraction: f64,
        /// Allow short positions on a Sell signal.
        #[arg(long)]
        short: bool,
    },
    /// Backfill historical data into the store.
    Ingest {
        #[arg(long, default_value = "coinbase")]
        venue: String,
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        /// Fetch through the Coinbase MCP server (spawns mcp-coinbase) instead of
        /// the direct REST client.
        #[arg(long)]
        via_mcp: bool,
    },
    /// Forward (paper) test a strategy on the live Coinbase websocket.
    Forward {
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        #[arg(long, default_value = "sma-cross")]
        strategy: String,
        /// Candle bucket size in seconds (live ticks are aggregated into candles).
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Number of candles to process before stopping (0 = run until Ctrl-C).
        #[arg(long, default_value_t = 5)]
        iterations: u64,
    },
    /// Live trading — heavily gated; defaults to DRY-RUN (logs orders, never sends).
    Live {
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        #[arg(long, default_value = "sma-cross")]
        strategy: String,
        #[arg(long, default_value_t = 2)]
        interval: u64,
        #[arg(long, default_value_t = 5)]
        iterations: u64,
    },
    /// Have the agent reason about a symbol and propose a (risk-checked) trade.
    Agent {
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        /// Optional free-form question for the model to also answer.
        #[arg(long)]
        prompt: Option<String>,
    },
    /// Start the HTTP API (for a future web/desktop app).
    Serve {
        /// Override the configured bind host.
        #[arg(long)]
        host: Option<String>,
        /// Override the configured bind port.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Run the agent as a request-reply service over NATS (the mq9 substrate).
    AgentServe,
    /// Watch live run events over NATS (a monitoring-UI consumer).
    Events,
    /// Ask the running agent service for a proposal over NATS.
    Ask {
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
    },
    /// Stream live ticks over a websocket, computing an indicator per tick.
    Stream {
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        /// Stop after this many ticks (0 = run until Ctrl-C).
        #[arg(long, default_value_t = 10)]
        count: u64,
    },
    /// Run the live streaming operator graph (websocket → strategy → paper sink).
    Graph {
        #[arg(long, default_value = "BTC-USD")]
        symbol: String,
        #[arg(long, default_value = "sma-cross")]
        strategy: String,
        /// Candle bucket size in seconds.
        #[arg(long, default_value_t = 3)]
        interval: u64,
        /// Stop the graph after this many ticks (0 = run until Ctrl-C).
        #[arg(long, default_value_t = 40)]
        ticks: u64,
        /// Run a topology composed in a JSON file (built via the OperatorRegistry)
        /// instead of the default source→strategy→sink graph.
        #[arg(long)]
        topology: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    init_tracing(cli.verbose);

    let config = quant_config::Config::load(cli.config.as_deref())?;

    match cli.command {
        Command::Config => {
            println!("{}", toml_or_debug(&config));
        }
        Command::Strategies => {
            let reg = StrategyRegistry::with_builtins();
            println!("Available strategies:");
            for name in sorted(reg.available()) {
                println!("  - {name}");
            }
        }
        Command::Indicators => {
            let reg = IndicatorRegistry::with_builtins();
            println!("Available indicators:");
            for name in sorted(reg.available()) {
                println!("  - {name}");
            }
        }
        Command::Backtest {
            strategy,
            symbol,
            fraction,
            short,
        } => {
            run_backtest(&strategy, &symbol, fraction, short)?;
        }
        Command::Ingest {
            venue,
            symbol,
            via_mcp,
        } => {
            run_ingest(&config, &venue, &symbol, via_mcp).await?;
        }
        Command::Forward {
            symbol,
            strategy,
            interval,
            iterations,
        } => {
            run_forward(&symbol, &strategy, interval, iterations).await?;
        }
        Command::Live {
            symbol,
            strategy,
            interval,
            iterations,
        } => {
            run_live(&config, &symbol, &strategy, interval, iterations).await?;
        }
        Command::Agent { symbol, prompt } => {
            run_agent(&config, &symbol, prompt.as_deref()).await?;
        }
        Command::Serve { host, port } => {
            let host = host.unwrap_or_else(|| config.api.host.clone());
            let port = port.unwrap_or(config.api.port);
            // Open the embedded store and hand it to the API so submitted graphs
            // (backfill/backtest) run against real data.
            let store = std::sync::Arc::new(quant_store::Store::open(&config.surreal.path).await?);
            println!("serving quant API on http://{host}:{port}/api (Ctrl-C to stop)");
            let state = quant_api::build_state(store);
            // Best-effort: also bridge run events onto NATS for monitoring UIs.
            bridge_events_to_nats(&config, &state).await;
            quant_api::serve_with_state(&host, port, state).await?;
        }
        Command::AgentServe => {
            run_agent_serve(config).await?;
        }
        Command::Events => {
            run_events(&config).await?;
        }
        Command::Ask { symbol } => {
            run_ask(&config, &symbol).await?;
        }
        Command::Stream { symbol, count } => {
            run_stream(&symbol, count).await?;
        }
        Command::Graph {
            symbol,
            strategy,
            interval,
            ticks,
            topology,
        } => {
            run_graph(&symbol, &strategy, interval, ticks, topology).await?;
        }
    }

    Ok(())
}

/// Build and run the live streaming operator graph end to end. With `--topology`
/// the graph is composed from a JSON spec via the `OperatorRegistry`; otherwise
/// the default warmed source→strategy→sink graph is used.
async fn run_graph(
    symbol: &str,
    strategy: &str,
    interval: u64,
    ticks: u64,
    topology_path: Option<PathBuf>,
) -> Result<()> {
    let (topology, operators) = if let Some(path) = topology_path {
        let json = std::fs::read_to_string(&path)?;
        let topology: quant_stream::Topology = serde_json::from_str(&json)?;
        let operators = quant_operators::OperatorRegistry::with_builtins().build_all(&topology)?;
        println!(
            "running composed topology from {} ({} operators)",
            path.display(),
            operators.len()
        );
        (topology, operators)
    } else {
        println!(
            "running live trading graph on {symbol}: source → {strategy} → paper sink ({ticks} ticks, {interval}s candles)"
        );
        quant_operators::build_trading_graph(symbol, strategy, interval as i64, ticks).await?
    };

    let ctx = quant_stream::OperatorContext {
        store: std::sync::Arc::new(quant_core::MemStore::new()),
    };
    quant_stream::StreamRuntime::run(&topology, operators, ctx).await?;
    println!("graph finished.");
    Ok(())
}

/// Consume a **live websocket** tick stream, computing an incremental indicator
/// per tick — showing the streaming path (push data + O(1) TA) end to end.
async fn run_stream(symbol: &str, count: u64) -> Result<()> {
    let sym = Symbol::new(symbol);
    let mut stream = quant_data::CoinbaseStream::new().subscribe(&sym).await?;
    let mut rsi = IndicatorRegistry::with_builtins()
        .build("rsi", &serde_json::json!({ "period": 14 }))
        .expect("rsi indicator available");

    println!("streaming {symbol} live (websocket), up to {count} ticks:");
    let mut n = 0u64;
    while let Some(event) = stream.next().await {
        if let MarketEvent::Tick(tick) = event {
            let price = tick.price.to_f64().unwrap_or(0.0);
            let rsi_str = rsi
                .next(price)
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "--".into());
            println!("  [{n}] {symbol} {price:.2}  rsi(14)={rsi_str}");
            n += 1;
            if count != 0 && n >= count {
                break;
            }
        }
    }
    Ok(())
}

/// Bridge the API's event bus onto NATS so monitoring UIs can subscribe (in
/// addition to the SSE stream). Best-effort: if NATS is unreachable, the API
/// still serves and SSE still works.
async fn bridge_events_to_nats(config: &quant_config::Config, state: &quant_api::AppState) {
    match quant_bus::NatsTransport::connect(&config.nats.url).await {
        Ok(transport) => {
            let mut rx = state.bus.subscribe();
            let subject = config.nats.events_subject.clone();
            println!("bridging run events to NATS '{subject}'");
            tokio::spawn(async move {
                while let Ok(event) = rx.recv().await {
                    if let Ok(bytes) = serde_json::to_vec(&event) {
                        let _ = transport.publish(&subject, bytes).await;
                    }
                }
            });
        }
        Err(e) => tracing::warn!(error = %e, "NATS event bridge disabled (broker unreachable)"),
    }
}

/// Watch run events over NATS — a stand-in for a monitoring UI consumer.
async fn run_events(config: &quant_config::Config) -> Result<()> {
    let transport = quant_bus::NatsTransport::connect(&config.nats.url).await?;
    let mut stream = transport.subscribe(&config.nats.events_subject).await?;
    println!(
        "watching NATS '{}' for events (Ctrl-C to stop)",
        config.nats.events_subject
    );
    while let Some(payload) = stream.next().await {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&payload) {
            println!("{}", serde_json::to_string(&value).unwrap_or_default());
        }
    }
    Ok(())
}

/// Run the agent as a NATS request-reply service: each request `{ "symbol": ... }`
/// gets a structured proposal reply. This is how the CLI (or any client) talks to
/// the agent over messages — the `mq9`/NATS path.
async fn run_agent_serve(config: quant_config::Config) -> Result<()> {
    let transport = quant_bus::NatsTransport::connect(&config.nats.url).await?;
    let store = std::sync::Arc::new(quant_store::Store::open(&config.surreal.path).await?);
    let config = std::sync::Arc::new(config);
    println!(
        "agent service connected to {} — serving '{}' (Ctrl-C to stop)",
        config.nats.url, config.nats.subject
    );
    let subject = config.nats.subject.clone();
    transport
        .serve(&subject, move |req| {
            let store = store.clone();
            let config = config.clone();
            async move { agent_propose_bytes(&config, &store, req).await }
        })
        .await?;
    Ok(())
}

/// Handle one agent request: read the symbol, reason, return a JSON reply.
async fn agent_propose_bytes(
    config: &quant_config::Config,
    store: &quant_store::Store,
    request: Vec<u8>,
) -> Vec<u8> {
    let parsed: serde_json::Value = serde_json::from_slice(&request).unwrap_or_default();
    let symbol = parsed
        .get("symbol")
        .and_then(|v| v.as_str())
        .unwrap_or("BTC-USD");
    let sym = Symbol::new(symbol);

    // Candles from the store, or a live snapshot if empty.
    let range = TimeRange {
        start: chrono::DateTime::from_timestamp(0, 0).unwrap(),
        end: Utc::now(),
    };
    let candles = match store.candles(&sym, Timeframe::M1, range).await {
        Ok(c) if !c.is_empty() => c,
        _ => quant_data::CoinbaseClient::new()
            .fetch_candles(&sym, Timeframe::M1)
            .await
            .unwrap_or_default(),
    };

    let registry = quant_llm::Registry::with_builtins();
    let provider = registry
        .build(&config.llm.provider)
        .or_else(|| registry.build("heuristic"))
        .expect("heuristic provider always available");
    let agent = quant_agent::Agent::new(provider);
    let limits = quant_engine::RiskLimits {
        max_order_notional: config.risk.max_order_notional,
        min_confidence: config.risk.min_confidence,
        kill_switch: config.risk.kill_switch,
    };

    let reply = match agent.propose(&sym, &candles, &limits).await {
        Ok(outcome) => {
            let decision = match &outcome.decision {
                quant_engine::Decision::Route(_) => "route".to_string(),
                quant_engine::Decision::Reject(r) => format!("reject: {r}"),
            };
            serde_json::json!({
                "symbol": symbol,
                "side": format!("{:?}", outcome.proposal.side),
                "confidence": outcome.proposal.confidence,
                "target_size": outcome.proposal.target_size.to_string(),
                "rationale": outcome.proposal.rationale,
                "decision": decision,
            })
        }
        Err(e) => serde_json::json!({ "error": e.to_string() }),
    };
    serde_json::to_vec(&reply).unwrap_or_default()
}

/// Ask the running agent service for a proposal over NATS (request-reply).
async fn run_ask(config: &quant_config::Config, symbol: &str) -> Result<()> {
    let transport = quant_bus::NatsTransport::connect(&config.nats.url).await?;
    let request = serde_json::to_vec(&serde_json::json!({ "symbol": symbol }))?;
    let response = transport.request(&config.nats.subject, request).await?;
    let value: serde_json::Value = serde_json::from_slice(&response)?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

/// Backtest a registry strategy over generated, oscillating sample candles so the
/// crossover logic actually fires. (Real historical data arrives via `ingest` at M1.)
fn run_backtest(strategy_name: &str, symbol: &str, fraction: f64, short: bool) -> Result<()> {
    let registry = StrategyRegistry::with_builtins();
    let mut strategy = registry
        .build(strategy_name)
        .ok_or_else(|| anyhow::anyhow!("unknown strategy '{strategy_name}'"))?;

    let config = quant_backtest::BacktestConfig {
        position_fraction: fraction,
        allow_short: short,
        ..Default::default()
    };
    let candles = sample_candles(symbol, 200);
    let report = quant_backtest::Backtester::with_config(config).run(
        strategy.as_mut(),
        &candles,
        Decimal::from(100_000),
    )?;

    println!(
        "Backtest '{strategy_name}' on {symbol} ({} candles, fraction {fraction}, short {short}):",
        candles.len()
    );
    println!("  signals:      {}", report.signals);
    println!(
        "  trades:       {} ({} round trips)",
        report.trades, report.round_trips
    );
    println!("  win rate:     {:.1}%", report.win_rate * 100.0);
    println!("  pnl:          {:.2}", report.pnl);
    println!("  return:       {:.2}%", report.return_pct);
    println!("  sharpe:       {:.2}", report.sharpe);
    println!("  max drawdown: {:.2}%", report.max_drawdown * 100.0);
    println!("  final equity: {:.2}", report.final_equity);
    Ok(())
}

/// Backfill real candles from a venue into the embedded store, either via the
/// direct REST client or through the Coinbase **MCP server**.
async fn run_ingest(
    config: &quant_config::Config,
    venue: &str,
    symbol: &str,
    via_mcp: bool,
) -> Result<()> {
    if venue != "coinbase" {
        println!("only 'coinbase' ingest is wired (got '{venue}')");
        return Ok(());
    }
    let store = quant_store::Store::open(&config.surreal.path).await?;

    let candles = if via_mcp {
        // Spawn the sibling mcp-coinbase binary and fetch over MCP (structured I/O).
        let server = std::env::current_exe()?
            .parent()
            .ok_or_else(|| anyhow::anyhow!("cannot locate executable directory"))?
            .join("mcp-coinbase");
        println!("connecting to MCP server: {}", server.display());
        let client = quant_mcp::McpClient::connect(server, &[]).await?;
        let candles = client.get_candles(symbol, "m1").await?;
        client.shutdown().await;
        candles
    } else {
        quant_data::CoinbaseClient::new()
            .fetch_candles(&Symbol::new(symbol), Timeframe::M1)
            .await?
    };

    store.save_candles(&candles).await?;
    println!(
        "ingested {} candles for {symbol} into {} ({})",
        candles.len(),
        config.surreal.path.display(),
        if via_mcp { "via MCP" } else { "direct" }
    );
    Ok(())
}

/// Forward (paper) test: run a strategy on the **live** Coinbase feed with a
/// simulated [`PaperBroker`]. Proves backtest/live parity — the same strategy
/// code, just a live data source and a paper venue.
async fn run_forward(
    symbol: &str,
    strategy_name: &str,
    interval: u64,
    iterations: u64,
) -> Result<()> {
    let sym = Symbol::new(symbol);
    let mut strategy = StrategyRegistry::with_builtins()
        .build(strategy_name)
        .ok_or_else(|| anyhow::anyhow!("unknown strategy '{strategy_name}'"))?;
    let client = quant_data::CoinbaseClient::new();

    // Warm up the strategy's indicators on history WITHOUT trading, so it can
    // signal on the very next live candle instead of after a long warm-up.
    let history = client.fetch_candles(&sym, Timeframe::M1).await?;
    let mut ctx = Ctx {
        portfolio: Portfolio::new(Decimal::from(100_000)),
    };
    if history.len() > 1 {
        for candle in &history[..history.len() - 1] {
            let _ = strategy.on_event(&mut ctx, &MarketEvent::Candle(candle.clone()));
        }
    }

    let broker = PaperBroker::new(100_000.0, 0.001, 0.0005);
    println!(
        "forward (paper) test: {strategy_name} on {symbol} — warmed up on {} candles; live websocket, {interval}s candles, up to {iterations} bars",
        history.len()
    );

    // Consume the live tick stream: mark price on every tick, and feed the strategy
    // a fresh candle each time the aggregator completes one.
    let mut stream = quant_data::CoinbaseStream::new().subscribe(&sym).await?;
    let mut aggregator = quant_data::CandleAggregator::new(interval as i64);
    let mut bars = 0u64;
    while let Some(event) = stream.next().await {
        let MarketEvent::Tick(tick) = event else {
            continue;
        };
        let price = tick.price.to_f64().unwrap_or(0.0);
        broker.set_price(price);
        let Some(candle) = aggregator.on_tick(&tick) else {
            continue;
        };

        for sig in strategy.on_event(&mut ctx, &MarketEvent::Candle(candle)) {
            // Size: go all-in long on Buy, fully exit on Sell.
            let qty = match sig.side {
                Side::Buy => {
                    Decimal::from_f64(broker.cash() / (price * 1.0015)).unwrap_or_default()
                }
                Side::Sell => Decimal::from_f64(broker.quantity()).unwrap_or_default(),
            };
            if qty > Decimal::ZERO {
                let id = broker
                    .place(OrderRequest {
                        symbol: sym.clone(),
                        side: sig.side,
                        size: OrderSize::Base(qty),
                        order_type: OrderType::Market,
                        limit_price: None,
                    })
                    .await?;
                println!(
                    "  paper {:?} {:.6} @ {:.2}  ({})",
                    sig.side, qty, price, id.0
                );
            }
        }
        bars += 1;
        println!(
            "[bar {bars}] {symbol} close {price:.2} | position {:.6} | equity {:.2}",
            broker.quantity(),
            broker.equity()
        );
        if iterations != 0 && bars >= iterations {
            break;
        }
    }
    println!(
        "forward test done: final paper equity {:.2} (started 100000.00)",
        broker.equity()
    );
    Ok(())
}

/// Coinbase API credentials from the environment, or `None` if not all present.
fn coinbase_creds_from_env() -> Option<quant_data::CoinbaseCredentials> {
    Some(quant_data::CoinbaseCredentials {
        api_key: std::env::var("COINBASE_API_KEY").ok()?,
        api_secret: std::env::var("COINBASE_API_SECRET").ok()?,
        api_passphrase: std::env::var("COINBASE_API_PASSPHRASE").ok()?,
    })
}

/// Live trading — defended by **four** gates (kill switch, `live.enabled`,
/// `live.dry_run`, credentials). With the safe defaults this only ever logs the
/// orders it *would* send; it never places a real trade.
async fn run_live(
    config: &quant_config::Config,
    symbol: &str,
    strategy_name: &str,
    interval: u64,
    iterations: u64,
) -> Result<()> {
    let creds = coinbase_creds_from_env();
    // Hard cap (base units) as a last line of defence regardless of sizing logic.
    let broker = quant_data::CoinbaseBroker::new(creds.clone(), config.live.dry_run, 1.0);

    let would_send = broker.is_armed() && config.live.enabled && !config.risk.kill_switch;
    println!("=== LIVE TRADING — SAFETY GATES ===");
    println!("  risk.kill_switch : {}", config.risk.kill_switch);
    println!("  live.enabled     : {}", config.live.enabled);
    println!("  live.dry_run     : {}", config.live.dry_run);
    println!(
        "  credentials      : {}",
        if creds.is_some() { "present" } else { "absent" }
    );
    println!("  => WOULD SEND REAL ORDERS: {would_send}");

    // Refuse loudly unless explicitly enabled and the kill switch is off.
    if config.risk.kill_switch {
        println!("\nREFUSING: risk.kill_switch is true (safe default). Set it false to proceed.");
        return Ok(());
    }
    if !config.live.enabled {
        println!("\nREFUSING: [live] enabled is false. Set it true to proceed.");
        return Ok(());
    }

    // Dry-run reconciliation: verify connectivity and report posture.
    println!("\nreconcile: {}", broker.reconcile().await);
    println!("\nrunning {strategy_name} on {symbol} (orders go through the gated broker):");

    let sym = Symbol::new(symbol);
    let mut strategy = StrategyRegistry::with_builtins()
        .build(strategy_name)
        .ok_or_else(|| anyhow::anyhow!("unknown strategy '{strategy_name}'"))?;
    let client = quant_data::CoinbaseClient::new();

    // Warm up on history without trading.
    let history = client.fetch_candles(&sym, Timeframe::M1).await?;
    let mut ctx = Ctx {
        portfolio: Portfolio::new(Decimal::from(100_000)),
    };
    if history.len() > 1 {
        for candle in &history[..history.len() - 1] {
            let _ = strategy.on_event(&mut ctx, &MarketEvent::Candle(candle.clone()));
        }
    }

    // Drive from the live websocket: aggregate ticks into candles, act per candle.
    let mut stream = quant_data::CoinbaseStream::new().subscribe(&sym).await?;
    let mut aggregator = quant_data::CandleAggregator::new(interval as i64);
    let mut bars = 0u64;
    while let Some(event) = stream.next().await {
        let MarketEvent::Tick(tick) = event else {
            continue;
        };
        let price = tick.price.to_f64().unwrap_or(0.0);
        let Some(candle) = aggregator.on_tick(&tick) else {
            continue;
        };

        for sig in strategy.on_event(&mut ctx, &MarketEvent::Candle(candle)) {
            // Tiny fixed size for safety in this demo.
            let qty = Decimal::from_f64(0.001).unwrap_or_default();
            let id = broker
                .place(OrderRequest {
                    symbol: sym.clone(),
                    side: sig.side,
                    size: OrderSize::Base(qty),
                    order_type: OrderType::Market,
                    limit_price: None,
                })
                .await?;
            println!(
                "  [bar {bars}] {:?} {qty} {symbol} @ {price:.2} -> order {}",
                sig.side, id.0
            );
        }
        bars += 1;
        println!("  [bar {bars}] {symbol} close {price:.2}");
        if iterations != 0 && bars >= iterations {
            break;
        }
    }
    println!("done (dry_run = {}).", config.live.dry_run);
    Ok(())
}

/// Gather market context, have the agent propose a trade, run the deterministic
/// risk check, print the result, and persist the decision for audit.
async fn run_agent(
    config: &quant_config::Config,
    symbol: &str,
    prompt: Option<&str>,
) -> Result<()> {
    let registry = quant_llm::Registry::with_builtins();
    let provider = match registry.build(&config.llm.provider) {
        Some(p) => p,
        None => {
            println!(
                "LLM provider '{}' not found (available: {:?})",
                config.llm.provider,
                sorted(registry.available())
            );
            return Ok(());
        }
    };
    let agent = quant_agent::Agent::new(provider);
    let sym = Symbol::new(symbol);

    // Use stored candles if we have them; otherwise pull a live snapshot.
    let store = quant_store::Store::open(&config.surreal.path).await?;
    let range = TimeRange {
        start: chrono::DateTime::from_timestamp(0, 0).unwrap(),
        end: Utc::now(),
    };
    let mut candles = store.candles(&sym, Timeframe::M1, range).await?;
    if candles.is_empty() {
        println!("no stored candles for {symbol}; fetching a live snapshot...");
        candles = quant_data::CoinbaseClient::new()
            .fetch_candles(&sym, Timeframe::M1)
            .await?;
    }

    let limits = quant_engine::RiskLimits {
        max_order_notional: config.risk.max_order_notional,
        min_confidence: config.risk.min_confidence,
        kill_switch: config.risk.kill_switch,
    };

    let outcome = agent.propose(&sym, &candles, &limits).await?;
    let p = &outcome.proposal;
    let decision = match &outcome.decision {
        quant_engine::Decision::Route(_) => "ROUTE (would place order)".to_string(),
        quant_engine::Decision::Reject(reason) => format!("REJECT ({reason})"),
    };

    println!("Agent ({}) on {symbol}:", agent.provider_name());
    println!("  context:   {}", outcome.context);
    println!(
        "  proposal:  {:?} size {} confidence {:.2}",
        p.side, p.target_size, p.confidence
    );
    println!("  rationale: {}", p.rationale);
    println!("  decision:  {decision}");

    // Persist the decision to the audit trail (agent_decision table).
    let id = format!("{symbol}_{}", Utc::now().timestamp_millis());
    let record = serde_json::json!({
        "symbol": symbol,
        "side": format!("{:?}", p.side),
        "confidence": p.confidence,
        "target_size": p.target_size.to_string(),
        "rationale": p.rationale,
        "decision": decision,
        "context": outcome.context,
    });
    store.put("agent_decision", &id, &record).await?;

    if let Some(question) = prompt {
        println!("\nAnswer: {}", agent.answer(question).await?);
    }
    Ok(())
}

/// Generate `n` sample candles whose close oscillates, so SMA crossovers occur.
fn sample_candles(symbol: &str, n: usize) -> Vec<Candle> {
    let start = Utc::now() - Duration::minutes(n as i64);
    (0..n)
        .map(|i| {
            let price = 100.0 + 20.0 * (i as f64 / 8.0).sin();
            let close = Decimal::from_f64(price).unwrap_or(Decimal::from(100));
            Candle {
                venue: Venue::Coinbase,
                symbol: Symbol::new(symbol),
                timeframe: Timeframe::M1,
                ts: start + Duration::minutes(i as i64),
                open: close,
                high: close,
                low: close,
                close,
                volume: Decimal::from(1),
            }
        })
        .collect()
}

fn sorted(mut v: Vec<&str>) -> Vec<&str> {
    v.sort_unstable();
    v
}

fn toml_or_debug(config: &quant_config::Config) -> String {
    toml::to_string_pretty(config).unwrap_or_else(|_| format!("{config:#?}"))
}

fn init_tracing(verbose: u8) {
    let level = match verbose {
        0 => "info",
        1 => "debug",
        _ => "trace",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}
