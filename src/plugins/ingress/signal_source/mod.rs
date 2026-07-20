//! Signal sources, the registry that knows what exists, and the book a bot
//! reads at decision time.
//!
//! Three types, with distinct jobs:
//!
//! - [`SignalSource`] — the port. Declares what it produces and produces it.
//! - [`SignalRegistry`] — what the system knows about. Answers "is this signal
//!   real, what type is it, how fresh must it be" at bot-submission time.
//! - [`SignalBook`] — the live view. Answers "what is the value right now" at
//!   decision time, and refuses to answer with something stale.

pub mod channel;
pub mod http;
pub mod published;
pub mod webhook;
pub mod ws;

pub use channel::ChannelSignalSource;
pub use http::{HttpSignalSource, SignalSourceConfig};
pub use published::PublishedSignals;
pub use webhook::{WebhookSignalSource, WebhookSignalSourceConfig, WebhookSink};
pub use ws::{MessageFilter, WsSignalSource, WsSignalSourceConfig};

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use crate::core::signal::{SignalName, SignalSpec, SignalValue};
use crate::core::{Error, Result};
use crate::data::SignalStore;

/// Something that produces values for one or more named signals.
///
/// **Sync and pull-based**, matching every other port in this crate. A source
/// backed by a websocket does not implement this directly: it feeds an
/// `mpsc::Sender<SignalValue>` from a spawned task exactly as
/// `data_source::coinbase_ws` does for ticks, and a thin adapter drains that channel
/// through `poll`. Keeping the trait sync is what lets the whole signal path be
/// tested without a network or a runtime.
pub trait SignalSource: Send + Sync {
    /// A stable name for this source, for logs and `quant status`.
    fn name(&self) -> &str;

    /// What this source promises to produce.
    ///
    /// Declared rather than discovered, so a bot subscribing to a signal can
    /// be validated before it ever runs.
    fn signals(&self) -> Vec<SignalSpec>;

    /// Values that have become available since the last call.
    ///
    /// Returning an empty vec is normal and not an error — most sources
    /// publish far less often than the event loop turns.
    fn poll(&mut self, now: DateTime<Utc>) -> Result<Vec<SignalValue>>;
}

/// Every signal the system knows about, and who produces it.
#[derive(Default)]
pub struct SignalRegistry {
    specs: BTreeMap<SignalName, (SignalSpec, String)>,
}

impl SignalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register everything a source declares.
    ///
    /// **Two sources cannot claim the same signal name.** Which one wins would
    /// otherwise depend on registration order, and a bot would silently read a
    /// different funding rate depending on how the process happened to start
    /// up. That is the class of nondeterminism docs/architecture/index.md rules out,
    /// so it is an error rather than a last-writer-wins.
    pub fn register(&mut self, source: &dyn SignalSource) -> Result<()> {
        self.register_specs(source.name(), &source.signals())
    }

    /// Register a list of specs under a named owner.
    ///
    /// The spec-level entry point, for producers that are not a `SignalSource`
    /// object — a bot declaring what it publishes, an external feed described by
    /// config. Re-registering the *same* owner with the *same* spec is a no-op,
    /// so a bot reloaded from a watched directory does not collide with itself;
    /// a *different* owner claiming a name still conflicts.
    pub fn register_specs(&mut self, owner: &str, specs: &[SignalSpec]) -> Result<()> {
        for spec in specs {
            match self.specs.get(&spec.name) {
                Some((existing, prev)) if prev == owner && existing == spec => continue,
                Some((_, prev)) => {
                    return Err(Error::Other(anyhow::anyhow!(
                        "VALIDATION.DUPLICATE_NAME: signal '{}' is claimed by both \
                         '{prev}' and '{owner}'",
                        spec.name,
                    )))
                }
                None => {}
            }
            self.specs
                .insert(spec.name.clone(), (spec.clone(), owner.to_string()));
        }
        Ok(())
    }

    pub fn spec(&self, name: &SignalName) -> Option<&SignalSpec> {
        self.specs.get(name).map(|(s, _)| s)
    }

    pub fn producer(&self, name: &SignalName) -> Option<&str> {
        self.specs.get(name).map(|(_, o)| o.as_str())
    }

    /// Every registered name, in a stable order.
    pub fn names(&self) -> Vec<SignalName> {
        self.specs.keys().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    /// Check a bot's subscriptions at submission time.
    ///
    /// `VALIDATION.UNKNOWN_SIGNAL` here is a far better failure than a bot that
    /// starts, runs, and quietly never reaches the branch guarded by a signal
    /// that does not exist.
    pub fn validate_subscriptions(&self, wanted: &[SignalName]) -> Result<()> {
        for name in wanted {
            if !self.specs.contains_key(name) {
                return Err(Error::UnknownSignal(name.to_string()));
            }
        }
        Ok(())
    }
}

/// The full submission-time check for a bot's signal subscriptions: every one
/// is registered, and every one has recorded history at the start of the
/// backtest window.
///
/// The two failures are distinct and both worth catching early:
///
/// - `VALIDATION.UNKNOWN_SIGNAL` — the signal does not exist. A typo, or a
///   source that was never configured.
/// - `VALIDATION.INSUFFICIENT_HISTORY` — the signal exists but was not being
///   recorded yet at `window_start`. History accrues only forward, so this bot
///   simply cannot be backtested over that window; nothing repairs it but
///   waiting, or moving the window later. Saying so now beats a backtest that
///   silently runs with the signal reading `()` on every early bar.
pub fn validate_bot_signals(
    registry: &SignalRegistry,
    store: &SignalStore,
    subscribe: &[SignalName],
    window_start: DateTime<Utc>,
) -> Result<()> {
    registry.validate_subscriptions(subscribe)?;
    for name in subscribe {
        if !store.has_history_at(name, window_start)? {
            return Err(Error::InsufficientSignalHistory {
                name: name.to_string(),
                needed: window_start,
            });
        }
    }
    Ok(())
}

/// The current value of every signal, as a bot deciding *now* may read it.
///
/// Fed by `observe`; read by `get`. It holds only the newest observation per
/// signal — history lives in `data::SignalStore`, and conflating the two would
/// put an unbounded backlog in the hot path of the event loop.
pub struct SignalBook {
    latest: BTreeMap<SignalName, SignalValue>,
}

impl Default for SignalBook {
    fn default() -> Self {
        Self::new()
    }
}

impl SignalBook {
    pub fn new() -> Self {
        SignalBook {
            latest: BTreeMap::new(),
        }
    }

    /// Record an observation as the current value of its signal.
    ///
    /// A value that is older than the one already held is **ignored**, not
    /// applied. Out-of-order delivery is normal after a reconnect — a source
    /// replaying its buffer would otherwise walk the book backwards and hand
    /// bots a stale figure as though it were fresh.
    pub fn observe(&mut self, value: SignalValue) {
        match self.latest.get(&value.name) {
            Some(held) if held.ts_available >= value.ts_available => {}
            _ => {
                self.latest.insert(value.name.clone(), value);
            }
        }
    }

    /// The value of `name` visible to a decision made at `now`.
    ///
    /// **Strictly before `now`, not up to and including it.** A value that
    /// became available at the very instant of the decision is not visible
    /// until the next one. That single `<` is what implements the one-bar
    /// publish/consume lag from docs/bots/index.md: bot A publishing at a bar's close
    /// cannot be read by bot B deciding on that same close, so the outcome no
    /// longer depends on which bot the supervisor happens to iterate first.
    ///
    /// It applies to external sources too, and correctly: a figure published at
    /// the same instant you decide was not in your hands when you decided.
    pub fn visible_at(&self, name: &SignalName, now: DateTime<Utc>) -> Option<&SignalValue> {
        self.latest.get(name).filter(|v| v.ts_available < now)
    }

    /// The visible value, refused if it is past its freshness budget.
    ///
    /// A bot must not act on a six-hour-old funding rate as though it were
    /// current. Returning `DATA.SIGNAL_STALE` makes that a decision the caller
    /// takes deliberately rather than a silent one.
    pub fn get(
        &self,
        name: &SignalName,
        now: DateTime<Utc>,
        spec: &SignalSpec,
    ) -> Result<Option<&SignalValue>> {
        let Some(value) = self.visible_at(name, now) else {
            return Ok(None);
        };
        if !value.is_fresh_at(now, spec.max_staleness) {
            return Err(Error::StaleSignal {
                name: name.to_string(),
                last: value.ts_event,
                budget: spec.max_staleness.num_seconds(),
            });
        }
        Ok(Some(value))
    }

    /// The newest observation held, regardless of visibility or freshness.
    /// For `quant status`, never for a decision.
    pub fn peek(&self, name: &SignalName) -> Option<&SignalValue> {
        self.latest.get(name)
    }

    pub fn len(&self) -> usize {
        self.latest.len()
    }

    pub fn is_empty(&self) -> bool {
        self.latest.is_empty()
    }
}

/// Drain every source, validate what they produced, and record it.
///
/// Values are checked against the spec their source declared. A source that
/// declares `float` and emits `text` is a bug in that source, and letting it
/// through would hand a bot a value its script cannot compare — so the value is
/// dropped and logged rather than propagated.
///
/// Returns everything accepted, in the total order a replay will see it.
pub fn collect(
    sources: &mut [Box<dyn SignalSource>],
    registry: &SignalRegistry,
    now: DateTime<Utc>,
) -> Result<Vec<SignalValue>> {
    let mut out = Vec::new();
    for source in sources.iter_mut() {
        for value in source.poll(now)? {
            match registry.spec(&value.name) {
                Some(spec) if spec.accepts(&value) => out.push(value),
                Some(spec) => tracing::warn!(
                    source = source.name(),
                    signal = %value.name,
                    "DATA.BAD_SIGNAL: declared {} but produced {}",
                    spec.kind,
                    value.value.kind()
                ),
                None => tracing::warn!(
                    source = source.name(),
                    signal = %value.name,
                    "VALIDATION.UNKNOWN_SIGNAL: produced a signal it never declared"
                ),
            }
        }
    }
    // Publication order — the order a replay will deliver them in.
    out.sort_by_key(|v| (v.ts_available, v.ts_event, v.name.clone()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::signal::{SignalDatum, SignalKind};
    use chrono::{Duration, TimeZone};

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn name(s: &str) -> SignalName {
        SignalName::new(s).unwrap()
    }

    fn spec() -> SignalSpec {
        SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()
    }

    /// A source that emits a fixed script of values.
    struct Canned {
        name: String,
        specs: Vec<SignalSpec>,
        queue: Vec<SignalValue>,
    }

    impl SignalSource for Canned {
        fn name(&self) -> &str {
            &self.name
        }
        fn signals(&self) -> Vec<SignalSpec> {
            self.specs.clone()
        }
        fn poll(&mut self, _now: DateTime<Utc>) -> Result<Vec<SignalValue>> {
            Ok(std::mem::take(&mut self.queue))
        }
    }

    fn canned(
        name: &str,
        specs: Vec<SignalSpec>,
        queue: Vec<SignalValue>,
    ) -> Box<dyn SignalSource> {
        Box::new(Canned {
            name: name.into(),
            specs,
            queue,
        })
    }

    fn val(n: &str, event: i64, available: i64, v: f64) -> SignalValue {
        SignalValue::new(name(n), t(event), t(available), SignalDatum::Float(v)).unwrap()
    }

    // -- registry ----------------------------------------------------------

    #[test]
    fn a_registered_signal_is_known_with_its_spec() {
        let src = canned("venue", vec![spec()], vec![]);
        let mut reg = SignalRegistry::new();
        reg.register(src.as_ref()).unwrap();

        assert_eq!(
            reg.spec(&name("funding_rate")).unwrap().kind,
            SignalKind::Float
        );
        assert_eq!(reg.producer(&name("funding_rate")), Some("venue"));
    }

    /// Which source wins would otherwise depend on startup order.
    #[test]
    fn two_sources_cannot_claim_the_same_signal() {
        let a = canned("a", vec![spec()], vec![]);
        let b = canned("b", vec![spec()], vec![]);
        let mut reg = SignalRegistry::new();
        reg.register(a.as_ref()).unwrap();

        let err = reg.register(b.as_ref()).expect_err("must conflict");
        assert!(err.to_string().contains("DUPLICATE_NAME"), "{err}");
    }

    #[test]
    fn subscribing_to_an_unregistered_signal_is_refused() {
        let reg = SignalRegistry::new();
        let err = reg
            .validate_subscriptions(&[name("nope")])
            .expect_err("must fail");
        assert_eq!(err.code(), "VALIDATION.UNKNOWN_SIGNAL");
    }

    // -- book --------------------------------------------------------------

    #[test]
    fn the_book_holds_the_newest_observation() {
        let mut book = SignalBook::new();
        book.observe(val("funding_rate", 0, 0, 0.01));
        book.observe(val("funding_rate", 3_600, 3_600, 0.02));

        let v = book.visible_at(&name("funding_rate"), t(7_200)).unwrap();
        assert_eq!(v.value, SignalDatum::Float(0.02));
    }

    /// A replayed buffer after a reconnect must not walk the book backwards.
    #[test]
    fn an_out_of_order_value_does_not_overwrite_a_newer_one() {
        let mut book = SignalBook::new();
        book.observe(val("funding_rate", 3_600, 3_600, 0.02));
        book.observe(val("funding_rate", 0, 0, 0.01)); // late-arriving old value

        let v = book.visible_at(&name("funding_rate"), t(7_200)).unwrap();
        assert_eq!(
            v.value,
            SignalDatum::Float(0.02),
            "the newer value must survive a late delivery of an older one"
        );
    }

    /// The one-bar publish/consume lag, enforced structurally.
    #[test]
    fn a_value_published_this_instant_is_not_visible_to_this_decision() {
        let mut book = SignalBook::new();
        book.observe(val("funding_rate", 3_600, 3_600, 0.02));

        assert!(
            book.visible_at(&name("funding_rate"), t(3_600)).is_none(),
            "publishing at a bar close must not be readable on that same close"
        );
        assert!(
            book.visible_at(&name("funding_rate"), t(3_601)).is_some(),
            "the next decision sees it"
        );
    }

    #[test]
    fn a_stale_value_is_refused_rather_than_returned() {
        let mut book = SignalBook::new();
        book.observe(val("funding_rate", 0, 0, 0.01));

        // Budget is 8h; ask 9h later.
        let err = book
            .get(&name("funding_rate"), t(32_400), &spec())
            .expect_err("must refuse");
        assert_eq!(err.code(), "DATA.SIGNAL_STALE");
    }

    #[test]
    fn a_fresh_value_is_returned() {
        let mut book = SignalBook::new();
        book.observe(val("funding_rate", 0, 0, 0.01));

        let v = book.get(&name("funding_rate"), t(3_600), &spec()).unwrap();
        assert_eq!(v.unwrap().value, SignalDatum::Float(0.01));
    }

    #[test]
    fn an_unobserved_signal_reads_none_rather_than_erroring() {
        let book = SignalBook::new();
        assert!(book
            .get(&name("funding_rate"), t(0), &spec())
            .unwrap()
            .is_none());
    }

    // -- collect -----------------------------------------------------------

    #[test]
    fn collect_gathers_from_every_source_in_publication_order() {
        let mut reg = SignalRegistry::new();
        let fg = SignalSpec::float("fear_greed", Duration::hours(24)).unwrap();

        let mut sources = vec![
            canned("a", vec![spec()], vec![val("funding_rate", 60, 60, 0.01)]),
            canned("b", vec![fg.clone()], vec![val("fear_greed", 0, 0, 50.0)]),
        ];
        for s in &sources {
            reg.register(s.as_ref()).unwrap();
        }

        let got = collect(&mut sources, &reg, t(120)).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, name("fear_greed"), "published first");
        assert_eq!(got[1].name, name("funding_rate"));
    }

    /// A source contradicting its own declaration is a bug in that source; the
    /// value is dropped rather than handed to a bot that cannot compare it.
    #[test]
    fn a_value_of_the_wrong_declared_type_is_dropped() {
        let mut reg = SignalRegistry::new();
        let bad =
            SignalValue::immediate(name("funding_rate"), t(0), SignalDatum::Text("oops".into()))
                .unwrap();
        let mut sources = vec![canned("a", vec![spec()], vec![bad])];
        reg.register(sources[0].as_ref()).unwrap();

        assert!(collect(&mut sources, &reg, t(60)).unwrap().is_empty());
    }

    #[test]
    fn a_value_no_source_declared_is_dropped() {
        let reg = SignalRegistry::new(); // nothing registered
        let mut sources = vec![canned("a", vec![], vec![val("funding_rate", 0, 0, 0.01)])];

        assert!(collect(&mut sources, &reg, t(60)).unwrap().is_empty());
    }

    // -- validate_bot_signals ---------------------------------------------

    #[test]
    fn a_bot_subscribing_to_a_signal_with_history_validates() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        store.write(&[val("funding_rate", 0, 0, 0.01)]).unwrap();

        let src = canned("venue", vec![spec()], vec![]);
        let mut reg = SignalRegistry::new();
        reg.register(src.as_ref()).unwrap();

        assert!(validate_bot_signals(&reg, &store, &[name("funding_rate")], t(3_600)).is_ok());
    }

    #[test]
    fn a_bot_subscribing_to_an_unknown_signal_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let reg = SignalRegistry::new();

        let err = validate_bot_signals(&reg, &store, &[name("nope")], t(0)).expect_err("must fail");
        assert_eq!(err.code(), "VALIDATION.UNKNOWN_SIGNAL");
    }

    /// The signal exists but was not being recorded yet — this bot cannot be
    /// backtested over that window, and forward-only history means waiting is
    /// the only fix.
    #[test]
    fn a_bot_needing_history_that_predates_recording_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        // Recording began at t=1000.
        store
            .write(&[val("funding_rate", 1_000, 1_000, 0.01)])
            .unwrap();

        let src = canned("venue", vec![spec()], vec![]);
        let mut reg = SignalRegistry::new();
        reg.register(src.as_ref()).unwrap();

        // A window starting at t=500 has no signal history to stand on.
        let err = validate_bot_signals(&reg, &store, &[name("funding_rate")], t(500))
            .expect_err("must fail");
        assert_eq!(err.code(), "VALIDATION.INSUFFICIENT_HISTORY");

        // A window starting after recording began is fine.
        assert!(validate_bot_signals(&reg, &store, &[name("funding_rate")], t(2_000)).is_ok());
    }
}
