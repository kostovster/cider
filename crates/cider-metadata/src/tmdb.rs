//! TMDB (The Movie Database) adapter implementing [`MovieMetadataProviderCore`].
//!
//! `get_movie` results are cached in-process for [`TmdbConfig::cache_ttl`]
//! (default 24 h); every cache holds a bounded number of records. The API key is never logged.

use std::cmp::Reverse;
use std::fmt;
use std::mem;
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::config::SECRET_DISPLAY;
use cider_core::{
    CastMember, EpisodeDetail, ImdbId, MovieCandidate, MovieDetail, SeriesCandidate, SeriesDetail,
    SeriesExternalId, SeriesFull, SeriesStatus, Sex, TmdbId, TvdbId,
};
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::RetryPolicy;
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use jiff::tz::TimeZone;
use jiff::{Timestamp, civil};
use serde::Deserialize;
use url::Url;

use crate::cache::TtlCache;
use crate::provider_http::{self, Requester, Status, StatusTable};
use crate::util;
use crate::{Freshness, MetadataError, MovieMetadataProviderCore, SeriesMetadataProviderCore};

const PROVIDER_NAME: &str = "tmdb";

const DEFAULT_BASE_URL: &str = "https://api.themoviedb.org/3/";
const DEFAULT_IMAGE_BASE_URL: &str = "https://image.tmdb.org/t/p/";
const DEFAULT_REGION: &str = "US";
const DEFAULT_CACHE_TTL: Duration = Duration::from_hours(24);
const DEFAULT_TV_CACHE_TTL: Duration = Duration::from_hours(6);
const DEFAULT_TV_EPISODES_CACHE_TTL: Duration = Duration::from_hours(1);
// Default cache lifetime for the trending (movie + TV) discovery lists (1 hour), matching Seerr's hourly discovery refresh.
const DEFAULT_TRENDING_CACHE_TTL: Duration = Duration::from_hours(1);

const MOVIE_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(1_024) {
    Some(capacity) => capacity,
    None => unreachable!(),
};
const SERIES_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(256) {
    Some(capacity) => capacity,
    None => unreachable!(),
};

// TMDB allows ~50 req/s; we budget a 40-token burst replenished each second to stay clear of the cap.
const RATE_LIMIT_CAPACITY: NonZeroU32 = match NonZeroU32::new(40) {
    Some(cap) => cap,
    None => unreachable!(),
};
const RATE_LIMIT_REFILL: Duration = Duration::from_secs(1);

// A long series can use up a window's tokens. They go out in the order asked, so another reader's request then waits behind at most eight of that series.
const SEASONS_AT_ONCE: usize = 8;

// `original` is the highest-fidelity TMDB size and keeps the adapter from guessing a width.
const IMAGE_SIZE_ORIGINAL: &str = "original";

const PATH_SEARCH: [&str; 2] = ["search", "movie"];
const PATH_MOVIE: &str = "movie";
const PATH_FIND: &str = "find";
const PATH_SEARCH_TV: [&str; 2] = ["search", "tv"];
const PATH_TRENDING_MOVIE: [&str; 3] = ["trending", "movie", "week"];
const PATH_TRENDING_TV: [&str; 3] = ["trending", "tv", "week"];
const PATH_TV: &str = "tv";
const SEGMENT_SEASON: &str = "season";
const SEGMENT_EXTERNAL_IDS: &str = "external_ids";
const SEGMENT_CREDITS: &str = "credits";
const SEGMENT_AGGREGATE_CREDITS: &str = "aggregate_credits";

const PARAM_API_KEY: &str = "api_key";
const PARAM_QUERY: &str = "query";
const PARAM_YEAR: &str = "year";
const PARAM_APPEND: &str = "append_to_response";
const PARAM_EXTERNAL_SOURCE: &str = "external_source";
const APPEND_MOVIE_DETAIL: &str = "release_dates,videos,credits";
const MAX_CAST: usize = 8;
const YOUTUBE_SITE: &str = "YouTube";
const VIDEO_TYPE_TRAILER: &str = "Trailer";
const EXTERNAL_SOURCE_IMDB: &str = "imdb_id";
// Used to resolve a TVDB id to its TMDB counterpart so the series trait stays TVDB-id-centric on the TMDB-backed implementation.
const EXTERNAL_SOURCE_TVDB: &str = "tvdb_id";
const PARAM_FIRST_AIR_YEAR: &str = "first_air_date_year";
const APPEND_TV_DETAIL: &str = "external_ids,videos,content_ratings,aggregate_credits";

const TV_STATUS_RETURNING: &str = "Returning Series";
const TV_STATUS_ENDED: &str = "Ended";
// TMDB TV `status` string for a cancelled series (treated as ended).
const TV_STATUS_CANCELED: &str = "Canceled";
const TV_STATUS_IN_PRODUCTION: &str = "In Production";
const TV_STATUS_PLANNED: &str = "Planned";
// TMDB TV `status` string for a pilot-only series (treated as upcoming).
const TV_STATUS_PILOT: &str = "Pilot";

const RELEASE_TYPE_THEATRICAL: u8 = 3;
// TMDB release-date `type` for a theatrical *limited* release; a cinema date like a wide one, the earlier of the two winning.
const RELEASE_TYPE_THEATRICAL_LIMITED: u8 = 2;
const RELEASE_TYPE_DIGITAL: u8 = 4;
const RELEASE_TYPE_PHYSICAL: u8 = 5;

const GENDER_WOMAN: u8 = 1;
const GENDER_MAN: u8 = 2;

const STATUSES: StatusTable = &[
    (401, Status::AuthFailed),
    (404, Status::NotFound),
    (429, Status::RateLimited),
];

/// Static configuration for the TMDB provider, built once at startup. `Debug`
/// redacts the `api_key`.
#[derive(Clone)]
pub struct TmdbConfig {
    /// API key sent as the `api_key` query parameter. Validated non-empty at
    /// construction; never logged.
    pub api_key: String,
    /// Region (ISO 3166-1 alpha-2) whose release dates fill the availability
    /// fields. Defaults to `DEFAULT_REGION`.
    pub region: String,
    /// Base URL of the TMDB v3 API. Overridable for tests; defaults to
    /// `DEFAULT_BASE_URL`.
    pub base_url: BaseUrl,
    /// Base URL of the TMDB image CDN; defaults to `DEFAULT_IMAGE_BASE_URL`.
    pub image_base_url: Url,
    /// Lifetime of a cached `get_movie` record. Defaults to 24 hours.
    pub cache_ttl: Duration,
    /// Lifetime of a series' cached TV detail. Defaults to 6 hours.
    pub tv_cache_ttl: Duration,
    /// Lifetime of a series' cached episode list. Defaults to 1 hour.
    pub tv_episodes_cache_ttl: Duration,
    /// Lifetime of a cached trending (movie / TV) discovery list. Defaults to
    /// 1 hour.
    pub trending_cache_ttl: Duration,
}

impl TmdbConfig {
    /// Build a config from an API key, applying the documented defaults for
    /// every other field.
    ///
    /// # Errors
    /// Returns [`MetadataError::Other`] if the API key is empty, or if the
    /// compiled-in default URLs fail to parse (a build-time invariant).
    pub fn new(api_key: String) -> Result<Self, MetadataError> {
        if api_key.trim().is_empty() {
            return Err(MetadataError::AuthFailed {
                reason: "TMDB api_key is empty".to_owned(),
            });
        }
        let base_url = BaseUrl::parse(DEFAULT_BASE_URL).map_err(provider_http::into_other)?;
        let image_base_url =
            Url::parse(DEFAULT_IMAGE_BASE_URL).map_err(provider_http::into_other)?;
        Ok(Self {
            api_key,
            region: DEFAULT_REGION.to_owned(),
            base_url,
            image_base_url,
            cache_ttl: DEFAULT_CACHE_TTL,
            tv_cache_ttl: DEFAULT_TV_CACHE_TTL,
            tv_episodes_cache_ttl: DEFAULT_TV_EPISODES_CACHE_TTL,
            trending_cache_ttl: DEFAULT_TRENDING_CACHE_TTL,
        })
    }

    /// Override the operator region whose release dates fill availability.
    #[must_use]
    pub fn with_region(mut self, region: String) -> Self {
        self.region = region;
        self
    }

    /// Override the API and image base URLs.
    #[must_use]
    pub fn with_base_urls(mut self, base_url: BaseUrl, image_base_url: Url) -> Self {
        self.base_url = base_url;
        self.image_base_url = image_base_url;
        self
    }

    /// Override the `get_movie` cache lifetime.
    #[must_use]
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// Override the TV detail cache lifetime.
    #[must_use]
    pub fn with_tv_cache_ttl(mut self, ttl: Duration) -> Self {
        self.tv_cache_ttl = ttl;
        self
    }

    /// Override the trending (movie / TV) discovery cache lifetime.
    #[must_use]
    pub fn with_trending_cache_ttl(mut self, ttl: Duration) -> Self {
        self.trending_cache_ttl = ttl;
        self
    }
}

impl fmt::Debug for TmdbConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TmdbConfig")
            .field("api_key", &SECRET_DISPLAY)
            .field("region", &self.region)
            .field("base_url", &self.base_url)
            .field("image_base_url", &self.image_base_url)
            .field("cache_ttl", &self.cache_ttl)
            .field("tv_cache_ttl", &self.tv_cache_ttl)
            .field("tv_episodes_cache_ttl", &self.tv_episodes_cache_ttl)
            .field("trending_cache_ttl", &self.trending_cache_ttl)
            .finish()
    }
}

/// TMDB metadata provider.
///
/// Implements both the movie and series traits — TMDB covers movies and TV.
/// The series surface is keyed on TVDB id and resolves it to the
/// TMDB id internally via the `find` external-id endpoint.
pub struct TmdbProvider {
    config: TmdbConfig,
    http: Requester,
    cache: TtlCache<TmdbId, MovieDetail>,
    tv_cache: TtlCache<TvdbId, SeriesRecord>,
    tv_episodes_cache: TtlCache<TvdbId, Vec<EpisodeDetail>>,
    trending_movies_cache: TtlCache<(), Vec<MovieCandidate>>,
    trending_tv_cache: TtlCache<(), Vec<SeriesCandidate>>,
}

impl TmdbProvider {
    /// Construct a provider from config.
    ///
    /// # Errors
    /// Returns [`MetadataError::Other`] if the HTTP client's TLS backend
    /// fails to initialise.
    pub fn create(config: TmdbConfig) -> Result<Self, MetadataError> {
        Self::create_with_retry(config, cider_http::retry::DEFAULT_POLICY)
    }

    /// Construct a provider with an explicit retry policy.
    ///
    /// # Errors
    /// Returns [`MetadataError::Other`] if the HTTP client's TLS backend
    /// fails to initialise.
    pub fn create_with_retry(
        config: TmdbConfig,
        retry_policy: RetryPolicy,
    ) -> Result<Self, MetadataError> {
        let limiter = PerHostBucket::new(BucketConfig {
            capacity: RATE_LIMIT_CAPACITY,
            refill_period: RATE_LIMIT_REFILL,
        });
        Self::assemble(config, limiter, retry_policy, MOVIE_CACHE_CAPACITY)
    }

    fn assemble(
        config: TmdbConfig,
        limiter: PerHostBucket,
        retry_policy: RetryPolicy,
        movie_cache_capacity: NonZeroUsize,
    ) -> Result<Self, MetadataError> {
        // The api_key rides as a query parameter, so a followed redirect
        // would replay it to the redirect target. TMDB never legitimately
        // redirects; refuse to follow so the key can never leak cross-host.
        Requester::build(
            Builder::new().with_redirect_policy(RedirectPolicy::None),
            limiter,
            retry_policy,
            STATUSES,
        )
        .map(|http| Self {
            cache: TtlCache::new(config.cache_ttl, movie_cache_capacity),
            tv_cache: TtlCache::new(config.tv_cache_ttl, SERIES_CACHE_CAPACITY),
            tv_episodes_cache: TtlCache::new(config.tv_episodes_cache_ttl, SERIES_CACHE_CAPACITY),
            trending_movies_cache: TtlCache::new(config.trending_cache_ttl, NonZeroUsize::MIN),
            trending_tv_cache: TtlCache::new(config.trending_cache_ttl, NonZeroUsize::MIN),
            config,
            http,
        })
    }

    // The key is appended here so it never leaks into a caller-built string.
    fn request_url(&self, segments: &[&str], params: &[(&str, &str)]) -> Url {
        provider_http::endpoint(
            &self.config.base_url,
            segments,
            (PARAM_API_KEY, &self.config.api_key),
            params,
        )
    }

    async fn fetch_detail(&self, tmdb_id: TmdbId) -> Result<MovieDetail, MetadataError> {
        let id = tmdb_id.to_string();
        let url = self.request_url(&[PATH_MOVIE, &id], &[(PARAM_APPEND, APPEND_MOVIE_DETAIL)]);
        let movie: TmdbMovie = self.http.get(&url, "movie detail").await?;
        self.to_detail(movie)
    }

    fn to_detail(&self, movie: TmdbMovie) -> Result<MovieDetail, MetadataError> {
        let imdb_id = movie
            .imdb_id
            .as_deref()
            .filter(|raw| !raw.is_empty())
            .map(ImdbId::try_from)
            .transpose()
            .map_err(|err| MetadataError::Malformed {
                detail: format!("imdb id: {err}"),
            })?;
        let dates = movie
            .release_dates
            .as_ref()
            .map(|block| self.region_release_dates(block))
            .unwrap_or_default()
            .or_primary_release_date(movie.release_date.as_deref());
        let trailer_key = movie
            .videos
            .and_then(|videos| best_trailer(&videos.results));
        let cast = movie
            .credits
            .map(|credits| top_cast(credits.cast))
            .unwrap_or_default();
        let certification = dates.certification.clone();
        Ok(MovieDetail {
            title: util::clamp_title(movie.title),
            original_title: movie.original_title.map(util::clamp_title),
            year: parse_year(movie.release_date.as_deref()),
            runtime_minutes: movie.runtime.filter(|minutes| *minutes > 0),
            imdb_id,
            overview: movie
                .overview
                .filter(|text| !text.is_empty())
                .map(util::clamp_overview),
            genres: util::cap_genres(movie.genres.into_iter().map(|genre| genre.name).collect()),
            in_cinemas_at: dates.in_cinemas,
            digital_release_at: dates.digital_release,
            physical_release_at: dates.physical_release,
            poster_url: self.image_url(movie.poster_path.as_deref()),
            backdrop_url: self.image_url(movie.backdrop_path.as_deref()),
            language: movie.original_language.filter(|code| !code.is_empty()),
            trailer_key,
            cast,
            certification,
        })
    }

    fn region_release_dates(&self, block: &ReleaseDates) -> RegionDates {
        let Some(region) = block
            .results
            .iter()
            .find(|entry| entry.iso_3166_1.eq_ignore_ascii_case(&self.config.region))
        else {
            return RegionDates::default();
        };
        let mut dates = RegionDates::default();
        for release in &region.release_dates {
            if dates.certification.is_none() && !release.certification.is_empty() {
                dates.certification = Some(release.certification.clone());
            }
            let Some(at) = parse_datetime(&release.release_date) else {
                continue;
            };
            let slot = match release.release_type {
                RELEASE_TYPE_THEATRICAL | RELEASE_TYPE_THEATRICAL_LIMITED => &mut dates.in_cinemas,
                RELEASE_TYPE_DIGITAL => &mut dates.digital_release,
                RELEASE_TYPE_PHYSICAL => &mut dates.physical_release,
                _ => continue,
            };
            // The earliest of a type wins: a re-release never moves its date later.
            *slot = Some(slot.map_or(at, |held| held.min(at)));
        }
        dates
    }

    // A TMDB `*_path` is always relative; an absolute value is a hostile response that could replace the https base under `Url::join`, so it is rejected up front, and `https_only` backstops the join result.
    fn image_url(&self, path: Option<&str>) -> Option<Url> {
        let path = path
            .filter(|raw| !raw.is_empty())
            .filter(|raw| Url::parse(raw).is_err())?;
        let trimmed = path.strip_prefix('/').unwrap_or(path);
        let segment = format!("{IMAGE_SIZE_ORIGINAL}/{trimmed}");
        self.config
            .image_base_url
            .join(&segment)
            .ok()
            .and_then(util::https_only)
    }
}

#[derive(Clone)]
struct SeriesRecord {
    // Known for every TMDB series, where a detail's own is optional.
    tmdb_id: TmdbId,
    detail: SeriesDetail,
}

#[derive(Debug, Default)]
struct RegionDates {
    in_cinemas: Option<Timestamp>,
    digital_release: Option<Timestamp>,
    physical_release: Option<Timestamp>,
    certification: Option<String>,
}

impl RegionDates {
    // TMDB itself falls back to the primary release date when a region has no release date, and a cinema date is what opens the search of a film released only elsewhere, on TV or at a festival.
    fn or_primary_release_date(self, release_date: Option<&str>) -> Self {
        let dated = self.in_cinemas.is_some()
            || self.digital_release.is_some()
            || self.physical_release.is_some();
        if dated {
            self
        } else {
            Self {
                in_cinemas: parse_datetime_date(release_date),
                ..self
            }
        }
    }
}

#[async_trait]
impl MovieMetadataProviderCore for TmdbProvider {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    async fn search_movie(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<MovieCandidate>, MetadataError> {
        let mut params: Vec<(&str, String)> = vec![(PARAM_QUERY, query.to_owned())];
        if let Some(year) = year {
            params.push((PARAM_YEAR, year.to_string()));
        }
        let borrowed: Vec<(&str, &str)> = params
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect();
        let url = self.request_url(&PATH_SEARCH, &borrowed);
        let page: TmdbSearchPage = self.http.get(&url, "search page").await?;
        page.results
            .into_iter()
            .map(|result| self.to_candidate(result))
            .collect()
    }

    async fn get_movie(
        &self,
        tmdb_id: TmdbId,
        freshness: Freshness,
    ) -> Result<MovieDetail, MetadataError> {
        self.cache
            .get_or_fetch(tmdb_id, freshness, || self.fetch_detail(tmdb_id))
            .await
    }

    async fn get_movie_by_imdb(
        &self,
        imdb_id: &ImdbId,
    ) -> Result<Option<MovieDetail>, MetadataError> {
        let url = self.request_url(
            &[PATH_FIND, imdb_id.as_str()],
            &[(PARAM_EXTERNAL_SOURCE, EXTERNAL_SOURCE_IMDB)],
        );
        let found: TmdbFindResult = self.http.get(&url, "find result").await?;
        let Some(first) = found.movie_results.into_iter().next() else {
            return Ok(None);
        };
        let tmdb_id = TmdbId::try_from(first.id).map_err(|err| MetadataError::Malformed {
            detail: format!("find result tmdb id: {err}"),
        })?;
        self.get_movie(tmdb_id, Freshness::Cached).await.map(Some)
    }

    async fn find_movie(&self, imdb_id: &ImdbId) -> Result<Option<MovieCandidate>, MetadataError> {
        let url = self.request_url(
            &[PATH_FIND, imdb_id.as_str()],
            &[(PARAM_EXTERNAL_SOURCE, EXTERNAL_SOURCE_IMDB)],
        );
        let found: TmdbFindMovieRows = self.http.get(&url, "find movie rows").await?;
        found
            .movie_results
            .into_iter()
            .next()
            .map(|row| self.to_candidate(row))
            .transpose()
    }
}

impl TmdbProvider {
    fn to_candidate(&self, result: TmdbSearchResult) -> Result<MovieCandidate, MetadataError> {
        let tmdb_id = TmdbId::try_from(result.id).map_err(|err| MetadataError::Malformed {
            detail: format!("search result tmdb id: {err}"),
        })?;
        Ok(MovieCandidate {
            tmdb_id,
            title: util::clamp_title(result.title),
            year: parse_year(result.release_date.as_deref()),
            overview: result
                .overview
                .filter(|text| !text.is_empty())
                .map(util::clamp_overview),
            poster_url: self.image_url(result.poster_path.as_deref()),
        })
    }
}

impl TmdbProvider {
    // Resolve a TVDB id to its TMDB series id via TMDB's `find` external-id endpoint, so the TVDB-id-centric series trait stays honest on the TMDB-backed implementation.
    async fn resolve_tvdb(&self, tvdb_id: TvdbId) -> Result<TmdbId, MetadataError> {
        let tvdb_id = tvdb_id.to_string();
        let url = self.request_url(
            &[PATH_FIND, &tvdb_id],
            &[(PARAM_EXTERNAL_SOURCE, EXTERNAL_SOURCE_TVDB)],
        );
        let found: TmdbFindTvResult = self.http.get(&url, "find tv result").await?;
        let first = found
            .tv_results
            .into_iter()
            .next()
            .ok_or(MetadataError::NotFound)?;
        TmdbId::try_from(first.id).map_err(|err| MetadataError::Malformed {
            detail: format!("find tv result tmdb id: {err}"),
        })
    }

    async fn fetch_tv(&self, tmdb_id: TmdbId) -> Result<TmdbTv, MetadataError> {
        let tmdb_id = tmdb_id.to_string();
        let url = self.request_url(&[PATH_TV, &tmdb_id], &[(PARAM_APPEND, APPEND_TV_DETAIL)]);
        self.http.get(&url, "tv detail").await
    }

    fn to_series_detail(
        &self,
        tv: TmdbTv,
        resolved_tmdb: TmdbId,
        requested_tvdb: TvdbId,
    ) -> Result<SeriesDetail, MetadataError> {
        let status = parse_tv_status(tv.status.as_deref())?;
        let imdb_id = tv
            .external_ids
            .as_ref()
            .and_then(|ids| ids.imdb_id.as_deref())
            .filter(|raw| !raw.is_empty())
            .map(ImdbId::try_from)
            .transpose()
            .map_err(|err| MetadataError::Malformed {
                detail: format!("tv imdb id: {err}"),
            })?;
        let trailer_key = tv.videos.and_then(|videos| best_trailer(&videos.results));
        let cast = tv
            .aggregate_credits
            .map(|credits| top_cast(credits.cast))
            .unwrap_or_default();
        let certification = tv
            .content_ratings
            .as_ref()
            .and_then(|ratings| region_certification(&ratings.results, &self.config.region));
        Ok(SeriesDetail {
            title: util::clamp_title(tv.name),
            original_title: tv
                .original_name
                .filter(|text| !text.is_empty())
                .map(util::clamp_title),
            year: parse_year(tv.first_air_date.as_deref()),
            status,
            overview: tv
                .overview
                .filter(|text| !text.is_empty())
                .map(util::clamp_overview),
            imdb_id,
            tmdb_id: Some(resolved_tmdb),
            tvdb_id: Some(requested_tvdb),
            genres: util::cap_genres(tv.genres.into_iter().map(|genre| genre.name).collect()),
            network: tv
                .networks
                .into_iter()
                .next()
                .map(|network| network.name)
                .map(util::clamp_title),
            poster_url: self.image_url(tv.poster_path.as_deref()),
            backdrop_url: self.image_url(tv.backdrop_path.as_deref()),
            original_language: tv.original_language.filter(|code| !code.is_empty()),
            trailer_key,
            cast,
            certification,
        })
    }

    async fn fetch_tv_episodes(
        &self,
        tmdb_id: TmdbId,
        seasons: Vec<TmdbSeasonRef>,
    ) -> Result<Vec<EpisodeDetail>, MetadataError> {
        stream::iter(seasons)
            .map(|season| self.fetch_season(tmdb_id, season.season_number))
            .buffered(SEASONS_AT_ONCE)
            .try_concat()
            .await
    }

    async fn fetch_season(
        &self,
        tmdb_id: TmdbId,
        season: u16,
    ) -> Result<Vec<EpisodeDetail>, MetadataError> {
        let tmdb_id = tmdb_id.to_string();
        let season = season.to_string();
        let url = self.request_url(&[PATH_TV, &tmdb_id, SEGMENT_SEASON, &season], &[]);
        let body: TmdbSeason = self.http.get(&url, &format!("tv season {season}")).await?;
        Ok(body.episodes.into_iter().map(to_tv_episode).collect())
    }

    fn to_series_candidate(&self, row: TmdbTvSearchRow) -> Result<SeriesCandidate, MetadataError> {
        let tmdb_id = TmdbId::try_from(row.id).map_err(|err| MetadataError::Malformed {
            detail: format!("tv search result tmdb id: {err}"),
        })?;
        Ok(SeriesCandidate {
            title: util::clamp_title(row.name),
            original_title: row
                .original_name
                .filter(|text| !text.is_empty())
                .map(util::clamp_title),
            year: parse_year(row.first_air_date.as_deref()),
            overview: row
                .overview
                .filter(|text| !text.is_empty())
                .map(util::clamp_overview),
            tmdb_id: Some(tmdb_id),
            imdb_id: None,
            poster_url: self.image_url(row.poster_path.as_deref()),
        })
    }

    /// The current TMDB trending-movie list (`/trending/movie/week`), mapped to
    /// candidates. Cached in
    /// process for [`TmdbConfig::trending_cache_ttl`] (default 1 h).
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth / transport / shape failure.
    pub async fn trending_movies(&self) -> Result<Vec<MovieCandidate>, MetadataError> {
        self.trending_movies_cache
            .get_or_fetch((), Freshness::Cached, || async {
                let url = self.request_url(&PATH_TRENDING_MOVIE, &[]);
                let page: TmdbSearchPage = self.http.get(&url, "trending movie page").await?;
                page.results
                    .into_iter()
                    .map(|result| self.to_candidate(result))
                    .collect()
            })
            .await
    }

    /// The current TMDB trending-TV list (`/trending/tv/week`), mapped to series
    /// candidates that carry the TMDB id. Cached in process for
    /// [`TmdbConfig::trending_cache_ttl`] (default 1 h).
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth / transport / shape failure.
    pub async fn trending_tv_candidates(&self) -> Result<Vec<SeriesCandidate>, MetadataError> {
        self.trending_tv_cache
            .get_or_fetch((), Freshness::Cached, || async {
                let url = self.request_url(&PATH_TRENDING_TV, &[]);
                let page: TmdbTvSearchPage = self.http.get(&url, "trending tv page").await?;
                page.results
                    .into_iter()
                    .map(|row| self.to_series_candidate(row))
                    .collect()
            })
            .await
    }

    /// The characters of a movie in billing order, none for an id TMDB does
    /// not know.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth / transport / shape failure.
    pub async fn movie_cast(&self, id: TmdbId) -> Result<Vec<CastMember>, MetadataError> {
        none_when_unknown(self.fetch_movie_cast(id).await)
    }

    /// The characters of a series in billing order, for each actor the one
    /// played in the most episodes; none for an id TMDB does not know.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth / transport / shape failure.
    pub async fn series_cast(&self, id: TvdbId) -> Result<Vec<CastMember>, MetadataError> {
        none_when_unknown(self.fetch_series_cast(id).await)
    }

    async fn fetch_movie_cast(&self, id: TmdbId) -> Result<Vec<CastMember>, MetadataError> {
        let id = id.to_string();
        let url = self.request_url(&[PATH_MOVIE, &id, SEGMENT_CREDITS], &[]);
        let TmdbMovieCredits { mut cast } = self.http.get(&url, "movie credits").await?;
        cast.sort_by_key(|actor| actor.order);
        Ok(cast
            .into_iter()
            .map(|actor| to_cast_member(actor.character, actor.gender))
            .collect())
    }

    async fn fetch_series_cast(&self, id: TvdbId) -> Result<Vec<CastMember>, MetadataError> {
        let tmdb_id = self.resolve_tvdb(id).await?.to_string();
        let url = self.request_url(&[PATH_TV, &tmdb_id, SEGMENT_AGGREGATE_CREDITS], &[]);
        let TmdbSeriesCredits { mut cast } = self.http.get(&url, "tv aggregate credits").await?;
        cast.sort_by_key(|actor| actor.order);
        Ok(cast
            .into_iter()
            .filter_map(|actor| {
                actor
                    .roles
                    .into_iter()
                    .min_by_key(|role| Reverse(role.episode_count))
                    .map(|role| to_cast_member(role.character, actor.gender))
            })
            .collect())
    }
}

#[async_trait]
impl SeriesMetadataProviderCore for TmdbProvider {
    async fn search_series(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<SeriesCandidate>, MetadataError> {
        let mut params: Vec<(&str, String)> = vec![(PARAM_QUERY, query.to_owned())];
        if let Some(year) = year {
            params.push((PARAM_FIRST_AIR_YEAR, year.to_string()));
        }
        let borrowed: Vec<(&str, &str)> = params
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect();
        let url = self.request_url(&PATH_SEARCH_TV, &borrowed);
        let page: TmdbTvSearchPage = self.http.get(&url, "tv search page").await?;
        page.results
            .into_iter()
            .map(|row| self.to_series_candidate(row))
            .collect()
    }

    async fn get_series_full(
        &self,
        id: TvdbId,
        freshness: Freshness,
    ) -> Result<SeriesFull, MetadataError> {
        let mut listed = None;
        let seasons = &mut listed;
        let SeriesRecord { tmdb_id, detail } = self
            .tv_cache
            .get_or_fetch(id, freshness, || async move {
                let tmdb_id = self.resolve_tvdb(id).await?;
                let mut tv = self.fetch_tv(tmdb_id).await?;
                *seasons = Some(mem::take(&mut tv.seasons));
                self.to_series_detail(tv, tmdb_id, id)
                    .map(|detail| SeriesRecord { tmdb_id, detail })
            })
            .await?;
        let episodes = self
            .tv_episodes_cache
            .get_or_fetch(id, freshness, || async move {
                let seasons = match listed {
                    Some(seasons) => seasons,
                    // A cached detail outlives the episodes, so a season listed since is only in a new answer.
                    None => self.fetch_tv(tmdb_id).await?.seasons,
                };
                self.fetch_tv_episodes(tmdb_id, seasons).await
            })
            .await?;
        Ok(SeriesFull { detail, episodes })
    }

    async fn resolve_tvdb_from_tmdb(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TvdbId>, MetadataError> {
        // An unknown TMDB id surfaces as `NotFound`, which here means "no TVDB
        // id available" rather than a hard error (a `None` is the contract).
        let tmdb_id = tmdb_id.to_string();
        let url = self.request_url(&[PATH_TV, &tmdb_id, SEGMENT_EXTERNAL_IDS], &[]);
        let ids: TmdbExternalIds = match self.http.get(&url, "tv external ids").await {
            Ok(ids) => ids,
            Err(MetadataError::NotFound) => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(raw) = ids.tvdb_id else {
            return Ok(None);
        };
        // TMDB renders an absent cross-ref as `0` (or omits it); a non-positive
        // value is "no TVDB id", and `TvdbId::try_from` enforces positivity.
        Ok(TvdbId::try_from(raw).ok())
    }

    async fn find_series(
        &self,
        id: &SeriesExternalId,
    ) -> Result<Option<SeriesCandidate>, MetadataError> {
        let (external, source) = match id {
            SeriesExternalId::Tvdb(tvdb_id) => (tvdb_id.to_string(), EXTERNAL_SOURCE_TVDB),
            SeriesExternalId::Imdb(imdb_id) => (imdb_id.as_str().to_owned(), EXTERNAL_SOURCE_IMDB),
        };
        let url = self.request_url(&[PATH_FIND, &external], &[(PARAM_EXTERNAL_SOURCE, source)]);
        let found: TmdbFindTvRows = self.http.get(&url, "find tv rows").await?;
        found
            .tv_results
            .into_iter()
            .next()
            .map(|row| self.to_series_candidate(row))
            .transpose()
    }
}

// TMDB's status vocabulary is a closed set; an unrecognised value is malformed (fail loudly, no silent fallback).
fn parse_tv_status(raw: Option<&str>) -> Result<SeriesStatus, MetadataError> {
    match raw {
        Some(TV_STATUS_RETURNING) => Ok(SeriesStatus::Continuing),
        Some(TV_STATUS_ENDED | TV_STATUS_CANCELED) => Ok(SeriesStatus::Ended),
        Some(TV_STATUS_IN_PRODUCTION | TV_STATUS_PLANNED | TV_STATUS_PILOT) => {
            Ok(SeriesStatus::Upcoming)
        }
        other => Err(MetadataError::Malformed {
            detail: format!("unknown TMDB tv status: {other:?}"),
        }),
    }
}

fn to_tv_episode(wire: TmdbTvEpisode) -> EpisodeDetail {
    EpisodeDetail {
        season_number: wire.season_number,
        episode_number: wire.episode_number,
        absolute_number: None,
        title: wire
            .name
            .filter(|text| !text.is_empty())
            .map(util::clamp_title),
        aired_at: parse_datetime_date(wire.air_date.as_deref()),
        overview: wire
            .overview
            .filter(|text| !text.is_empty())
            .map(util::clamp_overview),
    }
}

// TMDB episode `air_date` and a movie's top-level `release_date` are always bare dates.
fn parse_datetime_date(raw: Option<&str>) -> Option<Timestamp> {
    let date = civil::Date::strptime("%Y-%m-%d", raw?).ok()?;
    date.to_zoned(TimeZone::UTC)
        .ok()
        .map(|date| date.timestamp())
}

fn best_trailer(videos: &[TmdbVideo]) -> Option<String> {
    let youtube_trailer = |video: &&TmdbVideo| {
        video.site.as_deref() == Some(YOUTUBE_SITE)
            && video.video_type.as_deref() == Some(VIDEO_TYPE_TRAILER)
    };
    let any_youtube = |video: &&TmdbVideo| video.site.as_deref() == Some(YOUTUBE_SITE);
    videos
        .iter()
        .find(|video| youtube_trailer(video) && video.official)
        .or_else(|| videos.iter().find(|video| youtube_trailer(video)))
        .or_else(|| videos.iter().find(|video| any_youtube(video)))
        .and_then(|video| video.key.clone().filter(|key| !key.is_empty()))
}

fn top_cast(mut cast: Vec<TmdbCastMember>) -> Vec<String> {
    cast.sort_by_key(|member| member.order);
    cast.into_iter()
        .map(|member| member.name)
        .filter(|name| !name.is_empty())
        .take(MAX_CAST)
        .collect()
}

fn none_when_unknown(
    cast: Result<Vec<CastMember>, MetadataError>,
) -> Result<Vec<CastMember>, MetadataError> {
    match cast {
        Err(MetadataError::NotFound) => Ok(Vec::new()),
        read => read,
    }
}

fn to_cast_member(character: String, gender: Option<u8>) -> CastMember {
    CastMember {
        name: character,
        sex: match gender {
            Some(GENDER_WOMAN) => Some(Sex::Woman),
            Some(GENDER_MAN) => Some(Sex::Man),
            _ => None,
        },
    }
}

fn region_certification(ratings: &[TmdbContentRating], region: &str) -> Option<String> {
    ratings
        .iter()
        .find(|entry| entry.iso_3166_1.eq_ignore_ascii_case(region) && !entry.rating.is_empty())
        .map(|entry| entry.rating.clone())
}

fn parse_year(raw: Option<&str>) -> Option<u16> {
    let date = civil::Date::strptime("%Y-%m-%d", raw?).ok()?;
    u16::try_from(date.year()).ok()
}

fn parse_datetime(raw: &str) -> Option<Timestamp> {
    if let Ok(parsed) = raw.parse::<Timestamp>() {
        return Some(parsed);
    }
    let date = civil::Date::strptime("%Y-%m-%d", raw).ok()?;
    date.to_zoned(TimeZone::UTC)
        .ok()
        .map(|date| date.timestamp())
}

#[derive(Debug, Deserialize)]
struct TmdbSearchPage {
    results: Vec<TmdbSearchResult>,
}

#[derive(Debug, Deserialize)]
struct TmdbSearchResult {
    id: i64,
    title: String,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbMovie {
    title: String,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    runtime: Option<u16>,
    #[serde(default)]
    imdb_id: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    release_dates: Option<ReleaseDates>,
    #[serde(default)]
    videos: Option<TmdbVideos>,
    #[serde(default)]
    credits: Option<TmdbCredits>,
}

#[derive(Debug, Deserialize)]
struct TmdbGenre {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ReleaseDates {
    results: Vec<RegionReleaseDates>,
}

#[derive(Debug, Deserialize)]
struct RegionReleaseDates {
    iso_3166_1: String,
    release_dates: Vec<RegionReleaseDate>,
}

#[derive(Debug, Deserialize)]
struct RegionReleaseDate {
    #[serde(rename = "type")]
    release_type: u8,
    release_date: String,
    #[serde(default)]
    certification: String,
}

#[derive(Debug, Deserialize)]
struct TmdbVideos {
    #[serde(default)]
    results: Vec<TmdbVideo>,
}

#[derive(Debug, Deserialize)]
struct TmdbVideo {
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    site: Option<String>,
    #[serde(rename = "type", default)]
    video_type: Option<String>,
    #[serde(default)]
    official: bool,
}

#[derive(Debug, Deserialize)]
struct TmdbCredits {
    #[serde(default)]
    cast: Vec<TmdbCastMember>,
}

#[derive(Debug, Deserialize)]
struct TmdbCastMember {
    #[serde(default)]
    name: String,
    #[serde(default)]
    order: u32,
}

#[derive(Debug, Deserialize)]
struct TmdbMovieCredits {
    cast: Vec<TmdbMovieActor>,
}

#[derive(Debug, Deserialize)]
struct TmdbMovieActor {
    character: String,
    gender: Option<u8>,
    order: u32,
}

#[derive(Debug, Deserialize)]
struct TmdbSeriesCredits {
    cast: Vec<TmdbSeriesActor>,
}

#[derive(Debug, Deserialize)]
struct TmdbSeriesActor {
    roles: Vec<TmdbSeriesRole>,
    gender: Option<u8>,
    order: u32,
}

#[derive(Debug, Deserialize)]
struct TmdbSeriesRole {
    character: String,
    episode_count: u32,
}

#[derive(Debug, Deserialize)]
struct TmdbFindResult {
    #[serde(default)]
    movie_results: Vec<TmdbFindMovie>,
}

#[derive(Debug, Deserialize)]
struct TmdbFindMovie {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct TmdbTvSearchPage {
    results: Vec<TmdbTvSearchRow>,
}

#[derive(Debug, Deserialize)]
struct TmdbTvSearchRow {
    id: i64,
    name: String,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbTv {
    name: String,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
    #[serde(default)]
    networks: Vec<TmdbNetwork>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    seasons: Vec<TmdbSeasonRef>,
    #[serde(default)]
    external_ids: Option<TmdbExternalIds>,
    #[serde(default)]
    videos: Option<TmdbVideos>,
    #[serde(default)]
    content_ratings: Option<TmdbContentRatings>,
    #[serde(default)]
    aggregate_credits: Option<TmdbCredits>,
}

#[derive(Debug, Deserialize)]
struct TmdbContentRatings {
    #[serde(default)]
    results: Vec<TmdbContentRating>,
}

#[derive(Debug, Deserialize)]
struct TmdbContentRating {
    #[serde(default)]
    iso_3166_1: String,
    #[serde(default)]
    rating: String,
}

#[derive(Debug, Deserialize)]
struct TmdbNetwork {
    name: String,
}

#[derive(Debug, Deserialize)]
struct TmdbSeasonRef {
    season_number: u16,
}

#[derive(Debug, Deserialize)]
struct TmdbExternalIds {
    #[serde(default)]
    imdb_id: Option<String>,
    // TMDB returns it as a JSON number; a `0` / negative there means "no cross-ref".
    #[serde(default)]
    tvdb_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TmdbSeason {
    #[serde(default)]
    episodes: Vec<TmdbTvEpisode>,
}

#[derive(Debug, Deserialize)]
struct TmdbTvEpisode {
    season_number: u16,
    episode_number: u16,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
    #[serde(default)]
    overview: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbFindTvResult {
    #[serde(default)]
    tv_results: Vec<TmdbFindTv>,
}

#[derive(Debug, Deserialize)]
struct TmdbFindTv {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct TmdbFindMovieRows {
    #[serde(default)]
    movie_results: Vec<TmdbSearchResult>,
}

#[derive(Debug, Deserialize)]
struct TmdbFindTvRows {
    #[serde(default)]
    tv_results: Vec<TmdbTvSearchRow>,
}

#[cfg(test)]
mod test;
