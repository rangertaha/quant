//! Engine metrics — the money-path counters, gated by config.
//!
//! Off by default and near-zero-cost when off: every helper early-returns after
//! a single relaxed `AtomicBool` load (a cheap, inlined branch), and even when
//! enabled `metrics::counter!` is a no-op unless a recorder is installed. `main`
//! flips the flag when `[observability].metrics = true`; **no exporter is
//! installed yet**, so the counters increment but nothing scrapes them until an
//! exporter is wired — a deliberate follow-up.
//!
//! Counters (all monotonic):
//! - `quant.orders.proposed` — orders entering the risk gate
//! - `quant.orders.approved` — verdict Allow or Reduce
//! - `quant.orders.rejected` `{code=RISK.*}` — verdict Reject, by reason code
//! - `quant.fills` — broker fills applied
//!
//! Instrumented at the risk gate ([`crate::engine::risk::Gate::evaluate`]) — the
//! single choke point every money path funnels through — and at fill application.

use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Turn the counters on. Called once from `main` when config enables metrics.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Whether the counters are live. Cheap — one relaxed atomic load.
#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Count `n` orders entering the risk gate.
#[inline]
pub fn orders_proposed(n: u64) {
    if is_enabled() && n > 0 {
        metrics::counter!("quant.orders.proposed").increment(n);
    }
}

/// Count one order the gate approved (Allow or a resized Reduce).
#[inline]
pub fn order_approved() {
    if is_enabled() {
        metrics::counter!("quant.orders.approved").increment(1);
    }
}

/// Count one order the gate rejected, labelled by its `RISK.*` reason code. The
/// code is a bounded set of `&'static str`s, so label cardinality stays low.
#[inline]
pub fn order_rejected(code: &'static str) {
    if is_enabled() {
        metrics::counter!("quant.orders.rejected", "code" => code).increment(1);
    }
}

/// Count one broker fill applied to the book.
#[inline]
pub fn fill() {
    if is_enabled() {
        metrics::counter!("quant.fills").increment(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    /// Sum the counter values recorded for `name` in a debug snapshot.
    fn counter(
        snap: &[(
            metrics_util::CompositeKey,
            Option<metrics::Unit>,
            Option<metrics::SharedString>,
            DebugValue,
        )],
        name: &str,
    ) -> u64 {
        snap.iter()
            .filter(|(k, _, _, _)| k.key().name() == name)
            .filter_map(|(_, _, _, v)| match v {
                DebugValue::Counter(n) => Some(*n),
                _ => None,
            })
            .sum()
    }

    /// The counters are OFF by default (nothing recorded), and when enabled they
    /// record proposed / approved / rejected-by-code / fills with the right
    /// values. A thread-local recorder isolates this from the rest of the suite;
    /// this is the only test that toggles the global enable flag.
    #[test]
    fn counters_are_gated_and_labelled() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        // Disabled (the default): nothing is recorded.
        set_enabled(false);
        metrics::with_local_recorder(&recorder, || {
            orders_proposed(3);
            order_approved();
            order_rejected("RISK.KILL_SWITCH");
            fill();
        });
        assert!(
            snapshotter.snapshot().into_vec().is_empty(),
            "disabled records nothing"
        );

        // Enabled: the counters fire with the expected totals and labels.
        set_enabled(true);
        metrics::with_local_recorder(&recorder, || {
            orders_proposed(4);
            order_approved();
            order_rejected("RISK.KILL_SWITCH");
            order_rejected("RISK.KILL_SWITCH");
            fill();
        });
        set_enabled(false); // leave the global flag off for the rest of the suite

        let snap = snapshotter.snapshot().into_vec();
        assert_eq!(counter(&snap, "quant.orders.proposed"), 4);
        assert_eq!(counter(&snap, "quant.orders.approved"), 1);
        assert_eq!(
            counter(&snap, "quant.orders.rejected"),
            2,
            "both rejects, one code"
        );
        assert_eq!(counter(&snap, "quant.fills"), 1);
    }
}
