//! `/api/indexers` — CRUD + live `/test` health probes, of a stored indexer or
//! of unsaved settings.
//!
//! The `/test` probe needs an
//! adapter factory, which the API may NOT touch — it routes through the
//! `cider-search` orchestrator's [`cider_search::probe_indexer`] instead.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::settings_validation::{
    self, INDEXER_URL_CREDENTIALS_FIX, INDEXER_URL_LABEL, validate_egress_url,
};
use cider_core::{Health, IndexerAuth, IndexerCategory, IndexerTimeout, TrackerKind};
use cider_search::{AdapterCache, probe_indexer, probe_slskd};
use cider_storage::{
    IndexerRecord, IndexerUpdate, NewDownloadClient, NewIndexer, Prober, SlskdAddresses, Storage,
};
use jiff::Timestamp;

use crate::config_routes::settings::{self, CredentialRequest, StoredCredential};
use crate::config_routes::view::{
    AuthInput, AuthUpdate, CreateIndexerRequest, IndexerSitOutView, IndexerStats, IndexerView,
    ProbeIndexerRequest, ProbeResult, UpdateIndexerRequest, keeps_stored,
};
use crate::config_routes::{download_clients, slskd};
use crate::config_routes::{render_client_probe, render_indexer_probe};
use crate::state::WebhookPolicy;
use crate::ws::EventHub;

const SEARCH_TIME_WINDOW_SECS: i64 = 30 * 86_400;
const INDEXER_CREDENTIAL: &str = "indexer credential";

struct Usage {
    now: i64,
    imported: HashMap<i64, u64>,
    answer_times: HashMap<i64, u64>,
    last_searched_at: HashMap<i64, i64>,
    slskds: SlskdAddresses,
}

impl Usage {
    async fn read(storage: &Storage) -> Result<Self, CiderError> {
        let now = Timestamp::now().as_second();
        Ok(Self {
            now,
            imported: storage.grab_history().imported_by_indexer().await?,
            answer_times: storage
                .indexer_search_outcomes()
                .answer_times(now - SEARCH_TIME_WINDOW_SECS)
                .await?,
            last_searched_at: storage.indexer_search_outcomes().last_searched_at().await?,
            slskds: storage.slskd().addresses().await?,
        })
    }

    async fn view(
        &self,
        storage: &Storage,
        record: IndexerRecord,
    ) -> Result<IndexerView, CiderError> {
        let timeouts_in_a_row = storage
            .indexer_search_outcomes()
            .streak(record.id)
            .await?
            .map_or(0, |streak| streak.timeouts_in_a_row);
        let sit_out = record
            .sit_out
            .as_ref()
            .and_then(|run| IndexerSitOutView::holding(run, timeouts_in_a_row, self.now));
        let failing = record
            .sit_out
            .as_ref()
            .filter(|run| run.holds_for_a_failure(self.now));
        let stats = IndexerStats {
            health: served_health(&record, self.now),
            last_error: failing.map(|run| run.detail().as_str().to_owned()),
            imported_count: self.imported.get(&record.id).copied().unwrap_or(0),
            avg_search_ms: self.answer_times.get(&record.id).copied(),
            last_search_at: self.last_searched_at.get(&record.id).copied(),
            sit_out,
            download_client_id: (record.kind == TrackerKind::Soulseek)
                .then(|| self.slskds.client_at(&record.url))
                .flatten(),
        };
        Ok(IndexerView::new(record, stats))
    }
}

fn served_health(record: &IndexerRecord, now: i64) -> Option<Health> {
    if record
        .sit_out
        .as_ref()
        .is_some_and(|run| run.holds_for_a_failure(now))
    {
        Some(Health::Unhealthy)
    } else if record.last_health_check_at.is_some() || record.sit_out.is_some() {
        Some(Health::Healthy)
    } else {
        None
    }
}

fn validate_kind(kind: &str) -> Result<TrackerKind, CiderError> {
    TrackerKind::parse(kind).ok_or_else(|| {
        CiderError::BadRequest(format!(
            "kind must be one of {}; got `{kind}`",
            TrackerKind::ALL.map(TrackerKind::as_str).join(", ")
        ))
    })
}

// One-directional: api_key stays valid for the Usenet / torrent kinds that legitimately use it, so the guard keys off the kind, not the auth.
fn validate_soulseek_create_auth(kind: TrackerKind, auth: &AuthInput) -> Result<(), CiderError> {
    match auth {
        _ if kind != TrackerKind::Soulseek => Ok(()),
        AuthInput::ApiKey { key } => refuse_blank_soulseek_key(key),
        _ => Err(soulseek_auth_error()),
    }
}

fn validate_soulseek_update_auth(kind: TrackerKind, auth: &AuthUpdate) -> Result<(), CiderError> {
    match auth {
        _ if kind != TrackerKind::Soulseek => Ok(()),
        AuthUpdate::ApiKey { key } => refuse_blank_soulseek_key(key),
        _ => Err(soulseek_auth_error()),
    }
}

fn soulseek_auth_error() -> CiderError {
    CiderError::BadRequest("a soulseek indexer must authenticate by api_key".to_owned())
}

// Its download client shares the key, and would be blanked with it.
fn refuse_blank_soulseek_key(key: &str) -> Result<(), CiderError> {
    if key.trim().is_empty() {
        Err(CiderError::BadRequest(
            "a soulseek indexer requires a non-empty key".to_owned(),
        ))
    } else {
        Ok(())
    }
}

fn validate_timeout_secs(timeout_secs: Option<u32>) -> Result<Option<IndexerTimeout>, CiderError> {
    timeout_secs
        .map(|secs| {
            IndexerTimeout::new(secs).map_err(|refusal| CiderError::BadRequest(refusal.to_string()))
        })
        .transpose()
}

fn secret_rides_stored(auth: Option<&AuthUpdate>) -> bool {
    match auth {
        None => true,
        Some(AuthUpdate::FormLogin { password, .. }) => keeps_stored(password.as_deref()),
        Some(_) => false,
    }
}

// Reject a switch to `form_login` from another auth kind that leaves the username or password to the stored credential, which has neither.
fn validate_form_login_switch(stored: &IndexerAuth, auth: &AuthUpdate) -> Result<(), CiderError> {
    let AuthUpdate::FormLogin { username, password } = auth else {
        return Ok(());
    };
    let complete = !keeps_stored(username.as_deref()) && !keeps_stored(password.as_deref());
    if complete || matches!(stored, IndexerAuth::FormLogin(_)) {
        Ok(())
    } else {
        Err(CiderError::BadRequest(
            "switching auth to form_login requires both username and password".to_owned(),
        ))
    }
}

fn categories_for(
    kind: TrackerKind,
    tokens: &[String],
) -> Result<Vec<IndexerCategory>, CiderError> {
    // slskd ignores categories (it searches by query), so a soulseek indexer
    // legitimately carries none; any it carries are codes like every kind's.
    let required = if matches!(kind, TrackerKind::Soulseek) {
        Ok(())
    } else {
        refuse_no_category(tokens)
    };
    required.and_then(|()| parse_categories(tokens))
}

fn refuse_no_category(tokens: &[String]) -> Result<(), CiderError> {
    if tokens.iter().all(|token| token.trim().is_empty()) {
        Err(CiderError::BadRequest(
            "categories must declare at least one Newznab category code; \
             an indexer with no categories matches no searches"
                .to_owned(),
        ))
    } else {
        Ok(())
    }
}

fn parse_categories(tokens: &[String]) -> Result<Vec<IndexerCategory>, CiderError> {
    let parsed: Vec<Option<IndexerCategory>> = tokens
        .iter()
        .map(|token| IndexerCategory::parse(token))
        .collect();
    let invalid: Vec<&str> = tokens
        .iter()
        .zip(&parsed)
        .filter(|(_, category)| category.is_none())
        .map(|(token, _)| token.as_str())
        .collect();
    if invalid.is_empty() {
        Ok(parsed.into_iter().flatten().collect())
    } else {
        Err(CiderError::BadRequest(format!(
            "categories must be Newznab numeric codes; invalid: {}",
            invalid.join(", ")
        )))
    }
}

// What a create stores: an indexer and, for an slskd that names its folder, the
// download client it is too.
struct Create {
    indexer: NewIndexer,
    client: Option<NewDownloadClient>,
}

fn load_for_create(
    mut request: CreateIndexerRequest,
    policy: &WebhookPolicy,
    created_at: i64,
) -> Result<Create, CiderError> {
    let downloads_dir = request.downloads_dir.take();
    let indexer = validate_create(request, policy, created_at)?;
    let client = match downloads_dir {
        None => None,
        Some(dir) if indexer.kind == TrackerKind::Soulseek => {
            Some(slskd::client_of(&indexer, dir, policy)?)
        }
        Some(_) => {
            return Err(CiderError::BadRequest(
                "downloads_dir is for a soulseek indexer alone".to_owned(),
            ));
        }
    };
    Ok(Create { indexer, client })
}

/// The indexer `request` creates, once every check of it passed.
///
/// # Errors
/// [`CiderError::BadRequest`] or [`CiderError::LocalNetworkRefused`] naming
/// what is refused.
pub(super) fn validate_create(
    request: CreateIndexerRequest,
    policy: &WebhookPolicy,
    created_at: i64,
) -> Result<NewIndexer, CiderError> {
    let kind = validate_kind(&request.kind)?;
    // Validate the stored URL host at the write boundary so a later `/test`
    // probe of `record.url` can never reach a private / metadata address.
    validate_egress_url(&request.url, policy.allow_private(), INDEXER_URL_LABEL)?;
    settings_validation::refuse_url_credentials(
        &request.url,
        INDEXER_URL_LABEL,
        INDEXER_URL_CREDENTIALS_FIX,
    )?;
    validate_soulseek_create_auth(kind, &request.auth)?;
    let categories = categories_for(kind, &request.categories)?;
    let timeout_secs = validate_timeout_secs(request.timeout_secs)?;
    Ok(NewIndexer {
        name: request.name,
        kind,
        url: request.url,
        auth: request.auth.into_domain(),
        categories,
        enabled: request.enabled,
        priority: request.priority,
        timeout_secs,
        created_at,
    })
}

/// `new` as a probe reads it before it is stored.
pub(super) fn unsaved_record(new: NewIndexer) -> IndexerRecord {
    IndexerRecord {
        // Never stored, so no id and no health.
        id: 0,
        name: new.name,
        kind: new.kind,
        url: new.url,
        auth: new.auth,
        categories: new.categories,
        enabled: new.enabled,
        priority: new.priority,
        timeout_secs: new.timeout_secs,
        created_at: new.created_at,
        last_health_check_at: None,
        sit_out: None,
    }
}

struct Edit {
    stored: IndexerRecord,
    update: IndexerUpdate,
}

async fn load_for_update(
    storage: &Storage,
    policy: &WebhookPolicy,
    id: i64,
    request: UpdateIndexerRequest,
) -> Result<Edit, CiderError> {
    // Validate a changed URL host at the write boundary so a later `/test`
    // probe of the stored `record.url` can never reach a private / metadata
    // address.
    if let Some(url) = request.url.as_deref() {
        validate_egress_url(url, policy.allow_private(), INDEXER_URL_LABEL)?;
        settings_validation::refuse_url_credentials(
            url,
            INDEXER_URL_LABEL,
            INDEXER_URL_CREDENTIALS_FIX,
        )?;
    }
    // kind is immutable after create, so the stored row decides whether the
    // row must carry a category (a Soulseek row need not) and which auth it
    // may carry.
    let stored = storage
        .indexers()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let categories = request
        .categories
        .as_deref()
        .map(|tokens| categories_for(stored.kind, tokens))
        .transpose()?;
    if let Some(auth) = request.auth.as_ref() {
        validate_soulseek_update_auth(stored.kind, auth)?;
        validate_form_login_switch(&stored.auth, auth)?;
    }
    let timeout_secs = validate_timeout_secs(request.timeout_secs)?;
    if let (TrackerKind::Soulseek, Some(url)) = (stored.kind, request.url.as_deref()) {
        storage
            .slskd()
            .addresses()
            .await?
            .check_move(&stored.url, url)?;
    }
    settings::guard_stored_secret_against_url_change(
        CredentialRequest {
            url: request.url.as_deref(),
            rides_stored: secret_rides_stored(request.auth.as_ref()),
        },
        StoredCredential {
            url: Some(&stored.url),
            present: stored.auth.has_secret(),
        },
        INDEXER_CREDENTIAL,
    )?;
    Ok(Edit {
        update: request.into_update(categories, timeout_secs),
        stored,
    })
}

/// `GET /api/indexers` — list every configured indexer.
#[utoipa::path(
    get,
    path = "/api/indexers",
    tag = "indexers",
    responses((status = 200, description = "Configured indexers", body = [IndexerView])),
    security(("api_key" = []))
)]
pub async fn list_indexers(
    State(storage): State<Storage>,
) -> Result<Json<Vec<IndexerView>>, CiderError> {
    let records = storage.indexers().list().await?;
    let usage = Usage::read(&storage).await?;
    let mut views = Vec::with_capacity(records.len());
    for record in records {
        views.push(usage.view(&storage, record).await?);
    }
    Ok(Json(views))
}

/// `POST /api/indexers` — create an indexer; returns the stored view.
///
/// A `soulseek` one is created with the download client of the same slskd,
/// unless one has its address already.
#[utoipa::path(
    post,
    path = "/api/indexers",
    tag = "indexers",
    request_body = CreateIndexerRequest,
    responses(
        (status = 201, description = "Created indexer", body = IndexerView),
        (status = 409, description = "A soulseek indexer has that address already; nothing was created")
    ),
    security(("api_key" = []))
)]
pub async fn create_indexer(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(hub): State<EventHub>,
    body: AppJson<CreateIndexerRequest>,
) -> Result<(StatusCode, Json<IndexerView>), CiderError> {
    let Create { indexer, client } =
        load_for_create(body.into_inner(), &policy, Timestamp::now().as_second())?;
    let record = if indexer.kind == TrackerKind::Soulseek {
        storage
            .slskd()
            .add_source(&indexer, client.as_ref())
            .await?
    } else {
        storage.indexers().create(&indexer).await?
    };
    let view = Usage::read(&storage).await?.view(&storage, record).await?;
    check_hardlinks_of(&view, &hub);
    Ok((StatusCode::CREATED, Json(view)))
}

// A write that reached a download client asks for the hard-link check, as a
// write of the client itself does.
fn check_hardlinks_of(view: &IndexerView, hub: &EventHub) {
    if view.download_client_id.is_some() {
        hub.request_hardlink_probe();
    }
}

/// `PATCH /api/indexers/{id}` — partial update; returns the stored view.
///
/// A `soulseek` one's new address and key reach the download client of the
/// same slskd too.
#[utoipa::path(
    patch,
    path = "/api/indexers/{id}",
    tag = "indexers",
    params(("id" = i64, Path, description = "Indexer id")),
    request_body = UpdateIndexerRequest,
    responses(
        (status = 200, description = "Updated indexer", body = IndexerView),
        (status = 404, description = "No such indexer"),
        (status = 409, description = "Another slskd has that address already; nothing was changed")
    ),
    security(("api_key" = []))
)]
pub async fn update_indexer(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    body: AppJson<UpdateIndexerRequest>,
) -> Result<Json<IndexerView>, CiderError> {
    let Edit { update, .. } = load_for_update(&storage, &policy, id, body.into_inner()).await?;
    let record = storage
        .indexers()
        .update(id, &update, Timestamp::now().as_second())
        .await?
        .ok_or(CiderError::NotFound)?;
    let view = Usage::read(&storage).await?.view(&storage, record).await?;
    check_hardlinks_of(&view, &hub);
    Ok(Json(view))
}

/// `DELETE /api/indexers/{id}` — remove an indexer.
#[utoipa::path(
    delete,
    path = "/api/indexers/{id}",
    tag = "indexers",
    params(("id" = i64, Path, description = "Indexer id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such indexer")
    ),
    security(("api_key" = []))
)]
pub async fn delete_indexer(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    // 404 when absent so the caller can distinguish "deleted" from "was
    // never there"; the bare DELETE is idempotent at the SQL level.
    storage
        .indexers()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    storage.indexers().delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/indexers/{id}/test` — build a live indexer, probe it, and
/// record the probe on the indexer's run, so the list view reflects it; a
/// pass readmits the indexer.
#[utoipa::path(
    post,
    path = "/api/indexers/{id}/test",
    tag = "indexers",
    params(("id" = i64, Path, description = "Indexer id")),
    responses(
        (status = 200, description = "Probe ran (see status field); a stored URL that is not a permitted egress target reports its refusal without being dialled", body = ProbeResult),
        (status = 404, description = "No such indexer")
    ),
    security(("api_key" = []))
)]
pub async fn test_indexer(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(cache): State<AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<ProbeResult>, CiderError> {
    let record = storage
        .indexers()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let stored = cider_search::probe_stored_indexer(
        &storage,
        &cache,
        &record,
        &policy.egress(),
        Prober::Operator,
    )
    .await?;
    Ok(render_indexer_probe(&stored.probe))
}

/// `POST /api/indexers/test` — probe indexer settings before they are saved.
///
/// Probes a whole new indexer, or unsaved changes applied over a stored one; a
/// new slskd as the download client it is added as too. The settings pass the
/// same checks a save runs, and nothing is persisted: not the settings, and not
/// the probe's health.
#[utoipa::path(
    post,
    path = "/api/indexers/test",
    tag = "indexers",
    request_body = ProbeIndexerRequest,
    responses(
        (status = 200, description = "Probe ran (see status field); nothing was stored", body = ProbeResult),
        (status = 400, description = "The settings fail a check a save would run; nothing was dialled"),
        (status = 404, description = "No such indexer (`existing` mode)"),
        (status = 409, description = "Another slskd has that address already; nothing was dialled")
    ),
    security(("api_key" = []))
)]
pub async fn test_unsaved_indexer(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<ProbeIndexerRequest>,
) -> Result<Json<ProbeResult>, CiderError> {
    match body.into_inner() {
        ProbeIndexerRequest::New { indexer } => {
            probe_new(&storage, &policy, load_for_create(indexer, &policy, 0)?).await
        }
        ProbeIndexerRequest::Existing { id, changes } => {
            let Edit { stored, update } = load_for_update(&storage, &policy, id, changes).await?;
            let candidate = stored.with_update(&update)?;
            Ok(render_indexer_probe(
                &probe_indexer(&candidate, policy.egress()).await,
            ))
        }
    }
}

async fn probe_new(
    storage: &Storage,
    policy: &WebhookPolicy,
    Create { indexer, client }: Create,
) -> Result<Json<ProbeResult>, CiderError> {
    let client_too = if indexer.kind == TrackerKind::Soulseek {
        let addresses = storage.slskd().addresses().await?;
        addresses.check_new_source(&indexer.url, client.is_some())?;
        client.filter(|client| addresses.client_at(&client.url).is_none())
    } else {
        None
    };
    let source = unsaved_record(indexer);
    Ok(match client_too {
        Some(client) => render_client_probe(
            &probe_slskd(
                &source,
                &download_clients::unsaved_record(client),
                policy.egress(),
            )
            .await,
        ),
        None => render_indexer_probe(&probe_indexer(&source, policy.egress()).await),
    })
}

#[cfg(test)]
mod test {
    #![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]
    use std::num::NonZeroU32;
    use std::sync::Arc;
    use std::time::Duration;

    use axum::Json;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use cider_common::api::AppJson;
    use cider_common::error::CiderError;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        ApiKeyCredential, FormLoginCredential, IndexerAuth, IndexerTimeout, TrackerKind,
    };
    use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
    use cider_search::{AdapterCache, SourceCauseView};
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_storage::{
        IndexerRecord, IndexerSearchOutcome, IndexerUpdate, Judge, NewIndexer, ProbeReport,
        ProbeVerdict, Prober, SearchDial, SearchOutcomeKind, SourceCause, Storage,
    };
    use jiff::Timestamp;
    use serde_json::Value;
    use url::Url;
    use wiremock::matchers::{method, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::config_routes::hardlink_check_requested;
    use crate::config_routes::view::{
        AuthInput, AuthUpdate, CreateIndexerRequest, HealthView, IndexerSitOutView,
        ProbeIndexerRequest, ProbeResult, ProbeStatusView, UpdateIndexerRequest,
    };
    use crate::home_routes::{self, SittingOutSourceView};
    use crate::router::test_harness::{authed_router, json, settings_req};
    use crate::state::WebhookPolicy;
    use crate::ws::EventHub;

    use super::{
        create_indexer, test_indexer, test_unsaved_indexer, update_indexer, validate_timeout_secs,
    };

    const STORED_KEY: &str = "stored-secret-key";
    const TYPED_KEY: &str = "typed-secret-key";
    // A loopback port nothing listens on, so a dial is refused at once.
    const REFUSED_URL: &str = "http://127.0.0.1:1";

    #[tokio::test]
    async fn a_new_indexer_that_answers_probes_healthy_and_is_not_stored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = newznab_answering(TYPED_KEY).await;

        let probed = probe(&storage, allow_private(), new_indexer(&indexer.uri()))
            .await
            .expect("the probe runs");

        assert_eq!(healthy(), probed);
        assert_eq!(
            Vec::<IndexerRecord>::new(),
            storage.indexers().list().await.expect("list"),
            "a probe of new settings creates nothing"
        );
    }

    #[tokio::test]
    async fn a_new_indexer_that_cannot_be_reached_probes_unhealthy_without_its_key() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let result = probe(&storage, allow_private(), new_indexer(REFUSED_URL))
            .await
            .expect("the probe runs");

        assert_eq!(ProbeStatusView::Unhealthy, result.status);
        let detail = result.detail.expect("an unhealthy probe says why");
        assert!(
            !detail.contains(TYPED_KEY),
            "the detail never carries the key: {detail}"
        );
    }

    #[tokio::test]
    async fn unsaved_changes_to_a_stored_indexer_are_probed_and_nothing_is_written() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, REFUSED_URL).await;
        let before = stored(&storage, id).await;
        let indexer = newznab_answering(TYPED_KEY).await;
        let changes = UpdateIndexerRequest {
            url: Some(indexer.uri()),
            auth: Some(AuthUpdate::ApiKey {
                key: TYPED_KEY.to_owned(),
            }),
            ..UpdateIndexerRequest::default()
        };

        let probed = probe(&storage, allow_private(), existing(id, changes))
            .await
            .expect("the probe runs");

        assert_eq!(healthy(), probed);
        assert_eq!(
            before,
            stored(&storage, id).await,
            "neither the changes nor the probe's health are stored"
        );
    }

    #[tokio::test]
    async fn unsaved_changes_that_keep_the_url_probe_with_the_stored_key() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = newznab_answering(STORED_KEY).await;
        let id = seed(&storage, &indexer.uri()).await;
        let changes = UpdateIndexerRequest {
            name: Some("renamed".to_owned()),
            ..UpdateIndexerRequest::default()
        };

        let probed = probe(&storage, allow_private(), existing(id, changes))
            .await
            .expect("the probe runs");

        assert_eq!(healthy(), probed);
    }

    #[tokio::test]
    async fn a_stored_indexer_that_probes_unhealthy_keeps_its_health_unrecorded() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let failing = MockServer::start().await;
        let id = seed(&storage, &failing.uri()).await;
        let changes = UpdateIndexerRequest {
            name: Some("renamed".to_owned()),
            ..UpdateIndexerRequest::default()
        };

        let result = probe(&storage, allow_private(), existing(id, changes))
            .await
            .expect("the probe runs");

        assert_eq!(ProbeStatusView::Unhealthy, result.status);
        let detail = result.detail.expect("an unhealthy probe says why");
        assert!(
            !detail.contains(STORED_KEY),
            "the detail never carries the stored key: {detail}"
        );
        let after = stored(&storage, id).await;
        assert_eq!(
            (None, None, "primary"),
            (
                after.sit_out,
                after.last_health_check_at,
                after.name.as_str()
            ),
            "the probe writes neither its health nor the changes"
        );
    }

    #[tokio::test]
    async fn changing_the_url_without_the_credential_is_refused_before_dialling() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, REFUSED_URL).await;
        let elsewhere = MockServer::start().await;
        let changes = UpdateIndexerRequest {
            url: Some(elsewhere.uri()),
            ..UpdateIndexerRequest::default()
        };

        let probed = probe(&storage, allow_private(), existing(id, changes)).await;

        assert!(
            matches!(probed, Err(CiderError::BadRequest(_))),
            "the stored key must not ride to a new host: {probed:?}"
        );
        assert_eq!(0, received(&elsewhere).await, "nothing was dialled");
    }

    #[tokio::test]
    async fn a_passing_test_takes_the_indexer_off_home_s_failing_sources() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = newznab_answering(STORED_KEY).await;
        // Searches started the run, so the Test judges it by a test search.
        Mock::given(method("GET"))
            .and(query_param("t", "search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<?xml version=\"1.0\"?><rss><channel></channel></rss>"),
            )
            .expect(1)
            .mount(&indexer)
            .await;
        let id = seed(&storage, &format!("{}/api", indexer.uri())).await;
        for searched_at in [100, 200, 300] {
            storage
                .sit_outs()
                .note_search(
                    searched_at,
                    &[SearchDial {
                        outcome: IndexerSearchOutcome {
                            indexer_id: id,
                            kind: SearchOutcomeKind::Failed,
                            cache: None,
                            duration: Duration::from_secs(1),
                        },
                        reason: "the indexer failed".to_owned(),
                        retry_after: None,
                    }],
                )
                .await
                .expect("a failed search");
        }
        let failing = || async {
            home_routes::home(State(storage.clone()), State(EventHub::new()))
                .await
                .expect("home")
                .0
                .attention
                .source_sitting_out
                .len()
        };
        let before = failing().await;

        let Json(result) = test_indexer(
            State(storage.clone()),
            State(allow_private()),
            State(AdapterCache::default()),
            Path(id),
        )
        .await
        .expect("the probe runs");

        assert_eq!(
            (1, healthy(), 0),
            (before, result, failing().await),
            "a passing Test ends the run of failed searches, so Home clears at once",
        );
    }

    #[tokio::test]
    async fn a_rate_limited_test_answers_rate_limited_and_stores_no_health() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&indexer)
            .await;
        let id = seed(&storage, &format!("{}/api", indexer.uri())).await;

        let Json(result) = test_indexer(
            State(storage.clone()),
            State(allow_private()),
            State(AdapterCache::default()),
            Path(id),
        )
        .await
        .expect("the probe runs");
        let record = stored(&storage, id).await;

        assert_eq!(
            (ProbeStatusView::RateLimited, Some(SourceCause::RateLimited)),
            (result.status, record.sit_out.map(|run| run.cause())),
            "the Test says the site slowed cider down, and the indexer sits it out",
        );
    }

    #[tokio::test]
    async fn a_test_that_flips_an_indexer_unhealthy_publishes_its_failure_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, REFUSED_URL).await;
        let hook = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&hook)
            .await;
        let subscriber = Subscriber::new(
            "ops",
            SafeWebhookUrl::from_url_trusted(
                Url::parse(&format!("{}/hook", hook.uri())).expect("the hook url parses"),
            ),
            None,
            vec!["cider.indexer.*".to_owned()],
        );
        let (bus, dispatcher) = EventBus::start(BusConfig::default(), vec![subscriber])
            .expect("the webhook bus starts");
        let cache = AdapterCache::new(EgressPolicy::new(true), Arc::new(bus));

        for _ in 0..2 {
            let Json(result) = test_indexer(
                State(storage.clone()),
                State(allow_private()),
                State(cache.clone()),
                Path(id),
            )
            .await
            .expect("the probe runs");
            assert_eq!(
                ProbeStatusView::Unhealthy,
                result.status,
                "each Test answers with an unhealthy probe",
            );
        }
        drop(cache);
        dispatcher.await.expect("the bus delivers its events");

        let published: Vec<(Value, Value)> = hook
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .map(|request| {
                let event: Value =
                    serde_json::from_slice(&request.body).expect("a CloudEvent body");
                (event["type"].clone(), event["subject"].clone())
            })
            .collect();
        assert_eq!(
            vec![(
                Value::from("cider.indexer.failed.v1"),
                Value::from("indexer/primary")
            )],
            published,
            "the Test that stores the indexer unhealthy publishes, the failing Test after it does not",
        );
    }

    #[tokio::test]
    async fn a_private_url_is_refused_without_dialling_while_private_egress_is_off() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, "https://indexer.example").await;
        let private = MockServer::start().await;
        let changes = UpdateIndexerRequest {
            url: Some(private.uri()),
            auth: Some(AuthUpdate::ApiKey {
                key: TYPED_KEY.to_owned(),
            }),
            ..UpdateIndexerRequest::default()
        };

        let from_new = probe(&storage, deny_private(), new_indexer(&private.uri())).await;
        let from_stored = probe(&storage, deny_private(), existing(id, changes)).await;

        assert!(
            matches!(from_new, Err(CiderError::LocalNetworkRefused(_))),
            "new: {from_new:?}"
        );
        assert!(
            matches!(from_stored, Err(CiderError::LocalNetworkRefused(_))),
            "existing: {from_stored:?}"
        );
        assert_eq!(0, received(&private).await, "nothing was dialled");
    }

    #[tokio::test]
    async fn switching_to_form_login_without_a_password_is_a_bad_request() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, REFUSED_URL).await;
        let before = stored(&storage, id).await;

        let updated = update_indexer(
            State(storage.clone()),
            State(allow_private()),
            State(EventHub::new()),
            Path(id),
            AppJson::new(form_login_username_only()),
        )
        .await;

        assert!(
            matches!(updated, Err(CiderError::BadRequest(_))),
            "a partial switch to form_login is a bad request: {updated:?}"
        );
        assert_eq!(before, stored(&storage, id).await, "nothing is stored");
    }

    #[tokio::test]
    async fn switching_to_form_login_without_a_username_is_a_bad_request() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, REFUSED_URL).await;
        let before = stored(&storage, id).await;

        let updated = update_indexer(
            State(storage.clone()),
            State(allow_private()),
            State(EventHub::new()),
            Path(id),
            AppJson::new(UpdateIndexerRequest {
                auth: Some(AuthUpdate::FormLogin {
                    username: None,
                    password: Some("secret".to_owned()),
                }),
                ..UpdateIndexerRequest::default()
            }),
        )
        .await;

        assert!(
            matches!(updated, Err(CiderError::BadRequest(_))),
            "a partial switch to form_login is a bad request: {updated:?}"
        );
        assert_eq!(before, stored(&storage, id).await, "nothing is stored");
    }

    #[tokio::test]
    async fn a_form_login_indexer_keeps_the_username_when_only_the_password_changes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, REFUSED_URL).await;
        let patch = |username: Option<&str>, password: &str| {
            update_indexer(
                State(storage.clone()),
                State(allow_private()),
                State(EventHub::new()),
                Path(id),
                AppJson::new(UpdateIndexerRequest {
                    auth: Some(AuthUpdate::FormLogin {
                        username: username.map(str::to_owned),
                        password: Some(password.to_owned()),
                    }),
                    ..UpdateIndexerRequest::default()
                }),
            )
        };

        let Json(switched) = patch(Some("operator"), "first")
            .await
            .expect("switch with both fields");
        let Json(rotated) = patch(None, "second")
            .await
            .expect("rotate the password alone");

        assert_eq!(
            ("form_login", "form_login"),
            (switched.auth_kind.as_str(), rotated.auth_kind.as_str())
        );
        assert_eq!(
            IndexerAuth::FormLogin(FormLoginCredential::new(
                "operator".to_owned(),
                "second".to_owned()
            )),
            stored(&storage, id).await.auth
        );
    }

    // The hard-link check reads each client's downloads folder and address.
    #[tokio::test]
    async fn a_source_write_that_reaches_a_client_asks_for_the_hardlink_check_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        let slskd = |url: &str| CreateIndexerRequest {
            name: "slskd".to_owned(),
            kind: "soulseek".to_owned(),
            url: url.to_owned(),
            auth: AuthInput::ApiKey {
                key: TYPED_KEY.to_owned(),
            },
            categories: Vec::new(),
            enabled: true,
            priority: 1,
            timeout_secs: None,
            downloads_dir: Some("/downloads".to_owned()),
        };
        let rename = || {
            AppJson::new(UpdateIndexerRequest {
                name: Some("renamed".to_owned()),
                ..UpdateIndexerRequest::default()
            })
        };

        let (_status, Json(added)) = create_indexer(
            State(storage.clone()),
            State(allow_private()),
            State(hub.clone()),
            AppJson::new(slskd("http://slskd.example:5030")),
        )
        .await
        .expect("an slskd is added");
        let after_add = hardlink_check_requested(&hub);
        let lone = seed(&storage, REFUSED_URL).await;
        let mut after_edits = Vec::new();
        for id in [added.id, lone] {
            let Json(_edited) = update_indexer(
                State(storage.clone()),
                State(allow_private()),
                State(hub.clone()),
                Path(id),
                rename(),
            )
            .await
            .expect("the edit is stored");
            after_edits.push(hardlink_check_requested(&hub));
        }

        assert_eq!((true, vec![true, false]), (after_add, after_edits));
    }

    #[tokio::test]
    async fn probing_a_switch_to_form_login_without_a_password_is_a_bad_request() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed(&storage, REFUSED_URL).await;

        let probed = probe(
            &storage,
            allow_private(),
            existing(id, form_login_username_only()),
        )
        .await;

        assert!(
            matches!(probed, Err(CiderError::BadRequest(_))),
            "probing a partial switch to form_login is a bad request: {probed:?}"
        );
    }

    #[tokio::test]
    async fn probing_changes_to_an_unknown_indexer_is_not_found() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let probed = probe(
            &storage,
            allow_private(),
            existing(9_999, UpdateIndexerRequest::default()),
        )
        .await;

        assert!(matches!(probed, Err(CiderError::NotFound)), "{probed:?}");
    }

    async fn probe(
        storage: &Storage,
        policy: WebhookPolicy,
        request: ProbeIndexerRequest,
    ) -> Result<ProbeResult, CiderError> {
        test_unsaved_indexer(State(storage.clone()), State(policy), AppJson::new(request))
            .await
            .map(|Json(result)| result)
    }

    async fn newznab_answering(key: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .and(query_param("apikey", key))
            .respond_with(ResponseTemplate::new(200).set_body_string("<caps></caps>"))
            .mount(&server)
            .await;
        server
    }

    fn new_indexer(url: &str) -> ProbeIndexerRequest {
        ProbeIndexerRequest::New {
            indexer: CreateIndexerRequest {
                name: "primary".to_owned(),
                kind: "newznab".to_owned(),
                url: url.to_owned(),
                auth: AuthInput::ApiKey {
                    key: TYPED_KEY.to_owned(),
                },
                categories: vec!["2040".to_owned()],
                enabled: true,
                priority: 1,
                timeout_secs: None,
                downloads_dir: None,
            },
        }
    }

    fn form_login_username_only() -> UpdateIndexerRequest {
        UpdateIndexerRequest {
            auth: Some(AuthUpdate::FormLogin {
                username: Some("operator".to_owned()),
                password: Some("  ".to_owned()),
            }),
            ..UpdateIndexerRequest::default()
        }
    }

    const fn existing(id: i64, changes: UpdateIndexerRequest) -> ProbeIndexerRequest {
        ProbeIndexerRequest::Existing { id, changes }
    }

    async fn seed(storage: &Storage, url: &str) -> i64 {
        storage
            .indexers()
            .create(&NewIndexer {
                name: "primary".to_owned(),
                kind: TrackerKind::Newznab,
                url: url.to_owned(),
                auth: IndexerAuth::ApiKey(ApiKeyCredential::new(STORED_KEY.to_owned())),
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 1,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("seed indexer")
            .id
    }

    async fn seed_stored_auth(storage: &Storage, auth: IndexerAuth) -> i64 {
        storage
            .indexers()
            .create(&NewIndexer {
                name: "primary".to_owned(),
                kind: TrackerKind::Newznab,
                url: "https://stored.example".to_owned(),
                auth,
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 1,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("seed indexer")
            .id
    }

    async fn stored(storage: &Storage, id: i64) -> IndexerRecord {
        storage
            .indexers()
            .by_id(id)
            .await
            .expect("by_id")
            .expect("the indexer row")
    }

    fn healthy() -> ProbeResult {
        ProbeResult {
            status: ProbeStatusView::Healthy,
            detail: None,
        }
    }

    fn allow_private() -> WebhookPolicy {
        WebhookPolicy::new(EgressPolicy::new(true))
    }

    fn deny_private() -> WebhookPolicy {
        WebhookPolicy::new(EgressPolicy::new(false))
    }

    async fn received(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("request recording is on")
            .len()
    }

    fn max_timeout() -> u32 {
        IndexerTimeout::MAX.secs()
    }

    #[test]
    fn timeout_none_is_valid() {
        assert!(validate_timeout_secs(None).is_ok());
    }

    #[test]
    fn timeout_in_range_is_valid() {
        assert!(validate_timeout_secs(Some(1)).is_ok());
        assert!(validate_timeout_secs(Some(max_timeout())).is_ok());
    }

    #[test]
    fn timeout_zero_is_rejected() {
        assert!(matches!(
            validate_timeout_secs(Some(0)),
            Err(CiderError::BadRequest(_))
        ));
    }

    #[test]
    fn timeout_over_cap_is_rejected() {
        assert!(matches!(
            validate_timeout_secs(Some(max_timeout() + 1)),
            Err(CiderError::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn create_then_list_indexer_and_response_omits_secret() {
        let (app, key, storage, _dir) = authed_router().await;
        let body = r#"{
            "name":"primary","kind":"newznab","url":"https://idx.example",
            "auth":{"kind":"api_key","key":"super-secret-key"},
            "categories":["2040"],"enabled":true,"priority":10
        }"#;
        let (status, text) =
            settings_req(app.clone(), "POST", "/api/indexers", &key, Some(body)).await;
        assert_eq!(StatusCode::CREATED, status);
        assert!(
            !text.contains("super-secret-key"),
            "create response leaked a secret: {text}"
        );
        assert!(text.contains("\"auth_kind\":\"api_key\""));
        assert!(text.contains("\"has_secret\":true"));

        // List must also omit the secret values.
        let (status, text) = settings_req(app, "GET", "/api/indexers", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        assert!(
            !text.contains("super-secret-key"),
            "list response leaked a secret: {text}"
        );
        assert!(text.contains("\"name\":\"primary\""));
        storage.close().await;
    }

    // `POST /api/{indexers,download-clients}/test` reach the unsaved-settings
    // probe rather than reading `test` as an id: the probe's own validation
    // answers (a 400 naming the bad `kind`), where the `{id}` routes, which
    // take no POST, would answer 405.
    #[tokio::test]
    async fn the_literal_test_segment_routes_to_the_unsaved_probe() {
        let (app, key, storage, _dir) = authed_router().await;
        let cases = [
            (
                "/api/indexers/test",
                r#"{"mode":"new","indexer":{"name":"x","kind":"rarbg","url":"https://idx.example","auth":{"kind":"none"},"categories":["2040"],"enabled":true,"priority":1}}"#,
            ),
            (
                "/api/download-clients/test",
                r#"{"mode":"new","download_client":{"name":"x","kind":"rtorrent","url":"https://dl.example","auth_kind":"subnet","enabled":true}}"#,
            ),
        ];
        for (uri, body) in cases {
            let (status, text) = settings_req(app.clone(), "POST", uri, &key, Some(body)).await;
            assert_eq!(StatusCode::BAD_REQUEST, status, "{uri}");
            assert!(
                text.contains("kind must be one of"),
                "{uri} answered from the probe's validation: {text}"
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn patch_missing_indexer_is_404() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, _text) = settings_req(
            app,
            "PATCH",
            "/api/indexers/9999",
            &key,
            Some(r#"{"name":"x"}"#),
        )
        .await;
        assert_eq!(StatusCode::NOT_FOUND, status);
        storage.close().await;
    }

    // A PATCH that changes the url while omitting the
    // credential would ride the STORED secret to a caller-chosen host — the
    // /test probe (or a search) then presents the stored credential to that
    // host, exfiltrating it. Changing the url with the credential omitted is a
    // 400; supplying a fresh credential, or leaving the url unchanged, stays
    // allowed.
    #[tokio::test]
    async fn patch_indexer_changed_url_riding_stored_secret_is_rejected() {
        let (app, key, storage, _dir) = authed_router().await;
        let id = storage
            .indexers()
            .create(&cider_storage::NewIndexer {
                name: "primary".to_owned(),
                kind: TrackerKind::Newznab,
                url: "https://stored.example".to_owned(),
                auth: cider_core::IndexerAuth::ApiKey(cider_core::ApiKeyCredential::new(
                    "stored-secret-key".to_owned(),
                )),
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 1,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("seed indexer")
            .id;

        let uri = format!("/api/indexers/{id}");
        let (changed, _text) = settings_req(
            app.clone(),
            "PATCH",
            &uri,
            &key,
            Some(r#"{"url":"https://attacker.example"}"#),
        )
        .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            changed,
            "changed url + omitted auth must 400, never ride the stored secret to the new host",
        );

        let (resupplied, _text) = settings_req(
            app.clone(),
            "PATCH",
            &uri,
            &key,
            Some(
                r#"{"url":"https://attacker.example","auth":{"kind":"api_key","key":"fresh-key"}}"#,
            ),
        )
        .await;
        assert_eq!(
            StatusCode::OK,
            resupplied,
            "changing the url while supplying a fresh credential is allowed",
        );

        let (unchanged, _text) =
            settings_req(app, "PATCH", &uri, &key, Some(r#"{"enabled":false}"#)).await;
        assert_eq!(
            StatusCode::OK,
            unchanged,
            "a PATCH that does not change the url keeps riding the stored secret legitimately",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_url_change_answers_each_credential_case() {
        let refused = || {
            (
                StatusCode::BAD_REQUEST,
                Some(serde_json::json!({
                    "code": "bad_request",
                    "message": "supply the indexer credential when changing the URL",
                })),
            )
        };
        let accepted = || (StatusCode::OK, None);
        let api_key = || IndexerAuth::ApiKey(ApiKeyCredential::new(STORED_KEY.to_owned()));
        let form_login =
            || IndexerAuth::FormLogin(FormLoginCredential::new("u".to_owned(), "p".to_owned()));
        let cases = [
            (
                "the stored url",
                api_key(),
                r#"{"url":"https://stored.example"}"#,
                accepted(),
            ),
            (
                "a new url over no stored secret",
                IndexerAuth::None,
                r#"{"url":"https://elsewhere.example"}"#,
                accepted(),
            ),
            (
                "a new url, auth omitted",
                api_key(),
                r#"{"url":"https://elsewhere.example"}"#,
                refused(),
            ),
            (
                "a new url, form login with the username only",
                form_login(),
                r#"{"url":"https://elsewhere.example","auth":{"kind":"form_login","username":"u2"}}"#,
                refused(),
            ),
            (
                "a new url, form login with a blank password",
                form_login(),
                r#"{"url":"https://elsewhere.example","auth":{"kind":"form_login","password":"  "}}"#,
                refused(),
            ),
            (
                "a new url, form login with a new password",
                form_login(),
                r#"{"url":"https://elsewhere.example","auth":{"kind":"form_login","password":"new"}}"#,
                accepted(),
            ),
            (
                "a new url, auth none",
                api_key(),
                r#"{"url":"https://elsewhere.example","auth":{"kind":"none"}}"#,
                accepted(),
            ),
            (
                "a new url, a session cookie",
                api_key(),
                r#"{"url":"https://elsewhere.example","auth":{"kind":"session_cookie","cookie":"c"}}"#,
                accepted(),
            ),
        ];
        for (case, auth, body, expected) in cases {
            let (app, key, storage, _dir) = authed_router().await;
            let id = seed_stored_auth(&storage, auth).await;
            let (status, text) = settings_req(
                app,
                "PATCH",
                &format!("/api/indexers/{id}"),
                &key,
                Some(body),
            )
            .await;
            let answer = (
                status,
                (status == StatusCode::BAD_REQUEST).then(|| json(&text)),
            );
            assert_eq!(expected, answer, "{case}: {text}");
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn create_indexer_with_non_numeric_category_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let body = r#"{
            "name":"primary","kind":"newznab","url":"https://idx.example",
            "auth":{"kind":"none"},
            "categories":["movies","tv"],"enabled":true,"priority":1
        }"#;
        let (status, text) = settings_req(app, "POST", "/api/indexers", &key, Some(body)).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert!(
            text.contains("movies"),
            "400 message should name the offending value: {text}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn create_indexer_soulseek_api_key_is_201() {
        let (app, key, storage, _dir) = authed_router().await;
        // A slskd indexer: api_key auth and NO categories (slskd searches by
        // query, so the kind need not carry one).
        let body = r#"{
            "name":"slskd","kind":"soulseek","url":"http://slskd.example:5030",
            "downloads_dir":"/downloads",
            "auth":{"kind":"api_key","key":"slskd-key"},
            "categories":[],"enabled":true,"priority":1
        }"#;
        let (status, _text) = settings_req(app, "POST", "/api/indexers", &key, Some(body)).await;
        assert_eq!(StatusCode::CREATED, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_soulseek_indexer_with_a_non_numeric_category_is_400() {
        let (app, key, storage, _dir) = authed_router().await;

        let (status, body) = create_indexer_serving(app, &key, "soulseek", r#"["music"]"#).await;

        assert_eq!(
            (
                StatusCode::BAD_REQUEST,
                "categories must be Newznab numeric codes; invalid: music"
            ),
            (status, json(&body)["message"].as_str().unwrap_or_default()),
            "{body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn create_indexer_soulseek_without_api_key_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        // slskd authenticates only by api_key; a non-api_key soulseek row is
        // rejected up front, not left to fail at /test.
        let body = r#"{
            "name":"slskd","kind":"soulseek","url":"http://slskd.example:5030",
            "downloads_dir":"/downloads",
            "auth":{"kind":"none"},
            "categories":[],"enabled":true,"priority":1
        }"#;
        let (status, _text) = settings_req(app, "POST", "/api/indexers", &key, Some(body)).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn patch_indexer_soulseek_auth_to_non_api_key_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let create_body = r#"{
            "name":"slskd","kind":"soulseek","url":"http://slskd.example:5030",
            "downloads_dir":"/downloads",
            "auth":{"kind":"api_key","key":"slskd-key"},
            "categories":[],"enabled":true,"priority":1
        }"#;
        let (status, created) = settings_req(
            app.clone(),
            "POST",
            "/api/indexers",
            &key,
            Some(create_body),
        )
        .await;
        assert_eq!(StatusCode::CREATED, status);
        let id = json(&created)
            .get("id")
            .and_then(serde_json::Value::as_i64)
            .expect("id");

        // A soulseek row may only ever be re-authed with another API key;
        // switching it to `none` is rejected at the write boundary.
        let patch_body = r#"{"auth":{"kind":"none"}}"#;
        let (status, _text) = settings_req(
            app,
            "PATCH",
            &format!("/api/indexers/{id}"),
            &key,
            Some(patch_body),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn create_indexer_with_empty_categories_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let body = r#"{
            "name":"primary","kind":"newznab","url":"https://idx.example",
            "auth":{"kind":"none"},
            "categories":[],"enabled":true,"priority":1
        }"#;
        let (status, text) = settings_req(app, "POST", "/api/indexers", &key, Some(body)).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert!(
            text.contains("at least one"),
            "400 message should explain an indexer needs a category: {text}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn patch_indexer_with_empty_categories_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let create_body = r#"{
            "name":"primary","kind":"newznab","url":"https://idx.example",
            "auth":{"kind":"none"},
            "categories":["2040"],"enabled":true,"priority":1
        }"#;
        let (status, created) = settings_req(
            app.clone(),
            "POST",
            "/api/indexers",
            &key,
            Some(create_body),
        )
        .await;
        assert_eq!(StatusCode::CREATED, status);
        let id = json(&created)
            .get("id")
            .and_then(serde_json::Value::as_i64)
            .expect("id");

        let (status, text) = settings_req(
            app,
            "PATCH",
            &format!("/api/indexers/{id}"),
            &key,
            Some(r#"{"categories":[]}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert!(
            text.contains("at least one"),
            "400 message should explain an indexer needs a category: {text}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn create_indexer_with_numeric_category_is_201() {
        let (app, key, storage, _dir) = authed_router().await;
        let body = r#"{
            "name":"primary","kind":"newznab","url":"https://idx.example",
            "auth":{"kind":"none"},
            "categories":["2040"],"enabled":true,"priority":1
        }"#;
        let (status, _text) = settings_req(app, "POST", "/api/indexers", &key, Some(body)).await;
        assert_eq!(StatusCode::CREATED, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn patch_indexer_with_non_numeric_category_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let create_body = r#"{
            "name":"primary","kind":"newznab","url":"https://idx.example",
            "auth":{"kind":"none"},
            "categories":["2040"],"enabled":true,"priority":1
        }"#;
        let (status, created) = settings_req(
            app.clone(),
            "POST",
            "/api/indexers",
            &key,
            Some(create_body),
        )
        .await;
        assert_eq!(StatusCode::CREATED, status);
        let id = json(&created)
            .get("id")
            .and_then(serde_json::Value::as_i64)
            .expect("id");

        let (status, text) = settings_req(
            app,
            "PATCH",
            &format!("/api/indexers/{id}"),
            &key,
            Some(r#"{"categories":["tv"]}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert!(
            text.contains("tv"),
            "400 message should name the offending value: {text}"
        );
        storage.close().await;
    }

    async fn create_indexer_serving(
        app: axum::Router,
        key: &str,
        kind: &str,
        categories: &str,
    ) -> (StatusCode, String) {
        settings_req(
            app,
            "POST",
            "/api/indexers",
            key,
            Some(&format!(
                r#"{{"name":"primary","kind":"{kind}","url":"https://idx.example",
                    "auth":{{"kind":"api_key","key":"k"}},
                    "categories":{categories},"enabled":true,"priority":1}}"#
            )),
        )
        .await
    }

    #[tokio::test]
    async fn a_usenet_indexer_with_a_music_category_is_stored() {
        let (app, key, storage, _dir) = authed_router().await;

        let (status, body) =
            create_indexer_serving(app, &key, "newznab", r#"["2040","3010","3040"]"#).await;

        assert_eq!(
            (
                StatusCode::CREATED,
                test_util::categories(&[2040, 3010, 3040])
            ),
            (
                status,
                storage
                    .indexers()
                    .list()
                    .await
                    .expect("list")
                    .into_iter()
                    .flat_map(|indexer| indexer.categories)
                    .collect::<Vec<_>>(),
            ),
            "{body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn patching_music_categories_onto_a_usenet_indexer_is_stored() {
        let (app, key, storage, _dir) = authed_router().await;
        let (created, body) =
            create_indexer_serving(app.clone(), &key, "newznab", r#"["2040"]"#).await;
        assert_eq!(StatusCode::CREATED, created, "{body}");
        let id = json(&body)["id"].as_i64().expect("id");

        let (status, body) = settings_req(
            app,
            "PATCH",
            &format!("/api/indexers/{id}"),
            &key,
            Some(r#"{"categories":["2040","3010"]}"#),
        )
        .await;

        assert_eq!(
            (StatusCode::OK, test_util::categories(&[2040, 3010])),
            (
                status,
                storage.indexers().list().await.expect("list")[0]
                    .categories
                    .clone(),
            ),
            "{body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_padded_category_is_stored_as_its_code() {
        let (app, key, storage, _dir) = authed_router().await;

        let (status, body) = create_indexer_serving(app, &key, "newznab", r#"[" 2040"]"#).await;

        assert_eq!(
            (
                StatusCode::CREATED,
                serde_json::json!(["2040"]),
                test_util::categories(&[2040]),
            ),
            (
                status,
                json(&body)["categories"].clone(),
                storage.indexers().list().await.expect("list")[0]
                    .categories
                    .clone(),
            ),
            "{body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_indexer_storing_a_category_that_is_no_code_answers_500_to_patch_and_delete() {
        let (app, key, storage, _dir) = authed_router().await;
        let (created, body) =
            create_indexer_serving(app.clone(), &key, "newznab", r#"["2040"]"#).await;
        assert_eq!(StatusCode::CREATED, created, "{body}");
        let id = json(&body)["id"].as_i64().expect("id");
        test_util::store_raw_indexer_categories(&storage, id, r#"["2040","x"]"#).await;
        let uri = format!("/api/indexers/{id}");

        let (patched, _) = settings_req(
            app.clone(),
            "PATCH",
            &uri,
            &key,
            Some(r#"{"categories":["2040"]}"#),
        )
        .await;
        let (deleted, _) = settings_req(app, "DELETE", &uri, &key, None).await;

        assert_eq!(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                StatusCode::INTERNAL_SERVER_ERROR
            ),
            (patched, deleted),
            "both read the stored row first, and that read fails",
        );
        storage.close().await;
    }

    // Home never decodes an indexer's categories: it reads only the indexers'
    // names and sit-out columns.
    #[tokio::test]
    async fn a_category_that_is_no_code_fails_the_indexer_list_but_not_home() {
        let (app, key, storage, _dir) = authed_router().await;
        let (created, body) =
            create_indexer_serving(app.clone(), &key, "torznab", r#"["2040"]"#).await;
        assert_eq!(StatusCode::CREATED, created, "{body}");
        let id = json(&body)["id"].as_i64().expect("id");
        test_util::store_raw_indexer_categories(&storage, id, r#"["2040","movies"]"#).await;

        let (listed, _) = settings_req(app.clone(), "GET", "/api/indexers", &key, None).await;
        let (home, home_body) = settings_req(app, "GET", "/api/home", &key, None).await;

        assert_eq!(
            (StatusCode::INTERNAL_SERVER_ERROR, StatusCode::OK),
            (listed, home),
            "{home_body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_usenet_indexer_with_movie_and_tv_categories_is_accepted() {
        let (app, key, storage, _dir) = authed_router().await;

        let (status, body) =
            create_indexer_serving(app, &key, "newznab", r#"["2040","5040"]"#).await;

        assert_eq!(StatusCode::CREATED, status, "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_torrent_indexer_keeps_its_music_categories() {
        let (app, key, storage, _dir) = authed_router().await;

        let (status, body) =
            create_indexer_serving(app, &key, "torznab", r#"["2040","3010"]"#).await;

        assert_eq!(StatusCode::CREATED, status, "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn create_indexer_with_unsupported_kind_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let body = r#"{
            "name":"bogus","kind":"rarbg","url":"https://idx.example",
            "auth":{"kind":"none"},"categories":["2040"],"enabled":true,"priority":1
        }"#;
        let (status, text) = settings_req(app, "POST", "/api/indexers", &key, Some(body)).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        assert!(
            text.contains("rarbg"),
            "400 message should name the offending kind: {text}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_removed_mixtape_torrent_kind_is_refused_on_create_and_on_the_unsaved_probe() {
        let (app, key, storage, _dir) = authed_router().await;
        let new_body = r#"{"name":"mt","kind":"mixtape_torrent","url":"http://www.mixtapetorrent.com/","auth":{"kind":"none"},"categories":["3010"],"enabled":true,"priority":1}"#;
        let cases = [
            (
                "/api/indexers".to_owned(),
                new_body.to_owned(),
                StatusCode::BAD_REQUEST,
                "`mixtape_torrent`",
            ),
            (
                "/api/indexers/test".to_owned(),
                format!(r#"{{"mode":"new","indexer":{new_body}}}"#),
                StatusCode::BAD_REQUEST,
                "`mixtape_torrent`",
            ),
        ];
        for (uri, body, expected, names) in cases {
            let (status, text) = settings_req(app.clone(), "POST", &uri, &key, Some(&body)).await;
            assert_eq!(expected, status, "{uri}");
            assert!(text.contains(names), "{uri} answers with {names}: {text}");
        }
        assert_eq!(
            Vec::<IndexerRecord>::new(),
            storage.indexers().list().await.expect("list indexers"),
            "no request stored the removed kind"
        );
        storage.close().await;
    }

    async fn named(storage: &Storage, name: &str) -> i64 {
        storage
            .indexers()
            .create(&NewIndexer {
                name: name.to_owned(),
                kind: TrackerKind::Newznab,
                url: "https://indexer.example/api".to_owned(),
                auth: IndexerAuth::None,
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 1,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("an indexer")
            .id
    }

    async fn searched(
        storage: &Storage,
        id: i64,
        at: i64,
        kind: SearchOutcomeKind,
        wait: Option<Duration>,
    ) {
        storage
            .sit_outs()
            .note_search(
                at,
                &[SearchDial {
                    outcome: IndexerSearchOutcome {
                        indexer_id: id,
                        kind,
                        cache: None,
                        duration: Duration::from_secs(1),
                    },
                    reason: format!("indexer said {}", kind.as_str()),
                    retry_after: wait,
                }],
            )
            .await
            .expect("a search is noted");
    }

    async fn probed(storage: &Storage, id: i64, at: i64, verdict: ProbeVerdict) {
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: id,
                probed_at: at,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_secs(1),
                verdict,
            })
            .await
            .expect("a probe is noted");
    }

    const HOUR: i64 = 3_600;

    const SIX_HOURS: i64 = 6 * HOUR;
    const CADENCE: i64 = 900;

    #[derive(Debug, PartialEq, Eq)]
    struct Surfaces {
        sit_outs: Vec<Option<IndexerSitOutView>>,
        failing_sources: usize,
        home: Vec<SittingOutSourceView>,
    }

    async fn surfaces(storage: &Storage) -> Surfaces {
        let views = super::list_indexers(State(storage.clone()))
            .await
            .expect("the indexers list")
            .0;
        let home = home_routes::home(State(storage.clone()), State(EventHub::new()))
            .await
            .expect("home")
            .0;
        Surfaces {
            sit_outs: views.into_iter().map(|view| view.sit_out).collect(),
            failing_sources: home.settings_health.failing_sources,
            home: home.attention.source_sitting_out,
        }
    }

    fn sat_out(
        cause: SourceCauseView,
        (since, until): (i64, i64),
        strikes: u32,
        detail: &str,
        timeouts_in_a_row: u32,
    ) -> IndexerSitOutView {
        IndexerSitOutView {
            cause,
            since,
            until,
            strikes: NonZeroU32::new(strikes).expect("a run counts a strike"),
            detail: detail.to_owned(),
            timeouts_in_a_row,
        }
    }

    fn listed(
        id: i64,
        cause: SourceCauseView,
        (since, until): (i64, i64),
        timeouts_in_a_row: u32,
    ) -> SittingOutSourceView {
        SittingOutSourceView {
            indexer_id: id,
            name: "source".to_owned(),
            cause,
            since,
            until,
            timeouts_in_a_row,
        }
    }

    async fn probe_failed(storage: &Storage, id: i64, at: i64, cause: SourceCause) {
        probed(
            storage,
            id,
            at,
            ProbeVerdict::Failed {
                cause,
                reason: format!("indexer said {}", cause.as_str()),
            },
        )
        .await;
    }

    #[tokio::test]
    async fn the_served_health_and_reason_derive_from_each_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        seed_one_row_per_run(&storage, now).await;

        let served = super::list_indexers(State(storage.clone()))
            .await
            .expect("the indexers list")
            .0
            .into_iter()
            .map(|view| (view.name, view.health, view.last_error))
            .collect::<Vec<_>>();

        let row = |name: &str, health: Option<HealthView>, reason: Option<&str>| {
            (name.to_owned(), health, reason.map(str::to_owned))
        };
        assert_eq!(
            vec![
                row("probed", Some(HealthView::Healthy), None),
                row("limited", Some(HealthView::Healthy), None),
                row("limited 6 h", Some(HealthView::Healthy), None),
                row("limited lapsed", Some(HealthView::Healthy), None),
                row(
                    "slow",
                    Some(HealthView::Unhealthy),
                    Some("indexer said timed_out"),
                ),
                row("slow lapsed", Some(HealthView::Healthy), None),
                row(
                    "challenged",
                    Some(HealthView::Unhealthy),
                    Some("indexer behind a bot challenge (403 Forbidden)"),
                ),
                row("dialled", None, None),
            ],
            served,
            "each row's served health and reason derive from its run; a row never probed \
             and with no run reads no health, whatever its searches answered",
        );
    }

    #[tokio::test]
    async fn a_row_with_no_run_reaches_no_surface() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = named(&storage, "source").await;
        probed(
            &storage,
            id,
            Timestamp::now().as_second() - 7 * HOUR,
            ProbeVerdict::Passed { cache: None },
        )
        .await;

        assert_eq!(
            Surfaces {
                sit_outs: vec![None],
                failing_sources: 0,
                home: vec![],
            },
            surfaces(&storage).await,
            "a row with no run serves no sit-out, puts no dot and lists no Home row",
        );
    }

    #[tokio::test]
    async fn a_holding_rate_limit_is_served_but_never_listed_on_home_or_dotted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let id = named(&storage, "source").await;
        let since = now - 7 * HOUR;
        searched(
            &storage,
            id,
            since,
            SearchOutcomeKind::RateLimited,
            Some(Duration::from_hours(8)),
        )
        .await;
        let run = (since, since + 8 * HOUR);

        assert_eq!(
            Surfaces {
                sit_outs: vec![Some(sat_out(
                    SourceCauseView::RateLimited,
                    run,
                    1,
                    "indexer said rate_limited",
                    0
                ))],
                failing_sources: 0,
                home: vec![],
            },
            surfaces(&storage).await,
            "a rate limit holding for six hours is served to Settings only, and is no failure",
        );
    }

    #[tokio::test]
    async fn a_lapsed_rate_limit_reaches_no_surface() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = named(&storage, "source").await;
        searched(
            &storage,
            id,
            Timestamp::now().as_second() - 7 * HOUR,
            SearchOutcomeKind::RateLimited,
            Some(Duration::from_mins(1)),
        )
        .await;

        assert_eq!(
            Surfaces {
                sit_outs: vec![None],
                failing_sources: 0,
                home: vec![],
            },
            surfaces(&storage).await,
            "a rate limit whose wait passed shows as not sitting out",
        );
    }

    #[tokio::test]
    async fn a_holding_run_of_timeouts_is_served_dotted_and_listed_with_its_count() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let id = named(&storage, "source").await;
        let since = now - 7 * HOUR;
        for at in [since - 20, since - 10, since, now - 60] {
            searched(&storage, id, at, SearchOutcomeKind::TimedOut, None).await;
        }
        let run = (since, now - 60 + 240);

        assert_eq!(
            Surfaces {
                sit_outs: vec![Some(sat_out(
                    SourceCauseView::TimedOut,
                    run,
                    2,
                    "indexer said timed_out",
                    4
                ))],
                failing_sources: 1,
                home: vec![listed(id, SourceCauseView::TimedOut, run, 4)],
            },
            surfaces(&storage).await,
            "a bench that holds serves its run of timeouts and counts as failing",
        );
    }

    #[tokio::test]
    async fn a_lapsed_run_of_timeouts_reaches_no_surface() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let since = Timestamp::now().as_second() - 7 * HOUR;
        let id = named(&storage, "source").await;
        for at in [since, since + 10, since + 20] {
            searched(&storage, id, at, SearchOutcomeKind::TimedOut, None).await;
        }

        assert_eq!(
            Surfaces {
                sit_outs: vec![None],
                failing_sources: 0,
                home: vec![],
            },
            surfaces(&storage).await,
            "a bench whose wait passed shows as not sitting out",
        );
    }

    #[tokio::test]
    async fn a_challenged_row_is_served_in_settings_only() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let since = Timestamp::now().as_second() - 7 * HOUR;
        let cookie = named(&storage, "source").await;
        let form_login = storage
            .indexers()
            .create(&NewIndexer {
                name: "source".to_owned(),
                kind: TrackerKind::Rutracker,
                url: "https://rutracker.example/".to_owned(),
                auth: IndexerAuth::FormLogin(FormLoginCredential::new(
                    "user".to_owned(),
                    "pass".to_owned(),
                )),
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 2,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("a form-login indexer")
            .id;
        for id in [cookie, form_login] {
            probe_failed(&storage, id, since, SourceCause::Challenged).await;
        }

        assert_eq!(
            Surfaces {
                sit_outs: vec![
                    Some(sat_out(
                        SourceCauseView::Challenged,
                        (since, since + CADENCE),
                        1,
                        "indexer said challenged",
                        0
                    )),
                    Some(sat_out(
                        SourceCauseView::Challenged,
                        (since, since + SIX_HOURS),
                        1,
                        "indexer said challenged",
                        0
                    )),
                ],
                failing_sources: 0,
                home: vec![],
            },
            surfaces(&storage).await,
            "a parked source, form login or not, shows in Settings and never on Home or \
             the dot",
        );
    }

    async fn assert_a_probe_cleared_failure_reaches_every_surface(cause: SourceCause) {
        let TestStorage { storage, dir: _dir } = storage().await;
        let since = Timestamp::now().as_second() - 7 * HOUR;
        let id = named(&storage, "source").await;
        probe_failed(&storage, id, since, cause).await;
        let view = SourceCauseView::from(cause);
        let run = (since, since + CADENCE);

        assert_eq!(
            Surfaces {
                sit_outs: vec![Some(sat_out(
                    view,
                    run,
                    1,
                    &format!("indexer said {}", cause.as_str()),
                    0
                ))],
                failing_sources: 1,
                home: vec![listed(id, view, run, 0)],
            },
            surfaces(&storage).await,
            "a {} run is served, counted failing at once and listed once six hours old",
            cause.as_str(),
        );
    }

    #[tokio::test]
    async fn a_refused_login_reaches_every_surface() {
        assert_a_probe_cleared_failure_reaches_every_surface(SourceCause::AuthRefused).await;
    }

    #[tokio::test]
    async fn an_unreachable_row_reaches_every_surface() {
        assert_a_probe_cleared_failure_reaches_every_surface(SourceCause::Unreachable).await;
    }

    #[tokio::test]
    async fn an_unreadable_row_reaches_every_surface() {
        assert_a_probe_cleared_failure_reaches_every_surface(SourceCause::Malformed).await;
    }

    #[tokio::test]
    async fn a_failing_row_reaches_every_surface() {
        assert_a_probe_cleared_failure_reaches_every_surface(SourceCause::Failed).await;
    }

    #[tokio::test]
    async fn a_blocked_row_reaches_every_surface() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let since = Timestamp::now().as_second() - 7 * HOUR;
        let id = named(&storage, "source").await;
        storage
            .sit_outs()
            .note_blocked(id, since, "the URL is on a local network")
            .await
            .expect("a blocked run");
        let run = (since, since);

        assert_eq!(
            Surfaces {
                sit_outs: vec![Some(sat_out(
                    SourceCauseView::Blocked,
                    run,
                    1,
                    "the URL is on a local network",
                    0
                ))],
                failing_sources: 1,
                home: vec![listed(id, SourceCauseView::Blocked, run, 0)],
            },
            surfaces(&storage).await,
            "a blocked row is served, counted failing and listed",
        );
    }

    #[tokio::test]
    async fn a_disabled_row_with_a_run_serves_it_and_reaches_nothing_else() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let since = Timestamp::now().as_second() - 7 * HOUR;
        let id = named(&storage, "source").await;
        probe_failed(&storage, id, since, SourceCause::Unreachable).await;
        storage
            .indexers()
            .update(
                id,
                &IndexerUpdate {
                    enabled: Some(false),
                    ..IndexerUpdate::default()
                },
                since,
            )
            .await
            .expect("disable the indexer");

        assert_eq!(
            Surfaces {
                sit_outs: vec![Some(sat_out(
                    SourceCauseView::Unreachable,
                    (since, since + CADENCE),
                    1,
                    "indexer said unreachable",
                    0
                ))],
                failing_sources: 0,
                home: vec![],
            },
            surfaces(&storage).await,
            "a disabled row's run shows only in its served sit-out",
        );
    }

    #[tokio::test]
    async fn home_lists_a_failing_run_only_once_it_is_six_hours_old() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let since = Timestamp::now().as_second() - SIX_HOURS + 60;
        let id = named(&storage, "source").await;
        probe_failed(&storage, id, since, SourceCause::Unreachable).await;

        assert_eq!(
            Surfaces {
                sit_outs: vec![Some(sat_out(
                    SourceCauseView::Unreachable,
                    (since, since + CADENCE),
                    1,
                    "indexer said unreachable",
                    0
                ))],
                failing_sources: 1,
                home: vec![],
            },
            surfaces(&storage).await,
            "the dot counts a failing run at once; Home waits until it is six hours old",
        );
    }

    async fn seed_one_row_per_run(storage: &Storage, now: i64) {
        let probed_id = named(storage, "probed").await;
        probed(
            storage,
            probed_id,
            now,
            ProbeVerdict::Passed { cache: None },
        )
        .await;
        let limited = named(storage, "limited").await;
        searched(
            storage,
            limited,
            now,
            SearchOutcomeKind::RateLimited,
            Some(Duration::from_mins(10)),
        )
        .await;
        let limited_long = named(storage, "limited 6 h").await;
        searched(
            storage,
            limited_long,
            now - 6 * HOUR,
            SearchOutcomeKind::RateLimited,
            Some(Duration::from_hours(7)),
        )
        .await;
        let lapsed = named(storage, "limited lapsed").await;
        searched(
            storage,
            lapsed,
            now - 2 * HOUR,
            SearchOutcomeKind::RateLimited,
            Some(Duration::from_mins(1)),
        )
        .await;
        let slow = named(storage, "slow").await;
        for at in [now - 30, now - 20, now - 10] {
            searched(storage, slow, at, SearchOutcomeKind::TimedOut, None).await;
        }
        let slow_lapsed = named(storage, "slow lapsed").await;
        for at in [now - 3 * HOUR, now - 3 * HOUR + 10, now - 3 * HOUR + 20] {
            searched(storage, slow_lapsed, at, SearchOutcomeKind::TimedOut, None).await;
        }
        let challenged = named(storage, "challenged").await;
        probed(
            storage,
            challenged,
            now,
            ProbeVerdict::Failed {
                cause: SourceCause::Challenged,
                reason: "indexer behind a bot challenge (403 Forbidden)".to_owned(),
            },
        )
        .await;
        let dialled = named(storage, "dialled").await;
        searched(storage, dialled, now, SearchOutcomeKind::Answered, None).await;
    }
}
