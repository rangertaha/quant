# How `quant` Works — Explained Simply

This document explains the whole project as if you've never seen it before. No
prior knowledge needed. If you can read a recipe, you can read this.

## The big idea (in one breath)

`quant` is a program that can **study markets, test trading ideas, and (later)
trade for you**. A smart assistant (an AI) **makes a plan**, and then **two
"engines" carry out the plan exactly** — the AI never pulls the trigger itself.

Think of a **restaurant**:
- The **AI is the head chef** who writes the recipe (the plan).
- The **engines are the line cooks** who follow the recipe precisely.
- The **MCP servers are the suppliers** who bring ingredients (market data) and
  take orders to the market.
- The **database is the pantry + notebook** where everything is stored.

The chef never touches the stove. The cooks never improvise. That separation is
the whole safety story: the creative part (AI) is kept away from the dangerous
part (spending money).

![architecture](architecture.svg)

## The two engines (this is the heart of it)

There are **two ways** to run a plan, because there are two kinds of work:

1. **Batch engine — `quant-dag`.** For jobs that **start, do some steps, and
   finish**. Like baking a cake: mix, bake, cool, done. Examples: download last
   year's prices, run a backtest, make a report.
   - A plan is a **graph**: boxes (tasks) connected by arrows (this must happen
     before that). The engine figures out the right order automatically and can
     run **many graphs at the same time**.
   - It works like **Terraform** (a popular tool): it makes a **plan** you can
     preview first, then **applies** it.

2. **Streaming engine — `quant-stream`.** For work that **never stops**, like
   watching a live price feed and reacting. Like a water slide: water keeps
   flowing through; the pieces stay in place and the water (data) moves.
   - You can even **change the pipes while the water is running** (update the
     live setup without shutting everything off).

The same trading idea can run in **both** — replaying old data (batch) or live
(streaming) — which is how we trust that what we tested is what we run.

## Every part of the code, one box at a time

Each folder under `crates/` is one building block. Here's what each does, in
plain words:

| Folder | What it is | Kid-friendly version |
|---|---|---|
| **quant-core** | Shared words and rules everyone agrees on (what a "price", "order", "candle" is). | The **dictionary** everyone uses so they don't talk past each other. |
| **quant-config** | Reads your settings from files. | The **settings menu**. Looks in `/etc/quant/`, then your home folder, then a file you pick with `-c`. |
| **quant-store** | Saves and loads data using an in-program database (SurrealDB). Really stores candles now. | The **notebook + pantry** that remembers everything. |
| **quant-data** | Fetches real market data from a venue (Coinbase) and hands back clean candles. | The **delivery driver** who brings ingredients and unpacks them. |
| **quant-handlers** | The real "do the work" steps for graphs: `backfill` (get data) and `backtest` (test a strategy on it). | The **actual cooking steps** on the recipe card. |
| **quant-mcp** | Talks to the "suppliers" (the MCP servers). | The **phone** the kitchen uses to call suppliers. |
| **mcp-coinbase / mcp-kalshi / mcp-polymarket / mcp-massive** | Separate little programs, one per market, that fetch data and place orders. | The **suppliers** themselves. Massive only brings news; it can't take orders. |
| **quant-dag** | The batch engine (plan → do steps → finish). | The **cook who follows a checklist** and crosses off each step. |
| **quant-stream** | The streaming engine (runs forever on live data). | The **cook who works the live line** during a dinner rush. |
| **quant-orchestrator** | Decides which engine runs a plan, runs many at once, and can run them on a **schedule** (cron). | The **kitchen manager** handing recipes to the right cook. |
| **quant-strategy** | Trading ideas, like "buy when the short average crosses above the long one." | The **playbook** of moves. |
| **quant-ta** | 100+ math tools for charts (RSI, moving averages…) from the `yata` library. | The **measuring cups and thermometers**. |
| **quant-script** | Lets you write your own logic in **Lua** without rebuilding the program. | A **blank recipe card** you can fill in yourself. |
| **quant-engine** | Checks every trade against safety limits before it's allowed. | The **safety inspector** with a big red STOP button (the "kill switch"). |
| **quant-llm** | Connects to the AI brain. Default is an **offline Llama** model (runs on your computer, no internet). | The **chef's brain**; swappable for a different brain. |
| **quant-agent** | Takes your question (or a live event) and asks the AI to make a plan or suggest a trade. **It only suggests.** | The **chef** who writes recipes but never cooks. |
| **quant-api** | A small web server (under `/api`) so a future website or app can use `quant`, including a **live `/api/events` feed** to watch graphs run in real time. | A **service window** other apps order through — with a **TV screen** showing what's cooking right now. |
| **quant-cli** | The `quant` command you type in the terminal. | The **front counter** where you place your order. |

## Why some things are the way they are

- **The AI never trades by itself.** It writes plans; the engines (plain, boring,
  predictable code) carry them out and check safety. Boring is good when money is
  involved.
- **The database lives inside the program** (no separate server to install). The
  "suppliers" are separate programs, so they can't touch the database directly —
  they hand data back and the program saves it. This keeps the notebook from
  getting scribbled on by two people at once.
- **Safety is on by default.** Live trading starts **OFF** (`kill_switch = true`).
  You have to deliberately turn it on.
- **You can extend almost everything** by "registering" a new piece — new
  strategy, new indicator, new market, new AI brain — without changing the core.

## Try it yourself

```bash
cargo build                 # build everything
cargo test                  # run all the checks

./target/debug/quant strategies      # list trading ideas
./target/debug/quant indicators      # list chart math tools (incl. yata's)
./target/debug/quant backtest        # test a strategy on sample data
./target/debug/quant config          # show your current settings
./target/debug/quant serve           # start the web API (http://127.0.0.1:8088)
```

Commands that aren't finished yet tell you which milestone they arrive in
(for example, real data download is "M1", live trading is "M5").

## Where to go deeper

- The full plan and milestones: the project plan file referenced from the README.
- Each crate's source starts with a comment explaining **what it teaches** (this
  project is also a way to learn Rust), so open any `src/lib.rs` and read the top.
