//! **The things a pane can BE, and the substrate they are built on.**
//!
//! `kind` is the one list of what may be placed — read from
//! `<config>/console/widgets.toml`, so the catalogue is the operator's and only
//! the RENDERERS are compiled in. `grid` is the interaction substrate anything
//! tabular inherits (cursor, search, visual select, edit mode); `table` is the
//! shape the data itself takes; `action` is what `Enter` offers on a row and
//! `activity` is the record of what a pane's source has been doing.
//!
//! **There is no config widget.** A pane's settings are a config FILE — the
//! catalogue in `widgets.toml`, a node's answers in `<config>/console/nodes/
//! <name>.toml`. An in-console editor over the same values was deleted along
//! with the SQLite store behind it: two ways to write one setting, one of them
//! in a database an operator cannot open in an editor or put in version
//! control. `feed` still binds a pane to a topic from inside the console
//! (`Enter` on an unbound pane), because that is a two-keypress gesture rather
//! than a configuration.
//!
//! One substrate rather than a widget per kind, deliberately: every tabular
//! pane that hand-rolled its own cursor was a pane whose keys drifted from the
//! others'.

pub mod action;
pub mod activity;
pub mod feed;
pub mod form;
pub mod grid;
pub mod kind;
pub mod rowmenu;
pub mod table;
