//! Ingress plugins — data comes **in**.
//!
//! Adapters that bring external data into the system: market data feeds, signal
//! sources, and an InfluxDB query client that pulls series back in.

pub mod data_source;
pub mod influxdb;
pub mod news;
pub mod signal_source;
