//! The risk gate.
//!
//! The safety argument is "exactly one path to a broker, and it passes risk".
//! Three properties make that true rather than aspirational:
//!
//! 1. A **mandatory prelude** that is compiled in and cannot be disabled. An
//!    empty check list returning `Allow` is not a gate.
//! 2. Exemptions are **computed from the post-netting delta**, never from a
//!    command's name. Under netting, "flatten" on one bot can *increase* real
//!    exposure — a name-based carve-out would let the kill switch be bypassed
//!    by the one command guaranteed to be used during an incident.
//! 3. **Provisional state mutates between orders in a tick.** Two bots each
//!    adding 12% against a frozen 10% snapshot both compute "22%, under the
//!    30% cap" and together reach 34%.

mod checks;

pub use checks::{DailyLoss, GlobalConcentration, KillSwitch, OrderRate, SleeveCap};

use rust_decimal::Decimal;

use crate::core::event::Side;
use crate::core::Quantity;
use crate::engine::broker::Order;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Monotonically non-increasing, never sign-flipping. A check that could
    /// *raise* a size would put sizing back in a plugin.
    Reduce(Decimal),
    Reject(&'static str),
}

/// What a check may see. Mutates as approved orders are applied.
#[derive(Debug, Clone, Default)]
pub struct ProvisionalState {
    pub equity: Decimal,
    /// Filled position, plus working orders, per instrument.
    pub exposure: std::collections::BTreeMap<String, Decimal>,
    pub day_start_equity: Decimal,
    pub kill_switch: bool,
    pub orders_this_second: u32,
}

impl ProvisionalState {
    /// Clear the per-second order counter.
    ///
    /// Nothing reset this previously, so after N approved orders the rate
    /// limit rejected permanently. The caller owns the window boundary because
    /// only it knows the clock.
    pub fn begin_second(&mut self) {
        self.orders_this_second = 0;
    }
}

impl ProvisionalState {
    pub fn exposure_of(&self, symbol: &str) -> Decimal {
        self.exposure.get(symbol).copied().unwrap_or_default()
    }

    /// Signed position change this order would cause.
    pub fn delta(&self, order: &Order) -> Decimal {
        match order.side {
            Side::Buy => order.qty.0,
            Side::Sell => -order.qty.0,
        }
    }

    /// Does this order reduce absolute exposure?
    ///
    /// Computed, not named. This is what makes an exemption safe.
    pub fn is_reducing(&self, order: &Order, price: Decimal) -> bool {
        let before = self.exposure_of(order.symbol.as_str());
        let after = before + self.delta(order) * price;
        // Zero is sign-compatible with BOTH directions. Requiring
        // `(after >= 0) == (before >= 0)` classified covering a short to
        // EXACTLY flat as non-reducing — so the kill switch rejected the one
        // order an incident calls for, while the equivalent long close passed.
        after.abs() < before.abs()
            && (before.is_zero()
                || after.is_zero()
                || (after > Decimal::ZERO) == (before > Decimal::ZERO))
    }

    /// Apply an approved order, so the next order in the tick sees it.
    pub fn apply(&mut self, order: &Order, price: Decimal) {
        let change = self.delta(order) * price;
        *self
            .exposure
            .entry(order.symbol.as_str().to_string())
            .or_default() += change;
    }
}

pub trait RiskCheck: Send + Sync {
    fn name(&self) -> &'static str;
    /// Whether this check applies to exposure-reducing orders.
    fn applies(&self, reducing: bool) -> bool;
    fn check(&self, order: &Order, price: Decimal, state: &ProvisionalState) -> Verdict;
}

/// Tunable thresholds for the mandatory checks.
///
/// The CHECKS are compiled in and cannot be removed; only their limits are
/// configurable. That distinction matters: an operator may tighten a cap, but
/// no configuration can produce a gate that always allows.
#[derive(Debug, Clone, Copy)]
pub struct GateLimits {
    /// Max fraction of equity in one instrument, across every bot.
    pub max_concentration: Decimal,
    pub max_daily_loss: Decimal,
    pub max_orders_per_second: u32,
}

impl Default for GateLimits {
    fn default() -> Self {
        GateLimits {
            max_concentration: Decimal::try_from(0.30).unwrap_or_default(),
            max_daily_loss: Decimal::try_from(0.05).unwrap_or_default(),
            max_orders_per_second: 10,
        }
    }
}

impl GateLimits {
    /// Limits for a SINGLE-strategy backtest.
    ///
    /// Concentration is a *portfolio* limit — it exists because per-bot caps do
    /// not compose, so several bots can stack into one instrument. A lone
    /// strategy deploying its whole allocation is not that failure, and capping
    /// it at 30% would make every single-strategy backtest meaningless.
    ///
    /// The kill switch, daily-loss halt and rate limit still apply, so this
    /// relaxes a threshold rather than removing a check. A multi-bot portfolio
    /// backtest uses `default()`.
    pub fn single_strategy() -> Self {
        GateLimits {
            max_concentration: Decimal::ONE,
            ..Default::default()
        }
    }
}

/// Compiled in. Only the thresholds are configurable, never the membership.
fn mandatory(limits: GateLimits) -> Vec<Box<dyn RiskCheck>> {
    vec![
        Box::new(KillSwitch),
        Box::new(DailyLoss {
            max_pct: limits.max_daily_loss,
        }),
        Box::new(GlobalConcentration {
            max_pct: limits.max_concentration,
        }),
        Box::new(OrderRate {
            max_per_second: limits.max_orders_per_second,
        }),
    ]
}

pub struct Gate {
    mandatory: Vec<Box<dyn RiskCheck>>,
    plugins: Vec<Box<dyn RiskCheck>>,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    pub fn new() -> Self {
        Self::with_limits(GateLimits::default())
    }

    pub fn with_limits(limits: GateLimits) -> Self {
        Gate {
            mandatory: mandatory(limits),
            plugins: Vec::new(),
        }
    }

    /// Plugin checks *append*. They never replace the prelude.
    pub fn with_check(mut self, check: Box<dyn RiskCheck>) -> Self {
        self.plugins.push(check);
        self
    }

    /// Evaluate a batch, applying each approved order to `state` before the
    /// next is considered.
    pub fn evaluate(
        &self,
        orders: &[(Order, Decimal)],
        state: &mut ProvisionalState,
    ) -> Vec<Verdict> {
        let mut out = Vec::with_capacity(orders.len());
        for (order, price) in orders {
            let reducing = state.is_reducing(order, *price);
            let mut verdict = Verdict::Allow;

            for check in self.mandatory.iter().chain(self.plugins.iter()) {
                if !check.applies(reducing) {
                    continue;
                }
                match check.check(order, *price, state) {
                    Verdict::Allow => {}
                    other => {
                        verdict = other;
                        break;
                    }
                }
            }

            // Both an allowed and a *reduced* order execute, so both must be
            // applied to the provisional state (and count toward the rate) before
            // the next order is weighed — otherwise a later order is measured
            // against stale exposure and can stack past a shared cap. A reduced
            // order is applied at its reduced size; only a reject applies nothing.
            match &verdict {
                Verdict::Allow => {
                    state.apply(order, *price);
                    state.orders_this_second += 1;
                }
                Verdict::Reduce(new_qty) => {
                    let mut resized = order.clone();
                    resized.qty = Quantity(*new_qty);
                    state.apply(&resized, *price);
                    state.orders_this_second += 1;
                }
                Verdict::Reject(_) => {}
            }
            out.push(verdict);
        }
        out
    }

    pub fn mandatory_len(&self) -> usize {
        self.mandatory.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Quantity, Symbol};
    use rust_decimal_macros::dec;

    fn order(side: Side, qty: Decimal) -> Order {
        Order {
            venue: crate::core::Venue::Coinbase,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side,
            qty: Quantity(qty),
        }
    }

    fn state(equity: Decimal) -> ProvisionalState {
        ProvisionalState {
            equity,
            day_start_equity: equity,
            ..Default::default()
        }
    }

    /// An empty check list returning Allow is not a gate. The prelude is
    /// compiled in and there is no API to remove it.
    #[test]
    fn the_gate_rejects_even_with_no_plugin_checks() {
        let gate = Gate::new();
        assert!(gate.mandatory_len() >= 4);

        let mut s = state(dec!(10000));
        s.kill_switch = true;
        let v = gate.evaluate(&[(order(Side::Buy, dec!(1)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.KILL_SWITCH"));
    }

    /// The exemption that must be computed rather than named.
    ///
    /// With the kill switch engaged, a sell that reduces a long position is
    /// permitted — that is exactly when you need it. A buy is not.
    #[test]
    fn exposure_reducing_orders_pass_the_kill_switch() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.kill_switch = true;
        s.exposure.insert("BTC-USD".into(), dec!(1000));

        let sell = gate.evaluate(&[(order(Side::Sell, dec!(5)), dec!(100))], &mut s);
        assert_eq!(
            sell[0],
            Verdict::Allow,
            "de-risking must always be possible"
        );

        let buy = gate.evaluate(&[(order(Side::Buy, dec!(5)), dec!(100))], &mut s);
        assert_eq!(buy[0], Verdict::Reject("RISK.KILL_SWITCH"));
    }

    /// A "flatten" that would flip the position past zero is NOT reducing, and
    /// must not inherit the carve-out. This is the case a name-based exemption
    /// gets wrong.
    /// Covering a short to EXACTLY flat is reducing. It previously was not,
    /// so the kill switch blocked the very order an incident calls for — while
    /// the equivalent long close passed.
    #[test]
    fn covering_a_short_to_flat_is_reducing() {
        let mut s = state(dec!(10000));
        s.exposure.insert("BTC-USD".into(), dec!(-1000));
        assert!(
            s.is_reducing(&order(Side::Buy, dec!(10)), dec!(100)),
            "-1000 -> 0 must be reducing"
        );

        s.kill_switch = true;
        let gate = Gate::new();
        let v = gate.evaluate(&[(order(Side::Buy, dec!(10)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Allow, "must be able to flatten a short");
    }

    #[test]
    fn closing_a_long_to_flat_is_also_reducing() {
        let mut s = state(dec!(10000));
        s.exposure.insert("BTC-USD".into(), dec!(1000));
        assert!(s.is_reducing(&order(Side::Sell, dec!(10)), dec!(100)));
    }

    #[test]
    fn an_order_that_flips_the_sign_is_not_treated_as_reducing() {
        let s = state(dec!(10000));
        let mut s2 = s.clone();
        s2.exposure.insert("BTC-USD".into(), dec!(100));

        // Selling 5 @ 100 = -500 against +100 exposure lands at -400: larger
        // in magnitude and sign-flipped.
        assert!(!s2.is_reducing(&order(Side::Sell, dec!(5)), dec!(100)));
        // Selling 0.5 @ 100 = -50 lands at +50: genuinely smaller.
        assert!(s2.is_reducing(&order(Side::Sell, dec!(0.5)), dec!(100)));
    }

    /// Two orders in one tick, each individually within the cap, together
    /// exceeding it. A frozen snapshot would approve both.
    #[test]
    fn provisional_state_prevents_two_orders_from_stacking_past_a_cap() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.exposure.insert("BTC-USD".into(), dec!(1000)); // 10%

        // Each order adds 12% — either alone reaches 22%, under the 30% cap.
        let batch = vec![
            (order(Side::Buy, dec!(12)), dec!(100)),
            (order(Side::Buy, dec!(12)), dec!(100)),
        ];
        let verdicts = gate.evaluate(&batch, &mut s);

        assert_eq!(verdicts[0], Verdict::Allow);
        assert_eq!(
            verdicts[1],
            Verdict::Reject("RISK.GLOBAL_CONCENTRATION"),
            "the second must see the first applied"
        );
    }

    #[test]
    fn concentration_is_measured_against_total_equity() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        // 40% of equity in one instrument, over the 30% cap.
        let v = gate.evaluate(&[(order(Side::Buy, dec!(40)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.GLOBAL_CONCENTRATION"));
    }

    #[test]
    fn a_daily_loss_breach_halts_new_exposure() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.equity = dec!(9400); // -6%, past the 5% limit
        let v = gate.evaluate(&[(order(Side::Buy, dec!(1)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.DAILY_LOSS_HALT"));
    }

    #[test]
    fn a_daily_loss_halt_still_permits_closing_out() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.equity = dec!(9400);
        s.exposure.insert("BTC-USD".into(), dec!(1000));
        let v = gate.evaluate(&[(order(Side::Sell, dec!(5)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Allow);
    }

    #[test]
    fn the_rate_limit_applies_to_reducing_orders_too() {
        // A runaway loop emitting sells is still a runaway loop.
        let gate = Gate::new();
        let mut s = state(dec!(1000000));
        s.orders_this_second = 10;
        s.exposure.insert("BTC-USD".into(), dec!(10000));
        let v = gate.evaluate(&[(order(Side::Sell, dec!(1)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.RATE_LIMIT"));
    }

    /// Limits are configurable; membership is not. No configuration can
    /// produce a gate that always allows.
    #[test]
    fn relaxing_a_limit_does_not_remove_the_check() {
        let gate = Gate::with_limits(GateLimits::single_strategy());
        assert_eq!(gate.mandatory_len(), 4, "every check is still present");

        // Concentration is relaxed to 100%...
        let mut s = state(dec!(10000));
        let v = gate.evaluate(&[(order(Side::Buy, dec!(100)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Allow);

        // ...but the kill switch still bites.
        let mut s = state(dec!(10000));
        s.kill_switch = true;
        let v = gate.evaluate(&[(order(Side::Buy, dec!(1)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.KILL_SWITCH"));
    }

    #[test]
    fn plugin_checks_append_to_the_prelude() {
        let gate = Gate::new().with_check(Box::new(SleeveCap {
            bot: "b".into(),
            max_notional: dec!(500),
        }));
        let mut s = state(dec!(1000000));
        let v = gate.evaluate(&[(order(Side::Buy, dec!(10)), dec!(100))], &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.SLEEVE_EXCEEDED"));
    }

    #[test]
    fn a_rejected_order_does_not_move_provisional_state() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        gate.evaluate(&[(order(Side::Buy, dec!(40)), dec!(100))], &mut s);
        assert_eq!(s.exposure_of("BTC-USD"), Decimal::ZERO);
    }

    /// A check that resizes an order down. The gate must execute the order at
    /// the REDUCED size — applying it to the provisional state and counting it
    /// toward the rate — not skip it as if rejected.
    struct ForceReduce(Decimal);
    impl RiskCheck for ForceReduce {
        fn name(&self) -> &'static str {
            "TEST.FORCE_REDUCE"
        }
        fn applies(&self, _reducing: bool) -> bool {
            true
        }
        fn check(&self, _order: &Order, _price: Decimal, _state: &ProvisionalState) -> Verdict {
            Verdict::Reduce(self.0)
        }
    }

    #[test]
    fn a_reduced_order_is_applied_at_its_reduced_size() {
        // Half the order's qty. Equity is large so the mandatory checks pass and
        // the plugin's Reduce is the deciding verdict.
        let gate = Gate::new().with_check(Box::new(ForceReduce(dec!(5))));
        let mut s = state(dec!(1000000));

        let v = gate.evaluate(&[(order(Side::Buy, dec!(10)), dec!(100))], &mut s);

        assert_eq!(v[0], Verdict::Reduce(dec!(5)));
        // The reduced order still executes: exposure reflects 5 @ 100 = 500,
        // not the full 10 @ 100 = 1000 — proving `state.apply` ran at the
        // reduced qty rather than being skipped.
        assert_eq!(s.exposure_of("BTC-USD"), dec!(500));
        assert_eq!(s.orders_this_second, 1, "a reduced order counts toward the rate");
    }
}
