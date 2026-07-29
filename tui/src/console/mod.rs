//! `quant console` — the i3-style tiling operator console, on ratatui.
//!
//! Composition, in dependency order: `theme` (semantic color tokens), `kind`
//! (the one list of placeable pane kinds), `tile` (the container tree + verbs),
//! `trie` (the sequence-trie keymap), `grid` (the table engine), `render` (the
//! pure render walk), and `tiling` (the app: dispatch + live loop, the entry
//! point [`tiling::run`]). Layout persists locally via `persist`.
//!
//! **The data layer is being replaced** — see
//! `docs/planning/console-plugins.md`. The old one (route polling into a
//! `Snapshot`, per-kind widgets, driver-per-source, a hand-written config
//! editor) has been deleted rather than migrated; what remains here is the
//! window manager, the drawing, and the interaction substrate it will sit on.

use crate::client::Error;

/// Wrap a terminal/IO failure as a console error.
///
/// Lived in the plugin console until that was removed; the console is the only
/// caller now, so it lives here.
pub(crate) fn oops(e: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("console: {e}"))
}

pub mod action;
pub mod activity;
pub mod chrome;
pub mod command;
pub mod complete;
pub mod config;
pub mod grid;
pub mod kind;
pub mod middleware;
pub mod perf;
pub mod persist;
pub mod render;
pub mod row;
pub mod settings;
pub mod table;
pub mod text;
pub mod theme;
pub mod tile;
pub mod tiling;
pub mod trie;
pub mod ui;
