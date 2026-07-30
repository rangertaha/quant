//! **The things a pane can BE, and the substrate they are built on.**
//!
//! `kind` is the one list of what may be placed; `grid` is the interaction
//! substrate anything tabular inherits (cursor, search, visual select, edit
//! mode); `table` is the shape the data itself takes; `action` is what `Enter`
//! offers on a row and `activity` is the record of what a pane's source has
//! been doing. `config` is the editor over all of it.
//!
//! `store` is which widgets are CONFIGURED — a SQLite file the `config` widget
//! writes and the `add widget` picker reads, replacing `kind`'s compiled-in
//! list so an operator can add one and turn one off.
//!
//! One substrate rather than a widget per kind, deliberately: every tabular
//! pane that hand-rolled its own cursor was a pane whose keys drifted from the
//! others'.

pub mod action;
pub mod activity;
pub mod config;
pub mod feed;
pub mod form;
pub mod grid;
pub mod kind;
pub mod rowmenu;
pub mod store;
pub mod table;
