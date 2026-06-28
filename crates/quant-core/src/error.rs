//! The crate-wide error type.
//!
//! TEACHES (Rust): idiomatic error handling. Instead of throwing exceptions,
//! Rust functions return [`Result<T, E>`]. We define one `enum Error` for the
//! domain and a type alias `Result<T>` so signatures read `-> Result<Candle>`.
//! `thiserror`'s `#[derive(Error)]` generates the `Display`/`std::error::Error`
//! boilerplate, and `#[from]` lets `?` auto-convert other errors into ours.

use thiserror::Error;

/// Everything that can go wrong in the domain layer.
#[derive(Debug, Error)]
pub enum Error {
    /// A stub that has not been implemented yet (used heavily during scaffolding).
    #[error("not implemented: {0}")]
    NotImplemented(&'static str),

    /// Caller passed something invalid (bad symbol, negative size, ...).
    #[error("invalid input: {0}")]
    Invalid(String),

    /// A venue/broker rejected a request.
    #[error("venue error: {0}")]
    Venue(String),

    /// Anything else, carried as an `anyhow` error for convenience.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Shorthand so domain signatures stay short: `fn f() -> Result<T>`.
pub type Result<T> = std::result::Result<T, Error>;
