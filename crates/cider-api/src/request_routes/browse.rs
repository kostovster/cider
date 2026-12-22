//! `/api/request/browse/*` — the request-portal discovery surface.
//!
//! A signed-in Plex user browses the metadata catalogue to find something to
//! request: movie / series search, default discovery (trending) when no query is
//! given, and a per-title detail view (a series detail carries its season list).
//!
//! ## Why a dedicated [`BrowseProvider`] port
//!
//! The catalogue lives in `cider-metadata`, an adapter crate `cider-api` may not
//! name (`xtask deps:check`). So the surface depends on this trait.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_common::rfc3339;
use cider_core::{
    GrabTargetKind, MovieCandidate, MovieDetail, ReleaseDates, RequestTarget,
    SPECIALS_SEASON_NUMBER, SeriesCandidate, SeriesDetail, SeriesFull, SeriesStatus, TmdbId,
    TvdbId,
};
use cider_requests::{Eligibility, Standing};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::ops::PORTAL_DISABLED;
use super::progress::{EpisodesReadyView, WaitingForReleaseLine};
use crate::library_state;
use crate::ws::EventHub;

/// Failure modes the [`BrowseProvider`] surfaces, mapped to HTTP by
/// [`From<BrowseError>`](CiderError).
#[derive(Debug, thiserror::Error)]
pub enum BrowseError {
    /// No such title (an unknown id / empty external-id lookup). → 404.
    #[error("not found")]
    NotFound,
    /// This media type has no metadata provider configured, so browse for it is
    /// disabled. → 503 carrying a constant operator sentence saying what has to
    /// be configured before the surface serves.
    #[error("{0}")]
    Unconfigured(&'static str),
    /// The metadata provider failed (auth / transport / rate-limit / shape). →
    /// 502.
    #[error("metadata provider failure: {0}")]
    Upstream(String),
}

impl From<BrowseError> for CiderError {
    fn from(err: BrowseError) -> Self {
        match err {
            BrowseError::NotFound => Self::NotFound,
            BrowseError::Unconfigured(detail) => Self::Unavailable(detail),
            BrowseError::Upstream(detail) => Self::Upstream(detail),
        }
    }
}

/// A series search or discovery candidate with its TVDB id, the request key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSeries {
    pub candidate: SeriesCandidate,
    pub tvdb_id: TvdbId,
}

/// The metadata-discovery operations the browse routes drive.
///
/// Methods take and return only types this crate may name.
/// Library-state flags are computed in the handler, not here.
#[async_trait]
pub trait BrowseProvider: Send + Sync {
    /// Search movies matching `query`.
    ///
    /// # Errors
    /// Returns [`BrowseError`] on a provider failure.
    async fn search_movies(&self, query: &str) -> Result<Vec<MovieCandidate>, BrowseError>;

    /// The trending-movie default-discovery list (cached ~1 h in the impl).
    ///
    /// # Errors
    /// Returns [`BrowseError`] on a provider failure.
    async fn trending_movies(&self) -> Result<Vec<MovieCandidate>, BrowseError>;

    /// Fetch the full movie record for a TMDB id.
    ///
    /// # Errors
    /// Returns [`BrowseError::NotFound`] when the id is unknown, or
    /// [`BrowseError::Upstream`] on a provider failure.
    async fn get_movie(&self, tmdb_id: TmdbId) -> Result<MovieDetail, BrowseError>;

    /// Search series matching `query`; one with no TVDB id is left out.
    ///
    /// # Errors
    /// Returns [`BrowseError`] on a provider failure.
    async fn search_series(&self, query: &str) -> Result<Vec<ResolvedSeries>, BrowseError>;

    /// The trending-series default-discovery list, resolved to TVDB ids at
    /// cache-build time (entries with no TVDB cross-reference are dropped).
    ///
    /// # Errors
    /// Returns [`BrowseError`] on a provider failure.
    async fn trending_series(&self) -> Result<Vec<ResolvedSeries>, BrowseError>;

    /// Fetch the full series record (structural detail + episodes) for a TVDB id.
    ///
    /// # Errors
    /// Returns [`BrowseError::NotFound`] when the id is unknown, or
    /// [`BrowseError::Upstream`] on a provider failure.
    async fn get_series(&self, tvdb_id: TvdbId) -> Result<SeriesFull, BrowseError>;
}

fn require_browse(
    provider: Option<&Arc<dyn BrowseProvider>>,
) -> Result<&Arc<dyn BrowseProvider>, CiderError> {
    provider.ok_or(CiderError::Unavailable(PORTAL_DISABLED))
}

/// The canonical, title-scoped media state, in precedence order. One
/// value per title, derived identically for every user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaState {
    /// Everything monitored is imported (movie file; every episode has a file).
    Have,
    /// Some but not all imported (a series with some episode files).
    Partial,
    /// An open grab of this title's library row has its download in flight.
    Downloading,
    /// An active (pending / approved) request by ANY user covers it.
    Requested,
    /// Tracked-and-monitored in the library with no file yet, no active request,
    /// and not downloading (a "wanted" title). NOT requestable — a re-request is
    /// also rejected server-side (defense in depth).
    InLibrary,
    /// None of the above — requestable.
    Missing,
}

impl From<Standing> for MediaState {
    fn from(standing: Standing) -> Self {
        match standing {
            Standing::Have => Self::Have,
            Standing::Partial => Self::Partial,
            Standing::Downloading => Self::Downloading,
            Standing::Requested => Self::Requested,
            Standing::InLibrary => Self::InLibrary,
            Standing::Missing => Self::Missing,
        }
    }
}

/// The library-state a browse card / detail carries: the canonical `MediaState`
/// plus the two per-caller booleans the UI needs for wording and affordances.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LibraryFlags {
    /// The canonical title-scoped state (global — identical for every user).
    pub state: MediaState,
    /// Whether the library row is monitored (`false` when the title has no
    /// library row).
    pub monitored: bool,
    /// Whether the AUTHENTICATED caller (not just anyone) has an active request
    /// for this title — for wording like "you requested this".
    pub requested_by_me: bool,
    /// Whether the Request affordance should render for this title: `true` in the
    /// `missing` state (whole-title request), and for a `partial` series (its
    /// still-unrequested seasons remain requestable via the per-season selector).
    pub requestable: bool,
    /// The highest completion fraction, in `0.0..=1.0`, of the in-flight
    /// downloads (queued, downloading, paused or relocating) of the open grabs
    /// of this title's library row, whatever the title's `state`; absent when
    /// none is in flight.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_progress: Option<f32>,
    /// How many of a series' regular episodes can be watched; `null` for a
    /// movie and for a series the library does not hold.
    #[schema(required = true)]
    pub episodes: Option<EpisodesReadyView>,
}

impl LibraryFlags {
    fn of(eligibility: &Eligibility, request_user_id: i64) -> Self {
        Self {
            state: eligibility.standing().into(),
            monitored: eligibility.monitored(),
            requested_by_me: eligibility.requested_by(request_user_id),
            requestable: eligibility.admits_title(),
            download_progress: eligibility.download_progress(),
            episodes: eligibility.episodes().map(EpisodesReadyView::from),
        }
    }
}

/// One season's request-gating state on a series detail.
///
/// A season is selectable in the per-season request selector only when it is
/// `requestable`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SeasonRequestState {
    /// The season number (`0` is the specials season).
    pub number: u16,
    /// The season's episodes the metadata provider lists.
    pub episode_count: usize,
    /// How many of the season's episodes can be watched; `null` for a season
    /// the library does not hold.
    #[schema(required = true)]
    pub episodes: Option<EpisodesReadyView>,
    /// Whether an active request (any user) already covers this season.
    pub requested: bool,
    /// Whether the library still wants an episode of this season: one
    /// monitored with no file, aired or not.
    pub wanted: bool,
    /// Whether a request may ask for this season: the series takes requests,
    /// and the season is neither `requested`, `wanted` nor ready whole.
    pub requestable: bool,
}

/// A movie browse card: the search / discovery row plus the caller's library
/// state for it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MovieCardView {
    /// TMDB identifier (the request / add key).
    pub tmdb_id: u32,
    /// Display title.
    pub title: String,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Short synopsis, when present.
    pub overview: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// Library-state flags for the caller.
    #[serde(flatten)]
    pub flags: LibraryFlags,
}

/// The full movie browse detail plus the caller's library state.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MovieBrowseDetailView {
    /// TMDB identifier (the request / add key).
    pub tmdb_id: u32,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Runtime in whole minutes, when known.
    pub runtime_minutes: Option<u16>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// Genre names.
    pub genres: Vec<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<String>,
    /// YouTube trailer key, when the provider surfaces one.
    pub trailer_key: Option<String>,
    /// Top cast member names, in billing order.
    pub cast: Vec<String>,
    /// Region content rating (e.g. `R`), when known.
    pub certification: Option<String>,
    /// Since when the movie is out in cinemas alone, its cinema date
    /// (RFC3339); `null` otherwise, and in the states `have` and `downloading`.
    #[schema(required = true)]
    pub only_in_cinemas_since: Option<String>,
    /// The movie's next release still ahead; `null` when all its known releases
    /// are out, and in the states `have` and `downloading`.
    #[schema(required = true)]
    pub next_release: Option<WaitingForReleaseLine>,
    /// Library-state flags for the caller.
    #[serde(flatten)]
    pub flags: LibraryFlags,
}

/// A series browse card: the search / discovery row plus the caller's library
/// state.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SeriesCardView {
    /// TVDB identifier (the request / add key).
    pub tvdb_id: u32,
    /// TMDB identifier, when known.
    pub tmdb_id: Option<u32>,
    /// Display title.
    pub title: String,
    /// First-air year, when known.
    pub year: Option<u16>,
    /// Short synopsis, when present.
    pub overview: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// Library-state flags for the caller.
    #[serde(flatten)]
    pub flags: LibraryFlags,
}

/// The full series browse detail INCLUDING its season-number list, plus the
/// caller's library state.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SeriesBrowseDetailView {
    /// TVDB identifier (the request / add key).
    pub tvdb_id: u32,
    /// TMDB identifier, when known.
    pub tmdb_id: Option<u32>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// First-air year, when known.
    pub year: Option<u16>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// Genre names.
    pub genres: Vec<String>,
    /// Originating network, when known.
    pub network: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<String>,
    /// The per-season request-gating states, ascending by season number
    /// (`0` is the specials season). Drives the request selector: a season
    /// that is not `requestable` renders disabled.
    pub season_states: Vec<SeasonRequestState>,
    /// Whether a request may ask for the whole series: the series takes
    /// requests and nothing covers one of its regular seasons, listed here or
    /// not.
    pub whole_series_requestable: bool,
    /// YouTube trailer key, when the provider surfaces one.
    pub trailer_key: Option<String>,
    /// Top cast member names, in billing order.
    pub cast: Vec<String>,
    /// Region content rating, when known.
    pub certification: Option<String>,
    /// Broadcast lifecycle: `continuing` | `ended` | `upcoming`.
    pub status: String,
    /// Number of regular seasons — the `season_states` list minus the specials
    /// season.
    pub season_count: u16,
    /// Episode count across the regular seasons (specials excluded).
    pub episode_count: u16,
    /// Library-state flags for the caller.
    #[serde(flatten)]
    pub flags: LibraryFlags,
}

/// Query parameters for the browse list endpoints: an optional free-text query.
/// Absent or empty `q` selects default discovery (trending).
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BrowseQuery {
    /// Free-text search. Absent or empty selects default discovery.
    #[serde(default)]
    pub q: Option<String>,
}

// Search is uncached and each distinct term is a fresh upstream round-trip, so an unbounded term lets a signed-in user drive arbitrarily long queries against the provider on the operator's rate budget.
const MAX_QUERY_LEN: usize = 256;

impl BrowseQuery {
    fn term(&self) -> Result<Option<&str>, CiderError> {
        let Some(term) = self.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if term.chars().count() > MAX_QUERY_LEN {
            return Err(CiderError::BadRequest(format!(
                "search query too long (max {MAX_QUERY_LEN} characters)"
            )));
        }
        Ok(Some(term))
    }
}

/// `GET /api/request/browse/movies?q=` — movie search, or trending discovery
/// when `q` is absent / empty.
#[utoipa::path(
    get,
    path = "/api/request/browse/movies",
    tag = "request-portal",
    params(BrowseQuery),
    responses(
        (status = 200, description = "Movie browse cards", body = [MovieCardView]),
        (status = 401, description = "No active request session"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Browse disabled: no metadata provider configured")
    )
)]
pub async fn browse_movies(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(provider): State<Option<Arc<dyn BrowseProvider>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    query: AppQuery<BrowseQuery>,
) -> Result<Json<Vec<MovieCardView>>, CiderError> {
    let query = query.into_inner();
    let provider = require_browse(provider.as_ref())?;
    let candidates = match query.term()? {
        Some(term) => provider.search_movies(term).await,
        None => provider.trending_movies().await,
    }?;

    let downloading = library_state::downloading_now(&storage, &hub).await?;
    let mut cards = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let flags = LibraryFlags::of(
            &read_eligibility(
                &storage,
                RequestTarget::Movie {
                    tmdb_id: candidate.tmdb_id,
                },
                &downloading,
            )
            .await?,
            session.user_id,
        );
        cards.push(MovieCardView {
            tmdb_id: candidate.tmdb_id.get(),
            title: candidate.title,
            year: candidate.year,
            overview: candidate.overview,
            poster_url: candidate.poster_url.map(|u| u.to_string()),
            flags,
        });
    }
    Ok(Json(cards))
}

/// `GET /api/request/browse/series?q=` — series search, or trending discovery
/// when `q` is absent / empty.
#[utoipa::path(
    get,
    path = "/api/request/browse/series",
    tag = "request-portal",
    params(BrowseQuery),
    responses(
        (status = 200, description = "Series browse cards", body = [SeriesCardView]),
        (status = 401, description = "No active request session"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Browse disabled: no metadata provider configured")
    )
)]
pub async fn browse_series(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(provider): State<Option<Arc<dyn BrowseProvider>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    query: AppQuery<BrowseQuery>,
) -> Result<Json<Vec<SeriesCardView>>, CiderError> {
    let query = query.into_inner();
    let provider = require_browse(provider.as_ref())?;
    let candidates = match query.term()? {
        Some(term) => provider.search_series(term).await,
        None => provider.trending_series().await,
    }?;

    let downloading = library_state::downloading_now(&storage, &hub).await?;
    let mut cards = Vec::with_capacity(candidates.len());
    for ResolvedSeries { candidate, tvdb_id } in candidates {
        let flags = LibraryFlags::of(
            &read_eligibility(&storage, series_target(tvdb_id), &downloading).await?,
            session.user_id,
        );
        cards.push(SeriesCardView {
            tvdb_id: tvdb_id.get(),
            tmdb_id: candidate.tmdb_id.map(TmdbId::get),
            title: candidate.title,
            year: candidate.year,
            overview: candidate.overview,
            poster_url: candidate.poster_url.map(|u| u.to_string()),
            flags,
        });
    }
    Ok(Json(cards))
}

/// `GET /api/request/browse/movies/{tmdb_id}` — full movie detail.
#[utoipa::path(
    get,
    path = "/api/request/browse/movies/{tmdb_id}",
    tag = "request-portal",
    params(("tmdb_id" = u32, Path, description = "TMDB movie id")),
    responses(
        (status = 200, description = "Movie browse detail", body = MovieBrowseDetailView),
        (status = 401, description = "No active request session"),
        (status = 404, description = "No such movie"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Browse disabled: no metadata provider configured")
    )
)]
pub async fn browse_movie_detail(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(provider): State<Option<Arc<dyn BrowseProvider>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    Path(tmdb_id): Path<u32>,
) -> Result<Json<MovieBrowseDetailView>, CiderError> {
    let provider = require_browse(provider.as_ref())?;
    let tmdb_id = TmdbId::try_from(tmdb_id).map_err(|e| CiderError::BadRequest(e.to_string()))?;
    let detail = provider.get_movie(tmdb_id).await?;
    let downloading = library_state::downloading_now(&storage, &hub).await?;
    let flags = LibraryFlags::of(
        &read_eligibility(&storage, RequestTarget::Movie { tmdb_id }, &downloading).await?,
        session.user_id,
    );
    Ok(Json(movie_detail_view(
        tmdb_id,
        detail,
        flags,
        Timestamp::now(),
    )))
}

/// `GET /api/request/browse/series/{tvdb_id}` — full series detail with its
/// season list.
#[utoipa::path(
    get,
    path = "/api/request/browse/series/{tvdb_id}",
    tag = "request-portal",
    params(("tvdb_id" = u32, Path, description = "TVDB series id")),
    responses(
        (status = 200, description = "Series browse detail with seasons", body = SeriesBrowseDetailView),
        (status = 401, description = "No active request session"),
        (status = 404, description = "No such series"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Browse disabled: no metadata provider configured")
    )
)]
pub async fn browse_series_detail(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(provider): State<Option<Arc<dyn BrowseProvider>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    Path(tvdb_id): Path<u32>,
) -> Result<Json<SeriesBrowseDetailView>, CiderError> {
    let provider = require_browse(provider.as_ref())?;
    let tvdb_id = TvdbId::try_from(tvdb_id).map_err(|e| CiderError::BadRequest(e.to_string()))?;
    let full = provider.get_series(tvdb_id).await?;
    let downloading = library_state::downloading_now(&storage, &hub).await?;
    let eligibility = read_eligibility(&storage, series_target(tvdb_id), &downloading).await?;
    Ok(Json(series_detail_view(
        tvdb_id,
        full,
        &eligibility,
        session.user_id,
    )))
}

// The series lookup keys on the TVDB id alone, so the cross-reference is left
// out here as in the read.
const fn series_target(tvdb_id: TvdbId) -> RequestTarget {
    RequestTarget::Series {
        tvdb_id,
        tmdb_id: None,
    }
}

async fn read_eligibility(
    storage: &cider_storage::Storage,
    target: RequestTarget,
    downloading: &HashMap<(GrabTargetKind, i64), f32>,
) -> Result<Eligibility, CiderError> {
    Eligibility::read(storage, target, downloading, Timestamp::now())
        .await
        .map_err(CiderError::from)
}

fn season_states(
    eligibility: &Eligibility,
    seasons: &BTreeMap<u16, usize>,
) -> Vec<SeasonRequestState> {
    seasons
        .iter()
        .map(|(&number, &episode_count)| {
            let coverage = eligibility.season(number);
            SeasonRequestState {
                number,
                episode_count,
                episodes: eligibility
                    .season_episodes(number)
                    .map(EpisodesReadyView::from),
                requested: coverage.requested,
                wanted: coverage.wanted,
                requestable: eligibility.admits_season(number),
            }
        })
        .collect()
}

fn next_release(dates: ReleaseDates, now: Timestamp) -> Option<WaitingForReleaseLine> {
    if dates.days().next().is_none() {
        return Some(WaitingForReleaseLine {
            release: None,
            on: None,
        });
    }
    dates.next_after(now).map(|next| WaitingForReleaseLine {
        release: Some(next.release.into()),
        on: Some(rfc3339::print(next.at)),
    })
}

fn movie_detail_view(
    tmdb_id: TmdbId,
    detail: MovieDetail,
    flags: LibraryFlags,
    now: Timestamp,
) -> MovieBrowseDetailView {
    let awaited = (!matches!(flags.state, MediaState::Have | MediaState::Downloading))
        .then(|| detail.release_dates());
    MovieBrowseDetailView {
        only_in_cinemas_since: awaited
            .and_then(|dates| dates.only_in_cinemas_since(now))
            .map(rfc3339::print),
        next_release: awaited.and_then(|dates| next_release(dates, now)),
        tmdb_id: tmdb_id.get(),
        title: detail.title,
        original_title: detail.original_title,
        year: detail.year,
        runtime_minutes: detail.runtime_minutes,
        overview: detail.overview,
        genres: detail.genres,
        poster_url: detail.poster_url.map(|u| u.to_string()),
        backdrop_url: detail.backdrop_url.map(|u| u.to_string()),
        trailer_key: detail.trailer_key,
        cast: detail.cast,
        certification: detail.certification,
        flags,
    }
}

fn series_detail_view(
    tvdb_id: TvdbId,
    full: SeriesFull,
    eligibility: &Eligibility,
    request_user_id: i64,
) -> SeriesBrowseDetailView {
    let season_states = season_states(eligibility, &season_episode_counts(&full));
    let season_count = u16::try_from(
        season_states
            .iter()
            .filter(|season| season.number != SPECIALS_SEASON_NUMBER)
            .count(),
    )
    .unwrap_or(u16::MAX);
    let episode_count = u16::try_from(
        full.episodes
            .iter()
            .filter(|episode| episode.season_number != SPECIALS_SEASON_NUMBER)
            .count(),
    )
    .unwrap_or(u16::MAX);
    let SeriesDetail {
        title,
        original_title,
        year,
        status,
        overview,
        tmdb_id,
        genres,
        network,
        poster_url,
        backdrop_url,
        trailer_key,
        cast,
        certification,
        ..
    } = full.detail;
    SeriesBrowseDetailView {
        tvdb_id: tvdb_id.get(),
        tmdb_id: tmdb_id.map(TmdbId::get),
        title,
        original_title,
        year,
        overview,
        genres,
        network,
        poster_url: poster_url.map(|u| u.to_string()),
        backdrop_url: backdrop_url.map(|u| u.to_string()),
        season_states,
        whole_series_requestable: eligibility.admits(None),
        trailer_key,
        cast,
        certification,
        status: series_status_str(status),
        season_count,
        episode_count,
        flags: LibraryFlags::of(eligibility, request_user_id),
    }
}

fn series_status_str(status: SeriesStatus) -> String {
    match status {
        SeriesStatus::Continuing => "continuing",
        SeriesStatus::Ended => "ended",
        SeriesStatus::Upcoming => "upcoming",
    }
    .to_owned()
}

fn season_episode_counts(full: &SeriesFull) -> BTreeMap<u16, usize> {
    full.season_numbers()
        .into_iter()
        .map(|number| {
            let episodes = full
                .episodes
                .iter()
                .filter(|episode| episode.season_number == number)
                .count();
            (number, episodes)
        })
        .collect()
}

#[cfg(test)]
mod test {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        clippy::too_many_lines
    )]
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use cider_common::error::CiderError;
    use cider_common::rfc3339;
    use cider_core::{
        GrabStatus, GrabTargetKind, MediaType, MovieDetail, ProfileLanguage, QualityProfile,
        QualityTier, RequestTarget, Role, SeasonPartial, SeriesStatus, TmdbId, TvdbId,
    };
    use cider_search::{QueueItemView, QueueStateView};
    use cider_storage::test_util::{TestStorage, at, seed_title, storage};
    use cider_storage::{
        GrabTarget, GrabbedBy, NewEpisode, NewGrab, NewMovie, NewQualityProfile, NewRequest,
        NewRootFolder, NewSeason, NewSeries, Storage,
    };
    use jiff::{SignedDuration, Timestamp};
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::acquisition_routes::view::AwaitedReleaseView;
    use crate::client_queues::ClientQueue;
    use crate::request_routes::test_harness::{
        PORTAL_SENTENCE, SESSION_COOKIE, cookie, router_with_portal, seed_library_movie,
        seed_session, seed_user, seed_user_session,
    };
    use crate::router::test_harness::deps;
    use crate::router::{RouterDeps, build_router};
    use crate::ws::EventHub;

    use super::{
        EpisodesReadyView, LibraryFlags, MediaState, SeasonRequestState, movie_detail_view,
        read_eligibility, season_states, series_target,
    };

    const USER: i64 = 1;

    fn no_downloads() -> HashMap<(GrabTargetKind, i64), f32> {
        HashMap::new()
    }

    async fn movie_flags(
        storage: &Storage,
        request_user_id: i64,
        tmdb_id: TmdbId,
        downloading: &HashMap<(GrabTargetKind, i64), f32>,
    ) -> Result<LibraryFlags, CiderError> {
        let eligibility =
            read_eligibility(storage, RequestTarget::Movie { tmdb_id }, downloading).await?;
        Ok(LibraryFlags::of(&eligibility, request_user_id))
    }

    async fn series_flags(
        storage: &Storage,
        request_user_id: i64,
        tvdb_id: TvdbId,
        downloading: &HashMap<(GrabTargetKind, i64), f32>,
    ) -> Result<LibraryFlags, CiderError> {
        let eligibility = read_eligibility(storage, series_target(tvdb_id), downloading).await?;
        Ok(LibraryFlags::of(&eligibility, request_user_id))
    }

    async fn series_season_states(
        storage: &Storage,
        tvdb_id: TvdbId,
        seasons: &BTreeMap<u16, usize>,
    ) -> Result<Vec<SeasonRequestState>, CiderError> {
        let eligibility =
            read_eligibility(storage, series_target(tvdb_id), &no_downloads()).await?;
        Ok(season_states(&eligibility, seasons))
    }

    async fn open_grab(storage: &Storage, handle: &str, movie_id: i64) {
        let target = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie_id,
        };
        seed_title(storage, target).await;
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: format!("release-{handle}"),
                title: format!("Release.{handle}.1080p"),
                indexer: None,
                download_client: 1,
                external_id: Some(handle.to_owned()),
                target: None,
                media_target: Some(target),
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: 2,
            })
            .await
            .expect("grab");
    }

    fn queue_item(id: &str, state: QueueStateView, movie_id: i64) -> QueueItemView {
        QueueItemView {
            id: id.to_owned(),
            client_id: 1,
            name: id.to_owned(),
            client: "qbittorrent".to_owned(),
            category: "movies".to_owned(),
            progress: 0.4,
            state,
            size_bytes: 1000,
            downloaded_bytes: 400,
            speed_bytes_per_sec: 0,
            eta_secs: None,
            save_path: "/dl".to_owned(),
            movie_id: Some(movie_id),
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }
    }

    async fn user(storage: &Storage, name: &str) -> i64 {
        storage
            .users()
            .create(name, "!seed", Role::User, 1)
            .await
            .expect("create user")
            .id
    }

    async fn movie_root_and_profile(storage: &Storage) -> (i64, i64) {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("movie root");
        let profile = storage
            .quality_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|p| p.profile.media_type == MediaType::Movies)
            .expect("seeded movie profile");
        (root.id, profile.id)
    }

    async fn seed_movie(storage: &Storage, tmdb: TmdbId, with_file: bool) -> i64 {
        let (root_folder_id, quality_profile_id) = movie_root_and_profile(storage).await;
        let movie = storage
            .movies()
            .create(&NewMovie {
                tmdb_id: tmdb,
                imdb_id: None,
                title: "Fixture".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2024),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id,
                quality_profile_id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at(1),
            })
            .await
            .expect("movie");
        if with_file {
            storage
                .movie_files()
                .insert(&cider_storage::test_util::movie_file(
                    movie.id,
                    "/data/movies/fixture.mkv".to_owned(),
                    8_000_000_000,
                    QualityTier::BluRay1080p,
                    at(2),
                ))
                .await
                .expect("movie file");
        }
        movie.id
    }

    async fn seed_series(storage: &Storage, tvdb: TvdbId, episode_files: &[bool]) -> i64 {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("tv root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "TV".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("tv profile");
        let series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: tvdb,
                tmdb_id: None,
                imdb_id: None,
                title: "Fixture".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2024),
                status: SeriesStatus::Continuing,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        for (index, has_file) in episode_files.iter().enumerate() {
            let number = u16::try_from(index + 1).expect("episode number");
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: Some(number),
                    title: None,
                    aired_at: Some(at(100 + i64::from(number))),
                    monitored: true,
                })
                .await
                .expect("episode");
            if *has_file {
                let file = storage
                    .episode_files()
                    .create(&cider_storage::test_util::episode_file(
                        format!("/data/tv/s01e{number:02}.mkv"),
                        8_000_000_000,
                        Some(QualityTier::WebDl1080p),
                        None,
                        at(200),
                    ))
                    .await
                    .expect("episode file");
                storage
                    .episode_files()
                    .attach(file.id, &[episode.id])
                    .await
                    .expect("attach");
            }
        }
        series.id
    }

    async fn request_movie(storage: &Storage, requester_id: i64, tmdb: TmdbId) {
        storage
            .requests()
            .create(&NewRequest {
                requester_id,
                target: RequestTarget::Movie { tmdb_id: tmdb },
                target_title: "Fixture".to_owned(),
                target_year: None,
                target_poster_url: None,
                partial: None,
                created_at: 100,
            })
            .await
            .expect("movie request");
    }

    async fn request_series(
        storage: &Storage,
        requester_id: i64,
        tvdb: TvdbId,
        partial: Option<SeasonPartial>,
    ) {
        storage
            .requests()
            .create(&NewRequest {
                requester_id,
                target: RequestTarget::Series {
                    tvdb_id: tvdb,
                    tmdb_id: None,
                },
                target_title: "Fixture".to_owned(),
                target_year: None,
                target_poster_url: None,
                partial,
                created_at: 100,
            })
            .await
            .expect("series request");
    }

    #[tokio::test]
    async fn movie_with_an_imported_file_is_have() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
        seed_movie(&storage, tmdb, true).await;
        let flags = movie_flags(&storage, USER, tmdb, &no_downloads())
            .await
            .expect("flags");
        assert_eq!(MediaState::Have, flags.state, "an imported file means Have");
        assert!(!flags.requestable);
    }

    #[tokio::test]
    async fn movie_requested_by_the_caller_is_requested_by_me() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let user_a = user(&storage, "a").await;
        let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
        request_movie(&storage, user_a, tmdb).await;
        let flags = movie_flags(&storage, user_a, tmdb, &no_downloads())
            .await
            .expect("flags");
        assert_eq!(MediaState::Requested, flags.state);
        assert!(flags.requested_by_me);
    }

    #[tokio::test]
    async fn have_takes_precedence_over_a_live_download() {
        // An imported movie that also has a live queue item reads Have — the top
        // of the precedence order (have > … > downloading).
        let TestStorage { storage, dir: _dir } = storage().await;
        let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
        let movie_id = seed_movie(&storage, tmdb, true).await;
        let downloading = HashMap::from([((GrabTargetKind::Movie, movie_id), 0.5_f32)]);
        let flags = movie_flags(&storage, USER, tmdb, &downloading)
            .await
            .expect("flags");
        assert_eq!(MediaState::Have, flags.state);
        assert_eq!(
            Some(0.5_f32),
            flags.download_progress,
            "the live download fraction rides alongside even when Have wins",
        );
    }

    #[tokio::test]
    async fn movie_with_a_live_queue_item_reads_downloading() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
        let movie_id = seed_movie(&storage, tmdb, false).await;
        let downloading = HashMap::from([((GrabTargetKind::Movie, movie_id), 0.25_f32)]);
        let flags = movie_flags(&storage, USER, tmdb, &downloading)
            .await
            .expect("flags");
        assert_eq!(MediaState::Downloading, flags.state);
        assert!(!flags.requestable);
        assert_eq!(
            Some(0.25_f32),
            flags.download_progress,
            "a downloading movie carries its completion fraction",
        );
    }

    #[tokio::test]
    async fn series_absent_from_library_is_missing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let flags = series_flags(
            &storage,
            USER,
            TvdbId::try_from(1_u32).expect("tvdb"),
            &no_downloads(),
        )
        .await
        .expect("flags");
        assert_eq!(MediaState::Missing, flags.state);
        assert!(flags.requestable);
    }

    #[tokio::test]
    async fn series_with_every_episode_imported_is_have() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        seed_series(&storage, tvdb, &[true, true, true]).await;
        let flags = series_flags(&storage, USER, tvdb, &no_downloads())
            .await
            .expect("flags");
        assert_eq!(
            MediaState::Have,
            flags.state,
            "all episodes imported → Have"
        );
        assert!(!flags.requestable);
    }

    #[tokio::test]
    async fn a_series_holding_every_aired_regular_episode_reads_have() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        let series_id = seed_series(&storage, tvdb, &[true, true]).await;
        let season_one = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")[0]
            .id;
        storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: season_one,
                number: 3,
                absolute_number: Some(3),
                title: None,
                aired_at: Some(Timestamp::now() + SignedDuration::from_hours(24 * 7)),
                monitored: true,
            })
            .await
            .expect("unaired episode");
        let specials = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 0,
                monitored: false,
            })
            .await
            .expect("specials");
        storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: specials.id,
                number: 1,
                absolute_number: None,
                title: None,
                aired_at: Some(at(50)),
                monitored: false,
            })
            .await
            .expect("special");

        let flags = series_flags(&storage, USER, tvdb, &no_downloads())
            .await
            .expect("flags");

        assert_eq!(
            (MediaState::Have, false),
            (flags.state, flags.requestable),
            "an airing show holding every aired regular episode is in the library, Specials and next week's episode aside",
        );
    }

    #[tokio::test]
    async fn series_with_some_episodes_imported_is_partial_and_requestable() {
        // A series with some but not all episodes reads
        // Partial, not Have, and stays requestable for the missing content.
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        seed_series(&storage, tvdb, &[true, false, false]).await;
        let flags = series_flags(&storage, USER, tvdb, &no_downloads())
            .await
            .expect("flags");
        assert_eq!(MediaState::Partial, flags.state);
        assert!(
            flags.requestable,
            "a partial series stays requestable for its missing seasons",
        );
    }

    #[tokio::test]
    async fn series_in_library_without_a_file_is_not_have() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        seed_series(&storage, tvdb, &[false]).await;
        let flags = series_flags(&storage, USER, tvdb, &no_downloads())
            .await
            .expect("flags");
        assert_ne!(MediaState::Have, flags.state);
        assert_ne!(MediaState::Partial, flags.state, "no files → not partial");
        assert!(flags.monitored, "the row is monitored");
    }

    #[tokio::test]
    async fn partial_takes_precedence_over_downloading() {
        // A series with some files AND a live queue item reads Partial — partial
        // sits above downloading in the precedence order.
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        let series_id = seed_series(&storage, tvdb, &[true, false]).await;
        let downloading = HashMap::from([((GrabTargetKind::Series, series_id), 0.5_f32)]);
        let flags = series_flags(&storage, USER, tvdb, &downloading)
            .await
            .expect("flags");
        assert_eq!(MediaState::Partial, flags.state);
        assert_eq!(
            Some(0.5_f32),
            flags.download_progress,
            "a live download fraction rides alongside even when Partial wins",
        );
    }

    #[tokio::test]
    async fn season_states_say_what_is_ready_and_what_is_requested() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        let user_a = user(&storage, "a").await;
        // Season 1 fully downloaded (single episode with a file).
        seed_series(&storage, tvdb, &[true]).await;
        // Another user has an active request for season 2.
        request_series(
            &storage,
            user_a,
            tvdb,
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([2]),
            }),
        )
        .await;

        let states =
            series_season_states(&storage, tvdb, &BTreeMap::from([(1, 1), (2, 1), (3, 1)]))
                .await
                .expect("season states");
        assert_eq!(
            vec![(1, Some((1, 1)), false), (2, None, true), (3, None, false),],
            states
                .iter()
                .map(|season| (
                    season.number,
                    season
                        .episodes
                        .as_ref()
                        .map(|episodes| (episodes.ready, episodes.aired)),
                    season.requested,
                ))
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn a_partly_held_series_says_how_many_aired_episodes_are_ready() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        let series_id = seed_series(&storage, tvdb, &[true, false]).await;
        let season_id = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")[0]
            .id;
        let airs = at(Timestamp::now().as_second() + 3 * 86_400);
        storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id,
                number: 3,
                absolute_number: None,
                title: None,
                aired_at: Some(airs),
                monitored: true,
            })
            .await
            .expect("episode");

        let flags = series_flags(&storage, USER, tvdb, &no_downloads())
            .await
            .expect("flags");
        let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 3)]))
            .await
            .expect("season states");
        let expected = Some(EpisodesReadyView {
            ready: 1,
            aired: 2,
            next_airs_at: Some(rfc3339::print(airs)),
        });
        assert_eq!(
            (MediaState::Partial, expected.clone(), expected),
            (flags.state, flags.episodes, states[0].episodes.clone()),
            "the series and its one season",
        );
    }

    #[tokio::test]
    async fn a_whole_series_request_marks_every_season_requested() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        let user_a = user(&storage, "a").await;
        request_series(&storage, user_a, tvdb, None).await;
        let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 1), (2, 1)]))
            .await
            .expect("season states");
        assert!(
            states.iter().all(|s| s.requested),
            "a whole-series active request covers every season",
        );
    }

    #[tokio::test]
    async fn monitored_fileless_movie_is_in_library_and_not_requestable() {
        // A monitored-but-fileless movie with no active request reads
        // `in_library`, so the browse card hides the Request affordance — a
        // tracked/wanted title cannot be re-requested.
        let TestStorage { storage, dir: _dir } = storage().await;
        let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
        seed_movie(&storage, tmdb, false).await;
        let flags = movie_flags(&storage, USER, tmdb, &no_downloads())
            .await
            .expect("flags");
        assert_eq!(MediaState::InLibrary, flags.state);
        assert!(
            !flags.requestable,
            "a monitored, tracked title is not requestable",
        );
        assert!(flags.monitored);
    }

    #[tokio::test]
    async fn a_season_wanting_an_episode_is_not_selectable() {
        // Season 1's one episode is monitored with no file.
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        seed_series(&storage, tvdb, &[false]).await;

        let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 1), (2, 1)]))
            .await
            .expect("season states");
        assert_eq!(
            vec![(1, true, false, false), (2, false, false, true)],
            takes(&states),
            "season 1 is wanted and so taken; season 2, with no stored row, stays open",
        );
    }

    // Each season's number, `wanted`, `requested` and `requestable`.
    fn takes(states: &[SeasonRequestState]) -> Vec<(u16, bool, bool, bool)> {
        states
            .iter()
            .map(|season| {
                (
                    season.number,
                    season.wanted,
                    season.requested,
                    season.requestable,
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_monitored_season_with_nothing_wanted_is_selectable() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
        let series_id = seed_series(&storage, tvdb, &[false, false]).await;
        for episode in storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episodes")
        {
            storage
                .episodes()
                .set_monitored(episode.id, false)
                .await
                .expect("unmonitor episode");
        }

        let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 2)]))
            .await
            .expect("season states");

        assert_eq!(
            vec![(1, false, false, true)],
            takes(&states),
            "a season flagged on whose every episode is unmonitored wants nothing, so it stays open",
        );
    }

    async fn browse_get(app: &axum::Router, session_id: &str, uri: &str) -> (StatusCode, String) {
        let (cname, cvalue) = cookie(SESSION_COOKIE, session_id);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(cname, cvalue)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("browse response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8(bytes.to_vec()).expect("utf-8"))
    }

    #[tokio::test]
    async fn browse_movies_requires_a_session_cookie() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/request/browse/movies")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(
            StatusCode::UNAUTHORIZED,
            resp.status(),
            "browse without a session is 401",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movies_empty_query_hits_discovery() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        // No `q` → trending discovery; the fake returns the canned card.
        let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(body.contains("\"tmdb_id\":550"), "{body}");
        assert!(body.contains("\"title\":\"Fight Club\""), "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movies_search_query_returns_cards() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, body) = browse_get(&app, &session, "/api/request/browse/movies?q=fight").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(body.contains("\"tmdb_id\":550"), "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movies_over_long_query_is_400() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        // A 300-char query exceeds the 256 cap → 400, never reaching upstream.
        let long = "a".repeat(300);
        let (status, _body) = browse_get(
            &app,
            &session,
            &format!("/api/request/browse/movies?q={long}"),
        )
        .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "an over-long search query is rejected",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movie_card_flags_are_all_false_for_an_unknown_title() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(body.contains("\"state\":\"missing\""), "{body}");
        assert!(body.contains("\"monitored\":false"), "{body}");
        assert!(body.contains("\"requested_by_me\":false"), "{body}");
        assert!(body.contains("\"requestable\":true"), "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movie_card_flags_reflect_library_and_request_state() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        // Library row with an imported file → Have + monitored true.
        seed_library_movie(&storage, 550, true, true).await;
        // A pending request by THIS user → requested_by_me true.
        storage
            .requests()
            .create(&cider_storage::NewRequest {
                requester_id: uid,
                target: cider_core::RequestTarget::Movie {
                    tmdb_id: cider_core::TmdbId::try_from(550u32).expect("tmdb"),
                },
                target_title: "Fight Club".to_owned(),
                target_year: Some(1999),
                target_poster_url: None,
                partial: None,
                created_at: 1,
            })
            .await
            .expect("request");

        let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(body.contains("\"state\":\"have\""), "state: {body}");
        assert!(body.contains("\"monitored\":true"), "monitored: {body}");
        assert!(
            body.contains("\"requested_by_me\":true"),
            "requested_by_me: {body}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movie_requested_but_not_imported_is_not_available() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        // Library row present (added on approve) but NO imported file yet, plus
        // an active request by this user: the card must read requested, not
        // available.
        seed_library_movie(&storage, 550, true, false).await;
        storage
            .requests()
            .create(&cider_storage::NewRequest {
                requester_id: uid,
                target: cider_core::RequestTarget::Movie {
                    tmdb_id: cider_core::TmdbId::try_from(550u32).expect("tmdb"),
                },
                target_title: "Fight Club".to_owned(),
                target_year: Some(1999),
                target_poster_url: None,
                partial: None,
                created_at: 1,
            })
            .await
            .expect("request");

        let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(body.contains("\"state\":\"requested\""), "state: {body}");
        assert!(body.contains("\"monitored\":true"), "monitored: {body}");
        assert!(
            body.contains("\"requested_by_me\":true"),
            "requested_by_me: {body}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movie_requested_state_is_global_but_requested_by_me_is_scoped() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        // A DIFFERENT user's pending request makes the title read `requested`
        // for the caller too (global visibility), but `requested_by_me`
        // stays false — the caller is not the requester.
        let (_other_session, _other_csrf, other_id) = seed_user_session(&storage, 7).await;
        storage
            .requests()
            .create(&cider_storage::NewRequest {
                requester_id: other_id,
                target: cider_core::RequestTarget::Movie {
                    tmdb_id: cider_core::TmdbId::try_from(550u32).expect("tmdb"),
                },
                target_title: "Fight Club".to_owned(),
                target_year: Some(1999),
                target_poster_url: None,
                partial: None,
                created_at: 1,
            })
            .await
            .expect("other request");

        let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(
            body.contains("\"state\":\"requested\""),
            "another user's request makes the title read requested globally: {body}",
        );
        assert!(
            body.contains("\"requested_by_me\":false"),
            "another user's request must not set the caller's own flag: {body}",
        );
        assert!(
            body.contains("\"requestable\":false"),
            "a globally-requested title is not requestable: {body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movie_detail_returns_the_record() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, body) = browse_get(&app, &session, "/api/request/browse/movies/550").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(body.contains("\"tmdb_id\":550"), "{body}");
        assert!(body.contains("\"runtime_minutes\":139"), "{body}");
        assert!(body.contains("\"trailer_key\":\"dQw4w9WgXcQ\""), "{body}");
        assert!(body.contains("\"state\":\"missing\""), "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_movie_detail_says_since_when_a_movie_is_only_in_cinemas_and_what_comes_next() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let time = |text: &str| text.parse::<Timestamp>().expect("a fixed time");
        let now = time("2026-12-22T12:00:00Z");
        let day = |text: &str| Some(time(text));
        let released = |cinema, digital| MovieDetail {
            title: "Dune: Part Three".to_owned(),
            original_title: None,
            year: Some(2026),
            runtime_minutes: None,
            imdb_id: None,
            overview: None,
            genres: Vec::new(),
            in_cinemas_at: cinema,
            digital_release_at: digital,
            physical_release_at: None,
            poster_url: None,
            backdrop_url: None,
            language: None,
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        };
        let read = async |tmdb: u32, detail: MovieDetail| {
            let tmdb = TmdbId::try_from(tmdb).expect("tmdb id");
            let flags = movie_flags(&storage, USER, tmdb, &no_downloads())
                .await
                .expect("flags");
            let view = movie_detail_view(tmdb, detail, flags, now);
            (
                view.only_in_cinemas_since,
                view.next_release.map(|next| (next.release, next.on)),
            )
        };
        seed_movie(&storage, TmdbId::try_from(551_u32).expect("tmdb id"), true).await;
        let cinema = day("2026-12-18T00:00:00Z");
        let digital = day("2027-01-19T00:00:00Z");

        let answers = [
            read(550, released(cinema, digital)).await,
            read(550, released(day("2027-06-30T00:00:00Z"), None)).await,
            read(550, released(cinema, None)).await,
            read(550, released(None, None)).await,
            read(551, released(cinema, digital)).await,
        ];

        let served = |text: &str| Some(rfc3339::print(time(text)));
        let since = served("2026-12-18T00:00:00Z");
        assert_eq!(
            [
                (
                    since.clone(),
                    Some((
                        Some(AwaitedReleaseView::Digital),
                        served("2027-01-19T00:00:00Z"),
                    )),
                ),
                (
                    None,
                    Some((
                        Some(AwaitedReleaseView::Cinema),
                        served("2027-06-30T00:00:00Z"),
                    )),
                ),
                (since, None),
                (None, Some((None, None))),
                (None, None),
            ],
            answers,
            "a held movie says neither, and a movie with no date at all says that none is known",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_queue_item_whose_grab_closed_is_not_downloading_on_browse() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        let (app, _token) = build_router(RouterDeps {
            events: hub.clone(),
            ..deps(storage.clone())
        });
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let movie_id = seed_movie(&storage, TmdbId::try_from(550_u32).expect("tmdb"), false).await;
        open_grab(&storage, "h", movie_id).await;
        let grab = storage.grab_history().newest_id().await.expect("its id");
        storage
            .grab_history()
            .mark_imported(&[grab], 3)
            .await
            .expect("close the grab");
        hub.publish_client_queue(
            1,
            ClientQueue::answering(vec![queue_item("h", QueueStateView::Relocating, movie_id)]),
        );

        let (status, text) = browse_get(&app, &session, "/api/request/browse/movies/550").await;
        let body: serde_json::Value = serde_json::from_str(&text).expect("json body");

        // Only the library flags are compared; the provider's detail fields
        // (title, year, runtime, genres, cast and the rest) are not under test.
        let flags =
            ["state", "monitored", "requested_by_me", "requestable"].map(|key| body[key].clone());
        assert_eq!(
            (
                StatusCode::OK,
                [
                    serde_json::json!("in_library"),
                    serde_json::json!(true),
                    serde_json::json!(false),
                    serde_json::json!(false),
                ],
                None,
            ),
            (status, flags, body.get("download_progress")),
            "a queue item whose grab closed is not a download of the title: {text}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_series_empty_query_hits_discovery() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, body) = browse_get(&app, &session, "/api/request/browse/series").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        assert!(body.contains("\"tvdb_id\":81189"), "{body}");
        assert!(body.contains("\"title\":\"Breaking Bad\""), "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_series_detail_returns_seasons() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, body) = browse_get(&app, &session, "/api/request/browse/series/81189").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        // The fake's episode list spans seasons 0, 1, 2 → distinct ascending
        // per-season states with their episode counts; none held, requested or
        // wanted in this fixture (the series is not in the library), so every
        // one is requestable.
        assert!(
            body.contains(
                "\"season_states\":[{\"number\":0,\"episode_count\":1,\"episodes\":null,\"requested\":false,\"wanted\":false,\"requestable\":true},{\"number\":1,\"episode_count\":2,\"episodes\":null,\"requested\":false,\"wanted\":false,\"requestable\":true},{\"number\":2,\"episode_count\":1,\"episodes\":null,\"requested\":false,\"wanted\":false,\"requestable\":true}]"
            ),
            "season_states: {body}",
        );
        // The header counts leave the specials season out: seasons 1 and 2,
        // three episodes; the Specials row stays requestable above.
        assert!(body.contains("\"season_count\":2"), "season_count: {body}");
        assert!(body.contains("\"tvdb_id\":81189"), "{body}");
        assert!(body.contains("\"network\":\"AMC\""), "{body}");
        assert!(body.contains("\"trailer_key\":\"bbTrailerKey\""), "{body}");
        assert!(body.contains("\"episode_count\":3"), "{body}");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_series_offers_itself_whole_only_while_the_write_would_take_it() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let tvdb = TvdbId::try_from(81189_u32).expect("tvdb");
        let series_id = seed_series(&storage, tvdb, &[true, false]).await;
        storage
            .series()
            .set_series_monitored(series_id, false)
            .await
            .expect("unmonitor");
        let offers = async || {
            let (_status, text) =
                browse_get(&app, &session, "/api/request/browse/series/81189").await;
            let body: serde_json::Value = serde_json::from_str(&text).expect("a body");
            (
                body["whole_series_requestable"].clone(),
                body["season_states"][1]["requestable"].clone(),
            )
        };

        let before = offers().await;
        // A season the provider lists no more, or never did.
        request_series(
            &storage,
            uid,
            tvdb,
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([9]),
            }),
        )
        .await;

        assert_eq!(
            (
                (serde_json::json!(true), serde_json::json!(true)),
                (serde_json::json!(false), serde_json::json!(true)),
            ),
            (before, offers().await),
        );
        storage.close().await;
    }

    // Build a router whose browse port reports `tmdb`/`tvdb` absent, so a
    // detail fetch for them maps the port's `NotFound` to a `404`.
    async fn router_with_absent_browse() -> (axum::Router, Storage, TempDir) {
        let TestStorage { storage, dir } = storage().await;
        let browse =
            std::sync::Arc::new(crate::request_routes::test_fake::FakeBrowseProvider::new());
        browse.mark_movie_absent(770);
        browse.mark_series_absent(999);
        let (router, _token) = build_router(RouterDeps {
            browse: Some(browse),
            ..deps(storage.clone())
        });
        (router, storage, dir)
    }

    #[tokio::test]
    async fn browse_movie_detail_unknown_id_is_404() {
        let (app, storage, _dir) = router_with_absent_browse().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, _body) = browse_get(&app, &session, "/api/request/browse/movies/770").await;
        assert_eq!(
            StatusCode::NOT_FOUND,
            status,
            "an absent movie maps the port's NotFound to 404",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_series_detail_unknown_id_is_404() {
        let (app, storage, _dir) = router_with_absent_browse().await;
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, _body) = browse_get(&app, &session, "/api/request/browse/series/999").await;
        assert_eq!(
            StatusCode::NOT_FOUND,
            status,
            "an absent series maps the port's NotFound to 404",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_disabled_is_503() {
        // No browse provider wired → fail closed with a 503, mirroring the
        // request / movie / series surfaces' unconfigured posture.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (router, _token) = build_router(RouterDeps {
            browse: None,
            ..deps(storage.clone())
        });
        let uid = seed_user(&storage, "seed").await;
        let (session, _csrf) = seed_session(&storage, uid).await;
        let (status, text) = browse_get(&router, &session, "/api/request/browse/movies").await;
        let body: serde_json::Value = serde_json::from_str(&text).expect("json body");
        assert_eq!(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "code": "unavailable", "message": PORTAL_SENTENCE }),
            ),
            (status, body),
            "browse with no provider configured is 503 naming the setting",
        );
        storage.close().await;
    }
}
