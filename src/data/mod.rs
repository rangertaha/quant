//! Parquet catalogue and query layer.
pub mod catalog;
pub mod indicators;
pub mod query;
pub use catalog::Catalog;
pub use query::Query;
