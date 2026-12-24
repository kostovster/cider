//! `/api/search`, `/api/grab`, `/api/queue` — the search / grab / queue
//! REST surface.
//!
//! The API never names an adapter crate (`cider-indexers` / `cider-download`).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::IndexerCategory;
use cider_search::{
    GrabAck, GrabRelease, MediaTarget, QueueItemView, ReleaseSearchView, SearchService,
    SearchServiceError, default_profile,
};
use cider_storage::Storage;
use jiff::Timestamp;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use crate::operator_routes::OperatorRoutes;
use crate::ws::EventHub;

const ROUTE_SEARCH: &str = "/api/search";
const ROUTE_GRAB: &str = "/api/grab";
const ROUTE_QUEUE: &str = "/api/queue";
const ROUTE_QUEUE_BY_ID: &str = "/api/queue/{id}";
const ROUTE_QUEUE_PAUSE: &str = "/api/queue/{id}/pause";
const ROUTE_QUEUE_RESUME: &str = "/api/queue/{id}/resume";

/// Query parameters for `GET /api/search`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchParams {
    /// The search text forwarded to each routed indexer.
    pub query: String,
    /// Comma-separated Newznab category codes to route on. Absent / empty
    /// means "every category the enabled indexers support".
    #[serde(default)]
    pub category: Option<String>,
    /// Comma-separated indexer instance names to restrict the fan-out to.
    /// Absent / empty means "every enabled indexer".
    #[serde(default)]
    pub indexers: Option<String>,
}

/// Body for `POST /api/grab`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct GrabBody {
    /// The actionable release payload echoed back from a search result.
    #[serde(flatten)]
    pub release: GrabRelease,
    /// Optional free-form target, stored on the grab's history row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<MediaTarget>,
}

/// Query parameters for `DELETE /api/queue/{id}`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RemoveParams {
    /// When `true`, the download client also deletes the item's files.
    #[serde(default)]
    pub delete_files: bool,
}

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(ROUTE_SEARCH, get(search))
        .route(ROUTE_GRAB, post(grab))
        .route(ROUTE_QUEUE, get(list_queue))
        .route(
            ROUTE_QUEUE_BY_ID,
            get(get_queue_item).delete(remove_queue_item),
        )
        .route(ROUTE_QUEUE_PAUSE, post(pause_queue_item))
        .route(ROUTE_QUEUE_RESUME, post(resume_queue_item))
}

/// `GET /api/search` — fan out across the enabled indexers and rank.
#[utoipa::path(
    get,
    path = "/api/search",
    tag = "search",
    params(SearchParams),
    responses((status = 200, description = "Ranked releases with score breakdown, and the indexers that failed", body = ReleaseSearchView)),
    security(("api_key" = []))
)]
pub async fn search(
    State(storage): State<Storage>,
    State(clients): State<cider_search::AdapterCache>,
    params: AppQuery<SearchParams>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let params = params.into_inner();
    let indexers = parse_csv(params.indexers.as_deref());
    let results = SearchService::new(&storage, clients)
        .search(
            &params.query,
            &params
                .category
                .as_deref()
                .map(IndexerCategory::from_code_list)
                .unwrap_or_default(),
            &indexers,
            default_profile(),
        )
        .await?;
    Ok(Json(results))
}

/// `POST /api/grab` — push a release to the download client + record history.
#[utoipa::path(
    post,
    path = "/api/grab",
    tag = "search",
    request_body = GrabBody,
    responses(
        (status = 201, description = "Release grabbed", body = GrabAck),
        (status = 422, description = "No enabled download client")
    ),
    security(("api_key" = []))
)]
pub async fn grab(
    State(storage): State<Storage>,
    State(clients): State<cider_search::AdapterCache>,
    body: AppJson<GrabBody>,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    let body = body.into_inner();
    let ack = SearchService::new(&storage, clients)
        .grab(
            &body.release,
            body.target,
            None,
            Timestamp::now().as_second(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `GET /api/queue` — the enabled download clients' queues, as last read.
#[utoipa::path(
    get,
    path = "/api/queue",
    tag = "queue",
    responses(
        (status = 200, description = "The queue of every download client that answers, as cider last read it, seconds ago (empty when no download client is configured)", body = [QueueItemView]),
    ),
    security(("api_key" = []))
)]
pub async fn list_queue(State(hub): State<EventHub>) -> Json<Vec<QueueItemView>> {
    Json(hub.client_queues().items().unwrap_or_default())
}

/// `GET /api/queue/{id}` — one queue item by its client-side handle id, read
/// from every enabled client.
#[utoipa::path(
    get,
    path = "/api/queue/{id}",
    tag = "queue",
    params(("id" = String, Path, description = "Client-side handle id")),
    responses(
        (status = 200, description = "Queue item", body = QueueItemView),
        (status = 404, description = "No such queue item"),
        (status = 504, description = "A download client took no connection or did not answer within a few seconds")
    ),
    security(("api_key" = []))
)]
pub async fn get_queue_item(
    State(storage): State<Storage>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<String>,
) -> Result<Json<QueueItemView>, CiderError> {
    let queue = match SearchService::new(&storage, clients).prompt_queue().await {
        Err(SearchServiceError::NoDownloadClient) => Vec::new(),
        queue => queue?,
    };
    queue
        .into_iter()
        .find(|item| item.id == id)
        .map(Json)
        .ok_or(CiderError::NotFound)
}

/// `POST /api/queue/{id}/pause` — pause a queue item.
#[utoipa::path(
    post,
    path = "/api/queue/{id}/pause",
    tag = "queue",
    params(("id" = String, Path, description = "Client-side handle id")),
    responses(
        (status = 204, description = "Paused"),
        (status = 504, description = "A download client took no connection or did not answer within a few seconds")
    ),
    security(("api_key" = []))
)]
pub async fn pause_queue_item(
    State(storage): State<Storage>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<String>,
) -> Result<StatusCode, CiderError> {
    SearchService::new(&storage, clients).pause(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/queue/{id}/resume` — resume a queue item.
#[utoipa::path(
    post,
    path = "/api/queue/{id}/resume",
    tag = "queue",
    params(("id" = String, Path, description = "Client-side handle id")),
    responses(
        (status = 204, description = "Resumed"),
        (status = 504, description = "A download client took no connection or did not answer within a few seconds")
    ),
    security(("api_key" = []))
)]
pub async fn resume_queue_item(
    State(storage): State<Storage>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<String>,
) -> Result<StatusCode, CiderError> {
    SearchService::new(&storage, clients).resume(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/queue/{id}` — remove a queue item, optionally with its files.
#[utoipa::path(
    delete,
    path = "/api/queue/{id}",
    tag = "queue",
    params(
        ("id" = String, Path, description = "Client-side handle id"),
        RemoveParams
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 422, description = "The download finished and its files still wait for their import"),
        (status = 504, description = "A download client took no connection or did not answer within a few seconds")
    ),
    security(("api_key" = []))
)]
pub async fn remove_queue_item(
    State(storage): State<Storage>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<String>,
    params: AppQuery<RemoveParams>,
) -> Result<StatusCode, CiderError> {
    let params = params.into_inner();
    SearchService::new(&storage, clients)
        .remove(&id, params.delete_files)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn parse_csv(raw: Option<&str>) -> Vec<String> {
    raw.map(|value| {
        value
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod test {
    use axum::extract::State;
    use cider_common::api::{AppJson, AppQuery};
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        ApiKeyCredential, DownloadClientAuthKind, DownloadClientKind, IndexerAuth, TrackerKind,
    };
    use cider_search::AdapterCache;
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_storage::{NewDownloadClient, NewIndexer, Storage};
    use cider_test_support::mocks::{
        NEWZNAB_ERROR_REASON, QBIT_INFO_HASH, newznab_error_mock, newznab_mock, qbittorrent_mock,
    };
    use serde_json::json;
    use wiremock::MockServer;

    use super::{GrabBody, SearchParams, grab, search};

    async fn store_indexer(storage: &Storage, name: &str, server: &MockServer) {
        storage
            .indexers()
            .create(&NewIndexer {
                name: name.to_owned(),
                kind: TrackerKind::Torznab,
                url: format!("{}/api", server.uri()),
                auth: IndexerAuth::ApiKey(ApiKeyCredential::new("k".to_owned())),
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 0,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("the indexer is stored");
    }

    #[tokio::test]
    async fn the_search_lists_a_failed_indexer_beside_the_releases_of_the_others() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let healthy = newznab_mock("magnet:?xt=urn:btih:fightclub").await;
        let broken = newznab_error_mock().await;
        store_indexer(&storage, "healthy", &healthy).await;
        store_indexer(&storage, "broken", &broken).await;

        // The indexers are wiremock servers on 127.0.0.1, which the fail-closed
        // default egress policy refuses; the test carries the operator's opt-in.
        let body = search(
            State(storage.clone()),
            State(AdapterCache::with_policy(EgressPolicy::new(true))),
            AppQuery::new(SearchParams {
                query: "fight club".to_owned(),
                category: None,
                indexers: None,
            }),
        )
        .await
        .expect("a failing indexer does not fail the search");

        let wire = serde_json::to_value(&body.0).expect("the response serializes");
        assert_eq!(
            (
                Some(1),
                json!("Fight.Club.1999.1080p.WEB-DL.x264-FLUX"),
                json!([{ "indexer": "broken", "reason": NEWZNAB_ERROR_REASON }]),
            ),
            (
                wire["releases"].as_array().map(Vec::len),
                wire["releases"][0]["title"].clone(),
                wire["failures"].clone(),
            ),
            "the answering indexer's release is listed and the failed indexer named",
        );
        storage.close().await;
    }

    // The command palette's free-text grab names no media type.
    #[tokio::test]
    async fn a_grab_from_the_command_palette_reaches_qbittorrent() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbittorrent = qbittorrent_mock("cider", "Fight.Club.1999", "/downloads").await;
        storage
            .download_clients()
            .create(&NewDownloadClient {
                name: "qbit".to_owned(),
                kind: DownloadClientKind::Qbittorrent,
                url: qbittorrent.uri(),
                auth_kind: DownloadClientAuthKind::Subnet,
                username: None,
                password: None,
                path_mappings: Vec::new(),
                downloads_dir: None,
                enabled: true,
                created_at: 1,
            })
            .await
            .expect("the download client is stored");
        let body: GrabBody = serde_json::from_value(json!({
            "release_id": "fight-club",
            "title": "Fight.Club.1999.1080p.WEB-DL.x264-FLUX",
            "download_url": format!("magnet:?xt=urn:btih:{QBIT_INFO_HASH}"),
            "indexer": "torznab",
            "category": "",
            "target": {"hint": "fight club"},
        }))
        .expect("the palette's body reads");

        let (status, ack) = grab(
            State(storage.clone()),
            State(AdapterCache::with_policy(EgressPolicy::new(true))),
            AppJson::new(body),
        )
        .await
        .expect("the grab is taken");

        assert_eq!(
            (
                axum::http::StatusCode::CREATED,
                Some(QBIT_INFO_HASH.to_owned())
            ),
            (status, ack.0.external_id),
            "qBittorrent took the release",
        );
        storage.close().await;
    }
}
