//! Egress plugins — data goes **out**.
//!
//! Adapters that push data out of the system: notifiers, brokers, and telemetry
//! sinks (InfluxDB).

pub mod broker;
pub mod influxdb;
pub mod notifier;
