//! Strategy nodes — turn a derived series into a desired exposure.
//!
//! A strategy emits `target`, one of the RESERVED Types (see
//! [`super::RESERVED_OUTPUT_TYPES`]): a config-defined script may never mint
//! one, only a compiled node like this.

use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::{Node, Ports};

// -- ThresholdStrategy --------------------------------------------------------

/// One unit of target fraction: `1_000_000` = fully allocated (1.0).
pub const FRAC_ONE: i64 = 1_000_000;

/// The stage-C strategy node: a threshold band on a scaled-integer price.
///
/// Below `buy_below` → emit a `target` of `FRAC_ONE` (fully long); above
/// `sell_above` → a `target` of `0` (flat); inside the band → emit nothing (no
/// decision, no churn). The target Event carries the deciding `px` so the risk
/// node can size without re-joining the tick stream, and passes the input's
/// tags through (symbol, venue). A strategy emits **`target` and nothing else**
/// — it cannot mint an `approved_order`, by Ports and by the registry's
/// reserved-Type rule.
pub struct ThresholdStrategy {
    input: String,
    field: String,
    buy_below: i64,
    sell_above: i64,
}

impl ThresholdStrategy {
    pub fn new(input: &str, field: &str, buy_below: i64, sell_above: i64) -> Self {
        ThresholdStrategy {
            input: input.into(),
            field: field.into(),
            buy_below,
            sell_above,
        }
    }
}

impl Node for ThresholdStrategy {
    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &["target"])
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        let Some(px) = ev.get_int(&self.field) else {
            return;
        };
        let frac = if px < self.buy_below {
            FRAC_ONE
        } else if px > self.sell_above {
            0
        } else {
            return; // inside the band — no decision
        };
        let mut target = Event::new("target", ev.ts)
            .field("frac", Value::Int(frac))
            .field("px", Value::Int(px));
        target.tags = ev.tags.clone();
        out.push(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(px: i64, ts: i64) -> Event {
        Event::new("tick", ts).field("px", Value::Int(px))
    }

    #[test]
    fn the_threshold_strategy_decides_only_outside_the_band() {
        let mut s = ThresholdStrategy::new("tick", "px", 400_000, 600_000);
        let mut out = Vec::new();
        s.handle(&tick(300_000, 1), &mut out); // cheap → fully long
        s.handle(&tick(500_000, 2), &mut out); // in band → silence
        s.handle(&tick(700_000, 3), &mut out); // expensive → flat
        let fracs: Vec<i64> = out.iter().filter_map(|e| e.get_int("frac")).collect();
        assert_eq!(fracs, vec![FRAC_ONE, 0], "long, (no decision), flat");
        // The deciding price rides along for the risk node.
        assert_eq!(out[0].get_int("px"), Some(300_000));
        assert_eq!(out[0].measurement, "target");
    }
}
