//! MCP **server** (provider) for Massive.com — a **data/news source only**.
//!
//! Exposes typed, structured-I/O tools like `get_news` / `get_events` for the
//! agent to reason over. It has **no broker tools** — Massive is never an
//! execution venue. Separate process; the host connects over stdio.
//!
//! Status: **scaffold**. The `rmcp` server loop + Massive client land at M1/M4.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    tracing::info!("mcp-massive provider (scaffold, data-only) — rmcp tools land at M1/M4");
    Ok(())
}
