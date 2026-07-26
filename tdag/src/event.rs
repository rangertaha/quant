//! The one data structure on the bus — an InfluxDB line-protocol point.
//!
//! Every node in the dataflow graph consumes `Event`s and emits `Event`s; the
//! [`Event::measurement`] names the Event's *type* — what each node dispatches
//! and type-checks on. This is the whole vocabulary the kernel knows: it holds no
//! concept of a tick, an order, or a fill, only of Events whose measurement
//! happens to be `"tick"`, `"order"`, or `"fill"`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A field value. **Money rides as [`Value::Int`] in fixed base units (a scaled
/// integer), never [`Value::Float`]** — exactness on the money path is
/// non-negotiable, and an InfluxDB float would silently round it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
}

impl Value {
    /// The `i64` behind an [`Value::Int`] (money in base units), else `None`.
    /// This value as `f64` — an Int widens, a Float passes through, anything
    /// else is `None`. Lossy above 2^53 by construction, which is why money
    /// stays on [`as_int`](Self::as_int).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            _ => None,
        }
    }
}

/// One event: a measurement (its type), string `tags` (dimensions), typed
/// `fields` (values), and a nanosecond timestamp. The shape is InfluxDB line
/// protocol, so an Event is *already* a metric — telemetry and time-series fall
/// out for free.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// The event's type — every node dispatches and type-checks on this.
    pub measurement: String,
    pub tags: BTreeMap<String, String>,
    pub fields: BTreeMap<String, Value>,
    /// Timestamp in nanoseconds — drives ordering and replay.
    pub ts: i64,
}

impl Event {
    /// A new event of `measurement` at `ts` (ns), with no tags or fields yet.
    pub fn new(measurement: impl Into<String>, ts: i64) -> Self {
        Event {
            measurement: measurement.into(),
            tags: BTreeMap::new(),
            fields: BTreeMap::new(),
            ts,
        }
    }

    /// Add a dimension tag (builder style).
    /// A new Event **about the same thing**: fresh measurement, the source's
    /// timestamp and tags, no fields.
    ///
    /// Tags are the dimensions that say WHICH thing an Event describes — which
    /// instrument, which venue, which account. A node that builds its output
    /// with [`new`](Self::new) silently drops them, and from there on nothing
    /// downstream can tell one subject from another: a stateful node fed two
    /// instruments merges them into one series and every value it reports is
    /// wrong in a way that looks plausible.
    ///
    /// Fields are NOT carried. A field is the value this node computed; a tag is
    /// what the value is about. Inheriting fields would mean an output claiming
    /// its input's numbers as its own.
    ///
    /// Reach for this in any node that TRANSFORMS an Event. A source has nothing
    /// to derive from and should use [`new`](Self::new).
    pub fn derive(&self, measurement: impl Into<String>) -> Self {
        Event {
            measurement: measurement.into(),
            tags: self.tags.clone(),
            fields: BTreeMap::new(),
            ts: self.ts,
        }
    }

    pub fn tag(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.tags.insert(key.into(), val.into());
        self
    }

    /// Add a typed field (builder style).
    pub fn field(mut self, key: impl Into<String>, val: Value) -> Self {
        self.fields.insert(key.into(), val);
        self
    }

    /// Read an integer field (money base units), if present and integer-typed.
    pub fn get_int(&self, key: &str) -> Option<i64> {
        self.fields.get(key).and_then(Value::as_int)
    }

    /// A numeric field as `f64`, whether it was stored as an Int or a Float.
    /// Generic nodes work in `f64` because they cannot know a domain's scaling
    /// convention; a domain node that needs exactness reads [`get_int`] instead
    /// and keeps its scaled-integer arithmetic.
    ///
    /// [`get_int`]: Self::get_int
    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.fields.get(key).and_then(Value::as_f64)
    }

    /// Render as InfluxDB line protocol — proof the shape is exactly that, and a
    /// ready-made sink format. `measurement,tag=v field=xi ts`.
    pub fn to_line_protocol(&self) -> String {
        let mut out = self.measurement.clone();
        for (k, v) in &self.tags {
            out.push(',');
            out.push_str(k);
            out.push('=');
            out.push_str(v);
        }
        let mut first = true;
        for (k, v) in &self.fields {
            out.push(if first { ' ' } else { ',' });
            first = false;
            out.push_str(k);
            out.push('=');
            match v {
                // Integer fields carry an `i` suffix, as line protocol requires.
                Value::Int(i) => out.push_str(&format!("{i}i")),
                Value::Float(f) => out.push_str(&format!("{f}")),
                Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                Value::Str(s) => out.push_str(&format!("\"{s}\"")),
            }
        }
        out.push(' ');
        out.push_str(&self.ts.to_string());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_protocol_matches_the_influxdb_shape() {
        let ev = Event::new("order", 1_721_740_000_000_000_000)
            .tag("venue", "polymarket")
            .tag("bot", "thr")
            .field("px", Value::Int(535_000))
            .field("qty", Value::Int(10_000_000));
        // tags + fields are BTreeMaps, so ordering is deterministic (bot<venue,
        // px<qty). Money is `i` (scaled integer), never a float.
        assert_eq!(
            ev.to_line_protocol(),
            "order,bot=thr,venue=polymarket px=535000i,qty=10000000i 1721740000000000000"
        );
    }

    #[test]
    fn money_stays_exact_as_a_scaled_integer() {
        let ev = Event::new("fill", 1).field("px", Value::Int(535_000));
        assert_eq!(ev.get_int("px"), Some(535_000));
        // A float field is not readable as money — the money path only trusts Int.
        let bad = Event::new("fill", 1).field("px", Value::Float(0.535));
        assert_eq!(bad.get_int("px"), None);
    }

    /// Tags say WHICH thing an Event is about. A transform that drops them
    /// makes two subjects indistinguishable from one, and everything
    /// downstream keeps computing as if that were fine.
    #[test]
    fn derive_keeps_the_subject_and_not_the_numbers() {
        let src = Event::new("tick", 1_700)
            .tag("symbol", "ETH")
            .tag("venue", "kraken")
            .field("px", Value::Int(2_000));

        let next = src.derive("sma");
        assert_eq!(next.measurement, "sma");
        assert_eq!(next.ts, src.ts, "same moment");
        assert_eq!(next.tags, src.tags, "same subject");
        assert!(
            next.fields.is_empty(),
            "the source's numbers are not this node's answer: {:?}",
            next.fields
        );

        // And it is a copy, not a share: tagging the derived Event does not
        // reach back into the one it came from.
        let tagged = next.tag("stage", "smoothed");
        assert_eq!(tagged.tags.len(), 3);
        assert_eq!(src.tags.len(), 2);
    }

    /// A derived Event is still a valid line-protocol point, tags and all.
    #[test]
    fn a_derived_event_still_renders_as_a_point() {
        let line = Event::new("tick", 42)
            .tag("symbol", "BTC")
            .derive("signal")
            .field("value", Value::Float(1.5))
            .to_line_protocol();
        assert_eq!(line, "signal,symbol=BTC value=1.5 42");
    }
}
