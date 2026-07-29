//! **What a data source has been DOING** — a small per-source ring of
//! timestamped lines.
//!
//! # Nothing fills this today, and nothing draws it
//!
//! Read that first, because otherwise the next reader goes looking for the
//! producer. The data layer that wrote these lines is deleted, the pane that
//! drew them is deleted, and the field that held a [`Log`] on the app was
//! removed with them. What is here is the ring and its folding rule, kept
//! because the problem it solves comes back the moment a source does — see
//! `docs/planning/console-plugins.md`, where a node's health is explicitly
//! three signals over time and not one current state.
//!
//! # The problem it solves
//!
//! The console could say what a source was right now and nothing about how it
//! got there. A source's view carried one `state` and one `error`, and each
//! update overwrote: retry 3's message replaced retry 2's, a recovery erased
//! the failure that preceded it, and the operator watching a query that worked
//! every other poll saw a pane that was empty, then full, then empty, with no
//! record anywhere of which.
//!
//! Route errors had it worse — one slot on the fetcher, drained to the status
//! line, where the next message overwrote it.
//!
//! So this keeps the last few lines PER SOURCE, to be drawn beside the thing
//! that produced them: you write a query above and read what came back below.
//!
//! **Timestamps are formatted by the CALLER**, exactly as `chrome::Status`
//! takes its clock as a `String`. Nothing here calls `now()`, so a test hands it
//! `"14:03:11"` and asserts a frame, and there is no clock to fake.

use std::collections::BTreeMap;

use super::super::paint::theme::Severity;

/// How many lines are kept per source.
///
/// A log, not a history: it answers "what just happened to this source", and a
/// pane tall enough to show more than this is rare. Bounded because a source
/// polling every second would otherwise grow without limit for as long as the
/// console runs.
pub const KEEP: usize = 50;

/// What a line is ABOUT, which is what decides whether a new one folds into the
/// last or pushes below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The running row count. There is only ever one of these at the live end —
    /// it updates in place, because "128 rows" then "256 rows" is one fact
    /// changing, not two events.
    Rows,
    /// A lifecycle transition: starting, running, stopped.
    State,
    /// A failure, with the driver's own message.
    Error,
    /// Something the DRIVER said — a per-statement timing, a database's own
    /// diagnostic. Never folds on kind alone: two statements that took
    /// different times are two facts, not one changing.
    Said,
}

/// One line: when, how bad, what about, and what it said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Wall clock, formatted where it was taken.
    pub at: String,
    pub severity: Severity,
    pub kind: Kind,
    pub text: String,
    /// How many times running this same line has been recorded.
    ///
    /// A source failing every second for a minute is ONE line reading `×60`,
    /// not sixty lines that push everything else out of a fifty-line ring —
    /// which is the failure mode that makes a log useless exactly when it
    /// matters, because the error that explains the others has already scrolled
    /// away.
    pub times: u32,
}

impl Line {
    /// The line as the editor draws it: `14:03:11  ok    128 rows` — with a
    /// `×N` suffix once it has repeated.
    pub fn text(&self) -> String {
        if self.times > 1 {
            format!("{}  ×{}", self.text, self.times)
        } else {
            self.text.clone()
        }
    }
}

/// The per-source ring.
#[derive(Debug, Default, Clone)]
pub struct Log {
    /// A `Vec` rather than a `VecDeque`, deliberately.
    ///
    /// The deque's `as_slices().0` is only the FIRST contiguous run, which is
    /// the whole ring right up until it wraps and then silently a fraction of
    /// it — `lines()` returned 28 of 50 and nothing said so. At fifty entries
    /// the front-removal a `Vec` costs is not measurable, and the slice it
    /// hands back is the whole log by construction rather than by remembering
    /// to re-contiguate.
    per: BTreeMap<String, Vec<Line>>,
    /// How many times anything has been recorded, ever.
    ///
    /// A monotonic counter, because "has something new arrived" cannot be
    /// answered by the LENGTH of a bounded ring. The RESPONSE pane followed on
    /// `lines().len() != seen`, which is true until the log saturates at
    /// [`KEEP`] and false for the rest of the session — so after fifty entries
    /// the pane stopped following new responses entirely, and drained front
    /// entries shifted content up under a frozen offset so the view drifted
    /// backwards as answers arrived.
    ///
    /// Counts FOLDS too: a repeat updates the newest line in place, which is a
    /// new answer even though nothing was pushed.
    revision: u64,
}

impl Log {
    /// Record `text` against `source`, folding it into the newest line when it
    /// is the same event rather than pushing a duplicate.
    ///
    /// The folding rule, which is the whole design:
    ///
    /// * [`Kind::Rows`] folds on KIND alone — the count is one fact whose value
    ///   changes, so the line's text is replaced and its time moved on.
    /// * Everything else folds only on an identical message, and counts the
    ///   repeat in [`Line::times`].
    ///
    /// Either way the fold applies to the NEWEST line only. A row count after
    /// an error starts a fresh line, so the error stays visible above it.
    pub fn record(&mut self, source: &str, at: &str, severity: Severity, kind: Kind, text: String) {
        self.revision = self.revision.wrapping_add(1);
        let lines = self.per.entry(source.to_string()).or_default();
        if let Some(last) = lines.last_mut() {
            let folds = last.kind == kind && (kind == Kind::Rows || last.text == text);
            if folds {
                last.at = at.to_string();
                last.severity = severity;
                if kind == Kind::Rows {
                    last.text = text;
                } else {
                    last.times = last.times.saturating_add(1);
                }
                return;
            }
        }
        lines.push(Line {
            at: at.to_string(),
            severity,
            kind,
            text,
            times: 1,
        });
        if lines.len() > KEEP {
            lines.drain(..lines.len() - KEEP);
        }
    }

    /// This source's lines, oldest first. Empty for a source that has done
    /// nothing yet — or that does not exist, which reads the same and is the
    /// honest answer either way.
    pub fn lines(&self, source: &str) -> &[Line] {
        self.per.get(source).map(Vec::as_slice).unwrap_or(&[])
    }

    /// How many times anything has been recorded — see [`Log::revision`]. The
    /// answer to "is there something new to show", where a length is not.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Drop every source not in `live`.
    ///
    /// A source removed from the config stops being reported, and its log would
    /// otherwise sit in memory for the rest of the session describing something
    /// that no longer runs.
    pub fn retain(&mut self, live: &[String]) {
        self.per.retain(|name, _| live.iter().any(|l| l == name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_count_updates_in_place_rather_than_pushing_a_line_per_poll() {
        let mut log = Log::default();
        for (at, n) in [("14:03:01", 12), ("14:03:02", 24), ("14:03:03", 36)] {
            log.record("orders", at, Severity::Ok, Kind::Rows, format!("{n} rows"));
        }
        let lines = log.lines("orders");
        assert_eq!(lines.len(), 1, "three polls are one fact: {lines:?}");
        assert_eq!(lines[0].text, "36 rows", "showing the latest count");
        assert_eq!(lines[0].at, "14:03:03", "and the latest time");
        assert_eq!(lines[0].times, 1, "a changing count is not a repeat");
    }

    #[test]
    fn a_repeated_error_is_counted_not_repeated() {
        let mut log = Log::default();
        for at in ["14:03:01", "14:03:02", "14:03:03"] {
            log.record(
                "orders",
                at,
                Severity::Error,
                Kind::Error,
                "no such table: orders".into(),
            );
        }
        let lines = log.lines("orders");
        assert_eq!(lines.len(), 1, "one line: {lines:?}");
        assert_eq!(lines[0].times, 3);
        assert_eq!(lines[0].text(), "no such table: orders  ×3");
    }

    /// The point of folding on the NEWEST line only: a source that recovers
    /// must not have its failure quietly absorbed into the rows line above it.
    #[test]
    fn rows_after_an_error_start_a_new_line_and_leave_the_error_standing() {
        let mut log = Log::default();
        log.record(
            "orders",
            "14:03:01",
            Severity::Ok,
            Kind::Rows,
            "12 rows".into(),
        );
        log.record(
            "orders",
            "14:03:02",
            Severity::Error,
            Kind::Error,
            "connection reset".into(),
        );
        log.record(
            "orders",
            "14:03:03",
            Severity::Ok,
            Kind::Rows,
            "12 rows".into(),
        );

        let lines = log.lines("orders");
        assert_eq!(lines.len(), 3, "the error is still there: {lines:?}");
        assert_eq!(lines[1].text, "connection reset");
        assert_eq!(lines[1].severity, Severity::Error);
    }

    #[test]
    fn a_flapping_source_cannot_push_the_ring_past_its_cap() {
        let mut log = Log::default();
        // Alternating so nothing folds — the worst case for the bound.
        for i in 0..KEEP * 3 {
            log.record(
                "orders",
                "14:03:01",
                Severity::Warn,
                Kind::State,
                format!("attempt {i}"),
            );
        }
        let lines = log.lines("orders");
        assert_eq!(lines.len(), KEEP, "bounded");
        assert_eq!(
            lines[KEEP - 1].text,
            format!("attempt {}", KEEP * 3 - 1),
            "and it is the NEWEST that survive"
        );
    }

    #[test]
    fn a_source_that_stops_being_configured_stops_costing_memory() {
        let mut log = Log::default();
        log.record(
            "orders",
            "14:03:01",
            Severity::Ok,
            Kind::Rows,
            "1 row".into(),
        );
        log.record(
            "fills",
            "14:03:01",
            Severity::Ok,
            Kind::Rows,
            "1 row".into(),
        );
        log.retain(&["orders".to_string()]);
        assert_eq!(log.lines("orders").len(), 1);
        assert!(log.lines("fills").is_empty(), "dropped with its source");
    }

    #[test]
    fn a_source_with_no_history_reads_as_empty_rather_than_panicking() {
        let log = Log::default();
        assert!(log.lines("never-heard-of-it").is_empty());
    }
}
