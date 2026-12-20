//! Argon2id password hashing and verification.
//!
//! Passwords are low-entropy secrets, so they are stretched with a
//! memory-hard KDF (argon2id) before storage. Hashes are stored as PHC
//! strings, which embed the parameters used to produce them — so a hash made
//! under one parameter set still verifies after the live parameters change.

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};

use crate::error::CiderError;

// Memory cost in KiB: 64 MiB. Above OWASP's interactive floor; cider runs as a single-operator daemon where a login is rare, so the cost is affordable.
const ARGON2_M_COST_KIB: u32 = 64 * 1024;
const ARGON2_T_COST: u32 = 3;
// Parallelism (lanes). One — the daemon does not parallelise a single hash.
const ARGON2_P_COST: u32 = 1;

// Verified against when no real hash exists so the login path performs exactly one argon2 verification regardless of whether the username exists — closing the username-existence timing oracle.
const DUMMY_PHC: &str = "$argon2id$v=19$m=65536,t=3,p=1$fjjQ24PMItj7KXZNzFkmxA$RCJedDxJl7aax9hcO9D5TLVBCgOHRib9CvUV+kYssZw";

// Built fallibly so a misconfigured parameter set surfaces as an `Err` at call time rather than a panic deep inside a request.
fn password_params() -> Result<Params, CiderError> {
    Params::new(ARGON2_M_COST_KIB, ARGON2_T_COST, ARGON2_P_COST, None)
        .map_err(|e| CiderError::Internal(format!("argon2 params: {e}")))
}

fn hasher() -> Result<Argon2<'static>, CiderError> {
    password_params().map(|params| Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hash `plain` into a PHC string with a fresh random salt.
///
/// # Errors
/// Returns [`CiderError::BadRequest`] when `plain` is empty, or
/// [`CiderError::Internal`] if hashing fails.
pub fn hash_password(plain: &str) -> Result<String, CiderError> {
    if plain.is_empty() {
        return Err(CiderError::BadRequest(
            "password must not be empty".to_owned(),
        ));
    }
    let salt = SaltString::generate(&mut OsRng);
    hasher().and_then(|argon2| {
        argon2
            .hash_password(plain.as_bytes(), &salt)
            .map(|hash| hash.to_string())
            .map_err(|e| CiderError::Internal(format!("argon2 hash: {e}")))
    })
}

/// Verify `plain` against a stored PHC string.
///
/// Uses the parameters embedded in that string, not the current hashing
/// parameters. Returns `false` for a non-match, and for a malformed, empty, or
/// foreign hash.
#[must_use]
pub fn verify_password(plain: &str, phc: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(plain.as_bytes(), &parsed)
            .is_ok()
    })
}

/// Whether `plain` matches `stored`, at the cost of exactly one argon2
/// verification whatever `stored` holds: a missing or unparsable stored hash
/// is verified against a decoy and never matches.
#[must_use]
pub fn verify_password_or_dummy(stored: Option<&str>, plain: &str) -> bool {
    verify_once(&Argon2::default(), stored, plain)
}

fn verify_once<V>(verifier: &V, stored: Option<&str>, plain: &str) -> bool
where
    V: PasswordVerifier,
{
    let stored_hash = stored.and_then(|phc| PasswordHash::new(phc).ok());
    let is_stored = stored_hash.is_some();
    let matched = stored_hash
        .or_else(|| PasswordHash::new(DUMMY_PHC).ok())
        .is_some_and(|hash| verifier.verify_password(plain.as_bytes(), &hash).is_ok());
    is_stored && matched
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::cell::Cell;

    use argon2::password_hash::{self, PasswordHash, PasswordVerifier};

    use super::{
        DUMMY_PHC, hash_password, password_params, verify_once, verify_password,
        verify_password_or_dummy,
    };

    #[test]
    fn params_construct_without_panicking() {
        assert!(
            password_params().is_ok(),
            "compile-time argon2 params must be valid"
        );
    }

    #[test]
    fn dummy_decoy_is_a_well_formed_phc_string() {
        assert!(
            PasswordHash::new(DUMMY_PHC).is_ok(),
            "decoy must parse so the dummy-verify path runs a real argon2 verification",
        );
    }

    #[test]
    fn hash_then_verify_round_trips() {
        let phc = hash_password("correct horse battery staple").expect("hash");
        assert!(verify_password("correct horse battery staple", &phc));
        assert!(!verify_password("wrong password", &phc));
    }

    #[test]
    fn hash_is_argon2id_phc_with_a_salt() {
        let phc = hash_password("pw").expect("hash");
        assert!(
            phc.starts_with("$argon2id$"),
            "expected argon2id PHC, got {phc}"
        );
    }

    #[test]
    fn empty_password_is_rejected_for_hashing() {
        assert!(
            hash_password("").is_err(),
            "empty password must not be hashable"
        );
    }

    #[test]
    fn two_hashes_of_the_same_password_differ_by_salt() {
        let a = hash_password("same").expect("hash a");
        let b = hash_password("same").expect("hash b");
        assert_ne!(
            a, b,
            "random salt must make identical passwords hash differently"
        );
    }

    #[test]
    fn verify_against_malformed_hash_is_false_not_error() {
        assert!(!verify_password("pw", "not-a-phc-string"));
        assert!(!verify_password("pw", ""));
        assert!(!verify_password("pw", "$argon2id$garbage"));
    }

    #[test]
    fn verify_honours_embedded_params_not_live_params() {
        use argon2::password_hash::rand_core::OsRng;
        use argon2::password_hash::{PasswordHasher, SaltString};
        use argon2::{Algorithm, Argon2, Params, Version};

        // A hash minted under DIFFERENT (lower) params than the live ones must
        // still verify, because verification reads the params embedded in the
        // PHC string rather than the current `password_params`.
        let params = Params::new(19_456, 2, 1, None).expect("legacy params");
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let salt = SaltString::generate(&mut OsRng);
        let legacy = argon2
            .hash_password(b"portable", &salt)
            .expect("legacy hash")
            .to_string();
        assert!(
            legacy.contains("m=19456,t=2,p=1"),
            "expected legacy params in {legacy}"
        );
        assert!(verify_password("portable", &legacy));
    }

    #[test]
    fn or_dummy_matches_only_a_real_stored_hash() {
        let phc = hash_password("real").expect("hash");
        assert!(verify_password_or_dummy(Some(&phc), "real"));
        assert!(!verify_password_or_dummy(Some(&phc), "nope"));
    }

    #[test]
    fn or_dummy_with_no_stored_hash_is_always_false() {
        assert!(!verify_password_or_dummy(None, "any password"));
        assert!(!verify_password_or_dummy(None, ""));
    }

    #[test]
    fn or_dummy_runs_one_verification_whatever_is_stored_and_matches_only_a_parsed_hash() {
        let stored_values = [
            None,
            Some("!apikey-owner-no-login"),
            Some("!plex-migrated-no-login"),
            Some(""),
            Some(DUMMY_PHC),
        ];

        let outcomes: Vec<(Option<&str>, usize, bool)> = stored_values
            .into_iter()
            .map(|stored| {
                let verifier = AcceptingVerifier::default();
                let matched = verify_once(&verifier, stored, "any password");
                (stored, verifier.calls.get(), matched)
            })
            .collect();

        assert_eq!(
            vec![
                (None, 1, false),
                (Some("!apikey-owner-no-login"), 1, false),
                (Some("!plex-migrated-no-login"), 1, false),
                (Some(""), 1, false),
                (Some(DUMMY_PHC), 1, true),
            ],
            outcomes,
            "every stored value costs exactly one verification, and only a stored hash that \
             parses can match",
        );
    }

    #[derive(Default)]
    struct AcceptingVerifier {
        calls: Cell<usize>,
    }

    impl PasswordVerifier for AcceptingVerifier {
        fn verify_password(
            &self,
            _password: &[u8],
            _hash: &PasswordHash<'_>,
        ) -> password_hash::Result<()> {
            self.calls.set(self.calls.get() + 1);
            Ok(())
        }
    }
}
