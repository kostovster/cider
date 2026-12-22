//! `GET …/plex-link` — where a title with something on disk opens in Plex.
//!
//! Every route answers 404 for a title the library holds nothing of, whatever
//! Plex lists, and asks Plex nothing then.

use std::sync::Arc;

use async_trait::async_trait;
use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use cider_common::error::{CiderError, ThirdPartyFailure};
use cider_core::{TmdbId, TvdbId};
use cider_storage::{LibraryTitleKind, Storage, StorageError};
use serde::Serialize;
use utoipa::ToSchema;

const PLEX: &str = "Plex";

/// A title to find in Plex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlexTitle {
    Movie(TmdbId),
    Series(TvdbId),
    /// The library's artist with this id.
    Artist(i64),
    /// The library's album with this id.
    Album(i64),
}

/// Where a title opens in Plex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlexLinkView {
    Listed {
        /// The title in Plex's web app.
        web_url: String,
        /// The title in the Plex app of an iPhone or iPad.
        app_url: String,
    },
    /// Plex does not list the title, as for a while after its import.
    NotListed,
    /// No Plex is connected, or none of its libraries is chosen for the
    /// title's kind.
    NotConnected,
}

/// Why a title could not be looked for.
#[derive(Debug, thiserror::Error)]
pub enum PlexLinkError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// Plex failed the lookup, for a reason that names neither its address nor
    /// a credential.
    #[error("plex: {0}")]
    Plex(String),
}

/// Finds a title of the library in Plex.
#[async_trait]
pub trait PlexLinks: Send + Sync {
    /// Where `title` opens in Plex now.
    ///
    /// # Errors
    /// [`PlexLinkError`] when the library could not be read or Plex failed.
    async fn link(&self, title: PlexTitle) -> Result<PlexLinkView, PlexLinkError>;
}

/// A [`PlexLinks`] with no Plex behind it.
#[derive(Debug, Clone, Copy)]
pub struct NoPlex;

#[async_trait]
impl PlexLinks for NoPlex {
    async fn link(&self, _title: PlexTitle) -> Result<PlexLinkView, PlexLinkError> {
        Ok(PlexLinkView::NotConnected)
    }
}

/// `GET /api/movies/{id}/plex-link` — where a movie on disk opens in Plex.
#[utoipa::path(
    get,
    path = "/api/movies/{id}/plex-link",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "Where it opens, or why it does not", body = PlexLinkView),
        (status = 404, description = "No such movie, or no file of it"),
        (status = 502, description = "Plex failure")
    ),
    security(("api_key" = []))
)]
pub async fn movie_plex_link(
    State(storage): State<Storage>,
    State(links): State<Arc<dyn PlexLinks>>,
    Path(id): Path<i64>,
) -> Result<Response, CiderError> {
    let tracked = storage
        .movies()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let title = PlexTitle::Movie(tracked.movie.tmdb_id);
    link_of_held(&storage, &links, LibraryTitleKind::Movie, id, title).await
}

/// `GET /api/series/{id}/plex-link` — where a series with an episode on disk
/// opens in Plex.
#[utoipa::path(
    get,
    path = "/api/series/{id}/plex-link",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "Where it opens, or why it does not", body = PlexLinkView),
        (status = 404, description = "No such series, or no regular episode of it on disk"),
        (status = 502, description = "Plex failure")
    ),
    security(("api_key" = []))
)]
pub async fn series_plex_link(
    State(storage): State<Storage>,
    State(links): State<Arc<dyn PlexLinks>>,
    Path(id): Path<i64>,
) -> Result<Response, CiderError> {
    let series = storage
        .series()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let title = PlexTitle::Series(series.tvdb_id);
    link_of_held(&storage, &links, LibraryTitleKind::Series, id, title).await
}

/// `GET /api/artists/{id}/plex-link` — where an artist with an album on disk
/// opens in Plex.
#[utoipa::path(
    get,
    path = "/api/artists/{id}/plex-link",
    tag = "music",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "Where it opens, or why it does not", body = PlexLinkView),
        (status = 404, description = "No such artist, or nothing by them on disk"),
        (status = 502, description = "Plex failure")
    ),
    security(("api_key" = []))
)]
pub async fn artist_plex_link(
    State(storage): State<Storage>,
    State(links): State<Arc<dyn PlexLinks>>,
    Path(id): Path<i64>,
) -> Result<Response, CiderError> {
    let title = PlexTitle::Artist(id);
    link_of_held(&storage, &links, LibraryTitleKind::Artist, id, title).await
}

/// `GET /api/albums/{id}/plex-link` — where an album with a track on disk
/// opens in Plex.
#[utoipa::path(
    get,
    path = "/api/albums/{id}/plex-link",
    tag = "music",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Where it opens, or why it does not", body = PlexLinkView),
        (status = 404, description = "No such album, or no track of it on disk"),
        (status = 502, description = "Plex failure")
    ),
    security(("api_key" = []))
)]
pub async fn album_plex_link(
    State(storage): State<Storage>,
    State(links): State<Arc<dyn PlexLinks>>,
    Path(id): Path<i64>,
) -> Result<Response, CiderError> {
    let title = PlexTitle::Album(id);
    link_of_held(&storage, &links, LibraryTitleKind::Album, id, title).await
}

/// `GET /api/request/browse/movies/{tmdb_id}/plex-link` — where a movie on
/// disk opens in Plex.
#[utoipa::path(
    get,
    path = "/api/request/browse/movies/{tmdb_id}/plex-link",
    tag = "request-portal",
    params(("tmdb_id" = u32, Path, description = "TMDB movie id")),
    responses(
        (status = 200, description = "Where it opens, or why it does not", body = PlexLinkView),
        (status = 401, description = "No active request session"),
        (status = 404, description = "Nothing of it on disk"),
        (status = 502, description = "Plex failure")
    )
)]
pub async fn browse_movie_plex_link(
    State(storage): State<Storage>,
    State(links): State<Arc<dyn PlexLinks>>,
    Path(tmdb_id): Path<u32>,
) -> Result<Response, CiderError> {
    let tmdb_id = TmdbId::try_from(tmdb_id).map_err(|e| CiderError::BadRequest(e.to_string()))?;
    let movie = storage
        .movies()
        .by_tmdb_id(tmdb_id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let title = PlexTitle::Movie(tmdb_id);
    link_of_held(&storage, &links, LibraryTitleKind::Movie, movie.id, title).await
}

/// `GET /api/request/browse/series/{tvdb_id}/plex-link` — where a series with
/// an episode on disk opens in Plex.
#[utoipa::path(
    get,
    path = "/api/request/browse/series/{tvdb_id}/plex-link",
    tag = "request-portal",
    params(("tvdb_id" = u32, Path, description = "TVDB series id")),
    responses(
        (status = 200, description = "Where it opens, or why it does not", body = PlexLinkView),
        (status = 401, description = "No active request session"),
        (status = 404, description = "No regular episode of it on disk"),
        (status = 502, description = "Plex failure")
    )
)]
pub async fn browse_series_plex_link(
    State(storage): State<Storage>,
    State(links): State<Arc<dyn PlexLinks>>,
    Path(tvdb_id): Path<u32>,
) -> Result<Response, CiderError> {
    let tvdb_id = TvdbId::try_from(tvdb_id).map_err(|e| CiderError::BadRequest(e.to_string()))?;
    let series = storage
        .series()
        .by_tvdb_id(tvdb_id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let title = PlexTitle::Series(tvdb_id);
    link_of_held(&storage, &links, LibraryTitleKind::Series, series.id, title).await
}

async fn link_of_held(
    storage: &Storage,
    links: &Arc<dyn PlexLinks>,
    kind: LibraryTitleKind,
    id: i64,
    title: PlexTitle,
) -> Result<Response, CiderError> {
    let held = storage.library_titles().held(kind, &[id]).await?;
    if !held.contains(&id) {
        return Err(CiderError::NotFound);
    }
    match links.link(title).await {
        Ok(view) => Ok(Json(view).into_response()),
        Err(PlexLinkError::Plex(cause)) => {
            Ok(ThirdPartyFailure::of_service(PLEX, cause).into_response())
        }
        Err(PlexLinkError::Storage(err)) => Err(err.into()),
    }
}
