//! Plugin implementations, grouped by [`PluginKind`](crate::server::plugins::PluginKind).
//!
//! Each outward-facing plugin kind lives in its own submodule here, co-located
//! with the port trait it implements (matching the signal_source/notifier
//! pattern). See docs/architecture/layout.md#the-dependency-rule.
//!
//! Two plugin kinds intentionally live in their owning layers instead of here,
//! because they are layer-internal rather than outward-facing adapters:
//!
//! - **RiskCheck** — in [`crate::engine::risk`] (part of the engine).
//! - **Job** — in [`crate::server::jobs`] (part of the server).
//!
//! The **Indicator** kind also stays in [`crate::data`] (`data::indicators` +
//! `data::udwf`): the indicator implementations are woven into the data query
//! layer (DataFusion window functions in `data::udwf`, registered by
//! `data::query`), so moving them here would invert the data-layer dependency.
//!
//! Note that the `Broker` port trait stays in [`crate::engine::broker`] (the
//! engine holds `dyn Broker`, never a concrete broker); only the concrete
//! broker impls live under [`broker`].

//! Plugins are grouped by **data direction**:
//!
//! - [`ingress`] — data comes **in** (`data_source`, `signal_source`).
//! - [`egress`] — data goes **out** (`notifier`, `broker`).
//! - [`process`] — transforms in the **middle** (`strategy`).

pub mod dataflow;
pub mod egress;
pub mod ingress;
pub mod process;
pub mod sdk;
