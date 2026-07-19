//! Capital sleeves.
//!
//! A bot's `target(0.5)` means half of *its own sleeve*, never half the
//! account. Bots reason inside their own scaled world, so adding a bot cannot
//! silently change what existing bots do.

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::core::{Error, Result};

#[derive(Debug, Clone, Default)]
pub struct Allocator {
    sleeves: BTreeMap<String, Decimal>,
}

impl Allocator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Give `bot` a fraction of total equity.
    pub fn allocate(&mut self, bot: impl Into<String>, fraction: Decimal) -> Result<()> {
        let bot = bot.into();
        if fraction <= Decimal::ZERO || fraction > Decimal::ONE {
            return Err(Error::Other(anyhow::anyhow!(
                "VALIDATION.BAD_CONFIG: allocation must be in (0, 1], got {fraction}"
            )));
        }
        let total: Decimal = self
            .sleeves
            .iter()
            .filter(|(k, _)| *k != &bot)
            .map(|(_, v)| *v)
            .sum::<Decimal>()
            + fraction;

        // Fees need headroom: with every bot at target(1.0) and a 60bps taker,
        // allocations summing to exactly 1.0 leave the last bot unable to pay.
        let cap = Decimal::try_from(0.99).unwrap_or(Decimal::ONE);
        if total > cap {
            return Err(Error::Other(anyhow::anyhow!(
                "VALIDATION.ALLOCATION_EXCEEDED: sleeves would sum to {total}, cap is {cap}"
            )));
        }
        self.sleeves.insert(bot, fraction);
        Ok(())
    }

    pub fn sleeve(&self, bot: &str) -> Decimal {
        self.sleeves.get(bot).copied().unwrap_or_default()
    }

    /// Scale a bot's target into a fraction of *total* equity.
    pub fn scale(&self, bot: &str, target: Decimal) -> Decimal {
        target * self.sleeve(bot)
    }

    pub fn total_allocated(&self) -> Decimal {
        self.sleeves.values().copied().sum()
    }

    pub fn bots(&self) -> impl Iterator<Item = (&String, &Decimal)> {
        self.sleeves.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn a_target_is_scaled_by_the_sleeve() {
        let mut a = Allocator::new();
        a.allocate("btc_sma", dec!(0.4)).unwrap();
        // Half of a 40% sleeve is 20% of equity.
        assert_eq!(a.scale("btc_sma", dec!(0.5)), dec!(0.20));
    }

    #[test]
    fn an_unknown_bot_gets_no_capital() {
        let a = Allocator::new();
        assert_eq!(a.scale("ghost", dec!(1.0)), Decimal::ZERO);
    }

    #[test]
    fn sleeves_cannot_exceed_the_fee_headroom_cap() {
        let mut a = Allocator::new();
        a.allocate("one", dec!(0.5)).unwrap();
        a.allocate("two", dec!(0.4)).unwrap();
        let err = a.allocate("three", dec!(0.2)).expect_err("should exceed");
        assert!(err.to_string().contains("ALLOCATION_EXCEEDED"));
    }

    #[test]
    fn reallocating_a_bot_replaces_rather_than_adds() {
        let mut a = Allocator::new();
        a.allocate("b", dec!(0.5)).unwrap();
        a.allocate("b", dec!(0.6)).unwrap();
        assert_eq!(a.total_allocated(), dec!(0.6));
    }

    #[test]
    fn nonsensical_allocations_are_rejected() {
        let mut a = Allocator::new();
        assert!(a.allocate("b", dec!(0)).is_err());
        assert!(a.allocate("b", dec!(-0.1)).is_err());
        assert!(a.allocate("b", dec!(1.5)).is_err());
    }

    /// Adding a bot must not change what existing bots do.
    #[test]
    fn adding_a_bot_does_not_disturb_others() {
        let mut a = Allocator::new();
        a.allocate("first", dec!(0.4)).unwrap();
        let before = a.scale("first", dec!(1.0));
        a.allocate("second", dec!(0.3)).unwrap();
        assert_eq!(a.scale("first", dec!(1.0)), before);
    }
}
