//! `quant console` — the i3-style tiling operator console, on ratatui.
//!
//! **Four groups, in dependency order.** Each may use the ones above it and
//! none of the ones below:
//!
//! | Group | Holds | Answers |
//! |---|---|---|
//! | [`paint`] | `row`, `theme`, `text`, `ui` | what drawing is made OF |
//! | [`input`] | `trie`, `command`, `complete`, `middleware` | what a keystroke MEANS |
//! | [`widget`] | `kind`, `grid`, `table`, `action`, `activity`, `config` | what a pane can BE |
//! | [`layout`] | `tile`, `render`, `chrome`, `persist`, `tiling` | what is on screen, WHERE |
//!
//! Plus three that cross all of them: [`config`] (where the operator's files
//! live), [`settings`] (what they say), [`perf`] (frame counters).
//!
//! **Two modules are called `config`** and they are not the same thing.
//! [`widget::config`] is the editor for ONE pane's settings — the panel
//! `Alt-c` opens. This module's own [`config`] is the operator's files on
//! disk, `settings.toml` and its siblings, which belong to no pane. The
//! folder is what tells them apart at a glance, which is the argument for
//! the folders: `widget::config` needs no suffix to say what it configures.
//!
//! The entry point is [`layout::tiling::run`]. The order is the real
//! constraint, not the folders: `paint` cannot know what a pane is, `tile`
//! cannot draw, and `render` cannot mutate the tree — so a layout verb is
//! testable without a terminal and a drawing bug cannot corrupt the layout.
//!
//! They were 22 modules in one flat directory until the grouping, which said
//! nothing about which of them could see which. A second, silently disagreeing
//! copy of the tab mnemonics lived a thousand lines from the first.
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

pub mod config;
pub mod input;
pub mod layout;
pub mod paint;
pub mod perf;
pub mod settings;
pub mod widget;
