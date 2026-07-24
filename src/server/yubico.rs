//! Yubico OTP validation — the second factor for safety-critical operations.
//!
//! A YubiKey emits a 44-character one-time password: the first 12 characters are
//! the key's stable **public ID** (modhex) and identify which enrolled key
//! produced it; the remaining characters are an AES-encrypted, single-use token
//! that only the validation server can decrypt. We never see the key's secret —
//! we relay the OTP to a **validation server** (the public YubiCloud, or a
//! self-hosted validator) over the Yubico Validation Protocol v2.0 and trust its
//! verdict. The validator enforces replay protection (each OTP's usage counter
//! must strictly increase), which is the property a second factor needs.
//!
//! ## Protocol (v2.0)
//! We `GET <verify_url>?id=&otp=&nonce=&h=` where `h` is a base64 HMAC-SHA1 over
//! the other parameters, sorted by key and joined with `&`, keyed by our shared
//! API secret. The response is `key=value` lines; we recompute the same HMAC over
//! every response line except `h` and compare (constant-time) against the
//! returned `h`, then require `status=OK` and that the echoed `otp` and `nonce`
//! match what we sent (a signed replay of a *different* OTP must not pass).
//!
//! ## Configuration
//! The `verify_url` comes from `[auth].validator_url` (config); the client `id`
//! and shared secret come from the environment (`QUANT_YUBICO_CLIENT_ID`,
//! `QUANT_YUBICO_SECRET_KEY`, base64) — never config, never logged. With no
//! secret configured the client is disabled and 2FA-required routes reject.

use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::core::{Error, Result};

type HmacSha1 = Hmac<Sha1>;

/// The public Yubico validation endpoint, used when no self-hosted validator is
/// configured. Any of the load-balanced `apiN.yubico.com` hosts works.
pub const DEFAULT_VERIFY_URL: &str = "https://api.yubico.com/wsapi/2.0/verify";

/// How long to wait for the validator before giving up. This request stands
/// between the operator and the SAFETY-CRITICAL actions (flatten, kill switch,
/// arm-live, secrets, user admin), so it must never hang: an unreachable
/// validator has to become a prompt 503, not an emergency stop that silently
/// does nothing. Short enough to retry within an incident, long enough for a
/// normal round trip to a remote validator.
const VERIFY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A validated Yubico OTP client. Holds the shared API credentials and the
/// validator URL; `verify` relays a single OTP and returns its verdict.
#[derive(Clone)]
pub struct Yubico {
    client_id: String,
    secret: Vec<u8>,
    verify_url: String,
    http: reqwest::Client,
}

/// The outcome of a validation. `Ok` means the validator accepted the OTP *and*
/// the response signature, echoed OTP, and echoed nonce all checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The OTP is valid and fresh; the enrolled public ID is `public_id`.
    Ok { public_id: String },
    /// The validator rejected the OTP; `status` is its verbatim status code
    /// (e.g. `REPLAYED_OTP`, `BAD_OTP`, `NO_SUCH_CLIENT`).
    Rejected { status: String },
}

impl Yubico {
    /// Build a client for `verify_url` with the given `client_id` and raw shared
    /// `secret` (already base64-decoded).
    pub fn new(
        client_id: impl Into<String>,
        secret: Vec<u8>,
        verify_url: impl Into<String>,
    ) -> Self {
        Yubico {
            client_id: client_id.into(),
            secret,
            verify_url: verify_url.into(),
            // A timeout is mandatory here: this validator gates the
            // safety-critical operations (flatten, kill switch, arm-live,
            // secrets, user admin). With no bound, an unreachable or
            // black-holing Yubico endpoint would leave the operator's request
            // hanging indefinitely — i.e. the emergency stop would appear to do
            // nothing. Bounded, it fails fast and `enforce` returns 503.
            http: reqwest::Client::builder()
                .timeout(VERIFY_TIMEOUT)
                .build()
                .unwrap_or_default(),
        }
    }

    /// Build from the environment, or `Ok(None)` when 2FA is not configured.
    ///
    /// Requires both `QUANT_YUBICO_CLIENT_ID` and `QUANT_YUBICO_SECRET_KEY`
    /// (base64 of the 20-byte shared secret). `verify_url` is the configured
    /// validator, or [`DEFAULT_VERIFY_URL`] when `None`. A malformed secret is an
    /// error (fail closed) rather than a silently-disabled second factor.
    pub fn from_env(verify_url: Option<&str>) -> Result<Option<Self>> {
        let (id, key) = match (
            std::env::var("QUANT_YUBICO_CLIENT_ID")
                .ok()
                .filter(|s| !s.is_empty()),
            std::env::var("QUANT_YUBICO_SECRET_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
        ) {
            (Some(id), Some(key)) => (id, key),
            _ => return Ok(None),
        };
        let secret = base64::engine::general_purpose::STANDARD
            .decode(key.trim())
            .map_err(|e| Error::Other(anyhow::anyhow!("AUTH.YUBICO_SECRET: not base64: {e}")))?;
        if secret.is_empty() {
            return Err(Error::Other(anyhow::anyhow!("AUTH.YUBICO_SECRET: empty")));
        }
        let url = verify_url
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_VERIFY_URL);
        Ok(Some(Yubico::new(id, secret, url)))
    }

    /// The stable public ID (first 12 modhex chars) of an OTP — the value we
    /// enroll and match against a user's registered keys.
    pub fn public_id(otp: &str) -> &str {
        // Char boundaries are safe: modhex is ASCII. Guard short/garbage input.
        if otp.len() >= 12 {
            &otp[..12]
        } else {
            otp
        }
    }

    /// Validate `otp` against the configured validator, using `nonce` for replay
    /// binding (16–40 chars of `[a-z0-9]`; the caller supplies it so the call is
    /// testable and the nonce is bound to *this* request).
    ///
    /// Returns [`Verdict::Ok`] only when the validator said `status=OK`, the
    /// response signature verified under our shared secret, and the echoed `otp`
    /// and `nonce` match what we sent. Any transport or parse failure is an
    /// `Err` (fail closed); an authoritative rejection is [`Verdict::Rejected`].
    pub async fn verify(&self, otp: &str, nonce: &str) -> Result<Verdict> {
        if !is_modhex_otp(otp) {
            return Ok(Verdict::Rejected {
                status: "BAD_OTP".into(),
            });
        }
        // Signed request parameters, sorted by key for the canonical form.
        let params = [
            ("id", self.client_id.as_str()),
            ("nonce", nonce),
            ("otp", otp),
        ];
        let h = self.sign(&params);

        let url = reqwest::Url::parse_with_params(
            &self.verify_url,
            params.iter().copied().chain([("h", h.as_str())]),
        )
        .map_err(|e| Error::Other(anyhow::anyhow!("AUTH.YUBICO_URL: {e}")))?;

        let body = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| Error::Other(anyhow::anyhow!("AUTH.YUBICO_UNREACHABLE: {e}")))?
            .error_for_status()
            .map_err(|e| Error::Other(anyhow::anyhow!("AUTH.YUBICO_HTTP: {e}")))?
            .text()
            .await
            .map_err(|e| Error::Other(anyhow::anyhow!("AUTH.YUBICO_BODY: {e}")))?;

        self.check_response(&body, otp, nonce)
    }

    /// Parse and authenticate a validator response body against the request we
    /// sent. Split out from transport so it is unit-testable without a network.
    fn check_response(&self, body: &str, sent_otp: &str, sent_nonce: &str) -> Result<Verdict> {
        let mut fields: Vec<(String, String)> = Vec::new();
        for line in body.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (k, v) = line
                .split_once('=')
                .ok_or_else(|| Error::Other(anyhow::anyhow!("AUTH.YUBICO_PARSE: bad line")))?;
            fields.push((k.to_string(), v.to_string()));
        }

        let get = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        let status = get("status")
            .ok_or_else(|| Error::Other(anyhow::anyhow!("AUTH.YUBICO_PARSE: no status")))?
            .to_string();
        let resp_h = get("h")
            .ok_or_else(|| Error::Other(anyhow::anyhow!("AUTH.YUBICO_PARSE: no h")))?
            .to_string();

        // Authenticate the response: HMAC over every field except `h`, sorted.
        let mut signed: Vec<(&str, &str)> = fields
            .iter()
            .filter(|(k, _)| k != "h")
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        signed.sort_by(|a, b| a.0.cmp(b.0));
        if !self.verify_sig(&signed, &resp_h) {
            return Err(Error::Other(anyhow::anyhow!(
                "AUTH.YUBICO_SIG: response signature mismatch"
            )));
        }

        // A signed OK for a *different* OTP or nonce is a relay/replay attempt.
        if status == "OK" {
            match (get("otp"), get("nonce")) {
                (Some(o), Some(n)) if o == sent_otp && n == sent_nonce => Ok(Verdict::Ok {
                    public_id: Yubico::public_id(sent_otp).to_string(),
                }),
                _ => Err(Error::Other(anyhow::anyhow!(
                    "AUTH.YUBICO_ECHO: otp/nonce mismatch on an OK response"
                ))),
            }
        } else {
            Ok(Verdict::Rejected { status })
        }
    }

    /// Base64 HMAC-SHA1 of `params` in `key=value&...` canonical form. The
    /// caller passes params already sorted by key.
    fn sign(&self, params: &[(&str, &str)]) -> String {
        let mut mac = HmacSha1::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(canonical(params).as_bytes());
        base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
    }

    /// Constant-time verify that `expected_b64` is the HMAC of `params`.
    fn verify_sig(&self, params: &[(&str, &str)], expected_b64: &str) -> bool {
        let Ok(expected) = base64::engine::general_purpose::STANDARD.decode(expected_b64.trim())
        else {
            return false;
        };
        let mut mac = HmacSha1::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(canonical(params).as_bytes());
        mac.verify_slice(&expected).is_ok()
    }
}

/// Yubico's canonical parameter string: `k1=v1&k2=v2&...`, no URL-encoding, in
/// the order given (the caller sorts by key).
fn canonical(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// A YubiKey OTP is 32–48 modhex characters (`cbdefghijklnrtuv`), the first 12
/// being the public ID. Reject anything else before touching the network.
fn is_modhex_otp(otp: &str) -> bool {
    (32..=48).contains(&otp.len()) && otp.bytes().all(|b| b"cbdefghijklnrtuv".contains(&b))
}

/// Generate a fresh validation nonce: 32 random `[a-z0-9]` characters, within
/// the protocol's 16–40 range and unpredictable per request.
pub fn nonce() -> String {
    use rand::Rng as _;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::rngs::OsRng;
    (0..32)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // A well-formed 44-char modhex OTP; first 12 chars are the public ID.
    const OTP: &str = "ccccccfhcbukdefghijklnrtuvcbdefghijklnrtuvcb";
    const SECRET: &[u8] = b"test-shared-yubico-secret";

    fn client() -> Yubico {
        Yubico::new(
            "42",
            SECRET.to_vec(),
            "https://validator.example/wsapi/2.0/verify",
        )
    }

    /// Build a signed validator response the way a real validator would, so
    /// `check_response` accepts it end-to-end.
    fn signed_response(pairs: &[(&str, &str)]) -> String {
        let mut signed: Vec<(&str, &str)> = pairs.to_vec();
        signed.sort_by(|a, b| a.0.cmp(b.0));
        let mut mac = HmacSha1::new_from_slice(SECRET).unwrap();
        mac.update(canonical(&signed).as_bytes());
        let h = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        let mut lines: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
        lines.push(format!("h={h}"));
        lines.join("\r\n")
    }

    #[test]
    fn public_id_is_the_first_twelve_chars() {
        assert_eq!(Yubico::public_id(OTP), "ccccccfhcbuk");
        assert_eq!(Yubico::public_id("short"), "short");
    }

    #[test]
    fn modhex_validation_rejects_junk() {
        assert!(is_modhex_otp(OTP));
        assert!(!is_modhex_otp("too-short"));
        assert!(!is_modhex_otp(
            "CCCCCCFHCBUKDEFGHIJKLNRTUVCBDEFGHIJKLNRTUVCB"
        )); // uppercase
        assert!(!is_modhex_otp(&"a".repeat(50))); // too long ('a' also non-modhex)
    }

    #[test]
    fn a_valid_signed_ok_response_is_accepted() {
        let c = client();
        let body = signed_response(&[
            ("otp", OTP),
            ("nonce", "abcdef0123456789"),
            ("status", "OK"),
        ]);
        let v = c.check_response(&body, OTP, "abcdef0123456789").unwrap();
        assert_eq!(
            v,
            Verdict::Ok {
                public_id: "ccccccfhcbuk".into()
            }
        );
    }

    #[test]
    fn a_rejected_status_round_trips_verbatim() {
        let c = client();
        let body = signed_response(&[
            ("otp", OTP),
            ("nonce", "abcdef0123456789"),
            ("status", "REPLAYED_OTP"),
        ]);
        let v = c.check_response(&body, OTP, "abcdef0123456789").unwrap();
        assert_eq!(
            v,
            Verdict::Rejected {
                status: "REPLAYED_OTP".into()
            }
        );
    }

    #[test]
    fn a_forged_signature_is_rejected() {
        let c = client();
        // Correctly-formed body but signed with the wrong key.
        let mut lines = vec![
            "otp=".to_string() + OTP,
            "nonce=abc".into(),
            "status=OK".into(),
        ];
        lines.push("h=AAAAAAAAAAAAAAAAAAAAAAAAAAA=".into());
        let err = c.check_response(&lines.join("\n"), OTP, "abc").unwrap_err();
        assert!(err.to_string().contains("AUTH.YUBICO_SIG"), "{err}");
    }

    #[test]
    fn a_signed_ok_for_a_different_otp_is_rejected() {
        // A network attacker replays a genuine OK response signed by the
        // validator, but for a *different* OTP than the one we submitted.
        let c = client();
        let other = "cccccccdefghdefghijklnrtuvcbdefghijklnrtuvcb";
        let body = signed_response(&[("otp", other), ("nonce", "n1"), ("status", "OK")]);
        let err = c.check_response(&body, OTP, "n1").unwrap_err();
        assert!(err.to_string().contains("AUTH.YUBICO_ECHO"), "{err}");
    }

    #[test]
    fn a_signed_ok_for_a_different_nonce_is_rejected() {
        let c = client();
        let body = signed_response(&[("otp", OTP), ("nonce", "theirs"), ("status", "OK")]);
        let err = c.check_response(&body, OTP, "ours").unwrap_err();
        assert!(err.to_string().contains("AUTH.YUBICO_ECHO"), "{err}");
    }

    #[test]
    fn nonces_are_fresh_and_in_range() {
        let a = nonce();
        let b = nonce();
        assert_eq!(a.len(), 32);
        assert!((16..=40).contains(&a.len()));
        assert!(a
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
        assert_ne!(a, b, "each nonce is unpredictable");
    }

    #[tokio::test]
    async fn verify_round_trips_over_http_against_a_mock_validator() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // The validator echoes our otp+nonce and signs OK with the shared key.
        let body = signed_response(&[
            ("otp", OTP),
            ("nonce", "abcdef0123456789"),
            ("status", "OK"),
        ]);
        Mock::given(method("GET"))
            .and(path("/wsapi/2.0/verify"))
            .and(query_param("otp", OTP))
            .and(query_param("id", "42"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;

        let c = Yubico::new(
            "42",
            SECRET.to_vec(),
            format!("{}/wsapi/2.0/verify", server.uri()),
        );
        let v = c.verify(OTP, "abcdef0123456789").await.unwrap();
        assert_eq!(
            v,
            Verdict::Ok {
                public_id: "ccccccfhcbuk".into()
            }
        );
    }

    #[tokio::test]
    async fn verify_rejects_a_non_modhex_otp_without_a_network_call() {
        // No MockServer: an unreachable URL proves we never dialed out.
        let c = Yubico::new("42", SECRET.to_vec(), "http://127.0.0.1:1/verify");
        let v = c.verify("not-an-otp", "n1").await.unwrap();
        assert_eq!(
            v,
            Verdict::Rejected {
                status: "BAD_OTP".into()
            }
        );
    }

    #[test]
    fn from_env_is_disabled_without_credentials() {
        // No env set in this test process → disabled (None), not an error.
        // (Set/removed vars would race other tests; we assert the common path.)
        if std::env::var("QUANT_YUBICO_CLIENT_ID").is_err() {
            assert!(Yubico::from_env(None).unwrap().is_none());
        }
    }
}
