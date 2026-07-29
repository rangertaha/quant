//! The line format: one JSON object per line, in each direction.
//!
//! Two pipes and nothing else. A node's language is its own business; this is
//! the whole of what the console requires it to speak.
//!
//! **stdout is points, stderr is diagnostics.** A node that logs to stdout
//! corrupts the stream — but a line that is not JSON is *not fatal*. It is
//! counted, the first few are kept, and the node keeps running, because a
//! script printing a banner on start should not take down a pipeline. The count
//! is surfaced, because a silently discarded majority is how "working" and
//! "doing nothing" come to look identical. That is [`Inbox`].
//!
//! **Every line the console sends carries an `id`.** Without it an error coming
//! back is a floating log line; with it the console attaches the error to the
//! pane and the field that caused it. This is request/response over a stream,
//! and the error shape is JSON-RPC's `{code, message, data}` — because LSP and
//! MCP both use exactly it for exactly this, so every node's errors render
//! uniformly without the console knowing anything about the node.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Event names a node may emit but may not redefine.
///
/// A node is free to *send* these; what it cannot do is give them a different
/// meaning, because the console dispatches on them.
pub const RESERVED_EVENTS: &[&str] = &["schema", "error", "log"];

/// What an event name MEANS to the console.
///
/// The three reserved names, and "everything else is a point".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Schema,
    Error,
    Log,
    Point,
}

/// Which of the four an event name is.
///
/// **One rule, two readers.** `quantui validate` checks a node against the
/// contract and [`super::manager`] runs it for real; if they disagreed about
/// what a line means, a node could validate clean and then behave differently
/// under the manager — which would make the validator worse than useless,
/// because it would be confidently wrong.
///
/// Kept beside [`RESERVED_EVENTS`] because they are the same fact stated twice:
/// the list says which names are reserved, this says what each one does, and a
/// name added to one without the other is the drift this exists to prevent.
/// `the_reserved_names_and_their_meanings_agree` asserts they cannot.
pub fn classify(event: &str) -> Class {
    match event {
        "schema" => Class::Schema,
        "error" => Class::Error,
        "log" => Class::Log,
        // Anything a node names itself is a point. There is no registry of
        // permitted event names on purpose: a node's own vocabulary is its
        // business, and the schema it declared is what types the payload.
        _ => Class::Point,
    }
}

/// Measurement prefixes nothing on the bus may emit into.
///
/// The money path. `plugin-framework` invariant 2 has been a promise up to now;
/// on an open bus it has to be an enforcement point, because otherwise a task
/// declares an action that emits `order.place` and something honours it. The
/// check lives here so the publish path and the manifest validator ask the same
/// question rather than each carrying a list.
pub const GUARDED_PREFIXES: &[&str] = &["order", "fill", "position", "account", "kill"];

/// Is this measurement inside the namespace that guards the money path?
///
/// Matches the segment, not the substring: `orders_per_minute` is an ordinary
/// measurement and refusing it would push node authors into renaming around a
/// guard, which is how a guard stops being obeyed.
pub fn is_guarded(measurement: &str) -> bool {
    let head = measurement
        .split(['.', '_', '-'])
        .next()
        .unwrap_or(measurement);
    GUARDED_PREFIXES.contains(&head)
}

/// A line from a node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outbound {
    /// `schema`, `error`, `log`, or the node's own event name.
    pub event: String,
    /// Which node said it. The console fills this from the process it read the
    /// line on rather than trusting the field, so a node cannot speak for
    /// another one; it is carried so a captured stream stays readable on its
    /// own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The `id` of the inbound line this answers, when it answers one.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub data: Value,
}

/// A line to a node. Always carries an `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inbound {
    pub id: String,
    pub event: String,
    #[serde(default)]
    pub data: Value,
}

/// The JSON-RPC error object, which is what a node sends back when it refuses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireError {
    pub code: String,
    pub message: String,
    /// Dotted path to the offending input — `params.venue`. This is the field
    /// the generated form marks. An error without one can only be shown beside
    /// the pane, which for a form with nine controls tells the operator almost
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// What a line turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// A well-formed line from the node.
    Event(Outbound),
    /// Not JSON, or JSON that is not an envelope. Kept as text, never fatal.
    Noise(String),
}

/// Reads a node's stdout, one line at a time, and keeps score.
///
/// The counting is the point. A node that prints a startup banner should keep
/// running; a node whose every line is noise is broken and must be visibly
/// broken rather than quietly producing nothing.
#[derive(Debug, Default, Clone)]
pub struct Inbox {
    /// Lines that parsed as an envelope.
    pub accepted: u64,
    /// Lines that did not.
    pub noise: u64,
    /// The first few noise lines, for the health board. Bounded: a node
    /// spewing megabytes of non-JSON must not be able to grow this without
    /// limit — an unbounded diagnostic buffer is the same defect as an
    /// unbounded log, in a process that runs for weeks.
    samples: Vec<String>,
}

/// How many noise lines are kept as examples.
const NOISE_SAMPLES: usize = 5;
/// How much of one noise line is kept. Long enough to recognise a banner or a
/// stack trace, short enough that five of them cannot bloat the board.
const NOISE_SAMPLE_LEN: usize = 200;

impl Inbox {
    /// Classify one line, updating the counters.
    pub fn read(&mut self, line: &str) -> Line {
        // A blank line is not noise. Producers that flush per record emit them
        // routinely, and counting them would make every well-behaved node look
        // half broken.
        if line.trim().is_empty() {
            return Line::Noise(String::new());
        }
        match serde_json::from_str::<Outbound>(line) {
            Ok(env) if !env.event.trim().is_empty() => {
                self.accepted += 1;
                Line::Event(env)
            }
            // Valid JSON, but not an envelope — an array, a bare number, or an
            // object with no `event`. Same treatment: it is not a point, and
            // guessing what it meant is how a stream silently changes shape.
            _ => {
                self.noise += 1;
                if self.samples.len() < NOISE_SAMPLES {
                    self.samples.push(super::truncate(line, NOISE_SAMPLE_LEN));
                }
                Line::Noise(line.to_string())
            }
        }
    }

    /// The first few noise lines, for reporting.
    pub fn samples(&self) -> &[String] {
        &self.samples
    }

    /// What the health board should say, or `None` when there is nothing to
    /// report.
    ///
    /// Says the COUNT, not just that noise happened: "3 lines" and "40,000
    /// lines" are a banner and a broken node, and an operator has to be able to
    /// tell them apart at a glance.
    pub fn complaint(&self) -> Option<String> {
        if self.noise == 0 {
            return None;
        }
        let mut s = format!(
            "{} line{} of non-JSON on stdout",
            self.noise,
            if self.noise == 1 { "" } else { "s" }
        );
        if let Some(first) = self.samples.first() {
            s.push_str(&format!(" (first: {first})"));
        }
        if self.accepted == 0 {
            s.push_str(" — and nothing has parsed at all");
        }
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The documented lines, exactly as §3 writes them.
    #[test]
    fn the_documented_wire_lines_parse() {
        let mut inbox = Inbox::default();

        let point = r#"{"event":"quote","source":"gen","data":{"measurement":"quote",
            "tags":{"symbol":"BTC-USD"},"fields":{"last":"64101.85"},"time":1785283200000000000}}"#;
        let Line::Event(e) = inbox.read(&point.replace('\n', "")) else {
            panic!("a point is an event");
        };
        assert_eq!(e.event, "quote");
        assert_eq!(e.source.as_deref(), Some("gen"));

        let err = r#"{"event":"error","source":"gen","ref":"01J8",
            "data":{"code":"invalid_params","message":"unknown venue","path":"params.venue"}}"#;
        let Line::Event(e) = inbox.read(&err.replace('\n', "")) else {
            panic!("an error is an event");
        };
        assert_eq!(e.reply_to.as_deref(), Some("01J8"), "`ref` correlates it");
        let w: WireError = serde_json::from_value(e.data).expect("a JSON-RPC error object");
        assert_eq!(w.path.as_deref(), Some("params.venue"));

        assert_eq!(inbox.noise, 0);
        assert_eq!(inbox.accepted, 2);
    }

    #[test]
    fn an_inbound_line_always_carries_an_id() {
        let ok: Inbound = serde_json::from_value(json!({
            "id":"01J8","event":"config.set","data":{"venue":"XNAS"}
        }))
        .expect("parses");
        assert_eq!(ok.id, "01J8");
        // Without an `id` an error coming back could not be attached to
        // anything, so the type will not build one.
        assert!(serde_json::from_value::<Inbound>(json!({"event":"config.set"})).is_err());
    }

    /// A banner on startup must not take the node down.
    #[test]
    fn non_json_is_counted_and_survivable() {
        let mut inbox = Inbox::default();
        assert!(matches!(
            inbox.read("gen.py v1.2 — seed 42"),
            Line::Noise(_)
        ));
        assert!(matches!(
            inbox.read("Traceback (most recent call last):"),
            Line::Noise(_)
        ));
        let Line::Event(_) = inbox.read(r#"{"event":"quote","data":{}}"#) else {
            panic!("the node keeps running and its next line is read normally");
        };
        assert_eq!((inbox.accepted, inbox.noise), (1, 2));

        let c = inbox.complaint().expect("something to report");
        assert!(
            c.contains('2'),
            "the COUNT is what tells a banner from a broken node: {c}"
        );
        assert!(c.contains("gen.py"), "with an example: {c}");
        assert!(
            !c.contains("nothing has parsed"),
            "something did parse: {c}"
        );
    }

    /// The case that must be loud: nothing at all is getting through.
    #[test]
    fn a_node_that_never_parses_says_so() {
        let mut inbox = Inbox::default();
        for _ in 0..3 {
            inbox.read("not json");
        }
        let c = inbox.complaint().expect("a complaint");
        assert!(
            c.contains("nothing has parsed at all"),
            "a node producing only noise looks identical to an idle one otherwise: {c}"
        );
    }

    /// Diagnostics are bounded. This process runs for weeks.
    #[test]
    fn noise_samples_are_bounded_in_count_and_length() {
        let mut inbox = Inbox::default();
        for i in 0..1000 {
            inbox.read(&format!("{i} {}", "x".repeat(10_000)));
        }
        assert_eq!(inbox.noise, 1000, "every one is counted");
        assert!(
            inbox.samples().len() <= NOISE_SAMPLES,
            "but not every one is kept"
        );
        for s in inbox.samples() {
            assert!(
                s.chars().count() <= NOISE_SAMPLE_LEN + 1,
                "each is truncated"
            );
        }
    }

    /// A blank line is not a complaint — producers that flush per record emit
    /// them routinely, and counting them makes every good node look broken.
    #[test]
    fn a_blank_line_is_not_noise() {
        let mut inbox = Inbox::default();
        inbox.read("");
        inbox.read("   \t ");
        assert_eq!((inbox.accepted, inbox.noise), (0, 0));
        assert_eq!(inbox.complaint(), None);
    }

    /// Valid JSON that is not an envelope is still not a point.
    #[test]
    fn json_that_is_not_an_envelope_is_noise() {
        let mut inbox = Inbox::default();
        for line in [
            "[1,2,3]",
            "42",
            "\"hello\"",
            r#"{"measurement":"quote"}"#,
            r#"{"event":"  "}"#,
        ] {
            assert!(
                matches!(inbox.read(line), Line::Noise(_)),
                "`{line}` has no event name, and guessing what it meant is how a \
                 stream silently changes shape"
            );
        }
        assert_eq!(inbox.noise, 5);
    }

    /// The money path is an enforcement point, not a promise.
    #[test]
    fn the_guarded_namespace_matches_segments_not_substrings() {
        for m in [
            "order",
            "order.place",
            "fill",
            "position_size",
            "kill-switch",
        ] {
            assert!(is_guarded(m), "`{m}` is inside the money path");
        }
        for m in ["quote", "orderbook_depth", "reorder", "positions_chart"] {
            assert!(
                !is_guarded(m),
                "`{m}` is ordinary — refusing it would push authors into renaming \
                 around the guard, which is how a guard stops being obeyed"
            );
        }
        // `orderbook_depth` splits to `orderbook`, not `order`.
        assert!(!is_guarded("orderbook_depth"));
    }

    #[test]
    fn the_reserved_event_names_are_the_documented_three() {
        assert_eq!(RESERVED_EVENTS, &["schema", "error", "log"]);
    }

    /// **The reserved list and the dispatch agree, in both directions.**
    ///
    /// Two statements of one fact: `RESERVED_EVENTS` says which names are
    /// reserved and `classify` says what each does. A name added to one and not
    /// the other is exactly the drift that would let a node validate clean and
    /// then behave differently when the manager ran it.
    #[test]
    fn the_reserved_names_and_their_meanings_agree() {
        for name in RESERVED_EVENTS {
            assert_ne!(
                classify(name),
                Class::Point,
                "`{name}` is reserved but dispatches as an ordinary point"
            );
        }
        // And nothing else is reserved. A node's own vocabulary is its own.
        for name in ["tick", "story", "bar.close", "schema.v2", "logs", ""] {
            assert_eq!(
                classify(name),
                Class::Point,
                "`{name}` is not reserved and must be a point"
            );
        }
        assert_eq!(classify("schema"), Class::Schema);
        assert_eq!(classify("error"), Class::Error);
        assert_eq!(classify("log"), Class::Log);
    }
}
