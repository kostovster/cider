//! Calendar-feed token management (`/api/calendar/tokens`).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;

use cider_common::api::AppJson;
use cider_common::auth::calendar_token::GeneratedCalendarToken;
use cider_common::error::CiderError;
use cider_storage::{CalendarTokenView, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::state::ApiKeyVerifier;

/// Body for `POST /api/calendar/tokens` — issue a calendar-feed token.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct CreateCalendarTokenRequest {
    /// Optional operator label for the token (shown in the list).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional token lifetime in seconds from now. Omitted or `0`, the token
    /// never expires unless revoked.
    #[serde(default)]
    pub expires_in_secs: Option<u64>,
}

/// Response to a successful token mint — carries the one-time plaintext.
#[derive(Serialize, Deserialize, ToSchema)]
pub struct CreatedCalendarToken {
    /// Surrogate primary key (the revoke target).
    pub id: i64,
    /// Non-secret lookup prefix (also shown by the list endpoint).
    pub prefix: String,
    /// Operator label, when given.
    pub name: Option<String>,
    /// Expiry time (Unix seconds), or `null` for a token that never expires.
    pub expires_at: Option<i64>,
    /// The full plaintext token. Shown EXACTLY ONCE — it is never stored or
    /// returned again. Present it to the calendar app as
    /// `…/api/calendar.ics?token=<this>`.
    pub token: String,
}

/// Redacted read view of a calendar token (the list rows). No hash, no
/// plaintext.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CalendarTokenViewDto {
    /// Surrogate primary key.
    pub id: i64,
    /// Non-secret lookup prefix.
    pub prefix: String,
    /// Operator label, when given.
    pub name: Option<String>,
    /// Creation time (Unix seconds).
    pub created_at: i64,
    /// Last use time (Unix seconds), or `null` if never used.
    pub last_used_at: Option<i64>,
    /// Expiry time (Unix seconds), or `null` for no expiry.
    pub expires_at: Option<i64>,
    /// Whether the token has been revoked.
    pub revoked: bool,
}

impl From<CalendarTokenView> for CalendarTokenViewDto {
    fn from(view: CalendarTokenView) -> Self {
        Self {
            id: view.id,
            prefix: view.prefix,
            name: view.name,
            created_at: view.created_at,
            last_used_at: view.last_used_at,
            expires_at: view.expires_at,
            revoked: view.revoked,
        }
    }
}

/// `POST /api/calendar/tokens` — mint a calendar-feed token.
#[utoipa::path(
    post,
    path = "/api/calendar/tokens",
    tag = "calendar",
    request_body = CreateCalendarTokenRequest,
    responses(
        (status = 201, description = "Token created; plaintext returned once", body = CreatedCalendarToken),
        (status = 401, description = "Missing or invalid api key")
    ),
    security(("api_key" = []))
)]
pub async fn create_calendar_token(
    State(storage): State<Storage>,
    State(verifier): State<ApiKeyVerifier>,
    body: AppJson<CreateCalendarTokenRequest>,
) -> Result<(StatusCode, Json<CreatedCalendarToken>), CiderError> {
    let request = body.into_inner();
    let now = Timestamp::now().as_second();
    let expires_at = resolve_expiry(now, request.expires_in_secs);
    let generated = GeneratedCalendarToken::mint(verifier.hmac_key());
    let record = storage
        .calendar_tokens()
        .create(
            &generated.prefix,
            &generated.token_hash,
            request.name.as_deref(),
            now,
            expires_at,
        )
        .await?;
    let response = CreatedCalendarToken {
        id: record.id,
        prefix: record.prefix,
        name: record.name,
        expires_at: record.expires_at,
        // The one-time plaintext, copied out of the Zeroizing wrapper into the
        // response body; it is never persisted or logged.
        token: generated.plaintext.to_string(),
    };
    Ok((StatusCode::CREATED, Json(response)))
}

// A lifetime of `0` means no expiry, so an explicit zero never mints an
// already-dead token.
fn resolve_expiry(now: i64, request_secs: Option<u64>) -> Option<i64> {
    let lifetime = request_secs?;
    if lifetime == 0 {
        return None;
    }
    // Saturate rather than overflow on an absurd lifetime — a far-future expiry
    // is effectively "never", which is the intent.
    Some(now.saturating_add(i64::try_from(lifetime).unwrap_or(i64::MAX)))
}

/// `GET /api/calendar/tokens` — list calendar tokens, redacted.
#[utoipa::path(
    get,
    path = "/api/calendar/tokens",
    tag = "calendar",
    responses(
        (status = 200, description = "Calendar tokens (redacted)", body = [CalendarTokenViewDto]),
        (status = 401, description = "Missing or invalid api key")
    ),
    security(("api_key" = []))
)]
pub async fn list_calendar_tokens(
    State(storage): State<Storage>,
) -> Result<Json<Vec<CalendarTokenViewDto>>, CiderError> {
    let rows = storage.calendar_tokens().list().await?;
    Ok(Json(
        rows.into_iter().map(CalendarTokenViewDto::from).collect(),
    ))
}

/// `DELETE /api/calendar/tokens/{id}` — revoke a calendar token.
#[utoipa::path(
    delete,
    path = "/api/calendar/tokens/{id}",
    tag = "calendar",
    params(("id" = i64, Path, description = "Calendar token id")),
    responses(
        (status = 204, description = "Revoked"),
        (status = 401, description = "Missing or invalid api key")
    ),
    security(("api_key" = []))
)]
pub async fn revoke_calendar_token(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    storage.calendar_tokens().revoke(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::panic)]
    use super::resolve_expiry;

    #[test]
    fn a_requested_lifetime_counts_from_now() {
        assert_eq!(Some(1_100), resolve_expiry(1_000, Some(100)));
    }

    #[test]
    fn no_requested_lifetime_means_no_expiry() {
        assert_eq!(None, resolve_expiry(1_000, None));
    }

    #[test]
    fn explicit_zero_lifetime_is_no_expiry_not_immediate_death() {
        assert_eq!(None, resolve_expiry(1_000, Some(0)));
    }

    #[test]
    fn absurd_lifetime_saturates_rather_than_overflows() {
        assert_eq!(Some(i64::MAX), resolve_expiry(1_000, Some(u64::MAX)));
    }
}
