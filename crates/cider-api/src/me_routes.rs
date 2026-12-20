//! `GET /api/me` — the identity behind the presented credential.
//!
//! The response carries no secret material: only the user's id, username, and
//! role — never the api-key value, `key_hash`, `prefix`, or `password_hash`.

use axum::Json;
use axum::extract::State;
use cider_common::error::CiderError;
use cider_core::Role;
use cider_storage::Storage;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::auth::AuthenticatedUser;

/// The identity behind an authenticated credential — a discriminated union on
/// `kind`.
///
/// Serializes as `{"kind":"operator","user":{…}}`. A `request-user` variant is
/// reserved for a future request-portal user identity and is not emitted by
/// this version; today the union carries only `operator`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Identity {
    /// An operator account.
    Operator {
        /// The operator's account details.
        user: OperatorIdentity,
    },
}

/// The operator account behind the presented api key. Carries only the
/// account's id, name, and role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OperatorIdentity {
    /// The account's unique id.
    pub id: i64,
    /// The account login name.
    pub username: String,
    /// The account role, `admin` or `user`.
    #[schema(value_type = String)]
    pub role: Role,
}

/// Returns the identity of the authenticated operator. Responds 401 when the
/// request is unauthenticated; 500 if the resolved credential maps to no account.
///
/// The two `security` requirements are alternatives (OR): a `cider_session`
/// cookie OR an `api_key` header satisfies the endpoint, matching the
/// `require_either` layer it runs behind.
#[utoipa::path(
    get,
    path = "/api/me",
    tag = "identity",
    operation_id = "getMe",
    responses(
        (status = 200, description = "The authenticated operator's identity", body = Identity),
        (status = 401, description = "The request is unauthenticated")
    ),
    security(("session_cookie" = []), ("api_key" = []))
)]
pub async fn me(
    State(storage): State<Storage>,
    axum::Extension(authed): axum::Extension<AuthenticatedUser>,
) -> Result<Json<Identity>, CiderError> {
    let user = storage
        .users()
        .by_id(authed.user_id)
        .await?
        .ok_or_else(|| {
            tracing::error!(
                user_id = authed.user_id,
                "matched api key references a missing user row",
            );
            CiderError::Internal("authenticated key resolves to no user".to_owned())
        })?;

    Ok(Json(Identity::Operator {
        user: OperatorIdentity {
            id: user.id,
            username: user.username,
            role: user.role,
        },
    }))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use cider_storage::test_util::{TestStorage, storage};
    use tower::ServiceExt;

    use crate::router::test_harness::{auth, authed_router};

    use super::{Identity, OperatorIdentity, Role};

    #[test]
    fn serialized_identity_carries_no_secret_fields() {
        let identity = Identity::Operator {
            user: OperatorIdentity {
                id: 1,
                username: "op".to_owned(),
                role: Role::User,
            },
        };
        let text = serde_json::to_string(&identity).expect("serialize");
        for forbidden in ["password_hash", "key_hash", "prefix", "ck_", "api_key"] {
            assert!(
                !text.contains(forbidden),
                "identity JSON leaked `{forbidden}`: {text}",
            );
        }
    }

    #[tokio::test]
    async fn me_returns_operator_identity_for_a_valid_key() {
        // `authed_router` seeds exactly one admin user `op` and a key bound
        // to it (the first row → id 1), so `/api/me` must resolve to that.
        let (app, key, storage, _dir) = authed_router().await;
        let (name, value) = auth(&key);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/me")
                    .header(name, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let json = serde_json::from_slice::<serde_json::Value>(&bytes).expect("json");
        assert_eq!("operator", json["kind"]);
        assert_eq!(1, json["user"]["id"]);
        assert_eq!("op", json["user"]["username"]);
        assert_eq!("admin", json["user"]["role"]);
        storage.close().await;
    }

    #[tokio::test]
    async fn me_without_a_key_is_401_with_no_identity_body() {
        let (app, _key, storage, _dir) = authed_router().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/me")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::UNAUTHORIZED, resp.status());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = std::str::from_utf8(&bytes).expect("utf-8");
        assert!(
            !text.contains("\"kind\""),
            "401 must not carry an identity body: {text}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn me_response_carries_no_secret_fields() {
        let (app, key, storage, _dir) = authed_router().await;
        let (name, value) = auth(&key);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/me")
                    .header(name, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = std::str::from_utf8(&bytes).expect("utf-8");
        for forbidden in ["password_hash", "key_hash", "prefix", "ck_", key.as_str()] {
            assert!(
                !text.contains(forbidden),
                "/api/me leaked secret material `{forbidden}`: {text}"
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn me_handler_errors_when_matched_user_row_is_missing() {
        // A matched key whose `user_id` resolves to no `users` row is a torn
        // server state — the handler must surface a 500, never a fabricated
        // 200. Drive the handler directly with an id that was never created
        // (the middleware that would attach this extension has already
        // accepted the key; the inconsistency is the user row, not the key).
        use crate::auth::AuthenticatedUser;
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = crate::me_routes::me(
            axum::extract::State(storage.clone()),
            axum::Extension(AuthenticatedUser { user_id: 4242 }),
        )
        .await;
        let err = result.expect_err("missing user row must be an error, not a 200");
        assert_eq!(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.status(),
            "a key resolving to no user is a 500-class server inconsistency"
        );
        storage.close().await;
    }
}
