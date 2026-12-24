//! `/api/download-clients` — CRUD + live `/test` health probes, of a stored
//! client or of unsaved settings.
//!
//! The `/test` probe routes through the `cider-search` orchestrator's
//! [`cider_search::probe_download_client`] so the API never touches the
//! download adapter factory.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::settings_validation::{
    self, DOWNLOAD_CLIENT_URL_CREDENTIALS_FIX, DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy,
    validate_egress_url,
};
use cider_core::{DownloadClientAuthKind, DownloadClientKind};
use cider_search::{AdapterCache, CategoryWrites, ClientProbe};
use cider_storage::{
    DownloadClientRecord, DownloadClientUpdate, NewDownloadClient, PathMappingPair, SlskdAddresses,
    Storage, StorageError,
};
use jiff::Timestamp;

use crate::config_routes::settings::{self, CredentialRequest, StoredCredential};
use crate::config_routes::view::{
    CreateDownloadClientRequest, DownloadClientView, PathMappingView, ProbeDownloadClientRequest,
    ProbeResult, UpdateDownloadClientRequest,
};
use crate::config_routes::{self, indexers, slskd};
use crate::hardlinks::Hardlinks;
use crate::operator_routes::OperatorRoutes;
use crate::state::WebhookPolicy;

const ROUTE_DOWNLOAD_CLIENTS: &str = "/api/download-clients";
const ROUTE_DOWNLOAD_CLIENT_BY_ID: &str = "/api/download-clients/{id}";
const ROUTE_DOWNLOAD_CLIENT_TEST: &str = "/api/download-clients/{id}/test";
const ROUTE_DOWNLOAD_CLIENT_TEST_UNSAVED: &str = "/api/download-clients/test";

const DOWNLOAD_CLIENT_CREDENTIAL: &str = "download-client password";

struct UpdateTarget {
    stored: DownloadClientRecord,
    update: DownloadClientUpdate,
}

fn validate_kind(kind: &str) -> Result<DownloadClientKind, CiderError> {
    DownloadClientKind::parse(kind).ok_or_else(|| {
        CiderError::BadRequest(format!(
            "kind must be one of {}; got `{kind}`",
            DownloadClientKind::ALL
                .map(DownloadClientKind::as_str)
                .join(", ")
        ))
    })
}

fn validate_kind_auth_kind(
    kind: DownloadClientKind,
    auth_kind: DownloadClientAuthKind,
) -> Result<(), CiderError> {
    if kind.auth_kinds().contains(&auth_kind) {
        Ok(())
    } else {
        Err(CiderError::BadRequest(format!(
            "auth_kind `{auth_kind}` is not valid for a `{kind}` download client"
        )))
    }
}

// The reconstruction of a completed folder's local `content_path` joins a sanitised folder name onto this directory, so a Soulseek client without one cannot import.
fn validate_soulseek_downloads_dir(
    kind: DownloadClientKind,
    downloads_dir: Option<&str>,
) -> Result<(), CiderError> {
    if matches!(kind, DownloadClientKind::Soulseek)
        && downloads_dir.is_none_or(|dir| dir.trim().is_empty())
    {
        return Err(CiderError::BadRequest(
            "a soulseek download client requires a non-empty downloads_dir".to_owned(),
        ));
    }
    Ok(())
}

fn validate_auth_kind(auth_kind: &str) -> Result<DownloadClientAuthKind, CiderError> {
    DownloadClientAuthKind::parse(auth_kind).ok_or_else(|| {
        CiderError::BadRequest(format!(
            "auth_kind must be one of {}; got `{auth_kind}`",
            DownloadClientAuthKind::ALL
                .map(DownloadClientAuthKind::as_str)
                .join(", ")
        ))
    })
}

fn require_credentials(
    auth_kind: DownloadClientAuthKind,
    username: Option<&str>,
    password: Option<&str>,
    lacks: fn(Option<&str>) -> bool,
) -> Result<(), CiderError> {
    let required = match auth_kind {
        DownloadClientAuthKind::Password => vec![("username", username), ("password", password)],
        // The API-key kinds authenticate with the key alone; require it up front
        // so a keyless row cannot be created and fail only at /test.
        DownloadClientAuthKind::ApiKey => vec![("password", password)],
        DownloadClientAuthKind::Subnet => Vec::new(),
    };
    let lacking: Vec<&str> = required
        .into_iter()
        .filter_map(|(field, value)| lacks(value).then_some(field))
        .collect();
    if lacking.is_empty() {
        Ok(())
    } else {
        Err(CiderError::BadRequest(format!(
            "{auth_kind} auth requires a non-empty {}",
            lacking.join(" and ")
        )))
    }
}

// `password` auth stores fine without a username/password and only fails later at `/test` or first use, so the write path must require both up front.
fn missing(field: Option<&str>) -> bool {
    field.is_none_or(|value| value.trim().is_empty())
}

// A request that *supplies* an empty credential string rotates the stored secret to empty, leaving a `password` client that fails at `/test` or first use.
fn blanked(field: Option<&str>) -> bool {
    field.is_some_and(|value| value.trim().is_empty())
}

// An empty `remote` is a component-wise prefix of *every* path, so it would silently rewrite every reported `save_path` / `content_path` onto `local`; an empty `local` would strip the prefix to nothing.
fn validate_path_mappings(mappings: &[PathMappingView]) -> Result<(), CiderError> {
    for mapping in mappings {
        let mut empty: Vec<&str> = Vec::new();
        if mapping.remote.trim().is_empty() {
            empty.push("remote");
        }
        if mapping.local.trim().is_empty() {
            empty.push("local");
        }
        if !empty.is_empty() {
            return Err(CiderError::BadRequest(format!(
                "path mapping requires a non-empty {}",
                empty.join(" and ")
            )));
        }
    }
    Ok(())
}

// A request that sets a new `auth_kind` must carry its own credentials, so no stored password rides.
fn password_rides_stored(
    request: &UpdateDownloadClientRequest,
    stored: &DownloadClientRecord,
) -> bool {
    if request.auth_kind.is_some() {
        return false;
    }
    matches!(
        stored.auth_kind,
        DownloadClientAuthKind::Password | DownloadClientAuthKind::ApiKey
    ) && request
        .password
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
}

async fn refuse_if_reachable(
    stored: &DownloadClientRecord,
    egress: EgressPolicy,
    open: i64,
) -> Result<(), CiderError> {
    match cider_search::download_client_answers(stored, egress).await {
        Ok(()) => Err(CiderError::Conflict(format!(
            "Download client \"{}\" has {open} active download(s). Deleting it now would \
             mark them failed and search again. {} until they finish, then try again.",
            stored.name,
            if stored.enabled {
                "Wait"
            } else {
                "Enable it and wait"
            }
        ))),
        // Reconcile cannot finish the grabs of a client whose queue it cannot
        // read, so the delete goes ahead, past a passing failure too.
        Err(reason) => {
            tracing::warn!(
                client = stored.id,
                open,
                reason = %reason,
                "download client is unreachable; writing past its open grabs"
            );
            Ok(())
        }
    }
}

/// The client `request` creates, once every check of it passed.
///
/// # Errors
/// [`CiderError::BadRequest`] or [`CiderError::LocalNetworkRefused`] naming
/// what is refused.
pub(super) fn validate_create(
    request: CreateDownloadClientRequest,
    policy: &WebhookPolicy,
    created_at: i64,
) -> Result<NewDownloadClient, CiderError> {
    let kind = validate_kind(&request.kind)?;
    // Validate the stored URL host at the write boundary so a later `/test`
    // probe of `record.url` can never reach a private / metadata address.
    validate_egress_url(
        &request.url,
        policy.allow_private(),
        DOWNLOAD_CLIENT_URL_LABEL,
    )?;
    settings_validation::refuse_url_credentials(
        &request.url,
        DOWNLOAD_CLIENT_URL_LABEL,
        DOWNLOAD_CLIENT_URL_CREDENTIALS_FIX,
    )?;
    let auth_kind = validate_auth_kind(&request.auth_kind)?;
    validate_kind_auth_kind(kind, auth_kind)?;
    validate_soulseek_downloads_dir(kind, request.downloads_dir.as_deref())?;
    require_credentials(
        auth_kind,
        request.username.as_deref(),
        request.password.as_deref(),
        missing,
    )?;
    validate_path_mappings(&request.path_mappings)?;
    Ok(NewDownloadClient {
        name: request.name,
        kind,
        url: request.url,
        auth_kind,
        username: request.username,
        password: request.password,
        path_mappings: request
            .path_mappings
            .into_iter()
            .map(PathMappingPair::from)
            .collect(),
        downloads_dir: request.downloads_dir,
        enabled: request.enabled,
        created_at,
    })
}

/// `new` as a probe reads it before it is stored.
pub(super) fn unsaved_record(new: NewDownloadClient) -> DownloadClientRecord {
    DownloadClientRecord {
        // Never stored, so no id and no health.
        id: 0,
        name: new.name,
        kind: new.kind,
        url: new.url,
        auth_kind: new.auth_kind,
        username: new.username,
        password: new.password,
        path_mappings: new.path_mappings,
        downloads_dir: new.downloads_dir,
        enabled: new.enabled,
        created_at: new.created_at,
        last_health_check_at: None,
        health: None,
        last_error: None,
        unread_since: None,
    }
}

async fn load_for_update(
    storage: &Storage,
    policy: &WebhookPolicy,
    id: i64,
    request: UpdateDownloadClientRequest,
) -> Result<UpdateTarget, CiderError> {
    // Validate a changed URL host at the write boundary so a later `/test`
    // probe of the stored `record.url` can never reach a private / metadata
    // address.
    if let Some(url) = request.url.as_deref() {
        validate_egress_url(url, policy.allow_private(), DOWNLOAD_CLIENT_URL_LABEL)?;
        settings_validation::refuse_url_credentials(
            url,
            DOWNLOAD_CLIENT_URL_LABEL,
            DOWNLOAD_CLIENT_URL_CREDENTIALS_FIX,
        )?;
    }
    // kind is immutable after create, so the stored row fixes both the effective
    // kind (for the soulseek/downloads_dir cross-checks) and the fallback auth
    // mode on a PATCH that omits it.
    let stored = storage
        .download_clients()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let auth_kind = if let Some(auth_kind) = request.auth_kind.as_deref() {
        // The request sets the auth mode, so it must carry its own complete
        // credentials rather than relying on a prior stored shape.
        let auth_kind = validate_auth_kind(auth_kind)?;
        validate_kind_auth_kind(stored.kind, auth_kind)?;
        require_credentials(
            auth_kind,
            request.username.as_deref(),
            request.password.as_deref(),
            missing,
        )?;
        Some(auth_kind)
    } else {
        // The request leaves auth_kind alone; the effective mode is the stored
        // one. Guard against supplied empty credentials blanking the secret.
        require_credentials(
            stored.auth_kind,
            request.username.as_deref(),
            request.password.as_deref(),
            blanked,
        )?;
        None
    };
    if let Some(mappings) = request.path_mappings.as_deref() {
        validate_path_mappings(mappings)?;
    }
    // A PATCH omitting downloads_dir keeps the stored value; validate whichever
    // one the update will actually persist so a soulseek client can never be
    // left without a directory.
    let effective_downloads_dir = request
        .downloads_dir
        .as_deref()
        .or(stored.downloads_dir.as_deref());
    validate_soulseek_downloads_dir(stored.kind, effective_downloads_dir)?;
    if let (DownloadClientKind::Soulseek, Some(url)) = (stored.kind, request.url.as_deref()) {
        storage
            .slskd()
            .addresses()
            .await?
            .check_move(&stored.url, url)?;
    }
    settings::guard_stored_secret_against_url_change(
        CredentialRequest {
            url: request.url.as_deref(),
            rides_stored: password_rides_stored(&request, &stored),
        },
        StoredCredential {
            url: Some(&stored.url),
            present: stored.password.is_some(),
        },
        DOWNLOAD_CLIENT_CREDENTIAL,
    )?;
    let update = DownloadClientUpdate {
        name: request.name,
        url: request.url,
        auth_kind,
        username: request.username,
        password: request.password,
        path_mappings: request
            .path_mappings
            .map(|mappings| mappings.into_iter().map(PathMappingPair::from).collect()),
        downloads_dir: request.downloads_dir,
        enabled: request.enabled,
    };
    Ok(UpdateTarget { stored, update })
}

async fn view(
    storage: &Storage,
    record: DownloadClientRecord,
) -> Result<DownloadClientView, CiderError> {
    let slskds = storage.slskd().addresses().await?;
    Ok(view_among(&slskds, record))
}

fn view_among(slskds: &SlskdAddresses, record: DownloadClientRecord) -> DownloadClientView {
    let indexer_id = (record.kind == DownloadClientKind::Soulseek)
        .then(|| slskds.source_at(&record.url))
        .flatten();
    DownloadClientView::new(record, indexer_id)
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_DOWNLOAD_CLIENTS,
            get(list_download_clients).post(create_download_client),
        )
        .route(
            ROUTE_DOWNLOAD_CLIENT_BY_ID,
            patch(update_download_client).delete(delete_download_client),
        )
        .route(ROUTE_DOWNLOAD_CLIENT_TEST, post(test_download_client))
        .route(
            ROUTE_DOWNLOAD_CLIENT_TEST_UNSAVED,
            post(test_unsaved_download_client),
        )
}

/// `GET /api/download-clients` — list every configured client.
#[utoipa::path(
    get,
    path = "/api/download-clients",
    tag = "download-clients",
    responses((status = 200, description = "Configured download clients", body = [DownloadClientView])),
    security(("api_key" = []))
)]
pub async fn list_download_clients(
    State(storage): State<Storage>,
) -> Result<Json<Vec<DownloadClientView>>, CiderError> {
    let records = storage.download_clients().list().await?;
    let slskds = storage.slskd().addresses().await?;
    Ok(Json(
        records
            .into_iter()
            .map(|record| view_among(&slskds, record))
            .collect(),
    ))
}

/// `POST /api/download-clients` — create a client; returns the stored view.
///
/// A `soulseek` one is created with the indexer of the same slskd, unless one
/// has its address already.
#[utoipa::path(
    post,
    path = "/api/download-clients",
    tag = "download-clients",
    request_body = CreateDownloadClientRequest,
    responses(
        (status = 201, description = "Created download client", body = DownloadClientView),
        (status = 409, description = "A soulseek download client has that address already; nothing was created")
    ),
    security(("api_key" = []))
)]
pub async fn create_download_client(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(hardlinks): State<Hardlinks>,
    body: AppJson<CreateDownloadClientRequest>,
) -> Result<(StatusCode, Json<DownloadClientView>), CiderError> {
    let new = validate_create(body.into_inner(), &policy, Timestamp::now().as_second())?;
    let record = if new.kind == DownloadClientKind::Soulseek {
        let source = slskd::source_of(&new, &policy)?;
        storage.slskd().add_client(&new, &source).await?
    } else {
        storage.download_clients().create(&new).await?
    };
    hardlinks.request_check();
    Ok((StatusCode::CREATED, Json(view(&storage, record).await?)))
}

/// `PATCH /api/download-clients/{id}` — partial update; returns the view.
///
/// A `soulseek` one's new address and key reach the indexer of the same slskd
/// too.
#[utoipa::path(
    patch,
    path = "/api/download-clients/{id}",
    tag = "download-clients",
    params(("id" = i64, Path, description = "Download-client id")),
    request_body = UpdateDownloadClientRequest,
    responses(
        (status = 200, description = "Updated download client", body = DownloadClientView),
        (status = 404, description = "No such download client"),
        (status = 409, description = "Another slskd has that address already; nothing was changed")
    ),
    security(("api_key" = []))
)]
pub async fn update_download_client(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(hardlinks): State<Hardlinks>,
    Path(id): Path<i64>,
    body: AppJson<UpdateDownloadClientRequest>,
) -> Result<Json<DownloadClientView>, CiderError> {
    let target = load_for_update(&storage, &policy, id, body.into_inner()).await?;
    let record = storage
        .download_clients()
        .update(id, &target.update, Timestamp::now().as_second())
        .await?
        .ok_or(CiderError::NotFound)?;
    hardlinks.request_check();
    Ok(Json(view(&storage, record).await?))
}

/// `DELETE /api/download-clients/{id}` — remove a client.
#[utoipa::path(
    delete,
    path = "/api/download-clients/{id}",
    tag = "download-clients",
    params(("id" = i64, Path, description = "Download-client id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such download client"),
        (status = 409, description = "The client, enabled or disabled, is reachable and still has active downloads; nothing was deleted")
    ),
    security(("api_key" = []))
)]
pub async fn delete_download_client(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(hardlinks): State<Hardlinks>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    let repo = storage.download_clients();
    let stored = repo.by_id(id).await?.ok_or(CiderError::NotFound)?;
    match repo.delete(id).await {
        Err(StorageError::OpenGrabs(open)) => {
            refuse_if_reachable(&stored, policy.egress(), open).await?;
            repo.delete_ignoring_open_grabs(id).await
        }
        other => other,
    }?;
    hardlinks.request_check();
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/download-clients/{id}/test` — build a live client, probe it, and
/// persist the outcome (`last_health_check_at`, `health`, `last_error`) so the
/// list view reflects the most recent probe.
///
/// A SABnzbd probe also creates the `cider` category when SABnzbd lacks it.
#[utoipa::path(
    post,
    path = "/api/download-clients/{id}/test",
    tag = "download-clients",
    params(("id" = i64, Path, description = "Download-client id")),
    responses(
        (status = 200, description = "Probe ran (see status field); a stored URL that is not a permitted egress target reports its refusal without being dialled", body = ProbeResult),
        (status = 404, description = "No such download client")
    ),
    security(("api_key" = []))
)]
pub async fn test_download_client(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(clients): State<AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<ProbeResult>, CiderError> {
    let record = storage
        .download_clients()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let probe = cider_search::probe_download_client(
        &record,
        policy.egress(),
        CategoryWrites::CreateWhenMissing,
    )
    .await;
    if !matches!(probe, ClientProbe::NoAnswer { .. }) {
        clients.forget_download(id);
    }
    storage
        .download_clients()
        .update_health(id, &probe.verdict(), Timestamp::now().as_second())
        .await?;
    Ok(config_routes::render_client_probe(&probe))
}

/// `POST /api/download-clients/test` — probe download-client settings before
/// they are saved.
///
/// Probes a whole new client, or unsaved changes applied over a stored one; a
/// new slskd as the source it is added as too. The settings pass the same
/// checks a save runs, and nothing is persisted: not the settings, not the
/// probe's health, and nothing on the client.
#[utoipa::path(
    post,
    path = "/api/download-clients/test",
    tag = "download-clients",
    request_body = ProbeDownloadClientRequest,
    responses(
        (status = 200, description = "Probe ran (see status field); nothing was stored", body = ProbeResult),
        (status = 400, description = "The settings fail a check a save would run; nothing was dialled"),
        (status = 404, description = "No such download client (`existing` mode)"),
        (status = 409, description = "Another slskd has that address already; nothing was dialled")
    ),
    security(("api_key" = []))
)]
pub async fn test_unsaved_download_client(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<ProbeDownloadClientRequest>,
) -> Result<Json<ProbeResult>, CiderError> {
    let probe = match body.into_inner() {
        ProbeDownloadClientRequest::New { download_client } => {
            let new = validate_create(download_client, &policy, 0)?;
            probe_new(&storage, &policy, new).await?
        }
        ProbeDownloadClientRequest::Existing { id, changes } => {
            let target = load_for_update(&storage, &policy, id, changes).await?;
            let candidate = target.stored.with_update(&target.update);
            cider_search::probe_download_client(&candidate, policy.egress(), CategoryWrites::Never)
                .await
        }
    };
    Ok(config_routes::render_client_probe(&probe))
}

async fn probe_new(
    storage: &Storage,
    policy: &WebhookPolicy,
    new: NewDownloadClient,
) -> Result<ClientProbe, CiderError> {
    let source_too = if new.kind == DownloadClientKind::Soulseek {
        let addresses = storage.slskd().addresses().await?;
        addresses.check_new_client(&new.url)?;
        let source = slskd::source_of(&new, policy)?;
        addresses.source_at(&new.url).is_none().then_some(source)
    } else {
        None
    };
    let client = unsaved_record(new);
    Ok(match source_too {
        Some(source) => {
            cider_search::probe_slskd(&indexers::unsaved_record(source), &client, policy.egress())
                .await
        }
        None => {
            cider_search::probe_download_client(&client, policy.egress(), CategoryWrites::Never)
                .await
        }
    })
}

#[cfg(test)]
mod test;
