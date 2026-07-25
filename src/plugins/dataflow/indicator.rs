//! Indicator nodes — derived series computed from an input stream.
//!
//! Domain plugins, not kernel: the kernel has no opinion about moving averages.
//! They are ordinary [`Node`]s registered into a kernel
//! [`Registry`](crate::dataflow::registry::Registry) by
//! [`super::register`].

use crate::dataflow::event::{Event, Value};
use crate::dataflow::node::{Node, Ports};
use std::collections::VecDeque;

// -- Sma ----------------------------------------------------------------------

/// A simple moving average over an integer field — exact scaled-integer math.
///
/// Consumes `input` Events, reads `field` (a scaled integer), and once `window`
/// values have arrived emits an `output` Event whose `sma` field is their mean
/// (integer division — sub-unit remainder truncates, which is fine for an
/// indicator; money itself never passes through an average).
pub struct Sma {
    input: String,
    output: String,
    field: String,
    window: usize,
    buf: VecDeque<i64>,
}

impl Sma {
    pub fn new(input: &str, output: &str, field: &str, window: usize) -> Self {
        Sma {
            input: input.into(),
            output: output.into(),
            field: field.into(),
            window: window.max(1),
            buf: VecDeque::new(),
        }
    }
}

impl Node for Sma {
    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &[&self.output])
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        let Some(v) = ev.get_int(&self.field) else {
            return; // a malformed event contributes nothing
        };
        self.buf.push_back(v);
        if self.buf.len() > self.window {
            self.buf.pop_front();
        }
        if self.buf.len() == self.window {
            let sum: i64 = self.buf.iter().sum();
            out.push(
                Event::new(self.output.clone(), ev.ts)
                    .field("sma", Value::Int(sum / self.window as i64)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(px: i64, ts: i64) -> Event {
        Event::new("tick", ts).field("px", Value::Int(px))
    }

    #[test]
    fn sma_emits_the_exact_integer_mean_once_warm() {
        let mut sma = Sma::new("tick", "sma", "px", 2);
        let mut out = Vec::new();
        sma.handle(&tick(100, 1), &mut out);
        assert!(out.is_empty(), "window of 2 not yet full");
        sma.handle(&tick(200, 2), &mut out);
        sma.handle(&tick(300, 3), &mut out);
        let means: Vec<i64> = out.iter().filter_map(|e| e.get_int("sma")).collect();
        assert_eq!(means, vec![150, 250], "sliding exact means");
    }
}
