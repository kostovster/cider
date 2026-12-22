//! The password sign-in surface.
//!
//! `POST /api/login` and `/api/logout`, the first-run bootstrap, the caller's
//! password and own sessions under `/api/me`, and the auth middleware layers
//! the router assembles.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::header::{RETRY_AFTER, SET_COOKIE, USER_AGENT};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use utoipa::ToSchema;

use cider_common::api::AppJson;
use cider_common::auth::csrf::verify_double_submit;
use cider_common::auth::password::{hash_password, verify_password, verify_password_or_dummy};
use cider_common::auth::proxy::{extract_client_ip, is_trusted_peer};
use cider_common::auth::ratelimit::RetryAfter;
use cider_common::auth::session::{Session, SessionStore};
use cider_common::error::{CiderError, ErrorBody};
use cider_common::hex;
use cider_core::Role;
use cider_storage::{SessionRecord, SqliteSessionStore, StorageError};

use crate::auth::{self, AuthenticatedUser, Credential, Principal, Resolved, SessionBinding};
use crate::cookies::{
    build_clear_cookie, build_set_cookie, effective_scheme, read_cookie, scheme_from_headers,
};
use crate::state::ApiState;
use crate::trust::TrustConfig;

/// Session-id cookie (HttpOnly), shared by the admin and request SPAs.
pub const SESSION_COOKIE: &str = "cider_session";
/// Unified session-bound CSRF cookie (readable by the SPA to echo back in
/// `X-CSRF-Token`).
pub const CSRF_COOKIE: &str = "cider_csrf";

/// Default admin session lifetime, in seconds (30 days) — a single-operator
/// daemon favours a long-lived cookie over frequent re-login.
pub const DEFAULT_ADMIN_SESSION_TTL_SECS: i64 = 30 * 24 * 60 * 60;

// The wrong/missing-token `403`s stay the generic [`CiderError::Forbidden`] envelope so they reveal nothing about which field was wrong; only this gate carries a machine-readable code the SPA can branch on.
const CODE_ADMIN_EXISTS: &str = "admin_exists";

const SESSION_HANDLE_BYTES: usize = 16;

const USER_AGENT_MAX_CHARS: usize = 256;

const RATE_LIMITED_MESSAGE: &str = "too many sign-in attempts; seconds to wait";

/// `POST /api/login` request body.
#[derive(Clone, Deserialize, ToSchema)]
pub struct LoginRequest {
    /// The account login name.
    pub username: String,
    /// The presented plaintext password.
    pub password: String,
}

/// `POST /api/bootstrap` request body — first-run admin creation.
#[derive(Clone, Deserialize, ToSchema)]
pub struct BootstrapRequest {
    /// The admin account's login name.
    pub username: String,
    /// The admin account's chosen password.
    pub password: String,
    /// The one-time bootstrap token `ciderd` logged at startup.
    pub token: String,
}

/// `GET /api/bootstrap/status` response.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BootstrapStatus {
    /// Whether first-run admin bootstrap is still open (no credentialed admin
    /// exists yet).
    pub needed: bool,
}

/// `POST /api/me/password` request body.
#[derive(Clone, Deserialize, ToSchema)]
pub struct ChangePasswordRequest {
    /// The caller's current password (re-verified before the change).
    pub current_password: String,
    /// The new password to hash and store.
    pub new_password: String,
}

/// `429` body of a refused sign-in: the error envelope plus the wait.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LoginRateLimited {
    /// `rate_limited`, as in the error envelope.
    pub code: String,
    /// Human-readable explanation naming the wait.
    pub message: String,
    /// Seconds until this address may sign in again; the `Retry-After` header
    /// carries the same number.
    pub retry_after_secs: i64,
}

impl LoginRateLimited {
    fn after(retry: RetryAfter) -> Self {
        Self {
            code: CiderError::RateLimited.code().to_owned(),
            message: format!("{RATE_LIMITED_MESSAGE}: {}", retry.seconds),
            retry_after_secs: retry.seconds,
        }
    }
}

impl IntoResponse for LoginRateLimited {
    fn into_response(self) -> Response {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, self.retry_after_secs.to_string())],
            Json(self),
        )
            .into_response()
    }
}

/// The public name of a session: it names the session to its owner, never
/// carries the session id, and the id cannot be derived from it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(transparent)]
#[schema(value_type = String)]
pub struct SessionHandle(String);

impl SessionHandle {
    fn of(session_id: &str) -> Self {
        Self(hex::lower(
            &Sha256::digest(session_id.as_bytes())[..SESSION_HANDLE_BYTES],
        ))
    }

    fn names(&self, session_id: &str) -> bool {
        Self::of(session_id).0 == self.0
    }
}

/// One of the caller's live sessions, as `GET /api/me/sessions` lists it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SessionView {
    /// Names the session for `DELETE /api/me/sessions/{handle}`.
    pub handle: SessionHandle,
    /// The `User-Agent` the browser signed in with, its first 256 characters,
    /// if it sent one.
    pub user_agent: Option<String>,
    /// Sign-in time, Unix seconds.
    pub created_at: i64,
    /// Last request time, Unix seconds; recorded at most once a minute.
    pub last_seen_at: i64,
    /// When the session ends, Unix seconds.
    pub expires_at: i64,
    /// Whether this is the session the request came with.
    pub current: bool,
}

impl SessionView {
    fn of(record: SessionRecord, current_session_id: &str) -> Self {
        Self {
            handle: SessionHandle::of(&record.id),
            user_agent: record.user_agent,
            created_at: record.created_at,
            last_seen_at: record.last_seen_at,
            expires_at: record.expires_at,
            current: record.id == current_session_id,
        }
    }
}

/// The signed-in session a request came with.
#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
    /// `users.id` of the session's owner.
    pub user_id: i64,
    pub is_admin: bool,
    pub binding: SessionBinding,
}

/// `POST /api/login` — verify credentials, mint a session, set both cookies.
#[utoipa::path(
    post,
    path = "/api/login",
    tag = "auth",
    operation_id = "login",
    request_body = LoginRequest,
    responses(
        (status = 200, description = "Credentials accepted; session + CSRF cookies set"),
        (status = 401, description = "Invalid username or password"),
        (status = 429, description = "Too many failed attempts from this address; the body and \
            the `Retry-After` header name the seconds to wait", body = LoginRateLimited,
            headers(("Retry-After" = i64, description = "Seconds until a sign-in is tried again")))
    )
)]
pub async fn login(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: AppJson<LoginRequest>,
) -> Response {
    let body = body.into_inner();
    let peer_ip = peer.ip();
    // The throttle keys on the trusted-proxy-resolved client IP: forwarded
    // headers count only from a trusted peer, so a direct client cannot spoof
    // `X-Forwarded-For` to mint fresh buckets.
    let client_ip = extract_client_ip(&headers, state.trust.trusted_proxies(), peer_ip);
    let now = Timestamp::now().as_second();
    // Per-IP throttle: a caller in backoff never reaches the argon2 verify.
    if let Err(retry) = state.login_rate_limiter.check(client_ip, now) {
        return LoginRateLimited::after(retry).into_response();
    }

    let user = match state.storage.users().by_username(&body.username).await {
        Ok(user) => user,
        Err(err) => return CiderError::from(err).into_response(),
    };

    // Exactly one argon2 verification whether or not the user exists — an unknown
    // username costs the same as a wrong password, and both return the identical
    // generic 401 below.
    let stored = user.as_ref().map(|u| u.password_hash.as_str());
    if !verify_password_or_dummy(stored, &body.password) {
        state.login_rate_limiter.record_failure(client_ip, now);
        return CiderError::Unauthorized.into_response();
    }

    // A true match implies a real stored hash, so the user is present.
    let Some(user) = user else {
        state.login_rate_limiter.record_failure(client_ip, now);
        return CiderError::Unauthorized.into_response();
    };
    state.login_rate_limiter.record_success(client_ip);

    let store = SqliteSessionStore::new(state.storage.pool().clone());
    if let Some(presented) = read_cookie(&headers, SESSION_COOKIE).filter(|id| !id.is_empty())
        && let Err(err) = store.revoke_session(&presented).await
    {
        return err.into_response();
    }
    let session = match store
        .create_session(
            user.id,
            DEFAULT_ADMIN_SESSION_TTL_SECS,
            now,
            user_agent(&headers),
            Some(client_ip.to_string()),
        )
        .await
    {
        Ok(session) => session,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = state.storage.users().touch_last_login(user.id, now).await {
        // A failed last-login touch must not fail an otherwise-valid login.
        tracing::warn!(error = %err, "failed to record last_login_at");
    }

    session_cookie_response(StatusCode::OK, &headers, &session, &state.trust, peer_ip)
}

/// `POST /api/logout` — revoke the session and clear both cookies.
#[utoipa::path(
    post,
    path = "/api/logout",
    tag = "auth",
    operation_id = "logoutSession",
    responses(
        (status = 200, description = "Session revoked; cookies cleared")
    ),
    security(("session_cookie" = []))
)]
pub async fn logout(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Extension(session): axum::Extension<AuthenticatedSession>,
) -> Response {
    if let Err(err) = SqliteSessionStore::new(state.storage.pool().clone())
        .revoke_session(session.binding.id())
        .await
    {
        return err.into_response();
    }
    cleared_cookie_response(StatusCode::OK, &headers, &state.trust, peer.ip())
}

/// `GET /api/bootstrap/status` — whether first-run admin bootstrap is open.
#[utoipa::path(
    get,
    path = "/api/bootstrap/status",
    tag = "auth",
    operation_id = "bootstrapStatus",
    responses(
        (status = 200, description = "Whether first-run admin bootstrap is still open", body = BootstrapStatus)
    )
)]
pub async fn bootstrap_status(State(state): State<ApiState>) -> Response {
    match state.storage.users().credentialed_admin_exists().await {
        Ok(exists) => Json(BootstrapStatus { needed: !exists }).into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `POST /api/bootstrap` — create the first credentialed admin (gated + token).
#[utoipa::path(
    post,
    path = "/api/bootstrap",
    tag = "auth",
    operation_id = "bootstrap",
    request_body = BootstrapRequest,
    responses(
        (status = 201, description = "First admin created; session + CSRF cookies set"),
        (status = 400, description = "The username or the password is empty"),
        (status = 403, description = "Bootstrap refused. When an admin already exists the JSON \
            body carries the discriminator `code: \"admin_exists\"`; a missing or wrong one-time \
            token returns the generic `code: \"forbidden\"` body with no discriminator."),
        (status = 409, description = "The username already exists (e.g. a migrated user)")
    )
)]
pub async fn bootstrap(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: AppJson<BootstrapRequest>,
) -> Response {
    let body = body.into_inner();
    let peer_ip = peer.ip();
    let client_ip = extract_client_ip(&headers, state.trust.trusted_proxies(), peer_ip);
    // Gate: once a real credentialed admin exists, bootstrap is permanently
    // closed — every later call is 403 regardless of the token. This 403 alone
    // carries the `admin_exists` discriminator so the SPA can route the operator
    // to sign-in instead of blaming the setup token.
    match state.storage.users().credentialed_admin_exists().await {
        Ok(true) => {
            return (
                StatusCode::FORBIDDEN,
                Json(ErrorBody {
                    code: CODE_ADMIN_EXISTS.to_owned(),
                    message: "an admin account already exists".to_owned(),
                }),
            )
                .into_response();
        }
        Ok(false) => {}
        Err(err) => return CiderError::from(err).into_response(),
    }
    // The POST additionally requires the one-time token ciderd logged at startup.
    // A missing token in state (bootstrap disabled) or any mismatch is 403.
    let Some(expected) = state.bootstrap_token.as_ref() else {
        return CiderError::Forbidden.into_response();
    };
    if !verify_double_submit(expected.as_str(), &body.token) {
        return CiderError::Forbidden.into_response();
    }
    if body.username.trim().is_empty() {
        return CiderError::BadRequest("username must not be empty".to_owned()).into_response();
    }

    let hash = match hash_password(&body.password) {
        Ok(hash) => hash,
        Err(err) => return err.into_response(),
    };
    let now = Timestamp::now().as_second();
    let created = match state
        .storage
        .users()
        .create(&body.username, &hash, Role::Admin, now)
        .await
    {
        Ok(created) => created,
        // A username that already exists, such as a household member
        // migration 0046 carried over, needs an actionable 409, never an
        // opaque 500.
        Err(StorageError::AlreadyExists(_)) => {
            return CiderError::Conflict(format!(
                "username '{}' already exists (likely migrated) — pick another name, or log in \
                 as the existing user once it has credentials",
                body.username
            ))
            .into_response();
        }
        Err(err) => return CiderError::from(err).into_response(),
    };

    // Creating the credentialed admin has closed the gate. Log the operator in
    // immediately so first-run flows straight into an authenticated session.
    let store = SqliteSessionStore::new(state.storage.pool().clone());
    let session = match store
        .create_session(
            created.id,
            DEFAULT_ADMIN_SESSION_TTL_SECS,
            now,
            user_agent(&headers),
            Some(client_ip.to_string()),
        )
        .await
    {
        Ok(session) => session,
        Err(err) => return err.into_response(),
    };
    session_cookie_response(
        StatusCode::CREATED,
        &headers,
        &session,
        &state.trust,
        peer_ip,
    )
}

/// `POST /api/me/password` — re-verify current, hash new, revoke all sessions.
#[utoipa::path(
    post,
    path = "/api/me/password",
    tag = "auth",
    operation_id = "changeMyPassword",
    request_body = ChangePasswordRequest,
    responses(
        (status = 200, description = "Password changed; all sessions revoked and cookies cleared"),
        (status = 401, description = "The current password did not verify")
    ),
    security(("session_cookie" = []))
)]
pub async fn change_my_password(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Extension(session): axum::Extension<AuthenticatedSession>,
    body: AppJson<ChangePasswordRequest>,
) -> Response {
    let body = body.into_inner();
    let user = match state.storage.users().by_id(session.user_id).await {
        Ok(Some(user)) => user,
        Ok(None) => return CiderError::Unauthorized.into_response(),
        Err(err) => return CiderError::from(err).into_response(),
    };
    if !verify_password(&body.current_password, &user.password_hash) {
        return CiderError::Unauthorized.into_response();
    }
    let new_hash = match hash_password(&body.new_password) {
        Ok(hash) => hash,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = state.storage.users().set_password(user.id, &new_hash).await {
        return CiderError::from(err).into_response();
    }
    // A password change revokes every prior session of the user — the old cookie
    // must no longer authenticate.
    if let Err(err) = SqliteSessionStore::new(state.storage.pool().clone())
        .revoke_all_sessions(user.id)
        .await
    {
        return err.into_response();
    }
    cleared_cookie_response(StatusCode::OK, &headers, &state.trust, peer.ip())
}

/// `GET /api/me/sessions` — the caller's live sessions, this one first.
#[utoipa::path(
    get,
    path = "/api/me/sessions",
    tag = "auth",
    operation_id = "listMySessions",
    responses(
        (status = 200, description = "The caller's live sessions, the current one first, then \
            the most recently seen", body = [SessionView]),
        (status = 401, description = "No signed-in session")
    ),
    security(("session_cookie" = []))
)]
pub async fn list_my_sessions(
    State(state): State<ApiState>,
    Extension(session): Extension<AuthenticatedSession>,
) -> Response {
    match state
        .storage
        .sessions()
        .live_of_user(session.user_id, Timestamp::now().as_second())
        .await
    {
        Ok(records) => {
            // Each part keeps the store's most-recently-seen order.
            let (current, others): (Vec<SessionView>, Vec<SessionView>) = records
                .into_iter()
                .map(|record| SessionView::of(record, session.binding.id()))
                .partition(|view| view.current);
            Json(current.into_iter().chain(others).collect::<Vec<_>>()).into_response()
        }
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `DELETE /api/me/sessions/{handle}` — end one of the caller's sessions.
#[utoipa::path(
    delete,
    path = "/api/me/sessions/{handle}",
    tag = "auth",
    operation_id = "signOutMySession",
    params(("handle" = String, Path, description = "The session's handle from the list")),
    responses(
        (status = 204, description = "The session ended; ending the current one also clears \
            its cookies"),
        (status = 403, description = "The CSRF token is missing or wrong"),
        (status = 404, description = "No live session of the caller has this handle")
    ),
    security(("session_cookie" = []))
)]
pub async fn sign_out_my_session(
    State(state): State<ApiState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Extension(session): Extension<AuthenticatedSession>,
    Path(handle): Path<SessionHandle>,
) -> Response {
    let sessions = state.storage.sessions();
    // Only the caller's own sessions are hashed and compared, so another user's
    // handle answers exactly as an unknown one.
    let target = sessions
        .live_of_user(session.user_id, Timestamp::now().as_second())
        .await
        .map(|records| {
            records
                .into_iter()
                .map(|record| record.id)
                .find(|id| handle.names(id))
        });
    let ended = match target {
        Ok(Some(id)) => sessions
            .delete(&id)
            .await
            .map(|deleted| deleted.then_some(id)),
        unmatched => unmatched,
    };
    match ended {
        Ok(Some(id)) if id == session.binding.id() => {
            cleared_cookie_response(StatusCode::NO_CONTENT, &headers, &state.trust, peer.ip())
        }
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(None) => CiderError::NotFound.into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// `POST /api/me/sessions/sign-out-others` — end every session of the caller
/// but this one.
#[utoipa::path(
    post,
    path = "/api/me/sessions/sign-out-others",
    tag = "auth",
    operation_id = "signOutMyOtherSessions",
    responses(
        (status = 204, description = "Every other session of the caller ended"),
        (status = 403, description = "The CSRF token is missing or wrong")
    ),
    security(("session_cookie" = []))
)]
pub async fn sign_out_my_other_sessions(
    State(state): State<ApiState>,
    Extension(session): Extension<AuthenticatedSession>,
) -> Response {
    match state
        .storage
        .sessions()
        .delete_others_of_user(session.user_id, session.binding.id())
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => CiderError::from(err).into_response(),
    }
}

/// Session-cookie auth: resolve `cider_session`, attach [`AuthenticatedSession`],
/// else `401`.
pub async fn require_session(
    State(state): State<ApiState>,
    headers: HeaderMap,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(credential) = Credential::session(&headers) else {
        return CiderError::Unauthorized.into_response();
    };
    match auth::resolve(&state.storage, &state.verifier, &credential).await {
        Ok(Some(Principal {
            user_id,
            role,
            session: Some(binding),
        })) => {
            request.extensions_mut().insert(AuthenticatedSession {
                user_id,
                is_admin: role == Role::Admin,
                binding,
            });
            next.run(request).await
        }
        Ok(_) => CiderError::Unauthorized.into_response(),
        Err(err) => err.into_response(),
    }
}

/// Accept EITHER a valid api key OR a valid `cider_session` cookie.
///
/// The key is read first; one naming no account falls through to the session.
pub async fn require_either(
    State(state): State<ApiState>,
    headers: HeaderMap,
    mut request: Request,
    next: Next,
) -> Response {
    match auth::resolve_first(
        &state.storage,
        &state.verifier,
        Credential::over_http(&headers),
    )
    .await
    {
        Ok(Some(Resolved { principal, .. })) => {
            request.extensions_mut().insert(AuthenticatedUser {
                user_id: principal.user_id,
            });
            next.run(request).await
        }
        Ok(None) => CiderError::Unauthorized.into_response(),
        Err(err) => err.into_response(),
    }
}

/// Data-surface auth: accept EITHER a valid admin api key OR an admin session.
///
/// The key is read first; one naming no account falls through to the session,
/// one naming a non-admin is `403`. A session must be an admin's (else `403`)
/// and a mutation must carry its CSRF token (safe methods exempt); a key is
/// never CSRF-gated. No credential is `401`. Both attach only an
/// [`AuthenticatedUser`].
pub async fn require_admin_either(
    State(state): State<ApiState>,
    headers: HeaderMap,
    mut request: Request,
    next: Next,
) -> Response {
    match auth::resolve_first(
        &state.storage,
        &state.verifier,
        Credential::over_http(&headers),
    )
    .await
    {
        Ok(Some(Resolved { principal, .. }))
            if principal.is_admin()
                && principal.session.as_ref().is_none_or(|binding| {
                    request.method().is_safe() || binding.csrf_matches(&headers)
                }) =>
        {
            request.extensions_mut().insert(AuthenticatedUser {
                user_id: principal.user_id,
            });
            next.run(request).await
        }
        Ok(Some(_)) => CiderError::Forbidden.into_response(),
        Ok(None) => CiderError::Unauthorized.into_response(),
        Err(err) => err.into_response(),
    }
}

/// Require the signed-in session's owner to be an admin, else `403`; no
/// signed-in session is `401`.
pub async fn require_admin(
    State(_state): State<ApiState>,
    request: Request,
    next: Next,
) -> Response {
    let is_admin = request
        .extensions()
        .get::<AuthenticatedSession>()
        .map(|session| session.is_admin);
    match is_admin {
        Some(true) => next.run(request).await,
        Some(false) => CiderError::Forbidden.into_response(),
        None => CiderError::Unauthorized.into_response(),
    }
}

/// Session-bound CSRF guard for the state-changing routes.
///
/// The `X-CSRF-Token` header must carry the session's bound CSRF token, else
/// `403`; no signed-in session is `401`. Safe methods (`GET`/`HEAD`/`OPTIONS`/
/// `TRACE`) are exempt.
pub async fn require_csrf(
    State(_state): State<ApiState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if request.method().is_safe() {
        return next.run(request).await;
    }
    let csrf_matches = request
        .extensions()
        .get::<AuthenticatedSession>()
        .map(|session| session.binding.csrf_matches(&headers));
    match csrf_matches {
        Some(true) => next.run(request).await,
        Some(false) => CiderError::Forbidden.into_response(),
        None => CiderError::Unauthorized.into_response(),
    }
}

// Both cookies last as long as the session, so it outlives a browser restart.
fn session_cookie_response(
    status: StatusCode,
    headers: &HeaderMap,
    session: &Session,
    trust: &TrustConfig,
    peer_ip: IpAddr,
) -> Response {
    let scheme = cookie_scheme(headers, trust, peer_ip);
    let lifetime = Duration::from_secs(DEFAULT_ADMIN_SESSION_TTL_SECS.unsigned_abs());
    let mut response = status.into_response();
    let out = response.headers_mut();
    out.append(
        SET_COOKIE,
        build_set_cookie(SESSION_COOKIE, &session.id, lifetime, true, scheme),
    );
    out.append(
        SET_COOKIE,
        build_set_cookie(CSRF_COOKIE, &session.csrf_token, lifetime, false, scheme),
    );
    response
}

fn cleared_cookie_response(
    status: StatusCode,
    headers: &HeaderMap,
    trust: &TrustConfig,
    peer_ip: IpAddr,
) -> Response {
    let scheme = cookie_scheme(headers, trust, peer_ip);
    let mut response = status.into_response();
    let out = response.headers_mut();
    out.append(SET_COOKIE, build_clear_cookie(SESSION_COOKIE, true, scheme));
    out.append(SET_COOKIE, build_clear_cookie(CSRF_COOKIE, false, scheme));
    response
}

fn cookie_scheme(
    headers: &HeaderMap,
    trust: &TrustConfig,
    peer_ip: IpAddr,
) -> crate::cookies::Scheme {
    let peer_trusted = is_trusted_peer(peer_ip, trust.trusted_proxies());
    effective_scheme(
        trust.cookie_secure(),
        scheme_from_headers(headers, peer_trusted),
    )
}

fn user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(|agent| agent.chars().take(USER_AGENT_MAX_CHARS).collect())
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use cider_core::Role;
    use tower::ServiceExt;

    use crate::router::test_harness::router_with_bootstrap_token;

    #[tokio::test]
    async fn bootstrap_with_the_real_token_creates_the_first_admin_and_closes_the_gate() {
        let (app, storage, _dir, token) = router_with_bootstrap_token().await;
        // Soak state: a sentinel admin whose non-argon2 hash leaves the gate open.
        storage
            .users()
            .create("admin", "!seed", Role::Admin, 1)
            .await
            .expect("sentinel admin");
        assert!(
            !storage
                .users()
                .credentialed_admin_exists()
                .await
                .expect("gate"),
            "gate is open with only a sentinel admin",
        );

        let body = format!(r#"{{"username":"op","password":"correct horse","token":"{token}"}}"#);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/bootstrap")
                    .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        9000,
                    ))))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(
            StatusCode::CREATED,
            resp.status(),
            "a correct token creates the first admin",
        );
        let cookies: Vec<String> = resp
            .headers()
            .get_all(axum::http::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(str::to_owned)
            .collect();
        assert!(
            cookies.iter().any(|c| c.starts_with("cider_session=")),
            "bootstrap sets the session cookie: {cookies:?}",
        );
        assert!(
            cookies.iter().any(|c| c.starts_with("cider_csrf=")),
            "bootstrap sets the csrf cookie: {cookies:?}",
        );

        assert!(
            storage
                .users()
                .credentialed_admin_exists()
                .await
                .expect("gate closed"),
            "creating the first credentialed admin closes the gate",
        );

        // A second bootstrap, even with the same token, is now refused.
        let body = format!(r#"{{"username":"op2","password":"another pw","token":"{token}"}}"#);
        let again = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/bootstrap")
                    .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        9000,
                    ))))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(
            StatusCode::FORBIDDEN,
            again.status(),
            "bootstrap is closed once a credentialed admin exists",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn bootstrap_with_a_migrated_username_is_a_409_conflict() {
        let (app, storage, _dir, token) = router_with_bootstrap_token().await;
        storage
            .users()
            .create("kostovster", "!migrated", Role::User, 1)
            .await
            .expect("migrated user");

        let body =
            format!(r#"{{"username":"kostovster","password":"correct horse","token":"{token}"}}"#);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/bootstrap")
                    .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        9000,
                    ))))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(
            StatusCode::CONFLICT,
            resp.status(),
            "a username collision with a migrated user is a 409, never a 500",
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json body");
        assert!(
            value["message"]
                .as_str()
                .expect("message string")
                .contains("already exists"),
            "the 409 names the collision: {value}",
        );
        storage.close().await;
    }
}
