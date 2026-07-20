# Training mode — AI bots

> **Status: design — none of this is implemented.** This document specifies how
> model-driven ("AI") bots fit the existing architecture without breaking the
> invariants the rest of the system enforces. It reuses three seams that already
> exist: [jobs](../interfaces/api/index.md), the [signal port](../build/bots/signals.md#signals), and the DataFusion
> [catalogue](../concepts/data/storage.md). See [index.md](../index.md).

## The idea, in one paragraph

An "AI bot" is not a new kind of bot. It is an ordinary [Rhai bot](../build/bots/index.md) that
reads a **model's prediction as a signal** and turns it into a target. The model
is fit offline by a **training job** over features queried from the catalogue,
saved as a **versioned artifact**, and served back into the live loop by a
**`ModelSignalSource`** that runs the model host-side in Rust. The script never
sees weights, never touches disk, and stays a stateless function of the bar —
exactly as it is today. Nothing about the risk gate, determinism, or the sandbox
changes.

This is the path `PLAN.md` already reserved: *"the LLM agent plugs in as a
`SignalSource`, never as an engine component."* The same rule holds for a
gradient-boosted tree as for an LLM — the model lives at the edge, and the core
stays rigid.

```mermaid
flowchart LR
    subgraph offline["training — a Job, run offline"]
        direction TB
        CAT[("catalogue<br/>bars + signals")] -->|"DataFusion SQL<br/>indicators as UDWFs"| FEAT["feature + label table<br/>point-in-time"]
        FEAT --> FIT["fit model<br/>walk-forward"]
        FIT --> ART[("model artifact<br/>Parquet params + metadata row")]
    end
    subgraph online["inference — a SignalSource, in the loop"]
        direction TB
        ART --> MSS["ModelSignalSource<br/>load + predict, host-side Rust"]
        MSS -->|"ctx.signal(\"model_x\")"| BOT["Bot (*.rhai)<br/>stateless target"]
    end
```

Three seams, each of which already exists:

| Stage | Reuses | New piece |
|---|---|---|
| Build features | DataFusion query + indicators as UDWFs ([storage](../concepts/data/storage.md)) | a feature/label query per model |
| Train | the `Job` trait (`backfill`/`verify`/`backtest`/`sweep`) | a `train` job type |
| Persist | the Parquet catalogue | a `ModelStore` (params + metadata) |
| Serve | the `SignalSource` port ([bots](../build/bots/signals.md#signals)) | a `ModelSignalSource` |
| Consume | `ctx.signal(name)` in a normal bot | — |

## 1. Training is a job

`POST /jobs {"type":"train", ...}` (and, later, `quant train`). A training job is
structurally identical to the `backtest` and `sweep` jobs already in
`src/server/jobs/`: it reports progress, runs on its own task, and returns
`PARTIAL` distinctly from `SUCCEEDED`.

```jsonc
POST /jobs
{
  "type": "train",
  "model": "btc_regime_v3",
  "symbol": "BTC-USD",
  "timeframe": "1h",
  "features": "select ema(close,12) f1, ema(close,26) f2, rsi(close,14) f3 from bars",
  "label":    "sign(lead(close, 4) - close)",   // 4-bar-ahead direction
  "train":    { "from": "2021-01-01", "to": "2023-01-01" },
  "kind":     "logistic"
}
```

The feature matrix is **a DataFusion query** — the same indicators the live loop
uses, registered as UDWFs, so a feature can never be computed one way in training
and another at inference. That equivalence is already tested bit-for-bit for
indicators; models inherit it for free.

## 2. Features and labels live in DataFusion; the model is an artifact

Two different things, deliberately separated:

- **Training data (features + labels)** is tabular and belongs in Parquet,
  queryable via DataFusion. This is exactly what the catalogue is for. It can be
  materialised (a `features_<model>` table) or recomputed from `bars` on demand.
- **The trained model (parameters)** is not tabular query data. DataFusion is a
  query engine, not a blob store. Persist it as a small Parquet **artifact
  table** — coefficient arrays, tree splits — beside a **metadata row** in a
  `models` table:

```
models table (Parquet, in the catalogue)
  name          btc_regime_v3
  version       sha256:… (content hash of params + spec)
  kind          logistic
  feature_sql   <the exact query>
  trained_from  2021-01-01
  trained_to    2023-01-01
  metrics       {auc: 0.58, logloss: 0.67, n: 17_520}
  created_at    2026-07-20T…
```

"Save/load trained data from DataFusion" then means: `ModelStore::load(name)`
resolves the latest (or a pinned) version row and reads its params; the metadata
is itself a queryable table (`select * from models order by created_at`).

```rust
// designed, not built
pub struct ModelStore { /* over the catalogue */ }
impl ModelStore {
    pub fn save(&self, m: &TrainedModel) -> Result<Version>;   // returns content hash
    pub fn load(&self, name: &str, at: Option<Version>) -> Result<TrainedModel>;
    pub fn list(&self) -> Result<Vec<ModelInfo>>;
}
```

## 3. Inference is a signal source

A `ModelSignalSource` loads a saved model and, each bar, publishes its prediction
as a named signal — subject to the same point-in-time and one-bar-lag rules every
signal obeys. Declared in deploy config exactly like the HTTP signal source
(`serve --signal-source model.toml`):

```toml
# a model, served as a signal
name  = "btc_regime"
model = "btc_regime_v3"        # resolved via ModelStore
# emits ctx.signal("btc_regime") each bar
```

The bot is then unremarkable — it reads the prediction and decides:

```rhai
fn config() {
    #{ instrument: "BTC-USD", timeframe: "1h",
       subscribe: ["btc_regime"] }
}

fn on_bar(ctx) {
    if ctx.signal_or("btc_regime", 0.0) > 0.6 { 1.0 } else { 0.0 }
}
```

The model runs in Rust, in-process, on the host side of the sandbox. The script
gets a scalar. This is the whole point of routing AI through the signal port: a
bad or slow model is a bad signal, never a way out of the sandbox.

## The four rails

Training mode is where a trading system quietly ruins itself. These are
non-negotiable, and each maps to machinery that already exists.

### 1. No lookahead in training

Features and labels must be **point-in-time**. A label like "4-bar-ahead return"
is fine *as a training target* but must never be visible to inference at bar `t`.
Feature rows must use only information available at `t` — the same `ts_available`
discipline `SignalStore` already enforces for signals. Evaluation is
**walk-forward**: fit on `[t0, t1)`, score on `[t1, t2)`, roll. A model scored on
data it was fit on produces excellent backtests and no live performance — the
exact failure this project was rebuilt to prevent.

`foretest` composes here: a model must be trained **only** on data preceding the
foretest window, or the hold-out is contaminated.

### 2. Inference must be deterministic

`verify-parity` proves backtest and live make identical decisions from identical
inputs. Training may be stochastic (random init, subsampling); `predict()` may
not. Fixed weights, deterministic kernels, no nondeterministic reductions. If a
model cannot predict deterministically, it cannot be promoted past paper.

### 3. Every result is pinned to a model version

A backtest is meaningful only against the exact weights and training window that
produced it. Runs record the model **version hash**, the same way scripts are
content-addressed. "Retrain and the number moved" must be attributable to a
specific artifact, not a mystery.

### 4. The sandbox stays intact

The model never runs inside Rhai. No ML framework is a dependency of `core`. A
script cannot load a model, name a file, or reach the network — it reads a
signal. Training and inference are edge concerns; the core does not learn.

## Model kinds (in-Rust, deterministic)

Start with models that are pure-Rust and trivially deterministic at inference,
fit over the indicator features already available:

| Kind | Fit | Predict |
|---|---|---|
| `linreg` | ordinary least squares | dot product |
| `logistic` | gradient descent (seeded) | sigmoid(dot) |
| `gbdt` | boosted stumps/trees | sum of leaf values |

All three serialise to a handful of float arrays — a natural Parquet artifact —
and predict with plain arithmetic, so parity is automatic. Heavier backends
(ONNX, remote inference) can arrive later behind the same `ModelStore` +
`ModelSignalSource` seam without touching the core; they simply raise the bar on
rail 2.

## Deliberately out of scope

- **ML inside the sandbox.** Scripts read signals; they do not train or infer.
- **A learning core.** The engine, sizer, and risk gate never adapt online.
- **Nondeterministic inference in a promotable path.** Fine in research, blocked
  before paper.
- **Online/continual learning** in v1 of this feature — training is a discrete,
  versioned job.

## Open questions

- **Retraining cadence.** Manual `train` job vs a scheduled job vs walk-forward
  auto-refit on a rolling window. Leaning: manual + a scheduled job, both the
  same `train` type.
- **Feature store vs recompute.** Materialise `features_<model>` for speed, or
  recompute from `bars` for freshness? Probably materialise, keyed by version.
- **Label leakage checks.** Can the job statically reject a `label` query that
  references only past bars (a degenerate label), or a feature query that
  references `lead(...)` (future leakage)? Worth a submission-time lint.

## Where this would land

A milestone of its own — see [roadmap.md](roadmap.md). It depends on nothing
beyond what M7 shipped (jobs, the signal port, the DataFusion catalogue), so it
can start whenever, but it should not start until the four rails above are
accepted, because retrofitting them is how the ML gets silently wrong.
