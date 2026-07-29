//! Nodes: what the console talks to, and the language it talks in.
//!
//! A **node** is a process that speaks JSONL on stdio. Its first line is a
//! [`Schema`] declaring its tags, fields, params and actions; after that it
//! emits [`Point`]s. There is one node type with a termination policy rather
//! than two shapes with parallel plumbing — a *task* and a *service* both
//! stream in and out, and the only difference is what exiting means: for a task
//! it is the result, for a service it is a fault to retry.
//!
//! The console itself is a node. Same contract — it declares a schema,
//! registers under a name, answers health checks, emits points and accepts
//! actions — but its transport is in-process, because it cannot be a
//! subprocess of itself. See `docs/planning/console-plugins.md` §2.
//!
//! # What is here, and what is not
//!
//! This module is the types, the line format, the bus, and — since the service
//! manager landed — the process supervision that fills it. What is still absent
//! is the UI: nothing here draws.
//!
//! Everything except [`manager`] is inert and stays that way: it holds no state
//! between lines and spawns nothing, so every rule in it is testable without a
//! subprocess or a terminal. That is the seam the old data layer never had, and
//! it is why the manager could be built against rules that were already proven.
//!
//! - [`bus`] — shared state on a clock: last-per-series plus a bounded log
//!   with cursors. No subscriber queues.
//! - [`config`] — a node's stored answers to its own declared params, with the
//!   manifest as their schema.
//! - [`manager`] — the service manager: runs registered nodes and streams what
//!   they say onto the [`bus`]. `task-manager.md` build steps 1–3.
//! - [`point`] — the point model, the derived row key, exact decimals.
//! - [`registry`] — what nodes exist, how to start them, and whether they are
//!   wanted. One file per node.
//! - [`schema`] — the two closed type vocabularies, coercion, derived views.
//! - [`wire`] — the JSONL envelopes, the reserved and guarded names, and the
//!   not-JSON counting rule.
//! - [`validate`] — `quantui validate`, which checks a node against all of the
//!   above and says which line and which field. The contract used to be prose,
//!   and the only way to find out you had broken it was an empty pane.

pub mod bus;
pub mod config;
pub mod manager;
pub mod point;
pub mod registry;
pub mod schema;
pub mod validate;
pub mod wire;

pub use bus::{Bus, Cursor, Topic};
pub use config::NodeConfig;
pub use manager::{Manager, State, Status};
pub use point::{Decimal, FieldValue, Point};
pub use registry::{Entry, Kind};
pub use schema::{ActionSpec, FieldSpec, FieldType, ParamSpec, ParamType, Schema, View};
pub use wire::{Inbound, Inbox, Line, Outbound, WireError};

/// Cut `s` to `max` characters, marking it when anything was dropped.
///
/// Counted in CHARACTERS and cut on a character boundary: slicing a `&str` by
/// bytes panics mid-codepoint, and this runs over input from a process the
/// console did not write. Node output is exactly where a stray multi-byte
/// character arrives.
///
/// This is the diagnostic-truncation rule, not the display one — the console's
/// drawing code measures in terminal COLUMNS (`console::text`), because a wide
/// glyph is one character and two columns. Do not swap one for the other.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().nth(max).is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_is_by_character_and_marks_what_it_cut() {
        assert_eq!(truncate("hello", 10), "hello", "short enough is untouched");
        assert_eq!(truncate("hello", 3), "hel…");
        assert_eq!(
            truncate("hello", 5),
            "hello",
            "exactly the limit is not marked"
        );
        // Multi-byte input must not panic or split a codepoint — node output is
        // exactly where this arrives.
        assert_eq!(truncate("比特币交易", 2), "比特…");
        assert_eq!(truncate("héllo", 2), "hé…");
    }
}
