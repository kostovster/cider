//! `/api/blocklist` — operator admin view of the download blocklist.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use cider_common::error::CiderError;
use cider_storage::{BlocklistEntry, BlocklistKind, Storage};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::operator_routes::OperatorRoutes;

const ROUTE_BLOCKLIST: &str = "/api/blocklist";
const ROUTE_BLOCKLIST_BY_RELEASE: &str = "/api/blocklist/{release_id}";

/// Read view of a download-blocklist entry.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct BlocklistEntryView {
    /// Surrogate primary key.
    pub id: i64,
    /// Stable content-derived release identifier — the blocklist key.
    pub release_id: String,
    /// Release title at blocklist time, or `None` when none was recorded.
    pub title: Option<String>,
    /// Library-target kind (`movie` / `series` / `album`) the release was
    /// grabbed for, or `None` for a release grabbed from the raw search surface.
    pub target_kind: Option<String>,
    /// Library row id of that target, or `None` when there is no target.
    pub target_id: Option<i64>,
    /// Title of the movie, series or album the target names, or `None` when
    /// there is no target or no library row holds it.
    pub target_title: Option<String>,
    /// The artist of the album the target names; `null` for any other target.
    #[schema(required = true)]
    pub target_artist: Option<String>,
    /// Why the release was blocklisted (e.g. the terminal download error).
    pub reason: String,
    /// The indexer the blocklisted grab came from, or `None` when the grab
    /// recorded none.
    pub indexer: Option<String>,
    /// Blocklist time, Unix seconds: when the release last failed.
    pub blocklisted_at: i64,
    /// How long the entry bars the release.
    pub kind: BlocklistKindView,
    /// When a `temporary` entry stops barring the release, Unix seconds;
    /// `None` for the other kinds.
    pub expires_at: Option<i64>,
}

/// How long a blocklist entry bars its release.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlocklistKindView {
    /// Until the operator removes it.
    Permanent,
    /// Until `expires_at`, 14 days after the release last failed.
    Temporary,
    /// Until a newer music matcher runs.
    Matcher,
}

impl From<BlocklistKind> for BlocklistKindView {
    fn from(kind: BlocklistKind) -> Self {
        match kind {
            BlocklistKind::Permanent => Self::Permanent,
            BlocklistKind::Temporary => Self::Temporary,
            BlocklistKind::Matcher { .. } => Self::Matcher,
        }
    }
}

impl From<BlocklistEntry> for BlocklistEntryView {
    fn from(entry: BlocklistEntry) -> Self {
        let expires_at = entry.expires_at();
        Self {
            id: entry.id,
            release_id: entry.release_id,
            title: entry.title,
            target_kind: entry.target.map(|target| target.kind.as_str().to_owned()),
            target_id: entry.target.map(|target| target.id),
            target_title: entry.target_title,
            target_artist: entry.target_artist,
            reason: entry.reason,
            indexer: entry.indexer,
            blocklisted_at: entry.blocklisted_at,
            kind: entry.kind.into(),
            expires_at,
        }
    }
}

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(ROUTE_BLOCKLIST, get(list_blocklist))
        .route(ROUTE_BLOCKLIST_BY_RELEASE, delete(delete_blocklist_entry))
}

/// `GET /api/blocklist` — list every blocklisted release, most recent first.
#[utoipa::path(
    get,
    path = "/api/blocklist",
    tag = "blocklist",
    responses((status = 200, description = "Blocklist entries", body = [BlocklistEntryView])),
    security(("api_key" = []))
)]
pub async fn list_blocklist(
    State(storage): State<Storage>,
) -> Result<Json<Vec<BlocklistEntryView>>, CiderError> {
    let entries = storage.blocklist().list().await?;
    Ok(Json(
        entries.into_iter().map(BlocklistEntryView::from).collect(),
    ))
}

/// `DELETE /api/blocklist/{release_id}` — clear one entry so a later search can
/// re-grab the release. Removing an absent release is a `404`.
///
/// A removal also forgets the release's refusals and every album's matcher
/// verdict on a failed grab of it; an imported verdict stays. A `404` changes
/// nothing.
#[utoipa::path(
    delete,
    path = "/api/blocklist/{release_id}",
    tag = "blocklist",
    params(("release_id" = String, Path, description = "Blocklisted release id")),
    responses(
        (status = 204, description = "Removed"),
        (status = 404, description = "No such blocklist entry")
    ),
    security(("api_key" = []))
)]
pub async fn delete_blocklist_entry(
    State(storage): State<Storage>,
    Path(release_id): Path<String>,
) -> Result<StatusCode, CiderError> {
    let removed = storage.blocklist().remove(&release_id).await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(CiderError::NotFound)
    }
}

#[cfg(test)]
mod test;
