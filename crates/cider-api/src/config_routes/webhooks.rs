//! `/api/webhooks` — CloudEvents webhook subscriber CRUD + test + recent.
//!
//! The destination URL is validated through
//! [`SafeWebhookUrl`] on every create / update so
//! an SSRF or cleartext-credential target is rejected at the boundary, never
//! reaching the delivery worker.
//!
//! Every row-mutating handler rebuilds the running bus's subscriber list
//! once its write has committed, so a created / retargeted / deleted subscriber
//! reaches delivery without a restart. Persist-then-refresh: a rejected or
//! failed write returns before the refresh, leaving the live list untouched.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::rfc3339;
use cider_common::settings_validation;
use cider_events::{
    DeliveryOutcome, Event, EventBus, HealthSnapshot, IndexerFailed, OutcomeRecord, SafeWebhookUrl,
    Subscriber,
};
use cider_storage::{NewSubscriber, Storage, SubscriberRecord, SubscriberUpdate};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use utoipa::ToSchema;

use crate::config_routes::settings::{self, CredentialRequest, SecretUpdate, StoredCredential};
use crate::config_routes::time;
use crate::operator_routes::OperatorRoutes;
use crate::state::WebhookPolicy;
use crate::webhook_bus;

const ROUTE_WEBHOOKS: &str = "/api/webhooks";
const ROUTE_WEBHOOK_BY_ID: &str = "/api/webhooks/{id}";
const ROUTE_WEBHOOK_TEST: &str = "/api/webhooks/{id}/test";
const ROUTE_WEBHOOK_RECENT: &str = "/api/webhooks/{id}/recent";

const TEST_EVENT_INDEXER: &str = "cider";
const TEST_EVENT_REASON: &str = "webhook test delivery";

const WEBHOOK_URL_CREDENTIALS_FIX: &str = "send a token in the bearer field instead";

/// Read view of a configured webhook subscriber. The bearer is reduced to a
/// presence flag — the value is never returned.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SubscriberView {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen label.
    pub name: String,
    /// Delivery endpoint URL.
    pub url: String,
    /// Event-type glob this subscriber receives (e.g. `cider.media.*`).
    pub event_filter: String,
    /// Whether a bearer token is stored. The value is never returned.
    pub has_bearer: bool,
    /// Whether the event bus delivers to this subscriber.
    pub enabled: bool,
    /// Creation time, Unix seconds.
    pub created_at: i64,
}

impl From<SubscriberRecord> for SubscriberView {
    fn from(record: SubscriberRecord) -> Self {
        Self {
            id: record.id,
            name: record.name,
            url: record.url,
            event_filter: record.event_filter,
            has_bearer: record.bearer.is_some(),
            enabled: record.enabled,
            created_at: record.created_at.as_second(),
        }
    }
}

/// Create body for a webhook subscriber. Carries the plaintext bearer on the
/// write path; no response type ever serialises it back.
#[derive(Deserialize, ToSchema)]
pub struct CreateSubscriberRequest {
    /// Operator-chosen label.
    pub name: String,
    /// Delivery endpoint URL — validated against SSRF / cleartext foot-guns.
    pub url: String,
    /// Event-type glob this subscriber receives.
    pub event_filter: String,
    /// Plaintext bearer token, or absent for no auth.
    #[serde(default)]
    pub bearer: Option<String>,
    /// Whether the event bus delivers to this subscriber.
    pub enabled: bool,
}

/// Partial update body for a webhook subscriber (PATCH semantics). An absent
/// field leaves the column unchanged; an absent, `null` or blank `bearer` keeps
/// the stored token.
#[derive(Default, Deserialize, ToSchema)]
pub struct UpdateSubscriberRequest {
    /// New display name, or absent to leave unchanged.
    #[serde(default)]
    pub name: Option<String>,
    /// New delivery URL (re-validated), or absent to leave unchanged.
    #[serde(default)]
    pub url: Option<String>,
    /// New event-type glob, or absent to leave unchanged.
    #[serde(default)]
    pub event_filter: Option<String>,
    /// New plaintext bearer to rotate to, or absent, `null` or blank to keep
    /// the stored one. Required to move a subscriber holding a bearer to
    /// another URL.
    #[serde(default)]
    pub bearer: Option<String>,
    /// New enabled flag, or absent to leave unchanged.
    #[serde(default)]
    pub enabled: Option<bool>,
}

const WEBHOOK_CREDENTIAL: &str = "webhook bearer";

/// The result of a `test` delivery, rendered for the operator.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TestResult {
    /// `"delivered"`, `"rejected"`, or `"exhausted"`.
    pub outcome: String,
}

/// One recorded delivery outcome on the recent-health read.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct DeliveryRecordView {
    /// `"delivered"`, `"rejected"`, or `"exhausted"`.
    pub outcome: String,
    /// When the outcome was recorded (RFC3339).
    pub at: String,
}

impl From<OutcomeRecord> for DeliveryRecordView {
    fn from(record: OutcomeRecord) -> Self {
        Self {
            outcome: outcome_str(record.outcome).to_owned(),
            at: rfc3339::print(record.at),
        }
    }
}

/// The recent delivery health of a subscriber.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SubscriberHealthView {
    /// Most recent successful delivery (RFC3339), when any.
    pub last_success: Option<String>,
    /// Most recent failed delivery (RFC3339), when any.
    pub last_failure: Option<String>,
    /// The most recent delivery outcomes, oldest first.
    pub recent: Vec<DeliveryRecordView>,
}

impl From<HealthSnapshot> for SubscriberHealthView {
    fn from(snapshot: HealthSnapshot) -> Self {
        Self {
            last_success: snapshot.last_success.map(rfc3339::print),
            last_failure: snapshot.last_failure.map(rfc3339::print),
            recent: snapshot
                .recent
                .into_iter()
                .map(DeliveryRecordView::from)
                .collect(),
        }
    }
}

const fn outcome_str(outcome: DeliveryOutcome) -> &'static str {
    match outcome {
        DeliveryOutcome::Delivered => "delivered",
        DeliveryOutcome::Rejected => "rejected",
        DeliveryOutcome::Exhausted => "exhausted",
    }
}

fn validate_url(raw: &str, allow_private: bool) -> Result<SafeWebhookUrl, CiderError> {
    let parsed = if allow_private {
        SafeWebhookUrl::parse_allowing_private(raw)
    } else {
        SafeWebhookUrl::parse(raw)
    };
    let url = parsed.map_err(|err| CiderError::BadRequest(err.to_string()))?;
    settings_validation::refuse_url_credentials(
        raw,
        cider_events::url::WEBHOOK_URL_LABEL,
        WEBHOOK_URL_CREDENTIALS_FIX,
    )?;
    Ok(url)
}

// The delivery bus keys per-subscriber health by name, so two rows sharing one name share one health record and `GET /api/webhooks/{id}/recent` would report the other row's outcomes — a silently failing target could read healthy.
// The table carries no `UNIQUE` constraint (a legacy duplicate would make one unapplyable), so the guard lives at the write boundary.
async fn reject_duplicate_name(
    storage: &Storage,
    name: &str,
    keep: Option<i64>,
) -> Result<(), CiderError> {
    storage
        .subscribers()
        .list()
        .await
        .map_err(CiderError::from)
        .and_then(|records| {
            if records
                .iter()
                .any(|record| record.name == name && Some(record.id) != keep)
            {
                Err(CiderError::Conflict(format!(
                    "a webhook subscriber named \"{name}\" already exists"
                )))
            } else {
                Ok(())
            }
        })
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(ROUTE_WEBHOOKS, get(list_webhooks).post(create_webhook))
        .route(
            ROUTE_WEBHOOK_BY_ID,
            get(get_webhook)
                .patch(update_webhook)
                .delete(delete_webhook),
        )
        .route(ROUTE_WEBHOOK_TEST, post(test_webhook))
        .route(ROUTE_WEBHOOK_RECENT, get(recent_webhook))
}

/// `GET /api/webhooks` — list every webhook subscriber.
#[utoipa::path(
    get,
    path = "/api/webhooks",
    tag = "webhooks",
    responses((status = 200, description = "Webhook subscribers", body = [SubscriberView])),
    security(("api_key" = []))
)]
pub async fn list_webhooks(
    State(storage): State<Storage>,
) -> Result<Json<Vec<SubscriberView>>, CiderError> {
    let records = storage.subscribers().list().await?;
    Ok(Json(
        records.into_iter().map(SubscriberView::from).collect(),
    ))
}

/// `GET /api/webhooks/{id}` — fetch one webhook subscriber.
#[utoipa::path(
    get,
    path = "/api/webhooks/{id}",
    tag = "webhooks",
    params(("id" = i64, Path, description = "Subscriber id")),
    responses(
        (status = 200, description = "Webhook subscriber", body = SubscriberView),
        (status = 404, description = "No such subscriber")
    ),
    security(("api_key" = []))
)]
pub async fn get_webhook(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<Json<SubscriberView>, CiderError> {
    storage
        .subscribers()
        .by_id(id)
        .await?
        .map(|record| Json(SubscriberView::from(record)))
        .ok_or(CiderError::NotFound)
}

/// `POST /api/webhooks` — create a webhook subscriber.
#[utoipa::path(
    post,
    path = "/api/webhooks",
    tag = "webhooks",
    request_body = CreateSubscriberRequest,
    responses(
        (status = 201, description = "Created subscriber", body = SubscriberView),
        (status = 400, description = "Invalid (SSRF/cleartext) webhook URL"),
        (status = 409, description = "A subscriber already carries that name")
    ),
    security(("api_key" = []))
)]
pub async fn create_webhook(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(events): State<Arc<EventBus>>,
    body: AppJson<CreateSubscriberRequest>,
) -> Result<(StatusCode, Json<SubscriberView>), CiderError> {
    let request = body.into_inner();
    // Validate the URL before persisting so an SSRF/cleartext target never lands
    // in the table; the validated form is stored verbatim.
    let url = validate_url(&request.url, policy.allow_private())?;
    reject_duplicate_name(&storage, &request.name, None).await?;
    let created_at = time::now_whole_second();
    let record = storage
        .subscribers()
        .create(&NewSubscriber {
            name: request.name,
            url: url.as_str().to_owned(),
            event_filter: request.event_filter,
            bearer: request.bearer,
            enabled: request.enabled,
            created_at,
        })
        .await?;
    webhook_bus::refresh_subscribers(&storage, &policy.egress(), &events).await;
    Ok((StatusCode::CREATED, Json(SubscriberView::from(record))))
}

/// `PATCH /api/webhooks/{id}` — partial update of a webhook subscriber.
#[utoipa::path(
    patch,
    path = "/api/webhooks/{id}",
    tag = "webhooks",
    params(("id" = i64, Path, description = "Subscriber id")),
    request_body = UpdateSubscriberRequest,
    responses(
        (status = 200, description = "Updated subscriber", body = SubscriberView),
        (status = 400, description = "Invalid (SSRF/cleartext) webhook URL, or a new URL without the bearer the subscriber holds"),
        (status = 404, description = "No such subscriber"),
        (status = 409, description = "Another subscriber already carries that name")
    ),
    security(("api_key" = []))
)]
pub async fn update_webhook(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(events): State<Arc<EventBus>>,
    Path(id): Path<i64>,
    body: AppJson<UpdateSubscriberRequest>,
) -> Result<Json<SubscriberView>, CiderError> {
    let request = body.into_inner();
    // Re-validate a present URL through the same SSRF guard; an absent URL is
    // left unchanged (the stored value was validated at its own write).
    let url = match request.url {
        Some(raw) => Some(
            validate_url(&raw, policy.allow_private())?
                .as_str()
                .to_owned(),
        ),
        None => None,
    };
    let stored = storage
        .subscribers()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let secret = request.bearer.map_or(SecretUpdate::Keep, SecretUpdate::Set);
    settings::guard_stored_secret_against_url_change(
        CredentialRequest {
            url: url.as_deref(),
            rides_stored: secret.rides_stored(),
        },
        StoredCredential {
            url: Some(&stored.url),
            present: stored.bearer.is_some(),
        },
        WEBHOOK_CREDENTIAL,
    )?;
    let bearer = settings::merge_secret(secret, stored.bearer);
    if let Some(name) = request.name.as_deref() {
        reject_duplicate_name(&storage, name, Some(id)).await?;
    }
    let updated = storage
        .subscribers()
        .update(
            id,
            &SubscriberUpdate {
                name: request.name,
                url,
                event_filter: request.event_filter,
                bearer,
                enabled: request.enabled,
            },
        )
        .await?
        .ok_or(CiderError::NotFound)?;
    webhook_bus::refresh_subscribers(&storage, &policy.egress(), &events).await;
    Ok(Json(SubscriberView::from(updated)))
}

/// `DELETE /api/webhooks/{id}` — delete a webhook subscriber.
#[utoipa::path(
    delete,
    path = "/api/webhooks/{id}",
    tag = "webhooks",
    params(("id" = i64, Path, description = "Subscriber id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such subscriber")
    ),
    security(("api_key" = []))
)]
pub async fn delete_webhook(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(events): State<Arc<EventBus>>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    storage
        .subscribers()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    storage.subscribers().delete(id).await?;
    webhook_bus::refresh_subscribers(&storage, &policy.egress(), &events).await;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/webhooks/{id}/test` — POST a synthetic CloudEvent to the
/// subscriber and report the delivery outcome.
#[utoipa::path(
    post,
    path = "/api/webhooks/{id}/test",
    tag = "webhooks",
    params(("id" = i64, Path, description = "Subscriber id")),
    responses(
        (status = 200, description = "Test delivery ran (see outcome field)", body = TestResult),
        (status = 404, description = "No such subscriber"),
        (status = 502, description = "Could not build the delivery client")
    ),
    security(("api_key" = []))
)]
pub async fn test_webhook(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    Path(id): Path<i64>,
) -> Result<Json<TestResult>, CiderError> {
    let record = storage
        .subscribers()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let subscriber = subscriber_from_record(&record, policy.allow_private())?;
    let event = Event::IndexerFailed(IndexerFailed {
        indexer: TEST_EVENT_INDEXER.to_owned(),
        reason: TEST_EVENT_REASON.to_owned(),
    });
    let envelope = event
        .as_cloudevents()
        .map_err(|err| CiderError::Internal(err.to_string()))?;
    // A one-shot delivery client with the same no-redirect policy and egress
    // guard the bus uses, built per request — the test path is rare.
    let client = cider_events::delivery_client(policy.egress())
        .map_err(|err| CiderError::Upstream(err.to_string()))?;
    // Deliver with no retry waits: a test should report the first verdict
    // immediately rather than block the operator for the 5s/30s/5min schedule.
    let outcome =
        cider_events::deliver(&client, &subscriber, &envelope, &[], &Semaphore::new(1)).await;
    Ok(Json(TestResult {
        outcome: outcome_str(outcome).to_owned(),
    }))
}

/// `GET /api/webhooks/{id}/recent` — the subscriber's recent delivery health.
#[utoipa::path(
    get,
    path = "/api/webhooks/{id}/recent",
    tag = "webhooks",
    params(("id" = i64, Path, description = "Subscriber id")),
    responses(
        (status = 200, description = "Recent delivery health", body = SubscriberHealthView),
        (status = 404, description = "No such subscriber, or it is not currently delivering")
    ),
    security(("api_key" = []))
)]
pub async fn recent_webhook(
    State(storage): State<Storage>,
    State(events): State<Arc<EventBus>>,
    Path(id): Path<i64>,
) -> Result<Json<SubscriberHealthView>, CiderError> {
    let record = storage
        .subscribers()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    // The bus keys health by subscriber name and its list tracks every write, so
    // an absent handle means the row is not on it — disabled, or its URL fails
    // the current egress policy. That is a 404, not an empty health record.
    let health = events
        .subscriber_health(&record.name)
        .ok_or(CiderError::NotFound)?;
    Ok(Json(SubscriberHealthView::from(health.snapshot())))
}

// `allow_private` is the operator's current opt-in, so a row created under a wider one no longer tests.
fn subscriber_from_record(
    record: &SubscriberRecord,
    allow_private: bool,
) -> Result<Subscriber, CiderError> {
    webhook_bus::subscriber_from_record(record, allow_private)
        .map_err(|err| CiderError::BadRequest(err.to_string()))
}

#[cfg(test)]
mod test {
    use super::{
        DeliveryRecordView, SubscriberHealthView, SubscriberView, outcome_str, validate_url,
    };
    use cider_events::{DeliveryOutcome, HealthSnapshot, OutcomeRecord};
    use cider_storage::SubscriberRecord;
    use jiff::Timestamp;

    const PRIVATE_URL: &str = "http://192.168.1.10/hook";
    const LOOPBACK_URL: &str = "http://127.0.0.1/hook";
    const METADATA_URL: &str = "http://169.254.169.254/latest/meta-data";

    #[test]
    fn create_rejects_private_target_when_allow_private_false() {
        assert!(
            validate_url(PRIVATE_URL, false).is_err(),
            "with allow_private=false a private (LAN) target must be rejected on create/update",
        );
    }

    #[test]
    fn create_permits_private_target_when_allow_private_true() {
        assert!(
            validate_url(PRIVATE_URL, true).is_ok(),
            "with allow_private=true a private (LAN) target must pass create/update validation",
        );
    }

    #[test]
    fn loopback_and_metadata_stay_rejected_even_when_allow_private_true() {
        assert!(
            validate_url(LOOPBACK_URL, true).is_err(),
            "loopback must never pass, regardless of allow_private",
        );
        assert!(
            validate_url(METADATA_URL, true).is_err(),
            "cloud-metadata link-local must never pass, regardless of allow_private",
        );
    }

    #[test]
    fn view_reduces_bearer_to_presence_flag() {
        let record = SubscriberRecord {
            id: 3,
            name: "hook".to_owned(),
            url: "https://hooks.example/cider".to_owned(),
            event_filter: "cider.media.*".to_owned(),
            bearer: Some("super-secret".to_owned()),
            enabled: true,
            created_at: Timestamp::from_second(100).expect("ts"),
        };
        let view = SubscriberView::from(record);
        assert!(view.has_bearer);
        let json = serde_json::to_string(&view).expect("serialize");
        assert!(!json.contains("super-secret"), "bearer leaked: {json}");
        assert!(json.contains("has_bearer"));
    }

    #[test]
    fn the_health_prints_its_instants_with_the_fraction_in_three_six_or_nine_digits() {
        let snapshot = HealthSnapshot {
            last_success: Some("2026-11-17T10:00:00.123456789Z".parse().expect("instant")),
            last_failure: Some("2026-11-17T10:00:00.5Z".parse().expect("instant")),
            recent: vec![
                OutcomeRecord {
                    outcome: DeliveryOutcome::Delivered,
                    at: "2026-11-17T10:00:00.1234Z".parse().expect("instant"),
                },
                OutcomeRecord {
                    outcome: DeliveryOutcome::Rejected,
                    at: "2026-11-17T10:00:01Z".parse().expect("instant"),
                },
            ],
        };
        assert_eq!(
            SubscriberHealthView {
                last_success: Some("2026-11-17T10:00:00.123456789+00:00".to_owned()),
                last_failure: Some("2026-11-17T10:00:00.500+00:00".to_owned()),
                recent: vec![
                    DeliveryRecordView {
                        outcome: "delivered".to_owned(),
                        at: "2026-11-17T10:00:00.123400+00:00".to_owned(),
                    },
                    DeliveryRecordView {
                        outcome: "rejected".to_owned(),
                        at: "2026-11-17T10:00:01+00:00".to_owned(),
                    },
                ],
            },
            SubscriberHealthView::from(snapshot),
        );
    }

    #[test]
    fn outcome_strings_are_stable() {
        assert_eq!("delivered", outcome_str(DeliveryOutcome::Delivered));
        assert_eq!("rejected", outcome_str(DeliveryOutcome::Rejected));
        assert_eq!("exhausted", outcome_str(DeliveryOutcome::Exhausted));
    }
}
