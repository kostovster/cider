//! Who a request's credential names: an api key (`Authorization: Bearer`,
//! `X-API-Key`, or the `/ws` subprotocol) or a `cider_session` cookie.

use axum::http::header::{AUTHORIZATION, HeaderMap};
use cider_common::auth::csrf;
use cider_common::auth::session::{Session, SessionStore};
use cider_common::error::CiderError;
use cider_core::Role;
use cider_storage::{SqliteSessionStore, Storage};
use jiff::Timestamp;

use crate::auth_routes::SESSION_COOKIE;
use crate::cookies;
use crate::state::ApiKeyVerifier;

const BEARER_PREFIX: &str = "Bearer ";
const API_KEY_HEADER: &str = "x-api-key";
const CSRF_HEADER: &str = "x-csrf-token";

/// The account an api key or session named.
///
/// It never carries the credential itself.
#[derive(Debug, Clone)]
pub struct AuthenticatedUser {
    /// `users.id` of the account.
    pub user_id: i64,
}

/// A live session the request came with.
#[derive(Debug, Clone)]
pub struct SessionBinding(Session);

impl SessionBinding {
    #[must_use]
    pub(crate) fn id(&self) -> &str {
        &self.0.id
    }

    /// Whether the request's `X-CSRF-Token` header carries this session's CSRF
    /// token, compared in constant time.
    #[must_use]
    pub(crate) fn csrf_matches(&self, headers: &HeaderMap) -> bool {
        let presented = headers
            .get(CSRF_HEADER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        csrf::verify_csrf(&self.0, presented)
    }
}

/// A credential a request presented, not yet checked.
pub(crate) enum Credential {
    /// A plaintext api key.
    ApiKey(String),
    /// A `cider_session` cookie's session id.
    Session(String),
}

impl Credential {
    /// The api key in `Authorization: Bearer …`, else in `X-API-Key`.
    pub(crate) fn api_key(headers: &HeaderMap) -> Option<Self> {
        let bearer = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix(BEARER_PREFIX))
            .map(str::trim)
            .filter(|token| !token.is_empty());
        bearer
            .or_else(|| {
                headers
                    .get(API_KEY_HEADER)
                    .and_then(|value| value.to_str().ok())
                    .map(str::trim)
                    .filter(|token| !token.is_empty())
            })
            .map(|token| Self::ApiKey(token.to_owned()))
    }

    /// The non-empty `cider_session` cookie.
    pub(crate) fn session(headers: &HeaderMap) -> Option<Self> {
        cookies::read_cookie(headers, SESSION_COOKIE)
            .filter(|id| !id.is_empty())
            .map(Self::Session)
    }

    /// What an HTTP layer reads, in its order: the api key, then the session.
    pub(crate) fn over_http(headers: &HeaderMap) -> impl Iterator<Item = Self> + use<> {
        Self::api_key(headers)
            .into_iter()
            .chain(Self::session(headers))
    }
}

/// The account a live credential names.
#[derive(Debug)]
pub(crate) struct Principal {
    pub(crate) user_id: i64,
    pub(crate) role: Role,
    /// The session, when the credential was a session cookie.
    pub(crate) session: Option<SessionBinding>,
}

impl Principal {
    pub(crate) fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }
}

/// The first credential that named a live account, and that account.
pub(crate) struct Resolved {
    pub(crate) credential: Credential,
    pub(crate) principal: Principal,
}

/// The principal `credential` names, or `None` when it names no live account:
/// no stored key matches, the session is unknown or expired, or its user row
/// is gone.
pub(crate) async fn resolve(
    storage: &Storage,
    verifier: &ApiKeyVerifier,
    credential: &Credential,
) -> Result<Option<Principal>, CiderError> {
    let owner = match credential {
        Credential::ApiKey(key) => authenticate(storage, verifier.hmac_key(), key)
            .await?
            .map(|user_id| (user_id, None)),
        Credential::Session(id) => SqliteSessionStore::new(storage.pool().clone())
            .lookup_session(id, Timestamp::now().as_second())
            .await?
            .map(|session| (session.user_id, Some(SessionBinding(session)))),
    };
    match owner {
        Some((user_id, session)) => storage
            .users()
            .by_id(user_id)
            .await
            .map(|user| {
                user.map(|user| Principal {
                    user_id,
                    role: user.role,
                    session,
                })
            })
            .map_err(CiderError::from),
        None => Ok(None),
    }
}

/// The first of `credentials` that names a live account. A credential naming
/// none falls through to the next; an error ends the search.
pub(crate) async fn resolve_first<I>(
    storage: &Storage,
    verifier: &ApiKeyVerifier,
    credentials: I,
) -> Result<Option<Resolved>, CiderError>
where
    I: IntoIterator<Item = Credential>,
{
    let mut credentials = credentials.into_iter();
    loop {
        let Some(credential) = credentials.next() else {
            break Ok(None);
        };
        match resolve(storage, verifier, &credential).await {
            Ok(Some(principal)) => {
                break Ok(Some(Resolved {
                    credential,
                    principal,
                }));
            }
            Ok(None) => {}
            Err(err) => break Err(err),
        }
    }
}

async fn authenticate(
    storage: &Storage,
    hmac_key: &[u8],
    presented: &str,
) -> Result<Option<i64>, CiderError> {
    storage
        .api_keys()
        .verify(presented, hmac_key, Timestamp::now().as_second())
        .await
        .map(|key| key.map(|key| key.user_id))
        .map_err(CiderError::from)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use axum::http::header::{AUTHORIZATION, HeaderMap, HeaderValue};
    use cider_common::auth::api_key::GeneratedApiKey;
    use cider_core::Role;
    use cider_storage::Storage;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_test_support::fault;
    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::{API_KEY_HEADER, Credential, authenticate};

    const HMAC_KEY: &[u8] = b"auth-test-hmac-key";

    async fn storage_with_key() -> (Storage, TempDir, i64, String) {
        let TestStorage { storage, dir } = storage().await;
        let user = storage
            .users()
            .create("op", "h", Role::Admin, 1)
            .await
            .expect("user");
        let key = GeneratedApiKey::mint(HMAC_KEY);
        storage
            .api_keys()
            .create(user.id, "ci", &key.key_hash, &key.prefix, 1)
            .await
            .expect("store key");
        (storage, dir, user.id, key.plaintext.to_string())
    }

    #[tokio::test]
    async fn authenticate_returns_the_matched_user_id() {
        let (storage, _dir, user_id, key) = storage_with_key().await;
        let resolved = authenticate(&storage, HMAC_KEY, &key)
            .await
            .expect("authenticate");
        assert_eq!(Some(user_id), resolved, "a valid key yields its owner's id");
        storage.close().await;
    }

    #[tokio::test]
    async fn authenticate_is_none_for_an_unknown_key() {
        let (storage, _dir, _user_id, _key) = storage_with_key().await;
        let resolved = authenticate(&storage, HMAC_KEY, "ck_not-a-real-key-zzzzzzzzzzzzzzzz")
            .await
            .expect("authenticate");
        assert_eq!(None, resolved, "an unmatched key denies (no id)");
        storage.close().await;
    }

    #[tokio::test]
    async fn authenticate_is_none_for_a_non_prefixed_token() {
        let (storage, _dir, _user_id, _key) = storage_with_key().await;
        let resolved = authenticate(&storage, HMAC_KEY, "garbage")
            .await
            .expect("authenticate");
        assert_eq!(None, resolved);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_key_used_again_within_a_minute_keeps_its_stored_last_used_at() {
        let (storage, _dir, user_id, key) = storage_with_key().await;
        let stored = storage
            .api_keys()
            .list_for_user(user_id)
            .await
            .expect("list keys")
            .remove(0);
        let used_seconds_ago = Timestamp::now().as_second() - 10;
        storage
            .api_keys()
            .verify(&key, HMAC_KEY, used_seconds_ago)
            .await
            .expect("record the earlier use")
            .expect("the key matches");

        let matched = authenticate(&storage, HMAC_KEY, &key)
            .await
            .expect("authenticate");

        let last_used_at = storage
            .api_keys()
            .by_id(stored.id)
            .await
            .expect("read key")
            .expect("key row")
            .last_used_at;
        assert_eq!(
            (Some(user_id), Some(used_seconds_ago)),
            (matched, last_used_at),
            "a use 10 s after the last recorded one authenticates without rewriting last_used_at",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_key_whose_use_cannot_be_recorded_still_authenticates() {
        let (storage, _dir, user_id, key) = storage_with_key().await;
        fault::fail_updates(&storage, "api_keys").await;

        let resolved = authenticate(&storage, HMAC_KEY, &key)
            .await
            .expect("a failed last-use write never fails the request");

        assert_eq!(Some(user_id), resolved);
        storage.close().await;
    }

    fn presented_key(headers: &HeaderMap) -> Option<String> {
        Credential::api_key(headers).map(|credential| match credential {
            Credential::ApiKey(key) => key,
            Credential::Session(_) => panic!("an api key reads as an api key"),
        })
    }

    #[test]
    fn extracts_bearer_token() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer ck_xyz"));
        assert_eq!(Some("ck_xyz".to_owned()), presented_key(&headers));
    }

    #[test]
    fn extracts_x_api_key() {
        let mut headers = HeaderMap::new();
        headers.insert(API_KEY_HEADER, HeaderValue::from_static("ck_abc"));
        assert_eq!(Some("ck_abc".to_owned()), presented_key(&headers));
    }

    #[test]
    fn empty_bearer_is_none() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer "));
        assert_eq!(None, presented_key(&headers));
    }

    #[test]
    fn no_auth_header_is_none() {
        assert_eq!(None, presented_key(&HeaderMap::new()));
    }
}
