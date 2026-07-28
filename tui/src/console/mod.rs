//! `quant console` — the i3-style tiling operator console, on ratatui.
//!
//! Composition, in dependency order: `theme` (semantic color tokens), `tile`
//! (the container tree + verbs), `trie` (the sequence-trie keymap), `widget`
//! (the schema-fed widgets), `render` (the pure render walk), `fetch` (the
//! async data layer), and `tiling` (the app: dispatch + live loop, the entry
//! point [`tiling::run`]). Layout persists locally via `persist`; `data` is
//! the shared authenticated HTTP client.

use crate::client::Error;

/// Wrap a terminal/IO failure as a console error.
///
/// Lived in the plugin console until that was removed; the console is the only
/// caller now, so it lives here.
pub(crate) fn oops(e: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("console: {e}"))
}

pub mod activity;
pub mod action;
pub mod chrome;
pub mod command;
pub mod complete;
pub mod config;
pub mod config_modal;
pub mod data;
pub mod fetch;
pub mod grid;
pub mod persist;
pub mod middleware;
pub mod perf;
pub mod render;
pub mod settings;
pub mod source;
pub mod sources;
pub mod table;
pub mod text;
pub mod theme;
pub mod tile;
pub mod tiling;
pub mod trie;
pub mod ui;
pub mod widget;
