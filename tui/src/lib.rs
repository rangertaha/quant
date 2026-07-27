//! `quant-tui` — the operator console, as a library.
//!
//! A client, not an engine. It reads and writes through the control plane of a
//! running `quant serve`, or reads a database or stream directly through a data
//! source ([`console::source`]); nothing here can open the catalogue, the event
//! store, or the auth database, because the crate that knows how to do those
//! things is not a dependency (see Cargo.toml).
//!
//! **Why a library at all**, for a crate whose product is two binaries: without
//! one, `dead_code` cannot see `#[cfg(test)]` usage. Every item a module exposes
//! and only its own tests exercise reads as dead, which forces blanket
//! `allow(dead_code)` markers — and a blanket allow is a place a genuinely
//! unused item can hide. As a library, the public surface is public and the
//! lint means what it says again. It also makes `cargo test -p quant-tui --lib`
//! work, so a filtered test run no longer has to name a binary target.
//!
//! The binaries are thin: `quantui` parses arguments and calls
//! [`console::tiling::run`]; `quantui-mock` is a development server that shares
//! none of this and stays entirely binary-local.

pub mod client;
pub mod console;
pub mod term;
