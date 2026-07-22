//! Encryption-at-rest for secrets stored in SurrealDB.
//!
//! Credential material is never persisted in plaintext. Each secret is sealed
//! with XChaCha20-Poly1305 (an AEAD with a 24-byte nonce, so a fresh random nonce
//! per write is safe) under a 32-byte master key read from `QUANT_MASTER_KEY`
//! (base64). The secret's name is bound in as associated data, so a stored
//! ciphertext cannot be moved to a different name without failing to decrypt.
//!
//! The master key is the operator's to manage (env / a secrets manager / KMS) —
//! this code never generates or stores it. With no key set the secret store is
//! simply unavailable rather than falling back to plaintext.

use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

use crate::core::{Error, Result};

/// Seals and opens secret values under a master key.
pub struct SecretCrypto {
    cipher: XChaCha20Poly1305,
}

fn bad_key(msg: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("SECRET.BAD_KEY: {msg}"))
}

impl SecretCrypto {
    /// Build from a raw 32-byte key.
    pub fn new(key: &[u8]) -> Result<Self> {
        let cipher = XChaCha20Poly1305::new_from_slice(key)
            .map_err(|_| bad_key("master key must be exactly 32 bytes"))?;
        Ok(SecretCrypto { cipher })
    }

    /// Build from `QUANT_MASTER_KEY` (base64 of 32 bytes). `Ok(None)` when the var
    /// is unset/empty — the caller then keeps the secret store disabled rather than
    /// storing anything in the clear. An malformed key is a hard error.
    pub fn from_env() -> Result<Option<Self>> {
        let Ok(b64) = std::env::var("QUANT_MASTER_KEY") else {
            return Ok(None);
        };
        let b64 = b64.trim();
        if b64.is_empty() {
            return Ok(None);
        }
        use base64::Engine;
        let key = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| bad_key(format!("QUANT_MASTER_KEY is not valid base64: {e}")))?;
        if key.len() != 32 {
            return Err(bad_key(format!(
                "QUANT_MASTER_KEY must decode to 32 bytes, got {}",
                key.len()
            )));
        }
        Ok(Some(Self::new(&key)?))
    }

    /// Seal `plaintext` for the secret named `name`. Returns `(nonce_hex, ct_hex)`
    /// to store. The name is bound as associated data.
    pub fn seal(&self, name: &str, plaintext: &str) -> Result<(String, String)> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ct = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| Error::Other(anyhow::anyhow!("SECRET.ENCRYPT_FAILED")))?;
        Ok((hex(&nonce), hex(&ct)))
    }

    /// Open a sealed secret. Fails (not panics) on a wrong key, a tampered
    /// ciphertext, or a name that does not match the one it was sealed under.
    pub fn open(&self, name: &str, nonce_hex: &str, ct_hex: &str) -> Result<String> {
        let nonce = unhex(nonce_hex)?;
        if nonce.len() != 24 {
            return Err(Error::Other(anyhow::anyhow!(
                "SECRET.DECRYPT_FAILED: bad nonce length"
            )));
        }
        let ct = unhex(ct_hex)?;
        let pt = self
            .cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &ct,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| {
                Error::Other(anyhow::anyhow!(
                    "SECRET.DECRYPT_FAILED: wrong key or tampered data"
                ))
            })?;
        String::from_utf8(pt)
            .map_err(|_| Error::Other(anyhow::anyhow!("SECRET.DECRYPT_FAILED: not utf-8")))
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    if s.len() % 2 != 0 {
        return Err(Error::Other(anyhow::anyhow!(
            "SECRET.DECRYPT_FAILED: odd-length hex"
        )));
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|_| Error::Other(anyhow::anyhow!("SECRET.DECRYPT_FAILED: bad hex")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crypto() -> SecretCrypto {
        // A fixed test key (NOT a real secret — 32 bytes of 0x07).
        SecretCrypto::new(&[7u8; 32]).unwrap()
    }

    #[test]
    fn seal_then_open_round_trips() {
        let c = crypto();
        let (nonce, ct) = c.seal("coinbase.api_key", "s3cr3t-value").unwrap();
        assert_ne!(ct, "s3cr3t-value", "ciphertext is not the plaintext");
        assert_eq!(
            c.open("coinbase.api_key", &nonce, &ct).unwrap(),
            "s3cr3t-value"
        );
    }

    #[test]
    fn a_fresh_nonce_makes_each_seal_distinct() {
        let c = crypto();
        let (n1, ct1) = c.seal("k", "same").unwrap();
        let (n2, ct2) = c.seal("k", "same").unwrap();
        assert_ne!(n1, n2, "nonces differ");
        assert_ne!(ct1, ct2, "so identical plaintext seals differently");
    }

    #[test]
    fn opening_under_a_different_name_fails() {
        let c = crypto();
        let (nonce, ct) = c.seal("real-name", "v").unwrap();
        // The name is bound as AAD, so a ciphertext cannot be moved to another key.
        assert!(c.open("other-name", &nonce, &ct).is_err());
    }

    #[test]
    fn opening_with_a_different_key_fails() {
        let (nonce, ct) = crypto().seal("k", "v").unwrap();
        let other = SecretCrypto::new(&[9u8; 32]).unwrap();
        assert!(other.open("k", &nonce, &ct).is_err(), "wrong key must fail");
    }

    #[test]
    fn a_tampered_ciphertext_fails() {
        let c = crypto();
        let (nonce, mut ct) = c.seal("k", "v").unwrap();
        // Flip the first hex nibble.
        let first = ct.remove(0);
        ct.insert(0, if first == 'a' { 'b' } else { 'a' });
        assert!(
            c.open("k", &nonce, &ct).is_err(),
            "tamper must fail the tag"
        );
    }

    #[test]
    fn a_bad_key_length_is_rejected() {
        assert!(
            SecretCrypto::new(&[0u8; 16]).is_err(),
            "16 bytes is too short"
        );
    }
}
