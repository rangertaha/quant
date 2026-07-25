//! Runs many bots against one feed, with shared portfolio-level risk.
//!
//! Bots share a process for two reasons, and the second is the serious one:
//! one websocket subscription costs the same as N, and **risk must be
//! portfolio-level**. Three bots each inside their own sleeve can collectively
//! concentrate the whole account in one instrument — per-bot limits do not
//! compose.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;

use crate::core::signal::{SignalDatum, SignalName, SignalValue};
use crate::core::{Bar, Price, Result, SignalSpec, Symbol, Venue};
use crate::engine::risk::{Gate, ProvisionalState, Verdict};
use crate::engine::{Allocator, Order, Sizer, SizerConfig};
use crate::plugins::egress::notifier::{Notification, NotificationBus};
use crate::plugins::ingress::signal_source::{SignalBook, SignalRegistry};
use crate::plugins::process::strategy::Strategy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotState {
    Running,
    Paused,
    Flattening,
    Stopped,
    Failed,
}

pub struct BotHandle {
    pub name: String,
    /// Which venue this bot's instrument trades on. Set from deploy config —
    /// a script never chooses its own broker.
    pub venue: Venue,
    pub instrument: Symbol,
    pub state: BotState,
    /// This bot's notional position — its shadow book, tracked separately from
    /// the venue position because netting means they need not agree.
    pub position: Decimal,
    pub last_target: Option<f64>,
    strategy: Box<dyn Strategy>,
}

impl BotHandle {
    pub fn new(name: impl Into<String>, instrument: Symbol, strategy: Box<dyn Strategy>) -> Self {
        Self::on_venue(name, Venue::Coinbase, instrument, strategy)
    }

    pub fn on_venue(
        name: impl Into<String>,
        venue: Venue,
        instrument: Symbol,
        strategy: Box<dyn Strategy>,
    ) -> Self {
        BotHandle {
            name: name.into(),
            venue,
            instrument,
            state: BotState::Running,
            position: Decimal::ZERO,
            last_target: None,
            strategy,
        }
    }

    /// The bot's editable source, if it is a scripted bot.
    pub fn source(&self) -> Option<&str> {
        self.strategy.source()
    }

    /// The custom actions this bot exposes to the UI.
    pub fn actions(&self) -> Vec<String> {
        self.strategy.actions()
    }

    /// Run one of the bot's custom actions with `args` (the request body),
    /// returning its JSON result.
    pub fn run_action(
        &mut self,
        action: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.strategy.run_action(action, args)
    }

    /// Hot-reload this bot's source in place. The bot keeps its position, state,
    /// venue, and instrument — only the strategy's decision logic is swapped.
    /// Errors if the bot is not scripted or the new source fails to compile or
    /// changes the deploy-time contract (see `RhaiBot::reload`).
    pub fn reload_source(&mut self, source: &str) -> Result<()> {
        self.strategy.reload_source(source)
    }
}

/// What a tick of the supervisor produced.
#[derive(Debug, Default)]
pub struct Tick {
    pub orders: Vec<(String, Order)>,
    pub rejections: Vec<(String, &'static str)>,
    /// Signals bots published during this bar, already stamped with
    /// `ts_available = bar.ts_close` and observed forward for the next bar. The
    /// caller persists these to the `SignalStore` so their history accrues —
    /// a bot-published signal is recorded on exactly the same path as a venue's.
    pub published: Vec<SignalValue>,
}

pub struct Supervisor {
    pub bots: Vec<BotHandle>,
    pub allocator: Allocator,
    pub gate: Gate,
    pub sizer: Sizer,
    pub equity: Decimal,
    /// Equity at the start of the current UTC day — the daily-loss anchor. Fed
    /// (with `equity`) by `mark_to_market` each bar; without it both were the
    /// frozen construction value, so the daily-loss halt could never fire live.
    day_start_equity: Decimal,
    current_day: Option<chrono::NaiveDate>,
    /// Orders approved so far in the current one-second window, and which second
    /// that is (unix seconds). Persisted ACROSS ticks so `OrderRate` is a real
    /// per-second limit, not a per-batch one — a fresh `ProvisionalState` each
    /// `realize` reset the count to zero, so nothing ever accumulated. Rolled by
    /// `mark_to_market` (called before every `realize`) on a second boundary.
    orders_this_second: u32,
    rate_second: Option<i64>,
    pub kill_switch: bool,
    /// Every signal the running bots may read or write, with its spec. Built as
    /// bots are added (their `publish` declarations) and as external sources are
    /// registered. A value for an unregistered signal is refused, so a bot can
    /// never read one nobody vouched for.
    registry: SignalRegistry,
    /// The current value of each signal, as of the last observation. Read at
    /// decision time through the one-bar visibility lag.
    book: SignalBook,
    /// Alert sink, `Some` only when `[notifier].enabled`. A gate rejection is
    /// pushed here (non-blocking; the bus drops rather than stalls the loop) so
    /// a Critical halt can reach a webhook. `None` — the default — is a no-op.
    notifier: Option<NotificationBus>,
    /// When each alert code was last sent, so a persistent condition re-pages at
    /// most once per [`Self::ALERT_COOLDOWN`] rather than every bar. A time
    /// cooldown, not an order-flow edge: nothing a bot proposes (an interleaved
    /// signal, an allowed reducing order) can reset it. See `notify_throttled`.
    last_alert: std::collections::HashMap<&'static str, DateTime<Utc>>,
}

impl Supervisor {
    pub fn new(equity: Decimal) -> Self {
        Supervisor::with_limits(equity, crate::engine::GateLimits::default())
    }

    /// Replace the portfolio limits after construction — `serve` builds the
    /// supervisor before it has read config, and applies `[risk]` here before
    /// any bar can drive a decision.
    pub fn set_limits(&mut self, limits: crate::engine::GateLimits) {
        self.gate = Gate::with_limits(limits);
    }

    /// Build with explicit portfolio limits (from `[risk]`), so an operator can
    /// raise the concentration cap for a single-strategy deployment instead of
    /// having every one of its orders rejected.
    pub fn with_limits(equity: Decimal, limits: crate::engine::GateLimits) -> Self {
        Supervisor {
            bots: Vec::new(),
            allocator: Allocator::new(),
            gate: Gate::with_limits(limits),
            sizer: Sizer::new(SizerConfig::default()),
            equity,
            day_start_equity: equity,
            current_day: None,
            orders_this_second: 0,
            rate_second: None,
            kill_switch: false,
            registry: SignalRegistry::new(),
            book: SignalBook::new(),
            notifier: None,
            last_alert: std::collections::HashMap::new(),
        }
    }

    /// Attach an alert bus. `serve` calls this at startup when `[notifier]` is
    /// enabled; the bus's worker is spawned by the caller. Idempotent-ish: a
    /// second call replaces the sink.
    pub fn set_notifier(&mut self, bus: NotificationBus) {
        self.notifier = Some(bus);
    }

    /// The minimum gap between two alerts of the SAME code. A persistent halt
    /// re-pages at this cadence (a "still engaged" reminder) instead of every
    /// bar. Chosen so an incident is not silenced yet a webhook is not stormed.
    const ALERT_COOLDOWN: chrono::Duration = chrono::Duration::minutes(5);

    /// Push a status-code alert onto the notifier bus, if one is attached
    /// (a no-op otherwise). For halts that arise OUTSIDE the gate-reject path —
    /// e.g. an unvaluable mark engaging the kill switch — which would otherwise
    /// never reach the bus even though `severity_of` marks them Critical.
    pub fn alert(&mut self, code: &'static str, body: impl Into<String>) {
        self.notify_throttled(code, "risk halt", body.into());
    }

    /// Raise a console-originated notification with an EXPLICIT severity onto the
    /// bus (a no-op if no notifier is attached). Not throttled: console alerts
    /// are already deduped per crossing on the client. The bus still filters by
    /// its configured severity threshold.
    pub fn notify_console(&self, severity: crate::core::Severity, source: &str, message: &str) {
        if let Some(bus) = &self.notifier {
            bus.notify(Notification {
                code: format!("console.{source}"),
                severity,
                title: format!("console alert · {source}"),
                body: message.to_string(),
                ts: Utc::now(),
            });
        }
    }

    /// Send an alert for `code`, rate-limited to at most one per
    /// [`Self::ALERT_COOLDOWN`] so a persistent condition does not storm the
    /// webhook. A no-op with no notifier attached. The clock (and the alert
    /// timestamp) is wall-clock — an advisory side-effect, not part of the
    /// decision trace, so replay determinism is unaffected. The bus still filters
    /// by severity.
    fn notify_throttled(&mut self, code: &'static str, title: &str, body: String) {
        if self.notifier.is_none() {
            return;
        }
        let now = Utc::now();
        let suppressed = self
            .last_alert
            .get(code)
            .is_some_and(|last| now - *last < Self::ALERT_COOLDOWN);
        if suppressed {
            return;
        }
        self.last_alert.insert(code, now);
        if let Some(bus) = &self.notifier {
            bus.notify(Notification::new(code, title, body, now));
        }
    }

    pub fn add(&mut self, bot: BotHandle, sleeve: Decimal) -> Result<()> {
        // Reject a duplicate name HERE, where the collision is visible. The
        // allocator is a map keyed by name, so a second bot would silently
        // OVERWRITE the sleeve (one entry) while `bots` gained a second handle
        // sharing the name — both sizing against the one surviving sleeve (~2x the
        // intended notional), fills landing on only the first (every lookup is
        // `find(|b| b.name == name)`), and the second's tracked book diverging
        // from the venue without bound. A silent double-deploy on the money path.
        if self.bots.iter().any(|b| b.name == bot.name) {
            return Err(crate::core::Error::Other(anyhow::anyhow!(
                "VALIDATION.DUPLICATE_NAME: a bot named {:?} is already deployed",
                bot.name
            )));
        }
        self.allocator.allocate(bot.name.clone(), sleeve)?;
        self.bots.push(bot);
        Ok(())
    }

    /// Register the signals a bot publishes, so other bots may subscribe and so
    /// a published value can be validated against a declared type. Idempotent
    /// per name; a second source claiming the same name is an error (see
    /// `SignalRegistry::register`).
    pub fn register_signal_specs(&mut self, specs: &[SignalSpec]) -> Result<()> {
        self.registry.register_specs("bots", specs)
    }

    /// Register the signals an external source produces (funding rate, regime
    /// feed, …). The runner calls this at startup for each configured source.
    pub fn register_source_signals(&mut self, source: &str, specs: &[SignalSpec]) -> Result<()> {
        self.registry.register_specs(source, specs)
    }

    /// Check a value against the registry: the name is known and its type
    /// matches the declared spec.
    ///
    /// Exposed so a caller can decide whether to record a value *without*
    /// observing it twice — the same gate `observe_signal` applies internally.
    pub fn validate_signal(&self, value: &SignalValue) -> Result<()> {
        let spec = self
            .registry
            .spec(&value.name)
            .ok_or_else(|| crate::core::Error::UnknownSignal(value.name.to_string()))?;
        if !spec.accepts(value) {
            return Err(crate::core::Error::BadSignalValue {
                name: value.name.to_string(),
                reason: format!(
                    "source produced {} but signal is declared {}",
                    value.value.kind(),
                    spec.kind
                ),
            });
        }
        Ok(())
    }

    /// Ingest one externally-produced signal value into the book.
    ///
    /// Refused if no source registered the name or the value's type disagrees
    /// with the spec, so an out-of-band feed cannot smuggle in an unknown or
    /// mistyped signal.
    pub fn observe_signal(&mut self, value: SignalValue) -> Result<()> {
        self.validate_signal(&value)?;
        self.book.observe(value);
        Ok(())
    }

    /// The current value of a signal, ignoring the visibility lag. For
    /// `quant status`, never for a decision.
    pub fn peek_signal(&self, name: &SignalName) -> Option<&SignalValue> {
        self.book.peek(name)
    }

    pub fn get(&self, name: &str) -> Option<&BotHandle> {
        self.bots.iter().find(|b| b.name == name)
    }

    /// Run a named bot's custom action. A `flatten`-style command goes through
    /// the command path; an action is a script-defined computation, so it lives
    /// on the bot, not in the fixed `Action` set.
    pub fn run_action(
        &mut self,
        bot: &str,
        action: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.bots
            .iter_mut()
            .find(|b| b.name == bot)
            .ok_or_else(|| {
                crate::core::Error::Other(anyhow::anyhow!("COMMAND.NO_MATCH: no such bot: {bot}"))
            })?
            .run_action(action, args)
    }

    /// Hot-reload a named bot's source. The bot keeps its position and state;
    /// only its decision logic changes. Errors identically to
    /// `BotHandle::reload_source` — plus a `COMMAND.NO_MATCH` for an unknown bot.
    pub fn reload_bot(&mut self, bot: &str, source: &str) -> Result<()> {
        self.bots
            .iter_mut()
            .find(|b| b.name == bot)
            .ok_or_else(|| {
                crate::core::Error::Other(anyhow::anyhow!("COMMAND.NO_MATCH: no such bot: {bot}"))
            })?
            .reload_source(source)
    }

    /// Stage bot `i`'s subscribed signals as of `bar.ts_close`.
    ///
    /// Values are resolved to owned data *before* the bot is touched, so the
    /// borrow of the book and registry ends before the borrow of the bot
    /// begins. A signal that is unregistered, not yet visible, or stale is
    /// simply not staged — the script then reads it as `()`.
    fn stage_signals(&mut self, i: usize, bar: &Bar) {
        self.bots[i].strategy.clear_signals();
        let subs = self.bots[i].strategy.subscriptions().to_vec();
        for name in subs {
            let staged: Option<SignalDatum> = match self.registry.spec(&name) {
                Some(spec) => match self.book.get(&name, bar.ts_close, spec) {
                    Ok(Some(value)) => Some(value.value.clone()),
                    Ok(None) => None,
                    Err(e) => {
                        tracing::warn!(
                            bot = %self.bots[i].name, signal = %name,
                            "{}: not staging a stale signal", e.code()
                        );
                        None
                    }
                },
                None => None,
            };
            if let Some(datum) = staged {
                self.bots[i].strategy.set_signal(&name, &datum);
            }
        }
    }

    /// Take whatever bot `i` published this bar, stamp it, and observe it
    /// forward.
    ///
    /// Every value is stamped `ts_event = ts_available = bar.ts_close` — a bot
    /// publishes about *now*, at the close it just decided on. Observed into the
    /// book at that instant, it becomes visible only from the next bar (the `<`
    /// in `SignalBook::visible_at`), which is the one-bar lag that makes
    /// bot-to-bot order-independent. Each accepted value is also handed to the
    /// caller in `out.published` to persist to the history store.
    fn drain_bot_publications(&mut self, i: usize, bar: &Bar, out: &mut Tick) {
        let published = self.bots[i].strategy.drain_published();
        // Only signals the bot DECLARED. `observe_signal` checks the value against
        // the global registry, but that registry holds EVERY bot's publishes — so
        // without this a script could publish a name another bot declared, forging
        // that bot's signal and injecting an edge the deploy-time publish/subscribe
        // cycle check (built from declared edges only) never validated. This is the
        // write-side mirror of the read-side isolation `stage_signals` enforces.
        let declared = self.bots[i].strategy.publications();
        let bot_name = self.bots[i].name.clone();
        for (name, datum) in published {
            if !declared.contains(&name) {
                tracing::warn!(bot = %bot_name, signal = %name,
                    "SIGNAL.UNDECLARED_PUBLISH: dropping a publish the bot did not declare");
                continue;
            }
            let value = match SignalValue::immediate(name.clone(), bar.ts_close, datum) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(bot = %bot_name, signal = %name,
                        "{}: dropping malformed published value", e.code());
                    continue;
                }
            };
            match self.observe_signal(value.clone()) {
                Ok(()) => out.published.push(value),
                Err(e) => tracing::warn!(bot = %bot_name, signal = %name,
                    "{}: dropping published signal", e.code()),
            }
        }
    }

    /// Feed one closed bar to every bot watching that instrument.
    ///
    /// Bots iterate in a **fixed order** (by name). Iteration order decides
    /// which bot hits a rate limit first; leaving it to insertion or hash
    /// order is nondeterminism.
    pub fn on_bar(&mut self, bar: &Bar) -> Tick {
        let mut out = Tick::default();

        // Targets first, scaled by sleeve.
        let mut proposed: Vec<(String, Order)> = Vec::new();

        let mut names: Vec<usize> = (0..self.bots.len()).collect();
        names.sort_by_key(|&i| self.bots[i].name.clone());
        let running: Vec<usize> = names
            .into_iter()
            .filter(|&i| {
                self.bots[i].state == BotState::Running && self.bots[i].instrument == bar.symbol
            })
            .collect();

        for &i in &running {
            // Stage this bot's subscribed signals from the book AS IT STANDS AT
            // THE START OF THE BAR. Draining every bot's publications is deferred
            // to after the whole decision pass (below), so a value one bot
            // publishes this bar cannot overwrite the previous-bar value another
            // bot is about to read — the one-bar lag would otherwise be defeated
            // by iteration order, the exact nondeterminism it exists to remove.
            self.stage_signals(i, bar);
            let Some(target) = self.bots[i].strategy.on_bar(bar) else {
                continue;
            };
            self.bots[i].last_target = Some(target);
            if let Some(order) = self.size_target(i, target, bar.venue, &bar.symbol, bar.close) {
                proposed.push((self.bots[i].name.clone(), order));
            }
        }

        // Flattening bots close their position THIS bar, through the same gate
        // and dispatch path as any order. Without this a `flatten` command only
        // marks the bot and its exit is never traded — the position is stranded.
        // A flatten is exposure-reducing, so the gate permits it even with the
        // kill switch engaged. `apply_fill` marks the bot Stopped once it is flat.
        let mut flattening: Vec<usize> = (0..self.bots.len())
            .filter(|&i| {
                self.bots[i].state == BotState::Flattening
                    && self.bots[i].instrument == bar.symbol
                    && !self.bots[i].position.is_zero()
            })
            .collect();
        flattening.sort_by_key(|&i| self.bots[i].name.clone());
        for &i in &flattening {
            let bot = &self.bots[i];
            let side = if bot.position > Decimal::ZERO {
                crate::core::event::Side::Sell
            } else {
                crate::core::event::Side::Buy
            };
            proposed.push((
                bot.name.clone(),
                Order {
                    venue: bot.venue,
                    symbol: bot.instrument.clone(),
                    side,
                    qty: crate::core::Quantity(bot.position.abs()),
                },
            ));
        }

        // Publications, drained only now that every bot has decided. Observed
        // into the book here, they carry `ts_available = bar.ts_close` and so
        // become visible from the NEXT bar — never this one.
        for &i in &running {
            self.drain_bot_publications(i, bar, &mut out);
        }

        self.realize(proposed, bar.close.0, &mut out);
        out
    }

    /// React to a signal without waiting for a bar close, at `price`.
    ///
    /// The between-bars path. "Without waiting for a bar" is not "instantly":
    /// the runner drains signal channels from inside its tick loop, so a
    /// queued signal executes when the next trade print arrives on the feed —
    /// in a quiet market or during a reconnect window that can be well after
    /// the webhook was accepted, priced at whatever that next trade's
    /// last-price is. Each running bot subscribed to the signal has its
    /// `on_signal(ctx, sig)` handler fired with the value directly — a bot that
    /// defines no such handler does nothing (the trait default). Any target it
    /// returns is sized and risk-gated exactly as a bar's would be, so an
    /// immediate reaction can never bypass the sleeve bounds or the gate.
    ///
    /// The value is also observed into the book, so a later `on_bar` sees it
    /// through the usual visibility lag. Bots iterate in the same fixed name
    /// order as `on_bar`, so the outcome is independent of registration order.
    pub fn on_signal(&mut self, value: &SignalValue, price: Price) -> Tick {
        let mut out = Tick::default();

        // Validate and record into the book. An invalid value (unknown name,
        // wrong type) reaches no bot and produces no orders.
        if self.observe_signal(value.clone()).is_err() {
            return out;
        }

        let mut names: Vec<usize> = (0..self.bots.len()).collect();
        names.sort_by_key(|&i| self.bots[i].name.clone());

        let mut proposed: Vec<(String, Order)> = Vec::new();
        for i in names {
            if self.bots[i].state != BotState::Running
                || !self.bots[i].strategy.subscriptions().contains(&value.name)
            {
                continue;
            }
            // Stage the triggering value so `ctx.signal(name)` inside the
            // handler returns it immediately — the whole point of on_signal is
            // to act on this value now, not next bar.
            self.bots[i].strategy.set_signal(&value.name, &value.value);
            let Some(target) = self.bots[i].strategy.on_signal(&value.name, &value.value) else {
                continue;
            };
            self.bots[i].last_target = Some(target);
            let venue = self.bots[i].venue;
            let symbol = self.bots[i].instrument.clone();
            if let Some(order) = self.size_target(i, target, venue, &symbol, price) {
                proposed.push((self.bots[i].name.clone(), order));
            }
        }

        self.realize(proposed, price.0, &mut out);
        out
    }

    /// Size bot `i`'s target into an order at `price`, or `None` if no trade is
    /// needed. A target is a fraction of the bot's OWN sleeve — the conversion
    /// to sleeve-relative terms is what keeps one bot's sizing independent of
    /// the others'.
    fn size_target(
        &self,
        i: usize,
        target: f64,
        venue: Venue,
        symbol: &Symbol,
        price: Price,
    ) -> Option<Order> {
        // A non-finite target is a bot bug, not an instruction to flatten.
        // `Decimal::try_from(NaN)` is an error, and `unwrap_or_default()` would
        // coerce it to 0 — which the sizer reads as "close the position",
        // silently liquidating a live book. The sizer rejects non-finite targets
        // itself (returns None); mirror that here before the lossy conversion.
        if !target.is_finite() {
            return None;
        }
        // Clamp to the sizer's own [-1, 1] range BEFORE the Decimal conversion.
        // A *finite* target beyond Decimal's range (|t| > ~7.9e28) is finite, so
        // it passes the guard above, but `Decimal::try_from` then fails and
        // `unwrap_or_default()` coerces it to 0 — the same silent flatten. The
        // sizer clamps a huge "max long" target to 1.0; a redundant pre-conversion
        // here must not turn it into a full exit instead.
        let target = target.clamp(-1.0, 1.0);
        let bot = &self.bots[i];
        let sleeve = self.allocator.sleeve(&bot.name);
        let scaled = Decimal::try_from(target).unwrap_or_default() * sleeve;
        let sleeve_equity = self.equity * sleeve;

        let mut book = crate::engine::Portfolio::new(sleeve_equity - bot.position * price.0);
        book.seed_position(symbol.clone(), bot.position, price.0);

        let within_sleeve = if sleeve.is_zero() {
            0.0
        } else {
            (scaled / sleeve).try_into().unwrap_or(0.0)
        };
        self.sizer.plan(venue, symbol, within_sleeve, price, &book)
    }

    /// Run a batch of proposed orders through the risk gate at `price`, sorting
    /// the verdicts into allowed orders and rejections on `out`.
    ///
    /// One pass over the whole batch, with provisional state mutating between
    /// orders so two bots cannot stack past a shared cap — the reason risk is
    /// portfolio-level and not per-bot.
    fn realize(&mut self, proposed: Vec<(String, Order)>, price: Decimal, out: &mut Tick) {
        let mut state = ProvisionalState {
            equity: self.equity,
            day_start_equity: self.day_start_equity,
            kill_switch: self.kill_switch,
            // Seed the per-second order count carried across ticks, so the rate
            // limit sees orders already approved this second (not a fresh 0).
            orders_this_second: self.orders_this_second,
            ..Default::default()
        };
        for bot in &self.bots {
            *state
                .exposure
                .entry(bot.instrument.as_str().to_string())
                .or_default() += bot.position * price;
        }

        // Each entry carries the ORIGINATING bot's own current position so
        // safety/per-bot checks exempt a bot closing its own leg even when that
        // leg offsets another bot's in the net (net stays put → net-reducing is
        // false, but the bot is de-risking itself).
        let batch: Vec<(Order, Decimal, Decimal)> = proposed
            .iter()
            .map(|(name, o)| {
                let bot_position = self
                    .bots
                    .iter()
                    .find(|b| &b.name == name)
                    .map(|b| b.position)
                    .unwrap_or_default();
                (o.clone(), price, bot_position)
            })
            .collect();
        let verdicts = self.gate.evaluate(&batch, &mut state);
        // Persist the count so the next tick in the same second continues from it.
        self.orders_this_second = state.orders_this_second;

        for ((name, mut order), verdict) in proposed.into_iter().zip(verdicts) {
            match verdict {
                Verdict::Allow => out.orders.push((name, order)),
                Verdict::Reduce(q) => {
                    order.qty = crate::core::Quantity(q);
                    out.orders.push((name, order));
                }
                Verdict::Reject(code) => out.rejections.push((name, code)),
            }
        }
        self.route_reject_alerts(&out.rejections);
    }

    /// Push gate-rejection alerts onto the notifier bus, rate-limited per code
    /// (see `notify_throttled`) so a persistent halt does not storm.
    ///
    /// A bot that re-proposes a blocked opening order every bar while a
    /// `RISK.DAILY_LOSS_HALT` / `RISK.KILL_SWITCH` is engaged would otherwise page
    /// a Critical alert per bar. The cooldown caps each code to one alert per
    /// window regardless of order flow — it cannot be defeated by an interleaved
    /// signal tick or an allowed reducing order, which an order-flow edge-trigger
    /// could. `notify_throttled` handles the no-notifier and same-code-twice cases.
    fn route_reject_alerts(&mut self, rejections: &[(String, &'static str)]) {
        for (name, code) in rejections {
            self.notify_throttled(code, "risk gate rejection", format!("{name}: {code}"));
        }
    }

    /// Mark the account to market at `equity` as of `ts`, rolling the daily-loss
    /// anchor at the UTC-day boundary. The runner calls this each bar from the
    /// recorded book, so the gate's DailyLoss halt and GlobalConcentration cap
    /// read the LIVE account rather than a value frozen at construction — without
    /// it, `day_start_equity == equity` always and the daily-loss halt is inert.
    pub fn mark_to_market(&mut self, equity: Decimal, ts: DateTime<Utc>) {
        let day = ts.date_naive();
        if self.current_day != Some(day) {
            self.day_start_equity = equity;
            self.current_day = Some(day);
        }
        // Roll the order-rate window when the second changes, so the count that
        // `realize` seeds into the gate spans a real second rather than a single
        // batch. The live loop feeds `ts` from ONE clock (wall time) on both the
        // signal and bar paths, so within a real second every order — from
        // signals AND bar closes — accumulates toward the same cap; feeding two
        // clocks (wall + bar-close event time) reset this twice per iteration and
        // roughly doubled the effective cap.
        let sec = ts.timestamp();
        if self.rate_second != Some(sec) {
            self.orders_this_second = 0;
            self.rate_second = Some(sec);
        }
        self.equity = equity;
    }

    /// Apply a fill to the originating bot's book.
    pub fn apply_fill(&mut self, bot: &str, signed_qty: Decimal) {
        if let Some(b) = self.bots.iter_mut().find(|b| b.name == bot) {
            b.position += signed_qty;
            crate::observability::fill();
            // A flattening bot that has returned to flat has finished flattening.
            if b.state == BotState::Flattening && b.position.is_zero() {
                b.state = BotState::Stopped;
            }
        }
    }

    /// Close every position. Exposure-reducing, so it is permitted even with
    /// the kill switch engaged — that is precisely when it is needed.
    ///
    /// Atomic as a **decision**: every bot is selected and marked in one pass.
    /// Execution cannot be atomic — a venue may fill one leg and reject
    /// another, and you cannot un-sell the first.
    pub fn flatten_all(&mut self, price: Price) -> Vec<(String, Order)> {
        let all: Vec<String> = self.bots.iter().map(|b| b.name.clone()).collect();
        self.flatten(&all, price)
    }

    /// Close positions for the SELECTED bots only.
    ///
    /// A per-bot `flatten` command must touch only the bots the operator named —
    /// flattening every bot on a scoped request would silently liquidate
    /// positions the operator meant to leave alone. Names not present are
    /// ignored. Same exposure-reducing, kill-switch-exempt property as
    /// [`flatten_all`], which delegates here with every bot selected.
    pub fn flatten(&mut self, names: &[String], price: Price) -> Vec<(String, Order)> {
        let mut orders = Vec::new();
        let mut idx: Vec<usize> = (0..self.bots.len())
            .filter(|&i| names.contains(&self.bots[i].name))
            .collect();
        idx.sort_by_key(|&i| self.bots[i].name.clone());

        for i in idx {
            let bot = &mut self.bots[i];
            if bot.position.is_zero() {
                bot.state = BotState::Stopped;
                continue;
            }
            let side = if bot.position > Decimal::ZERO {
                crate::core::event::Side::Sell
            } else {
                crate::core::event::Side::Buy
            };
            orders.push((
                bot.name.clone(),
                Order {
                    venue: bot.venue,
                    symbol: bot.instrument.clone(),
                    side,
                    qty: crate::core::Quantity(bot.position.abs()),
                },
            ));
            bot.state = BotState::Flattening;
        }
        let _ = price;
        orders
    }

    pub fn pause(&mut self, names: &[String]) -> Vec<(String, bool)> {
        self.set_state(names, BotState::Paused)
    }

    pub fn resume(&mut self, names: &[String]) -> Vec<(String, bool)> {
        self.set_state(names, BotState::Running)
    }

    fn set_state(&mut self, names: &[String], to: BotState) -> Vec<(String, bool)> {
        names
            .iter()
            .map(|n| match self.bots.iter_mut().find(|b| &b.name == n) {
                // A Failed bot can't be transitioned, and a **Flattening** bot must
                // not be pulled out of its in-progress close by pause/resume: doing
                // so strands its open position (it then matches neither the Running
                // nor the Flattening bar filter in `on_bar`, so its close is never
                // emitted). Refuse the transition (report `false`) and let the
                // flatten finish; `apply_fill` marks it Stopped once flat.
                Some(b) if b.state != BotState::Failed && b.state != BotState::Flattening => {
                    b.state = to;
                    (n.clone(), true)
                }
                _ => (n.clone(), false),
            })
            .collect()
    }

    /// Total exposure to one instrument, across every bot.
    pub fn exposure(&self, symbol: &str, price: Price) -> Decimal {
        self.bots
            .iter()
            .filter(|b| b.instrument.as_str() == symbol)
            .map(|b| b.position * price.0)
            .sum()
    }

    /// Gross notional exposure across EVERY bot's position, marked at `price`.
    ///
    /// The account view's "Exposure" figure — the sum of |position|·price over all
    /// instruments, not one hardcoded symbol. The server tracks a single live mark
    /// (`last_price`), so all instruments use it: exact for a single-symbol
    /// deployment, an approximation for a multi-symbol one until per-symbol marks
    /// are tracked.
    pub fn gross_exposure(&self, price: Price) -> Decimal {
        self.bots.iter().map(|b| (b.position * price.0).abs()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::event::Side;
    use crate::core::{Quantity, Timeframe};
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    #[test]
    fn mark_to_market_rolls_the_rate_window_and_day_anchor_once_per_second_and_day() {
        let mut sup = Supervisor::new(dec!(100_000));
        let t = |secs: i64| Utc.timestamp_opt(1_704_117_600 + secs, 0).unwrap();

        // First mark stamps the day anchor and rate second.
        sup.mark_to_market(dec!(100_000), t(0));
        assert_eq!(sup.day_start_equity, dec!(100_000));
        // Simulate orders approved this second.
        sup.orders_this_second = 7;

        // A SECOND mark in the SAME wall-second (as the live loop now does on both
        // the signal and bar paths) must NOT reset the window — the 7 already
        // approved still count toward the cap. Equity/day anchor are unchanged.
        sup.mark_to_market(dec!(99_000), t(0));
        assert_eq!(sup.orders_this_second, 7, "same second: window not reset");
        assert_eq!(sup.day_start_equity, dec!(100_000), "same day: anchor held");

        // A new second rolls the window (fresh count) but the same day keeps the
        // anchor — so the daily-loss halt still measures drawdown from day start.
        sup.mark_to_market(dec!(98_000), t(1));
        assert_eq!(sup.orders_this_second, 0, "new second: window reset");
        assert_eq!(
            sup.day_start_equity,
            dec!(100_000),
            "same day: anchor still held"
        );

        // A new day re-anchors to the current equity.
        sup.mark_to_market(dec!(95_000), t(86_400));
        assert_eq!(sup.day_start_equity, dec!(95_000), "new day: anchor re-set");
    }

    /// A strategy that never trades — enough to stand up a bot in a test.
    struct NoOp;
    impl Strategy for NoOp {
        fn name(&self) -> &str {
            "noop"
        }
        fn on_bar(&mut self, _bar: &Bar) -> Option<f64> {
            None
        }
    }

    /// Emits a non-finite target — a bot bug that must not be read as a flatten.
    struct NanTarget;
    impl Strategy for NanTarget {
        fn name(&self) -> &str {
            "nan"
        }
        fn on_bar(&mut self, _bar: &Bar) -> Option<f64> {
            Some(f64::NAN)
        }
    }

    /// Always wants a full long — used to probe whether the gate lets new
    /// exposure through.
    struct AlwaysLong;
    impl Strategy for AlwaysLong {
        fn name(&self) -> &str {
            "always-long"
        }
        fn on_bar(&mut self, _bar: &Bar) -> Option<f64> {
            Some(1.0)
        }
    }

    /// Declares NO publishes (default `publications()`), yet its `on_bar` tries to
    /// publish a signal another bot declared — a forgery attempt.
    struct ForgingBot;
    impl Strategy for ForgingBot {
        fn name(&self) -> &str {
            "forger"
        }
        fn on_bar(&mut self, _bar: &Bar) -> Option<f64> {
            None
        }
        fn drain_published(&mut self) -> Vec<(SignalName, SignalDatum)> {
            vec![(
                SignalName::new("regime").unwrap(),
                SignalDatum::Text("risk_off".into()),
            )]
        }
    }

    fn btc_bar(close: f64) -> Bar {
        let p = |v: f64| Price(Decimal::try_from(v).unwrap());
        Bar::new(
            Venue::Coinbase,
            Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
            Utc.timestamp_opt(1_704_117_600, 0).unwrap(),
            p(close),
            p(close),
            p(close),
            p(close),
            Quantity(Decimal::ONE),
        )
    }

    /// The order-rate limit is now a real PER-SECOND cap that persists across
    /// ticks — not a per-batch one. 12 bots on distinct instruments each emit in
    /// the same second; only the first 10 (the default cap) are approved, the
    /// rest are RATE_LIMIT-rejected, and a new second lets a rejected one through.
    #[test]
    fn the_order_rate_limit_persists_across_ticks_within_a_second() {
        let t = Utc.timestamp_opt(1_704_117_600, 0).unwrap();
        let mut sup = Supervisor::new(dec!(100000000)); // huge equity: no concentration bite
        let sym = |i: usize| Symbol::new(format!("SYM{i}-USD")).unwrap();
        for i in 0..12 {
            sup.add(
                BotHandle::new(format!("b{i}"), sym(i), Box::new(AlwaysLong)),
                dec!(0.05),
            )
            .unwrap();
        }
        let bar_for = |i: usize, ts| {
            Bar::new(
                Venue::Coinbase,
                sym(i),
                Timeframe::H1,
                ts,
                Price(dec!(100)),
                Price(dec!(100)),
                Price(dec!(100)),
                Price(dec!(100)),
                Quantity(Decimal::ONE),
            )
        };

        let (mut approved, mut rate_rejected) = (0usize, 0usize);
        for i in 0..12 {
            sup.mark_to_market(dec!(100000000), t); // same second, as the runner re-marks
            let tick = sup.on_bar(&bar_for(i, t));
            approved += tick.orders.len();
            rate_rejected += tick
                .rejections
                .iter()
                .filter(|(_, c)| *c == "RISK.RATE_LIMIT")
                .count();
        }
        assert_eq!(
            approved, 10,
            "the per-second cap holds across separate ticks"
        );
        assert_eq!(rate_rejected, 2, "orders 11 and 12 hit the rate limit");

        // A new second resets the window, so a previously rate-rejected bot (still
        // flat) now gets through.
        let t2 = t + chrono::Duration::seconds(1);
        sup.mark_to_market(dec!(100000000), t2);
        let tick = sup.on_bar(&bar_for(11, t2));
        assert_eq!(
            tick.orders.len(),
            1,
            "the rate window reset on the new second"
        );
    }

    /// Gross exposure sums |position|·price across every bot and instrument —
    /// the account view's figure, not one hardcoded symbol. Longs and shorts add
    /// (gross), and a second instrument is included.
    #[test]
    fn gross_exposure_covers_every_bot_and_instrument() {
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(
            BotHandle::new("a", Symbol::new("BTC-USD").unwrap(), Box::new(NoOp)),
            dec!(0.3),
        )
        .unwrap();
        sup.add(
            BotHandle::new("b", Symbol::new("ETH-USD").unwrap(), Box::new(NoOp)),
            dec!(0.3),
        )
        .unwrap();
        sup.bots[0].position = dec!(2); // long BTC
        sup.bots[1].position = dec!(-3); // short ETH

        // |2|·100 + |-3|·100 = 500 — both instruments, shorts count gross.
        assert_eq!(sup.gross_exposure(Price(dec!(100))), dec!(500));
        // The old single-symbol helper still reports just BTC's net.
        assert_eq!(sup.exposure("BTC-USD", Price(dec!(100))), dec!(200));
    }

    /// A bot returning a non-finite target must not have its live position
    /// silently flattened — the invalid value is dropped, not coerced to 0.
    #[test]
    fn a_non_finite_target_does_not_flatten_the_position() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(BotHandle::new("nan", sym, Box::new(NanTarget)), dec!(0.5))
            .unwrap();
        sup.bots[0].position = dec!(2); // a live long

        let tick = sup.on_bar(&btc_bar(50_000.0));
        assert!(
            tick.orders.is_empty(),
            "a NaN target must produce no order, got {:?}",
            tick.orders
        );
        assert_eq!(sup.bots[0].position, dec!(2), "position is untouched");
    }

    /// A FINITE target beyond Decimal's range (|t| > ~7.9e28) passes the
    /// non-finite guard, but a naive `Decimal::try_from().unwrap_or_default()`
    /// would coerce it to 0 — the sizer's flatten signal — silently liquidating a
    /// live book. It must clamp to the sizer's [-1, 1] range instead, so a huge
    /// "max long" target sizes to full long, identical to target 1.0, never a
    /// flatten.
    #[test]
    fn a_finite_out_of_range_target_clamps_instead_of_flattening() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(
            BotHandle::new("huge", sym.clone(), Box::new(NoOp)),
            dec!(0.5),
        )
        .unwrap();
        sup.bots[0].position = dec!(2); // a live long
        let price = Price(dec!(50000));

        let huge = sup.size_target(0, 1e30, Venue::Coinbase, &sym, price);
        let maxed = sup.size_target(0, 1.0, Venue::Coinbase, &sym, price);
        let flatten = sup.size_target(0, 0.0, Venue::Coinbase, &sym, price);
        assert_eq!(
            huge, maxed,
            "a huge finite target clamps to 1.0 (max long), not to a flatten"
        );
        assert_ne!(
            huge, flatten,
            "the position must not be silently flattened by an out-of-range target"
        );
    }

    /// A bot may publish ONLY a signal it declared. `regime` is registered
    /// globally (another bot owns it), and the forging bot's type matches, so the
    /// registry+type gate in `observe_signal` alone would accept it — but the
    /// bot never declared `regime` in its own `publishes`, so it must be dropped.
    /// Otherwise one script forges another bot's signal, bypassing the static
    /// publish/subscribe cycle check.
    #[test]
    fn a_bot_cannot_publish_a_signal_it_did_not_declare() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        // Some other bot/source declared `regime` — it is in the global registry.
        sup.register_signal_specs(&[SignalSpec::new(
            "regime",
            crate::core::signal::SignalKind::Text,
            chrono::Duration::hours(1),
        )
        .unwrap()])
            .unwrap();
        sup.add(
            BotHandle::new("forger", sym, Box::new(ForgingBot)),
            dec!(0.5),
        )
        .unwrap();

        let tick = sup.on_bar(&btc_bar(50_000.0));
        assert!(
            tick.published.is_empty(),
            "an undeclared publish must be dropped, got {:?}",
            tick.published
        );
    }

    /// A scoped `flatten` must touch ONLY the named bots — flattening every bot
    /// pause/resume must not pull a bot out of an in-progress flatten — that would
    /// strand its open position (it then matches neither the Running nor the
    /// Flattening bar filter and its close is never emitted). The transition is
    /// refused and the bot stays Flattening so the close still fires.
    #[test]
    fn pause_or_resume_cannot_abandon_an_in_progress_flatten() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(BotHandle::new("m", sym, Box::new(NoOp)), dec!(0.3))
            .unwrap();
        sup.bots[0].position = dec!(2);

        sup.flatten(&["m".to_string()], Price(dec!(50000)));
        assert!(matches!(sup.bots[0].state, BotState::Flattening));

        // A pause of a flattening bot is refused and leaves the state untouched.
        assert_eq!(
            sup.pause(&["m".to_string()]),
            vec![("m".to_string(), false)]
        );
        assert!(
            matches!(sup.bots[0].state, BotState::Flattening),
            "still flattening"
        );
        // ...and so is a resume (which would otherwise cancel the flatten).
        assert_eq!(
            sup.resume(&["m".to_string()]),
            vec![("m".to_string(), false)]
        );
        assert!(matches!(sup.bots[0].state, BotState::Flattening));
    }

    /// A second bot sharing a name must be REFUSED — otherwise both size against
    /// the one surviving sleeve (double exposure), fills land on only the first
    /// (find-by-name), and the second's book diverges. The collision is invisible
    /// to the allocator (a map that just overwrites), so `add` must catch it.
    #[test]
    fn a_duplicate_bot_name_is_refused() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(
            BotHandle::new("momentum", sym.clone(), Box::new(NoOp)),
            dec!(0.3),
        )
        .unwrap();
        let err = sup
            .add(BotHandle::new("momentum", sym, Box::new(NoOp)), dec!(0.4))
            .expect_err("a duplicate name must be refused");
        assert!(err.to_string().contains("DUPLICATE_NAME"), "got {err}");
        // The second deploy neither added a handle nor overwrote the sleeve.
        assert_eq!(sup.bots.len(), 1, "no second handle");
    }

    /// on a per-bot request would silently liquidate positions the operator meant
    /// to leave open.
    #[test]
    fn a_scoped_flatten_leaves_unselected_bots_alone() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(BotHandle::new("a", sym.clone(), Box::new(NoOp)), dec!(0.3))
            .unwrap();
        sup.add(BotHandle::new("b", sym, Box::new(NoOp)), dec!(0.3))
            .unwrap();
        sup.bots[0].position = dec!(2);
        sup.bots[1].position = dec!(3);

        // Flatten only "a".
        let orders = sup.flatten(&["a".to_string()], Price(dec!(50000)));
        assert_eq!(
            orders.len(),
            1,
            "only one bot's close is emitted: {orders:?}"
        );
        assert_eq!(orders[0].0, "a");
        assert!(matches!(sup.bots[0].state, BotState::Flattening));
        // "b" is untouched — still running, position intact.
        assert!(
            matches!(sup.bots[1].state, BotState::Running),
            "unselected bot must not be flattened"
        );
        assert_eq!(sup.bots[1].position, dec!(3));

        // flatten_all still closes everything (delegates to flatten with all names).
        let all = sup.flatten_all(Price(dec!(50000)));
        assert!(
            all.iter().any(|(n, _)| n == "b"),
            "flatten_all covers b: {all:?}"
        );
    }

    /// The `flatten` regression: a flattening bot must actually close its
    /// position through the pipeline, then stop — not sit stranded.
    #[test]
    fn a_flattening_bot_closes_its_position_then_stops() {
        let mut sup = Supervisor::new(dec!(100000));
        let sym = Symbol::new("BTC-USD").unwrap();
        sup.add(BotHandle::new("b", sym, Box::new(NoOp)), dec!(0.5))
            .unwrap();

        // A long position, marked to flatten.
        sup.bots[0].position = dec!(2);
        sup.bots[0].state = BotState::Flattening;

        // The next bar emits a full closing sell through the gate + dispatch.
        let tick = sup.on_bar(&btc_bar(50_000.0));
        assert!(
            tick.orders
                .iter()
                .any(|(n, o)| n == "b" && o.side == Side::Sell && o.qty.0 == dec!(2)),
            "a flattening bot must emit its closing order: {:?}",
            tick.orders
        );

        // Applying that fill returns the bot to flat and stops it.
        sup.apply_fill("b", dec!(-2));
        assert_eq!(sup.bots[0].position, dec!(0));
        assert!(matches!(sup.bots[0].state, BotState::Stopped));
    }

    /// A flattening bot with no position has nothing to close and emits nothing.
    #[test]
    fn a_flat_flattening_bot_emits_no_order() {
        let mut sup = Supervisor::new(dec!(100000));
        let sym = Symbol::new("BTC-USD").unwrap();
        sup.add(BotHandle::new("b", sym, Box::new(NoOp)), dec!(0.5))
            .unwrap();
        sup.bots[0].state = BotState::Flattening; // position stays 0

        let tick = sup.on_bar(&btc_bar(50_000.0));
        assert!(tick.orders.is_empty(), "no position → no close order");
    }

    /// The daily-loss halt must fire once the account is marked down past the cap
    /// — the frozen-equity bug made it inert live (equity == day_start always, so
    /// loss was always 0). A small sleeve keeps the order under the concentration
    /// cap, isolating the daily-loss check.
    #[test]
    fn the_daily_loss_halt_fires_on_a_marked_drawdown() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let t = Utc.timestamp_opt(1_704_117_600, 0).unwrap();

        // Control: no drawdown → the bot's new long is allowed.
        let mut ok = Supervisor::new(dec!(100000));
        ok.add(
            BotHandle::new("a", sym.clone(), Box::new(AlwaysLong)),
            dec!(0.1),
        )
        .unwrap();
        ok.mark_to_market(dec!(100000), t);
        assert!(
            !ok.on_bar(&btc_bar(50_000.0)).orders.is_empty(),
            "with no drawdown the bot can open exposure (proves the order is otherwise allowed)"
        );

        // Marked down 6% (> the 5% cap), same UTC day → the halt blocks it.
        let mut halted = Supervisor::new(dec!(100000));
        halted
            .add(BotHandle::new("a", sym, Box::new(AlwaysLong)), dec!(0.1))
            .unwrap();
        halted.mark_to_market(dec!(100000), t); // anchor day_start
        halted.mark_to_market(dec!(94000), t); // same day, -6%
        let tick = halted.on_bar(&btc_bar(50_000.0));
        assert!(
            tick.orders.is_empty(),
            "the daily-loss halt must block new exposure after a 6% drawdown"
        );
        assert!(
            !tick.rejections.is_empty(),
            "the order should be recorded as a rejection, not silently dropped"
        );
    }

    /// Two bots hold offsetting legs in one instrument (A long, B short) so the
    /// net is flat. With the kill switch engaged, flattening BOTH must close each
    /// bot's own leg — even though each close moves the *net* away from zero and a
    /// net-only exemption would reject it, stranding both. `realize` threads each
    /// bot's own position so the per-bot exemption fires.
    #[test]
    fn offsetting_legs_both_flatten_through_the_kill_switch() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(
            BotHandle::new("long", sym.clone(), Box::new(NoOp)),
            dec!(0.4),
        )
        .unwrap();
        sup.add(BotHandle::new("short", sym, Box::new(NoOp)), dec!(0.4))
            .unwrap();

        // Offsetting legs: net exposure is flat. Sized so that un-netting one leg
        // stays under the 30% concentration cap (0.1 @ 50k = 5% of 100k equity),
        // isolating the kill-switch exemption this test is about — concentration
        // is a genuine net cap and is exercised separately.
        sup.bots[0].position = dec!(0.1);
        sup.bots[0].state = BotState::Flattening;
        sup.bots[1].position = dec!(-0.1);
        sup.bots[1].state = BotState::Flattening;

        // Engage the kill switch, then mark the book so the gate reads live state.
        sup.kill_switch = true;
        let bar = btc_bar(50_000.0);
        sup.mark_to_market(sup.equity, bar.ts_close);

        let tick = sup.on_bar(&bar);
        assert!(
            tick.orders
                .iter()
                .any(|(n, o)| n == "long" && o.side == Side::Sell && o.qty.0 == dec!(0.1)),
            "the long bot must close its own leg under the kill switch: {:?}",
            tick
        );
        assert!(
            tick.orders
                .iter()
                .any(|(n, o)| n == "short" && o.side == Side::Buy && o.qty.0 == dec!(0.1)),
            "the short bot must close its own leg under the kill switch: {:?}",
            tick
        );
        assert!(
            tick.rejections.is_empty(),
            "neither self-closing leg should be rejected: {:?}",
            tick.rejections
        );
    }

    /// **A gate rejection reaches the attached notifier.** With the kill switch
    /// engaged, an opening order is rejected; when a notifier is set, that code
    /// is pushed onto the bus and drained to the channel.
    #[tokio::test]
    async fn a_gate_rejection_is_pushed_to_the_notifier() {
        use crate::core::status::Severity;
        use crate::plugins::egress::notifier::{Notification, NotificationBus, Notifier};
        use std::time::Duration;

        // A notifier (threshold Info, so it sees every code) that forwards the
        // code it receives onto a channel the test awaits — deterministic, no
        // sleep.
        struct Forwarding(tokio::sync::mpsc::UnboundedSender<String>);
        #[async_trait::async_trait]
        impl Notifier for Forwarding {
            fn name(&self) -> &str {
                "test-forwarding"
            }
            fn threshold(&self) -> Severity {
                Severity::Info
            }
            async fn send(&self, n: &Notification) -> Result<()> {
                let _ = self.0.send(n.code.clone());
                Ok(())
            }
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (bus, worker) = NotificationBus::new(vec![Box::new(Forwarding(tx))], 16);
        tokio::spawn(worker);

        let sym = Symbol::new("BTC-USD").unwrap();
        let t = Utc.timestamp_opt(1_704_117_600, 0).unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.set_notifier(bus);
        sup.add(BotHandle::new("a", sym, Box::new(AlwaysLong)), dec!(0.1))
            .unwrap();
        // A registered signal the bot does NOT subscribe to, so an interleaved
        // `on_signal` produces no orders — an EMPTY realize that must not disturb
        // the dedup state.
        sup.register_source_signals(
            "feed",
            &[SignalSpec::text("regime", chrono::Duration::hours(6)).unwrap()],
        )
        .unwrap();
        sup.kill_switch = true; // opening orders are rejected
        sup.mark_to_market(dec!(100000), t);

        let tick = sup.on_bar(&btc_bar(50_000.0));
        assert!(
            !tick.rejections.is_empty(),
            "the kill switch rejects the opening order"
        );

        let code = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the notifier is reached within the timeout")
            .expect("a code was forwarded");
        assert_eq!(code, "RISK.KILL_SWITCH");

        // The halt persists: an interleaved between-bars signal the bot ignores
        // and two more rejecting bars all fall within the per-code cooldown, so
        // no further notification is sent — no per-bar storm, and (unlike the
        // earlier order-flow edge-trigger) nothing a realize does in between can
        // reintroduce one.
        let regime = crate::core::signal::SignalValue::immediate(
            crate::core::signal::SignalName::new("regime").unwrap(),
            btc_bar(50_000.0).ts_close,
            crate::core::signal::SignalDatum::Text("risk_off".into()),
        )
        .unwrap();
        sup.on_signal(&regime, Price(dec!(50000)));
        let _ = sup.on_bar(&btc_bar(50_000.0));
        let _ = sup.on_bar(&btc_bar(50_000.0));
        let repeat = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
        assert!(
            repeat.is_err(),
            "a persistent halt must not re-alert (even across empty signal ticks): {repeat:?}"
        );
    }

    /// **`alert()` pushes an off-gate-path halt to the notifier.** The
    /// UNVALUABLE_MARK halt arises in the runner, not the gate, so it reaches the
    /// bus via `alert` rather than a `Verdict::Reject`.
    #[tokio::test]
    async fn alert_pushes_an_off_gate_path_halt_to_the_notifier() {
        use crate::core::status::Severity;
        use crate::plugins::egress::notifier::{Notification, NotificationBus, Notifier};
        use std::time::Duration;

        struct Forwarding(tokio::sync::mpsc::UnboundedSender<String>);
        #[async_trait::async_trait]
        impl Notifier for Forwarding {
            fn name(&self) -> &str {
                "test-forwarding"
            }
            fn threshold(&self) -> Severity {
                Severity::Info
            }
            async fn send(&self, n: &Notification) -> Result<()> {
                let _ = self.0.send(n.code.clone());
                Ok(())
            }
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (bus, worker) = NotificationBus::new(vec![Box::new(Forwarding(tx))], 16);
        tokio::spawn(worker);
        let mut sup = Supervisor::new(dec!(100000));
        sup.set_notifier(bus);

        sup.alert("RISK.UNVALUABLE_MARK", "cannot value the account");

        let code = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("reached in time")
            .expect("a code");
        assert_eq!(code, "RISK.UNVALUABLE_MARK");
    }

    /// `alert()` with no notifier attached is a no-op (does not panic).
    #[test]
    fn alert_without_a_notifier_is_a_noop() {
        let mut sup = Supervisor::new(dec!(100000));
        sup.alert("RISK.UNVALUABLE_MARK", "no sink");
    }

    /// **Alerts are rate-limited PER CODE by a time cooldown.** The same code
    /// within the window is suppressed (no storm); a different code is not. Being
    /// time-based, the cooldown cannot be defeated by any order-flow interleaving
    /// (an empty signal tick, an allowed reducing order) — the gap that broke the
    /// earlier order-flow edge-trigger.
    #[tokio::test]
    async fn alerts_are_rate_limited_per_code() {
        use crate::core::status::Severity;
        use crate::plugins::egress::notifier::{Notification, NotificationBus, Notifier};
        use std::time::Duration;

        struct Forwarding(tokio::sync::mpsc::UnboundedSender<String>);
        #[async_trait::async_trait]
        impl Notifier for Forwarding {
            fn name(&self) -> &str {
                "test-forwarding"
            }
            fn threshold(&self) -> Severity {
                Severity::Info
            }
            async fn send(&self, n: &Notification) -> Result<()> {
                let _ = self.0.send(n.code.clone());
                Ok(())
            }
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (bus, worker) = NotificationBus::new(vec![Box::new(Forwarding(tx))], 16);
        tokio::spawn(worker);
        let mut sup = Supervisor::new(dec!(100000));
        sup.set_notifier(bus);

        sup.alert("RISK.KILL_SWITCH", "first");
        sup.alert("RISK.KILL_SWITCH", "again within the cooldown"); // suppressed
        sup.alert("RISK.DAILY_LOSS_HALT", "a different code"); // not suppressed

        let first = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("first alert in time")
            .expect("a code");
        assert_eq!(first, "RISK.KILL_SWITCH");
        // The next code delivered is the DIFFERENT one, not a repeat of KILL_SWITCH.
        let next = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("the different code in time")
            .expect("a code");
        assert_eq!(
            next, "RISK.DAILY_LOSS_HALT",
            "the repeated code was suppressed; a distinct code still pages"
        );
        let extra = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
        assert!(
            extra.is_err(),
            "no repeat of the cooled-down code: {extra:?}"
        );
    }

    /// With no notifier attached (the default), a rejection still records on the
    /// tick — the alert path is purely additive.
    #[test]
    fn a_rejection_without_a_notifier_still_records() {
        let sym = Symbol::new("BTC-USD").unwrap();
        let t = Utc.timestamp_opt(1_704_117_600, 0).unwrap();
        let mut sup = Supervisor::new(dec!(100000));
        sup.add(BotHandle::new("a", sym, Box::new(AlwaysLong)), dec!(0.1))
            .unwrap();
        sup.kill_switch = true;
        sup.mark_to_market(dec!(100000), t);
        let tick = sup.on_bar(&btc_bar(50_000.0));
        assert!(!tick.rejections.is_empty(), "rejection recorded, no panic");
    }
}
