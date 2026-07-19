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
        after.abs() < before.abs()
            && (before.is_zero() || (after >= Decimal::ZERO) == (before >= Decimal::ZERO))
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

/// Compiled in. Not addressable by configuration.
fn mandatory() -> Vec<Box<dyn RiskCheck>> {
    vec![
        Box::new(KillSwitch),
        Box::new(DailyLoss::default()),
        Box::new(GlobalConcentration::default()),
        Box::new(OrderRate::default()),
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
        Gate {
            mandatory: mandatory(),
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

            if verdict == Verdict::Allow {
                state.apply(order, *price);
                state.orders_this_second += 1;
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
}
