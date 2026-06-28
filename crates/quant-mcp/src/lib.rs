//! # quant-mcp
//!
//! The **MCP client** side of the unified integration backbone. It spawns a venue
//! MCP server (e.g. `mcp-coinbase`) as a child process, speaks the protocol over
//! stdio via `rmcp`, and exposes a typed [`MarketData`] adapter so the rest of the
//! system uses MCP exactly like any other data source.
//!
//! ```text
//!   quant  ──spawn──►  mcp-coinbase  ──REST──►  Coinbase
//!         ◄─structured──  (get_candles)  ◄──────
//! ```
//!
//! Tool **input and output are structured**: input is schema-checked
//! (`{symbol, timeframe}`); output arrives as the candle array in the result's
//! `structured_content`.
//!
//! ## What this crate teaches (Rust)
//! - Spawning + talking to a subprocess service with `rmcp`.
//! - Implementing a `quant-core` trait ([`MarketData`]) over a remote tool call.

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use quant_core::{Candle, MarketData, Symbol, TimeRange, Timeframe};
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::ServiceExt;

/// A connected MCP client backed by a spawned server process.
pub struct McpClient {
    service: RunningService<RoleClient, ()>,
}

impl McpClient {
    /// Spawn `program args...` as an MCP server and complete the handshake.
    pub async fn connect(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Result<Self> {
        let mut command = tokio::process::Command::new(program);
        command.args(args);
        let transport = TokioChildProcess::new(command)?;
        // `()` is the default client handler; `serve` performs `initialize`.
        let service = ().serve(transport).await?;
        tracing::info!("connected to MCP server");
        Ok(McpClient { service })
    }

    /// Call the server's `get_candles` tool and decode the structured result.
    pub async fn get_candles(&self, symbol: &str, timeframe: &str) -> Result<Vec<Candle>> {
        let mut arguments = serde_json::Map::new();
        arguments.insert("symbol".into(), symbol.into());
        arguments.insert("timeframe".into(), timeframe.into());
        let params = CallToolRequestParams::new("get_candles").with_arguments(arguments);

        let result = self.service.peer().call_tool(params).await?;

        // Prefer structured output; fall back to the first text block.
        if let Some(value) = result.structured_content {
            return serde_json::from_value(value).map_err(Into::into);
        }
        let text = result
            .content
            .iter()
            .find_map(|c| c.as_text().map(|t| t.text.clone()))
            .ok_or_else(|| anyhow!("get_candles returned no content"))?;
        serde_json::from_str(&text).map_err(Into::into)
    }

    /// Cleanly shut down the server connection.
    pub async fn shutdown(self) {
        let _ = self.service.cancel().await;
    }
}

/// `McpClient` is a real [`MarketData`] source: it serves candles by calling the
/// venue's MCP tool, so the engine/agent can use it like any local data source.
#[async_trait]
impl MarketData for McpClient {
    async fn candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        range: TimeRange,
    ) -> quant_core::Result<Vec<Candle>> {
        let tf = timeframe_str(timeframe);
        let candles = self
            .get_candles(symbol.as_str(), &tf)
            .await
            .map_err(quant_core::Error::Other)?;
        Ok(candles
            .into_iter()
            .filter(|c| c.ts >= range.start && c.ts <= range.end)
            .collect())
    }
}

fn timeframe_str(tf: Timeframe) -> String {
    serde_json::to_value(tf)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "m1".into())
}
