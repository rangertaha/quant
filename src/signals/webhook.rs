//! A webhook signal source: values arrive by HTTP POST, not by our reaching out.
//!
//! The third transport, alongside the HTTP poller ([`super::http`]) and the
//! websocket ([`super::ws`]). Those two *pull* — a timer or an open socket the
//! engine owns. A webhook *receives*: an external system (a TradingView alert, a
//! serverless function, another service) POSTs a value to `POST /signals/:name`,
//! and the handler feeds it onto the channel a [`ChannelSignalSource`] drains.
//! Same bridge, opposite direction — the producer is a request handler rather
//! than a spawned task.
//!
//! [`ChannelSignalSource`]: super::channel::ChannelSignalSource
//!
//! The value-parsing ([`WebhookSignalSource::parse_body`]) is pure and returns a
//! `Result`, not an `Option`: a webhook POST is an explicit push of one value,
//! so a wrong-typed or missing figure is a **client error to report**, not a
//! stray frame to drop the way a multiplexed socket message is.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::core::signal::{SignalKind, SignalName, SignalSpec, SignalValue};
use crate::core::{Error, Result};
use crate::script::parse_duration;

/// What a `conf.d/*.toml` file declares for one webhook signal source.
///
/// No `url` or `poll`: the value is pushed to us, so there is nothing to reach
/// out to and nothing to schedule. **Unknown fields are an error**
/// (`deny_unknown_fields`), per docs/reference/config.md.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookSignalSourceConfig {
    /// The signal this source produces, e.g. `tv_alert`.
    pub name: String,
    /// `"float"` or `"text"`.
    pub kind: String,
    /// How old a value may be before a bot must not act on it, e.g. `"15m"`.
    pub staleness: String,
    /// A disabled source is still parsed and validated, so `enabled = true` does
    /// not become the way config errors are discovered.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// A validated webhook source: just the spec it produces. It has no I/O of its
/// own — the HTTP layer drives [`parse_body`](Self::parse_body) on each request.
pub struct WebhookSignalSource {
    pub spec: SignalSpec,
}

impl WebhookSignalSource {
    /// Validate a config into a runnable source.
    pub fn from_config(cfg: &WebhookSignalSourceConfig) -> Result<Self> {
        let kind: SignalKind = cfg.kind.parse().map_err(|_| {
            Error::Other(anyhow::anyhow!(
                "PLUGIN.BAD_CONFIG: signal source '{}' kind must be \"float\" or \"text\"",
                cfg.name
            ))
        })?;
        let spec = SignalSpec::new(cfg.name.clone(), kind, parse_duration(&cfg.staleness)?)?;
        Ok(WebhookSignalSource { spec })
    }

    pub fn name(&self) -> &SignalName {
        &self.spec.name
    }

    /// Turn a request body into a signal value, or a `DATA.BAD_SIGNAL` error.
    ///
    /// The body is `{"value": <number|string>}`, with an optional
    /// `"ts_event"` (RFC 3339) naming when the underlying event occurred — a
    /// figure computed at 12:00 but delivered at 12:05 has `ts_event` at 12:00
    /// and becomes available now. Absent, the value is treated as immediate.
    ///
    /// A numeric string is accepted for a `float`, matching the HTTP source, so
    /// a sender that JSON-encodes numbers as strings still works. A `ts_event`
    /// in the future is refused by `SignalValue::new` — a value cannot be
    /// knowable before the event it describes.
    pub fn parse_body(&self, body: &Value, now: DateTime<Utc>) -> Result<SignalValue> {
        let datum = super::http::extract(body, "value", self.spec.kind).ok_or_else(|| {
            Error::BadSignalValue {
                name: self.spec.name.to_string(),
                reason: format!("body needs a {} \"value\" field", self.spec.kind),
            }
        })?;

        match body.get("ts_event").and_then(|v| v.as_str()) {
            Some(s) => {
                let ts_event: DateTime<Utc> = s.parse().map_err(|e| Error::BadSignalValue {
                    name: self.spec.name.to_string(),
                    reason: format!("bad ts_event '{s}': {e}"),
                })?;
                SignalValue::new(self.spec.name.clone(), ts_event, now, datum)
            }
            None => SignalValue::immediate(self.spec.name.clone(), now, datum),
        }
    }
}

/// A registered webhook: the source that parses a request, and the channel its
/// values flow onto. Held in the server's state, one per signal name, so the
/// `POST /signals/:name` handler can find the right sink and feed it.
pub struct WebhookSink {
    pub source: WebhookSignalSource,
    pub tx: mpsc::Sender<SignalValue>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::signal::SignalDatum;
    use serde_json::json;

    fn cfg() -> WebhookSignalSourceConfig {
        WebhookSignalSourceConfig {
            name: "tv_alert".into(),
            kind: "float".into(),
            staleness: "15m".into(),
            enabled: true,
        }
    }

    fn source() -> WebhookSignalSource {
        WebhookSignalSource::from_config(&cfg()).unwrap()
    }

    fn t(secs: i64) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    // -- config parsing ----------------------------------------------------

    #[test]
    fn a_toml_config_parses_without_url_or_poll() {
        let toml = r#"
            name      = "tv_alert"
            kind      = "float"
            staleness = "15m"
        "#;
        let parsed: WebhookSignalSourceConfig = toml::from_str(toml).unwrap();
        assert_eq!(parsed.name, "tv_alert");
        assert!(parsed.enabled, "enabled defaults to true");
        assert!(WebhookSignalSource::from_config(&parsed).is_ok());
    }

    #[test]
    fn a_url_field_is_rejected_a_webhook_has_no_url() {
        // `url` belongs to the HTTP/ws sources; a webhook receives, so a config
        // carrying one is a copy-paste mistake, caught by deny_unknown_fields.
        let toml = r#"
            name      = "x"
            kind      = "float"
            staleness = "15m"
            url       = "https://example.test"
        "#;
        assert!(toml::from_str::<WebhookSignalSourceConfig>(toml).is_err());
    }

    #[test]
    fn a_bad_kind_is_rejected_at_build() {
        let mut c = cfg();
        c.kind = "integer".into();
        assert!(WebhookSignalSource::from_config(&c).is_err());
    }

    // -- body parsing ------------------------------------------------------

    #[test]
    fn a_float_body_becomes_an_immediate_value() {
        let v = source()
            .parse_body(&json!({ "value": 0.42 }), t(1_000))
            .unwrap();
        assert_eq!(v.value, SignalDatum::Float(0.42));
        assert_eq!(v.ts_event, t(1_000));
        assert_eq!(
            v.ts_available,
            t(1_000),
            "immediate: available when received"
        );
    }

    #[test]
    fn a_numeric_string_is_accepted_for_a_float() {
        let v = source()
            .parse_body(&json!({ "value": "0.42" }), t(1_000))
            .unwrap();
        assert_eq!(v.value, SignalDatum::Float(0.42));
    }

    #[test]
    fn a_ts_event_sets_the_publication_lag() {
        // Computed at t=1000, delivered at t=1300: available now, event earlier.
        let v = source()
            .parse_body(
                &json!({ "value": 1.0, "ts_event": "1970-01-01T00:16:40Z" }),
                t(1_300),
            )
            .unwrap();
        assert_eq!(v.ts_event, t(1_000));
        assert_eq!(v.ts_available, t(1_300));
        assert_eq!(v.publication_lag(), chrono::Duration::seconds(300));
    }

    #[test]
    fn a_text_signal_parses() {
        let mut c = cfg();
        c.kind = "text".into();
        let src = WebhookSignalSource::from_config(&c).unwrap();
        let v = src
            .parse_body(&json!({ "value": "risk_off" }), t(1_000))
            .unwrap();
        assert_eq!(v.value, SignalDatum::Text("risk_off".into()));
    }

    #[test]
    fn a_missing_value_is_a_reported_error_not_a_silent_drop() {
        let err = source()
            .parse_body(&json!({ "nope": 1 }), t(1_000))
            .expect_err("must be an error");
        assert_eq!(err.code(), "DATA.BAD_SIGNAL");
    }

    #[test]
    fn a_wrong_typed_value_is_refused() {
        // A float source handed a non-numeric string.
        let err = source()
            .parse_body(&json!({ "value": "not_a_number" }), t(1_000))
            .expect_err("must be an error");
        assert_eq!(err.code(), "DATA.BAD_SIGNAL");
    }

    #[test]
    fn a_future_ts_event_is_refused_as_lookahead() {
        // ts_event after `now` would be knowable before it happened.
        let err = source()
            .parse_body(
                &json!({ "value": 1.0, "ts_event": "1970-01-01T01:00:00Z" }),
                t(1_000),
            )
            .expect_err("must refuse");
        assert_eq!(err.code(), "DATA.BAD_SIGNAL");
    }

    #[test]
    fn a_bad_ts_event_string_is_refused() {
        let err = source()
            .parse_body(&json!({ "value": 1.0, "ts_event": "yesterday" }), t(1_000))
            .expect_err("must refuse");
        assert_eq!(err.code(), "DATA.BAD_SIGNAL");
    }
}
