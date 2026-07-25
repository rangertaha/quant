//! The gated venue broker — the dataflow engine's edge of the money boundary.
//!
//! A [`GatedVenueBroker`] is an input-consuming *service*: it receives
//! `approved_order` Events and runs each through the REAL, vector-verified
//! Polymarket signing machinery ([`PolymarketBroker::sign_order`] — EIP-712,
//! wallet key read BY NAME, no network in signing) — and then **does not send**.
//! It emits an `order_status` Event instead: `signed_not_sent` on success, or
//! `error` with the reason. This is the same posture the existing broker holds
//! (`LIVE.SANDBOX_VALIDATION_REQUIRED`): the assistant builds the machinery;
//! **sending real orders is wired only after operator sandbox validation, and
//! arming is the operator's explicit act** — never this code's.
//!
//! No fills are emitted — nothing fills when nothing is sent. On a live-armed
//! future, real fills would enter here and close the loop the way the
//! [`PaperBroker`](crate::dataflow::builtin::PaperBroker) node demonstrates.

use rust_decimal::Decimal;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::core::event::Side;
use crate::core::{Price, Quantity, Symbol};
use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::Ports;
use crate::dataflow::service::{Service, ServiceIo};
use crate::engine::broker::Order;
use crate::plugins::dataflow::strategy::FRAC_ONE;
use crate::plugins::egress::broker::PolymarketBroker;

/// An input-consuming service that SIGNS approved orders and refuses to send.
pub struct GatedVenueBroker {
    broker: PolymarketBroker,
}

impl GatedVenueBroker {
    pub fn new(broker: PolymarketBroker) -> Self {
        GatedVenueBroker { broker }
    }

    /// Map an `approved_order` Event into the engine's [`Order`]: the `symbol`
    /// tag names the instrument, the qty's sign picks the side, and the scaled
    /// integers become exact Decimals (÷ 1e6 — no floats near money).
    fn to_order(ev: &Event) -> Result<(Order, Price), String> {
        let symbol = ev
            .tags
            .get("symbol")
            .ok_or("missing 'symbol' tag")
            .and_then(|s| Symbol::new(s.clone()).map_err(|_| "invalid symbol"))?;
        let qty = ev.get_int("qty").ok_or("missing 'qty'")?;
        let px = ev.get_int("px").ok_or("missing 'px'")?;
        if qty == 0 || px <= 0 {
            return Err("degenerate qty/px".into());
        }
        let venue = crate::core::Venue::PolymarketUs;
        let order = Order {
            venue,
            symbol,
            side: if qty > 0 { Side::Buy } else { Side::Sell },
            qty: Quantity(Decimal::from(qty.unsigned_abs()) / Decimal::from(FRAC_ONE)),
        };
        let price = Price(Decimal::from(px) / Decimal::from(FRAC_ONE));
        Ok((order, price))
    }

    /// Handle one approved order: sign (never send), report the status.
    fn process(&self, ev: &Event) -> Event {
        let mut status = Event::new("order_status", ev.ts);
        status.tags = ev.tags.clone();
        match Self::to_order(ev) {
            Err(reason) => status
                .field("status", Value::Str("error".into()))
                .field("reason", Value::Str(reason)),
            Ok((order, price)) => {
                let ts = chrono::DateTime::from_timestamp_nanos(ev.ts).to_utc();
                match self.broker.sign_order(&order, price, ts) {
                    Ok(_signed) => {
                        // Signed and DELIBERATELY not sent — the signature is
                        // discarded here; sending awaits operator validation.
                        status.field("status", Value::Str("signed_not_sent".into()))
                    }
                    Err(e) => status
                        .field("status", Value::Str("error".into()))
                        .field("reason", Value::Str(e.to_string())),
                }
            }
        }
    }
}

impl Service for GatedVenueBroker {
    fn ports(&self) -> Ports {
        Ports::new(&["approved_order"], &["order_status"])
    }

    fn spawn(
        self: Box<Self>,
        io: ServiceIo,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let ServiceIo { emit, mut input } = io;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    // Biased: drain pending orders before honouring shutdown —
                    // an order in flight always gets its status.
                    biased;
                    maybe = input.recv() => {
                        let Some(ev) = maybe else { break };
                        if emit.send(self.process(&ev)).await.is_err() {
                            break;
                        }
                    }
                    _ = shutdown.changed() => {
                        // Drain whatever is already queued, then exit.
                        while let Ok(ev) = input.try_recv() {
                            if emit.send(self.process(&ev)).await.is_err() {
                                return;
                            }
                        }
                        break;
                    }
                }
            }
        })
    }
}

/// A fully-fabricated signing broker for tests — fake credentials, the
/// well-known privkey-1 test wallet, a dummy contract. Never real values;
/// exists so the E2E tests can exercise the real signing path.
#[cfg(test)]
pub(crate) fn test_signing_broker() -> PolymarketBroker {
    use crate::core::Venue;
    use crate::plugins::egress::broker::polymarket::{Credentials, OrderDomain};
    use crate::server::secrets::Secret;
    use base64::Engine as _;
    let secret_b64url = base64::engine::general_purpose::URL_SAFE.encode(b"test-secret");
    PolymarketBroker::new(Venue::PolymarketUs)
        .with_credentials(Credentials {
            key: Secret::new("test-key-id"),
            secret: Secret::new(secret_b64url),
            passphrase: Secret::new("test-pass"),
            address: Secret::new("0xabc0000000000000000000000000000000000000"),
        })
        .with_wallet_key("0x0000000000000000000000000000000000000000000000000000000000000001")
        .with_domain(OrderDomain {
            chain_id: 137,
            verifying_contract: Some([0x11; 20]),
            signature_type: 0,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Venue;

    fn signing_broker() -> PolymarketBroker {
        test_signing_broker()
    }

    fn order_event(qty: i64, px: i64) -> Event {
        Event::new("approved_order", 5)
            .tag("symbol", "PM-71321045")
            .field("qty", Value::Int(qty))
            .field("px", Value::Int(px))
    }

    /// The boundary property: a fully-credentialed order is SIGNED (the real
    /// EIP-712 path) and the status says so — and nothing was sent, because
    /// there is no sending code to reach from here.
    #[test]
    fn an_approved_order_is_signed_and_never_sent() {
        let b = GatedVenueBroker::new(signing_broker());
        let status = b.process(&order_event(2_000_000, 520_000));
        assert_eq!(status.measurement, "order_status");
        assert_eq!(
            status.fields["status"],
            Value::Str("signed_not_sent".into()),
            "signed via the real EIP-712 path, deliberately not sent"
        );
        assert_eq!(status.tags["symbol"], "PM-71321045", "tags ride along");
    }

    /// Without a wallet key the signing path refuses — reported as a status,
    /// never a crash.
    #[test]
    fn a_missing_wallet_key_is_an_error_status() {
        let b = GatedVenueBroker::new(PolymarketBroker::new(Venue::PolymarketUs));
        let status = b.process(&order_event(1_000_000, 500_000));
        assert_eq!(status.fields["status"], Value::Str("error".into()));
        let Value::Str(reason) = &status.fields["reason"] else {
            panic!("reason present");
        };
        assert!(reason.contains("NO_"), "a named refusal: {reason}");
    }

    #[test]
    fn a_malformed_order_is_an_error_status() {
        let b = GatedVenueBroker::new(signing_broker());
        // No symbol tag.
        let mut ev = order_event(1_000_000, 500_000);
        ev.tags.clear();
        let status = b.process(&ev);
        assert_eq!(status.fields["status"], Value::Str("error".into()));
        // Degenerate qty.
        let status = b.process(&order_event(0, 500_000));
        assert_eq!(status.fields["status"], Value::Str("error".into()));
    }

    #[test]
    fn sides_and_scaling_map_exactly() {
        // -3.5 qty at 0.25: Sell of 3.5 units.
        let (order, price) = GatedVenueBroker::to_order(&order_event(-3_500_000, 250_000)).unwrap();
        assert_eq!(order.side, Side::Sell);
        assert_eq!(order.qty.0, rust_decimal_macros::dec!(3.5));
        assert_eq!(price.0, rust_decimal_macros::dec!(0.25));
    }
}
