//! Strategies: events in, *target positions* out.

pub mod sma_cross;
pub use sma_cross::SmaCross;

use crate::core::{Bar, SignalDatum, SignalName};

/// TEACHES (Rust): the return type is the design. A strategy hands back a
/// target — a fraction of equity in `[-1, 1]` — and has no way to express an
/// order, a size, or a venue. Sizing and risk live downstream and cannot be
/// bypassed, because there is no channel through which to bypass them.
pub trait Strategy: Send {
    fn name(&self) -> &str;

    /// Called once per closed bar. `None` means "no change".
    fn on_bar(&mut self, bar: &Bar) -> Option<f64>;

    /// Called the instant a subscribed signal arrives, between bars, with the
    /// triggering value handed in directly.
    ///
    /// This is the *immediate-reaction* path, and it deliberately sidesteps the
    /// one-bar visibility lag that governs `ctx.signal` reads in `on_bar`: a bot
    /// asked to react to a funding-rate spike wants this value now, not next
    /// bar. Determinism is preserved because a signal event has a definite
    /// `ts_available` in the total order — replay fires `on_signal` at the same
    /// point live did. `None` means "no change"; the default is no reaction.
    fn on_signal(&mut self, _name: &SignalName, _value: &SignalDatum) -> Option<f64> {
        None
    }

    // -- signals ----------------------------------------------------------
    //
    // Default no-ops so a strategy that reads no signals — the hardcoded Rust
    // ones — costs nothing and stays unaware of the machinery. The supervisor
    // drives these around each `on_bar`; only a bot that subscribed or
    // published does any work.

    /// The signals this strategy reads. The supervisor stages exactly these
    /// before `on_bar`, and nothing else — a strategy cannot read a signal it
    /// did not declare, because the supervisor never stages one.
    fn subscriptions(&self) -> &[SignalName] {
        &[]
    }

    /// Stage a signal's current value for the next `on_bar`.
    ///
    /// Called only with a value the supervisor has already confirmed is visible
    /// (past the one-bar lag) and fresh (within the signal's staleness budget).
    fn set_signal(&mut self, _name: &SignalName, _value: &SignalDatum) {}

    /// Forget every staged signal. Called before each bar's staging so a value
    /// that has gone stale or invisible is genuinely gone, not left lingering
    /// from the previous bar.
    fn clear_signals(&mut self) {}

    /// Take whatever the last `on_bar` published. The supervisor stamps each
    /// value's `ts_available` with the bar close and observes it forward, so no
    /// other bot can read it until the next bar.
    fn drain_published(&mut self) -> Vec<(SignalName, SignalDatum)> {
        Vec::new()
    }

    /// The signals this strategy DECLARED it publishes. The supervisor accepts a
    /// published value only if its name is in here — the write-side mirror of
    /// [`subscriptions`](Self::subscriptions). Without it a script could publish
    /// to any globally-registered signal (forging another bot's signal and
    /// bypassing the static publish/subscribe cycle check, which is built from
    /// declared edges only). Empty by default: a strategy that declares nothing
    /// publishes nothing.
    fn publications(&self) -> Vec<SignalName> {
        Vec::new()
    }

    // -- introspection (desktop app: view/edit source, run custom actions) --
    //
    // Defaults suit a compiled-in Rust strategy: it has no editable source and
    // exposes no custom actions. Scripted bots override these.

    /// The strategy's source text, if it is editable (scripted bots). Compiled
    /// Rust strategies return `None`.
    fn source(&self) -> Option<&str> {
        None
    }

    /// Names of custom actions this strategy exposes — script functions the UI
    /// can present as buttons and invoke by name.
    fn actions(&self) -> Vec<String> {
        Vec::new()
    }

    /// Invoke a named custom action, passing `args` (the request body, or
    /// `Null` when none was sent), and return its result.
    ///
    /// Actions run in the *same sandbox* as the rest of the script: they can
    /// compute and return a value, but there is no channel through which one can
    /// place an order or resize a position — sizing and risk stay unbypassable,
    /// exactly as for `on_bar`. The default is that no such action exists.
    fn run_action(
        &mut self,
        name: &str,
        _args: &serde_json::Value,
    ) -> crate::core::Result<serde_json::Value> {
        Err(crate::core::Error::Other(anyhow::anyhow!(
            "SCRIPT.NO_SUCH_ACTION: {name}"
        )))
    }

    /// Recompile the strategy from new source, in place, preserving its name and
    /// runtime position. Only a scripted bot can be reloaded; a compiled-in Rust
    /// strategy has no source to replace, so the default refuses.
    ///
    /// A reload swaps decision logic only — an implementation must reject a
    /// change to anything the supervisor wired in at deploy (the instrument, the
    /// signal contract), because those cannot be re-registered from here.
    fn reload_source(&mut self, _source: &str) -> crate::core::Result<()> {
        Err(crate::core::Error::Other(anyhow::anyhow!(
            "SCRIPT.NOT_SCRIPTED: strategy has no editable source to reload"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compiled-in strategy that overrides only the two required methods,
    /// leaving every default in place — the shape a hardcoded Rust strategy
    /// takes, and what pins the trait's default bodies down.
    struct Bare;
    impl Strategy for Bare {
        fn name(&self) -> &str {
            "bare"
        }
        fn on_bar(&mut self, _bar: &Bar) -> Option<f64> {
            None
        }
    }

    #[test]
    fn the_defaults_suit_a_compiled_in_rust_strategy() {
        let mut s = Bare;
        let n = SignalName::new("funding").unwrap();
        let v = SignalDatum::Float(0.01);

        // Introspection defaults: no editable source, no custom actions.
        assert_eq!(s.source(), None);
        assert!(s.actions().is_empty());

        // Signal defaults: reads nothing, reacts to nothing, publishes nothing.
        assert!(s.subscriptions().is_empty());
        assert_eq!(s.on_signal(&n, &v), None);
        s.set_signal(&n, &v); // no-op
        s.clear_signals(); // no-op
        assert!(s.drain_published().is_empty());

        // The default action path is a named, machine-readable refusal.
        let err = s
            .run_action("rebalance", &serde_json::Value::Null)
            .unwrap_err();
        assert!(err.to_string().contains("SCRIPT.NO_SUCH_ACTION"));

        // A compiled-in Rust bot cannot be hot-reloaded: no source to replace.
        let err = s.reload_source("fn on_bar(ctx) {}").unwrap_err();
        assert!(err.to_string().contains("SCRIPT.NOT_SCRIPTED"));
    }
}
