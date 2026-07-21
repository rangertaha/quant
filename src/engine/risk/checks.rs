//! The mandatory prelude.

use rust_decimal::Decimal;

use crate::engine::broker::Order;
use crate::engine::risk::{ProvisionalState, RiskCheck, Verdict};

/// Halts everything. Exposure-reducing orders still pass — that is precisely
/// when you need them.
pub struct KillSwitch;

impl RiskCheck for KillSwitch {
    fn name(&self) -> &'static str {
        "RISK.KILL_SWITCH"
    }
    fn applies(&self, reducing: bool) -> bool {
        !reducing
    }
    fn exempt_on_bot_reduce(&self) -> bool {
        true // a bot closing its own leg is always de-risking, even if it offsets another
    }
    fn check(&self, _o: &Order, _p: Decimal, s: &ProvisionalState) -> Verdict {
        if s.kill_switch {
            Verdict::Reject("RISK.KILL_SWITCH")
        } else {
            Verdict::Allow
        }
    }
}

/// Mark-to-market loss against the day's opening equity.
pub struct DailyLoss {
    pub max_pct: Decimal,
}

impl Default for DailyLoss {
    fn default() -> Self {
        DailyLoss {
            max_pct: Decimal::try_from(0.05).unwrap_or_default(),
        }
    }
}

impl RiskCheck for DailyLoss {
    fn name(&self) -> &'static str {
        "RISK.DAILY_LOSS_HALT"
    }
    fn applies(&self, reducing: bool) -> bool {
        !reducing
    }
    fn exempt_on_bot_reduce(&self) -> bool {
        true // a bot de-risking itself must not be blocked by the daily-loss halt
    }
    fn check(&self, _o: &Order, _p: Decimal, s: &ProvisionalState) -> Verdict {
        if s.day_start_equity <= Decimal::ZERO {
            return Verdict::Allow;
        }
        let loss = (s.day_start_equity - s.equity) / s.day_start_equity;
        if loss >= self.max_pct {
            Verdict::Reject("RISK.DAILY_LOSS_HALT")
        } else {
            Verdict::Allow
        }
    }
}

/// Total exposure to one instrument, across every bot.
///
/// Per-bot limits do not compose: three bots each within their own sleeve can
/// collectively concentrate the whole account in one instrument.
pub struct GlobalConcentration {
    pub max_pct: Decimal,
}

impl Default for GlobalConcentration {
    fn default() -> Self {
        GlobalConcentration {
            max_pct: Decimal::try_from(0.30).unwrap_or_default(),
        }
    }
}

impl RiskCheck for GlobalConcentration {
    fn name(&self) -> &'static str {
        "RISK.GLOBAL_CONCENTRATION"
    }
    fn applies(&self, reducing: bool) -> bool {
        !reducing
    }
    fn exempt_on_bot_reduce(&self) -> bool {
        // Key the exemption off the ORIGINATING bot's own position, not the net.
        //
        // "De-risking must always be possible." Two bots holding offsetting legs
        // in one instrument (A long, B short) net to zero, so each bot closing
        // its OWN leg moves the *net* away from zero — net-keyed, concentration
        // would reject both self-closes and strand the incident flatten (the
        // exact state #30 addresses). A self-reducing order only ever shrinks the
        // originating bot's exposure; the net concentration it may reveal is
        // another bot's position, which has its own controls. Opening/increasing
        // orders still carry `bot_reducing = false`, so this cap continues to
        // block any order that *grows* a bot's exposure past the net limit.
        true
    }
    fn check(&self, o: &Order, p: Decimal, s: &ProvisionalState) -> Verdict {
        if s.equity <= Decimal::ZERO {
            return Verdict::Allow;
        }
        let after = (s.exposure_of(o.symbol.as_str()) + s.delta(o) * p).abs();
        if after / s.equity > self.max_pct {
            Verdict::Reject("RISK.GLOBAL_CONCENTRATION")
        } else {
            Verdict::Allow
        }
    }
}

/// Runaway-loop protection.
pub struct OrderRate {
    pub max_per_second: u32,
}

impl Default for OrderRate {
    fn default() -> Self {
        OrderRate { max_per_second: 10 }
    }
}

impl RiskCheck for OrderRate {
    fn name(&self) -> &'static str {
        "RISK.RATE_LIMIT"
    }
    fn applies(&self, _reducing: bool) -> bool {
        true
    }
    fn check(&self, _o: &Order, _p: Decimal, s: &ProvisionalState) -> Verdict {
        if s.orders_this_second >= self.max_per_second {
            Verdict::Reject("RISK.RATE_LIMIT")
        } else {
            Verdict::Allow
        }
    }
}

/// A per-bot cap, added as a plugin check.
pub struct SleeveCap {
    pub bot: String,
    pub max_notional: Decimal,
}

impl RiskCheck for SleeveCap {
    fn name(&self) -> &'static str {
        "RISK.SLEEVE_EXCEEDED"
    }
    fn applies(&self, reducing: bool) -> bool {
        !reducing
    }
    fn exempt_on_bot_reduce(&self) -> bool {
        true // per-bot cap: a bot closing its own leg is exempt
    }
    fn check(&self, o: &Order, p: Decimal, _s: &ProvisionalState) -> Verdict {
        if (o.qty.0 * p).abs() > self.max_notional {
            Verdict::Reject("RISK.SLEEVE_EXCEEDED")
        } else {
            Verdict::Allow
        }
    }
}
