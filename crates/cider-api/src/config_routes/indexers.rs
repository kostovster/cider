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
use axum::routing::{get, patch, post};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::settings_validation::{
    self, INDEXER_URL_CREDENTIALS_FIX, INDEXER_URL_LABEL, validate_egress_url,
};
use cider_core::{Health, IndexerAuth, IndexerCategory, IndexerTimeout, TrackerKind};
use cider_search::AdapterCache;
use cider_storage::{
    IndexerRecord, IndexerUpdate, NewDownloadClient, NewIndexer, Prober, SlskdAddresses, Storage,
};
use jiff::Timestamp;

use crate::config_routes::settings::{self, CredentialRequest, StoredCredential};
use crate::config_routes::view::{
    AuthInput, AuthUpdate, CreateIndexerRequest, IndexerSitOutView, IndexerStats, IndexerView,
    ProbeIndexerRequest, ProbeResult, UpdateIndexerRequest, keeps_stored,
};
use crate::config_routes::{self, download_clients, slskd};
use crate::hardlinks::Hardlinks;
use crate::operator_routes::OperatorRoutes;
use crate::state::WebhookPolicy;

const ROUTE_INDEXERS: &str = "/api/indexers";
const ROUTE_INDEXER_BY_ID: &str = "/api/indexers/{id}";
const ROUTE_INDEXER_TEST: &str = "/api/indexers/{id}/test";
// The literal `test` segment takes precedence over the `/api/indexers/{id}` dynamic route, so it never reads as an id.
const ROUTE_INDEXER_TEST_UNSAVED: &str = "/api/indexers/test";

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
    match downloads_dir {
        None => Ok(None),
        Some(dir) if indexer.kind == TrackerKind::Soulseek => {
            slskd::client_of(&indexer, dir, policy).map(Some)
        }
        Some(_) => Err(CiderError::BadRequest(
            "downloads_dir is for a soulseek indexer alone".to_owned(),
        )),
    }
    .map(|client| Create { indexer, client })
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

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(ROUTE_INDEXERS, get(list_indexers).post(create_indexer))
        .route(
            ROUTE_INDEXER_BY_ID,
            patch(update_indexer).delete(delete_indexer),
        )
        .route(ROUTE_INDEXER_TEST, post(test_indexer))
        .route(ROUTE_INDEXER_TEST_UNSAVED, post(test_unsaved_indexer))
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
    State(hardlinks): State<Hardlinks>,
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
    check_hardlinks_of(&view, &hardlinks);
    Ok((StatusCode::CREATED, Json(view)))
}

// A write that reached a download client asks for the hard-link check, as a
// write of the client itself does.
fn check_hardlinks_of(view: &IndexerView, hardlinks: &Hardlinks) {
    if view.download_client_id.is_some() {
        hardlinks.request_check();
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
    State(hardlinks): State<Hardlinks>,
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
    check_hardlinks_of(&view, &hardlinks);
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
    Ok(config_routes::render_indexer_probe(&stored.probe))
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
            Ok(config_routes::render_indexer_probe(
                &cider_search::probe_indexer(&candidate, policy.egress()).await,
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
        Some(client) => config_routes::render_client_probe(
            &cider_search::probe_slskd(
                &source,
                &download_clients::unsaved_record(client),
                policy.egress(),
            )
            .await,
        ),
        None => config_routes::render_indexer_probe(
            &cider_search::probe_indexer(&source, policy.egress()).await,
        ),
    })
}

#[cfg(test)]
mod test;
