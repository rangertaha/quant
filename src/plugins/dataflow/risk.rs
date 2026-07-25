//! The risk gate — the node that turns a desired exposure into an APPROVED
//! order, or refuses.
//!
//! This is money-path code. It is a domain plugin rather than kernel because
//! the kernel must not know what an order is; what the kernel guarantees is
//! only that `approved_order` cannot be minted by anything but a compiled node
//! registered here.

use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::{Node, Ports};
use crate::plugins::dataflow::strategy::FRAC_ONE;

// -- RiskGate -----------------------------------------------------------------

/// The risk node — **the only minter of `approved_order`**.
///
/// Consumes `target` Events and converts each into an order as a **delta from
/// what it holds plus what is in flight**, after the checks: kill switch (drops
/// everything), fraction clamp (a runaway strategy cannot ask for more than
/// `max_frac`), and a deadband (tiny drifts don't churn). Quantities and prices
/// are scaled integers; sizing math runs in i128 so it cannot overflow.
///
/// **Position comes from fills, not assumptions.** The gate also consumes
/// `fill` Events (re-entered by the runtime after the broker node emits them):
/// a fill moves qty from `outstanding` (in flight) into `position`. Sizing uses
/// `position + outstanding`, so a second target arriving before the fill cannot
/// double-order the same exposure.
pub struct RiskGate {
    /// Account equity in base units (scaled 1e6).
    equity: i64,
    /// Cap on |target fraction|, scaled like [`FRAC_ONE`].
    max_frac: i64,
    /// Minimum |qty delta| worth ordering, scaled 1e6.
    deadband: i64,
    /// When set, every target is refused.
    kill_switch: bool,
    /// Filled position qty, scaled 1e6 — advanced only by `fill` Events.
    position: i64,
    /// Approved-but-not-yet-filled qty, scaled 1e6.
    outstanding: i64,
}

impl RiskGate {
    pub fn new(equity: i64, max_frac: i64, deadband: i64, kill_switch: bool) -> Self {
        RiskGate {
            equity,
            max_frac: max_frac.clamp(0, FRAC_ONE),
            deadband: deadband.max(0),
            kill_switch,
            position: 0,
            outstanding: 0,
        }
    }
}

impl Node for RiskGate {
    fn ports(&self) -> Ports {
        Ports::new(&["target", "fill"], &["approved_order"])
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        if ev.measurement == "fill" {
            // A fill converts in-flight exposure into held position.
            let Some(qty) = ev.get_int("qty") else {
                tracing::warn!("RISK.BAD_FILL: no qty");
                return;
            };
            self.position += qty;
            self.outstanding -= qty;
            return;
        }

        let (Some(frac), Some(px)) = (ev.get_int("frac"), ev.get_int("px")) else {
            return; // malformed target — nothing to size
        };
        if px <= 0 {
            tracing::warn!(px, "RISK.BAD_PRICE: target skipped");
            return;
        }
        // Clamp the request, never trust the strategy.
        let frac = frac.clamp(-self.max_frac, self.max_frac) as i128;

        // desired qty = equity × frac / px  (all scaled 1e6; i128 throughout).
        // Sized against held + in-flight, so orders never stack.
        let desired = (self.equity as i128) * frac / (px as i128);
        let delta = desired - (self.position as i128 + self.outstanding as i128);
        if delta.abs() <= self.deadband as i128 {
            return; // inside the deadband — not worth an order
        }
        // NEVER `as i64` here: with a dust price (px=1) and large equity the
        // i128 result exceeds i64 and a plain cast would WRAP into a garbage
        // order size. An unrepresentable delta is refused, loudly.
        let Ok(delta) = i64::try_from(delta) else {
            tracing::warn!(%desired, "RISK.OVERSIZED: delta exceeds i64 — refused");
            return;
        };

        // THE KILL SWITCH STOPS RISK, IT DOES NOT TRAP IT.
        //
        // Checked here — after the delta is known — rather than above, where it
        // refused every target including `frac = 0`. A halt that also blocks
        // flattening strands whatever position is open and rides it down, and
        // this node is the ONLY minter of `approved_order`, so there is no
        // other way out. `engine::risk` has always allowed de-risking under a
        // halt; the two gates disagreed, and this one was wrong.
        //
        // De-risking means strictly moving toward zero: the order's sign must
        // oppose the held position and must not overshoot into a new position
        // on the other side.
        if self.kill_switch {
            let held = self.position as i128;
            let reduces = (held > 0 && delta < 0 && (delta as i128) >= -held)
                || (held < 0 && delta > 0 && (delta as i128) <= -held);
            if !reduces {
                tracing::warn!(
                    delta,
                    position = self.position,
                    "RISK.KILL_SWITCH: refused — only de-risking is permitted while halted"
                );
                return;
            }
            tracing::warn!(delta, "RISK.KILL_SWITCH: allowing a de-risking order");
        }

        let mut order = Event::new("approved_order", ev.ts)
            .field("qty", Value::Int(delta))
            .field("px", Value::Int(px));
        order.tags = ev.tags.clone();
        out.push(order);
        self.outstanding += delta;
    }
}

#[cfg(test)]
mod tests {
    /// A halt stops RISK, it does not trap it. The gate is the only minter of
    /// `approved_order`, so refusing a flatten under the kill switch strands
    /// whatever is open and rides it to zero.
    #[test]
    fn a_halted_gate_still_lets_a_position_be_closed() {
        // Long 2000 units (scaled 1e6), then halt.
        let mut g = RiskGate::new(1_000_000_000, FRAC_ONE, 0, false);
        let mut out = Vec::new();
        g.handle(&target(FRAC_ONE, 500_000, 1), &mut out);
        let opened = out[0].get_int("qty").expect("an opening order");
        assert!(opened > 0, "opened long: {opened}");
        // The fill converts in-flight into held.
        g.handle(
            &Event::new("fill", 2).field("qty", Value::Int(opened)),
            &mut out,
        );

        g.kill_switch = true;
        out.clear();

        // Flatten: frac = 0 must still produce a closing order.
        g.handle(&target(0, 500_000, 3), &mut out);
        let closing = out
            .first()
            .and_then(|e| e.get_int("qty"))
            .expect("a halted gate must still permit a flatten");
        assert_eq!(closing, -opened, "closes exactly the held position");

        // But it must NOT open, or add to, a position while halted.
        out.clear();
        let mut g2 = RiskGate::new(1_000_000_000, FRAC_ONE, 0, true);
        g2.handle(&target(FRAC_ONE, 500_000, 4), &mut out);
        assert!(out.is_empty(), "a halted gate opens nothing: {out:?}");
    }

    /// De-risking means moving toward zero, not through it: a halted gate must
    /// not let a "flatten" overshoot into a fresh position on the other side.
    #[test]
    fn a_halted_gate_refuses_an_order_that_would_flip_the_position() {
        let mut g = RiskGate::new(1_000_000_000, FRAC_ONE, 0, false);
        let mut out = Vec::new();
        g.handle(&target(FRAC_ONE, 500_000, 1), &mut out);
        let opened = out[0].get_int("qty").expect("opened");
        g.handle(
            &Event::new("fill", 2).field("qty", Value::Int(opened)),
            &mut out,
        );

        g.kill_switch = true;
        out.clear();
        // A full short target would sell twice the held position — past zero.
        g.handle(&target(-FRAC_ONE, 500_000, 3), &mut out);
        assert!(
            out.is_empty(),
            "halted: an order through zero is not de-risking: {out:?}"
        );
    }

    use super::*;

    fn target(frac: i64, px: i64, ts: i64) -> Event {
        Event::new("target", ts)
            .field("frac", Value::Int(frac))
            .field("px", Value::Int(px))
    }

    #[test]
    fn the_risk_gate_sizes_deltas_from_its_position() {
        // equity 1000.0 (1e9), no deadband. At px 0.5 a full allocation is
        // qty 2000.0 (2e9, scaled 1e6).
        let mut r = RiskGate::new(1_000_000_000, FRAC_ONE, 0, false);
        let mut out = Vec::new();

        r.handle(&target(FRAC_ONE, 500_000, 1), &mut out);
        assert_eq!(out[0].measurement, "approved_order");
        assert_eq!(out[0].get_int("qty"), Some(2_000_000_000), "full entry");

        // Same target again: position already there → delta 0 → no order.
        r.handle(&target(FRAC_ONE, 500_000, 2), &mut out);
        assert_eq!(out.len(), 1, "idempotent at the same target");

        // Flat: the exit is the mirror of the position.
        r.handle(&target(0, 500_000, 3), &mut out);
        assert_eq!(out[1].get_int("qty"), Some(-2_000_000_000), "full exit");
    }

    /// Regression: a dust price with huge equity pushes the sized delta past
    /// i64 — the old `as i64` cast WRAPPED into a garbage order. It must be
    /// refused, not wrapped.
    #[test]
    fn an_oversized_delta_is_refused_not_wrapped() {
        let mut r = RiskGate::new(i64::MAX, FRAC_ONE, 0, false);
        let mut out = Vec::new();
        // px = 1 (a 0.000001 dust price): desired ≈ i64::MAX × 1e6 ≫ i64::MAX.
        r.handle(&target(FRAC_ONE, 1, 1), &mut out);
        assert!(out.is_empty(), "unrepresentable delta refused, no order");
        // At px 2.0 the same equity sizes to ~i64::MAX/2 — representable, so
        // the gate still orders once the delta genuinely fits.
        r.handle(&target(FRAC_ONE, 2_000_000, 2), &mut out);
        assert_eq!(out.len(), 1, "representable sizing unaffected");
        assert!(out[0].get_int("qty").unwrap() > 0);
    }

    /// In-flight exposure never double-orders: a second target BEFORE the fill
    /// sizes against outstanding; the fill then moves it into position.
    #[test]
    fn the_risk_gate_tracks_outstanding_until_the_fill_arrives() {
        let mut r = RiskGate::new(1_000_000_000, FRAC_ONE, 0, false);
        let mut out = Vec::new();

        r.handle(&target(FRAC_ONE, 500_000, 1), &mut out);
        assert_eq!(out.len(), 1, "entry ordered");
        // Same target again, fill still in flight — nothing new to order.
        r.handle(&target(FRAC_ONE, 500_000, 2), &mut out);
        assert_eq!(out.len(), 1, "no double order while in flight");

        // The fill arrives (as the runtime would re-enter it).
        let fill = Event::new("fill", 3)
            .field("qty", Value::Int(2_000_000_000))
            .field("px", Value::Int(500_000));
        r.handle(&fill, &mut out);
        assert_eq!(out.len(), 1, "a fill produces no order");

        // Position is now real; going flat mirrors it exactly.
        r.handle(&target(0, 500_000, 4), &mut out);
        assert_eq!(out[1].get_int("qty"), Some(-2_000_000_000), "exact exit");
    }

    #[test]
    fn the_risk_gate_clamps_deadbands_and_kills() {
        // A runaway 5x request is clamped to max_frac (0.5 here).
        let mut r = RiskGate::new(1_000_000_000, FRAC_ONE / 2, 0, false);
        let mut out = Vec::new();
        r.handle(&target(5 * FRAC_ONE, 500_000, 1), &mut out);
        assert_eq!(
            out[0].get_int("qty"),
            Some(1_000_000_000),
            "clamped to half allocation"
        );

        // Deadband: a drift smaller than the band is not worth an order.
        let mut r = RiskGate::new(1_000_000_000, FRAC_ONE, 10_000_000, false);
        let mut out = Vec::new();
        r.handle(&target(FRAC_ONE, 500_000, 1), &mut out);
        r.handle(&target(FRAC_ONE - 1_000, 500_000, 2), &mut out); // ~0.1% drift
        assert_eq!(out.len(), 1, "the drift stayed inside the deadband");

        // Kill switch: nothing gets through.
        let mut r = RiskGate::new(1_000_000_000, FRAC_ONE, 0, true);
        let mut out = Vec::new();
        r.handle(&target(FRAC_ONE, 500_000, 1), &mut out);
        assert!(out.is_empty(), "kill switch refuses every target");
    }
}
