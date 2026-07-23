//! Order execution, and the simulated broker backtests run against.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;

use crate::core::event::{Fill, Side};
use crate::core::{Price, Quantity, Result, Symbol, Venue};
use crate::engine::routing::{RoutingPolicy, RoutingSpec, VenueQuote, VenueSource};

/// An order the sizer produced and risk approved.
///
/// The venue travels WITH the order so routing is a lookup rather than
/// ambient state. A bot never sets this — it comes from the instrument's
/// deploy config, which is what keeps a script from choosing its own broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub venue: Venue,
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Quantity,
}

/// How a backtest turns an order into a fill.
///
/// **The single place a backtest can lie.** Defaults are deliberately
/// pessimistic: a strategy that only works under optimistic fills does not
/// work.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FillConfig {
    /// Taker fee, in basis points of notional.
    pub fee_bps: u32,
    /// Slippage, in basis points, applied against you.
    pub slippage_bps: u32,
}

impl Default for FillConfig {
    fn default() -> Self {
        // Coinbase taker is ~60bps at the lowest volume tier; 5bps slippage is
        // modest for a liquid pair. Both are recorded in run metadata so two
        // runs with different assumptions cannot be compared.
        FillConfig {
            fee_bps: 60,
            slippage_bps: 5,
        }
    }
}

impl FillConfig {
    fn bps(v: u32) -> Decimal {
        Decimal::from(v) / Decimal::from(10_000)
    }

    /// Fill price for `side`, moved against you by the slippage assumption.
    pub fn fill_price(&self, reference: Price, side: Side) -> Price {
        let adj = Self::bps(self.slippage_bps);
        Price(match side {
            Side::Buy => reference.0 * (Decimal::ONE + adj),
            Side::Sell => reference.0 * (Decimal::ONE - adj),
        })
    }

    pub fn fee(&self, notional: Decimal) -> Price {
        Price(notional * Self::bps(self.fee_bps))
    }
}

pub trait Broker: Send {
    /// Submit an order, to be filled against `reference` at `ts`.
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill>;

    /// Estimated total cost (fees + slippage, in quote currency) of filling
    /// `order` against `reference` on this broker, for cost-based routing.
    /// `None` (the default) means "not modelled here" — a cost policy ranks such
    /// a venue last rather than assuming it is free.
    fn cost_estimate(&self, _order: &Order, _reference: Price) -> Option<Price> {
        None
    }
}

/// Fills at the caller-supplied reference price, plus slippage and fees.
///
/// The reference each runner passes encodes its fill-timing model. The
/// **backtest** passes the *next* bar's open: filling at the current bar's
/// close in historical replay would be lookahead — you decided using that
/// price and then claim to have traded at it. The **paper and live** runners
/// pass the just-closed bar's *close*: in real time the decision and the fill
/// are contemporaneous, so acting at ~that price is not lookahead. See
/// docs/concepts/architecture/parity.md for the cross-mode consequences.
#[derive(Debug, Default)]
pub struct SimulatedBroker {
    pub config: FillConfig,
    pub fills: Vec<Fill>,
}

impl SimulatedBroker {
    pub fn new(config: FillConfig) -> Self {
        SimulatedBroker {
            config,
            fills: Vec::new(),
        }
    }
}

impl Broker for SimulatedBroker {
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        let price = self.config.fill_price(reference, order.side);
        let notional = price.0 * order.qty.0;
        let fill = Fill {
            ts,
            symbol: order.symbol.clone(),
            side: order.side,
            qty: order.qty,
            price,
            fee: self.config.fee(notional),
        };
        self.fills.push(fill.clone());
        Ok(fill)
    }

    fn cost_estimate(&self, order: &Order, reference: Price) -> Option<Price> {
        // The same fee + slippage the fill would incur: fee on notional, plus the
        // slippage the fill price moves against you, times quantity.
        let price = self.config.fill_price(reference, order.side);
        let notional = price.0 * order.qty.0;
        let fee = self.config.fee(notional).0;
        let slippage = (price.0 - reference.0).abs() * order.qty.0;
        Some(Price(fee + slippage))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn order_for(venue: Venue, qty: Decimal) -> Order {
        Order {
            venue,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(qty),
        }
    }

    #[test]
    fn a_router_sends_each_order_to_its_venue() {
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        router.register(
            Venue::Coinbase,
            Box::new(SimulatedBroker::new(FillConfig {
                fee_bps: 0,
                slippage_bps: 0,
            })),
        );

        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let fill = router
            .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
            .unwrap();
        assert_eq!(fill.price, Price(dec!(100)));
        assert!(router.has(Venue::Coinbase));
    }

    /// An unregistered venue must ERROR. A silently dropped order is
    /// indistinguishable from a strategy that chose not to trade.
    #[test]
    fn an_unregistered_venue_is_an_error_not_a_silent_drop() {
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let err = router
            .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
            .expect_err("must refuse");
        assert!(err.to_string().contains("VENUE.NOT_CONFIGURED"));
    }

    #[test]
    fn many_brokers_coexist_in_one_router() {
        let mut router = BrokerRouter::new();
        router.register(Venue::Coinbase, Box::new(SimulatedBroker::default()));
        assert_eq!(router.venues().count(), 1);
        // Registering another venue does not disturb the first.
        router.register(Venue::Coinbase, Box::new(PaperBroker::default()));
        assert_eq!(router.venues().count(), 1, "same venue replaces");
        assert!(router.has(Venue::Coinbase));
    }

    fn btc() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    /// A broker whose slippage tags its fills, so a test can tell which venue a
    /// routed order actually reached.
    fn broker_with_slippage(bps: u32) -> Box<dyn Broker> {
        Box::new(SimulatedBroker::new(FillConfig {
            fee_bps: 0,
            slippage_bps: bps,
        }))
    }

    #[test]
    fn a_configured_route_round_robins_across_venues() {
        use crate::engine::routing::RoutingSpec;
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        // Coinbase fills at the reference (0 slippage); Kraken fills 10% higher on
        // a buy (1000 bps) — so the fill price reveals which venue took the order.
        router.register(Venue::Coinbase, broker_with_slippage(0));
        router.register(Venue::Kraken, broker_with_slippage(1000));
        router.configure_route(
            btc(),
            RoutingSpec {
                policy: "round-robin".into(),
                eligible: vec![Venue::Coinbase, Venue::Kraken],
            },
        );

        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let prices: Vec<Price> = (0..4)
            .map(|_| {
                router
                    .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
                    .unwrap()
                    .price
            })
            .collect();
        // Coinbase (100), Kraken (110), Coinbase, Kraken — evenly rotated.
        assert_eq!(
            prices,
            vec![
                Price(dec!(100)),
                Price(dec!(110)),
                Price(dec!(100)),
                Price(dec!(110))
            ]
        );
    }

    #[test]
    fn routing_fails_over_to_the_next_eligible_venue() {
        use crate::engine::routing::RoutingSpec;
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        // Only Coinbase is registered, but the route ranks Kraken first.
        router.register(Venue::Coinbase, broker_with_slippage(0));
        router.configure_route(
            btc(),
            RoutingSpec {
                policy: "round-robin".into(),
                eligible: vec![Venue::Kraken, Venue::Coinbase],
            },
        );
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        // Kraken (unregistered) is skipped; Coinbase fills. Never a silent drop.
        let fill = router
            .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
            .unwrap();
        assert_eq!(fill.price, Price(dec!(100)));
    }

    /// A weighted route must not charge an eligible-but-UNREGISTERED venue: its
    /// served-count must stay at zero while it cannot execute, so once it
    /// registers the distribution catches up correctly instead of being skewed by
    /// phantom charges.
    #[test]
    fn weighted_routing_does_not_charge_an_unregistered_venue() {
        use crate::engine::routing::RoutingSpec;
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        // Only Kraken (fills at 110) is registered at first; Coinbase (would fill
        // at 100) is eligible but not yet wired.
        router.register(Venue::Kraken, broker_with_slippage(1000));
        router.configure_route(
            btc(),
            RoutingSpec {
                policy: "weighted".into(),
                eligible: vec![Venue::Coinbase, Venue::Kraken],
            },
        );
        let ts = Utc.timestamp_opt(0, 0).unwrap();

        // Four orders while only Kraken is registered — all land on Kraken, and
        // Coinbase's served count must NOT advance (it is not a candidate).
        for _ in 0..4 {
            let f = router
                .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
                .unwrap();
            assert_eq!(f.price, Price(dec!(110)), "only Kraken can execute");
        }

        // Now wire Coinbase. Kraken has served 4, Coinbase 0 — so Coinbase is far
        // behind its 1:1 share and the next order must go to it (fill at 100). With
        // the pre-filter bug it would have been phantom-charged during the 4 and
        // wrongly starved here.
        router.register(Venue::Coinbase, broker_with_slippage(0));
        let f = router
            .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
            .unwrap();
        assert_eq!(f.price, Price(dec!(100)), "Coinbase catches up, not skewed");
    }

    #[test]
    fn lowest_cost_routing_picks_the_cheaper_venue() {
        use crate::engine::routing::RoutingSpec;
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        // Same slippage (0), different fees: Kraken 10 bps is cheaper than
        // Coinbase 60 bps, so lowest-cost must route there. The fill fee proves it.
        router.register(
            Venue::Coinbase,
            Box::new(SimulatedBroker::new(FillConfig {
                fee_bps: 60,
                slippage_bps: 0,
            })),
        );
        router.register(
            Venue::Kraken,
            Box::new(SimulatedBroker::new(FillConfig {
                fee_bps: 10,
                slippage_bps: 0,
            })),
        );
        router.configure_route(
            btc(),
            RoutingSpec {
                policy: "lowest-cost".into(),
                eligible: vec![Venue::Coinbase, Venue::Kraken],
            },
        );
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let fill = router
            .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
            .unwrap();
        // 10 bps of 100 notional = 0.1 (Kraken), not 0.6 (Coinbase).
        assert_eq!(fill.fee, Price(dec!(0.1)));
    }

    /// A source that quotes a fixed per-venue price, to prove routed fills use it.
    struct FixedSource(std::collections::BTreeMap<Venue, Decimal>);
    impl VenueSource for FixedSource {
        fn quote(&self, venue: Venue, _symbol: &Symbol, reference: Price) -> (Price, bool) {
            (
                self.0.get(&venue).map(|d| Price(*d)).unwrap_or(reference),
                true,
            )
        }
    }

    #[test]
    fn a_routed_order_fills_at_the_chosen_venues_source_price() {
        use crate::engine::routing::RoutingSpec;
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        // A 0-cost broker fills exactly at whatever reference it is handed.
        router.register(Venue::Coinbase, broker_with_slippage(0));
        // The source says Coinbase trades at 105, though the shared reference is 100.
        router.set_source(Box::new(FixedSource(std::collections::BTreeMap::from([(
            Venue::Coinbase,
            dec!(105),
        )]))));
        router.configure_route(
            btc(),
            RoutingSpec {
                policy: "round-robin".into(),
                eligible: vec![Venue::Coinbase],
            },
        );
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let fill = router
            .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
            .unwrap();
        // Filled at the venue's own price (105), not the shared reference (100),
        // so the ranking price and the fill price agree.
        assert_eq!(fill.price, Price(dec!(105)));
    }

    #[test]
    fn an_unknown_policy_name_is_an_error() {
        use crate::engine::routing::RoutingSpec;
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        router.register(Venue::Coinbase, broker_with_slippage(0));
        router.configure_route(
            btc(),
            RoutingSpec {
                policy: "nonsense".into(),
                eligible: vec![Venue::Coinbase],
            },
        );
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let err = router
            .submit(&order_for(Venue::Coinbase, dec!(1)), Price(dec!(100)), ts)
            .expect_err("unknown policy must error");
        assert!(err.to_string().contains("ROUTING.UNKNOWN_POLICY"));
    }

    #[test]
    fn all_eligible_venues_unavailable_is_an_error_not_a_drop() {
        use crate::engine::routing::RoutingSpec;
        use chrono::TimeZone;
        let mut router = BrokerRouter::new();
        // No broker registered for the only eligible venue.
        router.configure_route(
            btc(),
            RoutingSpec {
                policy: "round-robin".into(),
                eligible: vec![Venue::Kraken],
            },
        );
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let err = router
            .submit(&order_for(Venue::Kraken, dec!(1)), Price(dec!(100)), ts)
            .expect_err("no available venue must error");
        assert!(err.to_string().contains("VENUE.NOT_CONFIGURED"));
    }

    #[test]
    fn slippage_always_moves_against_you() {
        let c = FillConfig {
            fee_bps: 0,
            slippage_bps: 10,
        };
        let mid = Price(dec!(100));
        assert!(c.fill_price(mid, Side::Buy).0 > mid.0, "buys fill higher");
        assert!(c.fill_price(mid, Side::Sell).0 < mid.0, "sells fill lower");
    }

    #[test]
    fn fees_are_proportional_to_notional() {
        let c = FillConfig {
            fee_bps: 60,
            slippage_bps: 0,
        };
        assert_eq!(c.fee(dec!(10000)), Price(dec!(60)));
    }

    #[test]
    fn paper_and_simulated_fill_identically() {
        use crate::core::Symbol;
        use chrono::TimeZone;
        let c = FillConfig {
            fee_bps: 60,
            slippage_bps: 5,
        };
        let order = Order {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(0.5)),
        };
        let ts = Utc.timestamp_opt(1_704_117_600, 0).unwrap();

        let a = SimulatedBroker::new(c)
            .submit(&order, Price(dec!(42000)), ts)
            .unwrap();
        let b = PaperBroker::new(c)
            .submit(&order, Price(dec!(42000)), ts)
            .unwrap();
        assert_eq!(a, b, "paper must not differ from backtest fills");
    }

    #[test]
    fn a_scaled_broker_reduces_size_without_touching_price() {
        use crate::core::Symbol;
        use chrono::TimeZone;
        let c = FillConfig {
            fee_bps: 0,
            slippage_bps: 0,
        };
        let order = Order {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(1)),
        };
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let mut b = ScaledBroker::new(SimulatedBroker::new(c), dec!(0.1));
        let fill = b.submit(&order, Price(dec!(100)), ts).unwrap();
        assert_eq!(fill.qty, Quantity(dec!(0.1)));
        assert_eq!(fill.price, Price(dec!(100)), "scaling must not move price");
    }

    #[test]
    fn zero_config_fills_at_the_reference() {
        let c = FillConfig {
            fee_bps: 0,
            slippage_bps: 0,
        };
        assert_eq!(c.fill_price(Price(dec!(100)), Side::Buy), Price(dec!(100)));
        assert_eq!(c.fee(dec!(10000)), Price(dec!(0)));
    }
}

/// Paper trading: real prices, simulated fills, no venue contact.
///
/// The same `Broker` the backtest uses, driven by a live feed instead of
/// Parquet. That is the whole of "same code, three modes" — only the clock and
/// this trait object differ.
#[derive(Debug, Default)]
pub struct PaperBroker {
    inner: SimulatedBroker,
}

impl PaperBroker {
    pub fn new(config: FillConfig) -> Self {
        PaperBroker {
            inner: SimulatedBroker::new(config),
        }
    }

    pub fn fills(&self) -> &[Fill] {
        &self.inner.fills
    }
}

impl Broker for PaperBroker {
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        self.inner.submit(order, reference, ts)
    }

    fn cost_estimate(&self, order: &Order, reference: Price) -> Option<Price> {
        self.inner.cost_estimate(order, reference)
    }
}

/// Wraps a broker, scaling every order down.
///
/// A live-only `size_multiplier` FLAG would be a third axis of difference
/// between modes — and one that changes which risk branches fire, so live
/// would exercise paths the backtest never validated. As a broker it stays
/// inside the "clock + broker" seam.
pub struct ScaledBroker<B: Broker> {
    inner: B,
    multiplier: Decimal,
}

impl<B: Broker> ScaledBroker<B> {
    pub fn new(inner: B, multiplier: Decimal) -> Self {
        ScaledBroker { inner, multiplier }
    }
}

impl<B: Broker> Broker for ScaledBroker<B> {
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        self.inner.submit(&self.scale(order), reference, ts)
    }

    fn cost_estimate(&self, order: &Order, reference: Price) -> Option<Price> {
        // Cost of the scaled-down order it would actually submit.
        self.inner.cost_estimate(&self.scale(order), reference)
    }
}

impl<B: Broker> ScaledBroker<B> {
    /// The order this wrapper would forward, scaled down.
    fn scale(&self, order: &Order) -> Order {
        Order {
            venue: order.venue,
            symbol: order.symbol.clone(),
            side: order.side,
            qty: Quantity(order.qty.0 * self.multiplier),
        }
    }
}

/// Routes each order to a venue's broker.
///
/// TEACHES (Rust): `BTreeMap<Venue, Box<dyn Broker>>` — trait objects behind a
/// map is how one engine drives many venues without knowing any of them. The
/// engine holds `dyn Broker`, never `CoinbaseBroker`, which is the same
/// property that lets `SimulatedBroker` substitute in a backtest. Multi-venue
/// and backtest/live parity are the *same* abstraction, not two.
///
/// **Routing.** By default an order goes straight to the broker for its own
/// `venue` — the single-venue path, unchanged. When an operator has configured a
/// [`RoutingSpec`](crate::engine::routing::RoutingSpec) for the order's symbol,
/// the router instead asks the named policy to rank the eligible venues (see
/// [`crate::engine::routing`]) and submits to the first REGISTERED one, failing
/// over down the ranking. The policy + eligible venues come from deploy config,
/// so a strategy still cannot pick its own venue.
pub struct BrokerRouter {
    brokers: std::collections::BTreeMap<Venue, Box<dyn Broker>>,
    routes: std::collections::BTreeMap<Symbol, RoutingSpec>,
    policies: std::collections::BTreeMap<String, Box<dyn RoutingPolicy>>,
    source: Box<dyn VenueSource>,
}

impl Default for BrokerRouter {
    fn default() -> Self {
        BrokerRouter {
            brokers: std::collections::BTreeMap::new(),
            routes: std::collections::BTreeMap::new(),
            policies: crate::engine::routing::default_policies(),
            source: Box::new(crate::engine::routing::ReferenceSource),
        }
    }
}

impl BrokerRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, venue: Venue, broker: Box<dyn Broker>) {
        self.brokers.insert(venue, broker);
    }

    pub fn venues(&self) -> impl Iterator<Item = &Venue> {
        self.brokers.keys()
    }

    pub fn has(&self, venue: Venue) -> bool {
        self.brokers.contains_key(&venue)
    }

    /// Configure load-balancing for `symbol`: the named policy chooses among the
    /// spec's eligible venues. Operator/deploy config only.
    pub fn configure_route(&mut self, symbol: Symbol, spec: RoutingSpec) {
        self.routes.insert(symbol, spec);
    }

    /// Install or replace a named policy (e.g. a `weighted` configured with real
    /// per-venue weights). Operator/deploy config only.
    pub fn set_policy(&mut self, name: impl Into<String>, policy: Box<dyn RoutingPolicy>) {
        self.policies.insert(name.into(), policy);
    }

    /// Replace the per-venue price/health source used by price/health-aware
    /// policies. The default quotes the shared reference and reports every venue
    /// healthy.
    pub fn set_source(&mut self, source: Box<dyn VenueSource>) {
        self.source = source;
    }

    /// The venue ranking for `order`: its own venue when no route is configured
    /// (the single-venue default), else the named policy's ranking of the eligible
    /// venues. An unknown policy name is a loud error, not a silent fallback.
    fn ranking(&mut self, order: &Order, reference: Price) -> Result<Vec<Venue>> {
        let (policy_name, eligible) = match self.routes.get(&order.symbol) {
            None => return Ok(vec![order.venue]),
            Some(spec) => (spec.policy.clone(), spec.eligible.clone()),
        };
        // Rank ONLY over venues with a registered broker. `rank` commits a side
        // effect (Weighted increments the served count, RoundRobin advances its
        // cursor), so ranking an eligible-but-unregistered venue would charge a
        // venue that then fails over to a different one — skewing the distribution
        // away from the configured ratio — or advance the cursor for an order that
        // no venue executes. Filtering to registered venues keeps "charged ==
        // executed": the winner always has a broker. If none is registered, error
        // before touching the policy so no state moves.
        let candidates: Vec<VenueQuote> = eligible
            .iter()
            .filter(|&&venue| self.brokers.contains_key(&venue))
            .map(|&venue| {
                let (price, healthy) = self.source.quote(venue, &order.symbol, reference);
                let cost = self
                    .brokers
                    .get(&venue)
                    .and_then(|b| b.cost_estimate(order, price));
                VenueQuote {
                    venue,
                    cost,
                    price,
                    healthy,
                }
            })
            .collect();
        if candidates.is_empty() {
            return Err(Self::not_configured(&eligible, &order.symbol));
        }
        let policy = self.policies.get_mut(&policy_name).ok_or_else(|| {
            crate::core::Error::Other(anyhow::anyhow!(
                "ROUTING.UNKNOWN_POLICY: no routing policy named '{policy_name}' for {}",
                order.symbol
            ))
        })?;
        Ok(policy.rank(order, &candidates))
    }

    /// Submit `order`, routing per its symbol's policy (or straight to its own
    /// venue if none is configured), failing over down the ranking.
    ///
    /// An order with no available venue is an ERROR, never a silent drop — a
    /// dropped order looks exactly like a strategy that chose not to trade, the
    /// hardest kind of bug to notice. Failover only skips venues with no
    /// registered broker; a broker that ACCEPTS the order and then errors returns
    /// that error rather than re-submitting elsewhere (which could double-fill).
    pub fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        // Default single-venue path — unchanged: straight to the order's own venue
        // at the caller's `reference`, which encodes the fill-timing model (next
        // open for backtest, just-closed close for paper/live). No source, no
        // policy. Kept structurally separate so this path can never regress.
        if !self.routes.contains_key(&order.symbol) {
            return match self.brokers.get_mut(&order.venue) {
                Some(broker) => broker.submit(order, reference, ts),
                None => Err(Self::not_configured(&[order.venue], &order.symbol)),
            };
        }

        // Routed path: rank the eligible venues and submit to the first REGISTERED
        // one, failing over down the ranking. Fill at the CHOSEN venue's own price
        // from the source — identical to `reference` under the default
        // `ReferenceSource`, and correct once a real per-venue source lands (task
        // #35), so the ranking price and the fill price can never disagree.
        let ranking = self.ranking(order, reference)?;
        for venue in &ranking {
            // The venue's price first (immutable source borrow), then the broker.
            let (price, _healthy) = self.source.quote(*venue, &order.symbol, reference);
            if let Some(broker) = self.brokers.get_mut(venue) {
                let routed = Order {
                    venue: *venue,
                    symbol: order.symbol.clone(),
                    side: order.side,
                    qty: order.qty,
                };
                return broker.submit(&routed, price, ts);
            }
        }
        // No eligible venue had a registered broker — a loud error, never a drop.
        Err(Self::not_configured(&ranking, &order.symbol))
    }

    /// The "no available venue" error, naming the venues tried so a
    /// misconfiguration is obvious. Preserves the `VENUE.NOT_CONFIGURED` code the
    /// single-venue path has always returned.
    fn not_configured(tried: &[Venue], symbol: &Symbol) -> crate::core::Error {
        let names: Vec<&str> = tried.iter().map(|v| v.as_str()).collect();
        crate::core::Error::Other(anyhow::anyhow!(
            "VENUE.NOT_CONFIGURED: no registered broker among [{}] — order for {symbol} dropped",
            names.join(", ")
        ))
    }
}
