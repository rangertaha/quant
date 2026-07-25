//! `quant console` — the i3-style tiling operator console, on ratatui.
//!
//! Composition, in dependency order: `theme` (semantic color tokens), `tile`
//! (the container tree + verbs), `trie` (the sequence-trie keymap), `widget`
//! (the schema-fed widgets), `render` (the pure render walk), `fetch` (the
//! async data layer), and `tiling` (the app: dispatch + live loop, the entry
//! point [`tiling::run`]). Layout persists locally via `persist`; `data` is
//! the shared authenticated HTTP client.

pub mod command;
pub mod config_modal;
pub mod data;
pub mod fetch;
pub mod grid;
pub mod persist;
pub mod render;
pub mod script;
pub mod settings;
pub mod theme;
pub mod tile;
pub mod tiling;
pub mod trie;
pub mod ui;
pub mod widget;
