//! Parquet catalogue and query layer.
pub mod aggregate;
pub mod catalog;
pub mod indicators;
pub mod query;
pub mod reconcile;
pub mod signals;
pub mod store;
pub mod udwf;
pub use catalog::Catalog;
pub use store::Storage;
pub use query::Query;
pub use reconcile::{reconcile, BarField, BarMismatch, MismatchKind};
pub use signals::SignalStore;
