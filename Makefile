# quant — developer task runner.
#
# Targets are self-documenting: any target with a `## ...` comment shows up in
# `make help` (the default). Add a new target + `## description` and it appears
# automatically. Run `make` or `make help` to list everything.
#
# NOTE: M0 is implemented (backfill / status / verify / bars). The rest of the
# ladder lands at M1+ — see docs/roadmap.md. v1's workspace was removed and is
# archived at tag archive/v0.

SHELL := bash
.SHELLFLAGS := -eu -o pipefail -c

CARGO ?= cargo

# Defaults for the run-* convenience targets. Override on the CLI, e.g.
#   make backtest BOT=strategies/eth_mr.rhai FROM=2022-01-01
SYMBOL ?= BTC-USD
TF     ?= 1h
FROM   ?= 2023-01-01
TO     ?= 2024-01-01
BOT    ?= strategies/btc_sma.rhai

DOCS := $(shell find docs -name '*.md') PLAN.md

.DEFAULT_GOAL := help

# ---------------------------------------------------------------------------
# Build & quality
# ---------------------------------------------------------------------------

.PHONY: build
build: ## Compile the workspace (debug)
	$(CARGO) build --workspace

.PHONY: release
release: ## Compile the workspace optimized
	$(CARGO) build --workspace --release

.PHONY: test
test: ## Run all tests
	$(CARGO) test --workspace

.PHONY: e2e
e2e: ## Build the e2e image and run the end-to-end scenarios in a container
	./tests/e2e/run.sh

.PHONY: fmt
fmt: ## Format all code in place
	$(CARGO) fmt --all

.PHONY: fmt-check
fmt-check: ## Check formatting without modifying files
	$(CARGO) fmt --all --check

.PHONY: clippy
clippy: ## Lint with clippy, denying all warnings
	$(CARGO) clippy --workspace --all-targets -- -D warnings

.PHONY: audit
audit: ## Check dependencies for known vulnerabilities
	$(CARGO) audit

.PHONY: coverage
coverage: ## Coverage report (HTML, opens locally)
	$(CARGO) llvm-cov --workspace --html --open

.PHONY: coverage-check
coverage-check: ## Enforce the per-module tiered coverage policy (docs/operate/testing.md)
	@CARGO="$(CARGO)" bash scripts/coverage-check.sh

.PHONY: mutants
mutants: ## Mutation-test the money paths — surviving mutants are untested lines
	$(CARGO) mutants --in-place --file 'src/engine/risk/**' \
	                 --file 'src/engine/sizer.rs' --file 'src/engine/portfolio.rs'

.PHONY: doc
doc: ## Build and open the rustdoc API docs
	$(CARGO) doc --workspace --no-deps --open

.PHONY: check
check: fmt-check clippy test coverage-check docs-check ## Full gate: fmt + clippy + test + coverage + docs

.PHONY: ci
ci: check ## Alias for `check` — what CI runs

# ---------------------------------------------------------------------------
# Documentation consistency — these run today, no code required
# ---------------------------------------------------------------------------

.PHONY: docs-check
docs-check: docs-fences docs-codes docs-links docs-stale ## All documentation checks
	@echo "docs: ok"

.PHONY: docs-fences
docs-fences: ## Every ``` fence is closed
	@fail=0; for f in $(DOCS); do \
	  n=$$(grep -c '^```' "$$f" || true); \
	  if [ $$((n % 2)) -ne 0 ]; then echo "  unbalanced fences: $$f"; fail=1; fi; \
	done; [ $$fail -eq 0 ] || { echo "docs-fences: FAIL"; exit 1; }

.PHONY: docs-codes
docs-codes: ## Every referenced status code exists in the catalogue
	@grep -ohE '`(VALIDATION|RISK|SCRIPT|JOB|VENUE|DATA|COMMAND|SECRET|PLUGIN|LIVE|INTERNAL|RUN|AUTH|STORE|STATE|COMPARE)\.[A-Z_]+`' \
	   $(DOCS) | tr -d '`' | sort -u > /tmp/quant-used.txt; \
	 grep -ohE '^\| `(VALIDATION|RISK|SCRIPT|JOB|VENUE|DATA|COMMAND|SECRET|PLUGIN|LIVE|INTERNAL|RUN|AUTH|STORE|STATE|COMPARE)\.[A-Z_]+`' \
	   docs/reference/status-codes.md | tr -d '|` ' | sort -u > /tmp/quant-cat.txt; \
	 orphans=$$(comm -23 /tmp/quant-used.txt /tmp/quant-cat.txt); \
	 if [ -n "$$orphans" ]; then \
	   echo "  referenced but not in docs/reference/status-codes.md:"; \
	   echo "$$orphans" | sed 's/^/    /'; echo "docs-codes: FAIL"; exit 1; \
	 fi

.PHONY: docs-links
docs-links: ## Internal doc links resolve (relative, nested-dir aware)
	@fail=0; \
	for f in $(DOCS); do \
	  dir=$$(dirname "$$f"); \
	  for l in $$(grep -ohE '\]\([^)]*\.md[^)]*\)' "$$f" | sed -E 's/^\]\(//; s/\).*$$//; s/#.*$$//' | sort -u); do \
	    case "$$l" in \
	      http*) continue ;; \
	      /*) target="$$l" ;; \
	      *) target="$$dir/$$l" ;; \
	    esac; \
	    [ -f "$$target" ] || { echo "  broken link in $$f -> $$l"; fail=1; }; \
	  done; \
	done; [ $$fail -eq 0 ] || { echo "docs-links: FAIL"; exit 1; }

.PHONY: docs-stale
docs-stale: ## No references to renamed or removed surfaces
	@fail=0; \
	for pat in '\-\-mode ' 'quant data ' 'date_trunc' 'bot submit'; do \
	  if grep -rn "$$pat" $(DOCS) >/dev/null 2>&1; then \
	    echo "  stale reference '$$pat':"; grep -rn "$$pat" $(DOCS) | sed 's/^/    /'; fail=1; \
	  fi; \
	done; [ $$fail -eq 0 ] || { echo "docs-stale: FAIL"; exit 1; }

.PHONY: docs-stats
docs-stats: ## Line and diagram counts per document
	@printf "%-24s %6s %6s\n" DOCUMENT LINES DIAGRAMS; \
	for f in $(DOCS); do \
	  printf "%-24s %6s %6s\n" "$$f" \
	    "$$(wc -l < $$f)" "$$(grep -c '^```mermaid' $$f || true)"; \
	done

# ---------------------------------------------------------------------------
# Run the `quant` binary — the promotion ladder (docs/cli.md)
# ---------------------------------------------------------------------------

.PHONY: run
run: ## Run the CLI (pass args: make run ARGS="bot list")
	$(CARGO) run -q -- $(ARGS)

.PHONY: backfill
backfill: ## Backfill candles (SYMBOL= TF= FROM= TO=)
	$(CARGO) run -q -- backfill run $(SYMBOL) --tf $(TF) --from $(FROM) --to $(TO)

.PHONY: verify
verify: ## Check the catalogue for gaps, duplicates, bad OHLC
	$(CARGO) run -q -- backfill verify

.PHONY: validate
validate: ## Validate a bot without running it (BOT=)
	$(CARGO) run -q -- validate $(BOT)

.PHONY: backtest
backtest: ## Test a strategy in-sample (BOT= FROM= TO=); `make test` is cargo's, so this stays `backtest`
	$(CARGO) run -q -- test $(BOT) --from $(FROM) --to $(TO)

.PHONY: foretest
foretest: ## Backtest on held-out data (BOT= FROM= TO=)
	$(CARGO) run -q -- foretest $(BOT) --from $(FROM) --to $(TO)

.PHONY: paper
paper: ## Paper-trade on the live feed (BOT=)
	$(CARGO) run -q -- paper $(BOT)

.PHONY: serve
serve: ## Start the control-plane server
	$(CARGO) run -q -- server start

.PHONY: config-path
config-path: ## Print every resolved config and data location
	$(CARGO) run -q -- config path

# `live` is deliberately absent. Trading real money is not a make target —
# it confirms interactively and must be typed on purpose. See docs/cli.md.

# ---------------------------------------------------------------------------
# Desktop app (Tauri + React) — src-tauri/ + ui/. A thin HTTP client to the
# control-plane server; see docs/desktop-app-plan.md.
# ---------------------------------------------------------------------------

.PHONY: app
app: ## Run the desktop app (installs deps if missing, then Vite + Tauri window)
	@[ -d ui/node_modules ] || npm --prefix ui install
	cargo tauri dev

.PHONY: app-install
app-install: ## Install the desktop app's frontend dependencies
	npm --prefix ui install

.PHONY: app-dev
app-dev: ## Run the desktop app in dev mode (Vite + Tauri window)
	cargo tauri dev

.PHONY: app-build
app-build: ## Build the desktop app bundle (release)
	cargo tauri build

.PHONY: app-check
app-check: ## Lint, test, typecheck + build the frontend and check the Tauri backend
	npm --prefix ui run lint
	npm --prefix ui test
	npm --prefix ui run build
	cd src-tauri && $(CARGO) check

# ---------------------------------------------------------------------------
# Housekeeping
# ---------------------------------------------------------------------------

.PHONY: clean
clean: ## Remove build artifacts (target/)
	$(CARGO) clean

.PHONY: docker-clean
docker-clean: ## Prune dangling docker images and the build cache
	docker image prune -af
	docker builder prune -af

.PHONY: clean-runs
clean-runs: ## Delete local run artifacts (runs/)
	rm -rf runs/

.PHONY: reclaim
reclaim: ## Free disk space: drop target/ and the Cargo download cache
	$(CARGO) clean
	rm -rf $${CARGO_HOME:-$$HOME/.cargo}/registry/cache/*
	rm -rf $${CARGO_HOME:-$$HOME/.cargo}/registry/src/*
	@df -h . | tail -1

.PHONY: help
help: ## Show this help
	@awk 'BEGIN { FS = ":.*## "; print "Usage: make <target>\n\nTargets:" } \
		/^[a-zA-Z0-9_-]+:.*## / { printf "  \033[36m%-14s\033[0m %s\n", $$1, $$2 }' \
		$(MAKEFILE_LIST)
