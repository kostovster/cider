//! API-key generation and verification.
//!
//! API keys are high-entropy random tokens, so they are NOT stretched with
//! argon2 (that is for low-entropy passwords, and a per-request memory-hard KDF
//! is a DoS vector). They are fingerprinted with keyed HMAC-SHA256 instead;
//! verification recomputes the HMAC and compares in constant time.

use std::fmt;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use base64ct::{Base64UrlUnpadded, Encoding};
use hmac::{Hmac, Mac};
use sha2_hmac::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::config::SECRET_DISPLAY;

// Fixed plaintext prefix marking a cider API key. Mirrors the `sk_`/`ck_` convention of comparable services so a leaked key is greppable.
const KEY_PREFIX: &str = "ck_";
// Random bytes behind the prefix. 32 bytes → 43 base64url chars of entropy.
const KEY_RANDOM_BYTES: usize = 32;
// Number of leading characters of the random portion (the part AFTER `ck_`) stored as the lookup `prefix`.
const PREFIX_LEN: usize = 8;

type HmacSha256 = Hmac<Sha256>;

/// A freshly-minted API key.
///
/// The `plaintext` is shown to the operator exactly once and wrapped in
/// [`Zeroizing`] so it is scrubbed from memory on drop; only `key_hash` and
/// `prefix` are persisted. `Debug` redacts the `plaintext`.
pub struct GeneratedApiKey {
    /// Full plaintext key (`ck_` + 43 base64url chars). Shown once, never
    /// stored. Zeroized on drop.
    pub plaintext: Zeroizing<String>,
    /// base64url-encoded HMAC-SHA256 of the plaintext under the server key.
    /// This is what gets persisted and compared on verification.
    pub key_hash: String,
    /// First `PREFIX_LEN` characters of the random portion (the characters
    /// immediately AFTER the `ck_` marker). Indexed by storage for fast lookup.
    pub prefix: String,
}

impl GeneratedApiKey {
    /// Mint a new API key fingerprinted under `hmac_key`.
    pub fn mint(hmac_key: &[u8]) -> Self {
        let mut random = Zeroizing::new([0_u8; KEY_RANDOM_BYTES]);
        OsRng.fill_bytes(&mut *random);
        let random_b64 = Zeroizing::new(Base64UrlUnpadded::encode_string(&*random));
        let plaintext = Zeroizing::new(format!("{KEY_PREFIX}{}", *random_b64));
        let prefix = random_b64.chars().take(PREFIX_LEN).collect();
        let key_hash = hmac_fingerprint(hmac_key, plaintext.as_bytes());
        Self {
            plaintext,
            key_hash,
            prefix,
        }
    }
}

impl fmt::Debug for GeneratedApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeneratedApiKey")
            .field("plaintext", &SECRET_DISPLAY)
            .field("key_hash", &self.key_hash)
            .field("prefix", &self.prefix)
            .finish()
    }
}

/// Extract the storage lookup `prefix` from a presented plaintext key.
///
/// Returns `None` when the input lacks the `ck_` marker or has
/// fewer than `PREFIX_LEN` random characters — both signal a malformed key
/// the caller should reject without a DB round-trip.
#[must_use]
pub fn lookup_prefix(plaintext: &str) -> Option<String> {
    let random = plaintext.strip_prefix(KEY_PREFIX)?;
    let prefix: String = random.chars().take(PREFIX_LEN).collect();
    if prefix.chars().count() == PREFIX_LEN {
        Some(prefix)
    } else {
        None
    }
}

/// Whether `plain` matches `stored_hash` under `hmac_key`. The recomputed HMAC
/// is compared against `stored_hash` in constant time.
#[must_use]
pub fn verify_api_key(plain: &str, stored_hash: &str, hmac_key: &[u8]) -> bool {
    hmac_fingerprint(hmac_key, plain.as_bytes())
        .as_bytes()
        .ct_eq(stored_hash.as_bytes())
        .into()
}

/// base64url-encoded HMAC-SHA256 of `message` under `key`.
pub(crate) fn hmac_fingerprint(key: &[u8], message: &[u8]) -> String {
    let Ok(mut mac) = <HmacSha256 as Mac>::new_from_slice(key) else {
        unreachable!("invariant: HMAC-SHA256 accepts a key of any length");
    };
    mac.update(message);
    Base64UrlUnpadded::encode_string(&mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{GeneratedApiKey, KEY_PREFIX, PREFIX_LEN, lookup_prefix, verify_api_key};

    const KEY: &[u8] = b"server-hmac-key-material";

    #[test]
    fn generated_plaintext_carries_the_prefix() {
        let k = GeneratedApiKey::mint(KEY);
        assert!(
            k.plaintext.starts_with(KEY_PREFIX),
            "plaintext must start with {KEY_PREFIX}"
        );
    }

    #[test]
    fn stored_prefix_is_leading_chars_after_the_marker() {
        let k = GeneratedApiKey::mint(KEY);
        let random_part = k.plaintext.strip_prefix(KEY_PREFIX).expect("has prefix");
        let expected: String = random_part.chars().take(PREFIX_LEN).collect();
        assert_eq!(expected, k.prefix);
        assert_eq!(PREFIX_LEN, k.prefix.chars().count());
    }

    #[test]
    fn verify_accepts_the_matching_plaintext() {
        let k = GeneratedApiKey::mint(KEY);
        assert!(verify_api_key(&k.plaintext, &k.key_hash, KEY));
    }

    #[test]
    fn verify_rejects_a_wrong_plaintext() {
        let k = GeneratedApiKey::mint(KEY);
        assert!(!verify_api_key("ck_not-the-real-key", &k.key_hash, KEY));
    }

    #[test]
    fn verify_rejects_under_a_different_hmac_key() {
        let k = GeneratedApiKey::mint(KEY);
        assert!(!verify_api_key(&k.plaintext, &k.key_hash, b"other-key"));
    }

    #[test]
    fn two_generations_differ() {
        let a = GeneratedApiKey::mint(KEY);
        let b = GeneratedApiKey::mint(KEY);
        assert_ne!(*a.plaintext, *b.plaintext, "random keys must not collide");
        assert_ne!(a.key_hash, b.key_hash);
    }

    #[test]
    fn hash_is_not_the_plaintext() {
        let k = GeneratedApiKey::mint(KEY);
        assert_ne!(
            *k.plaintext, k.key_hash,
            "stored hash must not equal the plaintext"
        );
    }

    #[test]
    fn verify_against_empty_stored_hash_is_false() {
        let k = GeneratedApiKey::mint(KEY);
        assert!(!verify_api_key(&k.plaintext, "", KEY));
    }

    #[test]
    fn lookup_prefix_matches_the_stored_prefix() {
        let k = GeneratedApiKey::mint(KEY);
        assert_eq!(Some(k.prefix), lookup_prefix(&k.plaintext));
    }

    #[test]
    fn lookup_prefix_rejects_a_key_without_the_marker() {
        assert_eq!(None, lookup_prefix("no-marker-here"));
    }

    #[test]
    fn lookup_prefix_rejects_a_too_short_key() {
        assert_eq!(None, lookup_prefix("ck_abc"));
    }

    #[test]
    fn debug_redacts_the_plaintext() {
        let k = GeneratedApiKey::mint(KEY);
        let rendered = format!("{k:?}");
        assert!(
            !rendered.contains(k.plaintext.as_str()),
            "Debug must not leak the plaintext: {rendered}",
        );
        assert!(rendered.contains("<redacted>"), "plaintext is redacted");
    }
}
