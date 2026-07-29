//! **Turning keys and typed lines into named actions.**
//!
//! The path a keystroke takes before anything happens: `trie` resolves a key
//! SEQUENCE to an action name (vim-nested, so `Ctrl-w h` is one binding rather
//! than two), `command` is the one table of what those names may be, `complete`
//! answers what Tab offers on the `:` line, and `middleware` wraps the seam the
//! resolved action crosses.
//!
//! `keys` runs the other way: what a widget PUBLISHES about the keys it
//! answers to, as a TABLE a test can press rather than prose a test can only
//! read. See its docs for the silent drift it exists to make impossible.
//!
//! Names, not behaviour: nothing here knows what a pane is or how one is drawn.
//! `command` holding the only list of valid names is what lets a keybinding
//! file be checked against it rather than failing silently at the keypress.

pub mod command;
pub mod complete;
pub mod keys;
pub mod middleware;
pub mod trie;
