//! Kalshi API request signing (RSA-PSS over SHA-256).
//!
//! Kalshi authenticates every request — REST and the websocket upgrade — with a
//! signature over `timestamp_ms + METHOD + PATH`, sent as three headers:
//! `KALSHI-ACCESS-KEY` (the key id), `KALSHI-ACCESS-SIGNATURE` (base64
//! RSA-PSS/SHA-256), and `KALSHI-ACCESS-TIMESTAMP` (unix millis). The private
//! key is an RSA key the operator holds; only its **id** and a **signature** ever
//! leave the process — never the key itself.

use base64::Engine;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::pss::SigningKey;
use rsa::signature::{RandomizedSigner, SignatureEncoding};
use rsa::RsaPrivateKey;
use sha2::Sha256;

use crate::core::{Error, Result};

/// The header names Kalshi expects on every authenticated request.
pub const HEADER_KEY: &str = "KALSHI-ACCESS-KEY";
pub const HEADER_SIGNATURE: &str = "KALSHI-ACCESS-SIGNATURE";
pub const HEADER_TIMESTAMP: &str = "KALSHI-ACCESS-TIMESTAMP";

/// A loaded Kalshi API credential: the key id plus a ready-to-use signer.
pub struct KalshiCreds {
    key_id: String,
    signing_key: SigningKey<Sha256>,
}

impl KalshiCreds {
    /// Load from the key id and the RSA private key in PEM form. Accepts both
    /// PKCS#8 (`BEGIN PRIVATE KEY`) and PKCS#1 (`BEGIN RSA PRIVATE KEY`).
    pub fn from_pem(key_id: impl Into<String>, pem: &str) -> Result<Self> {
        let key = RsaPrivateKey::from_pkcs8_pem(pem)
            .or_else(|_| RsaPrivateKey::from_pkcs1_pem(pem))
            .map_err(|e| {
                Error::Other(anyhow::anyhow!(
                    "VENUE.AUTH_FAILED: kalshi private key is not a valid RSA PEM: {e}"
                ))
            })?;
        Ok(KalshiCreds {
            key_id: key_id.into(),
            signing_key: SigningKey::<Sha256>::new(key),
        })
    }

    /// Load from the environment: `KALSHI_API_KEY_ID` and `KALSHI_PRIVATE_KEY`
    /// (the RSA private key in PEM). Mirrors how the other authenticated feed
    /// (Massive) sources its key — a missing var fails fast and named.
    pub fn from_env() -> Result<Self> {
        let key_id = std::env::var("KALSHI_API_KEY_ID").map_err(|_| {
            Error::Other(anyhow::anyhow!(
                "VENUE.AUTH_FAILED: set KALSHI_API_KEY_ID — the Kalshi feed is authenticated"
            ))
        })?;
        let pem = std::env::var("KALSHI_PRIVATE_KEY").map_err(|_| {
            Error::Other(anyhow::anyhow!(
                "VENUE.AUTH_FAILED: set KALSHI_PRIVATE_KEY — the RSA private key in PEM"
            ))
        })?;
        Self::from_pem(key_id, &pem)
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Sign `timestamp_ms + method + path` and return the base64 signature.
    ///
    /// PSS is randomized, so the signature differs each call — it is verified by
    /// the server against the public key, not by string equality.
    pub fn sign(&self, timestamp_ms: i64, method: &str, path: &str) -> Result<String> {
        let msg = format!("{timestamp_ms}{method}{path}");
        let sig = self
            .signing_key
            .try_sign_with_rng(&mut rand::rngs::OsRng, msg.as_bytes())
            .map_err(|e| Error::Other(anyhow::anyhow!("VENUE.AUTH_FAILED: kalshi sign: {e}")))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()))
    }

    /// The three auth headers for a request, as `(name, value)` pairs.
    pub fn headers(&self, timestamp_ms: i64, method: &str, path: &str) -> Result<[(&'static str, String); 3]> {
        let signature = self.sign(timestamp_ms, method, path)?;
        Ok([
            (HEADER_KEY, self.key_id.clone()),
            (HEADER_SIGNATURE, signature),
            (HEADER_TIMESTAMP, timestamp_ms.to_string()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs8::{EncodePrivateKey, LineEnding};
    use rsa::pss::VerifyingKey;
    use rsa::signature::Verifier;
    use rsa::RsaPublicKey;

    /// Generate a key, load it from its own PEM, sign, and prove the signature
    /// verifies against the public key over the exact signed message. This is
    /// the whole auth contract, minus the socket.
    #[test]
    fn a_signature_verifies_against_the_public_key() {
        let mut rng = rand::rngs::OsRng;
        let key = RsaPrivateKey::new(&mut rng, 2048).expect("keygen");
        let public = RsaPublicKey::from(&key);
        let pem = key.to_pkcs8_pem(LineEnding::LF).expect("pem");

        let creds = KalshiCreds::from_pem("test-key-id", pem.as_str()).unwrap();
        assert_eq!(creds.key_id(), "test-key-id");

        let (ts, method, path) = (1_700_000_000_000, "GET", "/trade-api/ws/v2");
        let sig_b64 = creds.sign(ts, method, path).unwrap();

        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(sig_b64)
            .unwrap();
        let signature = rsa::pss::Signature::try_from(sig_bytes.as_slice()).unwrap();
        let verifying_key = VerifyingKey::<Sha256>::new(public);
        let msg = format!("{ts}{method}{path}");
        verifying_key
            .verify(msg.as_bytes(), &signature)
            .expect("signature must verify over the signed message");
    }

    #[test]
    fn headers_carry_the_key_id_and_timestamp() {
        let mut rng = rand::rngs::OsRng;
        let key = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
        let creds = KalshiCreds::from_pem("kid-42", pem.as_str()).unwrap();

        let headers = creds.headers(1_700_000_000_123, "GET", "/trade-api/ws/v2").unwrap();
        assert_eq!(headers[0], (HEADER_KEY, "kid-42".to_string()));
        assert_eq!(headers[2], (HEADER_TIMESTAMP, "1700000000123".to_string()));
        assert!(!headers[1].1.is_empty(), "a signature is present");
    }

    #[test]
    fn a_bad_pem_is_a_clear_auth_error() {
        let err = match KalshiCreds::from_pem("kid", "not a pem") {
            Err(e) => e,
            Ok(_) => panic!("must reject"),
        };
        assert!(err.to_string().contains("AUTH_FAILED"), "{err}");
    }
}
