//! CSRF token verification.
//!
//! Compares a request-supplied token against the session-bound token in
//! constant time, so a timing side-channel cannot reveal how many leading
//! bytes matched.

use subtle::ConstantTimeEq;

use crate::auth::session::Session;

/// Whether `header_token` matches the session's bound CSRF token.
///
/// The comparison is constant-time in the length of the inputs even when their
/// lengths differ — a length mismatch does not short-circuit, so no early
/// return leaks the boundary.
#[must_use]
pub fn verify_csrf(session: &Session, header_token: &str) -> bool {
    session
        .csrf_token
        .as_bytes()
        .ct_eq(header_token.as_bytes())
        .into()
}

/// Constant-time equality of a double-submit CSRF pair: the value carried in a
/// non-`HttpOnly` cookie versus the value echoed in a request header.
///
/// Both come from the client, but a
/// cross-site attacker can neither read the cookie value (cross-origin) nor set
/// the custom header, so equality proves same-origin intent.
///
/// Rejects an empty token outright (an absent/empty cookie must never satisfy
/// the check) and otherwise compares in constant time — a length mismatch does
/// not short-circuit.
#[must_use]
pub fn verify_double_submit(cookie_token: &str, header_token: &str) -> bool {
    if cookie_token.is_empty() {
        return false;
    }
    cookie_token
        .as_bytes()
        .ct_eq(header_token.as_bytes())
        .into()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{verify_csrf, verify_double_submit};
    use crate::auth::session::Session;

    fn session_with_csrf(csrf: &str) -> Session {
        Session {
            id: "sid".to_owned(),
            user_id: 1,
            created_at: 0,
            last_seen_at: 0,
            expires_at: 100,
            csrf_token: csrf.to_owned(),
            user_agent: None,
            ip: None,
        }
    }

    #[test]
    fn matching_token_verifies() {
        let s = session_with_csrf("a-real-csrf-token-value");
        assert!(verify_csrf(&s, "a-real-csrf-token-value"));
    }

    #[test]
    fn different_token_of_same_length_fails() {
        let s = session_with_csrf("aaaaaaaaaaaaaaaaaaaaaaa");
        assert!(!verify_csrf(&s, "bbbbbbbbbbbbbbbbbbbbbbb"));
    }

    #[test]
    fn shorter_token_fails() {
        let s = session_with_csrf("a-real-csrf-token-value");
        assert!(!verify_csrf(&s, "short"));
    }

    #[test]
    fn longer_token_fails() {
        let s = session_with_csrf("short");
        assert!(!verify_csrf(&s, "a-much-longer-token-than-stored"));
    }

    #[test]
    fn empty_header_against_nonempty_token_fails() {
        let s = session_with_csrf("nonempty");
        assert!(!verify_csrf(&s, ""));
    }

    #[test]
    fn empty_against_empty_verifies() {
        let s = session_with_csrf("");
        assert!(verify_csrf(&s, ""));
    }

    #[test]
    fn double_submit_matching_pair_verifies() {
        assert!(verify_double_submit(
            "a-real-csrf-token-value",
            "a-real-csrf-token-value"
        ));
    }

    #[test]
    fn double_submit_mismatched_pair_fails() {
        assert!(!verify_double_submit(
            "aaaaaaaaaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbb"
        ));
    }

    #[test]
    fn double_submit_differing_lengths_fail() {
        assert!(!verify_double_submit("a-real-csrf-token-value", "short"));
        assert!(!verify_double_submit("short", "a-much-longer-token-value"));
    }

    #[test]
    fn double_submit_empty_cookie_never_verifies() {
        // An absent/empty cookie must never satisfy the check, even against an
        // empty header — otherwise a request with no CSRF cookie would pass.
        assert!(!verify_double_submit("", ""));
        assert!(!verify_double_submit("", "anything"));
    }
}
