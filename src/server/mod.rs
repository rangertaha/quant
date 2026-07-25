//! The control plane: an HTTP API over the surviving stores.
//!
//! Rebuilt rather than pruned. The previous router was 5,101 lines serving ~50
//! routes, most of them for subsystems that no longer exist, with auth
//! middleware threaded through every one. Editing around 4,700 lines of
//! scaffolding to keep 400 is worse than writing the 400.

pub mod api;
pub mod plugins;
pub mod token;
