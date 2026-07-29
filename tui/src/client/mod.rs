//! What the console needs from the server, and nothing more.
//!
//! The console is a client: it reads and writes over HTTP and holds no engine
//! state. This module is the whole of its contact with the rest of the system —
//! the error vocabulary ([`error`]), the severity policy attached to it
//! ([`status`]), where files live on disk ([`paths`]), and how a connection is
//! built ([`net`]). Four leaf modules, and nothing else.
//!
//! These are deliberately COPIES of the corresponding `quant` modules rather
//! than a dependency on that crate. Depending on `quant` would drag DataFusion,
//! Arrow, Parquet and SurrealDB into a terminal UI's build for the sake of four
//! leaf modules, and would let `crate::` reach the catalogue and the auth store
//! from a screen-drawing routine. The cost is that a copy can drift from its
//! original: the wire format is the contract, and nothing in the build graph
//! checks that these still agree with the server's — a human diff is what keeps
//! them honest, which is why they are kept faithful rather than pruned.

// These modules are kept as faithful copies of their `quant` counterparts, so
// most of each is unused here: the console raises a handful of the error
// variants and builds one connection profile. Pruning each to exactly today's
// usage would make them impossible to diff against the originals — which is the
// only thing keeping the copies honest — and would mean re-adding a variant
// every time a screen grows. The dead weight is types and match arms, not code
// that runs.
#![allow(dead_code)]

pub mod error;
pub mod net;
pub mod paths;
pub mod status;

pub use error::{Error, Result};
pub use status::{severity_of, Severity};
