//! MusicBrainz (Web Service v2) adapter implementing
//! [`MusicMetadataProviderCore`].
//!
//! # Rate limit — hard 1 req/sec, no burst
//! MusicBrainz's TOS caps automated clients at **one request per second** per
//! source, enforced by IP + User-Agent. There is deliberately **no burst** —
//! a capacity above 1 would let a wave of callers breach the published limit
//! and earn a block.
//!
//! # User-Agent
//! MusicBrainz **bans** the default `cider/<version>` UA (and any generic UA);
//! requests must carry a descriptive UA with a contact.
//!
//! # Errors
//! MusicBrainz's dominant throttle signal is **503** (not 429), so a 503 maps to
//! [`MetadataError::RateLimited`].
//!
//! # Caching
//! A record read by id answers from a bounded cache for 24 h,
//! sending no request; searches are never cached.

mod editions;
pub(crate) mod query;
mod wire;

use std::collections::HashSet;
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_core::{
    AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata, ArtistMetadataSearchResult, Editions,
    MbId, TrackMetadata,
};
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::RetryPolicy;
use serde::Deserialize;
use url::Url;

use crate::cache::TtlCache;
use crate::provider_http::{self, Requester, Status, StatusTable};
use crate::{
    Freshness, MetadataError, MusicMetadataProviderCore, ReleaseGroupLookup, TrackListings,
};

const PROVIDER_NAME: &str = "musicbrainz";

const DEFAULT_BASE_URL: &str = "https://musicbrainz.org/ws/2/";

// Start of the contact-only `cider ( <contact> )` User-Agent that Settings stores (`userAgentFor` in the SPA's `MetadataCard.tsx`).
const STORED_UA_PREFIX: &str = "cider (";
const WIRE_UA_PREFIX: &str = concat!("cider/", env!("CARGO_PKG_VERSION"), " (");

// The bucket holds exactly one token, refilled once per second — a hard 1 req/sec with no burst, so concurrent callers serialise onto a compliant stream and never breach the published limit.
const RATE_LIMIT_CAPACITY: NonZeroU32 = match NonZeroU32::new(1) {
    Some(cap) => cap,
    None => unreachable!(),
};
const CACHE_TTL: Duration = Duration::from_hours(24);
const ARTIST_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(1_024) {
    Some(capacity) => capacity,
    None => unreachable!(),
};
const DISCOGRAPHY_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(256) {
    Some(capacity) => capacity,
    None => unreachable!(),
};
const RELEASE_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(4_096) {
    Some(capacity) => capacity,
    None => unreachable!(),
};

const RATE_LIMIT_REFILL: Duration = Duration::from_secs(1);

// `cider_http::retry` does not honour `Retry-After`, so the base backoff is set to the 1-second MB window (the dominant throttle is a 503): a retry waits at least one window so it never deepens a throttle.
const MB_RETRY_POLICY: RetryPolicy = RetryPolicy {
    max_attempts: 3,
    base_backoff_ms: 1_000,
    max_backoff_ms: 4_000,
};

const PATH_ARTIST: &str = "artist";
const PATH_RELEASE_GROUP: &str = "release-group";
const PATH_RELEASE: &str = "release";
const PATH_RECORDING: &str = "recording";

const PARAM_FMT: &str = "fmt";
const FMT_JSON: &str = "json";
const PARAM_QUERY: &str = "query";
const PARAM_ARTIST: &str = "artist";
const PARAM_INC: &str = "inc";
const PARAM_LIMIT: &str = "limit";
const PARAM_RELEASE_GROUP: &str = "release-group";
const PARAM_OFFSET: &str = "offset";
const PARAM_RELEASE_GROUP_STATUS: &str = "release-group-status";
// The release groups MusicBrainz's own artist page shows: none holding only bootleg, promotional or pseudo-releases.
const STATUS_ARTIST_PAGE: &str = "website-default";

const INC_RELEASE_CANDIDATES: &str = "media+release-groups";
const INC_RELEASE_DETAIL: &str = "recordings+artist-credits+media";
const INC_ARTIST_LOOKUP: &str = "genres+url-rels";
const INC_RECORDING_RELEASES: &str = "releases+media";
const INC_RELEASE_LISTINGS: &str = "recordings";
const INC_RELEASE_GROUP_LOOKUP: &str = "artist-credits+releases";
const SEARCH_LIMIT: &str = "25";
// Upper bound on rows per browse page — MusicBrainz's browse maximum.
const BROWSE_LIMIT: &str = "100";
// 1000 releases, far above any real group, so a hostile `release-count` cannot keep the fetch paging.
const MAX_RELEASE_PAGES: usize = 10;
const MAX_RELEASE_GROUP_PAGES: usize = 10;
// The most release groups an artist may list; an artist listing more is refused whole.
const MAX_RELEASE_GROUPS: usize = 1_000;

// Far above any real `artist-credit[]` array, which names a handful of
// artists; a longer one is a hostile response, and its overflow is dropped.
const MAX_ARTIST_CREDIT_ENTRIES: usize = 64;

// MusicBrainz's statuses: an unknown MBID, and its throttle signals (503 is
// the dominant one, 429 the secondary).
const STATUSES: StatusTable = &[
    (404, Status::NotFound),
    (429, Status::RateLimited),
    (503, Status::RateLimited),
];

const RELEASE_STATUS_OFFICIAL: &str = "Official";
const RELEASE_STATUS_WITHDRAWN: &str = "Withdrawn";

/// Static configuration for the MusicBrainz provider, built once at startup.
#[derive(Debug, Clone)]
pub struct MusicBrainzConfig {
    /// Descriptive User-Agent sent on every request (MusicBrainz bans generic
    /// UAs). Validated non-empty at construction; advised to include a contact.
    pub user_agent: String,
    /// Base URL of the MusicBrainz WS/2 API. Overridable for tests; defaults to
    /// `DEFAULT_BASE_URL`.
    pub base_url: BaseUrl,
}

impl MusicBrainzConfig {
    /// Build a config from a User-Agent string, applying the documented
    /// defaults for every other field.
    ///
    /// # Errors
    /// Returns [`MetadataError::AuthFailed`] if the User-Agent is empty (MB
    /// rejects a request with no descriptive UA), or [`MetadataError::Other`]
    /// if the compiled-in default URL fails to parse (a build-time invariant).
    pub fn new(user_agent: String) -> Result<Self, MetadataError> {
        if user_agent.trim().is_empty() {
            return Err(MetadataError::AuthFailed {
                reason: "MusicBrainz user_agent is empty".to_owned(),
            });
        }
        let base_url = BaseUrl::parse(DEFAULT_BASE_URL).map_err(provider_http::into_other)?;
        Ok(Self {
            user_agent,
            base_url,
        })
    }

    /// Override the API base URL (used by the wiremock tests to point at the
    /// mock server).
    #[must_use]
    pub fn with_base_url(mut self, base_url: BaseUrl) -> Self {
        self.base_url = base_url;
        self
    }
}

fn wire_user_agent(configured: &str) -> String {
    configured.strip_prefix(STORED_UA_PREFIX).map_or_else(
        || configured.to_owned(),
        |contact| format!("{WIRE_UA_PREFIX}{contact}"),
    )
}

pub struct MusicBrainzProvider {
    config: MusicBrainzConfig,
    http: Requester,
    artists: TtlCache<MbId, ArtistMetadata>,
    artist_release_groups: TtlCache<MbId, Vec<AlbumMetadata>>,
    release_groups: TtlCache<MbId, ReleaseGroupLookup>,
    editions: TtlCache<MbId, Option<Editions>>,
    edition_tracks: TtlCache<MbId, Vec<TrackMetadata>>,
    recordings: TtlCache<MbId, Kept<RecordingLengths>>,
    listings: TtlCache<MbId, Kept<Vec<TrackMetadata>>>,
}

impl MusicBrainzProvider {
    /// # Errors
    /// Returns [`MetadataError::Other`] if the HTTP client's TLS backend fails
    /// to initialise.
    pub fn create(config: MusicBrainzConfig) -> Result<Self, MetadataError> {
        Self::create_with_retry(config, MB_RETRY_POLICY)
    }

    /// Construct a provider with an explicit retry policy (used by tests to
    /// shrink the backoff so a persistent-5xx assertion runs fast).
    ///
    /// # Errors
    /// Returns [`MetadataError::Other`] if the HTTP client's TLS backend fails
    /// to initialise.
    pub fn create_with_retry(
        config: MusicBrainzConfig,
        retry_policy: RetryPolicy,
    ) -> Result<Self, MetadataError> {
        Self::create_inner(config, retry_policy, RATE_LIMIT_REFILL)
    }

    // The single-token (no-burst) capacity is unchanged — only the period moves.
    #[cfg(test)]
    fn create_with_refill(
        config: MusicBrainzConfig,
        retry_policy: RetryPolicy,
        refill_period: Duration,
    ) -> Result<Self, MetadataError> {
        Self::create_inner(config, retry_policy, refill_period)
    }

    fn create_inner(
        config: MusicBrainzConfig,
        retry_policy: RetryPolicy,
        refill_period: Duration,
    ) -> Result<Self, MetadataError> {
        let limiter = PerHostBucket::new(BucketConfig {
            capacity: RATE_LIMIT_CAPACITY,
            refill_period,
        });
        // MusicBrainz bans the default `cider/<version>` UA — thread the
        // configured descriptive UA onto the wire or every request is blocked.
        // `RedirectPolicy::SameOriginOnly`: MusicBrainz WS/2 never legitimately
        // cross-host-redirects on these endpoints, so a cross-origin hop is a
        // hostile/compromised response. Stopping it closes the SSRF-reach edge
        // (a `302 Location: http://169.254.169.254/...` cannot be followed).
        Requester::build(
            Builder::new()
                .with_user_agent(wire_user_agent(&config.user_agent))
                .with_redirect_policy(RedirectPolicy::SameOriginOnly),
            limiter,
            retry_policy,
            STATUSES,
        )
        .map(|http| Self {
            config,
            http,
            artists: TtlCache::new(CACHE_TTL, ARTIST_CACHE_CAPACITY),
            artist_release_groups: TtlCache::new(CACHE_TTL, DISCOGRAPHY_CACHE_CAPACITY),
            release_groups: TtlCache::new(CACHE_TTL, RELEASE_CACHE_CAPACITY),
            editions: TtlCache::new(CACHE_TTL, RELEASE_CACHE_CAPACITY),
            edition_tracks: TtlCache::new(CACHE_TTL, RELEASE_CACHE_CAPACITY),
            recordings: TtlCache::new(CACHE_TTL, RELEASE_CACHE_CAPACITY),
            listings: TtlCache::new(CACHE_TTL, DISCOGRAPHY_CACHE_CAPACITY),
        })
    }

    fn request_url(&self, segments: &[&str], params: &[(&str, &str)]) -> Url {
        provider_http::endpoint(
            &self.config.base_url,
            segments,
            (PARAM_FMT, FMT_JSON),
            params,
        )
    }

    async fn release_group_releases(&self, mb_id: &MbId) -> Result<Vec<MbRelease>, MetadataError> {
        // The release browse, not the release-group lookup: the lookup lists at
        // most 25 releases and none of their media.
        let mut releases: Vec<MbRelease> = Vec::new();
        for _ in 0..MAX_RELEASE_PAGES {
            let offset = releases.len().to_string();
            let url = self.request_url(
                &[PATH_RELEASE],
                &[
                    (PARAM_RELEASE_GROUP, mb_id.as_str()),
                    (PARAM_INC, INC_RELEASE_CANDIDATES),
                    (PARAM_LIMIT, BROWSE_LIMIT),
                    (PARAM_OFFSET, &offset),
                ],
            );
            let value = self.http.get_json(&url).await?;
            let page: MbReleaseBrowse = provider_http::decode(value, "release browse")?;
            let last_page = page.releases.is_empty();
            releases.extend(page.releases);
            if last_page || page.release_count <= releases.len() {
                break;
            }
        }
        Ok(releases)
    }
}

#[async_trait]
impl MusicMetadataProviderCore for MusicBrainzProvider {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    async fn search_artist(
        &self,
        query: &str,
    ) -> Result<Vec<ArtistMetadataSearchResult>, MetadataError> {
        let url = self.request_url(
            &[PATH_ARTIST],
            &[(PARAM_QUERY, query), (PARAM_LIMIT, SEARCH_LIMIT)],
        );
        let value = self.http.get_json(&url).await?;
        let page: MbArtistSearch = provider_http::decode(value, "artist search")?;
        page.artists
            .into_iter()
            .map(wire::to_search_result)
            .collect()
    }

    async fn search_release_group(
        &self,
        query: &str,
    ) -> Result<Vec<AlbumMetadataSearchResult>, MetadataError> {
        let url = self.request_url(
            &[PATH_RELEASE_GROUP],
            &[(PARAM_QUERY, query), (PARAM_LIMIT, SEARCH_LIMIT)],
        );
        let value = self.http.get_json(&url).await?;
        let page: MbReleaseGroupSearch = provider_http::decode(value, "release-group search")?;
        page.release_groups
            .into_iter()
            .map(wire::to_album_search_result)
            .collect()
    }

    async fn get_artist_by_mbid(&self, mb_id: &MbId) -> Result<ArtistMetadata, MetadataError> {
        self.artists
            .get_or_fetch(mb_id.clone(), Freshness::Cached, || {
                self.fetch_artist(mb_id)
            })
            .await
    }

    async fn artist_release_groups(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<AlbumMetadata>, MetadataError> {
        self.artist_release_groups
            .get_or_fetch(mb_id.clone(), Freshness::Cached, || {
                self.fetch_artist_release_groups(mb_id)
            })
            .await
    }

    async fn credited_release_group(
        &self,
        artist: &MbId,
        release_group: &MbId,
    ) -> Result<Option<ReleaseGroupLookup>, MetadataError> {
        let lookup = self.fetch_release_group(release_group).await?;
        let credited = lookup.credited_artists().contains(artist);
        wire::to_release_group_lookup(lookup).map(|lookup| credited.then_some(lookup))
    }

    async fn release_group(&self, mb_id: &MbId) -> Result<ReleaseGroupLookup, MetadataError> {
        self.release_groups
            .get_or_fetch(mb_id.clone(), Freshness::Cached, || async {
                wire::to_release_group_lookup(self.fetch_release_group(mb_id).await?)
            })
            .await
    }

    async fn album_tracks(&self, mb_id: &MbId) -> Result<Vec<TrackMetadata>, MetadataError> {
        match self.release_group_editions(mb_id).await? {
            Some(editions) => self.edition_tracks(&editions.standard().id).await,
            None => Ok(Vec::new()),
        }
    }

    async fn release_group_editions(
        &self,
        mb_id: &MbId,
    ) -> Result<Option<Editions>, MetadataError> {
        self.editions
            .get_or_fetch(mb_id.clone(), Freshness::Cached, || {
                self.fetch_editions(mb_id)
            })
            .await
    }

    async fn edition_tracks(&self, release: &MbId) -> Result<Vec<TrackMetadata>, MetadataError> {
        self.edition_tracks
            .get_or_fetch(release.clone(), Freshness::Cached, || {
                self.fetch_edition_tracks(release)
            })
            .await
    }

    async fn recording_length(&self, recording: &MbId) -> Result<Option<i64>, MetadataError> {
        self.recording(recording)
            .await?
            .into_answer()
            .map(|lengths| lengths.own)
    }
}

#[async_trait]
impl TrackListings for MusicBrainzProvider {
    async fn release_group_listings(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<TrackMetadata>, MetadataError> {
        self.listings
            .get_or_fetch(mb_id.clone(), Freshness::Cached, || async {
                kept(
                    self.fetch_release_group_listings(mb_id).await,
                    mb_id,
                    "release group",
                )
            })
            .await?
            .into_answer()
    }

    async fn recording_listed_lengths(&self, recording: &MbId) -> Result<Vec<i64>, MetadataError> {
        self.recording(recording)
            .await?
            .into_answer()
            .map(|lengths| lengths.own.into_iter().chain(lengths.listed).collect())
    }
}

// An answer kept for the cache's time to live: an id MusicBrainz does not know
// and an answer that does not read are kept too, so a download walked again
// every tick asks for neither again.
#[derive(Debug, Clone)]
enum Kept<T> {
    Answered(T),
    Unknown,
    Unreadable(String),
}

impl<T> Kept<T> {
    fn into_answer(self) -> Result<T, MetadataError> {
        match self {
            Self::Answered(answer) => Ok(answer),
            Self::Unknown => Err(MetadataError::NotFound),
            Self::Unreadable(detail) => Err(MetadataError::Malformed { detail }),
        }
    }
}

// A rate limit or an unreachable provider stays an error, asked again later.
fn kept<T>(
    answer: Result<T, MetadataError>,
    id: &MbId,
    what: &'static str,
) -> Result<Kept<T>, MetadataError> {
    match answer {
        Ok(answer) => Ok(Kept::Answered(answer)),
        Err(MetadataError::NotFound) => Ok(Kept::Unknown),
        Err(MetadataError::Malformed { detail }) => {
            tracing::warn!(
                id = %id,
                lookup = what,
                detail = %cider_common::redact::log_excerpt(&detail),
                "musicbrainz answered a lookup cider cannot read; it lists nothing for a day",
            );
            Ok(Kept::Unreadable(detail))
        }
        Err(err) => Err(err),
    }
}

impl MusicBrainzProvider {
    async fn fetch_artist(&self, mb_id: &MbId) -> Result<ArtistMetadata, MetadataError> {
        let url = self.request_url(
            &[PATH_ARTIST, mb_id.as_str()],
            &[(PARAM_INC, INC_ARTIST_LOOKUP)],
        );
        let value = self.http.get_json(&url).await?;
        let artist: MbArtist = provider_http::decode(value, "artist lookup")?;
        wire::to_artist_metadata(artist)
    }

    async fn fetch_artist_release_groups(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<AlbumMetadata>, MetadataError> {
        let mut groups: Vec<MbReleaseGroup> = Vec::new();
        let mut ids: HashSet<String> = HashSet::new();
        let mut complete = false;
        for _ in 0..MAX_RELEASE_GROUP_PAGES {
            let offset = groups.len().to_string();
            let url = self.request_url(
                &[PATH_RELEASE_GROUP],
                &[
                    (PARAM_ARTIST, mb_id.as_str()),
                    (PARAM_RELEASE_GROUP_STATUS, STATUS_ARTIST_PAGE),
                    (PARAM_LIMIT, BROWSE_LIMIT),
                    (PARAM_OFFSET, &offset),
                ],
            );
            let value = self.http.get_json(&url).await?;
            let page: MbReleaseGroupBrowse = provider_http::decode(value, "release-group browse")?;
            check_release_group_page(&page, &offset, &mut ids)?;
            groups.extend(page.release_groups);
            complete = page.release_group_count <= groups.len();
            if complete {
                break;
            }
        }
        if complete {
            groups.into_iter().map(wire::to_album_metadata).collect()
        } else {
            // Pages shorter than `BROWSE_LIMIT` can leave a count within the bound
            // unreached after the last page; what they held is not the whole list.
            Err(MetadataError::Malformed {
                detail: format!(
                    "release-group browse: {MAX_RELEASE_GROUP_PAGES} pages held {} release groups, fewer than the artist lists",
                    groups.len()
                ),
            })
        }
    }

    async fn fetch_release_group(
        &self,
        mb_id: &MbId,
    ) -> Result<MbReleaseGroupLookup, MetadataError> {
        let url = self.request_url(
            &[PATH_RELEASE_GROUP, mb_id.as_str()],
            &[(PARAM_INC, INC_RELEASE_GROUP_LOOKUP)],
        );
        let value = self.http.get_json(&url).await?;
        provider_http::decode(value, "release-group lookup")
    }

    async fn fetch_editions(&self, mb_id: &MbId) -> Result<Option<Editions>, MetadataError> {
        let releases = self.release_group_releases(mb_id).await?;
        if releases.is_empty() {
            return Err(MetadataError::NotFound);
        }
        Self::rank_editions(&releases)
            .into_iter()
            .map(wire::to_edition_summary)
            .collect::<Result<Vec<_>, _>>()
            .map(Editions::new)
    }

    async fn fetch_edition_tracks(
        &self,
        release: &MbId,
    ) -> Result<Vec<TrackMetadata>, MetadataError> {
        let release_url = self.request_url(
            &[PATH_RELEASE, release.as_str()],
            &[(PARAM_INC, INC_RELEASE_DETAIL)],
        );
        let release_value = self.http.get_json(&release_url).await?;
        let detail: MbReleaseDetail = provider_http::decode(release_value, "release detail")?;
        Ok(wire::to_tracks(detail))
    }

    async fn recording(&self, recording: &MbId) -> Result<Kept<RecordingLengths>, MetadataError> {
        self.recordings
            .get_or_fetch(recording.clone(), Freshness::Cached, || async {
                kept(
                    self.fetch_recording(recording).await,
                    recording,
                    "recording",
                )
            })
            .await
    }

    // One lookup answers both the recording's own length and every release
    // track's, so the length fill and the import's listings share it.
    async fn fetch_recording(&self, recording: &MbId) -> Result<RecordingLengths, MetadataError> {
        let url = self.request_url(
            &[PATH_RECORDING, recording.as_str()],
            &[(PARAM_INC, INC_RECORDING_RELEASES)],
        );
        let value = self.http.get_json(&url).await?;
        provider_http::decode::<MbRecordingLookup>(value, "recording lookup").map(|lookup| {
            RecordingLengths {
                own: wire::clamp_duration_ms(lookup.length),
                listed: lookup
                    .releases
                    .into_iter()
                    .flat_map(|release| release.media)
                    .flat_map(|medium| medium.tracks)
                    .filter_map(|track| wire::clamp_duration_ms(track.length))
                    .collect(),
            }
        })
    }

    // Pages as `release_group_releases` does: a page carrying recordings holds
    // fewer releases than the limit asks (MusicBrainz caps its tracks).
    async fn fetch_release_group_listings(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<TrackMetadata>, MetadataError> {
        let mut read = 0;
        let mut tracks = Vec::new();
        for _ in 0..MAX_RELEASE_PAGES {
            let offset = read.to_string();
            let url = self.request_url(
                &[PATH_RELEASE],
                &[
                    (PARAM_RELEASE_GROUP, mb_id.as_str()),
                    (PARAM_INC, INC_RELEASE_LISTINGS),
                    (PARAM_LIMIT, BROWSE_LIMIT),
                    (PARAM_OFFSET, &offset),
                ],
            );
            let value = self.http.get_json(&url).await?;
            let page: MbReleaseListingBrowse =
                provider_http::decode(value, "release listing browse")?;
            let last_page = page.releases.is_empty();
            read += page.releases.len();
            tracks.extend(page.releases.into_iter().flat_map(wire::to_tracks));
            if last_page || page.release_count <= read {
                break;
            }
        }
        Ok(tracks)
    }
}

fn check_release_group_page(
    page: &MbReleaseGroupBrowse,
    offset: &str,
    ids: &mut HashSet<String>,
) -> Result<(), MetadataError> {
    let listed = page.release_group_count;
    if MAX_RELEASE_GROUPS < listed {
        Err(MetadataError::TooManyReleaseGroups {
            listed,
            limit: MAX_RELEASE_GROUPS,
        })
    } else if page.release_groups.is_empty() && ids.len() < listed {
        Err(MetadataError::Malformed {
            detail: format!(
                "release-group browse: the page at offset {offset} is empty, short of the {listed} release groups the artist lists"
            ),
        })
    } else {
        page.release_groups
            .iter()
            .find(|group| !ids.insert(group.id.clone()))
            .map_or(Ok(()), |group| {
                Err(MetadataError::Malformed {
                    detail: format!(
                        "release-group browse: the page at offset {offset} repeats release group {}",
                        group.id
                    ),
                })
            })
    }
}

// The MBID is decoded as a raw `String` and validated into [`MbId`] at the mapping boundary (`parse_mbid`), so a non-canonical upstream id surfaces as [`MetadataError::Malformed`] rather than requiring cider-core's `serde` feature here.
#[derive(Debug, Deserialize)]
struct MbArtistCore {
    id: String,
    name: String,
    #[serde(default, rename = "sort-name")]
    sort_name: Option<String>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    country: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MbArtistSearch {
    #[serde(default)]
    artists: Vec<MbArtistSearchRow>,
}

#[derive(Debug, Deserialize)]
struct MbArtistSearchRow {
    #[serde(flatten)]
    inner: MbArtistCore,
}

#[derive(Debug, Deserialize)]
struct MbArtist {
    id: String,
    name: String,
    #[serde(default, rename = "sort-name")]
    sort_name: Option<String>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    genres: Vec<MbGenre>,
    #[serde(default)]
    relations: Vec<MbRelation>,
}

#[derive(Debug, Deserialize)]
struct MbGenre {
    name: String,
}

#[derive(Debug, Deserialize)]
struct MbRelation {
    #[serde(default, rename = "type")]
    relation_type: Option<String>,
    #[serde(default)]
    url: Option<MbRelationUrl>,
}

#[derive(Debug, Deserialize)]
struct MbRelationUrl {
    #[serde(default)]
    resource: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MbReleaseGroupBrowse {
    // No serde default: without the count no page shows the list is whole.
    #[serde(rename = "release-group-count")]
    release_group_count: usize,
    #[serde(default, rename = "release-groups")]
    release_groups: Vec<MbReleaseGroup>,
}

#[derive(Debug, Deserialize)]
struct MbReleaseGroup {
    id: String,
    title: String,
    #[serde(default, rename = "primary-type")]
    primary_type: Option<String>,
    #[serde(default, rename = "secondary-types")]
    secondary_types: Vec<String>,
    #[serde(default, rename = "first-release-date")]
    first_release_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MbReleaseGroupSearch {
    #[serde(default, rename = "release-groups")]
    release_groups: Vec<MbCreditedReleaseGroup>,
}

#[derive(Debug, Deserialize)]
struct MbCreditedReleaseGroup {
    #[serde(flatten)]
    group: MbReleaseGroup,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
}

#[derive(Debug, Deserialize)]
struct MbReleaseGroupLookup {
    #[serde(flatten)]
    credited: MbCreditedReleaseGroup,
    // No serde default: a missing list must not read as a group with no release, which is listed.
    releases: Vec<MbReleaseStatus>,
}

impl MbReleaseGroupLookup {
    fn credited_artists(&self) -> Vec<MbId> {
        self.credited
            .artist_credit
            .iter()
            .take(MAX_ARTIST_CREDIT_ENTRIES)
            .filter_map(|credit| credit.artist.as_ref())
            .filter_map(|artist| MbId::try_from(artist.id.clone()).ok())
            .collect()
    }

    // The rule of the browse's `website-default`: a group with no release, or with a release of one
    // of these statuses or of none. It reads a group's first 25 releases alone, all a lookup holds.
    fn is_on_artist_pages(&self) -> bool {
        self.releases.is_empty()
            || self.releases.iter().any(|release| {
                matches!(
                    release.status.as_deref(),
                    None | Some(RELEASE_STATUS_OFFICIAL | RELEASE_STATUS_WITHDRAWN)
                )
            })
    }
}

#[derive(Debug, Deserialize)]
struct MbReleaseStatus {
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MbCreditedArtist {
    id: String,
}

#[derive(Debug, Deserialize)]
struct MbReleaseBrowse {
    #[serde(default, rename = "release-count")]
    release_count: usize,
    #[serde(default)]
    releases: Vec<MbRelease>,
}

#[derive(Debug, Deserialize)]
struct MbRelease {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    media: Vec<MbMediumSummary>,
    #[serde(default, rename = "release-group")]
    release_group: Option<MbReleaseGroup>,
}

#[derive(Debug, Deserialize)]
struct MbMediumSummary {
    #[serde(default)]
    format: Option<String>,
    #[serde(default, rename = "track-count")]
    track_count: u32,
}

#[derive(Debug, Deserialize)]
struct MbReleaseDetail {
    #[serde(default)]
    media: Vec<MbMedium>,
}

#[derive(Debug, Deserialize)]
struct MbMedium {
    #[serde(default = "default_disc_position")]
    position: u16,
    #[serde(default)]
    tracks: Vec<MbTrack>,
}

#[derive(Debug, Deserialize)]
struct MbTrack {
    // Display track number; a string because vinyl uses "A1" etc.
    #[serde(default)]
    number: Option<String>,
    #[serde(default = "default_disc_position")]
    position: u16,
    title: String,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<MbArtistCredit>,
    // Track length in milliseconds, when known.
    #[serde(default)]
    length: Option<i64>,
    #[serde(default)]
    recording: Option<MbRecording>,
}

#[derive(Debug, Deserialize)]
struct MbArtistCredit {
    name: String,
    #[serde(default)]
    joinphrase: String,
    #[serde(default)]
    artist: Option<MbCreditedArtist>,
}

#[derive(Debug, Deserialize)]
struct MbRecording {
    #[serde(default)]
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MbRecordingLookup {
    // Milliseconds, when known.
    #[serde(default)]
    length: Option<i64>,
    #[serde(default)]
    releases: Vec<MbRecordingRelease>,
}

// A release of a looked-up recording: each medium lists only the recording's
// own tracks.
#[derive(Debug, Deserialize)]
struct MbRecordingRelease {
    #[serde(default)]
    media: Vec<MbMedium>,
}

#[derive(Debug, Clone)]
struct RecordingLengths {
    own: Option<i64>,
    listed: Vec<i64>,
}

#[derive(Debug, Deserialize)]
struct MbReleaseListingBrowse {
    #[serde(default, rename = "release-count")]
    release_count: usize,
    #[serde(default)]
    releases: Vec<MbReleaseDetail>,
}

fn default_disc_position() -> u16 {
    1
}

#[cfg(test)]
mod test;
