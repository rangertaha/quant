//! Embedded **GGUF Llama** backend via `llama-cpp-2` (runs llama.cpp in-process —
//! truly offline, single binary). Compiled only with `--features llama`.
//!
//! Point `QUANT_LLAMA_MODEL` at a `.gguf` file. The model is loaded once and
//! cached; inference runs on a blocking thread (it's CPU-bound, and the llama
//! context is not `Send`, so it's created and used entirely within the closure).
//!
//! NOTE: this code is feature-gated and compile-checked. Actually generating text
//! requires a local model file (not bundled).

use std::num::NonZeroU32;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{AddBos, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;

use crate::{LlmProvider, LlmRequest, LlmResponse};

/// The llama backend can be initialized only once per process; cache it.
fn backend() -> Result<&'static LlamaBackend> {
    static BACKEND: OnceLock<std::result::Result<LlamaBackend, String>> = OnceLock::new();
    match BACKEND.get_or_init(|| LlamaBackend::init().map_err(|e| e.to_string())) {
        Ok(backend) => Ok(backend),
        Err(e) => Err(anyhow!("llama backend init failed: {e}")),
    }
}

/// An in-process Llama model provider.
pub struct LlamaProvider {
    model_path: String,
    n_ctx: u32,
    max_tokens: u32,
    model: OnceLock<Arc<LlamaModel>>,
}

impl LlamaProvider {
    pub fn new(model_path: impl Into<String>, n_ctx: u32, max_tokens: u32) -> Self {
        LlamaProvider {
            model_path: model_path.into(),
            n_ctx,
            max_tokens,
            model: OnceLock::new(),
        }
    }

    /// Build from the `QUANT_LLAMA_MODEL` environment variable.
    pub fn from_env() -> Self {
        LlamaProvider::new(
            std::env::var("QUANT_LLAMA_MODEL").unwrap_or_default(),
            2048,
            512,
        )
    }

    /// Lazily load (and cache) the model.
    fn model(&self) -> Result<Arc<LlamaModel>> {
        if let Some(model) = self.model.get() {
            return Ok(model.clone());
        }
        if self.model_path.is_empty() || !Path::new(&self.model_path).exists() {
            return Err(anyhow!(
                "set QUANT_LLAMA_MODEL to an existing .gguf file (got '{}')",
                self.model_path
            ));
        }
        let backend = backend()?;
        let model =
            LlamaModel::load_from_file(backend, &self.model_path, &LlamaModelParams::default())
                .map_err(|e| anyhow!("loading model: {e}"))?;
        // Ignore a set race: whoever won, return the stored value.
        let _ = self.model.set(Arc::new(model));
        Ok(self.model.get().expect("model just set").clone())
    }
}

#[async_trait]
impl LlmProvider for LlamaProvider {
    fn name(&self) -> &str {
        "llama"
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse> {
        let model = self.model()?;
        let backend = backend()?;
        let prompt = build_prompt(req);
        let n_ctx = self.n_ctx;
        let max_tokens = self.max_tokens.min(req.max_tokens.max(1));

        // Inference is blocking + uses non-Send llama types, so run it on the
        // blocking pool with everything created inside the closure.
        let text = tokio::task::spawn_blocking(move || {
            generate(backend, &model, &prompt, n_ctx, max_tokens)
        })
        .await
        .map_err(|e| anyhow!("llama task panicked: {e}"))??;

        Ok(LlmResponse { text })
    }
}

/// Combine system + context + prompt into a single prompt string.
fn build_prompt(req: &LlmRequest) -> String {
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
    prompt
}

/// Greedy token generation over the model.
fn generate(
    backend: &LlamaBackend,
    model: &LlamaModel,
    prompt: &str,
    n_ctx: u32,
    max_tokens: u32,
) -> Result<String> {
    let ctx_params = LlamaContextParams::default().with_n_ctx(NonZeroU32::new(n_ctx.max(256)));
    let mut ctx = model
        .new_context(backend, ctx_params)
        .map_err(|e| anyhow!("creating context: {e}"))?;

    let tokens = model
        .str_to_token(prompt, AddBos::Always)
        .map_err(|e| anyhow!("tokenizing: {e}"))?;

    let mut batch = LlamaBatch::new(512, 1);
    let last = tokens.len() as i32 - 1;
    for (i, token) in tokens.iter().enumerate() {
        batch
            .add(*token, i as i32, &[0], i as i32 == last)
            .map_err(|e| anyhow!("batch add: {e}"))?;
    }
    ctx.decode(&mut batch).map_err(|e| anyhow!("decode: {e}"))?;

    let mut sampler = LlamaSampler::greedy();
    let mut output = String::new();
    // One decoder for the whole generation so multi-byte chars split across
    // tokens decode correctly.
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let mut n_cur = batch.n_tokens();
    let limit = n_cur + max_tokens as i32;

    while n_cur < limit {
        let token = sampler.sample(&ctx, batch.n_tokens() - 1);
        sampler.accept(token);
        if model.is_eog_token(token) {
            break;
        }
        output.push_str(
            &model
                .token_to_piece(token, &mut decoder, false, None)
                .map_err(|e| anyhow!("detokenize: {e}"))?,
        );
        batch.clear();
        batch
            .add(token, n_cur, &[0], true)
            .map_err(|e| anyhow!("batch add: {e}"))?;
        n_cur += 1;
        ctx.decode(&mut batch).map_err(|e| anyhow!("decode: {e}"))?;
    }

    Ok(output)
}
