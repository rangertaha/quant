//! A generic websocket signal source, declared in deploy config.
//!
//! The push counterpart to [`HttpSignalSource`](super::http): where that polls
//! a URL on a timer, this holds a websocket open and turns each message into a
//! signal value. One source type rather than one per feed — a mark price, a
//! funding update, a sentiment tick are all "connect, maybe send a subscribe
//! frame, then pull a number out of each JSON message at a dot path." Those
//! differences are what a config file states, so a new feed is a new file.
//!
//! It produces onto a channel drained by [`ChannelSignalSource`](super::channel),
//! exactly as `data_source::coinbase_ws` does for ticks — the async stream lives on
//! its own task and never touches the sync decision path. The message parser
//! ([`WsSignalSource::extract_value`]) is pure, so the whole translation is
//! tested without a network or a runtime; only [`stream_loop`] needs a socket.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::core::signal::{SignalDatum, SignalKind, SignalName, SignalSpec, SignalValue};
use crate::core::{Error, Result};
use crate::script::parse_duration;

/// Accept a message only when the value at `path` equals `equals`.
///
/// Most feeds multiplex event types on one connection — subscription acks,
/// heartbeats, and the updates you want all arrive on the same socket. The
/// filter names the discriminator (`"e"`, `"type"`, …) and its wanted value, so
/// a heartbeat is dropped rather than parsed into a bogus signal.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageFilter {
    /// Dot path to the discriminator field, e.g. `"e"` or `"channel.name"`.
    pub path: String,
    /// The value that field must hold for the message to be processed.
    pub equals: String,
}

/// What a `conf.d/*.toml` file declares for one websocket signal source.
///
/// **Unknown fields are an error** (`deny_unknown_fields`), per docs/operate/config.md:
/// a typo'd `value_pat` that silently kept a default is the class of mistake
/// found only after it costs something.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WsSignalSourceConfig {
    /// The signal this source produces, e.g. `mark_price`.
    pub name: String,
    /// `"float"` or `"text"`.
    pub kind: String,
    /// How old a value may be before a bot must not act on it, e.g. `"1m"`.
    pub staleness: String,
    /// The endpoint to connect to — must be `ws://` or `wss://`.
    pub url: String,
    /// Dot path to the value in each message, e.g. `"data.p"`. Numeric segments
    /// index arrays: `"data.0.price"`.
    pub value_path: String,
    /// A JSON frame sent once on connect to subscribe. Passed through verbatim,
    /// so it matches whatever the feed expects.
    #[serde(default)]
    pub subscribe: Option<String>,
    /// Only process messages matching this discriminator. Absent means every
    /// message is a candidate.
    #[serde(default)]
    pub filter: Option<MessageFilter>,
    /// A disabled source is still parsed and validated, so `enabled = true` does
    /// not become the way config errors are discovered.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// A validated source: the spec it produces, and everything the stream needs.
pub struct WsSignalSource {
    pub spec: SignalSpec,
    pub url: String,
    pub value_path: String,
    pub subscribe: Option<String>,
    pub filter: Option<MessageFilter>,
}

impl WsSignalSource {
    /// Validate a config into a runnable source.
    ///
    /// Every field that can be wrong is checked here — bad name, unknown kind,
    /// unparseable duration, a URL that is not a websocket — so a broken source
    /// fails at startup, named, rather than as a silent no-op once running.
    pub fn from_config(cfg: &WsSignalSourceConfig) -> Result<Self> {
        let kind: SignalKind = cfg.kind.parse().map_err(|_| {
            Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: signal source '{}' kind must be \"float\" or \"text\"",
                cfg.name
            ))
        })?;
        let spec = SignalSpec::new(cfg.name.clone(), kind, parse_duration(&cfg.staleness)?)?;
        if cfg.value_path.trim().is_empty() {
            return Err(Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: signal source '{}' needs a non-empty value_path",
                cfg.name
            )));
        }
        if !(cfg.url.starts_with("ws://") || cfg.url.starts_with("wss://")) {
            return Err(Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: signal source '{}' url must be ws:// or wss://",
                cfg.name
            )));
        }

        Ok(WsSignalSource {
            spec,
            url: cfg.url.clone(),
            value_path: cfg.value_path.clone(),
            subscribe: cfg.subscribe.clone(),
            filter: cfg.filter.clone(),
        })
    }

    pub fn name(&self) -> &SignalName {
        &self.spec.name
    }

    /// Turn one raw message into a signal value, or `None` to drop it.
    ///
    /// Pure and total: malformed JSON, a message the filter rejects, or a value
    /// missing at the path all yield `None` rather than an error — a feed
    /// interleaves frames you do not want, and dropping them is normal, not a
    /// fault. Stamped as of `now`: a streamed metric became knowable when it
    /// arrived, exactly as the HTTP source stamps a fetch.
    pub fn extract_value(&self, text: &str, now: DateTime<Utc>) -> Option<SignalValue> {
        let root: Value = serde_json::from_str(text).ok()?;

        if let Some(filter) = &self.filter {
            // Reuse the shared extractor with Text kind: the discriminator must
            // be a string equal to the wanted value, or the message is not ours.
            match super::http::extract(&root, &filter.path, SignalKind::Text) {
                Some(SignalDatum::Text(s)) if s == filter.equals => {}
                _ => return None,
            }
        }

        let datum = super::http::extract(&root, &self.value_path, self.spec.kind)?;
        // `ok()`: a NaN or otherwise unrepresentable value is dropped, not
        // propagated — the same refusal `SignalValue::immediate` enforces.
        SignalValue::immediate(self.spec.name.clone(), now, datum).ok()
    }
}

/// Hold the connection open forever, sending each parsed value onto `tx`.
///
/// Mirrors `data_source::coinbase_ws::stream_trades` for the happy path and
/// `http::poll_loop` for resilience: a dropped connection is logged and
/// reconnected with capped exponential backoff — a transient blip must not kill
/// the feed — and the loop ends cleanly when the receiver is dropped (the engine
/// is shutting down).
pub async fn stream_loop(source: WsSignalSource, tx: mpsc::Sender<SignalValue>) {
    // A connection that stayed up at least this long was healthy, so its later
    // drop should reconnect promptly rather than inherit escalated delay.
    const HEALTHY: StdDuration = StdDuration::from_secs(30);
    let mut backoff = 1u64;
    loop {
        // Set once the handshake+subscribe succeed and streaming begins — NOT at
        // connect start. A connection is "healthy" by how long it actually
        // *streamed*, so a handshake that hangs and then errors doesn't count as
        // a healthy session (see the reset below).
        let mut connected_at: Option<tokio::time::Instant> = None;
        match connect_and_stream(&source, &tx, &mut connected_at).await {
            // The consumer is gone: nothing left to feed, stop cleanly.
            Ok(()) => break,
            Err(e) => tracing::warn!(
                signal = %source.spec.name,
                "{}: ws signal source dropped, reconnecting in {backoff}s", e.code()
            ),
        }
        // Reset after a session that actually connected and streamed for HEALTHY,
        // so a flapping-but-recovering feed doesn't drift to the 60s cap. A
        // handshake that hung ~30s and then failed never set `connected_at`, so it
        // keeps escalating instead of resetting to 1s and reconnecting forever.
        if connected_at.is_some_and(|c| c.elapsed() >= HEALTHY) {
            backoff = 1;
        }
        tokio::time::sleep(StdDuration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(60);
    }
}

/// One connection's lifetime. `Ok(())` means the receiver was dropped (stop);
/// `Err` means the stream ended or errored and the caller should reconnect.
///
/// `connected_at` is set to the instant the handshake and subscribe complete and
/// the read loop begins, so the caller can tell a genuinely-streamed session from
/// one that never got past a hung handshake.
async fn connect_and_stream(
    source: &WsSignalSource,
    tx: &mpsc::Sender<SignalValue>,
    connected_at: &mut Option<tokio::time::Instant>,
) -> Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(&source.url)
        .await
        .map_err(|e| Error::VenueUnavailable(format!("ws connect: {e}")))?;

    if let Some(frame) = &source.subscribe {
        ws.send(Message::Text(frame.clone().into()))
            .await
            .map_err(|e| Error::VenueUnavailable(format!("ws subscribe: {e}")))?;
    }

    // Handshake + subscribe are done; from here we are actually streaming.
    *connected_at = Some(tokio::time::Instant::now());

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("ws stream: {e}")))?;
        let Message::Text(text) = msg else { continue };
        if let Some(value) = source.extract_value(&text, Utc::now()) {
            if tx.send(value).await.is_err() {
                return Ok(()); // receiver gone → stop
            }
        }
    }
    // The stream ended without an error frame — treat as a drop and reconnect.
    Err(Error::VenueUnavailable("ws stream closed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> WsSignalSourceConfig {
        WsSignalSourceConfig {
            name: "mark_price".into(),
            kind: "float".into(),
            staleness: "1m".into(),
            url: "wss://example.test/stream".into(),
            value_path: "data.p".into(),
            subscribe: None,
            filter: None,
            enabled: true,
        }
    }

    fn source() -> WsSignalSource {
        WsSignalSource::from_config(&cfg()).unwrap()
    }

    fn t() -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.timestamp_opt(1_704_117_600, 0).single().unwrap()
    }

    // -- config parsing ----------------------------------------------------

    #[test]
    fn a_full_toml_config_parses() {
        let toml = r#"
            name       = "mark_price"
            kind       = "float"
            staleness  = "1m"
            url        = "wss://example.test/stream"
            value_path = "data.p"
            subscribe  = '{"method":"SUBSCRIBE","params":["btcusdt@markPrice"],"id":1}'

            [filter]
            path   = "e"
            equals = "markPriceUpdate"
        "#;
        let parsed: WsSignalSourceConfig = toml::from_str(toml).unwrap();
        assert_eq!(parsed.name, "mark_price");
        assert!(parsed.enabled, "enabled defaults to true");
        assert!(parsed.subscribe.is_some());
        assert_eq!(parsed.filter.as_ref().unwrap().equals, "markPriceUpdate");

        let src = WsSignalSource::from_config(&parsed).unwrap();
        assert_eq!(src.spec.kind, SignalKind::Float);
    }

    /// docs/operate/config.md: a typo must fail, not silently keep a default.
    #[test]
    fn an_unknown_field_is_rejected() {
        let toml = r#"
            name       = "x"
            kind       = "float"
            staleness  = "1m"
            url        = "wss://example.test"
            value_path = "p"
            value_pat  = "typo"
        "#;
        assert!(toml::from_str::<WsSignalSourceConfig>(toml).is_err());
    }

    #[test]
    fn a_non_websocket_url_is_rejected() {
        let mut c = cfg();
        c.url = "https://example.test/stream".into();
        assert!(WsSignalSource::from_config(&c).is_err());
    }

    #[test]
    fn a_bad_kind_is_rejected_at_build() {
        let mut c = cfg();
        c.kind = "integer".into();
        assert!(WsSignalSource::from_config(&c).is_err());
    }

    #[test]
    fn a_bad_duration_is_rejected_at_build() {
        let mut c = cfg();
        c.staleness = "1 minute".into();
        assert!(WsSignalSource::from_config(&c).is_err());
    }

    #[test]
    fn an_empty_value_path_is_rejected() {
        let mut c = cfg();
        c.value_path = "  ".into();
        assert!(WsSignalSource::from_config(&c).is_err());
    }

    // -- message translation ----------------------------------------------

    #[test]
    fn a_message_becomes_a_value_at_the_dot_path() {
        let v = source()
            .extract_value(r#"{"data":{"p":"41999.5"}}"#, t())
            .expect("a value at data.p");
        assert_eq!(v.value, SignalDatum::Float(41999.5));
        assert_eq!(v.ts_event, t());
    }

    #[test]
    fn malformed_json_is_dropped_not_panicked_on() {
        assert!(source().extract_value("not json", t()).is_none());
        assert!(source().extract_value(r#"{"data":{}}"#, t()).is_none());
    }

    /// The discriminator gates which frames become signals — a heartbeat on the
    /// same socket must not be parsed into a bogus value.
    #[test]
    fn a_filter_keeps_only_matching_messages() {
        let mut c = cfg();
        c.value_path = "p".into();
        c.filter = Some(MessageFilter {
            path: "e".into(),
            equals: "markPriceUpdate".into(),
        });
        let src = WsSignalSource::from_config(&c).unwrap();

        // The wanted event: accepted.
        let ok = src.extract_value(r#"{"e":"markPriceUpdate","p":"42000"}"#, t());
        assert_eq!(ok.unwrap().value, SignalDatum::Float(42000.0));

        // A heartbeat on the same connection: dropped despite carrying a `p`.
        let hb = src.extract_value(r#"{"e":"heartbeat","p":"0"}"#, t());
        assert!(hb.is_none(), "a non-matching event must be dropped");

        // No discriminator at all: also dropped.
        let none = src.extract_value(r#"{"p":"1"}"#, t());
        assert!(none.is_none());
    }

    #[test]
    fn a_text_signal_streams_as_text() {
        let mut c = cfg();
        c.kind = "text".into();
        c.value_path = "regime".into();
        let src = WsSignalSource::from_config(&c).unwrap();

        let v = src.extract_value(r#"{"regime":"risk_off"}"#, t()).unwrap();
        assert_eq!(v.value, SignalDatum::Text("risk_off".into()));
    }

    #[test]
    fn it_reports_its_declared_name() {
        assert_eq!(source().name().as_str(), "mark_price");
    }

    // -- live socket: connect_and_stream / stream_loop --------------------------
    //
    // A throwaway in-process websocket server (tokio + tokio-tungstenite) exercises
    // the one part the pure `extract_value` tests cannot: connecting, sending the
    // subscribe frame, draining frames, and the two ways a connection ends —
    // receiver-gone (stop) vs stream-closed (reconnect).
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    fn src_at(url: String, value_path: &str, subscribe: Option<String>) -> WsSignalSource {
        let mut c = cfg();
        c.url = url;
        c.value_path = value_path.into();
        c.subscribe = subscribe;
        WsSignalSource::from_config(&c).unwrap()
    }

    /// The happy path plus the close path: a non-text frame is skipped, a text
    /// frame becomes a value, and the server closing the stream surfaces as an
    /// `Err` so the caller reconnects.
    #[tokio::test]
    async fn connect_and_stream_delivers_a_value_then_reports_the_close() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            // A binary frame is not a signal — it must be skipped, not parsed.
            ws.send(Message::Binary(vec![1, 2, 3].into())).await.ok();
            ws.send(Message::Text(
                r#"{"data":{"p":41999.5}}"#.to_string().into(),
            ))
            .await
            .ok();
            ws.close(None).await.ok();
        });

        let src = src_at(format!("ws://{addr}"), "data.p", None);
        let (tx, mut rx) = mpsc::channel(4);
        let mut connected_at = None;
        let result = connect_and_stream(&src, &tx, &mut connected_at).await;

        let v = rx.recv().await.expect("one value made it through");
        assert_eq!(v.value, SignalDatum::Float(41999.5));
        assert!(result.is_err(), "a closed stream is a reconnect-worthy Err");
        assert!(
            connected_at.is_some(),
            "a session that streamed marks itself connected"
        );
    }

    /// The subscribe frame is sent verbatim on connect — the server captures the
    /// first frame it receives and it must equal what config declared.
    #[tokio::test]
    async fn connect_and_stream_sends_the_subscribe_frame_verbatim() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (got_tx, got_rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws.next().await {
                let _ = got_tx.send(t.to_string());
            }
            ws.close(None).await.ok();
        });

        let frame = r#"{"method":"SUBSCRIBE","params":["btcusdt@markPrice"],"id":1}"#;
        let src = src_at(format!("ws://{addr}"), "data.p", Some(frame.to_string()));
        let (tx, _rx) = mpsc::channel(4);
        let _ = connect_and_stream(&src, &tx, &mut None).await;

        assert_eq!(
            got_rx.await.unwrap(),
            frame,
            "subscribe passed through verbatim"
        );
    }

    /// When the receiver is gone, a successful frame's failed send stops the
    /// connection cleanly (`Ok(())`) rather than reconnecting forever.
    #[tokio::test]
    async fn connect_and_stream_stops_when_the_receiver_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(r#"{"data":{"p":1.0}}"#.to_string().into()))
                .await
                .ok();
            // Keep the socket open; the client should stop on its own.
            let _ = ws.next().await;
        });

        let src = src_at(format!("ws://{addr}"), "data.p", None);
        let (tx, rx) = mpsc::channel(4);
        drop(rx); // receiver gone before the value arrives
        let result = connect_and_stream(&src, &tx, &mut None).await;
        assert!(
            result.is_ok(),
            "a dropped receiver is a clean stop, not an error"
        );
    }

    /// A connection that cannot be established is a named `VenueUnavailable`.
    #[tokio::test]
    async fn connect_and_stream_reports_a_connect_failure() {
        // Port 1 is privileged and not listening — connect is refused.
        let src = src_at("ws://127.0.0.1:1".into(), "data.p", None);
        let (tx, _rx) = mpsc::channel(1);
        // A failure before the read loop must NOT mark the session connected —
        // that is what stops a hung/failing handshake from resetting the backoff.
        let mut connected_at = None;
        match connect_and_stream(&src, &tx, &mut connected_at).await {
            Err(Error::VenueUnavailable(msg)) => {
                assert!(msg.contains("ws connect"), "names the connect stage: {msg}")
            }
            other => panic!("expected a connect failure, got {other:?}"),
        }
        assert!(
            connected_at.is_none(),
            "a connect failure never marks the session connected"
        );
    }

    /// `stream_loop` returns (rather than reconnecting forever) once a connection
    /// ends with the receiver gone — the shutdown path.
    #[tokio::test]
    async fn stream_loop_returns_once_the_receiver_is_gone() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::Text(r#"{"data":{"p":1.0}}"#.to_string().into()))
                .await
                .ok();
            let _ = ws.next().await;
        });

        let src = src_at(format!("ws://{addr}"), "data.p", None);
        let (tx, rx) = mpsc::channel(4);
        drop(rx);
        tokio::time::timeout(StdDuration::from_secs(5), stream_loop(src, tx))
            .await
            .expect("stream_loop must return promptly when the receiver is gone");
    }
}
