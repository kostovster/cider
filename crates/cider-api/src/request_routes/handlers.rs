//! The `/api/request/*` session handlers.
//!
//! The portal shares the operator's `cider_session`.

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Response};
use cider_common::auth::proxy::is_trusted_peer;
use cider_common::auth::session::SessionStore;
use cider_common::error::CiderError;
use cider_core::Role;
use cider_storage::{SqliteSessionStore, Storage};
use serde::Serialize;
use utoipa::ToSchema;

use crate::auth_routes::{AuthenticatedSession, CSRF_COOKIE, SESSION_COOKIE};
use crate::cookies::{build_clear_cookie, effective_scheme, scheme_from_headers};
use crate::trust::TrustConfig;

/// Response of `GET /api/request/me` — the signed-in user's profile.
#[derive(Debug, Serialize, ToSchema)]
pub struct MeResponse {
    /// The user's surrogate id.
    pub id: i64,
    /// Login name.
    pub username: String,
    /// Role (`admin` / `user`).
    #[schema(value_type = String)]
    pub role: Role,
    /// Account email, or `null`.
    pub email: Option<String>,
    /// Avatar URL, or `null`.
    pub thumb_url: Option<String>,
    /// Whether this user's requests are auto-approved.
    pub auto_approve: bool,
}

/// `POST /api/request/logout` — revoke the session and clear the cookies.
///
/// Session-authenticated + CSRF-guarded. Revokes the unified session row
/// server-side (so a replayed cookie 401s) and clears both cookies on the
/// response.
#[utoipa::path(
    post,
    path = "/api/request/logout",
    tag = "request-portal",
    responses(
        (status = 204, description = "Logged out; cookies cleared"),
        (status = 401, description = "No active session"),
        (status = 403, description = "CSRF check failed")
    ),
    security(("session_cookie" = []))
)]
pub async fn logout(
    State(storage): State<Storage>,
    State(trust): State<TrustConfig>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Extension(session): axum::Extension<AuthenticatedSession>,
) -> Response {
    if let Err(err) = SqliteSessionStore::new(storage.pool().clone())
        .revoke_session(session.binding.id())
        .await
    {
        return err.into_response();
    }
    let peer_trusted = is_trusted_peer(peer.ip(), trust.trusted_proxies());
    let scheme = effective_scheme(
        trust.cookie_secure(),
        scheme_from_headers(&headers, peer_trusted),
    );
    let mut response = StatusCode::NO_CONTENT.into_response();
    let out = response.headers_mut();
    out.append(SET_COOKIE, build_clear_cookie(SESSION_COOKIE, true, scheme));
    out.append(SET_COOKIE, build_clear_cookie(CSRF_COOKIE, false, scheme));
    response
}

/// `GET /api/request/me` — the signed-in user's profile.
///
/// Session-authenticated. 401 (via the middleware) when no session; 401 too when
/// the resolved session's owning user row has vanished (a torn state).
#[utoipa::path(
    get,
    path = "/api/request/me",
    tag = "request-portal",
    responses(
        (status = 200, description = "The signed-in user", body = MeResponse),
        (status = 401, description = "No active session")
    ),
    security(("session_cookie" = []))
)]
pub async fn me(
    State(storage): State<Storage>,
    axum::Extension(session): axum::Extension<AuthenticatedSession>,
) -> Result<Json<MeResponse>, CiderError> {
    let profile = storage
        .users()
        .profile_by_id(session.user_id)
        .await?
        .ok_or(CiderError::Unauthorized)?;
    Ok(Json(MeResponse {
        id: profile.id,
        username: profile.username,
        role: profile.role,
        email: profile.email,
        thumb_url: profile.thumb_url,
        auto_approve: profile.auto_approve,
    }))
}

#[cfg(test)]
mod tests;
