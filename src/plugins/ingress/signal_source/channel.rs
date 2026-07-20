//! The adapter that lets an async producer feed the sync signal path.
//!
//! `SignalSource::poll` is synchronous, matching every port in this crate, but
//! a real external feed — an HTTP poller, a websocket, a webhook receiver — is
//! async and lives on its own task. `ChannelSignalSource` bridges the two
//! exactly as `data_source::coinbase_ws` does for ticks: the producer sends
//! `SignalValue`s over an `mpsc`, and this drains them, non-blocking, when the
//! event loop polls.
//!
//! Keeping the trait sync while the I/O is async is deliberate — it is what
//! lets the whole decision path stay testable without a runtime, and confines
//! every network concern to a spawned task the core never awaits.

use chrono::{DateTime, Utc};
use tokio::sync::mpsc;

use crate::core::signal::{SignalSpec, SignalValue};
use crate::core::Result;
use crate::plugins::ingress::signal_source::SignalSource;

/// A signal source fed over a channel by a spawned producer task.
pub struct ChannelSignalSource {
    name: String,
    specs: Vec<SignalSpec>,
    rx: mpsc::Receiver<SignalValue>,
}

impl ChannelSignalSource {
    /// Build the source and the `Sender` its producer writes to.
    ///
    /// `capacity` bounds the queue: a producer that outruns the event loop
    /// blocks on `send` rather than growing memory without bound — backpressure
    /// on a metrics feed is correct, where dropping the newest value silently
    /// would leave a bot acting on a stale one.
    pub fn new(
        name: impl Into<String>,
        specs: Vec<SignalSpec>,
        capacity: usize,
    ) -> (Self, mpsc::Sender<SignalValue>) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        (
            ChannelSignalSource {
                name: name.into(),
                specs,
                rx,
            },
            tx,
        )
    }
}

impl SignalSource for ChannelSignalSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn signals(&self) -> Vec<SignalSpec> {
        self.specs.clone()
    }

    /// Drain everything queued since the last poll, non-blocking.
    ///
    /// `now` is unused: a channel value already carries its own
    /// `ts_available`, stamped by the producer when it was actually fetched.
    /// Re-stamping it here would erase the publication lag the whole signal
    /// model exists to preserve.
    fn poll(&mut self, _now: DateTime<Utc>) -> Result<Vec<SignalValue>> {
        let mut out = Vec::new();
        // try_recv never awaits, so this is safe to call from the sync loop.
        while let Ok(value) = self.rx.try_recv() {
            out.push(value);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::signal::{SignalDatum, SignalName};
    use chrono::{Duration, TimeZone};

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn spec() -> SignalSpec {
        SignalSpec::float("funding_rate", Duration::hours(8)).unwrap()
    }

    fn value(v: f64, ts: i64) -> SignalValue {
        SignalValue::immediate(
            SignalName::new("funding_rate").unwrap(),
            t(ts),
            SignalDatum::Float(v),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn it_drains_what_the_producer_sent() {
        let (mut source, tx) = ChannelSignalSource::new("feed", vec![spec()], 8);
        tx.send(value(0.01, 0)).await.unwrap();
        tx.send(value(0.02, 60)).await.unwrap();

        let got = source.poll(t(120)).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].value, SignalDatum::Float(0.02));

        assert!(
            source.poll(t(180)).unwrap().is_empty(),
            "drained, not repeated"
        );
    }

    #[test]
    fn an_empty_channel_polls_empty_rather_than_blocking() {
        let (mut source, _tx) = ChannelSignalSource::new("feed", vec![spec()], 8);
        assert!(source.poll(t(0)).unwrap().is_empty());
    }

    /// The producer dropping its sender is not an error — the source simply
    /// yields nothing further, and the runner keeps going.
    #[tokio::test]
    async fn a_closed_channel_polls_empty() {
        let (mut source, tx) = ChannelSignalSource::new("feed", vec![spec()], 8);
        tx.send(value(0.01, 0)).await.unwrap();
        drop(tx);

        let got = source.poll(t(60)).unwrap();
        assert_eq!(got.len(), 1, "buffered value still drains");
        assert!(source.poll(t(120)).unwrap().is_empty());
    }

    #[test]
    fn it_reports_its_declared_specs() {
        let (source, _tx) = ChannelSignalSource::new("feed", vec![spec()], 8);
        assert_eq!(source.signals().len(), 1);
        assert_eq!(source.name(), "feed");
    }
}
