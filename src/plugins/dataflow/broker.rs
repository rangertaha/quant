//! The paper broker — the far end of the money path, with no money in it.
//!
//! A domain plugin: the kernel must not know what an order or a fill is. The
//! real venue broker is [`super::venue::GatedVenueBroker`], which signs through
//! the production path but never sends.

use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::{Node, Ports};

// -- PaperBroker --------------------------------------------------------------

/// The paper broker node: consumes `approved_order`, emits `fill` at the order
/// price — **zero money, deterministic**. This is the egress stage's dry-run
/// stand-in; a real venue broker will be a *service* with the same Ports, still
/// gated. A broker node should have NO outgoing edges — its fills reach
/// consumers via the runtime's re-entry (external delivery by Ports), which is
/// how the loop closes without a graph cycle.
pub struct PaperBroker;

impl Node for PaperBroker {
    fn ports(&self) -> Ports {
        Ports::new(&["approved_order"], &["fill"])
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        let (Some(qty), Some(px)) = (ev.get_int("qty"), ev.get_int("px")) else {
            return;
        };
        let mut fill = Event::new("fill", ev.ts)
            .field("qty", Value::Int(qty))
            .field("px", Value::Int(px));
        fill.tags = ev.tags.clone();
        out.push(fill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_paper_broker_fills_at_the_order_price() {
        let mut b = PaperBroker;
        let mut out = Vec::new();
        let order = Event::new("approved_order", 7)
            .field("qty", Value::Int(1_000_000))
            .field("px", Value::Int(300_000));
        b.handle(&order, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].measurement, "fill");
        assert_eq!(out[0].get_int("qty"), Some(1_000_000));
        assert_eq!(out[0].get_int("px"), Some(300_000), "filled at order px");
    }
}
