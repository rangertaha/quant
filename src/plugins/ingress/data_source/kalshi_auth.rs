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
    pub fn headers(
        &self,
        timestamp_ms: i64,
        method: &str,
        path: &str,
    ) -> Result<[(&'static str, String); 3]> {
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
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::pkcs8::{EncodePrivateKey, LineEnding};
    use rsa::pss::VerifyingKey;
    use rsa::signature::Verifier;
    use rsa::RsaPublicKey;
    use std::sync::Mutex;

    /// Serializes the tests that mutate `KALSHI_*` process env, so a parallel
    /// runner cannot interleave one test's `set_var` with another's read. No
    /// other test in the crate touches these vars.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// A fresh 2048-bit RSA key. Small enough to keep the suite fast, real enough
    /// to exercise the actual RSA-PSS/SHA-256 path.
    fn keypair() -> (RsaPrivateKey, RsaPublicKey) {
        let mut rng = rand::rngs::OsRng;
        let key = RsaPrivateKey::new(&mut rng, 2048).expect("keygen");
        let public = RsaPublicKey::from(&key);
        (key, public)
    }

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

        let headers = creds
            .headers(1_700_000_000_123, "GET", "/trade-api/ws/v2")
            .unwrap();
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

    /// The other accepted PEM encoding: PKCS#1 (`BEGIN RSA PRIVATE KEY`). The
    /// `from_pkcs8_pem().or_else(from_pkcs1_pem())` fallback must load it, and the
    /// resulting signer must produce a signature that verifies.
    #[test]
    fn a_pkcs1_pem_is_accepted_too() {
        let (key, public) = keypair();
        let pem = key.to_pkcs1_pem(LineEnding::LF).expect("pkcs1 pem");
        assert!(
            pem.contains("BEGIN RSA PRIVATE KEY"),
            "is PKCS#1: {}",
            &pem[..40]
        );

        let creds = KalshiCreds::from_pem("kid-pkcs1", pem.as_str()).unwrap();
        let (ts, method, path) = (1_700_000_000_000, "GET", "/portfolio/balance");
        let sig = creds.sign(ts, method, path).unwrap();

        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(sig)
            .unwrap();
        let signature = rsa::pss::Signature::try_from(sig_bytes.as_slice()).unwrap();
        VerifyingKey::<Sha256>::new(public)
            .verify(format!("{ts}{method}{path}").as_bytes(), &signature)
            .expect("a PKCS#1-loaded key still signs verifiably");
    }

    /// The signed message is `timestamp + method + path`, so changing *any one* of
    /// the three must change what was signed. A signature made for one triple must
    /// therefore fail to verify against a message that differs in exactly one
    /// component — proving none of the three is dropped from the message.
    #[test]
    fn each_component_is_part_of_the_signed_message() {
        let (key, public) = keypair();
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
        let creds = KalshiCreds::from_pem("kid", pem.as_str()).unwrap();
        let verify = VerifyingKey::<Sha256>::new(public);

        let (ts, method, path) = (1_700_000_000_000i64, "GET", "/trade-api/ws/v2");
        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(creds.sign(ts, method, path).unwrap())
            .unwrap();
        let signature = rsa::pss::Signature::try_from(sig_bytes.as_slice()).unwrap();

        // The exact message verifies.
        assert!(verify
            .verify(format!("{ts}{method}{path}").as_bytes(), &signature)
            .is_ok());

        // Each single-component change breaks verification.
        for altered in [
            format!("{}{method}{path}", ts + 1),      // timestamp
            format!("{ts}{}{path}", "POST"),          // method
            format!("{ts}{method}{}", "/other/path"), // path
        ] {
            assert!(
                verify.verify(altered.as_bytes(), &signature).is_err(),
                "signature must not verify against a changed component: {altered}"
            );
        }
    }

    /// `from_env` reads `KALSHI_API_KEY_ID` + `KALSHI_PRIVATE_KEY`: it loads when
    /// both are present, and fails *named* (pointing at the missing var) when
    /// either is absent. A garbage key still surfaces the AUTH_FAILED PEM error.
    #[test]
    fn from_env_loads_and_fails_named() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (key, _public) = keypair();
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string();

        // Both present → loads, carrying the id.
        std::env::set_var("KALSHI_API_KEY_ID", "env-kid");
        std::env::set_var("KALSHI_PRIVATE_KEY", &pem);
        let creds = KalshiCreds::from_env().expect("both vars set → loads");
        assert_eq!(creds.key_id(), "env-kid");

        // Missing key id → named error.
        std::env::remove_var("KALSHI_API_KEY_ID");
        let err = KalshiCreds::from_env()
            .err()
            .expect("must fail")
            .to_string();
        assert!(err.contains("KALSHI_API_KEY_ID"), "{err}");
        assert!(err.contains("AUTH_FAILED"), "{err}");

        // Key id back, missing private key → named error.
        std::env::set_var("KALSHI_API_KEY_ID", "env-kid");
        std::env::remove_var("KALSHI_PRIVATE_KEY");
        let err = KalshiCreds::from_env()
            .err()
            .expect("must fail")
            .to_string();
        assert!(err.contains("KALSHI_PRIVATE_KEY"), "{err}");

        // Present but garbage private key → the PEM parse error surfaces via env.
        std::env::set_var(
            "KALSHI_PRIVATE_KEY",
            "-----BEGIN RSA PRIVATE KEY-----\nnope\n-----END RSA PRIVATE KEY-----",
        );
        let err = KalshiCreds::from_env()
            .err()
            .expect("must fail")
            .to_string();
        assert!(err.contains("AUTH_FAILED"), "{err}");

        std::env::remove_var("KALSHI_API_KEY_ID");
        std::env::remove_var("KALSHI_PRIVATE_KEY");
    }
}
