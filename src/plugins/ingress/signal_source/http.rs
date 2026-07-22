//! A generic HTTP-polling signal source, declared in deploy config.
//!
//! One source type rather than one per metric: a funding rate, a fear/greed
//! index, an on-chain gauge, and a sentiment score are all "GET a URL, pull a
//! number out of the JSON, every few minutes." The differences — url, the path
//! to the value, the type, the cadence, the freshness budget — are exactly what
//! a config file states, so a new feed is a new file, not new code. This mirrors
//! the generic `WebhookNotifier`: keep the transport generic, let config
//! specialise it.
//!
//! It produces onto a channel drained by [`ChannelSignalSource`](super::channel),
//! so the async polling never touches the sync decision path.

use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::core::signal::{SignalDatum, SignalKind, SignalName, SignalSpec, SignalValue};
use crate::core::{Error, Result};
use crate::script::parse_duration;

/// What a `conf.d/*.toml` file declares for one HTTP signal source.
///
/// **Unknown fields are an error** (`deny_unknown_fields`), per docs/operate/config.md:
/// a typo'd `value_pat` that silently kept a default is the class of mistake
/// found only after it costs something.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalSourceConfig {
    /// The signal this source produces, e.g. `funding_rate`.
    pub name: String,
    /// `"float"` or `"text"`.
    pub kind: String,
    /// How old a value may be before a bot must not act on it, e.g. `"8h"`.
    pub staleness: String,
    /// The endpoint to GET.
    pub url: String,
    /// Dot path to the value in the response JSON, e.g. `"data.rate"`. Numeric
    /// segments index arrays: `"rates.0.value"`.
    pub value_path: String,
    /// How often to poll, e.g. `"5m"`.
    pub poll: String,
    /// A disabled source is still parsed and validated, so `enabled = true` does
    /// not become the way config errors are discovered.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// A validated source: the spec it produces, and everything the poll loop needs.
pub struct HttpSignalSource {
    pub spec: SignalSpec,
    pub url: String,
    pub value_path: String,
    pub poll_interval: Duration,
    http: reqwest::Client,
}

impl HttpSignalSource {
    /// Validate a config into a runnable source.
    ///
    /// Every field that can be wrong is checked here — bad name, unknown kind,
    /// unparseable duration — so a broken source fails at startup, named, rather
    /// than as a silent no-op once the engine is running.
    pub fn from_config(cfg: &SignalSourceConfig) -> Result<Self> {
        let kind: SignalKind = cfg.kind.parse().map_err(|_| {
            Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: signal source '{}' kind must be \"float\" or \"text\"",
                cfg.name
            ))
        })?;
        let spec = SignalSpec::new(cfg.name.clone(), kind, parse_duration(&cfg.staleness)?)?;
        let poll_interval = parse_duration(&cfg.poll)?;
        if cfg.value_path.trim().is_empty() {
            return Err(Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: signal source '{}' needs a non-empty value_path",
                cfg.name
            )));
        }

        let http = reqwest::Client::builder()
            .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
            .timeout(StdDuration::from_secs(15))
            .build()
            .expect("reqwest client builds with valid settings");

        Ok(HttpSignalSource {
            spec,
            url: cfg.url.clone(),
            value_path: cfg.value_path.clone(),
            poll_interval,
            http,
        })
    }

    pub fn name(&self) -> &SignalName {
        &self.spec.name
    }

    /// Fetch once, returning the extracted value stamped as of now.
    async fn fetch(&self) -> Result<SignalValue> {
        let resp = self
            .http
            .get(&self.url)
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("signal GET failed: {e}")))?;

        if resp.status().as_u16() == 429 {
            return Err(Error::VenueRateLimited);
        }
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::VenueRejected { status, body });
        }

        let body: Value = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("malformed signal JSON: {e}")))?;

        let datum = extract(&body, &self.value_path, self.spec.kind).ok_or_else(|| {
            Error::BadSignalValue {
                name: self.spec.name.to_string(),
                reason: format!(
                    "no {} at path '{}' in the response",
                    self.spec.kind, self.value_path
                ),
            }
        })?;

        // Stamped as of now: an HTTP metric became knowable when we read it. A
        // source whose payload carries its own event time could pass it through
        // `SignalValue::new`; the generic case has only the fetch instant.
        SignalValue::immediate(self.spec.name.clone(), Utc::now(), datum)
    }
}

/// Poll the source forever, sending each value onto `tx`.
///
/// Mirrors `data_source::coinbase_ws::stream_trades`: an async producer that owns its
/// I/O and communicates only over a channel. A fetch failure is logged and
/// retried on the next tick — a transient venue blip must not kill the feed —
/// and the loop ends when the receiver is dropped (the engine is shutting down).
pub async fn poll_loop(source: HttpSignalSource, tx: mpsc::Sender<SignalValue>) {
    let period = source
        .poll_interval
        .to_std()
        .unwrap_or(StdDuration::from_secs(60));
    loop {
        match source.fetch().await {
            Ok(value) => {
                if tx.send(value).await.is_err() {
                    // Receiver gone: the runner has stopped. Nothing to do.
                    break;
                }
            }
            Err(e) => tracing::warn!(
                signal = %source.spec.name,
                "{}: signal source fetch failed, retrying next cycle", e.code()
            ),
        }
        tokio::time::sleep(period).await;
    }
}

/// Pull the value at a dot path out of a JSON document.
///
/// Object keys and array indices both use dots: `data.rates.0.value`. Returns
/// `None` — not a default — when the path is absent or the leaf is the wrong
/// type, so a missing figure is refused upstream rather than fed to a bot as a
/// silently-invented zero.
///
/// Shared with the websocket source ([`super::ws`]), which walks the same dot
/// path into each streamed message — one extractor, so the two transports read
/// a payload identically.
pub(super) fn extract(root: &Value, path: &str, kind: SignalKind) -> Option<SignalDatum> {
    let mut cur = root;
    for segment in path.split('.') {
        cur = match cur {
            Value::Object(map) => map.get(segment)?,
            Value::Array(arr) => arr.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    match kind {
        // Accept a JSON number, or a numeric string ("0.01"): metrics APIs
        // return both, and a source declared `float` means the caller wants a
        // number regardless of how the endpoint encoded it.
        SignalKind::Float => cur
            .as_f64()
            .or_else(|| cur.as_str().and_then(|s| s.parse().ok()))
            .map(SignalDatum::Float),
        SignalKind::Text => cur.as_str().map(|s| SignalDatum::Text(s.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> SignalSourceConfig {
        SignalSourceConfig {
            name: "funding_rate".into(),
            kind: "float".into(),
            staleness: "8h".into(),
            url: "https://example.test/funding".into(),
            value_path: "data.rate".into(),
            poll: "5m".into(),
            enabled: true,
        }
    }

    // -- config parsing ----------------------------------------------------

    #[test]
    fn a_full_toml_config_parses() {
        let toml = r#"
            name       = "funding_rate"
            kind       = "float"
            staleness  = "8h"
            url        = "https://example.test/funding"
            value_path = "data.rate"
            poll       = "5m"
        "#;
        let parsed: SignalSourceConfig = toml::from_str(toml).unwrap();
        assert_eq!(parsed.name, "funding_rate");
        assert!(parsed.enabled, "enabled defaults to true");

        let source = HttpSignalSource::from_config(&parsed).unwrap();
        assert_eq!(source.spec.kind, SignalKind::Float);
        assert_eq!(source.poll_interval, Duration::minutes(5));
    }

    /// docs/operate/config.md: a typo must fail, not silently keep a default.
    #[test]
    fn an_unknown_field_is_rejected() {
        let toml = r#"
            name       = "x"
            kind       = "float"
            staleness  = "8h"
            url        = "https://example.test"
            value_path = "rate"
            poll       = "5m"
            value_pat  = "typo"
        "#;
        assert!(toml::from_str::<SignalSourceConfig>(toml).is_err());
    }

    #[test]
    fn a_bad_kind_is_rejected_at_build() {
        let mut c = cfg();
        c.kind = "integer".into();
        assert!(HttpSignalSource::from_config(&c).is_err());
    }

    #[test]
    fn a_bad_duration_is_rejected_at_build() {
        let mut c = cfg();
        c.staleness = "8 hours".into();
        assert!(HttpSignalSource::from_config(&c).is_err());
    }

    #[test]
    fn an_invalid_signal_name_is_rejected_at_build() {
        let mut c = cfg();
        c.name = "Funding Rate".into();
        assert!(HttpSignalSource::from_config(&c).is_err());
    }

    #[test]
    fn an_empty_value_path_is_rejected() {
        let mut c = cfg();
        c.value_path = "  ".into();
        assert!(HttpSignalSource::from_config(&c).is_err());
    }

    // -- value extraction --------------------------------------------------

    #[test]
    fn extract_walks_a_dot_path_to_a_float() {
        let body = json!({ "data": { "rate": 0.0125 } });
        assert_eq!(
            extract(&body, "data.rate", SignalKind::Float),
            Some(SignalDatum::Float(0.0125))
        );
    }

    #[test]
    fn extract_reads_a_numeric_string_as_a_float() {
        // Many exchange APIs encode numbers as strings.
        let body = json!({ "rate": "0.0125" });
        assert_eq!(
            extract(&body, "rate", SignalKind::Float),
            Some(SignalDatum::Float(0.0125))
        );
    }

    #[test]
    fn extract_indexes_into_arrays() {
        let body = json!({ "rates": [ { "v": 1.0 }, { "v": 2.0 } ] });
        assert_eq!(
            extract(&body, "rates.1.v", SignalKind::Float),
            Some(SignalDatum::Float(2.0))
        );
    }

    #[test]
    fn extract_reads_text() {
        let body = json!({ "regime": "risk_off" });
        assert_eq!(
            extract(&body, "regime", SignalKind::Text),
            Some(SignalDatum::Text("risk_off".into()))
        );
    }

    /// A missing path yields None, never a default — a bot must not trade on a
    /// silently-invented zero.
    #[test]
    fn a_missing_path_yields_none() {
        let body = json!({ "data": { "rate": 0.01 } });
        assert_eq!(extract(&body, "data.missing", SignalKind::Float), None);
        assert_eq!(extract(&body, "nope.rate", SignalKind::Float), None);
    }

    #[test]
    fn a_wrong_type_at_the_leaf_yields_none() {
        let body = json!({ "rate": "not_a_number" });
        assert_eq!(extract(&body, "rate", SignalKind::Float), None);

        let numeric = json!({ "regime": 5 });
        assert_eq!(extract(&numeric, "regime", SignalKind::Text), None);
    }

    // -- networked fetch, against a mock endpoint (wiremock) ---------------
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Build a source pointed at a mock URL, extracting `value_path`.
    fn source_at(url: String, value_path: &str) -> HttpSignalSource {
        let mut c = cfg();
        c.url = url;
        c.value_path = value_path.into();
        HttpSignalSource::from_config(&c).unwrap()
    }

    /// The happy path: GET the URL, walk the dot path into the JSON body, and
    /// return the extracted value stamped under the source's declared name.
    #[tokio::test]
    async fn fetch_extracts_the_value_at_the_configured_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/funding"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "data": { "rate": 0.0125 } })),
            )
            .mount(&server)
            .await;

        let src = source_at(format!("{}/funding", server.uri()), "data.rate");
        let v = src.fetch().await.unwrap();
        assert_eq!(v.value, SignalDatum::Float(0.0125));
        assert_eq!(v.name.as_str(), "funding_rate");
    }

    /// A numeric string in the body is still read as a float for a `float` source
    /// — the extractor's coercion, exercised over the wire.
    #[tokio::test]
    async fn fetch_reads_a_numeric_string_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "data": { "rate": "0.02" } })),
            )
            .mount(&server)
            .await;

        let src = source_at(format!("{}/funding", server.uri()), "data.rate");
        assert_eq!(src.fetch().await.unwrap().value, SignalDatum::Float(0.02));
    }

    /// HTTP 429 maps to the dedicated rate-limit error (`VENUE.RATE_LIMITED`),
    /// not a generic failure, so a caller can tell a rate limit from a real fault.
    /// (The `poll_loop` itself retries on a fixed `poll_interval` cadence — it
    /// does NOT yet apply per-error backoff, unlike the ws `stream_loop`.)
    #[tokio::test]
    async fn fetch_maps_429_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;

        let src = source_at(server.uri(), "data.rate");
        assert!(matches!(
            src.fetch().await.unwrap_err(),
            Error::VenueRateLimited
        ));
    }

    /// A non-success, non-429 status is a rejection carrying the venue's body.
    #[tokio::test]
    async fn fetch_maps_5xx_to_a_rejection_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503).set_body_string("upstream down"))
            .mount(&server)
            .await;

        let src = source_at(server.uri(), "data.rate");
        match src.fetch().await.unwrap_err() {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 503);
                assert!(body.contains("upstream down"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// A 200 whose body is not JSON is surfaced as an error, never a silent empty
    /// read.
    #[tokio::test]
    async fn fetch_rejects_a_malformed_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("this is not json"))
            .mount(&server)
            .await;

        let src = source_at(server.uri(), "data.rate");
        match src.fetch().await.unwrap_err() {
            Error::VenueUnavailable(msg) => assert!(msg.contains("malformed"), "{msg}"),
            other => panic!("expected VenueUnavailable, got {other:?}"),
        }
    }

    /// A well-formed body that simply lacks the configured value is a named
    /// `BadSignalValue` — a bot must not act on a silently-missing figure.
    #[tokio::test]
    async fn fetch_reports_a_missing_value_as_bad_signal() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {} })))
            .mount(&server)
            .await;

        let src = source_at(format!("{}/funding", server.uri()), "data.rate");
        match src.fetch().await.unwrap_err() {
            Error::BadSignalValue { name, reason } => {
                assert_eq!(name, "funding_rate");
                assert!(
                    reason.contains("data.rate"),
                    "reason names the path: {reason}"
                );
            }
            other => panic!("expected BadSignalValue, got {other:?}"),
        }
    }

    /// The poll loop fetches immediately and forwards the value onto the channel —
    /// the seam that keeps async I/O off the sync decision path.
    #[tokio::test]
    async fn poll_loop_delivers_a_fetched_value() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "data": { "rate": 0.0125 } })),
            )
            .mount(&server)
            .await;

        let src = source_at(format!("{}/funding", server.uri()), "data.rate");
        let (tx, mut rx) = mpsc::channel(4);
        tokio::spawn(poll_loop(src, tx));

        let v = rx
            .recv()
            .await
            .expect("the loop delivers the first fetched value");
        assert_eq!(v.value, SignalDatum::Float(0.0125));
    }
}
