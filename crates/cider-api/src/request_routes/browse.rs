//! `/api/request/browse/*` — the request-portal discovery surface.
//!
//! A signed-in account browses the metadata catalogue to find something to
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
use crate::library_state::InFlight;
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
    /// A movie with its file, or a series whose regular seasons hold a file for
    /// every episode that has aired.
    Have,
    /// A series whose regular seasons hold some of those files.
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

/// Where a title of a browse card or title page stands. All of it reads the
/// same for every caller but `requested_by_me`.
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
    ),
    security(("session_cookie" = []))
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

    let in_flight = InFlight::read(&storage, &hub).await?;
    let mut cards = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let flags = LibraryFlags::of(
            &read_eligibility(
                &storage,
                RequestTarget::Movie {
                    tmdb_id: candidate.tmdb_id,
                },
                in_flight.titles(),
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
    ),
    security(("session_cookie" = []))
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

    let in_flight = InFlight::read(&storage, &hub).await?;
    let mut cards = Vec::with_capacity(candidates.len());
    for ResolvedSeries { candidate, tvdb_id } in candidates {
        let flags = LibraryFlags::of(
            &read_eligibility(&storage, series_target(tvdb_id), in_flight.titles()).await?,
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
    ),
    security(("session_cookie" = []))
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
    let in_flight = InFlight::read(&storage, &hub).await?;
    let flags = LibraryFlags::of(
        &read_eligibility(
            &storage,
            RequestTarget::Movie { tmdb_id },
            in_flight.titles(),
        )
        .await?,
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
    ),
    security(("session_cookie" = []))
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
    let in_flight = InFlight::read(&storage, &hub).await?;
    let eligibility =
        read_eligibility(&storage, series_target(tvdb_id), in_flight.titles()).await?;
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
mod test;
