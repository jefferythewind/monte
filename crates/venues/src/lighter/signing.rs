//! Signing Lighter transactions with an API key: Schnorr over the ECgFp5
//! curve, with Poseidon2 over the Goldilocks field, as the venue verifies.
//!
//! The arithmetic comes from `goldilocks-crypto` and `poseidon-hash`, pinned
//! to exact versions. Their own `sign` is not used, and nothing outside this
//! module chooses a signature nonce: a Schnorr signature reveals the key to
//! anyone holding a second signature made with the same nonce over another
//! message. Unofficial Lighter signing code that reused nonces leaked API keys
//! in November 2026. So each signature here:
//!
//! - takes a hedged nonce, `k = SHA3-512(domain, key, message, 32 fresh bytes
//!   from the OS) mod n`, rejecting zero. A failed or repeating random source
//!   still gives a different `k` for every message, and a repeated message
//!   still gets a fresh `k`;
//! - is refused if its `k` matches one this signer already used. `R = k·G`
//!   repeats exactly when `k` does, since `k` is reduced below the group
//!   order, so this needs no curve arithmetic of its own: computing `R` for
//!   the check doubled what the signature itself spent on it.
//!
//! A signature is not verified before it is sent: verifying cost twice the
//! signature, and the venue refuses one that does not verify
//! (`INVALID_SIGNATURE`), which stops the venue.
//!
//! The official signer (`lighter-go`, through `poseidon_crypto`) draws `k`
//! uniformly from Go's `crypto/rand`; the venue cannot tell the two apart.

use goldilocks_crypto::{Point, ScalarField};
use num_bigint::BigUint;
use sha3::{Digest, Sha3_256, Sha3_512};
use std::collections::{HashSet, VecDeque};
use std::sync::OnceLock;
use zeroize::Zeroize;

/// Separates these nonces from any other use of the key's hash.
const NONCE_DOMAIN: &[u8] = b"algo-mm/lighter/schnorr-nonce/v1";
/// Separates a nonce's fingerprint from any other hash of it.
const FINGERPRINT_DOMAIN: &[u8] = b"algo-mm/lighter/nonce-fingerprint/v1";
/// The ECgFp5 group order `n`, big-endian hex.
const ORDER_HEX: &str =
    "7ffffffd800000077ffffff1000000167fffffe6cfb80639e8885c39d724a09ce80fd996948bffe1";
/// How many nonces the repeat check remembers: a day of the busiest
/// strategy, at a few megabytes.
const NONCES_REMEMBERED: usize = 1_000_000;

/// Bytes of a scalar, field element, or hashed message.
pub(crate) const ELEMENT_BYTES: usize = 40;
pub(crate) const SIGNATURE_BYTES: usize = 80;

fn order() -> &'static BigUint {
    static ORDER: OnceLock<BigUint> = OnceLock::new();
    ORDER.get_or_init(|| {
        BigUint::parse_bytes(ORDER_HEX.as_bytes(), 16).expect("the group order is valid hex")
    })
}

/// A little-endian scalar's value, if it is canonical (below `n`).
fn canonical_scalar(bytes: &[u8]) -> Option<BigUint> {
    let value = BigUint::from_bytes_le(bytes);
    (value < *order()).then_some(value)
}

fn scalar_bytes(value: &BigUint) -> [u8; ELEMENT_BYTES] {
    let mut bytes = [0u8; ELEMENT_BYTES];
    let le = value.to_bytes_le();
    bytes[..le.len()].copy_from_slice(&le);
    bytes
}

/// One API key, signing as the exchange verifies.
pub(crate) struct LighterSigner {
    /// The private key: a canonical, non-zero scalar, little-endian.
    secret: [u8; ELEMENT_BYTES],
    public: [u8; ELEMENT_BYTES],
    /// A fingerprint of every recent nonce `k`, to refuse a repeat: a hash,
    /// so the nonces themselves are not kept.
    nonces: HashSet<[u8; 16]>,
    nonce_order: VecDeque<[u8; 16]>,
}

impl std::fmt::Debug for LighterSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LighterSigner")
            .field("public", &self.public_key_hex())
            .finish_non_exhaustive()
    }
}

impl Drop for LighterSigner {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl LighterSigner {
    /// The key from its hex, as Lighter's SDKs print it: 40 bytes,
    /// little-endian, with or without `0x`.
    pub(crate) fn new(private_key_hex: &str) -> Result<Self, String> {
        let digits = private_key_hex.trim();
        let digits = digits.strip_prefix("0x").unwrap_or(digits);
        let mut decoded =
            hex::decode(digits).map_err(|_| "the Lighter API private key is not hex".to_owned())?;
        if decoded.len() != ELEMENT_BYTES {
            let length = decoded.len();
            decoded.zeroize();
            return Err(format!(
                "the Lighter API private key is {length} bytes, not {ELEMENT_BYTES}"
            ));
        }
        let mut secret = [0u8; ELEMENT_BYTES];
        secret.copy_from_slice(&decoded);
        decoded.zeroize();
        let valid = canonical_scalar(&secret).is_some_and(|value| value != BigUint::ZERO);
        if !valid {
            secret.zeroize();
            return Err("the Lighter API private key is not a valid scalar".to_owned());
        }
        let scalar = ScalarField::from_bytes_le(&secret).expect("40 bytes");
        let public = Point::generator().mul(&scalar).encode().to_bytes_le();
        Ok(Self {
            secret,
            public,
            nonces: HashSet::new(),
            nonce_order: VecDeque::new(),
        })
    }

    /// The public key as the venue lists it (`apikeys`): lowercase hex,
    /// without `0x`.
    pub(crate) fn public_key_hex(&self) -> String {
        hex::encode(self.public)
    }

    /// Sign a transaction's 40-byte message hash. An error is fatal: the OS
    /// gave no randomness, or a nonce repeated.
    pub(crate) fn sign(
        &mut self,
        message: &[u8; ELEMENT_BYTES],
    ) -> Result<[u8; SIGNATURE_BYTES], String> {
        let mut fresh = [0u8; 32];
        getrandom::fill(&mut fresh)
            .map_err(|error| format!("no randomness from the OS to sign with: {error}"))?;
        let signature = self.sign_with_fresh_bytes(message, &fresh);
        fresh.zeroize();
        signature
    }

    /// [`Self::sign`] with its fresh bytes given: tests use it to show that
    /// even repeated randomness never repeats a nonce over two messages.
    fn sign_with_fresh_bytes(
        &mut self,
        message: &[u8; ELEMENT_BYTES],
        fresh: &[u8; 32],
    ) -> Result<[u8; SIGNATURE_BYTES], String> {
        let mut nonce = hedged_nonce(&self.secret, message, fresh)?;
        if let Err(error) = self.remember(&nonce) {
            nonce.zeroize();
            return Err(error);
        }
        // The one place a nonce reaches the arithmetic.
        let signed = goldilocks_crypto::sign_hashed_message(&self.secret, message, &nonce);
        nonce.zeroize();
        let signed =
            signed.map_err(|error| format!("cannot sign a Lighter transaction: {error}"))?;
        signed
            .try_into()
            .map_err(|_| "the Lighter signature is not 80 bytes".to_owned())
    }

    /// Record nonce `k`, refusing one already used.
    fn remember(&mut self, nonce: &[u8; ELEMENT_BYTES]) -> Result<(), String> {
        let key = nonce_fingerprint(nonce);
        if !self.nonces.insert(key) {
            return Err(
                "a Lighter signature nonce repeated; refusing to sign, since two signatures \
                 with one nonce reveal the API key"
                    .to_owned(),
            );
        }
        self.nonce_order.push_back(key);
        if self.nonce_order.len() > NONCES_REMEMBERED
            && let Some(oldest) = self.nonce_order.pop_front()
        {
            self.nonces.remove(&oldest);
        }
        Ok(())
    }
}

/// The first 16 bytes of `SHA3-256(domain, k)`. Two different nonces share
/// one with probability 2^-128, which would only refuse a signature.
fn nonce_fingerprint(nonce: &[u8; ELEMENT_BYTES]) -> [u8; 16] {
    let mut hasher = Sha3_256::new();
    hasher.update(FINGERPRINT_DOMAIN);
    hasher.update(nonce);
    let mut digest = hasher.finalize();
    let mut fingerprint = [0u8; 16];
    fingerprint.copy_from_slice(&digest[..16]);
    digest.as_mut_slice().zeroize();
    fingerprint
}

/// `SHA3-512(domain, key, message, fresh) mod n`: canonical and non-zero.
/// Reducing 512 bits modulo the 319-bit order leaves no measurable bias.
fn hedged_nonce(
    secret: &[u8; ELEMENT_BYTES],
    message: &[u8; ELEMENT_BYTES],
    fresh: &[u8; 32],
) -> Result<[u8; ELEMENT_BYTES], String> {
    let mut hasher = Sha3_512::new();
    hasher.update(NONCE_DOMAIN);
    hasher.update(secret);
    hasher.update(message);
    hasher.update(fresh);
    let mut digest = hasher.finalize();
    let value = BigUint::from_bytes_le(&digest) % order();
    digest.as_mut_slice().zeroize();
    if value == BigUint::ZERO {
        return Err("the Lighter signature nonce came out zero".to_owned());
    }
    Ok(scalar_bytes(&value))
}

/// Whether `signature` signs `message` for `public`, as the venue checks it:
/// both halves canonical, and `e = H(s·G + e·pk, m)`. Tests check our
/// signatures with it; nothing verifies them before they are sent.
#[cfg(test)]
pub(crate) fn verify(
    public: &[u8; ELEMENT_BYTES],
    message: &[u8; ELEMENT_BYTES],
    signature: &[u8; SIGNATURE_BYTES],
) -> bool {
    let (s, e) = signature.split_at(ELEMENT_BYTES);
    canonical_scalar(s).is_some()
        && canonical_scalar(e).is_some()
        && matches!(
            goldilocks_crypto::verify_signature(signature, message, public),
            Ok(true)
        )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A key the official signer generated for these tests (`GenerateAPIKey`
    /// in the `lighter-sdk` 1.2.0 shared library). It is registered nowhere.
    pub(crate) const TEST_KEY: &str =
        "0x81209612dbbed60bd97e24ca1b1d9a03bb5859c12f8f0e2a955b672534d2f6aef9c90cadd5e7c071";
    /// The public key the official signer printed for it.
    pub(crate) const TEST_PUBLIC_KEY: &str =
        "bb016b3f98872c2db007eec1448c8397be056570d465c77a67f592e34ac9c7b93ca5334b8c7100c9";

    fn message(seed: u8) -> [u8; ELEMENT_BYTES] {
        // Small limbs, so every element is canonical.
        let mut message = [0u8; ELEMENT_BYTES];
        for (index, byte) in message.iter_mut().enumerate() {
            if index % 8 < 7 {
                *byte = seed.wrapping_mul(31).wrapping_add(index as u8);
            }
        }
        message
    }

    #[test]
    fn the_public_key_matches_the_official_signer() {
        let signer = LighterSigner::new(TEST_KEY).unwrap();
        assert_eq!(signer.public_key_hex(), TEST_PUBLIC_KEY);
        assert!(
            !format!("{signer:?}").contains("8120961"),
            "Debug prints the key"
        );
    }

    #[test]
    fn a_key_that_is_not_a_scalar_is_refused() {
        for key in ["0x00", &"00".repeat(40), &"ff".repeat(40), "zz"] {
            assert!(LighterSigner::new(key).is_err(), "{key}");
        }
    }

    /// The nonce is fresh per signature: one message signed twice gives two
    /// different signatures, and both verify.
    #[test]
    fn signing_one_message_twice_gives_two_valid_signatures() {
        let mut signer = LighterSigner::new(TEST_KEY).unwrap();
        let public = signer.public;
        let one = message(1);
        let first = signer.sign(&one).unwrap();
        let second = signer.sign(&one).unwrap();
        assert_ne!(first, second);
        assert!(verify(&public, &one, &first));
        assert!(verify(&public, &one, &second));
        let mut tampered = first;
        tampered[0] ^= 1;
        assert!(!verify(&public, &one, &tampered));
        assert!(!verify(&public, &message(2), &first));
    }

    /// No commitment repeats over many signatures, and every signature
    /// verifies. A repeat would give away the key: two signatures over
    /// different messages with one nonce give `x = (s2 - s1) / (e1 - e2)`.
    #[test]
    fn commitments_never_repeat() {
        let mut signer = LighterSigner::new(TEST_KEY).unwrap();
        let public = signer.public;
        let mut seen = HashSet::new();
        for index in 0..300u32 {
            let message = message((index % 3) as u8);
            let signature = signer.sign(&message).unwrap();
            assert!(verify(&public, &message, &signature));
            // `R = s·G + e·pk`, recovered from the signature itself.
            let s = ScalarField::from_bytes_le(&signature[..40]).unwrap();
            let e = ScalarField::from_bytes_le(&signature[40..]).unwrap();
            let pk =
                Point::decode(&poseidon_hash::Fp5Element::from_bytes_le(&public).unwrap()).unwrap();
            let r = Point::generator()
                .mul(&s)
                .add(&pk.mul(&e))
                .encode()
                .to_bytes_le();
            assert!(seen.insert(r), "commitment repeated at signature {index}");
        }
        assert_eq!(signer.nonces.len(), 300);
    }

    /// Even if the OS returned the same bytes every time, two messages get two
    /// nonces; the same message with the same bytes would get the same nonce,
    /// and the signer refuses to make that second signature.
    #[test]
    fn repeated_randomness_never_repeats_a_nonce_over_two_messages() {
        let mut signer = LighterSigner::new(TEST_KEY).unwrap();
        let stuck = [7u8; 32];
        let a = hedged_nonce(&signer.secret, &message(1), &stuck).unwrap();
        let b = hedged_nonce(&signer.secret, &message(2), &stuck).unwrap();
        assert_ne!(a, b);
        signer.sign_with_fresh_bytes(&message(1), &stuck).unwrap();
        signer.sign_with_fresh_bytes(&message(2), &stuck).unwrap();
        let error = signer
            .sign_with_fresh_bytes(&message(1), &stuck)
            .unwrap_err();
        assert!(error.contains("nonce repeated"), "{error}");
    }
}
