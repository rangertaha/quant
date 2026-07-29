//! **The window manager: what is on screen, where, and what the keys do to it.**
//!
//! `tile` is i3's container tree as pure data and algebra — splits, floats,
//! workspaces, and the verbs over them, with no drawing and no I/O. `render`
//! walks that tree to a frame as a pure function of it. `chrome` draws what
//! surrounds the tree: the status bar and the `:` line. `persist` is the tree
//! to and from `tree.json`, and `tiling` is the app that owns all of it —
//! event dispatch, the overlays, and the live loop.
//!
//! The split that matters is tree-from-drawing: a layout verb is testable
//! without a terminal because `tile` cannot draw, and a drawing bug cannot
//! corrupt the tree because `render` cannot mutate.

pub mod chrome;
pub mod persist;
pub mod render;
pub mod tile;
pub mod tiling;
