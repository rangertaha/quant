//! `quantui-mock` — a fake `quant serve`, for developing the console against.
//!
//! The console is a client: without a server it is a splash screen and a danger
//! banner. That made every change to a widget a three-step chore — build the
//! engine, start it, give it data — for a crate that deliberately does not
//! depend on the engine at all. This is the other half of that boundary: a
//! standalone process that speaks the console's side of the HTTP contract and
//! nothing else, so `tui/` can be built, run and iterated on by itself.
//!
//! ```text
//! quantui-mock                        # terminal one
//! quantui --url http://127.0.0.1:8099 # terminal two
//! ```
//!
//! It is a **development** tool. It serves invented data, it binds loopback, it
//! has no auth unless asked for one, and it must never be pointed at by anything
//! that could act on what it says. The `--live` flag makes a broker report
//! real-money mode precisely so the console's red LIVE chrome can be seen; no
//! order goes anywhere, because there is nowhere for one to go.
//!
//! For fault injection beyond `--latency-ms` and `--error-rate` — half-open
//! sockets, truncated frames, reconnect storms — the standalone simulator in the
//! backlog is the right home; this stays small enough to read in one sitting.

mod http;
mod journal;
mod routes;
mod world;

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;

use journal::{Journal, Level};
use routes::{Faults, Server};
use world::World;

#[derive(Parser, Debug)]
#[command(
    name = "quantui-mock",
    version,
    about = "A fake `quant serve` for console development",
    long_about = "Serves invented, seeded, moving data on the routes the operator \
                  console reads, and logs both the requests it answers and the engine \
                  activity it is pretending to have. Development only: the data is not \
                  real and nothing here can place an order.",
    after_help = "EXAMPLE:\n  quantui-mock\n  quantui --url http://127.0.0.1:8099\n\n\
                  Trip the kill switch while both are running:\n  \
                  curl -XPOST http://127.0.0.1:8099/mock/kill-switch -d '{\"tripped\":true}'"
)]
struct Cli {
    /// Address to listen on
    #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:8099")]
    addr: String,

    /// Seed for the world — the same seed replays the same data and the same
    /// injected failures
    #[arg(long, default_value_t = 1)]
    seed: u64,

    /// How often the world advances, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 500)]
    tick_ms: u64,

    /// Hold the world still: no price moves, no orders, no new runs. For a
    /// screenshot, or for a test that wants one fixed frame
    #[arg(long)]
    frozen: bool,

    /// Require this bearer token [default: no authentication]
    #[arg(long, value_name = "TOKEN", env = "QUANTUI_MOCK_TOKEN")]
    token: Option<String>,

    /// Delay every response by this many milliseconds
    #[arg(long, value_name = "MS", default_value_t = 0)]
    latency_ms: u64,

    /// Fail this fraction of requests with a 503, to exercise the console's
    /// error paths (0.0–1.0)
    #[arg(long, value_name = "RATE", default_value_t = 0.0)]
    error_rate: f64,

    /// Gap between frames on the `/events` SSE stream, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 700)]
    stream_ms: u64,

    /// Every Nth frame of `/events` is deliberately MALFORMED — truncated JSON,
    /// an empty event name, a null payload, a frame with no data. 0 disables it.
    /// A stream that is always well-formed only tests the happy path
    #[arg(long, value_name = "N", default_value_t = 17)]
    malformed_every: u64,

    /// Report one broker as connected in real-money mode, so the console's LIVE
    /// chrome and danger banner render. Still a mock; nothing can be traded
    #[arg(long)]
    live: bool,

    /// Start with the kill switch tripped
    #[arg(long)]
    kill_switch: bool,

    /// Also append the log to this file
    #[arg(long, value_name = "PATH")]
    log_file: Option<String>,

    /// Do not log the requests served, only the engine activity
    #[arg(long)]
    no_access_log: bool,

    /// Print nothing to the terminal (the log file and GET /logs still get
    /// everything)
    #[arg(long, short = 'q')]
    quiet: bool,
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<(), String> {
    if !(0.0..=1.0).contains(&cli.error_rate) {
        return Err(format!(
            "--error-rate must be between 0.0 and 1.0, got {}",
            cli.error_rate
        ));
    }
    if cli.tick_ms == 0 {
        return Err("--tick-ms must be at least 1 (use --frozen to hold the world still)".into());
    }
    // The same guard, for the same reason: a zero sleep between frames writes
    // as fast as the socket drains, pinning a core on both ends and overflowing
    // the consumer's bounded channel — a mock reporting climbing drops while
    // "working".
    if cli.stream_ms == 0 {
        return Err("--stream-ms must be at least 1".into());
    }

    let listener =
        TcpListener::bind(&cli.addr).map_err(|e| format!("cannot listen on {}: {e}", cli.addr))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("cannot read the bound address: {e}"))?;

    let log_file = match &cli.log_file {
        Some(path) => Some(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| format!("cannot open {path}: {e}"))?,
        ),
        None => None,
    };

    banner(&cli, bound);

    let journal = Journal::new(log_file, cli.quiet);
    let world = World::new(cli.seed, cli.live, cli.kill_switch);
    let server = Arc::new(Server::new(
        world,
        journal,
        cli.token.clone(),
        Faults {
            stream_every: Duration::from_millis(cli.stream_ms),
            malformed_every: cli.malformed_every,
            latency: Duration::from_millis(cli.latency_ms),
            error_rate: cli.error_rate,
        },
        cli.seed,
        !cli.no_access_log,
    ));

    if cli.live {
        server.journal().log(
            Level::Warn,
            "mock",
            "--live: a broker reports real-money mode. This is invented data; \
             nothing here can place an order.",
        );
    }
    if cli.kill_switch {
        server.journal().log(
            Level::Error,
            "mock",
            "starting with the kill switch tripped",
        );
    }

    if !cli.frozen {
        let ticker = Arc::clone(&server);
        let period = Duration::from_millis(cli.tick_ms);
        std::thread::Builder::new()
            .name("mock-tick".into())
            .spawn(move || loop {
                std::thread::sleep(period);
                ticker.tick();
            })
            .map_err(|e| format!("cannot start the world ticker: {e}"))?;
    } else {
        server
            .journal()
            .log(Level::Info, "mock", "--frozen: the world will not advance");
    }

    // Serves until the process is interrupted; Ctrl-C is the way out, and there
    // is no state worth flushing on the way.
    http::serve(listener, move |req| server.handle(req));
    Ok(())
}

/// What a developer needs in the first three lines: where it is listening, how
/// to point the console at it, and that none of this is real.
fn banner(cli: &Cli, bound: SocketAddr) {
    if cli.quiet {
        return;
    }
    let url = format!("http://{bound}");
    println!("quantui-mock — fake data for console development, NOT a real server");
    println!("  listening   {url}");
    println!(
        "  world       seed {}{}{}{}",
        cli.seed,
        if cli.frozen { ", frozen" } else { "" },
        if cli.live { ", LIVE broker" } else { ", paper" },
        if cli.kill_switch {
            ", kill switch tripped"
        } else {
            ""
        },
    );
    println!(
        "  events      GET /events (SSE) every {}ms{}",
        cli.stream_ms,
        if cli.malformed_every > 0 {
            format!(", every {}th frame malformed", cli.malformed_every)
        } else {
            String::new()
        }
    );
    if cli.latency_ms > 0 || cli.error_rate > 0.0 {
        println!(
            "  faults      {}ms latency, {:.0}% of requests fail",
            cli.latency_ms,
            cli.error_rate * 100.0
        );
    }
    println!("  connect     quantui --url {url}");
    if !bound.ip().is_loopback() {
        println!(
            "  WARNING     bound to {} — this serves invented data to anyone who can \
             reach it{}",
            bound.ip(),
            if cli.token.is_none() {
                ", with no authentication"
            } else {
                ""
            }
        );
    }
    println!();
}
