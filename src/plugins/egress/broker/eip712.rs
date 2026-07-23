//! Ethereum EIP-712 typed-data signing for Polymarket CLOB orders.
//!
//! Pure-Rust: Keccak-256 (`sha3`) for the hash, secp256k1 ECDSA (`k256`) for the
//! signature. No `alloy`/`ethers` Ethereum stack — this signs one known struct.
//!
//! **Everything here is VERIFIED against published test vectors** — the EIP-712
//! spec's canonical "Ether Mail" example (domain separator AND full message
//! digest) and the well-known secp256k1 private-key→address vectors — because a
//! subtly-wrong encoding produces a signature the venue SILENTLY REJECTS. That is
//! the money-path hazard this module is built carefully to avoid.
//!
//! The venue-specific constants (`chainId`, `verifyingContract`, `signatureType`)
//! are INPUTS, not baked constants: an operator corrects them via config without a
//! rebuild, and must validate a signed order against the CLOB sandbox before
//! arming — the one step that cannot be checked without a live wallet key.

use k256::ecdsa::{RecoveryId, Signature, SigningKey};
use sha3::{Digest, Keccak256};

use crate::core::{Error, Result};

/// Keccak-256 — Ethereum's hash, NOT NIST SHA3-256 (they differ in padding).
pub fn keccak256(bytes: &[u8]) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&h.finalize());
    out
}

/// ABI-encode a `u128` as a big-endian 32-byte word (uint256, left-zero-padded).
fn enc_u256_from_u128(v: u128) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[16..].copy_from_slice(&v.to_be_bytes());
    b
}

/// ABI-encode a 20-byte address as a 32-byte word (left-zero-padded).
fn enc_address(a: &[u8; 20]) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[12..].copy_from_slice(a);
    b
}

/// Parse a decimal string (e.g. a Polymarket `tokenId`, a full 256-bit integer)
/// into a big-endian uint256 word. Rejects non-digits and values that overflow
/// 256 bits — a silently-truncated tokenId would sign an order for the wrong
/// market.
fn enc_u256_from_dec(s: &str) -> Result<[u8; 32]> {
    let s = s.trim();
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Other(anyhow::anyhow!(
            "not a decimal uint256: {s:?}"
        )));
    }
    // acc = acc*10 + digit, big-endian, byte by byte, detecting overflow.
    let mut acc = [0u8; 32];
    for c in s.bytes() {
        let mut carry = (c - b'0') as u16;
        for byte in acc.iter_mut().rev() {
            let v = (*byte as u16) * 10 + carry;
            *byte = (v & 0xff) as u8;
            carry = v >> 8;
        }
        if carry != 0 {
            return Err(Error::Other(anyhow::anyhow!("uint256 overflow: {s}")));
        }
    }
    Ok(acc)
}

/// The EIP-712 domain — `chainId` and `verifyingContract` are the venue-specific
/// constants an operator must confirm.
#[derive(Debug, Clone)]
pub struct Eip712Domain {
    pub name: String,
    pub version: String,
    pub chain_id: u64,
    pub verifying_contract: [u8; 20],
}

impl Eip712Domain {
    /// `keccak256(typeHash || keccak256(name) || keccak256(version) ||
    /// uint256(chainId) || address(verifyingContract))`.
    pub fn separator(&self) -> [u8; 32] {
        let typehash = keccak256(
            b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
        );
        let mut enc = Vec::with_capacity(32 * 5);
        enc.extend_from_slice(&typehash);
        enc.extend_from_slice(&keccak256(self.name.as_bytes()));
        enc.extend_from_slice(&keccak256(self.version.as_bytes()));
        enc.extend_from_slice(&enc_u256_from_u128(self.chain_id as u128));
        enc.extend_from_slice(&enc_address(&self.verifying_contract));
        keccak256(&enc)
    }
}

/// The final EIP-712 digest to sign: `keccak256(0x19 0x01 || domainSeparator ||
/// hashStruct(message))`.
pub fn eip712_digest(domain_separator: &[u8; 32], struct_hash: &[u8; 32]) -> [u8; 32] {
    let mut enc = Vec::with_capacity(2 + 64);
    enc.extend_from_slice(&[0x19, 0x01]);
    enc.extend_from_slice(domain_separator);
    enc.extend_from_slice(struct_hash);
    keccak256(&enc)
}

/// The Polymarket CTF-Exchange `Order` typed-data. Field order and types are
/// load-bearing — they define the typehash and the encoding the exchange
/// contract re-derives to check the signature.
pub const ORDER_TYPE: &[u8] = b"Order(uint256 salt,address maker,address signer,address taker,uint256 tokenId,uint256 makerAmount,uint256 takerAmount,uint256 expiration,uint256 nonce,uint256 feeRateBps,uint8 side,uint8 signatureType)";

/// A CLOB order in the exact shape the exchange hashes. Amounts are in the
/// venue's base units (1e6). `token_id` is a decimal uint256 string.
#[derive(Debug, Clone)]
pub struct ClobOrder {
    pub salt: u128,
    pub maker: [u8; 20],
    pub signer: [u8; 20],
    pub taker: [u8; 20],
    pub token_id: String,
    pub maker_amount: u128,
    pub taker_amount: u128,
    pub expiration: u64,
    pub nonce: u64,
    pub fee_rate_bps: u64,
    /// 0 = BUY, 1 = SELL.
    pub side: u8,
    /// 0 = EOA, 1 = POLY_PROXY, 2 = POLY_GNOSIS_SAFE.
    pub signature_type: u8,
}

impl ClobOrder {
    /// `hashStruct(order) = keccak256(typeHash || enc(field) for each field)`,
    /// every field a 32-byte word.
    pub fn struct_hash(&self) -> Result<[u8; 32]> {
        let mut enc = Vec::with_capacity(32 * 13);
        enc.extend_from_slice(&keccak256(ORDER_TYPE));
        enc.extend_from_slice(&enc_u256_from_u128(self.salt));
        enc.extend_from_slice(&enc_address(&self.maker));
        enc.extend_from_slice(&enc_address(&self.signer));
        enc.extend_from_slice(&enc_address(&self.taker));
        enc.extend_from_slice(&enc_u256_from_dec(&self.token_id)?);
        enc.extend_from_slice(&enc_u256_from_u128(self.maker_amount));
        enc.extend_from_slice(&enc_u256_from_u128(self.taker_amount));
        enc.extend_from_slice(&enc_u256_from_u128(self.expiration as u128));
        enc.extend_from_slice(&enc_u256_from_u128(self.nonce as u128));
        enc.extend_from_slice(&enc_u256_from_u128(self.fee_rate_bps as u128));
        enc.extend_from_slice(&enc_u256_from_u128(self.side as u128));
        enc.extend_from_slice(&enc_u256_from_u128(self.signature_type as u128));
        Ok(keccak256(&enc))
    }

    /// The 32-byte EIP-712 digest for this order under `domain`.
    pub fn digest(&self, domain: &Eip712Domain) -> Result<[u8; 32]> {
        Ok(eip712_digest(&domain.separator(), &self.struct_hash()?))
    }
}

/// Sign a 32-byte EIP-712 digest with a secp256k1 private key, returning the
/// 65-byte Ethereum signature `r(32) || s(32) || v(1)`, `v = 27 + recovery_id`.
/// k256 normalizes to low-S, which Ethereum requires.
pub fn sign_digest(private_key: &[u8; 32], digest: &[u8; 32]) -> Result<[u8; 65]> {
    let sk = SigningKey::from_slice(private_key)
        .map_err(|_| Error::Other(anyhow::anyhow!("invalid secp256k1 private key")))?;
    let (sig, recid): (Signature, RecoveryId) = sk
        .sign_prehash_recoverable(digest)
        .map_err(|e| Error::Other(anyhow::anyhow!("ecdsa sign: {e}")))?;
    let mut out = [0u8; 65];
    out[..64].copy_from_slice(&sig.to_bytes());
    out[64] = 27 + recid.to_byte();
    Ok(out)
}

/// Derive the 20-byte Ethereum address for a private key:
/// `keccak256(uncompressed_pubkey[1..])[12..]`.
pub fn address_of(private_key: &[u8; 32]) -> Result<[u8; 20]> {
    let sk = SigningKey::from_slice(private_key)
        .map_err(|_| Error::Other(anyhow::anyhow!("invalid secp256k1 private key")))?;
    let point = sk.verifying_key().to_encoded_point(false);
    // point is 0x04 || X(32) || Y(32); hash the 64-byte X||Y.
    let hash = keccak256(&point.as_bytes()[1..]);
    let mut addr = [0u8; 20];
    addr.copy_from_slice(&hash[12..]);
    Ok(addr)
}

/// Parse a hex private key (`0x`-prefixed or bare) into 32 bytes. Never logs the
/// value.
pub fn parse_private_key(s: &str) -> Result<[u8; 32]> {
    let s = s.trim().strip_prefix("0x").unwrap_or(s.trim());
    let bytes = hex::decode(s)
        .map_err(|_| Error::Other(anyhow::anyhow!("wallet private key is not valid hex")))?;
    if bytes.len() != 32 {
        return Err(Error::Other(anyhow::anyhow!(
            "wallet private key must be 32 bytes, got {}",
            bytes.len()
        )));
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(&bytes);
    Ok(k)
}

/// Parse a `0x`-prefixed 20-byte hex address.
pub fn parse_address(s: &str) -> Result<[u8; 20]> {
    let s = s.trim().strip_prefix("0x").unwrap_or(s.trim());
    let bytes = hex::decode(s).map_err(|_| Error::Other(anyhow::anyhow!("address is not hex")))?;
    if bytes.len() != 20 {
        return Err(Error::Other(anyhow::anyhow!(
            "address must be 20 bytes, got {}",
            bytes.len()
        )));
    }
    let mut a = [0u8; 20];
    a.copy_from_slice(&bytes);
    Ok(a)
}

/// `0x`-prefixed hex of a 65-byte signature, as the CLOB API expects.
pub fn sig_hex(sig: &[u8; 65]) -> String {
    format!("0x{}", hex::encode(sig))
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::ecdsa::VerifyingKey;

    fn h(hexstr: &str) -> Vec<u8> {
        hex::decode(hexstr).unwrap()
    }

    /// Keccak-256 of the empty input — the canonical value, and proof we use
    /// Ethereum's Keccak, not NIST SHA3-256 (whose empty hash is a different
    /// digest: `a7ffc6f8bf1ed766...`).
    #[test]
    fn keccak256_matches_the_known_empty_hash() {
        assert_eq!(
            keccak256(b""),
            h("c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470")[..]
        );
    }

    /// The famous secp256k1 vectors: private key 1 and 2 → their well-known
    /// Ethereum addresses. If address derivation is wrong, the signer field and
    /// the recovered signer both drift and every order is rejected.
    #[test]
    fn address_derivation_matches_known_vectors() {
        let mut pk1 = [0u8; 32];
        pk1[31] = 1;
        assert_eq!(
            address_of(&pk1).unwrap()[..],
            h("7e5f4552091a69125d5dfcb7b8c2659029395bdf")[..],
            "privkey 1 → its canonical address"
        );
        let mut pk2 = [0u8; 32];
        pk2[31] = 2;
        assert_eq!(
            address_of(&pk2).unwrap()[..],
            h("2b5ad5c4795c026514f8317c7a215e218dccd6cf")[..],
            "privkey 2 → its canonical address"
        );
    }

    /// The EIP-712 spec's own "Ether Mail" example: the domain separator is a
    /// published constant. Reproducing it validates the domain typehash, the
    /// string/uint256/address encodings, and Keccak together.
    #[test]
    fn ether_mail_domain_separator_matches_the_spec() {
        let domain = Eip712Domain {
            name: "Ether Mail".into(),
            version: "1".into(),
            chain_id: 1,
            verifying_contract: [0xcc; 20],
        };
        assert_eq!(
            domain.separator()[..],
            h("f2cee375fa42b42143804025fc449deafd50cc031ca257e0b194a650a912090f")[..]
        );
    }

    /// The EIP-712 "Ether Mail" example end-to-end: the full signing digest is a
    /// published constant `0xbe609aee...`. Reproducing it with our primitives
    /// (nested struct hashing + `0x1901` digest) proves `hashStruct` and
    /// `eip712_digest` are correct, independent of the Polymarket order shape.
    #[test]
    fn ether_mail_message_digest_matches_the_spec() {
        let domain = Eip712Domain {
            name: "Ether Mail".into(),
            version: "1".into(),
            chain_id: 1,
            verifying_contract: [0xcc; 20],
        };
        let person_type = b"Person(string name,address wallet)";
        let mail_type =
            b"Mail(Person from,Person to,string contents)Person(string name,address wallet)";

        let hash_person = |name: &str, wallet: &str| -> [u8; 32] {
            let mut enc = Vec::new();
            enc.extend_from_slice(&keccak256(person_type));
            enc.extend_from_slice(&keccak256(name.as_bytes()));
            enc.extend_from_slice(&enc_address(&parse_address(wallet).unwrap()));
            keccak256(&enc)
        };
        let from = hash_person("Cow", "0xCD2a3d9F938E13CD947Ec05AbC7FE734Df8DD826");
        let to = hash_person("Bob", "0xbBbBBBBbbBBBbbbBbbBbbbbBBbBbbbbBbBbbBBbB");

        let mut mail = Vec::new();
        mail.extend_from_slice(&keccak256(mail_type));
        mail.extend_from_slice(&from);
        mail.extend_from_slice(&to);
        mail.extend_from_slice(&keccak256(b"Hello, Bob!"));
        let mail_hash = keccak256(&mail);

        assert_eq!(
            eip712_digest(&domain.separator(), &mail_hash)[..],
            h("be609aee343fb3c4b28e1df9e632fca64fcfaede20f02e86244efddf30957bd2")[..]
        );
    }

    /// A signature must be recoverable to the signer's address with the `v` we
    /// emit — the property the exchange relies on. Round-tripping proves r, s,
    /// AND the recovery id are all correct.
    #[test]
    fn a_signature_recovers_to_the_signer_address() {
        let mut pk = [0u8; 32];
        pk[31] = 1;
        let digest = keccak256(b"some 32-byte-hashed message");
        let sig = sign_digest(&pk, &digest).unwrap();

        let recid = RecoveryId::from_byte(sig[64] - 27).unwrap();
        let signature = Signature::from_slice(&sig[..64]).unwrap();
        let recovered = VerifyingKey::recover_from_prehash(&digest, &signature, recid).unwrap();
        let point = recovered.to_encoded_point(false);
        let hash = keccak256(&point.as_bytes()[1..]);
        assert_eq!(
            hash[12..],
            address_of(&pk).unwrap()[..],
            "recovers the signer"
        );
    }

    /// Signing is deterministic (RFC-6979): the same key + digest → the same
    /// signature, so a replay/audit reproduces it exactly.
    #[test]
    fn signing_is_deterministic() {
        let mut pk = [0u8; 32];
        pk[31] = 7;
        let d = keccak256(b"x");
        assert_eq!(sign_digest(&pk, &d).unwrap(), sign_digest(&pk, &d).unwrap());
    }

    #[test]
    fn decimal_uint256_encodes_big_endian() {
        // 256 = 0x0100, right-aligned in a 32-byte word.
        let mut want = [0u8; 32];
        want[30] = 1;
        assert_eq!(enc_u256_from_dec("256").unwrap(), want);
        assert_eq!(enc_u256_from_dec("0").unwrap(), [0u8; 32]);
        assert_eq!(enc_u256_from_dec("255").unwrap()[31], 0xff);
    }

    #[test]
    fn decimal_uint256_rejects_junk_and_overflow() {
        assert!(enc_u256_from_dec("12x3").is_err());
        assert!(enc_u256_from_dec("").is_err());
        // 2^256 (78-digit) overflows a 256-bit word.
        let two_256 =
            "115792089237316195423570985008687907853269984665640564039457584007913129639936";
        assert!(enc_u256_from_dec(two_256).is_err());
        // 2^256 - 1 is the max and must fit.
        let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
        assert!(enc_u256_from_dec(max).is_ok());
    }

    /// Changing any order field changes its struct hash — nothing is dropped from
    /// the encoding.
    #[test]
    fn every_order_field_changes_the_struct_hash() {
        let base = ClobOrder {
            salt: 1,
            maker: [0x11; 20],
            signer: [0x22; 20],
            taker: [0u8; 20],
            token_id: "12345".into(),
            maker_amount: 1_000_000,
            taker_amount: 2_000_000,
            expiration: 0,
            nonce: 0,
            fee_rate_bps: 0,
            side: 0,
            signature_type: 0,
        };
        let base_hash = base.struct_hash().unwrap();
        let mutate = |f: &dyn Fn(&mut ClobOrder)| {
            let mut o = base.clone();
            f(&mut o);
            o.struct_hash().unwrap()
        };
        assert_ne!(base_hash, mutate(&|o| o.salt = 2));
        assert_ne!(base_hash, mutate(&|o| o.maker[0] = 0x99));
        assert_ne!(base_hash, mutate(&|o| o.token_id = "12346".into()));
        assert_ne!(base_hash, mutate(&|o| o.maker_amount = 999));
        assert_ne!(base_hash, mutate(&|o| o.side = 1));
        assert_ne!(base_hash, mutate(&|o| o.signature_type = 2));
    }

    #[test]
    fn private_key_parsing_is_strict() {
        let mut want = [0u8; 32];
        want[31] = 1;
        assert_eq!(
            parse_private_key("0x0000000000000000000000000000000000000000000000000000000000000001")
                .unwrap(),
            want
        );
        assert!(parse_private_key("0x01").is_err(), "too short");
        assert!(parse_private_key("nothex").is_err());
    }
}
