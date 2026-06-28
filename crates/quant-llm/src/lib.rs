//! # quant-llm
//!
//! A thin, **provider-agnostic** LLM abstraction. The agent depends only on the
//! [`LlmProvider`] trait, never on a concrete model, so backends are swappable:
//!
//! - [`HeuristicProvider`] — a deterministic, offline, no-model stand-in. It lets
//!   the entire agent pipeline run and be tested without downloading a model.
//!   **This is the default.**
//! - [`OllamaProvider`] — a real **local Llama** model served by [Ollama] over
//!   HTTP (offline, on your machine). Select it with `provider = "ollama"`.
//! - [`ClaudeProvider`] — Anthropic's **Claude** over the cloud Messages API.
//!   Select it with `provider = "claude"`; the API key is read from the
//!   `ANTHROPIC_API_KEY` environment variable (never from config files).
//! - [`EchoProvider`] — a trivial stub used in tests.
//!
//! A fully embedded GGUF backend (`llama-cpp-2`) is a future addition behind a
//! feature flag; the trait below is the single integration point for all of them.
//!
//! [Ollama]: https://ollama.com
//!
//! ## What this crate teaches (Rust)
//! - **Trait objects** (`Box<dyn LlmProvider>`) for runtime-pluggable behavior.
//! - A **registry of function pointers** as a dependency-free plugin system.
//! - Talking to a local HTTP service with `reqwest`.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[cfg(feature = "llama")]
mod llama;
#[cfg(feature = "llama")]
pub use llama::LlamaProvider;

/// A request to the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmRequest {
    pub system: Option<String>,
    pub prompt: String,
    /// Structured facts for the model to reason over (market summary, positions).
    /// Real providers fold this into the prompt; the heuristic reads it directly.
    #[serde(default)]
    pub context: Option<serde_json::Value>,
    /// When set, asks the backend to constrain output to this JSON schema.
    #[serde(default)]
    pub json_schema: Option<serde_json::Value>,
    pub temperature: f64,
    pub max_tokens: u32,
}

impl LlmRequest {
    /// A plain prompt with sensible defaults.
    pub fn prompt(text: impl Into<String>) -> Self {
        LlmRequest {
            system: None,
            prompt: text.into(),
            context: None,
            json_schema: None,
            temperature: 0.2,
            max_tokens: 1024,
        }
    }

    /// Attach structured context (builder style).
    pub fn with_context(mut self, context: serde_json::Value) -> Self {
        self.context = Some(context);
        self
    }
}

/// What a model returns.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmResponse {
    pub text: String,
}

/// The one interface every backend implements. Object-safe so it can live behind
/// `Box<dyn LlmProvider>`.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;
    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse>;
}

/// Constructor signature for registered backends.
pub type Constructor = fn() -> Box<dyn LlmProvider>;

/// Maps a provider name to a constructor. Extend it with [`Registry::register`].
#[derive(Default)]
pub struct Registry {
    builders: HashMap<String, Constructor>,
}

impl Registry {
    pub fn new() -> Self {
        Registry::default()
    }

    /// Registry pre-populated with the built-in backends.
    pub fn with_builtins() -> Self {
        let mut registry = Registry::new();
        registry.register("echo", || Box::new(EchoProvider));
        registry.register("heuristic", || Box::new(HeuristicProvider));
        registry.register("ollama", || Box::new(OllamaProvider::default()));
        // Anthropic Claude (cloud). Key from $ANTHROPIC_API_KEY, model from
        // $QUANT_CLAUDE_MODEL (defaults to a current Claude model). `anthropic`
        // is an alias for the same backend.
        registry.register("claude", || Box::new(ClaudeProvider::from_env()));
        registry.register("anthropic", || Box::new(ClaudeProvider::from_env()));
        // Embedded GGUF Llama — only when compiled with `--features llama`.
        #[cfg(feature = "llama")]
        registry.register("llama", || Box::new(LlamaProvider::from_env()));
        registry
    }

    pub fn register(&mut self, name: &str, constructor: Constructor) {
        self.builders.insert(name.to_string(), constructor);
    }

    pub fn build(&self, name: &str) -> Option<Box<dyn LlmProvider>> {
        self.builders.get(name).map(|constructor| constructor())
    }

    pub fn available(&self) -> Vec<&str> {
        self.builders.keys().map(String::as_str).collect()
    }
}

/// A deterministic, offline stub provider: echoes the prompt back.
pub struct EchoProvider;

#[async_trait]
impl LlmProvider for EchoProvider {
    fn name(&self) -> &str {
        "echo"
    }
    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse> {
        Ok(LlmResponse {
            text: format!("echo: {}", req.prompt),
        })
    }
}

/// A deterministic, **offline** decision-maker that mimics what we ask the LLM
/// for: it reads the market summary in `req.context` and returns a JSON object
/// `{ "side", "confidence", "rationale" }`. No model, no network — so the whole
/// agent pipeline works and is reproducible out of the box.
pub struct HeuristicProvider;

#[async_trait]
impl LlmProvider for HeuristicProvider {
    fn name(&self) -> &str {
        "heuristic"
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse> {
        let ctx = req.context.as_ref();
        let num = |key: &str| ctx.and_then(|c| c.get(key)).and_then(|v| v.as_f64());

        let (side, confidence, rationale) = match (num("sma_fast"), num("sma_slow")) {
            (Some(fast), Some(slow)) if slow != 0.0 => {
                let rsi = num("rsi");
                if fast >= slow {
                    let gap = (fast - slow) / slow;
                    let mut conf = (gap * 20.0).clamp(0.1, 0.95);
                    if rsi.is_some_and(|r| r > 70.0) {
                        conf *= 0.5; // overbought — temper conviction
                    }
                    (
                        "buy",
                        conf,
                        format!(
                            "fast SMA {fast:.2} above slow SMA {slow:.2} (+{:.2}%); uptrend",
                            gap * 100.0
                        ),
                    )
                } else {
                    let gap = (slow - fast) / slow;
                    let conf = (gap * 20.0).clamp(0.1, 0.95);
                    (
                        "sell",
                        conf,
                        format!("fast SMA {fast:.2} below slow SMA {slow:.2}; downtrend"),
                    )
                }
            }
            _ => ("sell", 0.0, "insufficient data to form a view".to_string()),
        };

        Ok(LlmResponse {
            text: serde_json::json!({
                "side": side,
                "confidence": confidence,
                "rationale": rationale,
            })
            .to_string(),
        })
    }
}

/// A real **local Llama** backend via [Ollama](https://ollama.com): an offline
/// model server on `localhost`. Compiles with no native deps; at runtime it needs
/// Ollama running with the model pulled (`ollama pull llama3.2`).
pub struct OllamaProvider {
    http: reqwest::Client,
    base: String,
    model: String,
}

impl Default for OllamaProvider {
    fn default() -> Self {
        OllamaProvider::new("llama3.2")
    }
}

impl OllamaProvider {
    pub fn new(model: impl Into<String>) -> Self {
        OllamaProvider {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .expect("reqwest client builds"),
            base: "http://localhost:11434".to_string(),
            model: model.into(),
        }
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse> {
        // Assemble a single prompt: system + structured context + instruction.
        let mut prompt = String::new();
        if let Some(system) = &req.system {
            prompt.push_str(system);
            prompt.push_str("\n\n");
        }
        if let Some(context) = &req.context {
            prompt.push_str("Market context (JSON):\n");
            prompt.push_str(&context.to_string());
            prompt.push_str("\n\n");
        }
        prompt.push_str(&req.prompt);

        // `format: "json"` makes Ollama return strict JSON.
        let body = serde_json::json!({
            "model": self.model,
            "prompt": prompt,
            "stream": false,
            "format": "json",
            "options": { "temperature": req.temperature },
        });

        let resp = self
            .http
            .post(format!("{}/api/generate", self.base))
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow!("Ollama request failed (is `ollama serve` running?): {e}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("Ollama returned {}", resp.status()));
        }

        #[derive(Deserialize)]
        struct OllamaResponse {
            response: String,
        }
        let parsed: OllamaResponse = resp
            .json()
            .await
            .map_err(|e| anyhow!("bad Ollama JSON: {e}"))?;
        Ok(LlmResponse {
            text: parsed.response,
        })
    }
}

/// Anthropic **Claude** over the cloud [Messages API]. Unlike the local backends
/// this one needs network and an API key — but it's the strongest reasoner, so
/// it's the escape hatch when the offline model isn't good enough.
///
/// **Security:** the API key is read from the `ANTHROPIC_API_KEY` environment
/// variable only — never from a config file (matching how live-trading creds are
/// handled). Build always succeeds; if the key is missing we only fail when the
/// model is actually called, so the rest of the system still runs offline.
///
/// [Messages API]: https://docs.anthropic.com/en/api/messages
pub struct ClaudeProvider {
    http: reqwest::Client,
    /// `None` until a key is present in the environment.
    api_key: Option<String>,
    model: String,
}

impl Default for ClaudeProvider {
    fn default() -> Self {
        ClaudeProvider::from_env()
    }
}

impl ClaudeProvider {
    /// The Anthropic API version header value. Pinned for a stable request shape.
    const API_VERSION: &'static str = "2023-06-01";

    /// Read the key from `$ANTHROPIC_API_KEY` and the model from
    /// `$QUANT_CLAUDE_MODEL` (falling back to a current default).
    pub fn from_env() -> Self {
        let api_key = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|k| !k.is_empty());
        let model =
            std::env::var("QUANT_CLAUDE_MODEL").unwrap_or_else(|_| "claude-sonnet-4-6".to_string());
        ClaudeProvider {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .expect("reqwest client builds"),
            api_key,
            model,
        }
    }
}

#[async_trait]
impl LlmProvider for ClaudeProvider {
    fn name(&self) -> &str {
        "claude"
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse> {
        let key = self.api_key.as_ref().ok_or_else(|| {
            anyhow!("ANTHROPIC_API_KEY is not set (Claude provider needs it in the environment)")
        })?;

        // Build the system prompt. Fold structured context and any JSON-schema
        // request into it — the Messages API has no separate "json mode", so we
        // instruct the model to emit JSON when a schema is asked for.
        let mut system = req.system.clone().unwrap_or_default();
        if let Some(context) = &req.context {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str("Market context (JSON):\n");
            system.push_str(&context.to_string());
        }
        if let Some(schema) = &req.json_schema {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(
                "Respond with ONLY a single JSON object (no prose, no code fences) \
                 matching this JSON schema:\n",
            );
            system.push_str(&schema.to_string());
        }

        let mut body = serde_json::json!({
            "model": self.model,
            "max_tokens": req.max_tokens,
            "temperature": req.temperature,
            "messages": [{ "role": "user", "content": req.prompt }],
        });
        if !system.is_empty() {
            body["system"] = serde_json::Value::String(system);
        }

        let resp = self
            .http
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", key)
            .header("anthropic-version", Self::API_VERSION)
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow!("Anthropic request failed: {e}"))?;

        let status = resp.status();
        if !status.is_success() {
            let detail = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Anthropic returned {status}: {detail}"));
        }

        // Messages API: { "content": [ { "type": "text", "text": "..." }, ... ] }
        #[derive(Deserialize)]
        struct Block {
            #[serde(default)]
            text: String,
        }
        #[derive(Deserialize)]
        struct MessagesResponse {
            content: Vec<Block>,
        }
        let parsed: MessagesResponse = resp
            .json()
            .await
            .map_err(|e| anyhow!("bad Anthropic JSON: {e}"))?;
        let text = parsed
            .content
            .into_iter()
            .map(|b| b.text)
            .collect::<Vec<_>>()
            .join("");
        Ok(LlmResponse { text })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn echo_roundtrips() {
        let provider = Registry::with_builtins().build("echo").unwrap();
        let resp = provider
            .complete(&LlmRequest::prompt("hello"))
            .await
            .unwrap();
        assert_eq!(resp.text, "echo: hello");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn heuristic_buys_on_uptrend() {
        let provider = HeuristicProvider;
        let req = LlmRequest::prompt("decide").with_context(serde_json::json!({
            "sma_fast": 110.0, "sma_slow": 100.0, "rsi": 55.0, "last_price": 111.0
        }));
        let out = provider.complete(&req).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(v["side"], "buy");
        assert!(v["confidence"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn claude_is_registered() {
        let reg = Registry::with_builtins();
        assert!(reg.build("claude").is_some());
        assert!(reg.build("anthropic").is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn claude_errors_clearly_without_a_key() {
        // No network call should happen when the key is absent.
        let provider = ClaudeProvider {
            http: reqwest::Client::new(),
            api_key: None,
            model: "claude-sonnet-4-6".to_string(),
        };
        let err = provider
            .complete(&LlmRequest::prompt("hi"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ANTHROPIC_API_KEY"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn heuristic_sells_on_downtrend() {
        let provider = HeuristicProvider;
        let req = LlmRequest::prompt("decide").with_context(serde_json::json!({
            "sma_fast": 90.0, "sma_slow": 100.0, "rsi": 45.0
        }));
        let out = provider.complete(&req).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(v["side"], "sell");
    }
}
