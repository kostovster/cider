//! Calendar-feed token generation and verification.
//!
//! Calendar applications subscribing to the public `GET /api/calendar.ics` feed
//! cannot send an `X-API-Key` header, so the feed authenticates by a dedicated
//! revocable token carried in the query string. These tokens are operator-level
//! credentials with their own table and lifecycle — distinct from the
//! user-scoped api keys — but they share the exact same cryptographic shape:
//! high-entropy random tokens fingerprinted with keyed HMAC-SHA256 (NOT argon2,
//! which is for low-entropy passwords), verified by recomputing the HMAC and
//! comparing in constant time.

use argon2::password_hash::rand_core::{OsRng, RngCore};
use base64ct::{Base64UrlUnpadded, Encoding};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::auth::api_key::hmac_fingerprint;
use crate::config::SECRET_DISPLAY;

// Distinct from the api-key `ck_` marker so a leaked calendar token is greppable and never confused with an api key.
const TOKEN_PREFIX: &str = "cal_";
// 32 bytes → 43 base64url chars of entropy.
const TOKEN_RANDOM_BYTES: usize = 32;
// Number of leading characters of the random portion (the part AFTER `cal_`) stored as the lookup `prefix`.
const PREFIX_LEN: usize = 8;

/// A freshly-minted calendar-feed token.
///
/// The `plaintext` is shown to the operator exactly once and wrapped in
/// [`Zeroizing`] so it is scrubbed from memory on drop; only `token_hash` and
/// `prefix` are persisted.
pub struct GeneratedCalendarToken {
    /// Full plaintext token (`cal_` + 43 base64url chars). Shown once, never
    /// stored. Zeroized on drop.
    pub plaintext: Zeroizing<String>,
    /// base64url-encoded HMAC-SHA256 of the plaintext under the server key.
    /// This is what gets persisted and compared on verification.
    pub token_hash: String,
    /// First `PREFIX_LEN` characters of the random portion (the characters
    /// immediately AFTER the `cal_` marker). Indexed by storage for fast lookup.
    pub prefix: String,
}

impl GeneratedCalendarToken {
    /// Mint a new calendar-feed token fingerprinted under `hmac_key`.
    pub fn mint(hmac_key: &[u8]) -> Self {
        let mut random = Zeroizing::new([0_u8; TOKEN_RANDOM_BYTES]);
        OsRng.fill_bytes(&mut *random);
        let random_b64 = Zeroizing::new(Base64UrlUnpadded::encode_string(&*random));
        let plaintext = Zeroizing::new(format!("{TOKEN_PREFIX}{}", *random_b64));
        let prefix = random_b64.chars().take(PREFIX_LEN).collect();
        let token_hash = hmac_fingerprint(hmac_key, plaintext.as_bytes());
        Self {
            plaintext,
            token_hash,
            prefix,
        }
    }
}

impl std::fmt::Debug for GeneratedCalendarToken {
    /// Redacts `plaintext` — `Zeroizing<String>`'s own `Debug` forwards to the
    /// inner `String`, so a derived `Debug` would print the secret. The hash and
    /// non-secret prefix are safe to show.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedCalendarToken")
            .field("plaintext", &SECRET_DISPLAY)
            .field("token_hash", &self.token_hash)
            .field("prefix", &self.prefix)
            .finish()
    }
}

/// Extract the storage lookup `prefix` from a presented plaintext token.
///
/// Returns the `PREFIX_LEN` leading characters of the random portion (the
/// part after the `TOKEN_PREFIX` marker), matching a minted token's `prefix`.
/// Returns `None` when the input lacks the `cal_` marker or has fewer than
/// `PREFIX_LEN` random characters — both signal a malformed token the caller
/// should reject without a DB round-trip.
#[must_use]
pub fn lookup_prefix(plaintext: &str) -> Option<String> {
    let random = plaintext.strip_prefix(TOKEN_PREFIX)?;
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
pub fn verify_calendar_token(plain: &str, stored_hash: &str, hmac_key: &[u8]) -> bool {
    hmac_fingerprint(hmac_key, plain.as_bytes())
        .as_bytes()
        .ct_eq(stored_hash.as_bytes())
        .into()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        GeneratedCalendarToken, PREFIX_LEN, TOKEN_PREFIX, lookup_prefix, verify_calendar_token,
    };

    const KEY: &[u8] = b"server-hmac-key-material";

    #[test]
    fn generated_plaintext_carries_the_prefix() {
        let t = GeneratedCalendarToken::mint(KEY);
        assert!(
            t.plaintext.starts_with(TOKEN_PREFIX),
            "plaintext must start with {TOKEN_PREFIX}"
        );
    }

    #[test]
    fn stored_prefix_is_leading_chars_after_the_marker() {
        let t = GeneratedCalendarToken::mint(KEY);
        let random_part = t.plaintext.strip_prefix(TOKEN_PREFIX).expect("has prefix");
        let expected: String = random_part.chars().take(PREFIX_LEN).collect();
        assert_eq!(expected, t.prefix);
        assert_eq!(PREFIX_LEN, t.prefix.chars().count());
    }

    #[test]
    fn verify_accepts_the_matching_plaintext() {
        let t = GeneratedCalendarToken::mint(KEY);
        assert!(verify_calendar_token(&t.plaintext, &t.token_hash, KEY));
    }

    #[test]
    fn verify_rejects_a_wrong_plaintext() {
        let t = GeneratedCalendarToken::mint(KEY);
        assert!(!verify_calendar_token(
            "cal_not-the-real-token",
            &t.token_hash,
            KEY
        ));
    }

    #[test]
    fn verify_rejects_under_a_different_hmac_key() {
        let t = GeneratedCalendarToken::mint(KEY);
        assert!(!verify_calendar_token(
            &t.plaintext,
            &t.token_hash,
            b"other-key"
        ));
    }

    #[test]
    fn two_generations_differ() {
        let a = GeneratedCalendarToken::mint(KEY);
        let b = GeneratedCalendarToken::mint(KEY);
        assert_ne!(*a.plaintext, *b.plaintext, "random tokens must not collide");
        assert_ne!(a.token_hash, b.token_hash);
    }

    #[test]
    fn hash_is_not_the_plaintext() {
        let t = GeneratedCalendarToken::mint(KEY);
        assert_ne!(
            *t.plaintext, t.token_hash,
            "stored hash must not equal the plaintext"
        );
    }

    #[test]
    fn marker_is_distinct_from_the_api_key_marker() {
        let t = GeneratedCalendarToken::mint(KEY);
        assert!(
            !t.plaintext.starts_with("ck_"),
            "calendar token must not reuse the api-key marker",
        );
    }

    #[test]
    fn lookup_prefix_matches_the_stored_prefix() {
        let t = GeneratedCalendarToken::mint(KEY);
        assert_eq!(Some(t.prefix), lookup_prefix(&t.plaintext));
    }

    #[test]
    fn lookup_prefix_rejects_a_token_without_the_marker() {
        assert_eq!(None, lookup_prefix("ck_some-api-key"));
        assert_eq!(None, lookup_prefix("no-marker-here"));
    }

    #[test]
    fn lookup_prefix_rejects_a_too_short_token() {
        assert_eq!(None, lookup_prefix("cal_abc"));
    }

    #[test]
    fn debug_redacts_the_plaintext() {
        let t = GeneratedCalendarToken::mint(KEY);
        let rendered = format!("{t:?}");
        assert!(
            !rendered.contains(t.plaintext.as_str()),
            "Debug must not leak the plaintext: {rendered}",
        );
        assert!(rendered.contains("<redacted>"), "plaintext is redacted");
    }
}
