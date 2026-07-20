# Extending quant

> **Status: mixed.** M7 landed four of the ports these recipes name —
> `DataSource` (`src/plugins/ingress/data_source/source.rs`), `SignalSource` (`src/core/signal.rs`),
> `Notifier` (`src/plugins/egress/notifier/`), and `Job` (`src/server/jobs/`, reachable at
> `POST /jobs`) — with Kraken as the second venue and Binance now the third (and
> the first *pure* `DataSource`, a data provider with no broker). Registration is
> still not the `inventory`-based mechanism shown below (it is a hand-written
> table), and jobs are API-only — there is no CLI job verb yet. Each recipe flags
> what is real. See [index.md](../../index.md).

Recipes for each extension point: the files to touch, in order, and the test
that must pass. If a recipe here needs more than the steps listed, the port is
wrong — fix the port rather than the recipe.

The rule underneath all of them: **plugins touch the outside world, the core
enforces invariants.** Nothing here can weaken the risk gate, the order state
machine, determinism, or the event log — see
[architecture.md](../../concepts/architecture/ports.md#deliberately-not-pluggable).

## Add a venue

The largest recipe, and the one that defines whether the ports are right.

> **How this actually works today.** M7 extracted a real `DataSource` port
> (`src/plugins/ingress/data_source/source.rs`) once a second venue — Kraken (`src/plugins/ingress/data_source/kraken.rs`)
> — forced its shape. There are now **three** implementations behind that one
> port, reached through the `for_venue` factory: Coinbase, Kraken, and Binance.
> `quant backfill run --venue kraken` (or `binance`) reaches them. Kraken is what
> a new adapter should resemble: it handles the divergences Coinbase never
> exposed (`BTC`↔`XBT`, no 6-hour candle, errors returned as HTTP 200 with an
> `error` array). Brokers are still registered separately via
> `BrokerRouter::register(venue, broker)`, and `Broker` remains a
> single-method trait (`submit`); `open_orders`/`balances` are inherent methods.
>
> **Binance is the case the port was built to allow: a pure data provider with
> no broker at all.** It is wired for backfill only, never as a `Broker`. It is
> also the keyless one — its `api.binance.com` returns HTTP 451 from restricted
> regions, but the market-data hosts `data-api.binance.vision` (batch klines,
> `src/plugins/ingress/data_source/binance.rs`) and `data-stream.binance.vision` (live trades,
> `src/plugins/ingress/data_source/binance_ws.rs`) are geo-unrestricted and need no credentials. It
> offers a 6-hour candle like Coinbase (unlike Kraken), and translates symbols
> `BTC-USD` → `BTCUSDT` (USD settles in USDT).
>
> **The live feed is dispatched in one place.** `data_source::stream_trades(venue,
> symbol, tx)` (`src/plugins/ingress/data_source/mod.rs`) is the single map from a `Venue` to its
> websocket adapter — Coinbase → `coinbase_ws`, Binance → `binance_ws`, Kraken →
> refused (no ws adapter yet). `quant paper --venue coinbase|binance` streams a
> live feed through it.
>
> The file layout below is still aspirational — Kraken lives in a single
> `kraken.rs`, Binance in `binance.rs` + `binance_ws.rs`, not directories — but
> the port they implement is now real.

```
src/plugins/ingress/data_source/kraken/
  mod.rs        registration + VenueCapabilities
  rest.rs       candles, instruments, balances
  ws.rs         live feed → MarketEvent
  broker.rs     submit, cancel, positions, open_orders, cancel_all
  auth.rs       request signing
```

1. **Implement `DataSource`** — `candles`, `subscribe`, and `capabilities`.
   Capabilities are not optional: they are what makes `quant validate` reject a
   5s timeframe on a venue that offers 1m, at submission rather than at the
   first bar.
2. **Implement `Broker`** — *only if the venue is also an execution venue.* A
   pure data provider stops after step 1: Binance ships as `DataSource`-only,
   wired for backfill and a live feed, with no broker. When you do implement it,
   include `open_orders` and `cancel_all`. These are load-bearing: on spot, a
   resting stop **holds the base balance**, so without them `flatten` fails with
   `INSUFFICIENT_FUNDS` exactly when it matters.
3. **Declare config** via `FieldSpec`, marking credentials `Secret` so they
   route to the `SecretStore` and never appear in `GET /plugins/:name`.
4. **Register:**
   ```rust
   inventory::submit! { VenuePlugin { name: "kraken", build: Kraken::new } }
   ```
5. **Add a `conf.d/kraken.toml`** example to the docs.
6. **Pass the `Broker` conformance suite** *(not yet written)* — 21 cases every adapter must
   satisfy, including the simulator. See
   [testing.md](../../operate/testing.md#the-broker-conformance-suite). A venue that has not
   recorded a pass **cannot be enabled for live trading**.

   Its value is comparative: if `SimulatedBroker` passes a case your venue
   fails, the backtests are modelling a broker that does not exist. Cases a
   venue genuinely cannot exercise are skipped via its declared
   `VenueCapabilities`, never by editing the suite.

**Plus the adapter-specific checks:**

| Test | Why |
|---|---|
| `capabilities()` matches what the venue actually accepts | Validation is only as good as this |
| Bars carry `ts_open` **and** `ts_close` | Venues key candles by bucket *start*; using it as the event time admits a full future bar |
| Fills report fee **currency**, not just amount | A fee paid in base drifts reconciliation into a permanent halt |
| `open_orders()` returns resting protective orders | Otherwise flatten and reconciliation are both blind |
| Tick→bar aggregation matches the venue's official candle | Divergence here reads as slippage and misdiagnoses the paper→live gate |

**Do not** import anything from `engine`. An adapter knows about its venue and
`core`, nothing more. Needing an engine type means the port is wrong.

> Adding the *second* venue is when the `DataSource` trait shape is finally
> earned. v1 defined it with two implementors and one was never called — write
> Coinbase concretely, add Kraken, then let the trait fall out of what the two
> genuinely share. The *third* venue then proved the shape holds: Binance is a
> pure data provider with no broker, so the "a data source need not be an
> execution venue" claim the port was designed around is now real, not
> hypothetical.

## Add an indicator

The smallest recipe, because the blanket impl does the work.

```rust
// src/data/indicators/atr.rs
pub struct Atr { period: usize, prev_close: Option<f64>, /* … */ }

impl Indicator for Atr {
    fn update(&mut self, v: f64) -> Option<f64> { /* … */ }
    fn reset(&mut self) { *self = Self::new(self.period) }
    fn is_converged(&self) -> bool { self.samples >= 5 * self.period }
}

// then add one line to registry() in src/data/udwf.rs:
("atr", |p| Box::new(Atr::new(p))),
```

That is the whole recipe. The single entry registers both forms, so
`atr(high, 14)` works in SQL and `Atr::update` works in the live loop — **the
same code**, not two implementations that agree today.

> The design called for a `register_indicator!` macro over `inventory`. The
> real mechanism is a hand-edited `registry()` returning
> `Vec<(&str, IndicatorBuilder)>`, where `IndicatorBuilder` is a plain
> `fn(usize) -> Box<dyn Indicator>` function pointer. Using a function pointer
> rather than a generic parameter is what lets one non-generic `IncrementalUdwf`
> serve every indicator, keeping the registry a single `Vec`.
>
> `inventory` is not a dependency. Currently registered: `sma`, `ema`.

**Tests:** the registry test covers you automatically — it iterates `registry()`
and asserts UDWF output equals incremental output, **bit-for-bit** (not within a
tolerance), over real bars across periods 5/14/20/50. A new indicator cannot
ship untested.

The SQL signature is fixed: `Signature::exact([Float64, Int64])`, i.e.
`sma(close, 20)`. The period must be an integer *literal* — a non-literal
silently falls back to 14.

Two things to get right:

- **`reset()` must fully reset.** The UDWF calls it at every `PARTITION BY`
  boundary; the live struct never crosses one. A partial reset diverges across
  symbols only.
- **`is_converged()` is not "has a value."** Recursive indicators (EMA, Wilder's
  RSI, ATR) carry seed bias for roughly `5 × period`. Returning `true` too early
  means the first crossovers are noise, in backtest and live alike.

## Add a risk check

```rust
pub struct MaxLeverage { cap: Decimal }

impl RiskCheck for MaxLeverage {
    fn applies(&self, reducing: bool) -> bool { !reducing }   // skip de-risking orders
    fn check(&self, o: &Order, s: &ProvisionalState) -> Verdict {
        if s.leverage_after(o) > self.cap {
            Verdict::Reject(StatusCode::RISK_MAX_LEVERAGE)
        } else { Verdict::Allow }
    }
}

inventory::submit! { RiskPlugin { name: "max_leverage", build: MaxLeverage::from_config } }
```

1. Implement `RiskCheck`. **`applies(reducing)` is not optional** — a check that
   blocks exposure-*reducing* orders will block `flatten` during an incident.
2. Add the status code to [status-codes.md](../../reference/status-codes.md) with its severity,
   retryability, and halt policy. A code without a `StatusSpec` has no alerting
   behavior.
3. Register it.

**What you cannot do:** remove or replace a mandatory check. The prelude — kill
switch, daily loss, global concentration, sleeve cap, spot clamp, order state
machine — is compiled in, and `disable_plugin` refuses `kind: RiskCheck`. Plugin
checks *append*.

**Verdicts are one-directional.** `Verdict::Reduce` must be monotonically
non-increasing and never sign-flipping. A check that could *raise* an order size
would put sizing back in a plugin, and unbypassable sizing is the design's
central claim.

## Add a job

> **Real (M7).** The `Job` trait, a registry that runs each job on its own task
> with progress, and the `PARTIAL`-vs-`SUCCEEDED` distinction all exist in
> `src/server/jobs/`; `backfill`, `verify`, `reconcile`, `backtest`, `sweep`,
> `compare`, and `parity` ship. One gap
> from the recipe below: jobs are reachable at `POST /jobs` **only** (no CLI verb
> yet).

```rust
#[async_trait]
impl Job for ExportJob {
    fn kind(&self) -> &str { "export" }
    async fn run(&self, p: Params, ctx: JobCtx) -> Result<Value> {
        ctx.progress(0.0, "starting");
        // … ctx.progress(0.5, "halfway") …
        Ok(json!({ "rows": n }))
    }
}
```

1. Implement `Job` with a typed params schema.
2. **Report progress.** Anything that can run for more than a few seconds must
   drive the progress bar, or the CLI looks hung.
3. **Return `PARTIAL`, not `SUCCEEDED`, when the result is incomplete.** A
   backfill that silently returns four years when asked for five is how you
   backtest a range you do not have.
4. Register. It becomes available at `POST /jobs {type:"export"}` — no route to
   add. (A CLI job verb is designed but not yet built.)

## Add a notifier

```rust
#[async_trait]
impl Notifier for Discord {
    async fn send(&self, n: &Notification) -> Result<()> { /* … */ }
}
```

Route by **severity from the status code**, never by string matching:
`VENUE.UNAVAILABLE` is retryable and should stay quiet; `RISK.DAILY_LOSS_HALT`
is `Critical` and should reach your phone. That policy lives in the code's
`StatusSpec`, so a notifier just honors it.

Notifier failures must never block the event loop — send on a bounded queue and
drop with a warning if it fills.

## Add a signal source

```rust
#[async_trait]
impl SignalSource for FundingRate {
    fn signals(&self) -> Vec<SignalSpec> { vec![SignalSpec::float("funding_rate")] }
    async fn stream(&self) -> BoxStream<'static, SignalValue> { /* … */ }
}
```

1. Declare `SignalSpec`s — name, type, cadence, freshness budget.
2. Stream values carrying **both** timestamps:

   | Field | Meaning |
   |---|---|
   | `ts_event` | what the value refers to |
   | `ts_available` | when it could actually have been known |

   Backtests filter on `ts_available`. A figure for Monday published Wednesday
   must not be visible on Monday — this is lookahead through a side channel, and
   it produces excellent backtests with no live performance.
3. **Persist every value to the Parquet catalog.** A signal without history
   makes every bot that subscribes to it unbacktestable, *permanently* — history
   accrues only forward.

> Start recording a signal before you have a bot that needs it. A
> `SignalSource` running for six months costs nothing and is the difference
> between being able to test an idea and not.

## Add a control transport

```rust
#[async_trait]
impl ControlTransport for NngTransport {
    async fn serve(&self, h: Arc<CommandHandler>) -> Result<()> { /* … */ }
}
```

A transport **moves bytes only**. It hands the handler an
`AuthenticatedEnvelope` carrying a verified principal; the handler refuses an
unauthenticated envelope regardless of transport. A transport cannot grant
access, because a plugin that could remove authentication would be a plugin that
removes an invariant.

## Checklist for any new port

If you find yourself wanting a *new* extension point rather than a new plugin,
check it against these before adding it:

- [ ] Does it touch the outside world? (If it enforces an invariant, it belongs
      in the core instead.)
- [ ] Are there **two** real implementations, or is one being invented to
      justify the trait? v1's `MarketData` had two implementors and one was
      never called.
- [ ] Can a plugin using it weaken risk, determinism, or the audit log? If yes,
      the boundary is in the wrong place.
- [ ] Does it need capability declaration so `validate` can reject bad configs
      at submission rather than at runtime?
