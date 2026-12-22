//! Admin user management.
//!
//! All routes here mount behind the [`require_session`](crate::auth_routes::require_session)
//! then [`require_admin`](crate::auth_routes::require_admin) layers, so only an
//! admin session reaches them.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use cider_common::api::{AppJson, AppQuery};
use cider_common::auth::api_key::GeneratedApiKey;
use cider_common::auth::password::hash_password;
use cider_common::error::CiderError;
use cider_core::Role;
use cider_storage::{
    ApiKeyRecord, KEY_OWNER_PASSWORD_HASH, UserDeletion, UserProfile, UserUpdate, UserUpdateOutcome,
};

use crate::state::ApiState;

const LAST_ADMIN_MESSAGE: &str = "cider needs at least one admin";
const KEY_OWNER_DEMOTION_MESSAGE: &str = "revoke the account's API keys before demoting it: ";
const KEY_NAME_SEPARATOR: &str = ", ";

/// `POST /api/users` request body.
#[derive(Clone, Deserialize, ToSchema)]
pub struct CreateUserRequest {
    /// The new account's login name.
    pub username: String,
    /// The new account's initial password.
    pub password: String,
    /// The new account's role (`admin` / `user`).
    pub role: String,
}

/// `PATCH /api/users/{id}` request body — every field optional; only the present
/// ones are applied.
#[derive(Clone, Deserialize, ToSchema)]
pub struct UpdateUserRequest {
    /// A new login name, if renaming.
    pub username: Option<String>,
    /// A new role (`admin` / `user`), if re-tiering.
    pub role: Option<String>,
    /// A new password, if resetting (revokes the target's sessions).
    pub password: Option<String>,
    /// A new auto-approve setting, if toggling. `auto_approve` bypasses admin
    /// review of this user's requests, so it is an admin-only trust control.
    pub auto_approve: Option<bool>,
}

/// `POST /api/users/{id}/keys` request body.
///
/// The mint only ever issues full-access keys (there are no read-only
/// keys), so the body is name-only and rejects unknown fields: a
/// client sending `scope` / `read_only` must fail loud rather than receive a
/// full-access key it believes is restricted.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateKeyRequest {
    /// Operator-chosen label for the key.
    pub name: String,
}

/// `DELETE /api/users/{id}` query parameters. `revoke_keys=true` confirms the
/// cascade-revocation of the target's API keys; absent means unconfirmed.
#[derive(Debug, Clone, Deserialize)]
pub struct DeleteUserParams {
    /// Confirm cascade-revoking the target's API keys. Absent (serde default)
    /// means the delete is refused with 409 when the target owns any key.
    #[serde(default)]
    pub revoke_keys: bool,
}

/// `409` body for a refused user delete.
///
/// Returned when the target owns API keys and the caller did not confirm the
/// cascade. Carries the owned-key count so the client can name it in the
/// confirmation prompt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserDeletionBlocked {
    /// Machine-readable error code (`conflict`), matching the `CiderError`
    /// error-envelope convention.
    pub code: String,
    /// Human-readable explanation naming the key count and the required flag.
    pub message: String,
    /// Number of API keys the target user owns.
    pub api_key_count: i64,
}

/// A user row as returned by the management routes — never carries the
/// password hash or any key material.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserView {
    /// The account id.
    pub id: i64,
    /// The account login name.
    pub username: String,
    /// The account role.
    #[schema(value_type = String)]
    pub role: Role,
    /// Whether this user's requests are auto-approved (bypassing admin review).
    pub auto_approve: bool,
    /// How many API keys the account owns.
    pub api_key_count: i64,
    /// Whether this is a service account: one `ciderd apikey` made to own API
    /// keys, which never signs in with a password.
    pub service_account: bool,
}

impl UserView {
    // The view of `profile`, taking its key count from `key_counts` (user id → owned keys; an absent id owns none).
    fn new(profile: UserProfile, key_counts: &HashMap<i64, i64>) -> Self {
        Self {
            api_key_count: key_counts.get(&profile.id).copied().unwrap_or_default(),
            id: profile.id,
            username: profile.username,
            role: profile.role,
            auto_approve: profile.auto_approve,
            service_account: profile.service_account,
        }
    }
}

/// One of an account's api keys, as the management routes list it — never the
/// key hash.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ApiKeyView {
    /// The stored key's id.
    pub id: i64,
    /// The operator-chosen label.
    pub name: String,
    /// The non-secret lookup prefix.
    pub prefix: String,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last use time, Unix seconds, or `null` if never used.
    pub last_used_at: Option<i64>,
}

impl From<ApiKeyRecord> for ApiKeyView {
    fn from(record: ApiKeyRecord) -> Self {
        Self {
            id: record.id,
            name: record.name,
            prefix: record.prefix,
            created_at: record.created_at,
            last_used_at: record.last_used_at,
        }
    }
}

/// A freshly-minted api key, returned exactly once — the `key` plaintext is
/// never persisted or shown again.
#[derive(Clone, Serialize, ToSchema)]
pub struct CreatedKey {
    /// The stored key's id.
    pub id: i64,
    /// The operator-chosen label.
    pub name: String,
    /// The non-secret lookup prefix.
    pub prefix: String,
    /// The full plaintext key (`ck_…`) — shown once, never stored.
    pub key: String,
}

/// `GET /api/users` — list every account (admin only).
#[utoipa::path(
    get,
    path = "/api/users",
    tag = "users",
    operation_id = "listUsers",
    responses(
        (status = 200, description = "Every account", body = [UserView])
    ),
    security(("session_cookie" = []))
)]
pub async fn list_users(State(state): State<ApiState>) -> Response {
    let key_counts = match state.storage.api_keys().count_by_user().await {
        Ok(key_counts) => key_counts,
        Err(err) => return CiderError::from(err).into_response(),
    };
    match state.storage.users().list().await {
        Ok(users) => Json(
            users
                .into_iter()
                .map(|profile| UserView::new(profile, &key_counts))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `POST /api/users` — create an account (admin only).
#[utoipa::path(
    post,
    path = "/api/users",
    tag = "users",
    operation_id = "createUser",
    request_body = CreateUserRequest,
    responses(
        (status = 201, description = "The created account", body = UserView),
        (status = 400, description = "The role was not `admin` or `user`, or the username or the password is empty"),
        (status = 409, description = "The username already exists")
    ),
    security(("session_cookie" = []))
)]
pub async fn create_user(
    State(state): State<ApiState>,
    body: AppJson<CreateUserRequest>,
) -> Response {
    let body = body.into_inner();
    let role = match parse_role(&body.role) {
        Ok(role) => role,
        Err(err) => return err.into_response(),
    };
    let hash = match hash_password(&body.password) {
        Ok(hash) => hash,
        Err(err) => return err.into_response(),
    };
    match state
        .storage
        .users()
        .create(&body.username, &hash, role, Timestamp::now().as_second())
        .await
    {
        Ok(user) => (
            StatusCode::CREATED,
            Json(UserView {
                id: user.id,
                username: user.username,
                role: user.role,
                auto_approve: false,
                api_key_count: 0,
                service_account: user.password_hash == KEY_OWNER_PASSWORD_HASH,
            }),
        )
            .into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `PATCH /api/users/{id}` — update an account's name / role / password (admin
/// only), all of it or none. A password change revokes the target's sessions.
#[utoipa::path(
    patch,
    path = "/api/users/{id}",
    tag = "users",
    operation_id = "updateUser",
    params(("id" = i64, Path, description = "The account id")),
    request_body = UpdateUserRequest,
    responses(
        (status = 200, description = "The updated account", body = UserView),
        (status = 400, description = "The role was not `admin` or `user`, or the username or the password is empty"),
        (status = 404, description = "No account with that id"),
        (status = 409, description = "The change would demote the only admin or an admin who owns API keys (the message names them; revoke them first), or the username is taken; nothing changed")
    ),
    security(("session_cookie" = []))
)]
pub async fn update_user(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    body: AppJson<UpdateUserRequest>,
) -> Response {
    let body = body.into_inner();
    let role = match body.role.as_deref().map(parse_role).transpose() {
        Ok(role) => role,
        Err(err) => return err.into_response(),
    };
    let password_hash = match body.password.as_deref().map(hash_password).transpose() {
        Ok(hash) => hash,
        Err(err) => return err.into_response(),
    };
    let update = UserUpdate {
        username: body.username,
        role,
        password_hash,
        auto_approve: body.auto_approve,
    };
    match state.storage.users().update_guarded(id, &update).await {
        Ok(UserUpdateOutcome::Updated) => {}
        Ok(UserUpdateOutcome::NotFound) => return CiderError::NotFound.into_response(),
        Ok(UserUpdateOutcome::LastAdmin) => {
            return CiderError::Conflict(LAST_ADMIN_MESSAGE.to_owned()).into_response();
        }
        Ok(UserUpdateOutcome::OwnsApiKeys(keys)) => {
            return demotion_blocked_by_keys(&keys).into_response();
        }
        Ok(UserUpdateOutcome::UsernameTaken(username)) => {
            return CiderError::Conflict(format!("username '{username}' is taken")).into_response();
        }
        Err(err) => return CiderError::from(err).into_response(),
    }
    let key_counts = match state.storage.api_keys().count_by_user().await {
        Ok(key_counts) => key_counts,
        Err(err) => return CiderError::from(err).into_response(),
    };
    match state.storage.users().profile_by_id(id).await {
        Ok(Some(profile)) => Json(UserView::new(profile, &key_counts)).into_response(),
        Ok(None) => CiderError::NotFound.into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `DELETE /api/users/{id}` — remove an account (admin only). Cascades to the
/// account's sessions and api keys.
///
/// When the target owns >=1 API key and the caller did not pass `revoke_keys=true`,
/// the delete is refused with `409` and a `UserDeletionBlocked` body carrying
/// the owned-key count — silently revoking an operator's keys is a
/// footgun, so the cascade must be confirmed. With `revoke_keys=true` the delete
/// proceeds and the schema `ON DELETE CASCADE` revokes the keys. A target owning
/// zero keys is deleted unconditionally (an unknown id is still an idempotent
/// `204` no-op). The only admin is never deleted: that answers `409`.
#[utoipa::path(
    delete,
    path = "/api/users/{id}",
    tag = "users",
    operation_id = "deleteUser",
    params(
        ("id" = i64, Path, description = "The account id"),
        ("revoke_keys" = Option<bool>, Query, description = "Set true to confirm cascade-revoking the target's API keys")
    ),
    responses(
        (status = 204, description = "The account was removed"),
        (status = 409, description = "The target owns API keys; retry with revoke_keys=true to confirm the cascade (a `UserDeletionBlocked` body), or the target is the only admin (the error envelope)", body = UserDeletionBlocked)
    ),
    security(("session_cookie" = []))
)]
pub async fn delete_user(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    params: AppQuery<DeleteUserParams>,
) -> Response {
    let params = params.into_inner();
    match state
        .storage
        .users()
        .delete_guarded(id, params.revoke_keys)
        .await
    {
        Ok(UserDeletion::Deleted) => StatusCode::NO_CONTENT.into_response(),
        Ok(UserDeletion::BlockedByKeys(count)) => (
            StatusCode::CONFLICT,
            Json(UserDeletionBlocked {
                code: "conflict".to_owned(),
                message: format!(
                    "user owns {count} API key(s) that would be revoked; retry with \
                     revoke_keys=true to confirm the cascade"
                ),
                api_key_count: count,
            }),
        )
            .into_response(),
        Ok(UserDeletion::LastAdmin) => {
            CiderError::Conflict(LAST_ADMIN_MESSAGE.to_owned()).into_response()
        }
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `POST /api/users/{id}/keys` — mint an api key for an account (admin only).
/// Rejected when the target account is `user`-tier: keys are admin-only.
#[utoipa::path(
    post,
    path = "/api/users/{id}/keys",
    tag = "users",
    operation_id = "createUserKey",
    params(("id" = i64, Path, description = "The account id")),
    request_body = CreateKeyRequest,
    responses(
        (status = 201, description = "The freshly-minted key, shown once", body = CreatedKey),
        (status = 400, description = "The target account is not an admin, or the body is malformed or names an unknown field (a scope or read-only request is refused, never widened to a full-access key)"),
        (status = 404, description = "No account with that id")
    ),
    security(("session_cookie" = []))
)]
pub async fn create_user_key(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    body: AppJson<CreateKeyRequest>,
) -> Response {
    let body = body.into_inner();
    match state.storage.users().by_id(id).await {
        Ok(Some(_)) => {}
        Ok(None) => return CiderError::NotFound.into_response(),
        Err(err) => return CiderError::from(err).into_response(),
    }
    let generated = GeneratedApiKey::mint(state.verifier.hmac_key());
    match state
        .storage
        .api_keys()
        .create(
            id,
            &body.name,
            &generated.key_hash,
            &generated.prefix,
            Timestamp::now().as_second(),
        )
        .await
    {
        Ok(record) => (
            StatusCode::CREATED,
            Json(CreatedKey {
                id: record.id,
                name: record.name,
                prefix: record.prefix,
                key: generated.plaintext.to_string(),
            }),
        )
            .into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `GET /api/users/{id}/keys` — list an account's api keys, oldest first (admin
/// only). Never returns a key hash or plaintext.
#[utoipa::path(
    get,
    path = "/api/users/{id}/keys",
    tag = "users",
    operation_id = "listUserKeys",
    params(("id" = i64, Path, description = "The account id")),
    responses(
        (status = 200, description = "The account's api keys", body = [ApiKeyView]),
        (status = 404, description = "No account with that id")
    ),
    security(("session_cookie" = []))
)]
pub async fn list_user_keys(State(state): State<ApiState>, Path(id): Path<i64>) -> Response {
    match state.storage.users().by_id(id).await {
        Ok(Some(_)) => {}
        Ok(None) => return CiderError::NotFound.into_response(),
        Err(err) => return CiderError::from(err).into_response(),
    }
    match state.storage.api_keys().list_for_user(id).await {
        Ok(keys) => {
            Json(keys.into_iter().map(ApiKeyView::from).collect::<Vec<_>>()).into_response()
        }
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `DELETE /api/users/{id}/keys/{key_id}` — revoke one of an account's api keys
/// (admin only). The key stops authenticating on the next request.
#[utoipa::path(
    delete,
    path = "/api/users/{id}/keys/{key_id}",
    tag = "users",
    operation_id = "revokeUserKey",
    params(
        ("id" = i64, Path, description = "The account id"),
        ("key_id" = i64, Path, description = "The api key id")
    ),
    responses(
        (status = 204, description = "The key was revoked"),
        (status = 404, description = "The account owns no key with that id")
    ),
    security(("session_cookie" = []))
)]
pub async fn revoke_user_key(
    State(state): State<ApiState>,
    Path((id, key_id)): Path<(i64, i64)>,
) -> Response {
    match state.storage.api_keys().delete_for_user(id, key_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => CiderError::NotFound.into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

fn parse_role(role: &str) -> Result<Role, CiderError> {
    Role::parse(role)
        .ok_or_else(|| CiderError::BadRequest("role must be `admin` or `user`".to_owned()))
}

fn demotion_blocked_by_keys(keys: &[ApiKeyRecord]) -> CiderError {
    let named = keys
        .iter()
        .map(|key| format!("'{}' ({})", key.name, key.prefix))
        .collect::<Vec<_>>()
        .join(KEY_NAME_SEPARATOR);
    CiderError::Conflict(format!("{KEY_OWNER_DEMOTION_MESSAGE}{named}"))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use cider_common::auth::session::SessionStore;
    use cider_core::Role;
    use cider_storage::{SqliteSessionStore, Storage};
    use tower::ServiceExt;

    use crate::router::test_harness::router;
    use crate::test_util::now;

    // Seed an admin `users` row plus a live unified session, returning the
    // session id and its CSRF token — the credential pair the guarded
    // `/api/users` mutations require.
    async fn admin_session(storage: &Storage) -> (String, String) {
        let admin = storage
            .users()
            .create("admin1", "!seed", Role::Admin, 1)
            .await
            .expect("admin user");
        let store = SqliteSessionStore::new(storage.pool().clone());
        let session = store
            .create_session(admin.id, 86_400, now(), None, None)
            .await
            .expect("session");
        (session.id, session.csrf_token)
    }

    // Seed a target `users` row (role `admin`) owning `keys` api keys,
    // returning its id.
    async fn target_with_keys(storage: &Storage, username: &str, keys: i64) -> i64 {
        let target = storage
            .users()
            .create(username, "!seed", Role::Admin, 1)
            .await
            .expect("target user");
        for n in 0..keys {
            storage
                .api_keys()
                .create(
                    target.id,
                    &format!("k{n}"),
                    &format!("hash-{username}-{n}"),
                    &format!("pref{n}"),
                    1,
                )
                .await
                .expect("seed key");
        }
        target.id
    }

    fn delete_request(id: i64, query: Option<&str>, session: &str, csrf: &str) -> Request<Body> {
        let uri = query.map_or_else(
            || format!("/api/users/{id}"),
            |q| format!("/api/users/{id}?{q}"),
        );
        Request::builder()
            .method("DELETE")
            .uri(uri)
            .header(header::COOKIE, format!("cider_session={session}"))
            .header("x-csrf-token", csrf)
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn delete_of_a_key_owner_without_the_flag_is_409_and_preserves_the_user_and_keys() {
        let (app, storage, _dir) = router().await;
        let (session, csrf) = admin_session(&storage).await;
        let target = target_with_keys(&storage, "victim", 2).await;

        let resp = app
            .oneshot(delete_request(target, None, &session, &csrf))
            .await
            .expect("response");
        assert_eq!(
            StatusCode::CONFLICT,
            resp.status(),
            "deleting a key-owner without revoke_keys is refused",
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(
            Some("conflict"),
            json.get("code").and_then(|v| v.as_str()),
            "the envelope code is `conflict`: {json}",
        );
        assert_eq!(
            Some(2),
            json.get("api_key_count")
                .and_then(serde_json::Value::as_i64),
            "the body carries the owned-key count: {json}",
        );

        assert!(
            storage
                .users()
                .by_id(target)
                .await
                .expect("by_id")
                .is_some(),
            "the refused delete leaves the user in place",
        );
        assert_eq!(
            2,
            storage
                .api_keys()
                .list_for_user(target)
                .await
                .expect("count")
                .len(),
            "the refused delete leaves the keys in place",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_of_a_key_owner_with_the_flag_removes_the_user_and_cascades_the_keys() {
        let (app, storage, _dir) = router().await;
        let (session, csrf) = admin_session(&storage).await;
        let target = target_with_keys(&storage, "victim", 2).await;

        let resp = app
            .oneshot(delete_request(
                target,
                Some("revoke_keys=true"),
                &session,
                &csrf,
            ))
            .await
            .expect("response");
        assert_eq!(
            StatusCode::NO_CONTENT,
            resp.status(),
            "revoke_keys=true confirms the cascade and deletes",
        );
        assert!(
            storage
                .users()
                .by_id(target)
                .await
                .expect("by_id")
                .is_none(),
            "the confirmed delete removes the user",
        );
        assert_eq!(
            0,
            storage
                .api_keys()
                .list_for_user(target)
                .await
                .expect("count")
                .len(),
            "the schema ON DELETE CASCADE revokes the owned keys",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_of_a_user_with_no_keys_is_204_unchanged() {
        let (app, storage, _dir) = router().await;
        let (session, csrf) = admin_session(&storage).await;
        let target = target_with_keys(&storage, "keyless", 0).await;

        let resp = app
            .oneshot(delete_request(target, None, &session, &csrf))
            .await
            .expect("response");
        assert_eq!(
            StatusCode::NO_CONTENT,
            resp.status(),
            "a keyless user deletes with no confirmation, as before",
        );
        assert!(
            storage
                .users()
                .by_id(target)
                .await
                .expect("by_id")
                .is_none(),
            "the keyless user is gone",
        );
        storage.close().await;
    }
}
