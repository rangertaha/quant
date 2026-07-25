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
    /// *raise* a size would put sizing back in a plugin. ENFORCED by
    /// [`Gate::evaluate`], fail-closed: a malformed reduction (≤ 0, or larger
    /// than the order) from a buggy plugin check becomes
    /// `Reject("RISK.INVALID_REDUCE")` rather than being trusted.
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

/// Does `order` reduce the magnitude of `position` — the ORIGINATING bot's own
/// current quantity for the order's instrument?
///
/// The per-bot analogue of [`ProvisionalState::is_reducing`], on a scalar
/// signed quantity instead of net notional. A bot closing its own leg is
/// de-risking *itself* even when that leg offsets another bot's, so the net is
/// unchanged and `is_reducing` would say "not reducing". Safety and per-bot
/// checks (kill switch, daily-loss halt, sleeve cap) must still let that close
/// through — see [`RiskCheck::exempt_on_bot_reduce`].
fn reduces_position(position: Decimal, order: &Order) -> bool {
    let delta = match order.side {
        Side::Buy => order.qty.0,
        Side::Sell => -order.qty.0,
    };
    let after = position + delta;
    // Same zero-crossing logic as `is_reducing`: a close to exactly flat counts
    // as reducing, but flipping through zero to the other side does not.
    after.abs() < position.abs()
        && (position.is_zero()
            || after.is_zero()
            || (after > Decimal::ZERO) == (position > Decimal::ZERO))
}

pub trait RiskCheck: Send + Sync {
    fn name(&self) -> &'static str;
    /// Whether this check applies to exposure-reducing orders.
    fn applies(&self, reducing: bool) -> bool;
    fn check(&self, order: &Order, price: Decimal, state: &ProvisionalState) -> Verdict;

    /// Whether this check's reducing-exemption keys off the ORIGINATING BOT's own
    /// position (a bot de-risking itself) rather than the NET account exposure.
    ///
    /// Safety and per-bot checks (kill switch, daily-loss halt, sleeve cap) must
    /// exempt a bot closing its OWN leg even when that leg offsets another bot's —
    /// otherwise a flatten during an incident is rejected because the net didn't
    /// move toward zero (two bots long+short in one symbol each cancel the other's
    /// close from the net's view), stranding positions in exactly the incident the
    /// exemption exists for. Net-exposure caps (concentration) keep using net
    /// reducing, since they genuinely limit the account's net position. Default is
    /// net (the conservative choice for a new plugin check).
    fn exempt_on_bot_reduce(&self) -> bool {
        false
    }
}

/// Tunable thresholds for the mandatory checks.
///
/// The CHECKS are compiled in and cannot be removed; only their limits are
/// configurable. That distinction matters: an operator may tighten a cap, but
/// no configuration can produce a gate that always allows.
#[derive(Debug, Clone, Copy, PartialEq)]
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
    ///
    /// Each entry is `(order, price, bot_position)` — the originating bot's own
    /// current position for the order's instrument. Safety/per-bot checks exempt
    /// an order that reduces the *bot's own* leg; net-exposure checks exempt only
    /// an order that reduces the *net*.
    pub fn evaluate(
        &self,
        orders: &[(Order, Decimal, Decimal)],
        state: &mut ProvisionalState,
    ) -> Vec<Verdict> {
        let mut out = Vec::with_capacity(orders.len());
        crate::observability::orders_proposed(orders.len() as u64);
        for (order, price, bot_position) in orders {
            let net_reducing = state.is_reducing(order, *price);
            let bot_reducing = reduces_position(*bot_position, order);
            let mut verdict = Verdict::Allow;

            for check in self.mandatory.iter().chain(self.plugins.iter()) {
                let reducing = if check.exempt_on_bot_reduce() {
                    bot_reducing
                } else {
                    net_reducing
                };
                if !check.applies(reducing) {
                    continue;
                }
                match check.check(order, *price, state) {
                    Verdict::Allow => {}
                    // The Reduce invariant (never raise a size, never flip
                    // sign) is enforced HERE, not trusted: every mandatory
                    // check upstream evaluated the ORIGINAL qty, so an
                    // up-sized or negative "reduction" from a buggy plugin
                    // check would execute unexamined — sizing back in a
                    // plugin's hands. Fail closed instead.
                    Verdict::Reduce(q) if q <= Decimal::ZERO || q > order.qty.0 => {
                        verdict = Verdict::Reject("RISK.INVALID_REDUCE");
                        break;
                    }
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
                    crate::observability::order_approved();
                }
                Verdict::Reduce(new_qty) => {
                    let mut resized = order.clone();
                    resized.qty = Quantity(*new_qty);
                    state.apply(&resized, *price);
                    state.orders_this_second += 1;
                    crate::observability::order_approved();
                }
                Verdict::Reject(code) => crate::observability::order_rejected(code),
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

    /// Single-bot convenience: with one bot the bot's own position equals the
    /// net exposure, so derive `bot_position` from the provisional state. Keeps
    /// these single-order tests exercising the same behaviour after `evaluate`
    /// grew a per-bot-position argument.
    fn ev(gate: &Gate, o: Order, price: Decimal, s: &mut ProvisionalState) -> Vec<Verdict> {
        let bot_position = if price.is_zero() {
            Decimal::ZERO
        } else {
            s.exposure_of(o.symbol.as_str()) / price
        };
        gate.evaluate(&[(o, price, bot_position)], s)
    }

    /// An empty check list returning Allow is not a gate. The prelude is
    /// compiled in and there is no API to remove it.
    #[test]
    fn the_gate_rejects_even_with_no_plugin_checks() {
        let gate = Gate::new();
        assert!(gate.mandatory_len() >= 4);

        let mut s = state(dec!(10000));
        s.kill_switch = true;
        let v = ev(&gate, order(Side::Buy, dec!(1)), dec!(100), &mut s);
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

        let sell = ev(&gate, order(Side::Sell, dec!(5)), dec!(100), &mut s);
        assert_eq!(
            sell[0],
            Verdict::Allow,
            "de-risking must always be possible"
        );

        let buy = ev(&gate, order(Side::Buy, dec!(5)), dec!(100), &mut s);
        assert_eq!(buy[0], Verdict::Reject("RISK.KILL_SWITCH"));
    }

    /// Two bots hold offsetting legs in one instrument — A long, B short — so the
    /// net is flat. Under the kill switch BOTH must be able to close their OWN
    /// leg, even though each close moves the *net* away from zero. A net-only
    /// exemption (`is_reducing`) says neither is reducing and strands both in
    /// exactly the incident the kill switch exists for; the per-bot exemption
    /// (`reduces_position`, keyed off each bot's own position) lets them out.
    #[test]
    fn offsetting_legs_can_both_flatten_under_the_kill_switch() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.kill_switch = true;
        // Net is flat: +1000 (bot A) and -1000 (bot B) cancel.
        s.exposure.insert("BTC-USD".into(), Decimal::ZERO);

        // A's sell against a flat NET is not net-reducing (0 -> -1000), so a
        // net-only kill switch would reject it. Its own position is +10, so it
        // IS bot-reducing.
        let a_close = gate.evaluate(
            &[(order(Side::Sell, dec!(10)), dec!(100), dec!(10))],
            &mut s,
        );
        assert_eq!(
            a_close[0],
            Verdict::Allow,
            "bot A must be able to close its own long under the kill switch"
        );

        // B's buy closes its short (own position -10 -> 0).
        let b_close = gate.evaluate(
            &[(order(Side::Buy, dec!(10)), dec!(100), dec!(-10))],
            &mut s,
        );
        assert_eq!(
            b_close[0],
            Verdict::Allow,
            "bot B must be able to close its own short under the kill switch"
        );
    }

    /// The per-bot exemption is not a blanket bypass: a bot OPENING/increasing
    /// its own leg under the kill switch is still rejected, even if the net
    /// happens to move toward zero from another bot's larger opposite position.
    #[test]
    fn per_bot_exemption_does_not_pass_a_bot_increasing_its_own_leg() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.kill_switch = true;
        // Net is short -2000 (some other bot). This bot is flat and wants to buy,
        // which is net-reducing but INCREASES this bot's own (zero) position.
        s.exposure.insert("BTC-USD".into(), dec!(-2000));
        let v = gate.evaluate(
            &[(order(Side::Buy, dec!(5)), dec!(100), Decimal::ZERO)],
            &mut s,
        );
        assert_eq!(
            v[0],
            Verdict::Reject("RISK.KILL_SWITCH"),
            "opening a fresh leg is not de-risking that bot, kill switch must bite"
        );
    }

    /// Two bots hold offsetting legs each OVER the concentration cap (A +40%,
    /// B -40%, net 0 — reachable by interleaved builds that keep the net under
    /// the cap the whole way). Flattening must let BOTH close their own leg, even
    /// though each self-close un-hedges the net to 40%. A net-keyed concentration
    /// cap rejects both self-closes and strands the incident flatten; the per-bot
    /// exemption lets a bot always de-risk itself.
    #[test]
    fn offsetting_over_cap_legs_can_both_flatten_past_concentration() {
        let gate = Gate::new(); // 30% concentration cap, kill switch off
        let mut s = state(dec!(10000));
        s.exposure.insert("BTC-USD".into(), Decimal::ZERO); // net flat

        // A closes its +40 (=40% of equity) long; its own position is +40.
        let a = gate.evaluate(
            &[(order(Side::Sell, dec!(40)), dec!(100), dec!(40))],
            &mut s,
        );
        assert_eq!(
            a[0],
            Verdict::Allow,
            "bot A must close its own over-cap long"
        );

        // B closes its -40 short; A's close moved the net to -4000, but B is
        // reducing its OWN leg, so concentration must not block it either.
        let b = gate.evaluate(
            &[(order(Side::Buy, dec!(40)), dec!(100), dec!(-40))],
            &mut s,
        );
        assert_eq!(
            b[0],
            Verdict::Allow,
            "bot B must close its own over-cap short"
        );
    }

    /// The concentration exemption is per-bot-reduce only: a bot OPENING an
    /// over-cap position is still rejected, even if the net happens to be flat.
    #[test]
    fn concentration_still_blocks_a_bot_opening_over_the_cap() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        // Flat net, flat bot: a 40% open is not reducing anyone → capped.
        let v = gate.evaluate(
            &[(order(Side::Buy, dec!(40)), dec!(100), Decimal::ZERO)],
            &mut s,
        );
        assert_eq!(v[0], Verdict::Reject("RISK.GLOBAL_CONCENTRATION"));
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
        let v = ev(&gate, order(Side::Buy, dec!(10)), dec!(100), &mut s);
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
            (order(Side::Buy, dec!(12)), dec!(100), dec!(10)),
            (order(Side::Buy, dec!(12)), dec!(100), dec!(10)),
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
        let v = ev(&gate, order(Side::Buy, dec!(40)), dec!(100), &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.GLOBAL_CONCENTRATION"));
    }

    #[test]
    fn a_daily_loss_breach_halts_new_exposure() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.equity = dec!(9400); // -6%, past the 5% limit
        let v = ev(&gate, order(Side::Buy, dec!(1)), dec!(100), &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.DAILY_LOSS_HALT"));
    }

    #[test]
    fn a_daily_loss_halt_still_permits_closing_out() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        s.equity = dec!(9400);
        s.exposure.insert("BTC-USD".into(), dec!(1000));
        let v = ev(&gate, order(Side::Sell, dec!(5)), dec!(100), &mut s);
        assert_eq!(v[0], Verdict::Allow);
    }

    /// The rate cap is runaway-loop protection, but a risk-REDUCING order is
    /// exempt — the same "de-risking must always be possible" stance as
    /// GlobalConcentration. Otherwise an operator's flatten loses to the new
    /// entries that filled the per-second budget (`on_bar` batches Running-bot
    /// opens before Flattening-bot closes, and the gate walks front-to-back). A
    /// reduce can't run away: it is bounded by the position, and the moment it
    /// crosses flat a further order OPENS a position and is no longer reducing, so
    /// it is caught by the cap again.
    #[test]
    fn the_rate_limit_exempts_reducing_orders_but_still_caps_openers() {
        let gate = Gate::new();

        // A reducing sell (long 100 @ 100, sell 1) at the cap is EXEMPT -> allowed.
        let mut s = state(dec!(1000000));
        s.orders_this_second = 10;
        s.exposure.insert("BTC-USD".into(), dec!(10000));
        let reduce = ev(&gate, order(Side::Sell, dec!(1)), dec!(100), &mut s);
        assert_eq!(
            reduce[0],
            Verdict::Allow,
            "a de-risking exit is not rate-capped"
        );

        // An OPENING buy from flat at the cap is still rejected (runaway guard).
        let mut s = state(dec!(1000000));
        s.orders_this_second = 10;
        let open = ev(&gate, order(Side::Buy, dec!(1)), dec!(100), &mut s);
        assert_eq!(
            open[0],
            Verdict::Reject("RISK.RATE_LIMIT"),
            "new risk is still capped"
        );
    }

    /// Limits are configurable; membership is not. No configuration can
    /// produce a gate that always allows.
    #[test]
    fn relaxing_a_limit_does_not_remove_the_check() {
        let gate = Gate::with_limits(GateLimits::single_strategy());
        assert_eq!(gate.mandatory_len(), 4, "every check is still present");

        // Concentration is relaxed to 100%...
        let mut s = state(dec!(10000));
        let v = ev(&gate, order(Side::Buy, dec!(100)), dec!(100), &mut s);
        assert_eq!(v[0], Verdict::Allow);

        // ...but the kill switch still bites.
        let mut s = state(dec!(10000));
        s.kill_switch = true;
        let v = ev(&gate, order(Side::Buy, dec!(1)), dec!(100), &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.KILL_SWITCH"));
    }

    #[test]
    fn plugin_checks_append_to_the_prelude() {
        let gate = Gate::new().with_check(Box::new(SleeveCap {
            bot: "b".into(),
            max_notional: dec!(500),
        }));
        let mut s = state(dec!(1000000));
        let v = ev(&gate, order(Side::Buy, dec!(10)), dec!(100), &mut s);
        assert_eq!(v[0], Verdict::Reject("RISK.SLEEVE_EXCEEDED"));
    }

    #[test]
    fn a_rejected_order_does_not_move_provisional_state() {
        let gate = Gate::new();
        let mut s = state(dec!(10000));
        ev(&gate, order(Side::Buy, dec!(40)), dec!(100), &mut s);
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

        let v = ev(&gate, order(Side::Buy, dec!(10)), dec!(100), &mut s);

        assert_eq!(v[0], Verdict::Reduce(dec!(5)));
        // The reduced order still executes: exposure reflects 5 @ 100 = 500,
        // not the full 10 @ 100 = 1000 — proving `state.apply` ran at the
        // reduced qty rather than being skipped.
        assert_eq!(s.exposure_of("BTC-USD"), dec!(500));
        assert_eq!(
            s.orders_this_second, 1,
            "a reduced order counts toward the rate"
        );
    }

    #[test]
    fn an_upsizing_reduce_is_rejected_not_trusted() {
        // A buggy plugin check "reduces" 10 to 20. The mandatory prelude only
        // ever examined qty 10, so trusting the verdict would execute a doubled
        // order no check has seen. The gate must fail closed.
        let gate = Gate::new().with_check(Box::new(ForceReduce(dec!(20))));
        let mut s = state(dec!(1000000));

        let v = ev(&gate, order(Side::Buy, dec!(10)), dec!(100), &mut s);

        assert_eq!(v[0], Verdict::Reject("RISK.INVALID_REDUCE"));
        assert_eq!(
            s.exposure_of("BTC-USD"),
            Decimal::ZERO,
            "nothing was applied to provisional state"
        );
        assert_eq!(s.orders_this_second, 0, "a rejected order is not counted");
    }

    #[test]
    fn a_negative_reduce_is_rejected_not_trusted() {
        // Reduce(-5) would invert side semantics downstream (a Buy of -5 books
        // as a sell, with a negative fee). Fail closed.
        let gate = Gate::new().with_check(Box::new(ForceReduce(dec!(-5))));
        let mut s = state(dec!(1000000));

        let v = ev(&gate, order(Side::Buy, dec!(10)), dec!(100), &mut s);

        assert_eq!(v[0], Verdict::Reject("RISK.INVALID_REDUCE"));
        assert_eq!(s.exposure_of("BTC-USD"), Decimal::ZERO);
    }

    #[test]
    fn a_zero_reduce_is_rejected_not_submitted() {
        // Reduce(0) is "don't trade" wearing an approval — passing it through
        // would submit a zero-qty order and count a phantom trade.
        let gate = Gate::new().with_check(Box::new(ForceReduce(Decimal::ZERO)));
        let mut s = state(dec!(1000000));

        let v = ev(&gate, order(Side::Buy, dec!(10)), dec!(100), &mut s);

        assert_eq!(v[0], Verdict::Reject("RISK.INVALID_REDUCE"));
    }

    #[test]
    fn a_reduce_at_exactly_the_order_qty_still_executes() {
        // The boundary: q == order.qty is a no-op reduction, not an up-size —
        // it must stay approved.
        let gate = Gate::new().with_check(Box::new(ForceReduce(dec!(10))));
        let mut s = state(dec!(1000000));

        let v = ev(&gate, order(Side::Buy, dec!(10)), dec!(100), &mut s);

        assert_eq!(v[0], Verdict::Reduce(dec!(10)));
        assert_eq!(s.exposure_of("BTC-USD"), dec!(1000));
    }
}
