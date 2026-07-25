//! Drives a supervisor from one live feed.
//!
//! **One subscription, fanned out inside the process.** N bots on the same
//! instrument cost exactly one websocket connection — opening one per bot
//! would burn venue rate limits receiving identical data, and would give each
//! bot a slightly different view of the market after any reconnect.

use std::sync::{Arc, Mutex};

use rust_decimal::Decimal;
use tokio::sync::mpsc;

use crate::backtest::Metrics;
use crate::core::event::{Side, Tick};
use crate::core::signal::SignalValue;
use crate::core::FxRates;
use crate::core::{Bar, Error, Price, Result, Symbol, Timeframe, Venue};
use crate::data::aggregate::aggregate;
use crate::data::SignalStore;
use crate::engine::clock::{Clock, LiveClock};
use crate::engine::{BrokerRouter, FillConfig, PaperBroker, Portfolio};
use crate::plugins::ingress::signal_source::SignalSource;
use crate::server::runs::{DecisionPoint, EquityPoint, RunArtifact, RunFill, RunKind, RunStore};
use crate::server::supervisor::Supervisor;
use crate::store::{EventStore, Projection, Record};

/// Accumulates a live session into the same run-artifact SHAPE a backtest and a
/// paper session produce, and rewrites it each bar so the dashboard shows the
/// session as it unfolds — "watching live" and "reviewing a backtest" are one
/// screen pointed at a different run.
///
/// Marks a portfolio to market at every bar close, producing the same
/// artifact-shaped curve/fills/metrics (`Metrics::compute`) the dashboard renders
/// for any run. The NUMBERS are not directly comparable to a backtest of the same
/// strategy, though: the two real-time loops (this recorder and CLI `paper`)
/// decide and **fill at the same bar's close** — acting on the just-closed bar
/// at ~its price is not look-ahead in real time — whereas the backtest defers
/// and fills at the **next bar's open**, the first price genuinely available
/// after the decision in HISTORICAL replay. So a live/paper-vs-backtest
/// `compare` reports the close→next-open move as slippage by design;
/// `verify-parity` diffs decision targets only and is timing-independent. See
/// docs/concepts/architecture/parity.md. Rewriting the whole artifact per
/// bar is O(bars) and fine for the sessions a single-process supervisor runs; a
/// very long session would want an append path, noted for later.
struct LiveRecorder {
    store: RunStore,
    id: String,
    symbol: String,
    timeframe: String,
    created: chrono::DateTime<chrono::Utc>,
    folio: Portfolio,
    equity_curve: Vec<Decimal>,
    equity: Vec<EquityPoint>,
    fills: Vec<RunFill>,
    decisions: Vec<DecisionPoint>,
    trades: usize,
    round_trips: usize,
    wins: usize,
    /// Equity at the entry of each instrument's currently-open round trip, so a
    /// win is scored against the trip's own entry — matching the backtest —
    /// rather than the run's starting cash.
    entry_equity: std::collections::HashMap<Symbol, Decimal>,
    bars_in_market: usize,
    fees: Decimal,
    periods_per_year: f64,
    /// FX table for valuing the account in its base currency. Seeded with the
    /// USD-pegged stablecoins (`USDT`, `USDC`) at 1:1 to USD, so `*-USD`,
    /// `*-USDT`, and `*-USDC` books (every USD-denominated Coinbase product)
    /// value correctly with no rate feed. A held position in a genuinely foreign
    /// quote (`EUR`, `GBP`, `ETH-BTC`) makes `marked_equity` `None`, and the loop
    /// halts rather than gate on a wrong number.
    fx: FxRates,
    /// Pinged after each write so `GET /events` subscribers refetch. `None`
    /// when the session is not served over HTTP (nothing to notify).
    events: Option<tokio::sync::broadcast::Sender<String>>,
    /// Minimum wall-clock gap between two full-artifact writes. Rewriting the
    /// whole (growing) artifact every bar is O(bars) per bar — O(bars²) over a
    /// session. Throttling by WALL CLOCK bounds the write amplification by real
    /// time, not bar count: a real-time live session (bars ≥ this interval apart)
    /// still persists every bar with zero staleness, while a fast replay or a
    /// sub-second-bar burst is capped to one write per interval. The in-memory
    /// state is always authoritative; a throttled bar's data is written by the
    /// next due persist or the session-end flush (`persist(true)`).
    persist_interval: std::time::Duration,
    /// When the header was last (re)written, for the throttle above.
    last_persisted: Option<std::time::Instant>,
    /// Whether the initial full artifact has been written (sidecars + header). The
    /// first persist writes it in full so the run is discoverable; later persists
    /// only APPEND the new rows.
    wrote_once: bool,
    /// How many rows of each growing array are already on disk, so a persist
    /// appends only the tail (`self.equity[persisted_equity..]`, etc.).
    persisted_equity: usize,
    persisted_fills: usize,
    persisted_decisions: usize,
}

impl LiveRecorder {
    fn new(
        store: RunStore,
        symbol: &Symbol,
        tf: Timeframe,
        starting: Decimal,
        created: chrono::DateTime<chrono::Utc>,
        events: Option<tokio::sync::broadcast::Sender<String>>,
    ) -> Self {
        let id = format!(
            "live_{}_{}",
            symbol.as_str().to_lowercase().replace('-', ""),
            created.format("%Y%m%dT%H%M%S")
        );
        LiveRecorder {
            store,
            id,
            symbol: symbol.as_str().to_string(),
            timeframe: tf.as_str().to_string(),
            created,
            folio: Portfolio::new(starting),
            equity_curve: Vec::new(),
            equity: Vec::new(),
            fills: Vec::new(),
            decisions: Vec::new(),
            trades: 0,
            round_trips: 0,
            wins: 0,
            entry_equity: std::collections::HashMap::new(),
            bars_in_market: 0,
            fees: Decimal::ZERO,
            // Seconds in a Julian year over the bar length — the backtest's
            // annualiser, so the live Sharpe is computed identically.
            periods_per_year: 31_557_600.0 / tf.seconds() as f64,
            fx: FxRates::with_usd_pegged(),
            events,
            // 1s: shorter than any real bar close (1m+), so a live session persists
            // every bar; long enough to cap a fast replay's write amplification.
            persist_interval: std::time::Duration::from_secs(1),
            last_persisted: None,
            wrote_once: false,
            persisted_equity: 0,
            persisted_fills: 0,
            persisted_decisions: 0,
        }
    }

    /// The account's mark-to-market equity at `price`, valued in the base
    /// currency — cash plus every held position at that mark. Fed to the
    /// supervisor each bar so the risk gate sees live equity instead of a frozen
    /// construction value.
    ///
    /// `None` when a held position's quote currency has no rate in [`Self::fx`]
    /// — a mark that cannot be valued. The caller must NOT gate on a substitute:
    /// it halts. For a base-quoted book (all `*-USD` today) this is always
    /// `Some` and equals the 1:1 `equity()`.
    fn marked_equity(&self, price: Price) -> Option<Decimal> {
        self.folio.equity_in(|_| price, &self.fx)
    }

    /// Fold a single fill into the account book and the recorded fills list —
    /// the accounting shared by the bar path ([`on_bar`]) and the between-bars
    /// signal path ([`on_signal_fills`]). Round-trip/win detection is the
    /// caller's job, since it marks against a different price (bar close vs last
    /// trade).
    fn fold_fill(&mut self, fill: &crate::core::event::Fill) {
        use rust_decimal::prelude::ToPrimitive;
        self.folio.apply(fill);
        self.trades += 1;
        self.fees += fill.fee.0;
        self.fills.push(RunFill {
            ts: fill.ts,
            side: match fill.side {
                crate::core::event::Side::Buy => "buy".into(),
                crate::core::event::Side::Sell => "sell".into(),
            },
            qty: fill.qty.0.to_f64().unwrap_or(0.0),
            price: fill.price.0.to_f64().unwrap_or(0.0),
            fee: fill.fee.0.to_f64().unwrap_or(0.0),
        });
    }

    /// Fold a fill AND update round-trip / win accounting the way the backtest
    /// does, so live and paper metrics match a replay of the same fills:
    ///
    /// - A round trip completes on a return to flat **or a sign flip** (a single
    ///   fill carrying +2 → −2 closes the long and opens a short); counting only
    ///   zero-crossings undercounts trips for any short-capable strategy.
    /// - A win compares the closing equity to the trip's **entry** equity, not
    ///   the run's starting cash — otherwise a profitable trip taken while the
    ///   account is underwater is scored a loss.
    ///
    /// Equity is marked at `mark` (the fill's execution price), mirroring the
    /// backtest's use of the fill bar's open. Mirrors `src/backtest/mod.rs`.
    fn fold_fill_scored(&mut self, fill: &crate::core::event::Fill, mark: Price) {
        let before = self.folio.position(&fill.symbol).qty;
        let was_flat = before.is_zero();
        self.fold_fill(fill);
        let after = self.folio.position(&fill.symbol).qty;

        let flipped =
            !was_flat && !after.is_zero() && (after > Decimal::ZERO) != (before > Decimal::ZERO);
        let closed = !was_flat && after.is_zero();
        if closed || flipped {
            self.round_trips += 1;
            if let Some(entry) = self.entry_equity.remove(&fill.symbol) {
                if self.folio.equity(|_| mark) > entry {
                    self.wins += 1;
                }
            }
        }
        // Anchor entry equity for a newly-opened leg: opening from flat, the new
        // leg of a flip, or when otherwise unanchored.
        if !after.is_zero()
            && (was_flat || flipped || !self.entry_equity.contains_key(&fill.symbol))
        {
            self.entry_equity
                .insert(fill.symbol.clone(), self.folio.equity(|_| mark));
        }
    }

    /// Fold signal-driven fills into the account book. Signals arrive *between*
    /// bars at the last trade price, so these fills must reach the folio, the
    /// recorded fills list, and the trade/round-trip counters — otherwise the
    /// recorded run diverges from a replay and `marked_equity` (fed to the risk
    /// gate) omits the signal-driven position. No equity/decision point is
    /// emitted: those track *closed bars*, and the next `on_bar` marks the now
    /// signal-inclusive folio to the bar close. Persists so a dashboard sees the
    /// fill immediately.
    fn on_signal_fills(&mut self, outcome: &BarOutcome, price: Price) -> Result<()> {
        if outcome.fills.is_empty() {
            return Ok(());
        }
        for fill in &outcome.fills {
            self.fold_fill_scored(fill, price);
        }
        self.persist(false)
    }

    /// Fold one closed bar into the session and persist the updated artifact.
    ///
    /// `net_target` is the portfolio-level target across bots — the sum of each
    /// bot's latest target — recorded as the decision overlay.
    fn on_bar(&mut self, bar: &Bar, outcome: &BarOutcome, net_target: f64) -> Result<()> {
        use rust_decimal::prelude::ToPrimitive;

        for fill in &outcome.fills {
            // Mark round-trip wins at the fill's execution price, as the backtest
            // marks at the fill bar's open.
            self.fold_fill_scored(fill, fill.price);
        }

        let eq = self.folio.equity(|_| bar.close);
        self.equity_curve.push(eq);
        self.equity.push(EquityPoint {
            ts: bar.ts_close,
            equity: eq.to_f64().unwrap_or(0.0),
        });
        if !self.folio.position(&bar.symbol).qty.is_zero() {
            self.bars_in_market += 1;
        }
        self.decisions.push(DecisionPoint {
            ts: bar.ts_close,
            target: net_target,
        });

        self.persist(false)
    }

    /// Recompute metrics from the current session state and write the artifact,
    /// then ping any dashboards. Shared by every path that mutates the session.
    ///
    /// The growing history rows are APPENDED to the run's sidecars every call
    /// (O(new)) so a watching dashboard sees fresh history without the whole
    /// artifact being rewritten. Only the small header (summary + metrics — and
    /// metrics is O(bars) to *compute*) is throttled by [`Self::persist_interval`];
    /// `force` bypasses that throttle for the session-end flush so the final
    /// metrics are exact. The first persist writes the full artifact so the run is
    /// discoverable from the first bar.
    fn persist(&mut self, force: bool) -> Result<()> {
        if !self.wrote_once {
            // First write: the full artifact (sidecars + header), establishing the
            // run on disk. Cheap — only what has accrued so far (usually one bar).
            let metrics = self.metrics();
            let artifact = RunArtifact::from_session(
                &self.id,
                RunKind::Live,
                &self.symbol,
                &self.timeframe,
                self.created,
                self.equity.clone(),
                self.fills.clone(),
                self.decisions.clone(),
                &metrics,
            );
            self.store.write(&artifact)?;
            self.wrote_once = true;
            self.mark_persisted();
            self.last_persisted = Some(std::time::Instant::now());
            self.ping();
            return Ok(());
        }

        // Append only the new tail of each array — O(new), the point of the split.
        self.store.append_rows(
            &self.id,
            &self.equity[self.persisted_equity..],
            &self.fills[self.persisted_fills..],
            &self.decisions[self.persisted_decisions..],
        )?;
        self.mark_persisted();

        // Rewrite the header (recomputed metrics) — throttled, since metrics is
        // O(bars) to compute. `force` (session end) always writes exact metrics.
        let now = std::time::Instant::now();
        let due = force
            || self
                .last_persisted
                .is_none_or(|last| now.duration_since(last) >= self.persist_interval);
        if !due {
            return Ok(());
        }
        self.last_persisted = Some(now);
        let metrics = self.metrics();
        // The header needs only summary + metrics; pass empty vecs to avoid an
        // O(bars) clone of the full history (`write_header` ignores the arrays).
        let header = RunArtifact::from_session(
            &self.id,
            RunKind::Live,
            &self.symbol,
            &self.timeframe,
            self.created,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &metrics,
        );
        self.store.write_header(&header)?;
        self.ping();
        Ok(())
    }

    /// Recompute the run metrics from the current session state.
    fn metrics(&self) -> Metrics {
        Metrics::compute(
            &self.equity_curve,
            self.trades,
            self.round_trips,
            self.wins,
            self.fees,
            self.bars_in_market,
            self.periods_per_year,
        )
    }

    /// Record that every accrued row is now on disk.
    fn mark_persisted(&mut self) {
        self.persisted_equity = self.equity.len();
        self.persisted_fills = self.fills.len();
        self.persisted_decisions = self.decisions.len();
    }

    /// Ping any dashboards watching. A send error means no subscribers — the
    /// common case for a headless server — and is not a failure: the artifact is
    /// already on disk, so a dashboard that connects later still sees it.
    fn ping(&self) {
        if let Some(tx) = &self.events {
            let _ = tx.send(format!(r#"{{"run":"{}","kind":"live"}}"#, self.id));
        }
    }
}

/// What one closed bar produced.
#[derive(Debug, Default, PartialEq)]
pub struct BarOutcome {
    pub filled: Vec<(String, Decimal)>,
    pub rejected: Vec<(String, &'static str)>,
    /// The full fills, with price and fee — what a live run records and what
    /// `filled` (bot + signed qty) summarizes.
    pub fills: Vec<crate::core::event::Fill>,
    /// Signals bots published this bar, already persisted (if a store was
    /// given) and observed forward. Surfaced for logging and tests.
    pub published: Vec<SignalValue>,
    /// A bot whose order failed to submit this bar/signal (venue error, not a
    /// risk rejection — see `rejected` for those). Every order in the batch is
    /// still attempted regardless of an earlier failure — one bot's broken
    /// venue must never silently starve a later-sorted bot's independent order
    /// (see `dispatch_orders`) — so this can hold more than one entry per bar.
    pub dispatch_errors: Vec<(String, String)>,
}

/// Feed one closed bar to every bot, then execute what risk allowed.
///
/// Split out from the async loop so it is testable without a network: the
/// interesting logic is here, and the loop below is only plumbing.
///
/// `signals`, when present, is where bot publications are **recorded forward**:
/// a bot-published signal accrues history on exactly the same Parquet path as a
/// venue's, so a bot subscribing to it later can be backtested. Recording
/// happens before fills are applied — the publication is a fact about the bar,
/// independent of whether any resulting order filled.
pub fn drive_bar(
    supervisor: &mut Supervisor,
    router: &mut BrokerRouter,
    bar: &crate::core::Bar,
    now: chrono::DateTime<chrono::Utc>,
    signals: Option<&SignalStore>,
) -> Result<BarOutcome> {
    let tick = supervisor.on_bar(bar);

    if let Some(store) = signals {
        if !tick.published.is_empty() {
            store.write(&tick.published)?;
        }
    }

    let mut outcome = BarOutcome {
        rejected: tick.rejections,
        published: tick.published,
        ..Default::default()
    };

    dispatch_orders(
        supervisor,
        router,
        tick.orders,
        bar.close,
        now,
        &mut outcome,
    );
    Ok(outcome)
}

/// Submit each allowed order to its venue and apply the fill to the bot.
///
/// Routed by the order's venue: an unconfigured venue ERRORS rather than
/// silently dropping, because a dropped order is indistinguishable from a
/// strategy that chose not to trade. Shared by the bar and signal paths so both
/// execute identically.
///
/// Does not propagate a submit failure via `Result` — a prior order in the same
/// batch may have already filled and been applied to the bot's live position
/// via `supervisor.apply_fill` before a later order fails; bailing with `?`
/// would discard the whole `BarOutcome` at the caller, losing the record of a
/// fill that genuinely happened (never folded into equity, never appended to
/// the durable log) while the position mutation itself stands. Instead, a
/// failure is recorded in `outcome.dispatch_errors` and dispatch CONTINUES to
/// the next order rather than stopping the batch: bots are sorted and
/// dispatched in a fixed, deterministic order every bar (alphabetically by
/// name), so stopping at the first failure would silently starve every
/// later-sorted bot's order, every single bar, for as long as one bot stays
/// broken — the exact "a dropped order is indistinguishable from a strategy
/// that chose not to trade" failure mode this module exists to prevent. Each
/// order is independent (a different bot, often a different venue), so one
/// order's failure says nothing about whether the next would also fail.
fn dispatch_orders(
    supervisor: &mut Supervisor,
    router: &mut BrokerRouter,
    orders: Vec<(String, crate::engine::Order)>,
    price: crate::core::Price,
    now: chrono::DateTime<chrono::Utc>,
    outcome: &mut BarOutcome,
) {
    for (bot, order) in orders {
        let fill = match router.submit(&order, price, now) {
            Ok(fill) => fill,
            Err(e) => {
                tracing::error!(bot = %bot, "order submit failed: {e}");
                outcome.dispatch_errors.push((bot, e.to_string()));
                continue;
            }
        };
        let signed = match fill.side {
            crate::core::event::Side::Buy => fill.qty.0,
            crate::core::event::Side::Sell => -fill.qty.0,
        };
        supervisor.apply_fill(&bot, signed);
        outcome.filled.push((bot, signed));
        outcome.fills.push(fill);
    }
}

/// Poll external signal sources, react to each value, and record it.
///
/// The signal analogue of [`drive_bar`]: for every value a source produced, the
/// supervisor's `on_signal` fires each subscribed bot's immediate-reaction
/// handler, and any resulting orders are dispatched at `price` (the last known
/// price — a signal arrives between bars, so there is no bar close to use).
/// Accepted values are recorded forward; a value the supervisor refuses —
/// unregistered name, wrong type — is logged and dropped, so the history store
/// never holds a signal no bot could read.
///
/// Called before the bars are driven, so a value that arrived since the last
/// tick is both acted on immediately and in the book for the next `on_bar`.
pub fn drive_signals(
    supervisor: &mut Supervisor,
    router: &mut BrokerRouter,
    sources: &mut [Box<dyn SignalSource>],
    price: crate::core::Price,
    signals: Option<&SignalStore>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<BarOutcome> {
    let mut produced: Vec<SignalValue> = Vec::new();
    for source in sources.iter_mut() {
        match source.poll(now) {
            Ok(values) => produced.extend(values),
            Err(e) => tracing::warn!(source = source.name(), "signal source poll failed: {e}"),
        }
    }

    let mut outcome = BarOutcome::default();
    let mut accepted = Vec::with_capacity(produced.len());
    for value in produced {
        if let Err(e) = supervisor.validate_signal(&value) {
            tracing::warn!(signal = %value.name, "{}: dropping source signal", e.code());
            continue;
        }
        // on_signal observes the value and fires the immediate handlers.
        let tick = supervisor.on_signal(&value, price);
        outcome.rejected.extend(tick.rejections);
        dispatch_orders(supervisor, router, tick.orders, price, now, &mut outcome);
        accepted.push(value);
    }

    if let Some(store) = signals {
        if !accepted.is_empty() {
            // Signal HISTORY is a best-effort, non-money-path side effect. Its
            // write happens AFTER on_signal/dispatch have already applied fills to
            // the supervisor position (line ~516-518), so propagating this error
            // with `?` would make the caller discard the whole outcome — stranding
            // those already-applied fills out of the recorder AND the durable
            // money-path log, diverging recorded equity and log-replay from the
            // true position for the rest of the session. Log and carry on: the
            // money path (the returned outcome) must survive a signal-store
            // failure. (drive_bar writes BEFORE dispatch, so it can abort cleanly;
            // this path cannot, so it must not abort at all.)
            if let Err(e) = store.write(&accepted) {
                tracing::error!("signal history write failed (fills already applied): {e}");
            }
        }
    }
    Ok(outcome)
}

/// Mark-to-market equity for the risk gate, with a fail-safe on an unvaluable
/// mark.
///
/// Returns the recorder's base-currency equity when it can be valued. When it
/// cannot — a held position's quote currency has no FX rate, so
/// [`LiveRecorder::marked_equity`] is `None` — the account cannot be gated on a
/// real number. A mark you cannot value must not trade, so this engages the kill
/// switch (halting opens; flattens still pass) and returns the last known equity
/// so the day-anchor and order-rate windows keep rolling. With no recorder, the
/// supervisor's current equity is used unchanged.
fn marked_or_halt(sup: &mut Supervisor, recorder: Option<&LiveRecorder>, price: Price) -> Decimal {
    match recorder.map(|rec| rec.marked_equity(price)) {
        Some(Some(eq)) => eq,
        Some(None) => {
            if !sup.kill_switch {
                tracing::error!(
                    "RISK.UNVALUABLE_MARK: account cannot be valued at the current mark \
                     (missing FX rate) — engaging kill switch"
                );
                sup.kill_switch = true;
                // Page it: this Critical halt arises here, not in the gate-reject
                // path, so without this the notifier never sees it (a flat/idle
                // account produces no rejection to carry the alert).
                sup.alert(
                    "RISK.UNVALUABLE_MARK",
                    "account cannot be valued at the current mark (missing FX rate) \
                     — kill switch engaged",
                );
            }
            sup.equity
        }
        None => sup.equity,
    }
}

/// Append a bar/signal outcome's money-path events to the durable log.
///
/// Records each fill as an `OrderSubmitted` + `OrderFilled` pair sharing a minted
/// client-order id, and each gate rejection as an `OrderRejected`, attributed to
/// the originating bot. NOTE: this appends *after* the (paper) fill, not before
/// dispatch — the append-before-dispatch crash-safety ordering is only meaningful
/// for a real broker (a network order that could outlive a crash) and lands with
/// Phase 5. An append failure is logged loudly (the durable log is then
/// incomplete) but does not abort the already-executed paper session.
///
/// The submit + fill appends are two separate commits, not one atomic write, so a
/// mid-pair failure diverges the log from the engine until the next restart's boot
/// reconciliation resets it — tolerable for paper (which re-establishes positions
/// each session) but a real corruption source once the log is the reconciliation
/// truth (Phase 5), where these need a single atomic (batched) append.
async fn record_money_path(
    store: &dyn EventStore,
    outcome: &BarOutcome,
    ts: chrono::DateTime<chrono::Utc>,
) {
    // `filled` and `fills` are pushed in lockstep by `dispatch_orders`, so index
    // i in one matches i in the other. A `debug_assert_eq!` here would compile out
    // in the release profile actually used for live trading — the exact build
    // where a silent zip-truncation of the durable log matters most — so this is
    // a real runtime check, loud but non-fatal (a desync log entry is better than
    // a crashed live session).
    if outcome.filled.len() != outcome.fills.len() {
        tracing::error!(
            filled = outcome.filled.len(),
            fills = outcome.fills.len(),
            "filled/fills desynced — durable log will be incomplete for this bar/signal"
        );
    }
    for ((bot, _signed), fill) in outcome.filled.iter().zip(&outcome.fills) {
        let coid = format!("co_{}", uuid::Uuid::new_v4());
        let side = match fill.side {
            Side::Buy => "Buy",
            Side::Sell => "Sell",
        };
        let submitted = Record::OrderSubmitted {
            client_order_id: coid.clone(),
            symbol: fill.symbol.as_str().to_string(),
            side: side.to_string(),
            qty: fill.qty.0.to_string(),
        };
        let filled = Record::OrderFilled {
            client_order_id: coid,
            symbol: fill.symbol.as_str().to_string(),
            side: side.to_string(),
            qty: fill.qty.0.to_string(),
            price: fill.price.0.to_string(),
            fee: fill.fee.0.to_string(),
        };
        for rec in [&submitted, &filled] {
            if let Err(e) = store.append(ts, Some(bot), rec).await {
                tracing::error!(bot = %bot, "event store: append failed, durable log now incomplete: {e}");
            }
        }
    }
    for (bot, code) in &outcome.rejected {
        let rejected = Record::OrderRejected {
            client_order_id: format!("co_{}", uuid::Uuid::new_v4()),
            code: code.to_string(),
            // The bot is the append attribution (`Some(bot)` below); `reason` is
            // the human label for the rejection, not a second copy of the bot id.
            // The specific code is in `code`; this is its category.
            reason: "risk gate rejection".to_string(),
        };
        if let Err(e) = store.append(ts, Some(bot), &rejected).await {
            tracing::error!(bot = %bot, "event store: rejection append failed: {e}");
        }
    }
}

/// Mirror a bar/signal outcome into InfluxDB as best-effort telemetry: the
/// account numbers, the orders (fills + rejections), and the per-bar money-path
/// metrics. `record` never blocks or fails — a full queue or dead InfluxDB just
/// drops points — so this is safe to call inline on the money path.
///
/// `account` is `Some((equity, net_target))` on the bar path (where the account
/// is marked to market) and `None` on the signal path.
fn emit_telemetry(
    bus: &crate::plugins::egress::influxdb::TelemetryBus,
    outcome: &BarOutcome,
    account: Option<(Decimal, f64)>,
    ts: chrono::DateTime<chrono::Utc>,
) {
    for point in telemetry_points(outcome, account, ts) {
        bus.record(point);
    }
}

/// Build the telemetry points for one outcome — a pure mapping, so it is tested
/// without a bus or a network. Emits an `account` point (bar path only), an
/// `orders` point per fill and per rejection, and a per-bar `metrics` point.
fn telemetry_points(
    outcome: &BarOutcome,
    account: Option<(Decimal, f64)>,
    ts: chrono::DateTime<chrono::Utc>,
) -> Vec<crate::plugins::egress::influxdb::Point> {
    use crate::plugins::egress::influxdb::Point;
    use rust_decimal::prelude::ToPrimitive;

    let f64_of = |d: Decimal| d.to_f64().unwrap_or(f64::NAN);
    let mut points = Vec::new();

    if let Some((equity, net_target)) = account {
        points.push(
            Point::new("account", ts)
                .field_f64("equity", f64_of(equity))
                .field_f64("net_target", net_target),
        );
    }

    // Orders: one point per fill, one per risk rejection. `filled` and `fills`
    // are index-aligned (see record_money_path), so zip pairs bot with fill.
    for ((bot, _signed), fill) in outcome.filled.iter().zip(&outcome.fills) {
        let side = match fill.side {
            Side::Buy => "buy",
            Side::Sell => "sell",
        };
        points.push(
            Point::new("orders", ts)
                .tag("bot", bot.as_str())
                .tag("symbol", fill.symbol.as_str())
                .tag("side", side)
                .tag("event", "filled")
                .field_f64("price", f64_of(fill.price.0))
                .field_f64("qty", f64_of(fill.qty.0))
                .field_f64("fee", f64_of(fill.fee.0)),
        );
    }
    for (bot, code) in &outcome.rejected {
        points.push(
            Point::new("orders", ts)
                .tag("bot", bot.as_str())
                .tag("event", "rejected")
                .tag("code", *code)
                .field_i64("count", 1),
        );
    }

    // Per-bar money-path metrics — the same counts the Prometheus counters track,
    // so the two observability surfaces agree.
    points.push(
        Point::new("metrics", ts)
            .field_i64("fills", outcome.fills.len() as i64)
            .field_i64("rejected", outcome.rejected.len() as i64)
            .field_i64("errors", outcome.dispatch_errors.len() as i64),
    );

    points
}

/// Record the boot reconciliation into the durable log.
///
/// For each non-flat position the replay recovered, append a
/// `PositionAdjusted(-> 0)`: the live engine resumes flat, so without recording
/// the reset a later replay would sum this session's fills onto the previous
/// session's stale position. Paper's honest reconciliation target is flat (a
/// restarted paper session holds no venue position); a real broker (Phase 5)
/// reconciles to the venue's reported position via this same record.
async fn record_boot_reconciliation(
    store: &dyn EventStore,
    recovered: &Projection,
    ts: chrono::DateTime<chrono::Utc>,
) {
    for (sym, qty) in &recovered.positions {
        if *qty == Decimal::ZERO {
            continue;
        }
        let reconcile = Record::PositionAdjusted {
            symbol: sym.clone(),
            from_qty: qty.to_string(),
            to_qty: "0".to_string(),
            reason: "paper session restart: live engine reset to flat".to_string(),
        };
        match store.append(ts, None, &reconcile).await {
            Ok(_) => {
                tracing::warn!(symbol = %sym, from = %qty, "event store: prior position reset to flat on restart")
            }
            Err(e) => tracing::error!("event store: could not record boot reconciliation: {e}"),
        }
    }
}

/// Apply the operator's `[routing]` config to `router`: for each route, resolve
/// the symbol, policy, and eligible venues and register the route. Any bad name
/// is a hard error so a misconfiguration fails the session at startup rather than
/// silently mis-routing (or falling back to the default) at the first order.
///
/// A route whose eligible venues include one with no registered broker is NOT an
/// error here — the router fails over to the next eligible venue at submit time;
/// only an unknown policy name or unparseable symbol/venue is rejected.
fn apply_routing(router: &mut BrokerRouter, cfg: &crate::config::RoutingConfig) -> Result<()> {
    use crate::engine::routing::{RoutingSpec, Weighted, POLICY_NAMES};

    // Configure the `weighted` policy with the operator's per-venue weights (if
    // any) before wiring routes that name it.
    if !cfg.weights.is_empty() {
        let mut weights = std::collections::BTreeMap::new();
        for (name, w) in &cfg.weights {
            let venue: Venue = name.parse().map_err(|_| {
                Error::Other(anyhow::anyhow!(
                    "ROUTING.BAD_VENUE: unknown venue '{name}' in [routing.weights]"
                ))
            })?;
            weights.insert(venue, *w);
        }
        router.set_policy("weighted", Box::new(Weighted::new(weights)));
    }

    let mut seen = std::collections::BTreeSet::new();
    for route in &cfg.route {
        if !POLICY_NAMES.contains(&route.policy.as_str()) {
            return Err(Error::Other(anyhow::anyhow!(
                "ROUTING.UNKNOWN_POLICY: '{}' for {} — known policies: {}",
                route.policy,
                route.symbol,
                POLICY_NAMES.join(", ")
            )));
        }
        let symbol = Symbol::new(&route.symbol).map_err(|e| {
            Error::Other(anyhow::anyhow!(
                "ROUTING.BAD_SYMBOL: '{}' — {e}",
                route.symbol
            ))
        })?;
        // A duplicate symbol would silently overwrite the earlier route
        // (configure_route is a map insert) — reject it loudly, matching this
        // function's contract of failing on any misconfiguration rather than
        // quietly dropping a route the operator wrote.
        if !seen.insert(symbol.clone()) {
            return Err(Error::Other(anyhow::anyhow!(
                "ROUTING.DUPLICATE_SYMBOL: {} appears in more than one [[routing.route]]",
                route.symbol
            )));
        }
        let mut eligible = Vec::with_capacity(route.venues.len());
        for name in &route.venues {
            let venue: Venue = name.parse().map_err(|_| {
                Error::Other(anyhow::anyhow!(
                    "ROUTING.BAD_VENUE: unknown venue '{name}' for {}",
                    route.symbol
                ))
            })?;
            eligible.push(venue);
        }
        if eligible.is_empty() {
            return Err(Error::Other(anyhow::anyhow!(
                "ROUTING.NO_VENUES: route for {} lists no venues",
                route.symbol
            )));
        }
        router.configure_route(
            symbol,
            RoutingSpec {
                policy: route.policy.clone(),
                eligible,
            },
        );
    }
    Ok(())
}

/// Subscribe once and drive the supervisor until the feed closes.
///
/// `signals`, when given, records bot publications forward so their history
/// accrues live — the same store a later backtest reads point-in-time.
/// `sources` are external signal feeds (see [`drive_signals`]); their
/// producers run on their own tasks and hand values over channels drained here.
///
/// `state_store`, when given (`[state].enabled`), is the durable event log: it is
/// replayed and integrity-verified on boot, a boot reconciliation is recorded so
/// the log stays coherent across restarts, and every subsequent fill/rejection is
/// appended (see [`record_money_path`]).
///
/// `routing` is the operator's venue load-balancing config (empty = every order
/// to its own venue); [`apply_routing`] validates and installs it.
/// Accumulates trade ticks into closed bars for the live/paper loop, with two
/// jobs the naive `aggregate(&all_ticks)` cannot do alone:
///
/// 1. **Bound memory.** Once a bar's bucket closes, its ticks are pruned so
///    `aggregate` does not re-run over the whole session (a linear RAM leak and
///    O(n²) CPU otherwise).
/// 2. **Reject stragglers.** Pruning drops closed-bucket ticks and re-bases the
///    emit counter, so de-duplication rests on those ticks being gone. An
///    out-of-order tick for an already-emitted bucket (routine on a websocket
///    reorder or after a reconnect) would otherwise be re-admitted, let
///    `aggregate` re-materialize that closed bucket, and **re-drive an already
///    closed bar** — bots re-deciding on a bogus one-tick OHLC and emitting real
///    duplicate orders/fills. A `watermark` (the last emitted bar's `ts_close`)
///    drops any tick belonging to a bucket at or before it.
struct BarStream {
    tf: Timeframe,
    venue: Venue,
    ticks: Vec<Tick>,
    emitted: usize,
    /// `ts_close` of the last emitted bar. A tick with `ts < watermark` belongs to
    /// an already-closed bucket and is refused.
    watermark: Option<chrono::DateTime<chrono::Utc>>,
}

impl BarStream {
    fn new(tf: Timeframe, venue: Venue) -> Self {
        BarStream {
            tf,
            venue,
            ticks: Vec::new(),
            emitted: 0,
            watermark: None,
        }
    }

    /// Admit a tick, or return `false` if it is an out-of-order straggler for an
    /// already-emitted bucket (the caller must then NOT update last-price or react
    /// to it — it is a stale print for a closed period).
    fn accept(&mut self, tick: &Tick) -> bool {
        if self.watermark.is_some_and(|wm| tick.ts < wm) {
            return false;
        }
        self.ticks.push(tick.clone());
        true
    }

    /// The bars that have closed since the last call (as of `now`), then prune the
    /// now-closed buckets' ticks and advance the watermark. Empty when the newest
    /// bucket is still forming.
    fn drain_closed(&mut self, now: chrono::DateTime<chrono::Utc>) -> Vec<Bar> {
        let bars = aggregate(&self.ticks, self.tf, self.venue, now);
        if bars.len() <= self.emitted {
            return Vec::new();
        }
        let new = bars[self.emitted..].to_vec();
        // A closed bar's ticks are never needed again; drop everything before the
        // last closed bar's end and re-base — the retained ticks form no closed
        // bar yet, so aggregation restarts from zero next call. The watermark then
        // guards those closed buckets against a re-admitted straggler.
        let cutoff = bars.last().expect("non-empty: len > emitted >= 0").ts_close;
        self.ticks.retain(|t| t.ts >= cutoff);
        self.emitted = 0;
        self.watermark = Some(cutoff);
        new
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    state: Arc<Mutex<Supervisor>>,
    last_price: Arc<Mutex<Decimal>>,
    symbol: Symbol,
    tf: Timeframe,
    signals: Option<SignalStore>,
    mut sources: Vec<Box<dyn SignalSource>>,
    runs: Option<RunStore>,
    events: Option<tokio::sync::broadcast::Sender<String>>,
    state_store: Option<Box<dyn EventStore>>,
    routing: crate::config::RoutingConfig,
    telemetry: Option<std::sync::Arc<crate::plugins::egress::influxdb::TelemetryBus>>,
) -> Result<()> {
    let clock = LiveClock;
    let mut router = BrokerRouter::new();
    router.register(
        Venue::Coinbase,
        Box::new(PaperBroker::new(FillConfig::default())),
    );
    // Apply any operator-configured venue load-balancing. Validated here so a bad
    // policy/venue name fails the session at startup, not at the first order.
    apply_routing(&mut router, &routing)?;

    // If a run store was given, record this session as a live run — the same
    // artifact shape a backtest and a paper run write, so it appears in the
    // dashboard beside them and updates as bars close. Each write pings the
    // event bus so a watching dashboard refetches.
    let mut recorder = runs.map(|store| {
        let starting = state.lock().unwrap_or_else(|p| p.into_inner()).equity;
        LiveRecorder::new(store, &symbol, tf, starting, clock.now(), events)
    });

    // Durable event store, when [state].enabled. Replay + integrity-verify any
    // prior log on boot (a corrupt or forked log fails the session loudly rather
    // than trading on unknown state), then record a boot reconciliation so the
    // log stays COHERENT across restarts: the live engine starts flat, and paper's
    // honest reconciliation is "flat" — a restarted paper session holds no venue
    // position — recorded as PositionAdjusted(-> 0) so a later replay reflects the
    // reset instead of summing this session onto the last. A real broker (Phase 5)
    // reconciles to the venue's reported position via this same mechanism, and
    // seeds the running engine from it (the per-bot restore is that step's work).
    if let Some(store) = state_store.as_deref() {
        // NOTE (bounded recovery, deferred to Phase 5): `restore_verified` folds
        // from genesis to PROVE the log, so boot is O(log length) and grows with
        // account age. Nothing writes snapshots yet, so `restore`'s snapshot
        // fast-path is inert. Bounding recovery needs a live projection folded as
        // events are appended + a snapshot cadence + trusting the snapshot on boot
        // (plain `restore`, not `restore_verified`) — a safety/speed policy that
        // pairs with the real-broker recovery (fast crash recovery matters then,
        // not for a rare paper restart of a small log). Kept verified + O(history)
        // deliberately for now: correctness over boot speed on the money path.
        let recovered = Projection::restore_verified(store).await?;
        // Report event count, fills, and how many positions are open — NOT
        // `recovered.cash`: cash accumulates across restarts (the boot
        // reconciliation below zeroes each position but, like every
        // `PositionAdjusted`, leaves the cash that funded it), so a cumulative
        // cash figure is a phantom that would misreport session P&L. Cash is
        // never seeded back into the engine, so this is only a log concern.
        let open_positions = recovered
            .positions
            .values()
            .filter(|q| **q != Decimal::ZERO)
            .count();
        tracing::info!(
            events = recovered.seq,
            filled = recovered.orders_filled,
            open_positions,
            "event store: replayed and integrity-verified the durable log"
        );
        record_boot_reconciliation(store, &recovered, clock.now()).await;
    }

    let (tx, mut rx) = mpsc::channel::<Tick>(4096);
    let feed_symbol = symbol.clone();
    // Reconnect on a dropped socket: a routine venue reset must not end the whole
    // live/paper session (a single Err here would drop `tx` and stop the loop).
    tokio::spawn(async move {
        crate::plugins::ingress::data_source::stream_trades_resilient(
            crate::core::Venue::Coinbase,
            &feed_symbol,
            tx,
        )
        .await;
    });

    let mut stream = BarStream::new(tf, Venue::Coinbase);

    while let Some(tick) = rx.recv().await {
        // Refuse an out-of-order straggler for an already-closed bucket: it must
        // not update last-price, fire the signal path, or (via re-aggregation)
        // re-drive a bar that already closed.
        if !stream.accept(&tick) {
            tracing::debug!(ts = %tick.ts, "dropping out-of-order tick for a closed bar");
            continue;
        }
        *last_price.lock().expect("price lock") = tick.price.0;

        // React to external signals before deciding on bars, so a value that
        // arrived since the last tick is acted on ahead of the next bar and is
        // in the book for the next `on_bar`. Priced at the last trade — a
        // signal arrives between bars, so there is no bar close to size
        // against. NOTE the latency contract this loop shape implies: signals
        // are drained only when a trade print arrives, so in a quiet market or
        // a reconnect window a queued "act now" signal waits for the next
        // trade (tracked as a possible select!-over-channels improvement).
        if !sources.is_empty() {
            let price = crate::core::Price(*last_price.lock().expect("price lock"));
            // Hold the supervisor lock only for the decision, in its own scope, so
            // the guard is structurally gone before the awaits below (the durable
            // append) — a guard alive across an await would make this future
            // non-Send. The recorder fold and append then run lock-free, still
            // before the bar path reads `marked_equity`, so equity/fills/metrics
            // stay in step with what executed (and a replay reproduces this run).
            let outcome = {
                let mut sup = state.lock().unwrap_or_else(|p| p.into_inner());
                // Mark to market unconditionally so the day-anchor and per-second
                // order-rate window roll on time even without a recorder — gating
                // this on the recorder wedged the rate limit for a `runs = None`
                // run (the counter never reset). Use the recorder's marked equity
                // when it exists, else the supervisor's current equity.
                let equity = marked_or_halt(&mut sup, recorder.as_ref(), price);
                sup.mark_to_market(equity, clock.now());
                drive_signals(
                    &mut sup,
                    &mut router,
                    &mut sources,
                    price,
                    signals.as_ref(),
                    clock.now(),
                )
            };
            match outcome {
                Ok(outcome) => {
                    for (bot, qty) in &outcome.filled {
                        tracing::info!(bot = %bot, qty = %qty, "signal fill");
                    }
                    for (bot, e) in &outcome.dispatch_errors {
                        tracing::error!(bot = %bot, error = %e, "order submit failed");
                    }
                    if let Some(rec) = recorder.as_mut() {
                        if let Err(e) = rec.on_signal_fills(&outcome, price) {
                            tracing::warn!("could not record signal fills: {e}");
                        }
                    }
                    if let Some(store) = state_store.as_deref() {
                        record_money_path(store, &outcome, clock.now()).await;
                    }
                    if let Some(bus) = telemetry.as_deref() {
                        emit_telemetry(bus, &outcome, None, clock.now());
                    }
                }
                Err(e) => tracing::error!("signal drive failed: {e}"),
            }
        }

        // Only CLOSED buckets are visible; the in-progress bar is withheld. This
        // also prunes closed-bucket ticks and advances the straggler watermark.
        let bars = stream.drain_closed(clock.now());
        if bars.is_empty() {
            continue;
        }

        for bar in &bars {
            // Drive the bar and read the portfolio-level target in one lock, so
            // the recorded decision reflects the state that produced the fills.
            let (outcome, net_target, equity) = {
                let mut sup = state.lock().unwrap_or_else(|p| p.into_inner());
                // Mark the account to market BEFORE deciding, so the risk gate's
                // daily-loss halt and concentration cap see live equity (not a
                // frozen value), AND so the day-anchor / order-rate window roll on
                // time regardless of the recorder (see the signal path above).
                let equity = marked_or_halt(&mut sup, recorder.as_ref(), bar.close);
                // Mark with WALL time (clock.now()), the same domain the signal
                // path uses — NOT bar.ts_close (event time). Feeding two clocks
                // reset the per-second order-rate window twice per iteration
                // (~2x the intended cap) and flip-flopped the daily-loss day
                // anchor between the wall date and the bar's date. Recording still
                // uses bar.ts_close below; only the risk-window clock is unified.
                sup.mark_to_market(equity, clock.now());
                let outcome = drive_bar(&mut sup, &mut router, bar, clock.now(), signals.as_ref());
                let net_target = sup.bots.iter().filter_map(|b| b.last_target).sum::<f64>();
                (outcome, net_target, equity)
            };

            match outcome {
                Ok(outcome) => {
                    for (bot, qty) in &outcome.filled {
                        tracing::info!(bot = %bot, qty = %qty, price = %bar.close, "fill");
                    }
                    for (bot, code) in &outcome.rejected {
                        tracing::warn!(bot = %bot, code = %code, "order refused");
                    }
                    for (bot, e) in &outcome.dispatch_errors {
                        tracing::error!(bot = %bot, error = %e, "order submit failed");
                    }
                    if let Some(rec) = recorder.as_mut() {
                        if let Err(e) = rec.on_bar(bar, &outcome, net_target) {
                            tracing::warn!("could not record live run: {e}");
                        }
                    }
                    if let Some(store) = state_store.as_deref() {
                        record_money_path(store, &outcome, bar.ts_close).await;
                    }
                    if let Some(bus) = telemetry.as_deref() {
                        emit_telemetry(bus, &outcome, Some((equity, net_target)), bar.ts_close);
                    }
                }
                Err(e) => tracing::error!("bar failed: {e}"),
            }
        }
    }
    // The feed closed. Flush the final artifact unconditionally so the on-disk run
    // is complete even if the last bars fell inside the persist throttle window.
    if let Some(rec) = recorder.as_mut() {
        if let Err(e) = rec.persist(true) {
            tracing::warn!("could not flush the final run artifact: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RouteConfig, RoutingConfig};
    use crate::core::{Bar, Quantity};
    use crate::engine::{FillConfig, Order, SimulatedBroker};
    use crate::script::RhaiBot;
    use crate::server::supervisor::{BotHandle, BotState};
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    fn route(symbol: &str, policy: &str, venues: &[&str]) -> RouteConfig {
        RouteConfig {
            symbol: symbol.into(),
            policy: policy.into(),
            venues: venues.iter().map(|v| v.to_string()).collect(),
        }
    }

    #[test]
    fn telemetry_points_cover_account_orders_and_metrics() {
        use crate::core::event::Fill;
        use crate::plugins::egress::influxdb::encode_batch;
        let ts = Utc.timestamp_opt(1_704_117_600, 0).unwrap();
        let fill = Fill {
            ts,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(2)),
            price: Price(dec!(100)),
            fee: Price(dec!(0.5)),
        };
        let outcome = BarOutcome {
            filled: vec![("btc".into(), dec!(2))],
            rejected: vec![("eth".into(), "RISK.RATE_LIMIT")],
            fills: vec![fill],
            published: vec![],
            dispatch_errors: vec![],
        };
        let points = telemetry_points(&outcome, Some((dec!(10250.5), 1.5)), ts);
        let body = encode_batch(&points).expect("points render");

        // Account numbers, the fill (orders), the rejection (orders, by code), and
        // the per-bar money-path metric counts are all present.
        assert!(
            body.contains("account equity=10250.5,net_target=1.5"),
            "account: {body}"
        );
        assert!(
            body.contains(
                "orders,bot=btc,symbol=BTC-USD,side=buy,event=filled price=100,qty=2,fee=0.5"
            ),
            "fill order: {body}"
        );
        assert!(
            body.contains("orders,bot=eth,event=rejected,code=RISK.RATE_LIMIT count=1i"),
            "rejection order: {body}"
        );
        assert!(
            body.contains("metrics fills=1i,rejected=1i,errors=0i"),
            "metrics: {body}"
        );
    }

    #[test]
    fn telemetry_points_omit_account_on_the_signal_path() {
        // The signal path passes account = None (equity is marked on the bar path).
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let outcome = BarOutcome {
            filled: vec![],
            rejected: vec![],
            fills: vec![],
            published: vec![],
            dispatch_errors: vec![],
        };
        let points = telemetry_points(&outcome, None, ts);
        // No account point; only the always-present per-bar metrics point.
        assert_eq!(points.len(), 1);
    }

    #[test]
    fn apply_routing_rejects_an_unknown_policy() {
        let cfg = RoutingConfig {
            route: vec![route("BTC-USD", "nonsense", &["coinbase"])],
            weights: Default::default(),
        };
        let err = apply_routing(&mut BrokerRouter::new(), &cfg).unwrap_err();
        assert!(err.to_string().contains("ROUTING.UNKNOWN_POLICY"));
    }

    #[test]
    fn apply_routing_rejects_an_unknown_venue() {
        let cfg = RoutingConfig {
            route: vec![route("BTC-USD", "round-robin", &["nope"])],
            weights: Default::default(),
        };
        let err = apply_routing(&mut BrokerRouter::new(), &cfg).unwrap_err();
        assert!(err.to_string().contains("ROUTING.BAD_VENUE"));
    }

    #[test]
    fn apply_routing_rejects_a_duplicate_symbol() {
        let cfg = RoutingConfig {
            route: vec![
                route("BTC-USD", "lowest-cost", &["coinbase", "kraken"]),
                route("BTC-USD", "round-robin", &["coinbase", "kraken"]),
            ],
            weights: Default::default(),
        };
        let err = apply_routing(&mut BrokerRouter::new(), &cfg).unwrap_err();
        assert!(err.to_string().contains("ROUTING.DUPLICATE_SYMBOL"));
    }

    #[test]
    fn apply_routing_rejects_a_bad_weight_venue() {
        let cfg = RoutingConfig {
            route: vec![],
            weights: std::collections::BTreeMap::from([("nope".to_string(), 3)]),
        };
        let err = apply_routing(&mut BrokerRouter::new(), &cfg).unwrap_err();
        assert!(err.to_string().contains("ROUTING.BAD_VENUE"));
    }

    #[test]
    fn apply_routing_wires_a_weighted_route_end_to_end() {
        let mut router = BrokerRouter::new();
        // Coinbase fills at the reference; Kraken 10% higher on a buy, so the fill
        // price reveals which venue took each order.
        router.register(
            Venue::Coinbase,
            Box::new(SimulatedBroker::new(FillConfig {
                fee_bps: 0,
                slippage_bps: 0,
            })),
        );
        router.register(
            Venue::Kraken,
            Box::new(SimulatedBroker::new(FillConfig {
                fee_bps: 0,
                slippage_bps: 1000,
            })),
        );
        let cfg = RoutingConfig {
            route: vec![route("BTC-USD", "weighted", &["coinbase", "kraken"])],
            weights: std::collections::BTreeMap::from([
                ("coinbase".to_string(), 3),
                ("kraken".to_string(), 1),
            ]),
        };
        apply_routing(&mut router, &cfg).unwrap();

        let order = Order {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(1)),
        };
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let kraken_fills = (0..4)
            .map(|_| router.submit(&order, Price(dec!(100)), ts).unwrap().price)
            .filter(|p| *p == Price(dec!(110)))
            .count();
        // A 3:1 weight over four orders routes exactly one to Kraken.
        assert_eq!(kraken_fills, 1);
    }

    const LONG: &str = r#"
        fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                         indicators: #{ a: sma(2) } } }
        fn on_bar(ctx) { 1.0 }
    "#;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    fn bar(close: f64, i: i64) -> Bar {
        let p = Price(Decimal::try_from(close).unwrap());
        Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::H1,
            Utc.timestamp_opt(1_704_117_600 + i * 3600, 0).unwrap(),
            p,
            p,
            p,
            p,
            Quantity(Decimal::ONE),
        )
    }

    /// The live loop prunes `ticks` (retain ts >= last closed bar's end, re-base
    /// `emitted`) so memory and cost stay bounded instead of leaking + going
    /// O(n²). That pruning must not change WHICH bars get emitted: feeding a tick
    /// stream with pruning must yield the exact same bar sequence as never
    /// pruning. This locks the memory fix to behavior parity.
    #[test]
    fn tick_pruning_preserves_the_emitted_bar_sequence() {
        let tf = Timeframe::H1;
        let base = 1_704_117_600i64; // hour-aligned (base % 3600 == 0)
        let tick = |sec: i64, px: f64| Tick {
            ts: Utc.timestamp_opt(base + sec, 0).unwrap(),
            symbol: sym(),
            price: Price(Decimal::try_from(px).unwrap()),
            size: Quantity(Decimal::ONE),
        };
        // Ticks across four hourly buckets; each later bucket's first tick closes
        // the previous one.
        let stream = [
            tick(10, 10.0),
            tick(1800, 20.0),
            tick(3500, 15.0), // bucket 0
            tick(3700, 30.0),
            tick(5000, 25.0), // bucket 1
            tick(7300, 40.0),
            tick(8000, 50.0),  // bucket 2
            tick(10900, 45.0), // bucket 3 (closes bucket 2)
        ];

        // The pruning BarStream must emit the same sequence as a naive
        // aggregate-over-all-history (no prune).
        let pruned = {
            let mut bs = BarStream::new(tf, Venue::Coinbase);
            let mut out = Vec::new();
            for t in &stream {
                assert!(bs.accept(t), "in-order ticks are always accepted");
                out.extend(bs.drain_closed(t.ts));
            }
            out
        };
        let full = {
            let mut ticks = Vec::new();
            let mut emitted = 0;
            let mut out: Vec<Bar> = Vec::new();
            for t in &stream {
                ticks.push(t.clone());
                let bars = aggregate(&ticks, tf, Venue::Coinbase, t.ts);
                out.extend_from_slice(&bars[emitted..]);
                emitted = bars.len();
            }
            out
        };
        assert_eq!(pruned, full, "pruning must emit the identical bar sequence");
        assert_eq!(
            pruned.len(),
            3,
            "buckets 0,1,2 close and emit; bucket 3 still forming"
        );
    }

    #[test]
    fn an_out_of_order_straggler_does_not_re_drive_a_closed_bar() {
        let tf = Timeframe::H1;
        let base = 1_704_117_600i64; // hour-aligned
        let tick = |sec: i64, px: f64| Tick {
            ts: Utc.timestamp_opt(base + sec, 0).unwrap(),
            symbol: sym(),
            price: Price(Decimal::try_from(px).unwrap()),
            size: Quantity(Decimal::ONE),
        };
        let mut bs = BarStream::new(tf, Venue::Coinbase);
        let mut emitted = Vec::new();

        // Bucket 0 fills, then a bucket-1 tick closes it → bar 0 emitted, bucket 0
        // ticks pruned, watermark = 3600.
        for t in [tick(10, 10.0), tick(1800, 20.0), tick(3700, 30.0)] {
            assert!(bs.accept(&t));
            emitted.extend(bs.drain_closed(t.ts));
        }
        assert_eq!(emitted.len(), 1, "bucket 0 closed");

        // A straggler for bucket 0 arrives out of order (a post-reconnect reorder).
        // It MUST be refused — re-admitting it would re-materialize and re-drive
        // the already-closed bucket 0.
        let straggler = tick(1500, 99.0);
        assert!(
            !bs.accept(&straggler),
            "straggler for a closed bucket is refused"
        );
        let re = bs.drain_closed(straggler.ts);
        assert!(re.is_empty(), "no bar is re-emitted for the straggler");
        assert_eq!(emitted.len(), 1, "still exactly one emitted bar, not two");
    }

    fn router_with_sim() -> BrokerRouter {
        let mut r = BrokerRouter::new();
        r.register(
            Venue::Coinbase,
            Box::new(SimulatedBroker::new(FillConfig {
                fee_bps: 0,
                slippage_bps: 0,
            })),
        );
        r
    }

    fn supervisor_with(n: usize, sleeve: Decimal) -> Supervisor {
        let mut s = Supervisor::new(dec!(100000));
        for i in 0..n {
            let name = format!("bot{i}");
            s.add(
                BotHandle::new(
                    name.clone(),
                    sym(),
                    Box::new(RhaiBot::compile(name, LONG).unwrap()),
                ),
                sleeve,
            )
            .unwrap();
        }
        s
    }

    /// **One bar reaches every bot.** This is the shared-subscription property:
    /// N bots on one instrument see identical data from one feed.
    #[test]
    fn one_bar_drives_every_bot() {
        let mut sup = supervisor_with(3, dec!(0.05));
        let mut broker = router_with_sim();

        let mut filled = Vec::new();
        for i in 0..4 {
            let out = drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now(), None).unwrap();
            filled.extend(out.filled);
        }

        let names: Vec<&str> = filled.iter().map(|(n, _)| n.as_str()).collect();
        for expected in ["bot0", "bot1", "bot2"] {
            assert!(
                names.contains(&expected),
                "{expected} never traded: {names:?}"
            );
        }
    }

    /// Fills update the originating bot's book, so per-bot attribution holds.
    #[test]
    fn fills_are_attributed_to_the_bot_that_asked() {
        let mut sup = supervisor_with(2, dec!(0.05));
        let mut broker = router_with_sim();
        for i in 0..4 {
            drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now(), None).unwrap();
        }
        assert!(sup.get("bot0").unwrap().position > Decimal::ZERO);
        assert!(sup.get("bot1").unwrap().position > Decimal::ZERO);
    }

    /// Orders refused by risk are reported, not silently dropped — otherwise
    /// the operator cannot tell a quiet strategy from a blocked one.
    #[test]
    fn refused_orders_are_reported() {
        // Two bots at 40% each: together far past the 30% concentration cap.
        let mut sup = supervisor_with(2, dec!(0.4));
        let mut broker = router_with_sim();

        let mut rejected = Vec::new();
        for i in 0..4 {
            let out = drive_bar(&mut sup, &mut broker, &bar(100.0, i), Utc::now(), None).unwrap();
            rejected.extend(out.rejected);
        }
        assert!(!rejected.is_empty(), "the cap must refuse something");
    }

    /// **Many brokers, one engine.** A venue with no broker registered ERRORS
    /// rather than silently dropping the order — a dropped order is
    /// indistinguishable from a strategy that chose not to trade. The error
    /// surfaces via `outcome.dispatch_errors`, not a bailed-out `Result::Err`,
    /// so a bar/signal outcome is never discarded wholesale (see
    /// `a_dispatch_failure_does_not_discard_prior_fills_in_the_same_batch`).
    #[test]
    fn an_order_for_an_unconfigured_venue_is_refused() {
        let mut sup = supervisor_with(1, dec!(0.05));
        let mut empty = BrokerRouter::new();

        let mut failed = false;
        for i in 0..4 {
            let out = drive_bar(&mut sup, &mut empty, &bar(100.0, i), Utc::now(), None).unwrap();
            if !out.dispatch_errors.is_empty() {
                failed = true;
            }
        }
        assert!(failed, "an unrouted order must surface as a dispatch error");
    }

    /// A later order's dispatch failure must not discard an earlier order's
    /// already-applied fill in the same bar. Regression test for a bug where
    /// `dispatch_orders` propagated the failure with `?`, and the caller's
    /// `Result<BarOutcome>` discarded the WHOLE outcome on `Err` — including
    /// fills already folded into `supervisor.apply_fill` — so a real position
    /// mutation would exist with no corresponding fill ever recorded/folded
    /// into equity or the durable log.
    ///
    /// A bot's own `venue` only drives routing on the flatten path (the normal
    /// decision path routes by the bar's venue, since one process fans one
    /// venue's feed out to every bot on that instrument) — so `broken_bot` is
    /// put in `Flattening` state with a position and a venue nothing is
    /// registered for, which sorts after (name-wise: `ok_bot` < the flatten
    /// group is appended after `running`) the normally-dispatched `ok_bot`.
    #[test]
    fn a_dispatch_failure_does_not_discard_prior_fills_in_the_same_batch() {
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(
            BotHandle::new(
                "ok_bot",
                sym(),
                Box::new(RhaiBot::compile("ok_bot", LONG).unwrap()),
            ),
            dec!(0.05),
        )
        .unwrap();
        sup.add(
            BotHandle::on_venue(
                "zz_broken_bot",
                Venue::Kraken,
                sym(),
                Box::new(RhaiBot::compile("zz_broken_bot", LONG).unwrap()),
            ),
            dec!(0.05),
        )
        .unwrap();
        {
            let broken = sup
                .bots
                .iter_mut()
                .find(|b| b.name == "zz_broken_bot")
                .unwrap();
            broken.state = BotState::Flattening;
            broken.position = dec!(1);
        }

        // Only Coinbase (ok_bot's venue, from the bar) is registered; Kraken
        // (broken_bot's own venue, used on the flatten path) is not, so its
        // close order fails to submit.
        let mut router = router_with_sim();

        // zz_broken_bot's flatten order re-proposes (and fails) every bar since
        // its position is never cleared by a failed dispatch; ok_bot needs a
        // sma(2) warmup bar first. Loop until ok_bot ALSO fills, so both land
        // in the same outcome — the scenario the fix is for.
        let mut out = None;
        for i in 0..4 {
            let o = drive_bar(&mut sup, &mut router, &bar(100.0, i), Utc::now(), None).unwrap();
            if !o.filled.is_empty() {
                out = Some(o);
                break;
            }
        }
        let out = out.expect("ok_bot must fill within 4 bars");

        assert_eq!(
            out.filled
                .iter()
                .map(|(b, _)| b.as_str())
                .collect::<Vec<_>>(),
            vec!["ok_bot"],
            "ok_bot's already-applied fill must survive zz_broken_bot's later failure"
        );
        assert_eq!(out.fills.len(), 1, "filled/fills must stay 1:1");
        assert_eq!(
            out.dispatch_errors
                .iter()
                .map(|(b, _)| b.as_str())
                .collect::<Vec<_>>(),
            vec!["zz_broken_bot"]
        );
        let ok_bot = sup.bots.iter().find(|b| b.name == "ok_bot").unwrap();
        assert_ne!(
            ok_bot.position,
            Decimal::ZERO,
            "ok_bot's position mutation from apply_fill must not be rolled back"
        );
    }

    /// Regression test for a starvation bug found adversarially in the fix
    /// above: `dispatch_orders` used to `break` on the first failure, which —
    /// since bots dispatch in a fixed, deterministic order every bar
    /// (alphabetical) — silently starved EVERY later-sorted bot's order,
    /// every bar, for as long as the earlier bot stayed broken. A bot ordered
    /// after a persistently-failing one must still get its own order
    /// attempted and filled.
    #[test]
    fn a_bot_ordered_after_a_broken_one_still_gets_dispatched() {
        let mut sup = Supervisor::new(dec!(100000));
        // Sorted alphabetically within the flatten group: "aaa_broken" first,
        // "zzz_ok" second — the exact ordering a `break` would starve.
        sup.add(
            BotHandle::on_venue(
                "aaa_broken",
                Venue::Kraken,
                sym(),
                Box::new(RhaiBot::compile("aaa_broken", LONG).unwrap()),
            ),
            dec!(0.05),
        )
        .unwrap();
        sup.add(
            BotHandle::on_venue(
                "zzz_ok",
                Venue::Coinbase,
                sym(),
                Box::new(RhaiBot::compile("zzz_ok", LONG).unwrap()),
            ),
            dec!(0.05),
        )
        .unwrap();
        for (name, position) in [("aaa_broken", dec!(1)), ("zzz_ok", dec!(1))] {
            let bot = sup.bots.iter_mut().find(|b| b.name == name).unwrap();
            bot.state = BotState::Flattening;
            bot.position = position;
        }

        // Only Coinbase (zzz_ok's venue) is registered; Kraken (aaa_broken's
        // venue) is not.
        let mut router = router_with_sim();
        let out = drive_bar(&mut sup, &mut router, &bar(100.0, 0), Utc::now(), None).unwrap();

        assert_eq!(
            out.dispatch_errors
                .iter()
                .map(|(b, _)| b.as_str())
                .collect::<Vec<_>>(),
            vec!["aaa_broken"],
            "the earlier bot's failure must still be recorded"
        );
        assert_eq!(
            out.filled
                .iter()
                .map(|(b, _)| b.as_str())
                .collect::<Vec<_>>(),
            vec!["zzz_ok"],
            "a later bot's independent order must still be attempted and filled, \
             not silently starved by an earlier bot's failure"
        );
    }

    #[test]
    fn a_registered_venue_routes_successfully() {
        let mut sup = supervisor_with(1, dec!(0.05));
        let mut router = router_with_sim();
        let mut filled = 0;
        for i in 0..4 {
            filled += drive_bar(&mut sup, &mut router, &bar(100.0, i), Utc::now(), None)
                .unwrap()
                .filled
                .len();
        }
        assert!(filled > 0);
    }

    #[test]
    fn a_bar_for_another_instrument_is_ignored() {
        let mut sup = supervisor_with(2, dec!(0.05));
        let mut broker = router_with_sim();
        let mut other = bar(100.0, 0);
        other.symbol = Symbol::new("ETH-USD").unwrap();

        let out = drive_bar(&mut sup, &mut broker, &other, Utc::now(), None).unwrap();
        assert_eq!(out, BarOutcome::default());
    }

    // -- signals through the runner ---------------------------------------

    use crate::core::signal::{SignalDatum, SignalName};
    use crate::core::SignalSpec;
    use crate::plugins::ingress::signal_source::SignalSource;
    use chrono::Duration;

    const PUBLISHER: &str = r#"
        fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                         indicators: #{ a: sma(1) },
                         publish: #{ regime: #{ kind: "text", staleness: "6h" } } } }
        fn on_bar(ctx) { ctx.publish("regime", "risk_off"); 1.0 }
    "#;

    /// A source that hands out one value the first time it is polled.
    struct OneShot {
        specs: Vec<SignalSpec>,
        value: Option<SignalValue>,
    }
    impl SignalSource for OneShot {
        fn name(&self) -> &str {
            "oneshot"
        }
        fn signals(&self) -> Vec<SignalSpec> {
            self.specs.clone()
        }
        fn poll(&mut self, _now: chrono::DateTime<Utc>) -> Result<Vec<SignalValue>> {
            Ok(self.value.take().into_iter().collect())
        }
    }

    /// **A bot publication is recorded forward into the signal store**, so a
    /// later backtest can read it point-in-time.
    #[test]
    fn a_bot_publication_is_persisted_to_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());

        let mut sup = Supervisor::new(dec!(100000));
        sup.register_signal_specs(&[SignalSpec::text("regime", Duration::hours(6)).unwrap()])
            .unwrap();
        sup.add(
            BotHandle::new(
                "pub",
                sym(),
                Box::new(RhaiBot::compile("pub", PUBLISHER).unwrap()),
            ),
            dec!(0.05),
        )
        .unwrap();
        let mut broker = router_with_sim();

        let out = drive_bar(
            &mut sup,
            &mut broker,
            &bar(100.0, 0),
            Utc::now(),
            Some(&store),
        )
        .unwrap();
        assert_eq!(out.published.len(), 1);

        let name = SignalName::new("regime").unwrap();
        let stored = store.read(&name).unwrap();
        assert_eq!(stored.len(), 1, "the publication was recorded");
        assert_eq!(stored[0].value, SignalDatum::Text("risk_off".into()));
    }

    /// **An external source's value is observed and recorded.**
    #[test]
    fn ingest_records_and_observes_an_external_signal() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());

        let mut sup = Supervisor::new(dec!(100000));
        sup.register_source_signals(
            "feed",
            &[SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
        )
        .unwrap();

        let name = SignalName::new("funding_rate").unwrap();
        let value = SignalValue::immediate(
            name.clone(),
            bar(100.0, 0).ts_close,
            SignalDatum::Float(0.01),
        )
        .unwrap();
        let mut sources: Vec<Box<dyn SignalSource>> = vec![Box::new(OneShot {
            specs: vec![SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
            value: Some(value),
        })];
        let mut broker = router_with_sim();

        drive_signals(
            &mut sup,
            &mut broker,
            &mut sources,
            Price(dec!(100)),
            Some(&store),
            Utc::now(),
        )
        .unwrap();

        // Observed into the book...
        assert!(sup.peek_signal(&name).is_some(), "value is in the book");
        // ...and recorded forward.
        assert_eq!(store.read(&name).unwrap().len(), 1);
    }

    /// A source producing a signal the supervisor never registered is dropped,
    /// and nothing is written for it.
    #[test]
    fn ingest_drops_an_unregistered_signal() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let mut sup = Supervisor::new(dec!(100000)); // registers nothing

        let name = SignalName::new("funding_rate").unwrap();
        let value = SignalValue::immediate(
            name.clone(),
            bar(100.0, 0).ts_close,
            SignalDatum::Float(0.01),
        )
        .unwrap();
        let mut sources: Vec<Box<dyn SignalSource>> = vec![Box::new(OneShot {
            specs: vec![SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()],
            value: Some(value),
        })];
        let mut broker = router_with_sim();

        drive_signals(
            &mut sup,
            &mut broker,
            &mut sources,
            Price(dec!(100)),
            Some(&store),
            Utc::now(),
        )
        .unwrap();
        assert!(
            sup.peek_signal(&name).is_none(),
            "unregistered value refused"
        );
        assert!(store.read(&name).unwrap().is_empty(), "nothing recorded");
    }

    /// **End to end through the channel adapter.** A producer sends a value over
    /// a channel; `drive_signals` drains the `ChannelSignalSource`, observes it,
    /// and a subscribed bot reads it on the next bar — the exact path a deploy's
    /// HTTP source config produces.
    #[tokio::test]
    async fn a_channel_fed_source_reaches_a_bot_through_the_loop() {
        use crate::plugins::ingress::signal_source::ChannelSignalSource;

        const CONSUMER: &str = r#"
            fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                             indicators: #{ a: sma(1) },
                             subscribe: ["regime"] } }
            fn on_bar(ctx) {
                if ctx.signal("regime") == "risk_off" { 0.0 } else { 1.0 }
            }
        "#;

        let mut sup = Supervisor::new(dec!(100000));
        let spec = SignalSpec::text("regime", Duration::hours(6)).unwrap();
        sup.register_source_signals("feed", std::slice::from_ref(&spec))
            .unwrap();
        sup.add(
            BotHandle::new(
                "con",
                sym(),
                Box::new(RhaiBot::compile("con", CONSUMER).unwrap()),
            ),
            dec!(0.1),
        )
        .unwrap();
        let mut broker = router_with_sim();

        let (chan, tx) = ChannelSignalSource::new("feed", vec![spec], 8);
        let mut sources: Vec<Box<dyn SignalSource>> = vec![Box::new(chan)];

        // The producer publishes risk_off, available at bar 0's close.
        let b0 = bar(100.0, 0);
        tx.send(
            SignalValue::immediate(
                SignalName::new("regime").unwrap(),
                b0.ts_close,
                SignalDatum::Text("risk_off".into()),
            )
            .unwrap(),
        )
        .await
        .unwrap();

        // Bar 0: value ingested but not yet visible (the one-bar lag).
        drive_signals(
            &mut sup,
            &mut broker,
            &mut sources,
            Price(dec!(100)),
            None,
            Utc::now(),
        )
        .unwrap();
        drive_bar(&mut sup, &mut broker, &b0, Utc::now(), None).unwrap();
        assert_eq!(sup.get("con").unwrap().last_target, Some(1.0));

        // Bar 1: risk_off is now visible, so the bot flattens.
        drive_bar(&mut sup, &mut broker, &bar(100.0, 1), Utc::now(), None).unwrap();
        assert_eq!(
            sup.get("con").unwrap().last_target,
            Some(0.0),
            "the channel-fed signal flattened the bot one bar later"
        );
    }

    /// Regression: a signal-path fill is applied to the supervisor inside
    /// on_signal/dispatch BEFORE the (best-effort, non-money-path) signal-history
    /// write. A failed history write must NOT propagate — otherwise the caller
    /// discards the whole outcome and the already-applied fill never reaches the
    /// recorder or the durable money-path log, diverging both from the true
    /// position. drive_signals must return Ok with the fill intact.
    #[tokio::test]
    async fn a_signal_history_write_failure_does_not_drop_the_fill() {
        use crate::plugins::ingress::signal_source::ChannelSignalSource;

        // A bot that opens a position the instant a "go" signal fires.
        const REACTOR: &str = r#"
            fn config() { #{ instrument: "BTC-USD", timeframe: "1h",
                             indicators: #{ a: sma(1) },
                             subscribe: ["go"] } }
            fn on_bar(ctx) { 0.0 }
            fn on_signal(ctx, sig) { 1.0 }
        "#;

        let mut sup = Supervisor::new(dec!(100000));
        let spec = SignalSpec::text("go", Duration::hours(6)).unwrap();
        sup.register_source_signals("feed", std::slice::from_ref(&spec))
            .unwrap();
        sup.add(
            BotHandle::new(
                "r",
                sym(),
                Box::new(RhaiBot::compile("r", REACTOR).unwrap()),
            ),
            dec!(0.1),
        )
        .unwrap();
        let mut broker = router_with_sim();

        let (chan, tx) = ChannelSignalSource::new("feed", vec![spec], 8);
        let mut sources: Vec<Box<dyn SignalSource>> = vec![Box::new(chan)];
        tx.send(
            SignalValue::immediate(
                SignalName::new("go").unwrap(),
                bar(100.0, 0).ts_close,
                SignalDatum::Text("now".into()),
            )
            .unwrap(),
        )
        .await
        .unwrap();

        // A SignalStore rooted UNDER a regular file: its write does
        // create_dir_all(<file>/signals/go), which fails because an ancestor is a
        // file — simulating a disk/IO failure on the history write.
        let f = tempfile::NamedTempFile::new().unwrap();
        let failing = SignalStore::new(f.path());

        let outcome = drive_signals(
            &mut sup,
            &mut broker,
            &mut sources,
            Price(dec!(100)),
            Some(&failing),
            Utc::now(),
        )
        .expect("a signal-history write failure must not abort the money path");
        assert!(
            !outcome.filled.is_empty(),
            "the fill applied before the failed history write must survive in the outcome"
        );
        // The fill also really moved the supervisor position — the outcome and the
        // live position agree (the divergence this guards against).
        assert!(!sup.get("r").unwrap().position.is_zero());
    }

    // -- live run recording -----------------------------------------------

    /// **A live session writes the same artifact shape a backtest does.** The
    /// recorder folds a bar's fills into a marked-to-market curve and persists a
    /// Live run the dashboard renders like any other.
    #[test]
    fn the_live_recorder_writes_a_run_the_dashboard_can_read() {
        use crate::core::event::{Fill, Side};
        use crate::server::runs::RunKind;

        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        // A bus so the recorder's ping has somewhere to go; the receiver is
        // kept alive so the send is observed rather than dropping on no-subs.
        let (tx, mut rx) = tokio::sync::broadcast::channel::<String>(8);
        let mut rec = LiveRecorder::new(
            store,
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            Some(tx),
        );

        // Bar 0: a buy fill; the session goes long.
        let mut o0 = BarOutcome::default();
        o0.fills.push(Fill {
            ts: bar(100.0, 0).ts_close,
            symbol: sym(),
            side: Side::Buy,
            qty: Quantity(dec!(10)),
            price: Price(dec!(100)),
            fee: Price(dec!(1)),
        });
        rec.on_bar(&bar(100.0, 0), &o0, 1.0).unwrap();

        // Bar 1: no fill, price rises — equity marks up.
        rec.on_bar(&bar(110.0, 1), &BarOutcome::default(), 1.0)
            .unwrap();
        // Flush, as `run` does when the feed closes, so the header carries the
        // final exact metrics (the history rows are already appended each bar).
        rec.persist(true).unwrap();

        // The run is on disk, shaped like any other, and marked to market.
        let read = RunStore::new(dir.path());
        let listed = read.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].kind, RunKind::Live);

        let art = read.get(&listed[0].id).unwrap().unwrap();
        assert_eq!(art.equity.len(), 2, "one point per bar");
        assert_eq!(art.fills.len(), 1);
        assert_eq!(art.fills[0].side, "buy");
        // 10 units bought at 100 (fee 1), marked at 110 → equity rose.
        assert!(
            art.equity[1].equity > art.equity[0].equity,
            "a rising price marks the long position up"
        );
        assert!(art.metrics.get("sharpe").is_some());

        // Each bar pinged the event bus with this run's id, so a watching
        // dashboard would refetch.
        let ping = rx.try_recv().expect("a ping was emitted");
        assert!(ping.contains(&listed[0].id), "ping names the run: {ping}");
        assert!(ping.contains("\"kind\":\"live\""));
    }

    /// The growing rows are APPENDED to per-type sidecars every bar — O(new) — so
    /// the dashboard sees fresh history WITHOUT the whole artifact being rewritten
    /// each bar (the O(bars²) fix; only the small metrics header is throttled).
    /// After two bars the reconstructed artifact carries both equity points, and
    /// the rows live in an append-only sidecar, not the run.json header.
    #[test]
    fn history_rows_are_appended_to_sidecars_every_bar() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let mut rec = LiveRecorder::new(
            store,
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            None,
        );
        rec.on_bar(&bar(100.0, 0), &BarOutcome::default(), 0.0)
            .unwrap();
        rec.on_bar(&bar(101.0, 1), &BarOutcome::default(), 0.0)
            .unwrap();

        let read = RunStore::new(dir.path());
        let id = read.list().unwrap()[0].id.clone();
        // Both bars' equity points are on disk immediately — appended, not deferred.
        assert_eq!(
            read.get(&id).unwrap().unwrap().equity.len(),
            2,
            "each bar appended its row; history is fresh with no whole-artifact rewrite"
        );
        // The rows live in the append-only sidecar; the run.json header holds none.
        let run_dir = dir.path().join("runs").join(&id);
        assert!(
            run_dir.join("equity.ndjson").exists(),
            "equity rows are in the append-only sidecar"
        );
        let header: serde_json::Value =
            serde_json::from_slice(&std::fs::read(run_dir.join("run.json")).unwrap()).unwrap();
        assert_eq!(
            header["equity"].as_array().unwrap().len(),
            0,
            "the header carries no rows — they are split into the sidecar"
        );
    }

    /// **A signal-driven fill (between bars) reaches the recorder.** Without
    /// folding it in, the recorded run and its marked equity omit positions that
    /// actually executed, so a replay of the run diverges. The fill must land in
    /// the account book, the fills list, and the next bar's marked equity.
    #[test]
    fn a_signal_driven_fill_is_recorded_and_marks_equity() {
        use crate::core::event::{Fill, Side};

        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let mut rec = LiveRecorder::new(
            store,
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            None,
        );

        // A signal arrives between bars and fills a buy at the last trade price.
        let mut sig = BarOutcome::default();
        sig.fills.push(Fill {
            ts: bar(100.0, 0).ts_close,
            symbol: sym(),
            side: Side::Buy,
            qty: Quantity(dec!(10)),
            price: Price(dec!(100)),
            fee: Price(dec!(1)),
        });
        rec.on_signal_fills(&sig, Price(dec!(100))).unwrap();

        // The fill is in the book and the recorded fills list...
        assert_eq!(rec.fills.len(), 1, "the signal fill was recorded");
        assert_eq!(rec.trades, 1);
        assert_eq!(rec.folio.position(&sym()).qty, dec!(10));
        // ...and marked equity now includes the signal-driven position: at 110 the
        // 10-unit long is worth 100 more than cost (minus the 1 fee already paid).
        assert!(
            rec.marked_equity(Price(dec!(110)))
                .expect("USD book values")
                > dec!(10000),
            "marked equity reflects the signal-driven long"
        );

        // No bar-aligned equity/decision point is emitted for a between-bars fill.
        assert!(
            rec.equity.is_empty(),
            "signal fills do not push a bar-aligned equity point"
        );

        // A following bar close marks the now signal-inclusive folio.
        rec.on_bar(&bar(110.0, 1), &BarOutcome::default(), 1.0)
            .unwrap();
        assert_eq!(
            rec.equity.len(),
            1,
            "the bar emits exactly one equity point"
        );
        assert_eq!(rec.fills.len(), 1, "the bar added no new fill");
    }

    /// **An unvaluable mark halts rather than gates on a wrong number.** A held
    /// position whose quote currency has no FX rate (an `ETH-EUR` position in a
    /// USD book) cannot be marked to the base currency, so `marked_equity` is
    /// `None` and `marked_or_halt` engages the kill switch.
    #[test]
    fn an_unvaluable_mark_engages_the_kill_switch() {
        use crate::core::event::{Fill, Side};
        use crate::core::Quantity;
        use rust_decimal_macros::dec;

        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let mut rec = LiveRecorder::new(
            store,
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            None,
        );

        // A EUR-quoted position enters the USD book; there is no EUR/USD rate.
        let eur = Symbol::new("ETH-EUR").unwrap();
        let mut sig = BarOutcome::default();
        sig.fills.push(Fill {
            ts: bar(100.0, 0).ts_close,
            symbol: eur,
            side: Side::Buy,
            qty: Quantity(dec!(10)),
            price: Price(dec!(100)),
            fee: Price(dec!(1)),
        });
        rec.on_signal_fills(&sig, Price(dec!(100))).unwrap();

        assert!(
            rec.marked_equity(Price(dec!(100))).is_none(),
            "a EUR position cannot be valued in USD without a rate"
        );

        let mut sup = Supervisor::new(dec!(10000));
        assert!(!sup.kill_switch);
        let eq = marked_or_halt(&mut sup, Some(&rec), Price(dec!(100)));
        assert!(
            sup.kill_switch,
            "an unvaluable mark engages the kill switch"
        );
        assert_eq!(eq, sup.equity, "and returns the last-known equity");
    }

    /// A base-quoted (USD) book values fine and never halts — `marked_or_halt`
    /// returns the book's equity and leaves the kill switch off.
    #[test]
    fn a_usd_book_values_without_halting() {
        use rust_decimal_macros::dec;
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let rec = LiveRecorder::new(
            store,
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            None,
        );
        let mut sup = Supervisor::new(dec!(10000));
        let eq = marked_or_halt(&mut sup, Some(&rec), Price(dec!(100)));
        assert_eq!(eq, dec!(10000), "flat USD book values at starting cash");
        assert!(!sup.kill_switch, "no halt on a valuable mark");
    }

    /// **A USD-pegged-stablecoin book (e.g. `ETH-USDT`) values without halting.**
    /// The FX table seeds USDT/USDC at 1:1, so a common USD-denominated Coinbase
    /// product trades — only a genuinely foreign quote (EUR/BTC) halts.
    #[test]
    fn a_usd_stablecoin_book_values_without_halting() {
        use crate::core::event::{Fill, Side};
        use crate::core::Quantity;
        use rust_decimal_macros::dec;

        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let mut rec = LiveRecorder::new(
            store,
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            None,
        );
        // A USDT-quoted position enters the USD book; USDT is seeded at 1:1.
        let usdt = Symbol::new("ETH-USDT").unwrap();
        let mut sig = BarOutcome::default();
        sig.fills.push(Fill {
            ts: bar(100.0, 0).ts_close,
            symbol: usdt,
            side: Side::Buy,
            qty: Quantity(dec!(10)),
            price: Price(dec!(100)),
            fee: Price(dec!(1)),
        });
        rec.on_signal_fills(&sig, Price(dec!(100))).unwrap();

        assert!(
            rec.marked_equity(Price(dec!(100))).is_some(),
            "a USDT position values at 1:1, no rate feed needed"
        );
        let mut sup = Supervisor::new(dec!(10000));
        marked_or_halt(&mut sup, Some(&rec), Price(dec!(100)));
        assert!(!sup.kill_switch, "a USD-stablecoin book does not halt");
    }

    /// **A profitable round trip taken while the account is underwater is a win.**
    /// The old recorder scored wins against the run's starting cash, so a good
    /// trip after a drawdown was mislabeled a loss — diverging from the backtest,
    /// which scores against the trip's own entry equity. This locks in parity.
    #[test]
    fn a_winning_trip_below_starting_equity_still_counts() {
        use crate::core::event::{Fill, Side};

        let dir = tempfile::tempdir().unwrap();
        let mut rec = LiveRecorder::new(
            RunStore::new(dir.path()),
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            None,
        );
        let fill = |i, side, qty, px| Fill {
            ts: bar(100.0, i).ts_close,
            symbol: sym(),
            side,
            qty: Quantity(qty),
            price: Price(px),
            fee: Price(dec!(0)),
        };
        let bar_with = |i, side, qty, px| {
            let mut o = BarOutcome::default();
            o.fills.push(fill(i, side, qty, px));
            o
        };

        // Trip 1: buy 10@100, sell 10@90 → a loss, equity 10000 → 9900.
        rec.on_bar(
            &bar(100.0, 0),
            &bar_with(0, Side::Buy, dec!(10), dec!(100)),
            1.0,
        )
        .unwrap();
        rec.on_bar(
            &bar(90.0, 1),
            &bar_with(1, Side::Sell, dec!(10), dec!(90)),
            0.0,
        )
        .unwrap();
        assert_eq!(rec.round_trips, 1);
        assert_eq!(rec.wins, 0, "the first trip lost");

        // Trip 2: buy 10@90, sell 10@100 → a gain, equity 9900 → 10000. This trip
        // is profitable even though closing equity only returns to 10000: scored
        // against its entry (9900), it is a win. Against starting cash it wouldn't.
        rec.on_bar(
            &bar(90.0, 2),
            &bar_with(2, Side::Buy, dec!(10), dec!(90)),
            1.0,
        )
        .unwrap();
        rec.on_bar(
            &bar(100.0, 3),
            &bar_with(3, Side::Sell, dec!(10), dec!(100)),
            0.0,
        )
        .unwrap();
        assert_eq!(rec.round_trips, 2);
        assert_eq!(rec.wins, 1, "a profitable trip while underwater is a win");
    }

    /// A single fill that flips a position long→short is a completed round trip,
    /// as the backtest counts it — not skipped for never passing through flat.
    #[test]
    fn a_sign_flip_counts_as_a_round_trip() {
        use crate::core::event::{Fill, Side};

        let dir = tempfile::tempdir().unwrap();
        let mut rec = LiveRecorder::new(
            RunStore::new(dir.path()),
            &sym(),
            Timeframe::H1,
            dec!(10000),
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            None,
        );
        let outcome = |i, side, qty, px| {
            let mut o = BarOutcome::default();
            o.fills.push(Fill {
                ts: bar(100.0, i).ts_close,
                symbol: sym(),
                side,
                qty: Quantity(qty),
                price: Price(px),
                fee: Price(dec!(0)),
            });
            o
        };

        // Open long 10, then a single sell of 20 flips to short 10.
        rec.on_bar(
            &bar(100.0, 0),
            &outcome(0, Side::Buy, dec!(10), dec!(100)),
            1.0,
        )
        .unwrap();
        rec.on_bar(
            &bar(100.0, 1),
            &outcome(1, Side::Sell, dec!(20), dec!(100)),
            -1.0,
        )
        .unwrap();
        assert_eq!(
            rec.round_trips, 1,
            "the flip closes the long and opens a short"
        );
        assert_eq!(rec.folio.position(&sym()).qty, dec!(-10));
    }

    // ---- event-store wiring ----

    use crate::store::EventLog;

    fn ts0() -> chrono::DateTime<Utc> {
        Utc.timestamp_opt(1_704_117_600, 0).unwrap()
    }

    /// A real bar drive produces fills, and recording them logs an
    /// OrderSubmitted + OrderFilled pair per fill that replays back to the exact
    /// net position the fills produced — the append path is a faithful mirror.
    #[tokio::test]
    async fn recording_a_bar_outcome_logs_submit_and_fill_and_replays_to_position() {
        let mut sup = supervisor_with(1, dec!(0.05));
        let mut broker = router_with_sim();
        // The bot's sma(2) indicator warms up over the first bars; drive until the
        // long target produces a fill, then record that outcome.
        let mut outcome = None;
        for i in 0..4 {
            let o = drive_bar(&mut sup, &mut broker, &bar(100.0, i), ts0(), None).unwrap();
            if !o.fills.is_empty() {
                outcome = Some(o);
                break;
            }
        }
        let outcome = outcome.expect("the long bot should fill within a few bars");

        let log = EventLog::in_memory().await.unwrap();
        record_money_path(&log, &outcome, ts0()).await;

        // Two records per fill (submitted + filled), and replay reconstructs the
        // net position and counters.
        assert_eq!(
            log.len().await.unwrap() as usize,
            outcome.fills.len() * 2,
            "a submit + a fill per fill"
        );
        let p = Projection::replay(&log).await.unwrap();
        assert_eq!(p.orders_submitted as usize, outcome.fills.len());
        assert_eq!(p.orders_filled as usize, outcome.fills.len());
        let signed: Decimal = outcome.filled.iter().map(|(_, q)| *q).sum();
        assert_eq!(
            p.position("BTC-USD"),
            signed,
            "replay equals the summed fills"
        );
    }

    /// A gate rejection is recorded as an OrderRejected the replay counts.
    #[tokio::test]
    async fn recording_a_rejection_logs_it() {
        let outcome = BarOutcome {
            rejected: vec![("bot0".to_string(), "RISK.RATE_LIMIT")],
            ..Default::default()
        };
        let log = EventLog::in_memory().await.unwrap();
        record_money_path(&log, &outcome, ts0()).await;
        let p = Projection::replay(&log).await.unwrap();
        assert_eq!(p.orders_rejected, 1);
        assert_eq!(p.orders_filled, 0);

        // The code carries the specifics; the bot is the append attribution, NOT a
        // second copy in `reason`.
        let events = log.read_all().await.unwrap();
        assert_eq!(events[0].bot.as_deref(), Some("bot0"));
        let rec: Record = serde_json::from_value(events[0].payload.clone()).unwrap();
        match rec {
            Record::OrderRejected { code, reason, .. } => {
                assert_eq!(code, "RISK.RATE_LIMIT");
                assert_ne!(reason, "bot0", "reason must not be the bot id");
            }
            other => panic!("expected OrderRejected, got {other:?}"),
        }
    }

    /// The boot reconciliation records a PositionAdjusted(-> 0) for each recovered
    /// position, so a replay after a flat restart is coherent (does not sum the
    /// new session onto the prior one).
    #[tokio::test]
    async fn boot_reconciliation_resets_recovered_positions_to_flat() {
        let log = EventLog::in_memory().await.unwrap();
        // A prior session bought 2 BTC and left the log holding that position.
        log.append(
            ts0(),
            Some("bot0"),
            &Record::OrderFilled {
                client_order_id: "o1".into(),
                symbol: "BTC-USD".into(),
                side: "Buy".into(),
                qty: "2".into(),
                price: "100".into(),
                fee: "0".into(),
            },
        )
        .await
        .unwrap();
        let recovered = Projection::replay(&log).await.unwrap();
        assert_eq!(recovered.position("BTC-USD"), dec!(2));

        record_boot_reconciliation(&log, &recovered, ts0()).await;

        let after = Projection::replay(&log).await.unwrap();
        assert_eq!(
            after.position("BTC-USD"),
            dec!(0),
            "the reset to flat is recorded, so replay is flat"
        );
    }

    /// Nothing is recorded when the recovered state is already flat — a fresh
    /// serve does not litter the log with no-op reconciliations.
    #[tokio::test]
    async fn boot_reconciliation_is_a_noop_when_flat() {
        let log = EventLog::in_memory().await.unwrap();
        record_boot_reconciliation(&log, &Projection::default(), ts0()).await;
        assert_eq!(log.len().await.unwrap(), 0);
    }
}
