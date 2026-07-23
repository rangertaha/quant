//! The host API a bot script sees, and nothing else.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::Duration;
use rhai::{Dynamic, Engine, Map, Scope, AST};
use rust_decimal::prelude::ToPrimitive;

use crate::core::signal::{SignalDatum, SignalKind, SignalName, SignalSpec};
use crate::core::{Bar, Error, Result};
use crate::data::indicators::{Ema, Indicator, Sma};
use crate::plugins::process::strategy::Strategy;

/// Shared handle to a script's current signal values and its pending
/// publications.
///
/// A `Mutex` not because two threads touch it — the event loop is
/// single-threaded — but because Rhai's registered functions must be `Sync`
/// under the crate's `sync` feature, and the accessor closures capture a clone
/// of this. The lock is always uncontended.
type Shared<T> = Arc<Mutex<T>>;

/// One indicator a script declared, e.g. `sma(20)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndicatorSpec {
    pub kind: String,
    pub period: usize,
}

impl IndicatorSpec {
    /// Build the incremental implementation.
    ///
    /// The SAME constructor the DataFusion window function uses — one
    /// implementation, two access paths. See `data::udwf`.
    pub fn build(&self) -> Result<Box<dyn Indicator>> {
        match self.kind.as_str() {
            "sma" => Ok(Box::new(Sma::new(self.period))),
            "ema" => Ok(Box::new(Ema::new(self.period))),
            other => Err(Error::Other(anyhow::anyhow!(
                "unknown indicator '{other}' (have: sma, ema)"
            ))),
        }
    }
}

/// What `config()` declared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotConfig {
    pub instrument: String,
    pub timeframe: String,
    /// Ordered so behaviour is deterministic regardless of script layout.
    pub indicators: BTreeMap<String, IndicatorSpec>,
    /// Signals this bot reads with `ctx.signal(name)`. Validated against the
    /// registry and against recorded history at submission — a bot subscribing
    /// to a signal that does not exist, or has no history over its backtest
    /// window, is refused before it runs.
    pub subscribe: Vec<SignalName>,
    /// Signals this bot produces with `ctx.publish(name, value)`. Declared, not
    /// inferred: the publish/subscribe graph must be knowable at submission to
    /// reject a cycle, and a value inferred at runtime is one the cycle check
    /// never saw.
    pub publishes: Vec<SignalSpec>,
}

/// A point a script emitted with `ctx.plot(series, x, y)` or `ctx.plot(series,
/// x, y, z)` — one vertex of a named line / point-graph. `z` is 0 for the 2-arg
/// (2D line) form. Collected in the bot's plot sink and read via
/// [`RhaiBot::drain_plots`]; wiring these through to the desktop app's charts is
/// a follow-up (there is no consumer yet).
#[derive(Debug, Clone, PartialEq)]
pub struct PlotPoint {
    pub series: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// Cap on points held in a bot's `ctx.plot` sink. There is no built-in consumer
/// yet, so this bounds memory for a bot that plots and never drains.
const MAX_PLOT_POINTS: usize = 50_000;

/// Cap on the number of indicators one bot may declare. Each backs a
/// `VecDeque::with_capacity(period)`, so the count — not just each period — must
/// be bounded to keep total eager allocation sane. Generous: real strategies use
/// a handful.
const MAX_INDICATORS: usize = 64;

/// A Rhai numeric argument as a finite `f64`: a float, or an int (a script
/// literal `1` is a Rhai int), rejecting NaN/Inf.
fn as_finite(d: &Dynamic) -> Option<f64> {
    let v = if d.is_float() {
        d.as_float().ok()?
    } else if d.is_int() {
        d.as_int().ok()? as f64
    } else {
        return None;
    };
    v.is_finite().then_some(v)
}

pub struct RhaiBot {
    name: String,
    engine: Engine,
    ast: AST,
    config: BotConfig,
    indicators: BTreeMap<String, Box<dyn Indicator>>,
    last_target: Option<f64>,
    /// Whether the script defines `on_signal(ctx, sig)`. Cached at compile so a
    /// signal arrival does not pay a function lookup on every value when most
    /// bots do not react immediately.
    has_on_signal: bool,
    /// The value of each subscribed signal, as the host staged it for the
    /// current bar. Read by `ctx.signal(name)`. A signal not present here reads
    /// as `()` — see `signal_or` for the safe-default idiom.
    current_signals: Shared<BTreeMap<String, Dynamic>>,
    /// Values the script published this bar, drained by the host afterwards.
    published: Shared<Vec<(String, Dynamic)>>,
    /// Points the script emitted with `ctx.plot(...)`, drained by the host. A
    /// script builds an x/y/(z) line or point-graph by pushing vertices.
    plots: Shared<Vec<PlotPoint>>,
    /// The original source, retained so the desktop app can show and re-edit it.
    /// Compiling drops nothing a `PUT` would need to reconstruct.
    source: String,
    /// Custom actions the script exposes: every `fn action_<name>()` it defines,
    /// captured at compile so listing them costs no re-parse. The stored name is
    /// without the `action_` prefix.
    actions: Vec<String>,
}

impl RhaiBot {
    /// Compile and validate a script.
    ///
    /// Everything that can be checked without market data is checked here —
    /// syntax, required handlers, indicator names. `quant validate` is exactly
    /// this call, so a bad bot fails at submission rather than at the first bar.
    pub fn compile(name: impl Into<String>, source: &str) -> Result<Self> {
        let mut engine = Engine::new();

        // Sandbox. Rhai is default-deny for I/O; these bound *our own* bugs —
        // a runaway loop must not stall the event loop while positions are open.
        engine.set_max_operations(500_000);
        engine.set_max_expr_depths(64, 64);
        engine.set_max_string_size(8 * 1024);
        engine.set_max_array_size(4096);
        engine.set_max_map_size(1024);
        // `eval` is a core-language keyword, not a registered function, so it
        // isn't caught by a "no filesystem/network function is registered"
        // check; it grants a script no capability beyond what it can already
        // write directly (still bound by the limits above), but disabling it
        // keeps the audit surface for any future script-source review minimal.
        engine.disable_symbol("eval");
        // Rhai's default print/debug handlers write straight to stdout with no
        // rate limit. A script looping `print()` inside `on_bar` is bounded by
        // `max_operations`/`max_string_size` per call, but `on_bar` runs every
        // bar forever — and the event loop is single-threaded (see below), so
        // a blocking, backpressured stdout (piped to a slow log collector, a
        // full disk) would stall bar processing for every bot, not just the
        // noisy one. Silently discarding output is the deliberate design here
        // — a bot's own event-store/signal-store trail is the audit log, not
        // console output.
        engine.on_print(|_| {});
        engine.on_debug(|_, _, _| {});

        // Indicator constructors, usable only inside config().
        for kind in ["sma", "ema"] {
            engine.register_fn(kind, move |period: i64| -> Map {
                let mut m = Map::new();
                m.insert("kind".into(), kind.into());
                m.insert("period".into(), Dynamic::from_int(period));
                m
            });
        }

        // Signal access. The value comes from `current_signals`, which the host
        // stages before each `on_bar` — NOT from `ctx`, so a script cannot forge
        // a signal by writing into its own context map.
        let current_signals: Shared<BTreeMap<String, Dynamic>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let published: Shared<Vec<(String, Dynamic)>> = Arc::new(Mutex::new(Vec::new()));

        let reads = current_signals.clone();
        // `ctx.signal("regime")` -> `signal(ctx, "regime")`. The `ctx` map is
        // taken by `&mut` and ignored: it exists only to make the method syntax
        // in docs/bots/index.md resolve. Absent -> `()`, which compares unequal to any
        // real value, so `ctx.signal("x") == "risk_off"` is safely false when
        // the signal has not arrived.
        engine.register_fn("signal", move |_ctx: &mut Map, name: &str| -> Dynamic {
            reads
                .lock()
                .expect("uncontended")
                .get(name)
                .cloned()
                .unwrap_or(Dynamic::UNIT)
        });

        let reads_or = current_signals.clone();
        // For a numeric signal, `ctx.signal("funding") > 0.01` would raise a
        // type error when the value is absent (`() > f64`). `signal_or` gives a
        // script a safe default: `ctx.signal_or("funding", 0.0) > 0.01`.
        engine.register_fn(
            "signal_or",
            move |_ctx: &mut Map, name: &str, default: Dynamic| -> Dynamic {
                reads_or
                    .lock()
                    .expect("uncontended")
                    .get(name)
                    .cloned()
                    .unwrap_or(default)
            },
        );

        let sink = published.clone();
        // `ctx.publish("regime", "risk_off")`. Collected here; the host applies
        // the one-bar lag and the cycle check elsewhere, so there is no path by
        // which publishing here can bypass either.
        engine.register_fn(
            "publish",
            move |_ctx: &mut Map, name: &str, value: Dynamic| {
                sink.lock()
                    .expect("uncontended")
                    .push((name.to_string(), value));
            },
        );

        // `ctx.plot("curve", x, y)` (2D line) or `ctx.plot("curve", x, y, z)`
        // (3D). A script builds a named x/y/(z) graph by pushing vertices,
        // collected here and read via `drain_plots`. Coordinates are coerced
        // int->float (a literal `1` is a Rhai int) and non-finite vertices are
        // dropped — a NaN would break any consumer, the same guard the target and
        // publish paths use.
        //
        // The sink is CAPPED: a caller that never drains (there is no built-in
        // consumer yet — see `drain_plots`) must not grow it without bound over a
        // long run. Points past the cap are dropped.
        let plots: Shared<Vec<PlotPoint>> = Arc::new(Mutex::new(Vec::new()));
        let plot2 = plots.clone();
        engine.register_fn(
            "plot",
            move |_ctx: &mut Map, series: &str, x: Dynamic, y: Dynamic| {
                if let (Some(x), Some(y)) = (as_finite(&x), as_finite(&y)) {
                    let mut v = plot2.lock().expect("uncontended");
                    if v.len() < MAX_PLOT_POINTS {
                        v.push(PlotPoint {
                            series: series.to_string(),
                            x,
                            y,
                            z: 0.0,
                        });
                    }
                }
            },
        );
        let plot3 = plots.clone();
        engine.register_fn(
            "plot",
            move |_ctx: &mut Map, series: &str, x: Dynamic, y: Dynamic, z: Dynamic| {
                if let (Some(x), Some(y), Some(z)) = (as_finite(&x), as_finite(&y), as_finite(&z)) {
                    let mut v = plot3.lock().expect("uncontended");
                    if v.len() >= MAX_PLOT_POINTS {
                        return;
                    }
                    v.push(PlotPoint {
                        series: series.to_string(),
                        x,
                        y,
                        z,
                    });
                }
            },
        );

        let ast = engine
            .compile(source)
            .map_err(|e| Error::Other(anyhow::anyhow!("VALIDATION.SCRIPT_COMPILE_ERROR: {e}")))?;

        let config = Self::read_config(&engine, &ast)?;
        let mut indicators = BTreeMap::new();
        for (key, spec) in &config.indicators {
            indicators.insert(key.clone(), spec.build()?);
        }

        // A script without on_bar can never trade; fail now, not at bar one.
        if !ast.iter_functions().any(|f| f.name == "on_bar") {
            return Err(Error::Other(anyhow::anyhow!(
                "VALIDATION.MISSING_HANDLER: script defines no on_bar(ctx)"
            )));
        }

        // `on_signal(ctx, sig)` is optional. A bot that subscribes to a signal
        // but defines no `on_signal` still reads it via `ctx.signal` in on_bar;
        // `on_signal` only adds the immediate-reaction path.
        let has_on_signal = ast
            .iter_functions()
            .any(|f| f.name == "on_signal" && f.params.len() == 2);

        // Custom actions: `fn action_<name>()` or `fn action_<name>(args)`. The
        // one-arg form receives the request body as a map (`args.threshold`);
        // the zero-arg form is a bare trigger. Anything with 2+ params can't be
        // invoked, so it is not listed. Deduped and sorted for a stable UI order.
        let mut actions: Vec<String> = ast
            .iter_functions()
            .filter(|f| f.name.starts_with("action_") && f.params.len() <= 1)
            .map(|f| f.name.trim_start_matches("action_").to_string())
            .collect();
        actions.sort_unstable();
        actions.dedup();

        Ok(RhaiBot {
            name: name.into(),
            engine,
            ast,
            config,
            indicators,
            last_target: None,
            has_on_signal,
            current_signals,
            published,
            plots,
            source: source.to_string(),
            actions,
        })
    }

    fn read_config(engine: &Engine, ast: &AST) -> Result<BotConfig> {
        if !ast.iter_functions().any(|f| f.name == "config") {
            return Err(Error::Other(anyhow::anyhow!(
                "VALIDATION.MISSING_HANDLER: script defines no config()"
            )));
        }

        let mut scope = Scope::new();
        let map: Map = engine
            .call_fn(&mut scope, ast, "config", ())
            .map_err(|e| Error::Other(anyhow::anyhow!("VALIDATION.BAD_CONFIG: {e}")))?;

        let get_str = |k: &str| -> String {
            map.get(k)
                .and_then(|v| v.clone().into_string().ok())
                .unwrap_or_default()
        };

        let mut indicators = BTreeMap::new();
        if let Some(decl) = map
            .get("indicators")
            .and_then(|v| v.clone().try_cast::<Map>())
        {
            // Bound the COUNT, not just each period. Each indicator backs a
            // `VecDeque::with_capacity(period)`; the per-period clamp caps one at
            // MAX_INDICATOR_PERIOD, but without a count cap a script could declare
            // ~max_map_size (1024) indicators at the cap and force ~hundreds of MB
            // of eager allocation. No real strategy needs more than a handful.
            if decl.len() > MAX_INDICATORS {
                return Err(Error::Other(anyhow::anyhow!(
                    "VALIDATION.BAD_CONFIG: too many indicators ({}, max {MAX_INDICATORS})",
                    decl.len()
                )));
            }
            for (key, value) in decl {
                let spec: Map = value.try_cast().ok_or_else(|| {
                    Error::Other(anyhow::anyhow!(
                        "VALIDATION.BAD_CONFIG: indicator '{key}' is not a declaration like sma(20)"
                    ))
                })?;
                let kind = spec
                    .get("kind")
                    .and_then(|v| v.clone().into_string().ok())
                    .unwrap_or_default();
                // Clamp the period to the shared cap: it backs
                // `VecDeque::with_capacity(period)`, so an absurd `sma(4000000000)`
                // in a script would abort the process on a failed allocation.
                let period = spec
                    .get("period")
                    .and_then(|v| v.as_int().ok())
                    .unwrap_or(0)
                    .clamp(1, crate::data::indicators::MAX_INDICATOR_PERIOD as i64)
                    as usize;
                indicators.insert(key.to_string(), IndicatorSpec { kind, period });
            }
        }

        let subscribe = Self::read_subscribe(&map)?;
        let publishes = Self::read_publishes(&map)?;

        Ok(BotConfig {
            instrument: get_str("instrument"),
            timeframe: get_str("timeframe"),
            indicators,
            subscribe,
            publishes,
        })
    }

    /// Parse `subscribe: ["funding_rate", "regime"]`.
    fn read_subscribe(map: &Map) -> Result<Vec<SignalName>> {
        let Some(list) = map.get("subscribe") else {
            return Ok(Vec::new());
        };
        let arr = list.clone().try_cast::<rhai::Array>().ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "VALIDATION.BAD_CONFIG: `subscribe` must be an array of signal names"
            ))
        })?;

        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item.into_string().map_err(|_| {
                Error::Other(anyhow::anyhow!(
                    "VALIDATION.BAD_CONFIG: `subscribe` entries must be strings"
                ))
            })?;
            let name = SignalName::new(s)?;
            // A bot listing the same signal twice is a copy-paste slip, not a
            // second subscription. Reject it rather than stage the value twice.
            if out.contains(&name) {
                return Err(Error::Other(anyhow::anyhow!(
                    "VALIDATION.BAD_CONFIG: signal '{name}' subscribed twice"
                )));
            }
            out.push(name);
        }
        Ok(out)
    }

    /// Parse `publish: #{ regime: #{ kind: "text", staleness: "2h" } }`.
    ///
    /// Staleness is required, not defaulted — a publisher must state how long
    /// its value stays meaningful, exactly as an external `SignalSource` must
    /// (see `SignalSpec`). Silently defaulting it would let a consumer's
    /// freshness check pass on a figure the publisher never vouched for.
    fn read_publishes(map: &Map) -> Result<Vec<SignalSpec>> {
        let Some(decl) = map.get("publish") else {
            return Ok(Vec::new());
        };
        let decl = decl.clone().try_cast::<Map>().ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "VALIDATION.BAD_CONFIG: `publish` must be a map of name -> declaration"
            ))
        })?;

        let mut out = Vec::with_capacity(decl.len());
        for (name, spec) in decl {
            let spec = spec.try_cast::<Map>().ok_or_else(|| {
                Error::Other(anyhow::anyhow!(
                    "VALIDATION.BAD_CONFIG: publish '{name}' must be like \
                     #{{ kind: \"text\", staleness: \"2h\" }}"
                ))
            })?;
            let kind_str = spec
                .get("kind")
                .and_then(|v| v.clone().into_string().ok())
                .unwrap_or_default();
            let kind: SignalKind = kind_str.parse().map_err(|_| {
                Error::Other(anyhow::anyhow!(
                    "VALIDATION.BAD_CONFIG: publish '{name}' kind must be \"float\" or \"text\""
                ))
            })?;
            let staleness = spec
                .get("staleness")
                .and_then(|v| v.clone().into_string().ok())
                .ok_or_else(|| {
                    Error::Other(anyhow::anyhow!(
                        "VALIDATION.BAD_CONFIG: publish '{name}' must declare `staleness`, e.g. \"2h\""
                    ))
                })?;
            out.push(SignalSpec::new(
                name.to_string(),
                kind,
                parse_duration(&staleness)?,
            )?);
        }
        Ok(out)
    }

    pub fn config(&self) -> &BotConfig {
        &self.config
    }

    /// Hot-reload the decision logic from new source, in place.
    ///
    /// Compilation and validation are identical to `compile`, so a syntax error
    /// or a missing handler is caught here and the running script is left
    /// untouched — a broken edit never takes a live bot down.
    ///
    /// A reload swaps `on_bar`/`on_signal`/`config`/actions wholesale but may not
    /// change what the supervisor wired in at deploy: the **instrument** (bar
    /// routing) and the **signal contract** (`subscribe`/`publishes`, registered
    /// in the `SignalRegistry`). Those cannot be re-registered from here, so a
    /// change to them is refused rather than silently dropped — it needs a
    /// redeploy. The target memo is reset so the first bar after a reload
    /// re-evaluates cleanly instead of being suppressed as "unchanged".
    pub fn reload(&mut self, source: &str) -> Result<()> {
        let fresh = RhaiBot::compile(self.name.clone(), source)?;

        if fresh.config.instrument != self.config.instrument {
            return Err(Error::Other(anyhow::anyhow!(
                "SCRIPT.RELOAD_CONTRACT_CHANGED: instrument changed {} -> {} (redeploy required)",
                self.config.instrument,
                fresh.config.instrument
            )));
        }
        if fresh.config.subscribe != self.config.subscribe
            || fresh.config.publishes != self.config.publishes
        {
            return Err(Error::Other(anyhow::anyhow!(
                "SCRIPT.RELOAD_CONTRACT_CHANGED: the signal contract (subscribe/publishes) \
                 changed (redeploy required)"
            )));
        }

        // Adopt the freshly compiled script; identity (name) is kept.
        self.engine = fresh.engine;
        self.ast = fresh.ast;
        self.config = fresh.config;
        self.indicators = fresh.indicators;
        self.has_on_signal = fresh.has_on_signal;
        self.current_signals = fresh.current_signals;
        self.published = fresh.published;
        self.plots = fresh.plots;
        self.source = fresh.source;
        self.actions = fresh.actions;
        self.last_target = None;
        Ok(())
    }

    /// Turn a handler's return value into a validated target, or `None`.
    ///
    /// Shared by `on_bar` and `on_signal` so both apply the identical guards: a
    /// non-`float` return is "no change"; a non-finite target is refused (NaN
    /// fails every range comparison, so a clamp alone would pass it through);
    /// the result is clamped to `[-1, 1]`; and an unchanged target emits nothing,
    /// so an idle handler does not churn orders.
    fn finalize_target(&mut self, result: Dynamic) -> Option<f64> {
        // A script literal `1`/`0` is a Rhai int, and `as_float()` fails on it —
        // so the natural `if fast > slow { 1 } else { 0 }` would be read as "no
        // change" every bar and the bot would never take a position. Coerce
        // int->float here, the same way `drain_published` does for signals.
        let target = if result.is_float() {
            result.as_float().ok()?
        } else if result.is_int() {
            result.as_int().ok()? as f64
        } else {
            return None;
        };
        if !target.is_finite() {
            tracing::warn!(bot = %self.name, "SCRIPT.BAD_TARGET: non-finite target");
            return None;
        }
        let target = target.clamp(-1.0, 1.0);
        if self.last_target == Some(target) {
            return None;
        }
        self.last_target = Some(target);
        Some(target)
    }
}

/// Parse a compact duration like `30s`, `5m`, `2h`, `1d`.
///
/// A dedicated tiny parser rather than a dependency: the grammar is one number
/// and one unit, and the failure message should name the field, not surface a
/// library's error.
pub fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim();
    let (num, unit) = s.split_at(
        s.find(|c: char| !c.is_ascii_digit())
            .ok_or_else(|| bad_duration(s))?,
    );
    let n: i64 = num.parse().map_err(|_| bad_duration(s))?;
    if n <= 0 {
        return Err(bad_duration(s));
    }
    // Use the fallible `try_*` constructors: the plain `Duration::seconds/…`
    // PANIC when the value overflows chrono's internal range, and `s` is
    // attacker-controlled (a bot's `staleness`/`poll` config, reached from
    // compile, the PUT bot-source reload — which holds the supervisor lock — and
    // signal-source configs). An out-of-range magnitude is a clean rejection,
    // never a host panic.
    let dur = match unit {
        "s" => Duration::try_seconds(n),
        "m" => Duration::try_minutes(n),
        "h" => Duration::try_hours(n),
        "d" => Duration::try_days(n),
        _ => return Err(bad_duration(s)),
    };
    dur.ok_or_else(|| bad_duration(s))
}

fn bad_duration(s: &str) -> Error {
    Error::Other(anyhow::anyhow!(
        "VALIDATION.BAD_CONFIG: '{s}' is not a duration (use e.g. 30s, 5m, 2h, 1d)"
    ))
}

impl RhaiBot {
    /// Take (and clear) every point the script emitted with `ctx.plot(...)`.
    /// The intended consumer is a host/API path that surfaces them to the desktop
    /// charts, which is not wired yet — until it is, callers that plot should
    /// drain periodically so the (capped) sink does not stay full. RhaiBot-specific
    /// (only scripts plot), so it lives outside the `Strategy` trait.
    pub fn drain_plots(&mut self) -> Vec<PlotPoint> {
        std::mem::take(&mut *self.plots.lock().expect("uncontended"))
    }
}

impl Strategy for RhaiBot {
    fn name(&self) -> &str {
        &self.name
    }

    fn source(&self) -> Option<&str> {
        Some(&self.source)
    }

    fn actions(&self) -> Vec<String> {
        self.actions.clone()
    }

    fn reload_source(&mut self, source: &str) -> Result<()> {
        self.reload(source)
    }

    /// Invoke `action_<name>(...)` and return its value as JSON.
    ///
    /// The call runs against the same sandboxed engine as `on_bar`, with a fresh
    /// scope, so an action is a pure named computation — it cannot place an order
    /// or resize a position. A one-arg action receives `args` (the request body)
    /// as a map; a zero-arg action ignores it. An unknown action is rejected
    /// before any call.
    fn run_action(&mut self, name: &str, args: &serde_json::Value) -> Result<serde_json::Value> {
        if !self.actions.iter().any(|a| a == name) {
            return Err(Error::Other(anyhow::anyhow!(
                "SCRIPT.NO_SUCH_ACTION: {name}"
            )));
        }
        let fname = format!("action_{name}");
        // Dispatch on the declared arity, captured the same way `actions` was.
        let takes_args = self
            .ast
            .iter_functions()
            .any(|f| f.name == fname && f.params.len() == 1);
        let mut scope = Scope::new();
        let result: Dynamic = if takes_args {
            self.engine
                .call_fn(&mut scope, &self.ast, &fname, (json_to_dynamic(args),))
        } else {
            self.engine.call_fn(&mut scope, &self.ast, &fname, ())
        }
        .map_err(|e| Error::Other(anyhow::anyhow!("SCRIPT.ACTION_FAILED: {e}")))?;
        Ok(dynamic_to_json(result))
    }

    fn subscriptions(&self) -> &[SignalName] {
        &self.config.subscribe
    }

    fn publications(&self) -> Vec<SignalName> {
        self.config
            .publishes
            .iter()
            .map(|s| s.name.clone())
            .collect()
    }

    /// Stage a signal's current value for the next `on_bar`.
    ///
    /// The supervisor calls this for each subscribed signal before driving the
    /// bar, having already applied the one-bar visibility lag and the freshness
    /// check. By the time a value reaches here it is one the bot may legitimately
    /// act on; the script cannot second-guess or bypass that.
    fn set_signal(&mut self, name: &SignalName, value: &SignalDatum) {
        let dynamic = match value {
            SignalDatum::Float(v) => Dynamic::from_float(*v),
            SignalDatum::Text(s) => s.clone().into(),
        };
        self.current_signals
            .lock()
            .expect("uncontended")
            .insert(name.to_string(), dynamic);
    }

    /// Forget every staged signal.
    ///
    /// Called between bars so a value that has fallen out of visibility or gone
    /// stale is genuinely gone — leaving the previous bar's value staged would
    /// let a bot read a figure the freshness check already rejected.
    fn clear_signals(&mut self) {
        self.current_signals.lock().expect("uncontended").clear();
    }

    /// Take everything the last `on_bar` published.
    ///
    /// Values the script could not have produced as a declared type (a `publish`
    /// of an array, say) are dropped with a warning rather than propagated —
    /// the same stance `collect` takes toward a misbehaving external source.
    fn drain_published(&mut self) -> Vec<(SignalName, SignalDatum)> {
        let raw = std::mem::take(&mut *self.published.lock().expect("uncontended"));
        let mut out = Vec::with_capacity(raw.len());
        for (name, value) in raw {
            let Ok(name) = SignalName::new(name) else {
                continue;
            };
            let datum = if value.is_float() {
                // Refuse a non-finite published value. A NaN/Inf is a finite-typed
                // FLOAT, so it passes `is_float()`; left through it poisons every
                // downstream comparison (NaN compares false to everything), the
                // same reason `finalize_target` refuses non-finite targets.
                value
                    .as_float()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(SignalDatum::Float)
            } else if value.is_int() {
                // A script literal `1` is an int; treat it as a float signal.
                value.as_int().ok().map(|i| SignalDatum::Float(i as f64))
            } else if value.is_string() {
                value.into_string().ok().map(SignalDatum::Text)
            } else {
                None
            };
            match datum {
                Some(d) => out.push((name, d)),
                None => tracing::warn!(
                    bot = %self.name,
                    signal = %name,
                    "DATA.BAD_SIGNAL: published a value that is neither number nor text"
                ),
            }
        }
        out
    }

    fn on_bar(&mut self, bar: &Bar) -> Option<f64> {
        let close = bar.close.0.to_f64()?;

        // EVERY indicator sees EVERY bar. Short-circuiting here — returning
        // as soon as one is unconverged — would mean later indicators never
        // receive that bar, permanently desyncing them from the stream. They
        // would then compute plausible, wrong values forever.
        let mut values = Vec::with_capacity(self.indicators.len());
        for (key, ind) in self.indicators.iter_mut() {
            values.push((key.clone(), ind.update(close)));
        }

        // Only decide once all of them are converged; acting on a half-warmed
        // indicator is acting on seed bias.
        let mut ctx = Map::new();
        for (key, value) in values {
            ctx.insert(key.as_str().into(), Dynamic::from_float(value?));
        }
        // Expose the raw close, but do NOT clobber an indicator the script
        // deliberately named `close` — that would silently feed it the last price
        // where it believes it is reading its own (e.g. averaged) value.
        ctx.entry("close".into())
            .or_insert_with(|| Dynamic::from_float(close));

        let mut scope = Scope::new();
        let result: Dynamic = self
            .engine
            .call_fn(&mut scope, &self.ast, "on_bar", (ctx,))
            .map_err(|e| {
                tracing::warn!(bot = %self.name, "SCRIPT.RUNTIME_ERROR: {e}");
            })
            .ok()?;

        self.finalize_target(result)
    }

    fn on_signal(&mut self, name: &SignalName, value: &SignalDatum) -> Option<f64> {
        if !self.has_on_signal {
            return None;
        }

        // The triggering value, handed to the script as `sig`. Unlike `on_bar`,
        // no indicators are recomputed — a signal arrival is not a bar, and a
        // bot reacting to it acts on the value plus whatever `ctx.signal` reads.
        let mut sig = Map::new();
        sig.insert("name".into(), name.as_str().into());
        sig.insert(
            "value".into(),
            match value {
                SignalDatum::Float(v) => Dynamic::from_float(*v),
                SignalDatum::Text(s) => s.clone().into(),
            },
        );

        let mut scope = Scope::new();
        let result: Dynamic = self
            .engine
            .call_fn(&mut scope, &self.ast, "on_signal", (Map::new(), sig))
            .map_err(|e| {
                tracing::warn!(bot = %self.name, "SCRIPT.RUNTIME_ERROR: {e}");
            })
            .ok()?;

        self.finalize_target(result)
    }
}

/// Convert JSON action arguments into a Rhai value the script can read.
///
/// The inverse of `dynamic_to_json`, hand-mapped for the same reason (no Rhai
/// `serde` feature). An integer that fits `i64` stays an int; every other number
/// becomes a float, matching how a script author writes numeric literals.
fn json_to_dynamic(v: &serde_json::Value) -> Dynamic {
    use serde_json::Value;
    match v {
        Value::Null => Dynamic::UNIT,
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => n
            .as_i64()
            .map(Dynamic::from_int)
            .unwrap_or_else(|| Dynamic::from_float(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => s.clone().into(),
        Value::Array(a) => {
            let arr: rhai::Array = a.iter().map(json_to_dynamic).collect();
            Dynamic::from_array(arr)
        }
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, val) in o {
                m.insert(k.as_str().into(), json_to_dynamic(val));
            }
            Dynamic::from_map(m)
        }
    }
}

/// Convert a Rhai value to JSON for an action's result.
///
/// The crate is built without Rhai's `serde` feature, so this maps the value
/// kinds a script can actually return by hand; anything exotic falls back to its
/// display form rather than being dropped.
fn dynamic_to_json(d: Dynamic) -> serde_json::Value {
    use serde_json::Value;
    if d.is_unit() {
        return Value::Null;
    }
    if let Ok(b) = d.as_bool() {
        return Value::Bool(b);
    }
    if let Ok(i) = d.as_int() {
        return Value::from(i);
    }
    if let Ok(f) = d.as_float() {
        return serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null);
    }
    if d.is_string() {
        return Value::String(d.into_string().unwrap_or_default());
    }
    if let Some(arr) = d.clone().try_cast::<rhai::Array>() {
        return Value::Array(arr.into_iter().map(dynamic_to_json).collect());
    }
    if let Some(map) = d.clone().try_cast::<Map>() {
        return Value::Object(
            map.into_iter()
                .map(|(k, v)| (k.to_string(), dynamic_to_json(v)))
                .collect(),
        );
    }
    Value::String(d.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use chrono::{TimeZone, Utc};
    use rust_decimal::Decimal;

    pub(super) const SMA_CROSS: &str = r#"
        fn config() {
            #{ instrument: "BTC-USD", timeframe: "1h",
               indicators: #{ fast: sma(2), slow: sma(4) } }
        }
        fn on_bar(ctx) {
            if ctx.fast > ctx.slow { 1.0 } else { 0.0 }
        }
    "#;

    pub(super) fn bar(close: f64, i: i64) -> Bar {
        let p = Price(Decimal::try_from(close).unwrap());
        Bar::new(
            Venue::Coinbase,
            Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
            Utc.timestamp_opt(1_704_117_600 + i * 3600, 0).unwrap(),
            p,
            p,
            p,
            p,
            Quantity(Decimal::ONE),
        )
    }

    #[test]
    fn a_scripted_bot_exposes_its_source_and_actions() {
        let src = r#"
            fn config() { #{ instrument: "BTC-USD", timeframe: "1h" } }
            fn on_bar(ctx) { 0.0 }
            fn action_ping() { "pong" }
            fn action_answer() { 42 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.source(), Some(src));
        // Sorted, de-prefixed.
        assert_eq!(
            bot.actions(),
            vec!["answer".to_string(), "ping".to_string()]
        );
        let no_args = serde_json::Value::Null;
        assert_eq!(
            bot.run_action("ping", &no_args).unwrap(),
            serde_json::json!("pong")
        );
        assert_eq!(
            bot.run_action("answer", &no_args).unwrap(),
            serde_json::json!(42)
        );
    }

    #[test]
    fn a_one_arg_action_receives_the_request_body() {
        let src = r#"
            fn config() { #{ instrument: "BTC-USD" } }
            fn on_bar(ctx) { 0.0 }
            fn action_scale(args) { args.factor * 2 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        // The one-arg action is listed exactly like a zero-arg one.
        assert_eq!(bot.actions(), vec!["scale".to_string()]);
        let args = serde_json::json!({ "factor": 21 });
        assert_eq!(
            bot.run_action("scale", &args).unwrap(),
            serde_json::json!(42)
        );
    }

    #[test]
    fn a_zero_arg_action_ignores_a_body() {
        let src = r#"
            fn config() { #{ instrument: "BTC-USD" } }
            fn on_bar(ctx) { 0.0 }
            fn action_ping() { "pong" }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        // Sending args to a zero-arg action is harmless — they are simply unused.
        let args = serde_json::json!({ "ignored": true });
        assert_eq!(
            bot.run_action("ping", &args).unwrap(),
            serde_json::json!("pong")
        );
    }

    #[test]
    fn an_unknown_action_is_rejected_and_a_plain_bot_has_none() {
        let src = r#"
            fn config() { #{ instrument: "BTC-USD" } }
            fn on_bar(ctx) { 0.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert!(bot.actions().is_empty());
        assert!(bot.run_action("nope", &serde_json::Value::Null).is_err());
    }

    #[test]
    fn a_custom_action_cannot_place_an_order() {
        // An action returns a value; there is no order channel in the sandbox.
        let src = r#"
            fn config() { #{ instrument: "BTC-USD" } }
            fn on_bar(ctx) { 0.0 }
            fn action_note() { #{ ok: true, n: 3 } }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        let v = bot.run_action("note", &serde_json::Value::Null).unwrap();
        assert_eq!(v["ok"], serde_json::json!(true));
        assert_eq!(v["n"], serde_json::json!(3));
    }

    #[test]
    fn config_is_read_from_the_script() {
        let bot = RhaiBot::compile("t", SMA_CROSS).unwrap();
        assert_eq!(bot.config().instrument, "BTC-USD");
        assert_eq!(bot.config().timeframe, "1h");
        assert_eq!(bot.config().indicators.len(), 2);
        assert_eq!(bot.config().indicators["fast"].period, 2);
        assert_eq!(bot.config().indicators["slow"].kind, "sma");
    }

    #[test]
    fn a_syntax_error_fails_at_compile_not_at_the_first_bar() {
        let err = RhaiBot::compile("t", "fn config( { }")
            .err()
            .expect("should fail");
        assert!(err.to_string().contains("SCRIPT_COMPILE_ERROR"));
    }

    #[test]
    fn a_missing_handler_is_rejected() {
        let src = r#"fn config() { #{ instrument: "BTC-USD" } }"#;
        let err = RhaiBot::compile("t", src).err().expect("should fail");
        assert!(err.to_string().contains("MISSING_HANDLER"));
    }

    #[test]
    fn an_unknown_indicator_is_rejected_at_compile() {
        let src = r#"
            fn config() { #{ indicators: #{ x: sma(2) } } }
            fn on_bar(ctx) { 0.0 }
        "#;
        assert!(RhaiBot::compile("t", src).is_ok());

        let bad = r#"
            fn config() { #{ indicators: #{ x: #{ kind: "nope", period: 2 } } } }
            fn on_bar(ctx) { 0.0 }
        "#;
        assert!(RhaiBot::compile("t", bad).is_err());
    }

    /// The indicator COUNT is capped, not just each period — otherwise a script
    /// could declare ~max_map_size indicators at the period cap and force hundreds
    /// of MB of eager `VecDeque::with_capacity` allocation. Exactly the cap
    /// compiles; one over is rejected before any allocation.
    #[test]
    fn too_many_indicators_are_rejected_at_compile() {
        let script = |n: usize| {
            let entries = (0..n)
                .map(|i| format!("i{i}: sma(2)"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "fn config() {{ #{{ instrument: \"BTC-USD\", timeframe: \"1h\", \
                 indicators: #{{ {entries} }} }} }}\n fn on_bar(ctx) {{ 0.0 }}"
            )
        };
        assert!(
            RhaiBot::compile("t", &script(MAX_INDICATORS)).is_ok(),
            "exactly the cap compiles"
        );
        match RhaiBot::compile("t", &script(MAX_INDICATORS + 1)) {
            Err(e) => assert!(
                e.to_string().contains("too many indicators"),
                "names the limit: {e}"
            ),
            Ok(_) => panic!("one over the cap must be rejected"),
        }
    }

    #[test]
    fn emits_nothing_until_every_indicator_converges() {
        let mut bot = RhaiBot::compile("t", SMA_CROSS).unwrap();
        for i in 0..3 {
            assert_eq!(bot.on_bar(&bar(100.0, i)), None);
        }
        assert!(bot.on_bar(&bar(100.0, 3)).is_some());
    }

    #[test]
    fn only_emits_on_a_change() {
        let mut bot = RhaiBot::compile("t", SMA_CROSS).unwrap();
        let mut n = 0;
        for i in 0..40 {
            if bot.on_bar(&bar(100.0, i)).is_some() {
                n += 1;
            }
        }
        assert_eq!(n, 1);
    }

    /// A script cannot escape the sandbox into an infinite loop.
    #[test]
    fn a_runaway_loop_is_stopped_not_hung() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { loop { } }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        // Returns None (error logged) rather than hanging the process.
        assert_eq!(bot.on_bar(&bar(100.0, 0)), None);
    }

    #[test]
    fn a_non_finite_target_is_rejected() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { 0.0 / 0.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), None);
    }

    #[test]
    fn targets_are_clamped_to_the_valid_range() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { 42.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), Some(1.0));
    }

    /// A script has no binding through which to reach the outside world.
    #[test]
    fn scripts_cannot_reach_the_filesystem() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { open_file("/etc/passwd"); 0.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), None, "no such function exists");
    }

    /// `eval` is a core-language keyword, not a registered function, so it
    /// isn't caught by the "no such function exists" check above — it must be
    /// disabled explicitly (`disable_symbol`), which rejects it at COMPILE
    /// time (even earlier than a runtime "no such function" failure would).
    #[test]
    fn eval_is_disabled() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { eval("1 + 1"); 0.0 }
        "#;
        let err = RhaiBot::compile("t", src).err().expect("should fail");
        assert!(
            err.to_string().contains("eval") && err.to_string().contains("disabled"),
            "got {err}"
        );
    }

    /// Rhai's default `print`/`debug` handlers write straight to stdout with
    /// no rate limit — a script looping print() inside `on_bar` runs every
    /// bar forever, and a backpressured stdout would stall bar processing for
    /// every bot (the event loop is single-threaded). `on_print`/`on_debug`
    /// are overridden to discard output; this only proves the override
    /// doesn't break otherwise-valid scripts (`print`/`debug` are still
    /// callable, just silently discarded) — verified by code inspection, not
    /// a stdout-capture assertion, since redirecting process-wide stdout in a
    /// parallel test suite is its own source of flakiness.
    #[test]
    fn print_and_debug_do_not_break_a_script() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) {
                print("noisy");
                debug("also noisy");
                1.0
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), Some(1.0));
    }

    // -- signals -----------------------------------------------------------

    #[test]
    fn subscribe_is_read_from_config() {
        let src = r#"
            fn config() {
                #{ indicators: #{ a: sma(1) },
                   subscribe: ["funding_rate", "regime"] }
            }
            fn on_bar(ctx) { 0.0 }
        "#;
        let bot = RhaiBot::compile("t", src).unwrap();
        let names: Vec<String> = bot
            .config()
            .subscribe
            .iter()
            .map(|n| n.to_string())
            .collect();
        assert_eq!(names, vec!["funding_rate", "regime"]);
    }

    #[test]
    fn a_bad_signal_name_in_subscribe_is_rejected_at_compile() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["Funding Rate"] } }
            fn on_bar(ctx) { 0.0 }
        "#;
        assert!(RhaiBot::compile("t", src).is_err());
    }

    #[test]
    fn subscribing_to_the_same_signal_twice_is_rejected() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["regime", "regime"] } }
            fn on_bar(ctx) { 0.0 }
        "#;
        assert!(RhaiBot::compile("t", src).is_err());
    }

    /// The documented text idiom: `ctx.signal("regime") == "risk_off"`.
    #[test]
    fn a_script_reads_a_staged_text_signal() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["regime"] } }
            fn on_bar(ctx) {
                if ctx.signal("regime") == "risk_off" { 0.0 } else { 1.0 }
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();

        // No signal staged yet: the guard is false, target is 1.0.
        assert_eq!(bot.on_bar(&bar(100.0, 0)), Some(1.0));

        bot.set_signal(
            &SignalName::new("regime").unwrap(),
            &SignalDatum::Text("risk_off".into()),
        );
        assert_eq!(bot.on_bar(&bar(100.0, 1)), Some(0.0), "risk_off flattens");
    }

    /// An absent signal reads as `()`, which is safely unequal to any value.
    #[test]
    fn an_absent_signal_compares_unequal_rather_than_erroring() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["regime"] } }
            fn on_bar(ctx) {
                if ctx.signal("regime") == "risk_off" { 0.0 } else { 1.0 }
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(
            bot.on_bar(&bar(100.0, 0)),
            Some(1.0),
            "no error, guard false"
        );
    }

    /// The float idiom needs a default, or `() > 0.01` would raise a type error.
    #[test]
    fn signal_or_gives_a_numeric_default_when_absent() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["funding_rate"] } }
            fn on_bar(ctx) {
                if ctx.signal_or("funding_rate", 0.0) > 0.01 { 0.0 } else { 1.0 }
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(
            bot.on_bar(&bar(100.0, 0)),
            Some(1.0),
            "default 0.0, not > 0.01"
        );

        bot.set_signal(
            &SignalName::new("funding_rate").unwrap(),
            &SignalDatum::Float(0.02),
        );
        assert_eq!(bot.on_bar(&bar(100.0, 1)), Some(0.0), "0.02 > 0.01");
    }

    /// A staged value must not linger: once cleared, the guard falls back.
    #[test]
    fn cleared_signals_are_forgotten() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["regime"] } }
            fn on_bar(ctx) {
                if ctx.signal("regime") == "risk_off" { 0.0 } else { 1.0 }
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        bot.set_signal(
            &SignalName::new("regime").unwrap(),
            &SignalDatum::Text("risk_off".into()),
        );
        assert_eq!(bot.on_bar(&bar(100.0, 0)), Some(0.0));

        bot.clear_signals();
        assert_eq!(
            bot.on_bar(&bar(100.0, 1)),
            Some(1.0),
            "value no longer staged"
        );
    }

    #[test]
    fn a_script_publishes_a_value() {
        let src = r#"
            fn config() {
                #{ indicators: #{ a: sma(1) },
                   publish: #{ regime: #{ kind: "text", staleness: "2h" } } }
            }
            fn on_bar(ctx) {
                ctx.publish("regime", "risk_off");
                1.0
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();

        assert_eq!(bot.config().publishes.len(), 1);
        assert_eq!(bot.config().publishes[0].name.as_str(), "regime");

        bot.on_bar(&bar(100.0, 0));
        let published = bot.drain_published();
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].0.as_str(), "regime");
        assert_eq!(published[0].1, SignalDatum::Text("risk_off".into()));

        assert!(bot.drain_published().is_empty(), "drained, not repeated");
    }

    #[test]
    fn publish_without_staleness_is_rejected() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, publish: #{ regime: #{ kind: "text" } } } }
            fn on_bar(ctx) { 0.0 }
        "#;
        let err = RhaiBot::compile("t", src).err().expect("must fail");
        assert!(err.to_string().contains("staleness"), "{err}");
    }

    #[test]
    fn a_published_int_literal_becomes_a_float_signal() {
        let src = r#"
            fn config() {
                #{ indicators: #{ a: sma(1) },
                   publish: #{ score: #{ kind: "float", staleness: "1h" } } }
            }
            fn on_bar(ctx) { ctx.publish("score", 42); 0.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        bot.on_bar(&bar(100.0, 0));
        assert_eq!(bot.drain_published()[0].1, SignalDatum::Float(42.0));
    }

    /// A published non-finite float (NaN/Inf) is refused, not propagated into the
    /// signal graph where it would poison every downstream comparison.
    #[test]
    fn a_published_non_finite_value_is_dropped() {
        let src = r#"
            fn config() {
                #{ indicators: #{ a: sma(1) },
                   publish: #{ score: #{ kind: "float", staleness: "1h" } } }
            }
            fn on_bar(ctx) { ctx.publish("score", 0.0/0.0); 0.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        bot.on_bar(&bar(100.0, 0));
        assert!(
            bot.drain_published().is_empty(),
            "a NaN publish must be dropped, not emitted"
        );
    }

    /// A script builds a line/point graph with `ctx.plot(...)` — the 2-arg (2D)
    /// and 3-arg (3D) forms both work, int coords are coerced, and a non-finite
    /// vertex is dropped.
    #[test]
    fn a_script_plots_points_for_a_graph() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) {
                for i in 0..3 {
                    ctx.plot("line", i, i * i);          // 2D, int coords
                }
                ctx.plot("cloud", 1.5, 2.5, 3.5);        // 3D
                ctx.plot("bad", 0.0/0.0, 1.0);           // non-finite -> dropped
                0.0
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        bot.on_bar(&bar(100.0, 0));
        let pts = bot.drain_plots();
        // 3 line points + 1 cloud point; the non-finite one is dropped.
        assert_eq!(pts.len(), 4, "got {pts:?}");
        let line: Vec<_> = pts.iter().filter(|p| p.series == "line").collect();
        assert_eq!(line.len(), 3);
        assert_eq!((line[2].x, line[2].y, line[2].z), (2.0, 4.0, 0.0));
        let cloud = pts.iter().find(|p| p.series == "cloud").unwrap();
        assert_eq!((cloud.x, cloud.y, cloud.z), (1.5, 2.5, 3.5));
        assert!(pts.iter().all(|p| p.series != "bad"), "non-finite dropped");
        // Draining empties the sink.
        assert!(bot.drain_plots().is_empty());
    }

    /// An integer target (`1`/`0`, the natural literal) is taken as a position,
    /// not silently ignored as "no change" — else the bot never trades.
    #[test]
    fn an_integer_target_is_taken_as_a_position() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) } } }
            fn on_bar(ctx) { if ctx.close > 0 { 1 } else { 0 } }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(
            bot.on_bar(&bar(100.0, 0)),
            Some(1.0),
            "int 1 is a full long"
        );
    }

    /// An indicator the script named `close` must feed the script ITS value (the
    /// average), not be silently overwritten by the raw bar close.
    #[test]
    fn an_indicator_named_close_shadows_the_raw_close() {
        let src = r#"
            fn config() { #{ indicators: #{ close: sma(2) } } }
            fn on_bar(ctx) { (ctx.close - 150.0) / 100.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(bot.on_bar(&bar(100.0, 0)), None, "sma(2) still warming");
        // sma(2) of [100, 200] = 150 -> (150-150)/100 = 0.0. The raw close (200)
        // would give 0.5, so a non-zero target would prove the clobber.
        assert_eq!(
            bot.on_bar(&bar(200.0, 1)),
            Some(0.0),
            "reads the sma, not the raw close"
        );
    }

    /// The shipped Polymarket MVP bot must compile and take the band positions
    /// it documents: long when the mid probability is cheap, half in the band,
    /// flat when expensive. Binding to the real file (not an inline copy) means
    /// an edit that breaks the strategy fails the suite, not production.
    #[test]
    fn the_polymarket_threshold_bot_takes_band_positions() {
        let src = include_str!("../../strategies/polymarket_threshold.rhai");
        let mut bot = RhaiBot::compile("pm", src).unwrap();
        // No indicators, so on_bar fires from the first bar on ctx.close (the mid).
        assert_eq!(bot.on_bar(&bar(0.30, 0)), Some(1.0), "cheap -> fully long");
        assert_eq!(bot.on_bar(&bar(0.50, 1)), Some(0.5), "in the band -> half");
        assert_eq!(bot.on_bar(&bar(0.70, 2)), Some(0.0), "expensive -> flat");
        // Exactly on a boundary stays inside the band (strict < / >).
        assert_eq!(bot.on_bar(&bar(0.40, 3)), Some(0.5), "0.40 is not < 0.40");
        // The dedup swallows an unchanged target; 0.60 is still the band's 0.5.
        assert_eq!(bot.on_bar(&bar(0.60, 4)), None, "0.60 -> 0.5, unchanged");
    }

    // -- on_signal ---------------------------------------------------------

    fn name(s: &str) -> SignalName {
        SignalName::new(s).unwrap()
    }

    /// The documented immediate-reaction shape: react to the value in `sig`.
    #[test]
    fn on_signal_reacts_to_the_triggering_value() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["funding_rate"] } }
            fn on_bar(ctx) { 1.0 }
            fn on_signal(ctx, sig) {
                if sig.name == "funding_rate" && sig.value > 0.01 { 0.0 }
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();

        // Below the threshold: the handler returns () — no change.
        assert_eq!(
            bot.on_signal(&name("funding_rate"), &SignalDatum::Float(0.005)),
            None
        );
        // Above it: flatten.
        assert_eq!(
            bot.on_signal(&name("funding_rate"), &SignalDatum::Float(0.02)),
            Some(0.0)
        );
    }

    /// A bot with no `on_signal` handler never reacts, even if it subscribes.
    #[test]
    fn a_bot_without_on_signal_does_not_react() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["funding_rate"] } }
            fn on_bar(ctx) { 1.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(
            bot.on_signal(&name("funding_rate"), &SignalDatum::Float(0.02)),
            None
        );
    }

    /// on_signal can read a text value and other signals via `ctx.signal`.
    #[test]
    fn on_signal_reads_a_text_value() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["regime"] } }
            fn on_bar(ctx) { 1.0 }
            fn on_signal(ctx, sig) {
                if sig.value == "risk_off" { 0.0 } else { 1.0 }
            }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(
            bot.on_signal(&name("regime"), &SignalDatum::Text("risk_off".into())),
            Some(0.0)
        );
    }

    /// on_signal shares on_bar's target guards: a change from the last target,
    /// and a clamp.
    #[test]
    fn on_signal_targets_are_clamped_and_deduped() {
        let src = r#"
            fn config() { #{ indicators: #{ a: sma(1) }, subscribe: ["x"] } }
            fn on_bar(ctx) { 1.0 }
            fn on_signal(ctx, sig) { 42.0 }
        "#;
        let mut bot = RhaiBot::compile("t", src).unwrap();
        assert_eq!(
            bot.on_signal(&name("x"), &SignalDatum::Float(1.0)),
            Some(1.0),
            "clamped"
        );
        assert_eq!(
            bot.on_signal(&name("x"), &SignalDatum::Float(1.0)),
            None,
            "unchanged target emits nothing"
        );
    }

    #[test]
    fn duration_strings_parse() {
        assert_eq!(parse_duration("30s").unwrap(), Duration::seconds(30));
        assert_eq!(parse_duration("5m").unwrap(), Duration::minutes(5));
        assert_eq!(parse_duration("2h").unwrap(), Duration::hours(2));
        assert_eq!(parse_duration("1d").unwrap(), Duration::days(1));
        assert!(parse_duration("2h30m").is_err(), "single unit only");
        assert!(parse_duration("0h").is_err(), "must be positive");
        assert!(parse_duration("h").is_err(), "needs a number");
        assert!(parse_duration("5").is_err(), "needs a unit");
    }

    #[test]
    fn an_overflowing_duration_is_rejected_not_panicked() {
        // A config-controlled magnitude beyond chrono's range must be a clean
        // error, never a host panic (the plain Duration::* constructors panic).
        for s in [
            "9999999999999999s",
            "99999999999999999d",
            "9223372036854775807h",
        ] {
            assert!(
                parse_duration(s).is_err(),
                "'{s}' must be refused, not panic"
            );
        }
    }
}

#[cfg(test)]
mod regression {
    use super::tests::{bar, SMA_CROSS};
    use super::*;
    use crate::plugins::process::strategy::Strategy;

    /// Every indicator must receive every bar, even while others are still
    /// warming.
    ///
    /// The bug: `ind.update(close)?` inside the update loop returned early, so
    /// indicators after the first unconverged one silently missed that bar and
    /// desynced from the stream forever. Here `slow` missed bar 0 and converged
    /// one bar late — in a real strategy it would have computed plausible,
    /// wrong values indefinitely.
    #[test]
    fn indicators_never_miss_a_bar_while_others_are_warming() {
        let mut bot = RhaiBot::compile("t", SMA_CROSS).unwrap();

        // fast=sma(2), slow=sma(4): the 4th bar (index 3) completes both.
        for i in 0..3 {
            assert_eq!(bot.on_bar(&bar(100.0, i)), None, "still warming at bar {i}");
        }
        assert!(
            bot.on_bar(&bar(100.0, 3)).is_some(),
            "slow must have seen bars 0..3, not 1..3"
        );
    }
}
