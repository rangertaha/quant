# quant — developer task runner.
#
# Targets are self-documenting: any target with a `## ...` comment shows up in
# `make help` (the default). Add a new target + `## description` and it appears
# automatically. Run `make` or `make help` to list everything.

# Use bash and fail fast on errors / unset vars / failed pipes.
SHELL := bash
.SHELLFLAGS := -eu -o pipefail -c

# The crate that builds the `quant` binary.
BIN := quant-cli
CARGO ?= cargo

# Default symbol/strategy for the run-* convenience targets (override on the CLI,
# e.g. `make backtest STRATEGY=combo SYMBOL=ETH-USD`).
SYMBOL   ?= BTC-USD
STRATEGY ?= sma-cross

.DEFAULT_GOAL := help

# ---------------------------------------------------------------------------
# Build & quality
# ---------------------------------------------------------------------------

.PHONY: build
build: ## Compile the whole workspace (debug)
	$(CARGO) build --workspace

.PHONY: release
release: ## Compile the workspace optimized (release)
	$(CARGO) build --workspace --release

.PHONY: test
test: ## Run all tests
	$(CARGO) test --workspace

.PHONY: fmt
fmt: ## Format all code in place
	$(CARGO) fmt --all

.PHONY: fmt-check
fmt-check: ## Check formatting without modifying files
	$(CARGO) fmt --all --check

.PHONY: clippy
clippy: ## Lint with clippy, denying all warnings
	$(CARGO) clippy --workspace --all-targets -- -D warnings

.PHONY: check
check: fmt-check clippy test ## Run the full local gate: fmt + clippy + test

.PHONY: ci
ci: check ## Alias for `check` — what CI runs

.PHONY: doc
doc: ## Build and open the API docs (rustdoc)
	$(CARGO) doc --workspace --no-deps --open

.PHONY: llama
llama: ## Compile-check the embedded GGUF Llama backend (needs cmake/clang)
	$(CARGO) check -p $(BIN) --features llama

# ---------------------------------------------------------------------------
# Run the `quant` binary
# ---------------------------------------------------------------------------

.PHONY: run
run: ## Print CLI help (pass args with `make run ARGS="agent --symbol BTC-USD"`)
	$(CARGO) run -q -p $(BIN) -- $(ARGS)

.PHONY: strategies
strategies: ## List available strategies
	$(CARGO) run -q -p $(BIN) -- strategies

.PHONY: indicators
indicators: ## List available technical-analysis indicators
	$(CARGO) run -q -p $(BIN) -- indicators

.PHONY: backtest
backtest: ## Backtest a strategy offline (STRATEGY=, SYMBOL=)
	$(CARGO) run -q -p $(BIN) -- backtest --strategy $(STRATEGY)

.PHONY: ingest
ingest: ## Backfill real Coinbase candles into the store (SYMBOL=)
	$(CARGO) run -q -p $(BIN) -- ingest --symbol $(SYMBOL)

.PHONY: agent
agent: ## Have the agent reason about a symbol and propose a trade (SYMBOL=)
	$(CARGO) run -q -p $(BIN) -- agent --symbol $(SYMBOL)

.PHONY: serve
serve: ## Start the HTTP API (http://127.0.0.1:8088/api ; SSE at /api/events)
	$(CARGO) run -q -p $(BIN) -- serve

.PHONY: config
config: ## Print the resolved (layered) configuration
	$(CARGO) run -q -p $(BIN) -- config

# ---------------------------------------------------------------------------
# Housekeeping
# ---------------------------------------------------------------------------

.PHONY: clean
clean: ## Remove build artifacts (target/)
	$(CARGO) clean

.PHONY: help
help: ## Show this help
	@awk 'BEGIN { FS = ":.*## "; print "Usage: make <target>\n\nTargets:" } \
		/^[a-zA-Z0-9_-]+:.*## / { printf "  \033[36m%-14s\033[0m %s\n", $$1, $$2 }' \
		$(MAKEFILE_LIST)
