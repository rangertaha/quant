//! Smart order routing: choose which venue an order goes to.
//!
//! The [`BrokerRouter`](crate::engine::broker::BrokerRouter) routes each order to
//! the broker for its `venue` by default. When an operator configures a
//! [`RoutingSpec`] for a symbol — a **policy name** plus the **eligible venues**
//! — the router instead asks the named [`RoutingPolicy`] to rank those venues and
//! submits to the first available one, failing over down the ranking. The policy
//! set and eligible venues come from operator deploy config, never from strategy
//! code: a bot still cannot choose its own venue (the invariant the single-venue
//! path already enforces).
//!
//! Splitting one order across several venues is a future distribution mode; the
//! ranking seam supports it, but every built-in policy today returns a single
//! venue per order (one venue per order is the default).

use std::collections::BTreeMap;

use crate::core::event::Side;
use crate::core::{Price, Symbol, Venue};
use crate::engine::broker::Order;

/// The per-venue facts a policy ranks on. The router gathers these for the
/// eligible venues before routing, so a policy never touches a broker directly.
#[derive(Debug, Clone)]
pub struct VenueQuote {
    pub venue: Venue,
    /// Estimated fill cost (fees + slippage, in quote currency) on this venue, or
    /// `None` if the broker does not model it. A cost policy ranks `None` last.
    pub cost: Option<Price>,
    /// The venue's reference price for this order — from a per-venue price source
    /// when wired (best-price), else the shared reference (backtest/paper).
    pub price: Price,
    /// Whether the venue is accepting orders. An unhealthy venue is dropped from
    /// the ranking (never routed to), so health-aware routing is uniform across
    /// policies. `true` for every venue until a real source is wired (task #35).
    pub healthy: bool,
}

/// A routing rule: rank the candidate venues best-first for one order. The router
/// submits to the first registered venue in the ranking and fails over down it.
/// Only healthy venues should be returned; an empty ranking means "no venue can
/// take this order", which the router turns into a loud error, never a drop.
pub trait RoutingPolicy: Send {
    /// The name an operator config references, e.g. `"round-robin"`.
    fn name(&self) -> &str;

    /// Rank `candidates` best-first. `&mut self` so a stateful policy
    /// (round-robin, weighted) can advance its cursor deterministically.
    fn rank(&mut self, order: &Order, candidates: &[VenueQuote]) -> Vec<Venue>;
}

/// The healthy venues of `candidates`, preserving the caller's order.
fn healthy(candidates: &[VenueQuote]) -> Vec<&VenueQuote> {
    candidates.iter().filter(|c| c.healthy).collect()
}

/// Rotate evenly across the eligible venues, per symbol. The simplest way to
/// spread order flow (and rate-limit load) across venues.
#[derive(Debug, Default)]
pub struct RoundRobin {
    /// Next slot to start at, per symbol. Deterministic — no clock, no RNG.
    cursor: BTreeMap<Symbol, usize>,
}

impl RoutingPolicy for RoundRobin {
    fn name(&self) -> &str {
        "round-robin"
    }

    fn rank(&mut self, order: &Order, candidates: &[VenueQuote]) -> Vec<Venue> {
        let venues: Vec<Venue> = healthy(candidates).iter().map(|c| c.venue).collect();
        if venues.is_empty() {
            return Vec::new();
        }
        let slot = self.cursor.entry(order.symbol.clone()).or_insert(0);
        let start = *slot % venues.len();
        *slot = (start + 1) % venues.len();
        // The start venue first, then the rest — the tail is the failover order.
        (0..venues.len())
            .map(|k| venues[(start + k) % venues.len()])
            .collect()
    }
}

/// Distribute proportionally to static per-venue weights (weighted round-robin),
/// per symbol. Deterministic: each call picks the venue most behind its share
/// (`served[a] * weight[b] < served[b] * weight[a]`), then charges it. A venue
/// with no configured weight defaults to `1`; a weight of `0` excludes it.
#[derive(Debug, Default)]
pub struct Weighted {
    weights: BTreeMap<Venue, u32>,
    served: BTreeMap<Symbol, BTreeMap<Venue, u64>>,
}

impl Weighted {
    pub fn new(weights: BTreeMap<Venue, u32>) -> Self {
        Weighted {
            weights,
            served: BTreeMap::new(),
        }
    }

    /// Configured weight for `v`, defaulting to `1` when unspecified.
    fn weight(&self, v: Venue) -> u64 {
        self.weights.get(&v).copied().unwrap_or(1) as u64
    }
}

impl RoutingPolicy for Weighted {
    fn name(&self) -> &str {
        "weighted"
    }

    fn rank(&mut self, order: &Order, candidates: &[VenueQuote]) -> Vec<Venue> {
        // Healthy venues with a positive weight, paired with that weight.
        let mut pool: Vec<(Venue, u64)> = healthy(candidates)
            .iter()
            .map(|c| (c.venue, self.weight(c.venue)))
            .filter(|(_, w)| *w > 0)
            .collect();
        if pool.is_empty() {
            return Vec::new();
        }
        let counts = self.served.entry(order.symbol.clone()).or_default();
        // Most-behind-its-share first: served[a]/weight[a] < served[b]/weight[b],
        // compared by cross-multiplication to stay in integers. Ties break by
        // venue order so the ranking is fully deterministic.
        pool.sort_by(|(va, wa), (vb, wb)| {
            let sa = *counts.get(va).unwrap_or(&0);
            let sb = *counts.get(vb).unwrap_or(&0);
            (sa * wb).cmp(&(sb * wa)).then(va.cmp(vb))
        });
        // Charge the winner so the next call favors the others.
        *counts.entry(pool[0].0).or_insert(0) += 1;
        pool.into_iter().map(|(v, _)| v).collect()
    }
}

/// Route to the venue with the lowest estimated fill cost (fees + slippage).
/// Venues whose cost is unknown (`None`) rank last. Stateless.
#[derive(Debug, Default)]
pub struct LowestCost;

impl RoutingPolicy for LowestCost {
    fn name(&self) -> &str {
        "lowest-cost"
    }

    fn rank(&mut self, _order: &Order, candidates: &[VenueQuote]) -> Vec<Venue> {
        let mut pool = healthy(candidates);
        // Known cost (0) before unknown (1); within known, cheapest first; ties
        // by venue order for determinism.
        pool.sort_by(|a, b| cost_key(a).cmp(&cost_key(b)).then(a.venue.cmp(&b.venue)));
        pool.into_iter().map(|c| c.venue).collect()
    }
}

/// Sort key that places a known cost before an unknown one, cheapest first.
fn cost_key(q: &VenueQuote) -> (u8, Price) {
    match q.cost {
        Some(c) => (0, c),
        None => (1, Price(rust_decimal::Decimal::ZERO)),
    }
}

/// Route to the venue offering the best price for the order's side — lowest for a
/// buy, highest for a sell — using each venue's price from the wired source.
/// Stateless. With the default [`ReferenceSource`] every venue quotes the same
/// reference, so this degrades to a deterministic venue-order tiebreak until real
/// per-venue quotes land (task #35).
#[derive(Debug, Default)]
pub struct BestPrice;

impl RoutingPolicy for BestPrice {
    fn name(&self) -> &str {
        "best-price"
    }

    fn rank(&mut self, order: &Order, candidates: &[VenueQuote]) -> Vec<Venue> {
        let mut pool = healthy(candidates);
        match order.side {
            // A buyer wants the lowest ask; a seller wants the highest bid.
            Side::Buy => pool.sort_by(|a, b| a.price.0.cmp(&b.price.0).then(a.venue.cmp(&b.venue))),
            Side::Sell => {
                pool.sort_by(|a, b| b.price.0.cmp(&a.price.0).then(a.venue.cmp(&b.venue)))
            }
        }
        pool.into_iter().map(|c| c.venue).collect()
    }
}

/// Supplies each venue's current reference price and health for price/health-aware
/// routing. The default returns the shared reference and "healthy" for every
/// venue — correct for backtest/paper, and until per-venue live quotes land
/// (task #35), at which point a real source plugs in here without touching the
/// policies or the router.
pub trait VenueSource: Send {
    fn quote(&self, venue: Venue, symbol: &Symbol, reference: Price) -> (Price, bool);
}

/// The default source: every venue quotes the shared reference and is healthy.
#[derive(Debug, Default)]
pub struct ReferenceSource;

impl VenueSource for ReferenceSource {
    fn quote(&self, _venue: Venue, _symbol: &Symbol, reference: Price) -> (Price, bool) {
        (reference, true)
    }
}

/// An operator's routing configuration for one symbol: which policy to apply and
/// the venues it may choose among. Set on the router from deploy config.
#[derive(Debug, Clone)]
pub struct RoutingSpec {
    pub policy: String,
    pub eligible: Vec<Venue>,
}

/// The built-in policy registry: round-robin (the default), weighted (equal until
/// configured), lowest-cost, and best-price.
pub fn default_policies() -> BTreeMap<String, Box<dyn RoutingPolicy>> {
    let mut m: BTreeMap<String, Box<dyn RoutingPolicy>> = BTreeMap::new();
    m.insert("round-robin".into(), Box::new(RoundRobin::default()));
    m.insert("weighted".into(), Box::new(Weighted::new(BTreeMap::new())));
    m.insert("lowest-cost".into(), Box::new(LowestCost));
    m.insert("best-price".into(), Box::new(BestPrice));
    m
}

/// The default policy name applied when a route names none.
pub const DEFAULT_POLICY: &str = "round-robin";

/// Every built-in policy name, for validating operator config at startup.
pub const POLICY_NAMES: &[&str] = &["round-robin", "weighted", "lowest-cost", "best-price"];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Quantity;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    fn order(side: Side) -> Order {
        Order {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side,
            qty: Quantity(dec!(1)),
        }
    }

    fn quote(venue: Venue, cost: Option<Decimal>, price: Decimal, healthy: bool) -> VenueQuote {
        VenueQuote {
            venue,
            cost: cost.map(Price),
            price: Price(price),
            healthy,
        }
    }

    #[test]
    fn round_robin_rotates_and_lists_failover_tail() {
        let mut p = RoundRobin::default();
        let cands = vec![
            quote(Venue::Coinbase, None, dec!(100), true),
            quote(Venue::Kraken, None, dec!(100), true),
        ];
        // First call starts at Coinbase, second at Kraken, third back to Coinbase.
        assert_eq!(
            p.rank(&order(Side::Buy), &cands),
            vec![Venue::Coinbase, Venue::Kraken]
        );
        assert_eq!(
            p.rank(&order(Side::Buy), &cands),
            vec![Venue::Kraken, Venue::Coinbase]
        );
        assert_eq!(
            p.rank(&order(Side::Buy), &cands),
            vec![Venue::Coinbase, Venue::Kraken]
        );
    }

    #[test]
    fn round_robin_skips_unhealthy() {
        let mut p = RoundRobin::default();
        let cands = vec![
            quote(Venue::Coinbase, None, dec!(100), false),
            quote(Venue::Kraken, None, dec!(100), true),
        ];
        assert_eq!(p.rank(&order(Side::Buy), &cands), vec![Venue::Kraken]);
    }

    #[test]
    fn weighted_distributes_proportionally() {
        let weights = BTreeMap::from([(Venue::Coinbase, 3), (Venue::Kraken, 1)]);
        let mut p = Weighted::new(weights);
        let cands = vec![
            quote(Venue::Coinbase, None, dec!(100), true),
            quote(Venue::Kraken, None, dec!(100), true),
        ];
        // Over 8 orders a 3:1 weight sends 6 to Coinbase, 2 to Kraken.
        let mut coinbase = 0;
        let mut kraken = 0;
        for _ in 0..8 {
            match p.rank(&order(Side::Buy), &cands)[0] {
                Venue::Coinbase => coinbase += 1,
                Venue::Kraken => kraken += 1,
                other => panic!("unexpected venue {other:?}"),
            }
        }
        assert_eq!((coinbase, kraken), (6, 2));
    }

    #[test]
    fn weighted_excludes_zero_weight() {
        let weights = BTreeMap::from([(Venue::Coinbase, 0), (Venue::Kraken, 1)]);
        let mut p = Weighted::new(weights);
        let cands = vec![
            quote(Venue::Coinbase, None, dec!(100), true),
            quote(Venue::Kraken, None, dec!(100), true),
        ];
        assert_eq!(p.rank(&order(Side::Buy), &cands), vec![Venue::Kraken]);
    }

    #[test]
    fn lowest_cost_ranks_cheapest_first_unknown_last() {
        let mut p = LowestCost;
        let cands = vec![
            quote(Venue::Coinbase, Some(dec!(60)), dec!(100), true),
            quote(Venue::Kraken, Some(dec!(20)), dec!(100), true),
            quote(Venue::Binance, None, dec!(100), true),
        ];
        assert_eq!(
            p.rank(&order(Side::Buy), &cands),
            vec![Venue::Kraken, Venue::Coinbase, Venue::Binance]
        );
    }

    #[test]
    fn best_price_favors_low_for_buy_high_for_sell() {
        let mut p = BestPrice;
        let cands = vec![
            quote(Venue::Coinbase, None, dec!(101), true),
            quote(Venue::Kraken, None, dec!(100), true),
        ];
        // A buy wants the cheaper ask (Kraken); a sell wants the richer bid.
        assert_eq!(p.rank(&order(Side::Buy), &cands)[0], Venue::Kraken);
        assert_eq!(p.rank(&order(Side::Sell), &cands)[0], Venue::Coinbase);
    }

    #[test]
    fn a_policy_with_no_healthy_venue_ranks_empty() {
        let cands = vec![quote(Venue::Coinbase, None, dec!(100), false)];
        assert!(RoundRobin::default()
            .rank(&order(Side::Buy), &cands)
            .is_empty());
        assert!(LowestCost.rank(&order(Side::Buy), &cands).is_empty());
        assert!(BestPrice.rank(&order(Side::Buy), &cands).is_empty());
    }
}
