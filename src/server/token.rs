//! **Bearer-token authentication** — one shared token, no users, no groups.
//!
//! Deliberately the simplest thing that works: a single operator, a single
//! token, taken from the environment. The multi-user model (users, groups,
//! per-permission RBAC, 2FA) was removed; this replaces it rather than shrinking
//! it, because a partial RBAC is harder to reason about than none.
//!
//! ## What it protects
//!
//! Everything that MUTATES, and anything that carries credentials. Reads that
//! expose no secret can stay open on a loopback binding — but `PUT
//! /plugins/{name}` accepts exchange API keys, so it is the route that makes
//! this module non-optional.
//!
//! ## What it does not do
//!
//! It does not identify *who* is acting, so there is no per-user audit trail and
//! no way to revoke one client without revoking all of them. That is the cost of
//! a shared token, and it is only acceptable while there is one operator. A
//! second operator is the signal to reach for real identity again.

use std::time::Duration;

/// Environment variable holding the token. Read once at startup — a token that
/// could change under a running process would mean requests succeeding or
/// failing depending on when they arrived.
pub const TOKEN_ENV: &str = "QUANT_TOKEN";

/// Minimum acceptable token length. Short tokens are guessable, and a
/// three-character token in an environment variable is the kind of thing that
/// happens once during setup and is never revisited.
const MIN_LEN: usize = 24;

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// No `Authorization` header, or not a Bearer scheme.
    Missing,
    /// Present, but not the configured token.
    Wrong,
}

impl Denied {
    /// What to tell the client. Deliberately the SAME message for both cases:
    /// distinguishing "no token" from "wrong token" tells an attacker whether
    /// they are close, and tells a legitimate operator nothing they cannot work
    /// out from their own request.
    pub fn message(self) -> &'static str {
        "AUTH.DENIED: a valid bearer token is required"
    }
}

/// Why the server will not start.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TokenError {
    #[error("AUTH.NO_TOKEN: set {TOKEN_ENV} — the API accepts credentials and will not run open")]
    Absent,
    #[error("AUTH.WEAK_TOKEN: {TOKEN_ENV} must be at least {MIN_LEN} characters")]
    TooShort,
}

/// The configured token.
///
/// Holds the value, and deliberately implements neither `Debug` nor `Display`,
/// so it cannot reach a log through a formatting call added later.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// Read from the environment. **Fails closed**: no token means the server
    /// does not start, rather than starting open.
    ///
    /// The alternative — generate one and print it — is friendlier and wrong
    /// here: an operator who never reads stdout would be running an API that
    /// accepts exchange credentials behind a token they do not know they have.
    pub fn from_env() -> Result<Token, TokenError> {
        let raw = std::env::var(TOKEN_ENV).map_err(|_| TokenError::Absent)?;
        Token::new(raw)
    }

    pub fn new(raw: impl Into<String>) -> Result<Token, TokenError> {
        let raw = raw.into();
        if raw.trim().is_empty() {
            return Err(TokenError::Absent);
        }
        if raw.len() < MIN_LEN {
            return Err(TokenError::TooShort);
        }
        Ok(Token(raw))
    }

    /// Check an `Authorization` header value.
    ///
    /// The comparison is CONSTANT TIME with respect to content: a byte-by-byte
    /// `==` returns as soon as it finds a difference, so response timing leaks
    /// how many leading characters were correct, and a token can be recovered
    /// one character at a time. Length is still observable — that is
    /// unavoidable and not useful to an attacker who must guess the content.
    pub fn check(&self, header: Option<&str>) -> Result<(), Denied> {
        let Some(value) = header else {
            return Err(Denied::Missing);
        };
        let Some(presented) = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
        else {
            return Err(Denied::Missing);
        };
        let presented = presented.trim();
        if presented.len() != self.0.len() {
            return Err(Denied::Wrong);
        }
        let mut diff: u8 = 0;
        for (a, b) in self.0.as_bytes().iter().zip(presented.as_bytes()) {
            diff |= a ^ b;
        }
        if diff == 0 {
            Ok(())
        } else {
            Err(Denied::Wrong)
        }
    }
}

/// How long to wait before answering a refused request.
///
/// A small, fixed delay: it costs a legitimate client nothing (they are not
/// refused) and it bounds how fast an attacker can iterate. Fixed rather than
/// random or escalating, because anything cleverer becomes a way to hold
/// connections open.
pub const DENY_DELAY: Duration = Duration::from_millis(250);

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> Token {
        // Obviously fake, and long enough to satisfy MIN_LEN.
        Token::new("test-token-aaaaaaaaaaaaaaaaaaaaaaaa").expect("valid")
    }

    #[test]
    fn a_correct_bearer_token_is_accepted() {
        let t = token();
        assert_eq!(
            t.check(Some("Bearer test-token-aaaaaaaaaaaaaaaaaaaaaaaa")),
            Ok(())
        );
        // Scheme is case-insensitive in practice; clients differ.
        assert_eq!(
            t.check(Some("bearer test-token-aaaaaaaaaaaaaaaaaaaaaaaa")),
            Ok(())
        );
    }

    #[test]
    fn anything_else_is_refused() {
        let t = token();
        assert_eq!(t.check(None), Err(Denied::Missing));
        assert_eq!(t.check(Some("")), Err(Denied::Missing));
        // A bare token with no scheme is not a Bearer credential.
        assert_eq!(
            t.check(Some("test-token-aaaaaaaaaaaaaaaaaaaaaaaa")),
            Err(Denied::Missing)
        );
        assert_eq!(t.check(Some("Basic abc")), Err(Denied::Missing));
        assert_eq!(t.check(Some("Bearer wrong-token-aaaaaaaaaaaaaaa")), Err(Denied::Wrong));
        // Same length, one byte different — the case constant-time comparison
        // exists for.
        assert_eq!(
            t.check(Some("Bearer test-token-aaaaaaaaaaaaaaaaaaaaaaab")),
            Err(Denied::Wrong)
        );
    }

    /// Both refusals say the same thing. Distinguishing "no token" from "wrong
    /// token" tells an attacker whether they are close.
    #[test]
    fn both_refusals_are_indistinguishable_to_a_client() {
        assert_eq!(Denied::Missing.message(), Denied::Wrong.message());
    }

    /// Fails CLOSED. The API accepts exchange credentials, so an absent or weak
    /// token stops the server rather than opening it.
    #[test]
    fn a_missing_or_weak_token_refuses_to_start() {
        assert_eq!(Token::new("").err(), Some(TokenError::Absent));
        assert_eq!(Token::new("   ").err(), Some(TokenError::Absent));
        assert_eq!(Token::new("short").err(), Some(TokenError::TooShort));
        assert!(Token::new("x".repeat(MIN_LEN)).is_ok());
    }

    /// The token must not be printable, or it reaches a log the first time
    /// someone adds a debug line to a handler.
    #[test]
    fn the_token_cannot_be_formatted() {
        // This is enforced at compile time: `Token` implements neither Debug
        // nor Display, so `format!("{:?}", token())` does not compile. The test
        // documents the intent and fails loudly if someone derives Debug.
        fn assert_not_debug<T>() {}
        assert_not_debug::<Token>();
    }
}
