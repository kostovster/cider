//! TMDB (The Movie Database) adapter implementing [`MovieMetadataProviderCore`].
//!
//! `get_movie` results are cached in-process for [`TmdbConfig::cache_ttl`]
//! (default 24 h); every cache holds a bounded number of records. The API key is never logged.

use std::fmt;
use std::mem;
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::config::SECRET_DISPLAY;
use cider_core::{
    EpisodeDetail, ImdbId, MovieCandidate, MovieDetail, SeriesCandidate, SeriesDetail,
    SeriesExternalId, SeriesFull, SeriesStatus, TmdbId, TvdbId,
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
        let value = self.http.get_json(&url).await?;
        let movie: TmdbMovie = provider_http::decode(value, "movie detail")?;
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
        let value = self.http.get_json(&url).await?;
        let page: TmdbSearchPage = provider_http::decode(value, "search page")?;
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
        let value = self.http.get_json(&url).await?;
        let found: TmdbFindResult = provider_http::decode(value, "find result")?;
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
        let value = self.http.get_json(&url).await?;
        let found: TmdbFindMovieRows = provider_http::decode(value, "find movie rows")?;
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
        let value = self.http.get_json(&url).await?;
        let found: TmdbFindTvResult = provider_http::decode(value, "find tv result")?;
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
        let value = self.http.get_json(&url).await?;
        provider_http::decode(value, "tv detail")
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
        let value = self.http.get_json(&url).await?;
        let body: TmdbSeason = provider_http::decode(value, &format!("tv season {season}"))?;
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
                let value = self.http.get_json(&url).await?;
                let page: TmdbSearchPage = provider_http::decode(value, "trending movie page")?;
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
                let value = self.http.get_json(&url).await?;
                let page: TmdbTvSearchPage = provider_http::decode(value, "trending tv page")?;
                page.results
                    .into_iter()
                    .map(|row| self.to_series_candidate(row))
                    .collect()
            })
            .await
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
        let value = self.http.get_json(&url).await?;
        let page: TmdbTvSearchPage = provider_http::decode(value, "tv search page")?;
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
        let value = match self.http.get_json(&url).await {
            Ok(value) => value,
            Err(MetadataError::NotFound) => return Ok(None),
            Err(err) => return Err(err),
        };
        let ids: TmdbExternalIds = provider_http::decode(value, "tv external ids")?;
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
        let value = self.http.get_json(&url).await?;
        let found: TmdbFindTvRows = provider_http::decode(value, "find tv rows")?;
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use std::num::{NonZeroU32, NonZeroUsize};

    use cider_common::base_url::BaseUrl;
    use cider_core::{
        ImdbId, MovieDetail, SeriesDetail, SeriesExternalId, SeriesStatus, TmdbId, TvdbId,
    };
    use cider_http::rate_limit::{BucketConfig, PerHostBucket};
    use cider_http::test_util;
    use jiff::tz::TimeZone;
    use jiff::{Timestamp, civil};
    use url::Url;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{
        MOVIE_CACHE_CAPACITY, TmdbConfig, TmdbProvider, parse_datetime, parse_datetime_date,
        parse_year,
    };
    use crate::{Freshness, MetadataError, MovieMetadataProviderCore, SeriesMetadataProviderCore};

    const IMDB_ID: &str = "tt0137523";
    // Fixed https image CDN base. `image_url` only string-builds the artwork URL
    // (never fetched), so it is independent of the wiremock server; an https base
    // keeps the `https_only` boundary check satisfied for normal artwork.
    const IMAGE_BASE: &str = "https://img.test/";

    fn provider_for(server: &MockServer) -> TmdbProvider {
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let image = Url::parse(IMAGE_BASE).expect("image url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, image)
            .with_region("US".to_owned());
        TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider builds")
    }

    fn search_body() -> serde_json::Value {
        serde_json::json!({
            "page": 1,
            "results": [
                {
                    "id": 550,
                    "title": "Fight Club",
                    "release_date": "1999-10-15",
                    "overview": "An insomniac office worker...",
                    "poster_path": "/poster.jpg"
                },
                {
                    "id": 551,
                    "title": "Untitled",
                    "release_date": "",
                    "overview": "",
                    "poster_path": null
                }
            ]
        })
    }

    fn movie_body() -> serde_json::Value {
        serde_json::json!({
            "id": 550,
            "title": "Fight Club",
            "original_title": "Fight Club",
            "release_date": "1999-10-15",
            "runtime": 139,
            "imdb_id": "tt0137523",
            "overview": "An insomniac office worker...",
            "original_language": "en",
            "genres": [{ "id": 18, "name": "Drama" }, { "id": 53, "name": "Thriller" }],
            "poster_path": "/poster.jpg",
            "backdrop_path": "/backdrop.jpg",
            "videos": {
                "results": [
                    { "key": "trailer1", "site": "YouTube", "type": "Trailer", "official": true },
                    { "key": "teaser1", "site": "YouTube", "type": "Teaser", "official": true }
                ]
            },
            "credits": {
                "cast": [
                    { "name": "Edward Norton", "order": 1 },
                    { "name": "Brad Pitt", "order": 0 }
                ]
            },
            "release_dates": {
                "results": [
                    {
                        "iso_3166_1": "GB",
                        "release_dates": [
                            { "type": 3, "release_date": "1999-11-12T00:00:00.000Z" }
                        ]
                    },
                    {
                        "iso_3166_1": "US",
                        "release_dates": [
                            { "type": 3, "release_date": "1999-10-15T00:00:00.000Z", "certification": "R" },
                            { "type": 4, "release_date": "2000-04-11T00:00:00.000Z" },
                            { "type": 5, "release_date": "2000-06-06T00:00:00.000Z" }
                        ]
                    }
                ]
            }
        })
    }

    async fn movie_detail_from(body: serde_json::Value) -> MovieDetail {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TmdbId::try_from(550_i64).expect("id");
        provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("get_movie succeeds")
    }

    fn day(year: i16, month: i8, day: i8) -> Option<Timestamp> {
        civil::Date::new(year, month, day)
            .and_then(|date| date.to_zoned(TimeZone::UTC))
            .map(|date| date.timestamp())
            .ok()
    }

    fn fight_club_detail() -> MovieDetail {
        MovieDetail {
            title: "Fight Club".to_owned(),
            original_title: Some("Fight Club".to_owned()),
            year: Some(1999),
            runtime_minutes: Some(139),
            imdb_id: Some(ImdbId::try_from(IMDB_ID).expect("imdb")),
            overview: Some("An insomniac office worker...".to_owned()),
            genres: vec!["Drama".to_owned(), "Thriller".to_owned()],
            in_cinemas_at: day(1999, 10, 15),
            digital_release_at: day(2000, 4, 11),
            physical_release_at: day(2000, 6, 6),
            poster_url: Url::parse(&format!("{IMAGE_BASE}original/poster.jpg")).ok(),
            backdrop_url: Url::parse(&format!("{IMAGE_BASE}original/backdrop.jpg")).ok(),
            language: Some("en".to_owned()),
            trailer_key: Some("trailer1".to_owned()),
            cast: vec!["Brad Pitt".to_owned(), "Edward Norton".to_owned()],
            certification: Some("R".to_owned()),
        }
    }

    fn seconds(at: Option<Timestamp>) -> Option<i64> {
        at.map(Timestamp::as_second)
    }

    #[test]
    fn a_bare_date_reads_as_its_midnight_utc() {
        assert_eq!(
            [
                Some(939_945_600),
                Some(915_494_400),
                Some(1_796_688_000),
                Some(-62_198_755_200),
                Some(939_945_600),
                None,
                None,
                None,
                None,
            ],
            [
                "1999-10-15",
                "1999-1-5",
                "+2026-12-08",
                "-0001-01-01",
                " 1999-10-15",
                "9999-12-31",
                "",
                "2026-02-30",
                "2026-12-08T00:00:00Z",
            ]
            .map(|raw| seconds(parse_datetime_date(Some(raw)))),
        );
    }

    #[test]
    fn a_release_year_is_read_from_a_bare_date() {
        assert_eq!(
            [Some(1999), Some(1999), Some(9999), Some(0), None, None],
            [
                "1999-10-15",
                "1999-1-5",
                "9999-12-31",
                "0000-01-01",
                "-0001-01-01",
                ""
            ]
            .map(|raw| parse_year(Some(raw))),
        );
    }

    #[test]
    fn a_release_date_reads_as_rfc3339_or_a_bare_date() {
        assert_eq!(
            [
                Some(939_945_600),
                Some(939_945_600),
                Some(939_945_600),
                Some(939_945_600),
                None,
                None,
            ],
            [
                "1999-10-15T00:00:00.000Z",
                "1999-10-15",
                "1999-10-15T02:00:00+02:00",
                "1999-10-15T00:00:00+0000",
                "9999-12-31",
                "soon",
            ]
            .map(|raw| seconds(parse_datetime(raw))),
        );
    }

    #[tokio::test]
    async fn search_maps_candidates_and_resolves_poster_urls() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .and(query_param("api_key", "test-key"))
            .and(query_param("query", "fight club"))
            .and(query_param("year", "1999"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let candidates = provider
            .search_movie("fight club", Some(1999))
            .await
            .expect("search succeeds");
        assert_eq!(2, candidates.len());
        assert_eq!(550, candidates[0].tmdb_id.get());
        assert_eq!("Fight Club", candidates[0].title);
        assert_eq!(Some(1999), candidates[0].year);
        assert_eq!(
            Some("An insomniac office worker...".to_owned()),
            candidates[0].overview
        );
        assert_eq!(
            format!("{IMAGE_BASE}original/poster.jpg"),
            candidates[0]
                .poster_url
                .as_ref()
                .expect("poster url")
                .to_string()
        );
        // Empty strings collapse to None; absent poster yields no URL.
        assert_eq!(None, candidates[1].year);
        assert_eq!(None, candidates[1].overview);
        assert_eq!(None, candidates[1].poster_url);
    }

    #[tokio::test]
    async fn request_url_puts_the_api_key_first() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
            .mount(&server)
            .await;
        provider_for(&server)
            .search_movie("fight club", Some(1999))
            .await
            .expect("search succeeds");
        let received = server.received_requests().await.expect("recorded requests");
        assert_eq!(
            vec![Some("api_key=test-key&query=fight+club&year=1999")],
            received
                .iter()
                .map(|request| request.url.query())
                .collect::<Vec<_>>(),
            "the api key leads the query, before the search's own parameters",
        );
    }

    #[tokio::test]
    async fn search_empty_results_is_ok_empty_vec() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "page": 1, "results": [] })),
            )
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let candidates = provider
            .search_movie("no such film", None)
            .await
            .expect("search succeeds");
        assert!(candidates.is_empty());
    }

    #[tokio::test]
    async fn image_url_builds_https_url_from_relative_path() {
        let server = MockServer::start().await;
        let provider = provider_for(&server);
        let url = provider
            .image_url(Some("/poster.jpg"))
            .expect("relative path yields a url");
        assert_eq!("https", url.scheme());
        assert_eq!(format!("{IMAGE_BASE}original/poster.jpg"), url.to_string());
    }

    #[tokio::test]
    async fn image_url_rejects_absolute_http_path_hijack() {
        let server = MockServer::start().await;
        let provider = provider_for(&server);
        // An absolute path replaces the https base under `Url::join`; the
        // resulting non-https URL must be rejected, not stored.
        assert_eq!(
            None,
            provider.image_url(Some("http://evil.example.com/x.jpg"))
        );
    }

    #[tokio::test]
    async fn get_movie_clamps_oversized_title() {
        let server = MockServer::start().await;
        let mut body = movie_body();
        let overlong = "é".repeat(crate::util::MAX_TITLE_LEN + 50);
        body["title"] = serde_json::json!(overlong);
        body["original_title"] = serde_json::json!(overlong);
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TmdbId::try_from(550_i64).expect("id");
        let detail = provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("get_movie succeeds");
        assert!(detail.title.chars().count() <= crate::util::MAX_TITLE_LEN);
        assert!(
            detail
                .original_title
                .expect("original title present")
                .chars()
                .count()
                <= crate::util::MAX_TITLE_LEN
        );
    }

    #[tokio::test]
    async fn get_movie_clamps_oversized_overview_and_caps_genres() {
        let server = MockServer::start().await;
        let mut body = movie_body();
        let overlong = "é".repeat(crate::util::MAX_OVERVIEW_LEN + 50);
        body["overview"] = serde_json::json!(overlong);
        let genres: Vec<serde_json::Value> = (0..crate::util::MAX_GENRES + 25)
            .map(|index| serde_json::json!({ "id": index, "name": format!("genre-{index}") }))
            .collect();
        body["genres"] = serde_json::json!(genres);
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TmdbId::try_from(550_i64).expect("id");
        let detail = provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("get_movie succeeds");
        assert!(
            detail.overview.expect("overview present").chars().count()
                <= crate::util::MAX_OVERVIEW_LEN
        );
        assert!(detail.genres.len() <= crate::util::MAX_GENRES);
    }

    #[tokio::test]
    async fn get_movie_fills_region_release_dates() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .and(query_param(
                "append_to_response",
                "release_dates,videos,credits",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TmdbId::try_from(550_i64).expect("id");
        let detail = provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("get_movie succeeds");
        assert_eq!("Fight Club", detail.title);
        assert_eq!(Some("trailer1".to_owned()), detail.trailer_key);
        assert_eq!(
            vec!["Brad Pitt".to_owned(), "Edward Norton".to_owned()],
            detail.cast
        );
        assert_eq!(Some("R".to_owned()), detail.certification);
        assert_eq!(Some(139), detail.runtime_minutes);
        assert_eq!(
            Some(ImdbId::try_from(IMDB_ID).expect("imdb")),
            detail.imdb_id
        );
        assert_eq!(
            vec!["Drama".to_owned(), "Thriller".to_owned()],
            detail.genres
        );
        assert_eq!(Some("en".to_owned()), detail.language);
        // US block is selected, not GB.
        assert_eq!(
            Some("1999-10-15T00:00:00Z".parse::<Timestamp>().unwrap()),
            detail.in_cinemas_at
        );
        assert_eq!(
            Some("2000-04-11T00:00:00Z".parse::<Timestamp>().unwrap()),
            detail.digital_release_at
        );
        assert_eq!(
            Some("2000-06-06T00:00:00Z".parse::<Timestamp>().unwrap()),
            detail.physical_release_at
        );
        assert_eq!(
            1999,
            detail.in_cinemas_at.unwrap().to_zoned(TimeZone::UTC).year()
        );
    }

    #[tokio::test]
    async fn get_movie_without_a_region_entry_takes_the_primary_release_date_as_the_cinema_date() {
        // A foreign film TMDB lists only for GB: the configured US region has no
        // entry, so the top-level primary release date stands in as the cinema
        // date (the GB theatrical date is a different day, so it cannot pass).
        let mut body = movie_body();
        body["release_dates"] = serde_json::json!({
            "results": [{
                "iso_3166_1": "GB",
                "release_dates": [{ "type": 3, "release_date": "1999-11-12T00:00:00.000Z" }]
            }]
        });
        assert_eq!(
            MovieDetail {
                in_cinemas_at: day(1999, 10, 15),
                digital_release_at: None,
                physical_release_at: None,
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "with no entry for the region, the primary release date is the cinema date",
        );
    }

    #[tokio::test]
    async fn get_movie_without_release_dates_takes_the_primary_release_date_as_the_cinema_date() {
        let mut body = movie_body();
        body.as_object_mut()
            .expect("the detail body is an object")
            .remove("release_dates");
        assert_eq!(
            MovieDetail {
                in_cinemas_at: day(1999, 10, 15),
                digital_release_at: None,
                physical_release_at: None,
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "with no release-dates block, the primary release date is the cinema date",
        );
    }

    #[tokio::test]
    async fn get_movie_keeps_the_region_entry_over_the_primary_release_date() {
        let mut body = movie_body();
        body["release_date"] = serde_json::json!("1999-09-21");
        assert_eq!(
            fight_club_detail(),
            movie_detail_from(body).await,
            "the configured region's own dates win over the primary release date",
        );
    }

    #[tokio::test]
    async fn get_movie_with_a_premiere_only_region_takes_the_primary_release_date_as_cinema_date() {
        // A foreign film that only premiered at a US festival: the US entry
        // exists but carries no cinema, digital or physical date, so the primary
        // release date stands in as the cinema date. The entry's rating is kept.
        let mut body = movie_body();
        body["release_dates"] = serde_json::json!({
            "results": [{
                "iso_3166_1": "US",
                "release_dates": [
                    { "type": 1, "release_date": "1999-09-21T00:00:00.000Z", "certification": "R" }
                ]
            }]
        });
        assert_eq!(
            MovieDetail {
                in_cinemas_at: day(1999, 10, 15),
                digital_release_at: None,
                physical_release_at: None,
                certification: Some("R".to_owned()),
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "a region entry with no usable date falls back to the primary release date",
        );
    }

    #[tokio::test]
    async fn get_movie_takes_a_limited_release_before_the_wide_one_as_the_cinema_date() {
        let mut body = movie_body();
        body["release_dates"] = serde_json::json!({
            "results": [{
                "iso_3166_1": "US",
                "release_dates": [
                    { "type": 3, "release_date": "1999-10-15T00:00:00.000Z" },
                    { "type": 2, "release_date": "1999-09-24T00:00:00.000Z" },
                    { "type": 4, "release_date": "2000-04-11T00:00:00.000Z" }
                ]
            }]
        });
        assert_eq!(
            MovieDetail {
                in_cinemas_at: day(1999, 9, 24),
                physical_release_at: None,
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "the earlier of the limited and the wide theatrical date is the cinema date",
        );
    }

    #[tokio::test]
    async fn get_movie_keeps_the_wide_release_when_the_limited_one_comes_later() {
        let mut body = movie_body();
        body["release_dates"] = serde_json::json!({
            "results": [{
                "iso_3166_1": "US",
                "release_dates": [
                    { "type": 2, "release_date": "1999-11-01T00:00:00.000Z" },
                    { "type": 3, "release_date": "1999-10-15T00:00:00.000Z" }
                ]
            }]
        });
        assert_eq!(
            MovieDetail {
                digital_release_at: None,
                physical_release_at: None,
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "a limited release after the wide one never moves the cinema date later",
        );
    }

    #[tokio::test]
    async fn get_movie_with_a_tv_only_region_takes_the_primary_release_date_as_cinema_date() {
        let mut body = movie_body();
        body["release_dates"] = serde_json::json!({
            "results": [{
                "iso_3166_1": "US",
                "release_dates": [{ "type": 6, "release_date": "1999-12-01T00:00:00.000Z" }]
            }]
        });
        assert_eq!(
            MovieDetail {
                in_cinemas_at: day(1999, 10, 15),
                digital_release_at: None,
                physical_release_at: None,
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "a film shown only on TV opens on the primary release date",
        );
    }

    #[tokio::test]
    async fn get_movie_keeps_a_region_entry_that_carries_only_a_digital_date() {
        let mut body = movie_body();
        body["release_dates"] = serde_json::json!({
            "results": [{
                "iso_3166_1": "US",
                "release_dates": [{ "type": 4, "release_date": "2000-04-11T00:00:00.000Z" }]
            }]
        });
        assert_eq!(
            MovieDetail {
                in_cinemas_at: None,
                digital_release_at: day(2000, 4, 11),
                physical_release_at: None,
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "a region entry carrying any availability date wins, with no primary-date fill-in",
        );
    }

    #[tokio::test]
    async fn get_movie_keeps_the_earliest_date_of_each_release_type() {
        let mut body = movie_body();
        body["release_dates"] = serde_json::json!({
            "results": [{
                "iso_3166_1": "US",
                "release_dates": [
                    { "type": 3, "release_date": "1999-10-15T00:00:00.000Z" },
                    { "type": 3, "release_date": "2000-02-01T00:00:00.000Z" },
                    { "type": 4, "release_date": "2000-04-11T00:00:00.000Z" },
                    { "type": 4, "release_date": "2001-09-01T00:00:00.000Z" },
                    { "type": 5, "release_date": "2000-06-06T00:00:00.000Z" },
                    { "type": 5, "release_date": "2002-01-01T00:00:00.000Z" }
                ]
            }]
        });
        assert_eq!(
            MovieDetail {
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "a re-release listed after the first release of its type never moves the date later",
        );
    }

    #[tokio::test]
    async fn get_movie_without_any_release_date_leaves_every_availability_date_empty() {
        let mut body = movie_body();
        body["release_date"] = serde_json::json!("");
        body.as_object_mut()
            .expect("the detail body is an object")
            .remove("release_dates");
        assert_eq!(
            MovieDetail {
                year: None,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                certification: None,
                ..fight_club_detail()
            },
            movie_detail_from(body).await,
            "a film with no date anywhere stays undated, so its gates fail closed",
        );
    }

    #[tokio::test]
    async fn get_movie_caches_and_hits_upstream_once() {
        let server = MockServer::start().await;
        // `.expect(1)` is the cache assertion: a second `get_movie` for the
        // same id must be served from cache, never reaching the upstream.
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TmdbId::try_from(550_i64).expect("id");
        let first = provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("first fetch");
        let second = provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("cache hit");
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn an_evicted_movie_is_fetched_again() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/3/movie/551"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
            .expect(1)
            .mount(&server)
            .await;
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, Url::parse(IMAGE_BASE).expect("image url"));
        let limiter = PerHostBucket::new(BucketConfig {
            capacity: NonZeroU32::new(40).expect("nonzero"),
            refill_period: Duration::from_secs(1),
        });
        let provider =
            TmdbProvider::assemble(config, limiter, test_util::fast_retry(3), NonZeroUsize::MIN)
                .expect("provider builds");
        let first = TmdbId::try_from(550_i64).expect("id");
        provider
            .get_movie(first, Freshness::Cached)
            .await
            .expect("first fetch");
        provider
            .get_movie(TmdbId::try_from(551_i64).expect("id"), Freshness::Cached)
            .await
            .expect("second movie takes the one slot");
        provider
            .get_movie(first, Freshness::Cached)
            .await
            .expect("evicted, fetched again");
    }

    #[tokio::test]
    async fn get_movie_refetches_after_ttl_expiry() {
        let server = MockServer::start().await;
        // Zero TTL: every call is stale, so both reach the upstream.
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
            .expect(2)
            .mount(&server)
            .await;
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let image = Url::parse(IMAGE_BASE).expect("image url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, image)
            .with_cache_ttl(Duration::ZERO);
        let provider =
            TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
        let id = TmdbId::try_from(550_i64).expect("id");
        provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("first fetch");
        provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect("second fetch (stale)");
    }

    #[tokio::test]
    async fn tmdb_retry_after_a_5xx_takes_a_new_rate_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
            .mount(&server)
            .await;
        let limiter = test_util::unrefilled_bucket(NonZeroU32::new(2).expect("nonzero"));
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base.clone(), Url::parse(IMAGE_BASE).expect("image url"));
        let provider = TmdbProvider::assemble(
            config,
            limiter.clone(),
            test_util::fast_retry(3),
            MOVIE_CACHE_CAPACITY,
        )
        .expect("provider builds");
        provider
            .get_movie(TmdbId::try_from(550_i64).expect("id"), Freshness::Cached)
            .await
            .expect("the retry succeeds");
        assert!(
            !test_util::has_a_token_left(&limiter, base.host()).await,
            "the first attempt and its retry each took one of the two tokens"
        );
    }

    #[tokio::test]
    async fn get_movie_by_imdb_resolves_then_fetches_detail() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{IMDB_ID}")))
            .and(query_param("external_source", "imdb_id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [{ "id": 550 }],
                "tv_results": []
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let imdb = ImdbId::try_from(IMDB_ID).expect("imdb id");
        let detail = provider
            .get_movie_by_imdb(&imdb)
            .await
            .expect("lookup succeeds")
            .expect("movie found");
        assert_eq!("Fight Club", detail.title);
    }

    #[tokio::test]
    async fn get_movie_by_imdb_empty_results_is_ok_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{IMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [],
                "tv_results": []
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let imdb = ImdbId::try_from(IMDB_ID).expect("imdb id");
        let result = provider
            .get_movie_by_imdb(&imdb)
            .await
            .expect("lookup succeeds");
        assert_eq!(None, result);
    }

    #[tokio::test]
    async fn find_movie_lists_the_movie_an_imdb_id_names() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{IMDB_ID}")))
            .and(query_param("external_source", "imdb_id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [{
                    "id": 550,
                    "title": "Fight Club",
                    "release_date": "1999-10-15",
                    "overview": "",
                    "poster_path": null
                }],
                "tv_results": []
            })))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let imdb = ImdbId::try_from(IMDB_ID).expect("imdb id");

        let found = provider.find_movie(&imdb).await.expect("lookup succeeds");

        assert_eq!(
            Some((
                TmdbId::try_from(550_u32).expect("tmdb id"),
                "Fight Club".to_owned(),
                Some(1999)
            )),
            found.map(|movie| (movie.tmdb_id, movie.title, movie.year)),
            "the find lists the movie by its tmdb id, title and year with no detail fetch",
        );
    }

    #[tokio::test]
    async fn unauthorized_maps_to_auth_failed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "status_code": 7,
                "status_message": "Invalid API key"
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_movie("anything", None)
            .await
            .expect_err("401 must error");
        assert!(
            matches!(err, MetadataError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn too_many_requests_maps_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_movie("anything", None)
            .await
            .expect_err("429 must error");
        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
    }

    #[tokio::test]
    async fn not_found_maps_to_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/999999"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "status_code": 34,
                "status_message": "The resource you requested could not be found."
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TmdbId::try_from(999_999_i64).expect("id");
        let err = provider
            .get_movie(id, Freshness::Cached)
            .await
            .expect_err("404 must error");
        assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
    }

    #[tokio::test]
    async fn server_error_retries_then_fails_unreachable() {
        let server = MockServer::start().await;
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_resp = Arc::clone(&counter);
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(move |_req: &Request| {
                counter_resp.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(500)
            })
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_movie("anything", None)
            .await
            .expect_err("persistent 500 must error");
        assert!(
            matches!(err, MetadataError::Unreachable { .. }),
            "got {err:?}"
        );
        assert_eq!(
            3,
            counter.load(Ordering::SeqCst),
            "the fast retry allows 3 attempts"
        );
    }

    #[tokio::test]
    async fn malformed_body_maps_to_malformed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 1,
                "results": [{ "id": 550 }]
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_movie("anything", None)
            .await
            .expect_err("missing title must error");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "got {err:?}"
        );
    }

    #[test]
    fn empty_api_key_is_rejected() {
        let err = TmdbConfig::new("   ".to_owned()).expect_err("blank key rejected");
        assert!(
            matches!(err, MetadataError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[test]
    fn config_debug_redacts_the_api_key() {
        let config = TmdbConfig::new("topsecret".to_owned()).expect("config");
        let rendered = format!("{config:?}");
        assert!(
            rendered.starts_with(r#"TmdbConfig { api_key: "<redacted>", region: "US", "#),
            "the key must print redacted: {rendered}",
        );
        assert!(
            !rendered.contains("topsecret"),
            "Debug must not leak the key: {rendered}",
        );
    }

    // If the client followed the redirect — as the default `Limited` policy does — the api_key query param would be replayed to the redirect target and the call would *succeed*.
    #[tokio::test]
    async fn redirect_is_not_followed_and_does_not_leak_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/redirect-target"))
            .expect(1)
            .mount(&server)
            .await;
        // If the redirect were followed, this would serve a successful body
        // (and receive the replayed api_key).
        Mock::given(method("GET"))
            .and(path("/redirect-target"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
            .expect(0)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_movie("anything", None)
            .await
            .expect_err("a redirect must not be followed; the call fails closed");
        assert!(
            matches!(err, MetadataError::Unreachable { .. }),
            "an unfollowed 3xx surfaces as a non-success upstream error, got {err:?}",
        );
    }

    #[tokio::test]
    #[ignore = "hits the live TMDB API; needs TMDB_API_KEY"]
    async fn live_tmdb_smoke() {
        let key = std::env::var("TMDB_API_KEY").expect("TMDB_API_KEY set for live smoke");
        let config = TmdbConfig::new(key).expect("config");
        let provider = TmdbProvider::create(config).expect("provider");
        let candidates = provider
            .search_movie("Fight Club", Some(1999))
            .await
            .expect("live search");
        assert!(!candidates.is_empty(), "live search returned no candidates");
        let detail = provider
            .get_movie(candidates[0].tmdb_id, Freshness::Cached)
            .await
            .expect("live get_movie");
        assert!(!detail.title.is_empty());
    }

    const TV_TMDB_ID: i64 = 1396;
    const TV_TVDB_ID: i64 = 81_189;

    fn tv_search_body() -> serde_json::Value {
        serde_json::json!({
            "page": 1,
            "results": [
                {
                    "id": TV_TMDB_ID,
                    "name": "Breaking Bad",
                    "original_name": "Breaking Bad",
                    "first_air_date": "2008-01-20",
                    "overview": "A chemistry teacher...",
                    "poster_path": "/poster.jpg"
                },
                {
                    "id": 273_181,
                    "name": "Untitled",
                    "first_air_date": "",
                    "overview": "",
                    "poster_path": null
                }
            ]
        })
    }

    fn tv_detail_body() -> serde_json::Value {
        serde_json::json!({
            "id": TV_TMDB_ID,
            "name": "Breaking Bad",
            "original_name": "Breaking Bad",
            "original_language": "en",
            "first_air_date": "2008-01-20",
            "overview": "A chemistry teacher...",
            "status": "Ended",
            "genres": [{ "id": 18, "name": "Drama" }, { "id": 80, "name": "Crime" }],
            "networks": [{ "id": 174, "name": "AMC" }],
            "poster_path": "/poster.jpg",
            "backdrop_path": "/backdrop.jpg",
            "seasons": [{ "season_number": 1 }],
            "external_ids": { "imdb_id": "tt0903747", "tvdb_id": TV_TVDB_ID },
            "videos": {
                "results": [
                    { "key": "bbtrailer", "site": "YouTube", "type": "Trailer", "official": true }
                ]
            },
            "content_ratings": {
                "results": [
                    { "iso_3166_1": "GB", "rating": "18" },
                    { "iso_3166_1": "US", "rating": "TV-MA" }
                ]
            },
            "aggregate_credits": {
                "cast": [
                    { "name": "Aaron Paul", "order": 1 },
                    { "name": "Bryan Cranston", "order": 0 }
                ]
            }
        })
    }

    fn find_tv_body() -> serde_json::Value {
        serde_json::json!({
            "movie_results": [],
            "tv_results": [{
                "id": TV_TMDB_ID,
                "name": "Breaking Bad",
                "first_air_date": "2008-01-20",
                "overview": "A chemistry teacher...",
                "poster_path": "/poster.jpg"
            }]
        })
    }

    #[tokio::test]
    async fn find_series_lists_the_series_another_catalogue_names() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .and(query_param("external_source", "tvdb_id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/3/find/tt0903747"))
            .and(query_param("external_source", "imdb_id"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "movie_results": [], "tv_results": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let tvdb = SeriesExternalId::Tvdb(TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"));
        let imdb = SeriesExternalId::Imdb(ImdbId::try_from("tt0903747").expect("imdb id"));

        let found = (
            provider.find_series(&tvdb).await.expect("tvdb find"),
            provider.find_series(&imdb).await.expect("imdb find"),
        );

        assert_eq!(
            (
                Some((
                    "Breaking Bad".to_owned(),
                    Some(2008),
                    Some(TmdbId::try_from(TV_TMDB_ID).expect("tmdb id")),
                )),
                None,
            ),
            (
                found
                    .0
                    .map(|series| (series.title, series.year, series.tmdb_id)),
                found.1,
            ),
            "a tvdb id lists its series and an imdb id TMDB links to none lists nothing",
        );
    }

    #[tokio::test]
    async fn search_tv_maps_candidates() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/tv"))
            .and(query_param("query", "breaking bad"))
            .and(query_param("first_air_date_year", "2008"))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_search_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let candidates = provider
            .search_series("breaking bad", Some(2008))
            .await
            .expect("search succeeds");
        assert_eq!(2, candidates.len());
        assert_eq!(
            TmdbId::try_from(TV_TMDB_ID).expect("id"),
            candidates[0].tmdb_id.expect("tmdb id"),
        );
        assert_eq!("Breaking Bad", candidates[0].title);
        assert_eq!(Some(2008), candidates[0].year);
        assert!(candidates[0].poster_url.is_some());
        // Empty/absent fields collapse to None on the second row.
        assert_eq!(None, candidates[1].year);
        assert_eq!(None, candidates[1].overview);
        assert_eq!(None, candidates[1].poster_url);
    }

    #[tokio::test]
    async fn search_tv_empty_results_is_ok_empty_vec() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/tv"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "page": 1, "results": [] })),
            )
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let candidates = provider
            .search_series("no such show", None)
            .await
            .expect("search succeeds");
        assert!(candidates.is_empty());
    }

    #[tokio::test]
    async fn get_series_full_resolves_tvdb_then_maps_detail() {
        let server = MockServer::start().await;
        // The tvdb id is first resolved to a tmdb id via /find, then the tv
        // record is fetched.
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .and(query_param("external_source", "tvdb_id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .and(query_param(
                "append_to_response",
                "external_ids,videos,content_ratings,aggregate_credits",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
            .expect(1)
            .mount(&server)
            .await;
        serve_season(&server, 1, season_answer(1, 1)).await;
        let provider = provider_for(&server);
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
        let detail = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("get_series_full succeeds")
            .detail;
        assert_eq!("Breaking Bad", detail.title);
        assert_eq!(Some("bbtrailer".to_owned()), detail.trailer_key);
        assert_eq!(
            vec!["Bryan Cranston".to_owned(), "Aaron Paul".to_owned()],
            detail.cast
        );
        assert_eq!(Some("TV-MA".to_owned()), detail.certification);
        assert_eq!(SeriesStatus::Ended, detail.status);
        assert_eq!(vec!["Drama".to_owned(), "Crime".to_owned()], detail.genres);
        assert_eq!(Some("AMC".to_owned()), detail.network);
        // The originating tvdb id and the resolved tmdb id are both recorded.
        assert_eq!(Some(id), detail.tvdb_id);
        assert_eq!(
            TmdbId::try_from(TV_TMDB_ID).expect("id"),
            detail.tmdb_id.expect("tmdb id"),
        );
        assert_eq!(
            Some(ImdbId::try_from("tt0903747").expect("imdb")),
            detail.imdb_id
        );
        assert!(detail.poster_url.is_some());
        assert!(detail.backdrop_url.is_some());
    }

    async fn tv_detail_with<F>(edit: F) -> SeriesDetail
    where
        F: FnOnce(&mut serde_json::Value),
    {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .mount(&server)
            .await;
        let mut body = tv_detail_body();
        edit(&mut body);
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        serve_season(&server, 1, season_answer(1, 1)).await;
        provider_for(&server)
            .get_series_full(
                TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
                Freshness::Cached,
            )
            .await
            .expect("get_series_full succeeds")
            .detail
    }

    #[tokio::test]
    async fn tv_detail_decodes_the_original_language() {
        let detail = tv_detail_with(|body| body["original_language"] = "ko".into()).await;

        assert_eq!(
            Some("ko".to_owned()),
            detail.original_language,
            "the tv record's original_language reaches the series detail as sent",
        );
    }

    #[tokio::test]
    async fn tv_detail_without_an_original_language_is_none() {
        let absent = tv_detail_with(|body| {
            body.as_object_mut()
                .expect("fixture is an object")
                .remove("original_language");
        })
        .await;
        let empty = tv_detail_with(|body| body["original_language"] = "".into()).await;

        assert_eq!(
            (None, None),
            (absent.original_language, empty.original_language),
            "an absent or empty original_language maps to an unknown one",
        );
    }

    #[tokio::test]
    async fn resolve_tvdb_from_tmdb_reads_only_the_external_ids_record() {
        let server = MockServer::start().await;
        // Only the series' external_ids record is served: the resolution reads
        // the TVDB cross-ref there, never the full tv record and its credits.
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}/external_ids")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": TV_TMDB_ID,
                "imdb_id": "tt0903747",
                "tvdb_id": TV_TVDB_ID
            })))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let tmdb_id = TmdbId::try_from(TV_TMDB_ID).expect("tmdb id");
        let resolved = provider
            .resolve_tvdb_from_tmdb(tmdb_id)
            .await
            .expect("resolve succeeds");
        assert_eq!(
            Some(TvdbId::try_from(TV_TVDB_ID).expect("tvdb id")),
            resolved,
        );
    }

    #[tokio::test]
    async fn resolve_tvdb_from_tmdb_returns_none_without_a_cross_ref() {
        let server = MockServer::start().await;
        // No tvdb cross-ref: TMDB renders an absent one as 0.
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}/external_ids")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": TV_TMDB_ID,
                "imdb_id": "tt0903747",
                "tvdb_id": 0
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let tmdb_id = TmdbId::try_from(TV_TMDB_ID).expect("tmdb id");
        let resolved = provider
            .resolve_tvdb_from_tmdb(tmdb_id)
            .await
            .expect("resolve succeeds");
        assert_eq!(None, resolved, "a zero cross-ref means no tvdb id");
    }

    #[tokio::test]
    async fn trending_movies_maps_candidates() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/trending/movie/week"))
            .and(query_param("api_key", "test-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let candidates = provider.trending_movies().await.expect("trending succeeds");
        assert_eq!(2, candidates.len());
        assert_eq!(550, candidates[0].tmdb_id.get());
        assert_eq!("Fight Club", candidates[0].title);
    }

    #[tokio::test]
    async fn trending_movies_caches_and_hits_upstream_once() {
        let server = MockServer::start().await;
        // `.expect(1)` is the cache assertion: the second call is served from the
        // in-process trending cache, never reaching the upstream.
        Mock::given(method("GET"))
            .and(path("/3/trending/movie/week"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let first = provider.trending_movies().await.expect("first fetch");
        let second = provider.trending_movies().await.expect("cache hit");
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn trending_movies_refetches_after_ttl_expiry() {
        let server = MockServer::start().await;
        // Zero TTL: every call is stale, so both reach the upstream.
        Mock::given(method("GET"))
            .and(path("/3/trending/movie/week"))
            .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
            .expect(2)
            .mount(&server)
            .await;
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let image = Url::parse(IMAGE_BASE).expect("image url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, image)
            .with_trending_cache_ttl(Duration::ZERO);
        let provider =
            TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
        provider.trending_movies().await.expect("first fetch");
        provider
            .trending_movies()
            .await
            .expect("second fetch (stale)");
    }

    #[tokio::test]
    async fn trending_tv_candidates_maps_and_caches() {
        let server = MockServer::start().await;
        // The series-trending source: TMDB-TV trending, mapped to candidates that
        // carry the tmdb id (the tvdb resolution happens in the series service).
        Mock::given(method("GET"))
            .and(path("/3/trending/tv/week"))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_search_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let first = provider
            .trending_tv_candidates()
            .await
            .expect("trending tv succeeds");
        assert_eq!(2, first.len());
        assert_eq!(
            TmdbId::try_from(TV_TMDB_ID).expect("id"),
            first[0].tmdb_id.expect("tmdb id"),
        );
        // The second call is served from cache.
        let second = provider.trending_tv_candidates().await.expect("cache hit");
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn resolve_tvdb_from_tmdb_unknown_id_is_ok_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "status_message": "not found"
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let tmdb_id = TmdbId::try_from(TV_TMDB_ID).expect("tmdb id");
        let resolved = provider
            .resolve_tvdb_from_tmdb(tmdb_id)
            .await
            .expect("an unknown tmdb id is Ok(None), not an error");
        assert_eq!(None, resolved);
    }

    #[tokio::test]
    async fn unknown_tv_status_maps_to_malformed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .mount(&server)
            .await;
        let mut body = tv_detail_body();
        body["status"] = serde_json::json!("Rumored");
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
        let err = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect_err("unknown status must error");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn get_series_full_maps_the_episodes_of_its_seasons() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}/season/1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "season_number": 1,
                "episodes": [
                    { "season_number": 1, "episode_number": 1, "name": "Pilot",
                      "air_date": "2008-01-20", "overview": "..." },
                    { "season_number": 1, "episode_number": 2, "name": "Cat's in the Bag...",
                      "air_date": null, "overview": "" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
        let episodes = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("get_series_full succeeds")
            .episodes;
        assert_eq!(2, episodes.len());
        assert_eq!(1, episodes[0].season_number);
        assert_eq!(1, episodes[0].episode_number);
        assert_eq!(Some("Pilot".to_owned()), episodes[0].title);
        assert!(episodes[0].aired_at.is_some());
        assert_eq!(None, episodes[1].aired_at);
        assert_eq!(None, episodes[1].overview);
    }

    #[tokio::test]
    async fn get_series_full_composes_detail_and_episodes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}/season/1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "season_number": 1,
                "episodes": [
                    { "season_number": 1, "episode_number": 1, "name": "Pilot",
                      "air_date": "2008-01-20", "overview": "..." }
                ]
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
        let full = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("full series");
        assert_eq!(
            ("Breaking Bad".to_owned(), vec![Some("Pilot".to_owned())]),
            (
                full.detail.title,
                full.episodes
                    .into_iter()
                    .map(|episode| episode.title)
                    .collect(),
            ),
            "the full series is the detail and the episodes",
        );
    }

    fn season_answer(number: u16, episodes: u16) -> ResponseTemplate {
        let episodes: Vec<serde_json::Value> = (1..=episodes)
            .map(
                |episode| serde_json::json!({ "season_number": number, "episode_number": episode }),
            )
            .collect();
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "season_number": number,
            "episodes": episodes
        }))
    }

    async fn serve_season(server: &MockServer, number: u16, answer: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}/season/{number}")))
            .respond_with(answer)
            .mount(server)
            .await;
    }

    async fn serve_series_of(server: &MockServer, seasons: &[u16]) {
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_body_of(seasons)))
            .mount(server)
            .await;
    }

    fn tv_body_of(seasons: &[u16]) -> serde_json::Value {
        let mut body = tv_detail_body();
        body["seasons"] = seasons
            .iter()
            .map(|number| serde_json::json!({ "season_number": number }))
            .collect();
        body
    }

    #[tokio::test]
    async fn get_series_full_lists_episodes_in_season_order_whichever_season_answers_first() {
        let server = MockServer::start().await;
        serve_series_of(&server, &[1, 2]).await;
        let late = season_answer(1, 2).set_delay(Duration::from_millis(100));
        serve_season(&server, 1, late).await;
        serve_season(&server, 2, season_answer(2, 1)).await;

        let full = provider_for(&server)
            .get_series_full(
                TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
                Freshness::Cached,
            )
            .await
            .expect("full series");

        assert_eq!(
            vec![(1, 1), (1, 2), (2, 1)],
            full.episodes
                .iter()
                .map(|episode| (episode.season_number, episode.episode_number))
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn get_series_full_fails_with_the_error_of_its_first_failed_season() {
        let server = MockServer::start().await;
        serve_series_of(&server, &[1, 2, 3]).await;
        serve_season(&server, 1, season_answer(1, 1)).await;
        let late = ResponseTemplate::new(401).set_delay(Duration::from_millis(100));
        serve_season(&server, 2, late).await;
        serve_season(&server, 3, ResponseTemplate::new(404)).await;

        let err = provider_for(&server)
            .get_series_full(
                TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
                Freshness::Cached,
            )
            .await
            .expect_err("a season that cannot be read fails the series");

        assert!(
            matches!(err, MetadataError::AuthFailed { .. }),
            "season 2's refusal is the answer, not season 3's: {err:?}"
        );
    }

    #[tokio::test]
    async fn get_series_full_asks_for_each_record_once() {
        let server = MockServer::start().await;
        serve_series_of(&server, &[1, 2]).await;
        serve_season(&server, 1, season_answer(1, 1)).await;
        serve_season(&server, 2, season_answer(2, 1)).await;

        provider_for(&server)
            .get_series_full(
                TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
                Freshness::Cached,
            )
            .await
            .expect("full series");

        let mut asked = asked_paths(&server).await;
        asked.sort_unstable();
        assert_eq!(
            vec![
                "/3/find/81189",
                "/3/tv/1396",
                "/3/tv/1396/season/1",
                "/3/tv/1396/season/2",
            ],
            asked,
        );
    }

    #[tokio::test]
    async fn get_series_full_sees_a_new_season_once_its_episodes_expired() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_body_of(&[1])))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        serve_series_of(&server, &[1, 2]).await;
        serve_season(&server, 1, season_answer(1, 1)).await;
        serve_season(&server, 2, season_answer(2, 1)).await;
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let image = Url::parse(IMAGE_BASE).expect("image url");
        let config = TmdbConfig {
            tv_episodes_cache_ttl: Duration::ZERO,
            ..TmdbConfig::new("test-key".to_owned())
                .expect("config")
                .with_base_urls(base, image)
        };
        let provider =
            TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");

        let mut seasons = Vec::new();
        for _read in 0..2 {
            let full = provider
                .get_series_full(id, Freshness::Cached)
                .await
                .expect("full series");
            seasons.push(full.season_numbers().into_iter().collect::<Vec<_>>());
        }

        assert_eq!(
            vec![vec![1], vec![1, 2]],
            seasons,
            "a cached detail hides no season TMDB lists since",
        );
        assert_eq!(
            1,
            asked_paths(&server)
                .await
                .iter()
                .filter(|asked| asked.starts_with("/3/find/"))
                .count(),
            "a cached series is not resolved again",
        );
    }

    #[tokio::test]
    async fn get_series_full_reads_eight_seasons_at_once() {
        let server = MockServer::start().await;
        let seasons: Vec<u16> = (1..=10).collect();
        serve_series_of(&server, &seasons).await;
        let withheld = season_answer(1, 1).set_delay(Duration::from_mins(1));
        serve_season(&server, 1, withheld).await;
        for number in 2..=10 {
            serve_season(&server, number, season_answer(number, 1)).await;
        }
        let provider = provider_for(&server);
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");

        let asked = tokio::select! {
            read = provider.get_series_full(id, Freshness::Cached) => {
                panic!("the read waits for its first season: {read:?}")
            }
            asked = tokio::time::timeout(Duration::from_secs(10), seasons_asked(&server, 8)) => {
                asked.expect("the seasons after the first are asked for while it is awaited")
            }
        };

        assert_eq!((1..=8).collect::<Vec<u16>>(), asked);
    }

    async fn asked_paths(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .map(|request| request.url.path().to_owned())
            .collect()
    }

    // The seasons asked for, once they are at least `count`.
    async fn seasons_asked(server: &MockServer, count: usize) -> Vec<u16> {
        let prefix = format!("/3/tv/{TV_TMDB_ID}/season/");
        loop {
            let mut asked: Vec<u16> = asked_paths(server)
                .await
                .iter()
                .filter_map(|path| path.strip_prefix(&prefix))
                .map(|number| number.parse().expect("a season number"))
                .collect();
            if count <= asked.len() {
                asked.sort_unstable();
                break asked;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn get_series_full_unknown_tvdb_id_maps_to_not_found() {
        let server = MockServer::start().await;
        // The find lookup returns no tv match → NotFound.
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [],
                "tv_results": []
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
        let err = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect_err("no tv match errors");
        assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
    }

    #[tokio::test]
    async fn get_series_full_caches_and_hits_upstream_once() {
        let server = MockServer::start().await;
        // Find, tv and the season are each expected exactly once; the second
        // read of the same tvdb id is served from cache.
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}/season/1")))
            .respond_with(season_answer(1, 1))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
        let first = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("first fetch");
        let second = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("cache hit");
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn get_series_full_refetches_after_ttl_expiry() {
        let server = MockServer::start().await;
        // Zero TV TTL: both calls reach upstream (find + tv each twice).
        Mock::given(method("GET"))
            .and(path(format!("/3/find/{TV_TVDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/tv/{TV_TMDB_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
            .expect(2)
            .mount(&server)
            .await;
        serve_season(&server, 1, season_answer(1, 1)).await;
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let image = Url::parse(IMAGE_BASE).expect("image url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, image)
            .with_tv_cache_ttl(Duration::ZERO);
        let provider =
            TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
        let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
        provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("first fetch");
        provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("second fetch (stale)");
    }

    #[tokio::test]
    async fn search_tv_unauthorized_maps_to_auth_failed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/tv"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_series("anything", None)
            .await
            .expect_err("401 must error");
        assert!(
            matches!(err, MetadataError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn search_tv_too_many_requests_maps_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/tv"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_series("anything", None)
            .await
            .expect_err("429 must error");
        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
    }

    #[tokio::test]
    async fn search_tv_server_error_retries_then_unreachable() {
        let server = MockServer::start().await;
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_resp = Arc::clone(&counter);
        Mock::given(method("GET"))
            .and(path("/3/search/tv"))
            .respond_with(move |_req: &Request| {
                counter_resp.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(500)
            })
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_series("anything", None)
            .await
            .expect_err("persistent 500 must error");
        assert!(
            matches!(err, MetadataError::Unreachable { .. }),
            "got {err:?}"
        );
        assert_eq!(
            3,
            counter.load(Ordering::SeqCst),
            "the fast retry allows 3 attempts"
        );
    }

    #[tokio::test]
    async fn search_tv_malformed_body_maps_to_malformed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/tv"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 1,
                "results": [{ "id": 1396 }]
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_series("anything", None)
            .await
            .expect_err("missing name must error");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    #[ignore = "hits the live TMDB API; needs TMDB_API_KEY"]
    async fn live_tmdb_tv_smoke() {
        let key = std::env::var("TMDB_API_KEY").expect("TMDB_API_KEY set for live smoke");
        let config = TmdbConfig::new(key).expect("config");
        let provider = TmdbProvider::create(config).expect("provider");
        let candidates = provider
            .search_series("Breaking Bad", Some(2008))
            .await
            .expect("live tv search");
        assert!(
            !candidates.is_empty(),
            "live tv search returned no candidates"
        );
    }

    async fn echoed_auth_failure() -> MetadataError {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(|request: &Request| {
                ResponseTemplate::new(401).set_body_string(format!(
                    r#"{{"status_code":7,"status_message":"Invalid API key: You must be granted a valid key.","request":"{}"}}"#,
                    request.url
                ))
            })
            .mount(&server)
            .await;
        provider_for(&server)
            .search_movie("anything", None)
            .await
            .expect_err("401 must error")
    }

    #[tokio::test]
    async fn an_auth_failure_strikes_the_echoed_api_key() {
        let err = echoed_auth_failure().await;
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains("test-key"),
            "the api key must be struck from the error: {rendered}"
        );
    }

    #[tokio::test]
    async fn an_auth_failure_keeps_tmdbs_own_message() {
        let err = echoed_auth_failure().await;
        let rendered = format!("{err} {err:?}");
        assert!(
            rendered.contains("Invalid API key: You must be granted a valid key."),
            "TMDB's own reason stays: {rendered}"
        );
    }
}
