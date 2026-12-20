//! Opaque server-side sessions and the persistence contract for them.
//!
//! A [`Session`] is a pure DTO; minting is clock-free ([`Session::new_random`]
//! takes `now` as a parameter). Persistence is abstracted by [`SessionStore`],
//! implemented in `cider-storage`. The trait documents the lookup/touch/expiry contract the
//! implementation must honour precisely, since this crate cannot test it.

use std::fmt;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use async_trait::async_trait;
use base64ct::{Base64UrlUnpadded, Encoding};
use zeroize::Zeroizing;

use crate::config::SECRET_DISPLAY;
use crate::error::CiderError;

// 32 bytes = 256 bits of entropy, well beyond guessing.
const TOKEN_BYTES: usize = 32;

/// A server-side session.
///
/// Pure data-transfer type — public fields per the DTO exception to
/// *Encapsulate struct data*. Mirrors `cider-storage`'s `SessionRecord`
/// field-for-field so the store can map between them directly. `Debug` redacts
/// the `id` and the `csrf_token`.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// Opaque session id (the cookie value). base64url, no padding.
    pub id: String,
    /// Owning user id.
    pub user_id: i64,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last activity time, Unix seconds.
    pub last_seen_at: i64,
    /// Absolute expiry, Unix seconds.
    pub expires_at: i64,
    /// CSRF token bound to this session. base64url, no padding; distinct from
    /// `id` so leaking one does not leak the other.
    pub csrf_token: String,
    /// Originating user agent, if captured.
    pub user_agent: Option<String>,
    /// Originating IP, if captured.
    pub ip: Option<String>,
}

impl Session {
    /// Mint a session with a random `id` and a separate random `csrf_token`,
    /// both `TOKEN_BYTES` of `OsRng` entropy base64url-encoded. `created_at`
    /// and `last_seen_at` are set to `now`; `expires_at` to `now + ttl_secs`.
    /// Clock-free by design — the caller supplies `now`.
    #[must_use]
    pub fn new_random(
        user_id: i64,
        ttl_secs: i64,
        now: i64,
        user_agent: Option<String>,
        ip: Option<String>,
    ) -> Self {
        Self {
            id: random_token(),
            user_id,
            created_at: now,
            last_seen_at: now,
            expires_at: now + ttl_secs,
            csrf_token: random_token(),
            user_agent,
            ip,
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("id", &SECRET_DISPLAY)
            .field("user_id", &self.user_id)
            .field("created_at", &self.created_at)
            .field("last_seen_at", &self.last_seen_at)
            .field("expires_at", &self.expires_at)
            .field("csrf_token", &SECRET_DISPLAY)
            .field("user_agent", &self.user_agent)
            .field("ip", &self.ip)
            .finish()
    }
}

/// `TOKEN_BYTES` (32) of OS entropy, base64url-encoded without padding.
#[must_use]
pub fn random_token() -> String {
    let mut bytes = Zeroizing::new([0_u8; TOKEN_BYTES]);
    OsRng.fill_bytes(&mut *bytes);
    Base64UrlUnpadded::encode_string(&*bytes)
}

/// Persistence contract for [`Session`]s.
///
/// The contract below is normative — the implementation MUST honour
/// it exactly.
#[async_trait]
pub trait SessionStore: Send + Sync {
    /// Mint and persist a new session for `user_id`, expiring `ttl_secs` after
    /// `now`. The store generates the id/CSRF token via [`Session::new_random`]
    /// (or an equivalent CSPRNG path) and returns the stored value.
    async fn create_session(
        &self,
        user_id: i64,
        ttl_secs: i64,
        now: i64,
        user_agent: Option<String>,
        ip: Option<String>,
    ) -> Result<Session, CiderError>;

    /// Look up a live session by `id`.
    ///
    /// Contract:
    /// - Returns `Ok(None)` if no row matches `id` OR the row is expired
    ///   (`expires_at <= now`).
    /// - On an expired hit the store MUST NOT update `last_seen_at` (an expired
    ///   session is dead; touching it would resurrect the sliding window).
    /// - On a live hit the store updates `last_seen_at` to `now` AT MOST once
    ///   per [`LAST_USE_RESOLUTION_SECS`](super::LAST_USE_RESOLUTION_SECS): only
    ///   when `now - last_seen_at >= LAST_USE_RESOLUTION_SECS`, else it returns
    ///   the row unchanged. The returned `Session` reflects the post-touch
    ///   `last_seen_at`.
    async fn lookup_session(&self, id: &str, now: i64) -> Result<Option<Session>, CiderError>;

    /// Revoke a single session by `id`. Idempotent — revoking an absent id is
    /// `Ok(())`, not an error.
    async fn revoke_session(&self, id: &str) -> Result<(), CiderError>;

    /// Revoke every session owned by `user_id` (e.g. force-logout on password
    /// change). Idempotent.
    async fn revoke_all_sessions(&self, user_id: i64) -> Result<(), CiderError>;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{Session, TOKEN_BYTES};
    use base64ct::{Base64UrlUnpadded, Encoding};

    fn decoded_len(token: &str) -> usize {
        Base64UrlUnpadded::decode_vec(token)
            .expect("token decodes as base64url-no-pad")
            .len()
    }

    #[test]
    fn new_random_sets_clock_fields_from_now() {
        let s = Session::new_random(7, 3600, 1_000, None, None);
        assert_eq!(7, s.user_id);
        assert_eq!(1_000, s.created_at);
        assert_eq!(1_000, s.last_seen_at);
        assert_eq!(4_600, s.expires_at);
    }

    #[test]
    fn new_random_carries_optional_metadata() {
        let s = Session::new_random(
            1,
            60,
            0,
            Some("agent/1.0".to_owned()),
            Some("203.0.113.7".to_owned()),
        );
        assert_eq!(Some("agent/1.0".to_owned()), s.user_agent);
        assert_eq!(Some("203.0.113.7".to_owned()), s.ip);
    }

    #[test]
    fn id_and_csrf_are_distinct() {
        let s = Session::new_random(1, 60, 0, None, None);
        assert_ne!(s.id, s.csrf_token, "id and csrf must be independent values");
    }

    #[test]
    fn id_and_csrf_each_decode_to_32_bytes() {
        let s = Session::new_random(1, 60, 0, None, None);
        assert_eq!(TOKEN_BYTES, decoded_len(&s.id));
        assert_eq!(TOKEN_BYTES, decoded_len(&s.csrf_token));
    }

    #[test]
    fn two_mints_produce_different_ids_and_csrf() {
        let a = Session::new_random(1, 60, 0, None, None);
        let b = Session::new_random(1, 60, 0, None, None);
        assert_ne!(a.id, b.id, "session ids must not collide");
        assert_ne!(a.csrf_token, b.csrf_token, "csrf tokens must not collide");
    }

    #[test]
    fn expiry_math_handles_zero_ttl() {
        let s = Session::new_random(1, 0, 500, None, None);
        assert_eq!(500, s.expires_at, "zero ttl expires at now");
    }

    #[test]
    fn debug_redacts_the_id_and_the_csrf_token() {
        let s = Session::new_random(7, 60, 0, Some("agent/1.0".to_owned()), None);
        assert_eq!(
            "Session { id: \"<redacted>\", user_id: 7, created_at: 0, last_seen_at: 0, \
             expires_at: 60, csrf_token: \"<redacted>\", user_agent: Some(\"agent/1.0\"), \
             ip: None }",
            format!("{s:?}"),
        );
    }
}
