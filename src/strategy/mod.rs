//! Strategies: events in, *target positions* out.

pub mod sma_cross;
pub use sma_cross::SmaCross;

use crate::core::Bar;

/// TEACHES (Rust): the return type is the design. A strategy hands back a
/// target — a fraction of equity in `[-1, 1]` — and has no way to express an
/// order, a size, or a venue. Sizing and risk live downstream and cannot be
/// bypassed, because there is no channel through which to bypass them.
pub trait Strategy: Send {
    fn name(&self) -> &str;

    /// Called once per closed bar. `None` means "no change".
    fn on_bar(&mut self, bar: &Bar) -> Option<f64>;
}
