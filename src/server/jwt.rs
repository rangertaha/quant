//! JWT session tokens for the multi-user control plane.
//!
//! A user exchanges their secret at login for a short-lived **JWT** (HS256,
//! signed with a server secret from `QUANT_JWT_SECRET`). The token carries only
//! **identity + expiry** — NOT permissions — so the auth middleware resolves the
//! user's *current* permissions from the auth store on every request; a demotion
//! takes effect immediately rather than lingering in a stale claim. An `epoch`
//! claim, checked against the user's stored epoch, lets an admin revoke all of a
//! user's outstanding tokens at once (bump the epoch) despite JWT being otherwise
//! self-contained.
//!
//! HS256 (symmetric) fits a single-instance server — the signer is the verifier.
//! The signing secret is the operator's to manage (env), never in config, never
//! logged.

use chrono::{DateTime, Utc};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

use crate::core::{Error, Result};

/// The JWT claims: who (`sub`), when issued/expires, and the revocation `epoch`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Claims {
    /// Subject — the username.
    pub sub: String,
    /// Issued-at (unix seconds).
    pub iat: i64,
    /// Expiry (unix seconds) — validated on decode.
    pub exp: i64,
    /// The user's token epoch at issue time; the middleware rejects the token if
    /// the user's current epoch is higher (an admin bumped it to revoke).
    pub epoch: i64,
}

/// Issues and verifies HS256 JWTs under a server secret.
pub struct Jwt {
    encoding: EncodingKey,
    decoding: DecodingKey,
    validation: Validation,
    ttl_secs: i64,
}

impl Jwt {
    /// Build with the signing `secret` and a token time-to-live in seconds.
    pub fn new(secret: &[u8], ttl_secs: i64) -> Self {
        let mut validation = Validation::new(Algorithm::HS256);
        // `exp` is required and validated; we do not use `aud`/`iss`.
        validation.set_required_spec_claims(&["exp", "sub"]);
        Jwt {
            encoding: EncodingKey::from_secret(secret),
            decoding: DecodingKey::from_secret(secret),
            validation,
            ttl_secs,
        }
    }

    /// Build from `QUANT_JWT_SECRET` (any non-empty string). `Ok(None)` when unset
    /// — the caller then keeps JWT auth disabled (bootstrap `QUANT_TOKEN` only).
    pub fn from_env(ttl_secs: i64) -> Option<Self> {
        std::env::var("QUANT_JWT_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| Jwt::new(s.as_bytes(), ttl_secs))
    }

    /// Issue a token for `username` at revocation `epoch`, expiring `ttl_secs`
    /// after `now`. `now` is supplied (no ambient clock) so issuance is testable.
    pub fn issue(&self, username: &str, epoch: i64, now: DateTime<Utc>) -> Result<String> {
        let iat = now.timestamp();
        let claims = Claims {
            sub: username.to_string(),
            iat,
            exp: iat + self.ttl_secs,
            epoch,
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding)
            .map_err(|e| Error::Other(anyhow::anyhow!("AUTH.JWT_ENCODE: {e}")))
    }

    /// Verify a token's signature and expiry, returning its claims. A bad
    /// signature, a wrong secret, a tampered token, or an expired token all fail
    /// (never panic). The caller still checks the `epoch` against the user's
    /// current epoch and resolves permissions from the store.
    pub fn verify(&self, token: &str) -> Result<Claims> {
        decode::<Claims>(token, &self.decoding, &self.validation)
            .map(|data| data.claims)
            .map_err(|e| Error::Other(anyhow::anyhow!("AUTH.JWT_INVALID: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt() -> Jwt {
        Jwt::new(b"test-signing-secret", 3600)
    }

    #[test]
    fn issue_then_verify_round_trips_the_claims() {
        let j = jwt();
        // `verify` validates exp against the real clock, so issue near "now".
        let now = Utc::now();
        let token = j.issue("alice", 0, now).unwrap();
        let claims = j.verify(&token).unwrap();
        assert_eq!(claims.sub, "alice");
        assert_eq!(claims.epoch, 0);
        assert_eq!(claims.iat, now.timestamp());
        assert_eq!(claims.exp, claims.iat + 3600);
    }

    #[test]
    fn a_wrong_secret_fails_verification() {
        let now = Utc::now();
        let token = jwt().issue("bob", 0, now).unwrap();
        let other = Jwt::new(b"different-secret", 3600);
        assert!(other.verify(&token).is_err(), "signed by another key");
    }

    #[test]
    fn a_tampered_token_fails() {
        let now = Utc::now();
        let mut token = jwt().issue("bob", 0, now).unwrap();
        // Corrupt the last signature character.
        let last = token.pop().unwrap();
        token.push(if last == 'A' { 'B' } else { 'A' });
        assert!(jwt().verify(&token).is_err());
    }

    #[test]
    fn an_expired_token_is_rejected() {
        let j = jwt();
        // Issue two hours ago so exp (issue + 1h) is ~1h past — well beyond
        // jsonwebtoken's default 60s leeway.
        let past = Utc::now() - chrono::Duration::seconds(2 * 3600);
        let token = j.issue("carol", 0, past).unwrap();
        assert!(j.verify(&token).is_err(), "exp is in the past");
    }

    #[test]
    fn a_fresh_token_is_accepted() {
        let j = jwt();
        let token = j.issue("dave", 7, Utc::now()).unwrap();
        let claims = j.verify(&token).unwrap();
        assert_eq!(claims.sub, "dave");
        assert_eq!(claims.epoch, 7, "the revocation epoch round-trips");
    }
}
