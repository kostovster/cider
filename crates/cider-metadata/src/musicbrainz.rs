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

use std::collections::{HashMap, HashSet};
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_core::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata,
    ArtistMetadataSearchResult, CreditedArtist, EditionSummary, Editions, MbId, ReleaseType,
    TrackMetadata,
};
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::RetryPolicy;
use serde::Deserialize;
use url::Url;

use crate::cache::TtlCache;
use crate::provider_http::{self, Requester, Status, StatusTable};
use crate::util;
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

const FIELD_RGID: &str = "rgid";
const FIELD_REID: &str = "reid";
const ID_SEPARATOR: &str = " OR ";
const SPACED_INITIAL: &str = ". ";
const INITIAL: &str = ".";
const FIELD_RELEASE_GROUP: &str = "releasegroup";
const FIELD_ARTIST_NAME: &str = "artistname";
// Lifts the folder artist's release groups above same-titled ones by others,
// so they make the result page; the unscoped clause keeps those others.
const ARTIST_SCOPE_BOOST: u8 = 4;
const LUCENE_SPECIAL: &str = r#"+-&|!(){}[]^"~*?:\/"#;
const LUCENE_ESCAPE: char = '\\';
const WORD_SEPARATOR: &str = " ";

const INC_RELEASE_CANDIDATES: &str = "media+release-groups";
const INC_RELEASE_DETAIL: &str = "recordings+artist-credits+media";
const INC_ARTIST_LOOKUP: &str = "genres+url-rels";
const INC_RECORDING_RELEASES: &str = "releases+media";
const INC_RELEASE_LISTINGS: &str = "recordings";
const INC_RELEASE_GROUP_LOOKUP: &str = "artist-credits+releases";
const RELATION_WIKIDATA: &str = "wikidata";
const WIKIDATA_ENTITY_PREFIX: &str = "https://www.wikidata.org/wiki/";
const SEARCH_LIMIT: &str = "25";
// Upper bound on rows per browse page — MusicBrainz's browse maximum.
const BROWSE_LIMIT: &str = "100";
// 1000 releases, far above any real group, so a hostile `release-count` cannot keep the fetch paging.
const MAX_RELEASE_PAGES: usize = 10;
const MAX_RELEASE_GROUP_PAGES: usize = 10;
// The most release groups an artist may list; an artist listing more is refused whole.
const MAX_RELEASE_GROUPS: usize = 1_000;
const FORMAT_DIGITAL_MEDIA: &str = "Digital Media";
// Substring every compact-disc medium format carries (`CD`, `Enhanced CD`, `CD-R`, `SHM-CD`, `Hybrid SACD`).
const FORMAT_CD: &str = "CD";
const FULL_DATE_LEN: usize = "YYYY-MM-DD".len();
// `~` sorts after every digit and `-`.
const DATE_KEY_PAD: char = '~';

// Far above any real `artist-credit[]` array, which names a handful of
// artists; a longer one is a hostile response, and its overflow is dropped.
const MAX_ARTIST_CREDIT_ENTRIES: usize = 64;

// A real track length never approaches a day, so this is far above any genuine value while bounding a hostile/garbage response.
const MAX_DURATION_MS: i64 = 24 * 60 * 60 * 1_000;

// MusicBrainz's statuses: an unknown MBID, and its throttle signals (503 is
// the dominant one, 429 the secondary).
const STATUSES: StatusTable = &[
    (404, Status::NotFound),
    (429, Status::RateLimited),
    (503, Status::RateLimited),
];

const RELEASE_STATUS_OFFICIAL: &str = "Official";
const RELEASE_STATUS_WITHDRAWN: &str = "Withdrawn";

const PRIMARY_ALBUM: &str = "Album";
const PRIMARY_EP: &str = "EP";
const PRIMARY_SINGLE: &str = "Single";
// A present secondary type overrides the primary mapping where it is more specific (a "Compilation" album is a [`ReleaseType::Compilation`]).
const SECONDARY_COMPILATION: &str = "Compilation";
const SECONDARY_LIVE: &str = "Live";
const SECONDARY_SOUNDTRACK: &str = "Soundtrack";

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

    // The releases that list a track, the standard edition first: the best tier
    // by Official status, then all-CD or digital media, then no variant marking
    // (`MbRelease::is_variant`); within a tier the most common track count, then
    // the earliest date, then the lowest MBID. A vinyl pressing re-slots a
    // one-disc album onto sides and a deluxe or box edition adds tracks, so
    // neither defines the album's tracklist while an unmarked CD or digital
    // edition exists; a marked CD or digital edition outranks unmarked vinyl.
    fn rank_editions(releases: &[MbRelease]) -> Vec<&MbRelease> {
        let mut listed: Vec<&MbRelease> = releases
            .iter()
            .filter(|release| 0 < release.track_count())
            .collect();
        let mut count_frequency: HashMap<(PickTier, u32), usize> = HashMap::new();
        for release in &listed {
            *count_frequency
                .entry((release.tier(), release.track_count()))
                .or_default() += 1;
        }
        let frequency = |release: &MbRelease| {
            count_frequency
                .get(&(release.tier(), release.track_count()))
                .copied()
                .unwrap_or_default()
        };
        listed.sort_by(|a, b| {
            a.tier()
                .cmp(&b.tier())
                .then_with(|| frequency(b).cmp(&frequency(a)))
                .then_with(|| a.date_key().cmp(&b.date_key()))
                .then_with(|| a.id.cmp(&b.id))
        });
        listed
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
        page.artists.into_iter().map(to_search_result).collect()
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
            .map(to_album_search_result)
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
        to_release_group_lookup(lookup).map(|lookup| credited.then_some(lookup))
    }

    async fn release_group(&self, mb_id: &MbId) -> Result<ReleaseGroupLookup, MetadataError> {
        self.release_groups
            .get_or_fetch(mb_id.clone(), Freshness::Cached, || async {
                to_release_group_lookup(self.fetch_release_group(mb_id).await?)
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
        to_artist_metadata(artist)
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
            groups.into_iter().map(to_album_metadata).collect()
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
            .map(to_edition_summary)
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
        Ok(to_tracks(detail))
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
                own: clamp_duration_ms(lookup.length),
                listed: lookup
                    .releases
                    .into_iter()
                    .flat_map(|release| release.media)
                    .flat_map(|medium| medium.tracks)
                    .filter_map(|track| clamp_duration_ms(track.length))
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
            tracks.extend(page.releases.into_iter().flat_map(to_tracks));
            if last_page || page.release_count <= read {
                break;
            }
        }
        Ok(tracks)
    }
}

/// What a release-group search asks for: titles, artist names and ids.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReleaseGroupTerms<'terms> {
    pub albums: &'terms [&'terms str],
    pub artists: &'terms [&'terms str],
    pub release_groups: &'terms [MbId],
    pub releases: &'terms [MbId],
}

/// The release-group search query for `terms`; `None` when they ask for nothing.
///
/// It finds the release groups titled like an album, those crediting an artist
/// (or a spelling of one with its dotted initials joined) ranked first, and the
/// tagged release groups and releases' groups whatever their title. Lucene
/// special characters in the words are escaped.
#[must_use]
pub(crate) fn release_group_query(terms: &ReleaseGroupTerms<'_>) -> Option<String> {
    let title = lucene_words(terms.albums.iter().copied());
    let named = (!title.is_empty()).then(|| {
        let artist_words = lucene_words(terms.artists.iter().flat_map(|artist| spellings(artist)));
        if artist_words.is_empty() {
            format!("{FIELD_RELEASE_GROUP}:({title})")
        } else {
            format!(
                "({FIELD_RELEASE_GROUP}:({title}) AND {FIELD_ARTIST_NAME}:({artist_words}))^{ARTIST_SCOPE_BOOST} \
                 OR {FIELD_RELEASE_GROUP}:({title})"
            )
        }
    });
    let ids = release_group_id_query(terms.release_groups, terms.releases);
    match (ids, named) {
        (Some(ids), Some(named)) => Some(format!("{ids} OR {named}")),
        (ids, named) => ids.or(named),
    }
}

/// The query for the release groups `release_groups` and those holding
/// `releases`; `None` when both are empty.
#[must_use]
pub(crate) fn release_group_id_query(release_groups: &[MbId], releases: &[MbId]) -> Option<String> {
    let clauses: Vec<String> = [(FIELD_RGID, release_groups), (FIELD_REID, releases)]
        .into_iter()
        .filter_map(|(field, ids)| id_clause(field, ids))
        .collect();
    (!clauses.is_empty()).then(|| clauses.join(ID_SEPARATOR))
}

/// Whether the artist `name` is also searched under another spelling.
#[must_use]
pub(crate) fn is_spelled_otherwise(name: &str) -> bool {
    name.contains(SPACED_INITIAL)
}

fn id_clause(field: &str, ids: &[MbId]) -> Option<String> {
    match ids {
        [] => None,
        [only] => Some(format!("{field}:{}", only.as_str())),
        many => Some(format!(
            "{field}:({})",
            many.iter()
                .map(MbId::as_str)
                .collect::<Vec<_>>()
                .join(ID_SEPARATOR)
        )),
    }
}

// `J. Phlip` is indexed as `J.Phlip`, which the spaced words do not find.
fn spellings(name: &str) -> Vec<String> {
    let written = name.to_owned();
    if !is_spelled_otherwise(name) {
        return vec![written];
    }
    let joined = name.replace(SPACED_INITIAL, INITIAL);
    let squeezed: String = name.chars().filter(|ch| ch.is_alphanumeric()).collect();
    vec![written, joined, squeezed]
}

fn lucene_words<I, S>(texts: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    texts
        .into_iter()
        .flat_map(|text| {
            text.as_ref()
                .split_whitespace()
                .map(lucene_escaped)
                .collect::<Vec<_>>()
        })
        .filter(|word| seen.insert(word.to_lowercase()))
        .collect::<Vec<_>>()
        .join(WORD_SEPARATOR)
}

fn lucene_escaped(word: &str) -> String {
    word.chars()
        .fold(String::with_capacity(word.len()), |mut escaped, c| {
            if LUCENE_SPECIAL.contains(c) {
                escaped.push(LUCENE_ESCAPE);
            }
            escaped.push(c);
            escaped
        })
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

// A hostile or buggy upstream must not store a malformed id.
fn parse_mbid(raw: String, context: &str) -> Result<MbId, MetadataError> {
    MbId::try_from(raw).map_err(|err| MetadataError::Malformed {
        detail: format!("{context}: {err}"),
    })
}

fn to_search_result(
    artist: MbArtistSearchRow,
) -> Result<ArtistMetadataSearchResult, MetadataError> {
    Ok(ArtistMetadataSearchResult {
        mb_id: parse_mbid(artist.inner.id, "artist search mbid")?,
        name: util::clamp_title(artist.inner.name),
        sort_name: opt_text(artist.inner.sort_name),
        disambiguation: opt_text(artist.inner.disambiguation),
        country: opt_text(artist.inner.country),
    })
}

fn to_artist_metadata(artist: MbArtist) -> Result<ArtistMetadata, MetadataError> {
    let wikidata_qid = extract_wikidata_qid(&artist.relations);
    Ok(ArtistMetadata {
        mb_id: parse_mbid(artist.id, "artist lookup mbid")?,
        name: util::clamp_title(artist.name),
        sort_name: opt_text(artist.sort_name),
        disambiguation: opt_text(artist.disambiguation),
        country: opt_text(artist.country),
        genres: util::cap_genres(artist.genres.into_iter().map(|genre| genre.name).collect()),
        wikidata_qid,
    })
}

fn extract_wikidata_qid(relations: &[MbRelation]) -> Option<String> {
    relations
        .iter()
        .filter(|relation| relation.relation_type.as_deref() == Some(RELATION_WIKIDATA))
        .find_map(|relation| {
            let resource = relation.url.as_ref()?.resource.as_deref()?;
            resource
                .strip_prefix(WIKIDATA_ENTITY_PREFIX)
                .filter(|qid| !qid.is_empty())
                .map(str::to_owned)
        })
}

fn to_album_search_result(
    row: MbCreditedReleaseGroup,
) -> Result<AlbumMetadataSearchResult, MetadataError> {
    let credit = album_credit(row.artist_credit);
    Ok(AlbumMetadataSearchResult {
        mb_id: parse_mbid(row.group.id, "release-group search mbid")?,
        title: util::clamp_title(row.group.title),
        release_type: map_release_type(
            row.group.primary_type.as_deref(),
            &row.group.secondary_types,
        ),
        year: row
            .group
            .first_release_date
            .as_deref()
            .and_then(parse_partial_year),
        credit,
    })
}

fn album_credit(credits: Vec<MbArtistCredit>) -> Option<AlbumCredit> {
    let line = util::clamp_title(join_artist_credit(&credits));
    let artists = credits
        .into_iter()
        .take(MAX_ARTIST_CREDIT_ENTRIES)
        .filter_map(credited_artist)
        .collect();
    AlbumCredit::new(line, artists)
}

// An entry whose artist id is not canonical stays in the credit line but is
// no add key, so it is left out rather than failing the page.
fn credited_artist(credit: MbArtistCredit) -> Option<CreditedArtist> {
    let mb_id = MbId::try_from(credit.artist?.id).ok()?;
    opt_text(Some(credit.name)).map(|name| CreditedArtist { mb_id, name })
}

fn to_release_group_lookup(
    lookup: MbReleaseGroupLookup,
) -> Result<ReleaseGroupLookup, MetadataError> {
    let listed_for = if lookup.is_on_artist_pages() {
        lookup.credited_artists()
    } else {
        Vec::new()
    };
    to_album_metadata(lookup.credited.group).map(|album| ReleaseGroupLookup { album, listed_for })
}

fn to_album_metadata(group: MbReleaseGroup) -> Result<AlbumMetadata, MetadataError> {
    Ok(AlbumMetadata {
        mb_id: parse_mbid(group.id, "release-group mbid")?,
        title: util::clamp_title(group.title),
        release_type: map_release_type(group.primary_type.as_deref(), &group.secondary_types),
        year: group
            .first_release_date
            .as_deref()
            .and_then(parse_partial_year),
    })
}

fn to_edition_summary(release: &MbRelease) -> Result<EditionSummary, MetadataError> {
    parse_mbid(release.id.clone(), "edition mbid").map(|id| EditionSummary {
        id,
        media_track_counts: release
            .media
            .iter()
            .map(|medium| medium.track_count)
            .collect(),
    })
}

fn to_tracks(release: MbReleaseDetail) -> Vec<TrackMetadata> {
    let mut tracks = Vec::new();
    for medium in release.media {
        let disc_number = medium.position;
        for track in medium.tracks {
            // A non-canonical recording id is optional metadata, not a reason to
            // fail the whole album: validate it and drop it to `None` if bad.
            let recording_mbid = track
                .recording
                .and_then(|recording| recording.id)
                .and_then(|raw| MbId::try_from(raw).ok());
            tracks.push(TrackMetadata {
                mb_id: recording_mbid,
                disc_number,
                track_number: parse_track_number(track.number.as_deref(), track.position),
                title: util::clamp_title(track.title),
                artist_credit: util::clamp_title(join_artist_credit(&track.artist_credit)),
                duration_ms: clamp_duration_ms(track.length),
            });
        }
    }
    tracks
}

fn map_release_type(primary: Option<&str>, secondary: &[String]) -> ReleaseType {
    if secondary.iter().any(|s| s == SECONDARY_SOUNDTRACK) {
        return ReleaseType::Soundtrack;
    }
    if secondary.iter().any(|s| s == SECONDARY_LIVE) {
        return ReleaseType::Live;
    }
    if secondary.iter().any(|s| s == SECONDARY_COMPILATION) {
        return ReleaseType::Compilation;
    }
    match primary {
        Some(PRIMARY_ALBUM) => ReleaseType::Album,
        Some(PRIMARY_EP) => ReleaseType::Ep,
        Some(PRIMARY_SINGLE) => ReleaseType::Single,
        _ => ReleaseType::Other,
    }
}

fn join_artist_credit(credits: &[MbArtistCredit]) -> String {
    let mut out = String::new();
    for credit in credits.iter().take(MAX_ARTIST_CREDIT_ENTRIES) {
        out.push_str(&credit.name);
        out.push_str(&credit.joinphrase);
    }
    out
}

fn clamp_duration_ms(length: Option<i64>) -> Option<i64> {
    length.filter(|&ms| (0..=MAX_DURATION_MS).contains(&ms))
}

fn parse_track_number(number: Option<&str>, position: u16) -> u16 {
    number
        .and_then(|raw| raw.parse::<u16>().ok())
        .unwrap_or(position)
}

// TMDB's full-date parser would drop a bare-year value, so this reads only the leading 4-digit year.
fn parse_partial_year(raw: &str) -> Option<u16> {
    let year_part = raw.split('-').next()?;
    if year_part.len() != 4 || !year_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    year_part.parse::<u16>().ok()
}

fn opt_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .map(util::clamp_title)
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

    // The rule of the browse's `website-default`: a group with a release of one of these statuses,
    // or none of whose releases has a status. It reads a group's first 25 releases alone, all a
    // lookup holds.
    fn is_on_artist_pages(&self) -> bool {
        self.releases.iter().any(|release| {
            matches!(
                release.status.as_deref(),
                Some(RELEASE_STATUS_OFFICIAL | RELEASE_STATUS_WITHDRAWN)
            )
        }) || self.releases.iter().all(|release| release.status.is_none())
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

impl MbRelease {
    fn track_count(&self) -> u32 {
        self.media
            .iter()
            .fold(0, |sum, medium| sum.saturating_add(medium.track_count))
    }

    fn tier(&self) -> PickTier {
        let cd_or_digital = !self.media.is_empty()
            && self.media.iter().all(|medium| {
                medium.format.as_deref().is_some_and(|format| {
                    format == FORMAT_DIGITAL_MEDIA || format.contains(FORMAT_CD)
                })
            });
        PickTier {
            not_official: self.status.as_deref() != Some(RELEASE_STATUS_OFFICIAL),
            not_cd_or_digital: !cd_or_digital,
            variant: self.is_variant(),
        }
    }

    // The marking itself decides, not a vocabulary of edition words, which would miss the open-ended ones (`Unmixed`, `Streaming version`).
    fn is_variant(&self) -> bool {
        let disambiguated = self
            .disambiguation
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
        let retitled = self.release_group.as_ref().is_some_and(|group| {
            cider_core::clean_title(&self.title).to_lowercase()
                != cider_core::clean_title(&group.title).to_lowercase()
        });
        disambiguated || retitled
    }

    // A partial date (`1998`, `1998-10`) pads past every full date it covers, and a missing date sorts last, so a dated standard edition is never outranked by a vaguer entry of the same year.
    fn date_key(&self) -> String {
        let date = self.date.as_deref().unwrap_or_default();
        let mut key = date.to_owned();
        key.extend(std::iter::repeat_n(
            DATE_KEY_PAD,
            FULL_DATE_LEN.saturating_sub(date.len()),
        ));
        key
    }
}

// The least tier is best. Each field is `true` when the release falls short on it, and an earlier field outweighs every later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct PickTier {
    not_official: bool,
    not_cd_or_digital: bool,
    variant: bool,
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use cider_common::base_url::BaseUrl;
    use cider_core::{
        AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, CreditedArtist, EditionSummary,
        Editions, MbId, ReleaseType,
    };
    use cider_http::test_util;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{
        INC_RELEASE_GROUP_LOOKUP, MAX_RELEASE_PAGES, MusicBrainzConfig, MusicBrainzProvider,
        ReleaseGroupTerms, release_group_query,
    };
    use crate::{MetadataError, MusicMetadataProviderCore, ReleaseGroupLookup, TrackListings};

    const ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const RG_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";
    const RG_MBID_B: &str = "1b022e01-4da6-387b-8658-8678046e4cef";
    const RG_MBID_C: &str = "3c1e5d2a-7b49-4f0e-9a6d-8e2f4b7c1d05";
    const RELEASE_MBID: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
    const RELEASE_MBID_B: &str = "c0d8e1a2-3b4c-5d6e-7f80-91a2b3c4d5e6";
    const RECORDING_MBID: &str = "f970f1e0-0be9-4fa8-9f3d-6a8d9c3f8e2a";
    const UA: &str = "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";
    const ANASSA_RG_MBID: &str = "bdcdf1bc-b979-4489-8aa2-e01200ba358d";
    const BILLA_QAUSE_MBID: &str = "a6c6350d-8502-4488-acd2-7695710e783b";
    const DRIPS_ZACHEER_MBID: &str = "c451b649-9889-417b-a40b-4e1a107b78ff";
    const MODERATOR_MBID: &str = "ca021a3e-be81-499b-b225-3c77cf944aea";
    const MONONOME_MBID: &str = "02a2123f-b901-4bed-9b33-ee114ed79018";
    const AMAZING_RG_MBID: &str = "53ba962d-e7f2-458a-a7fe-af3d9ae510ed";
    const VOLTAGE_MBID: &str = "cabad801-2306-46e0-a01d-dc1fd030f1d9";
    const SHY_FX_MBID: &str = "ee459bd7-9768-4cc2-9452-a09700c4aeaa";

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("fixture mbid")
    }

    fn config_for(server: &MockServer) -> MusicBrainzConfig {
        let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("base url");
        MusicBrainzConfig::new(UA.to_owned())
            .expect("config")
            .with_base_url(base)
    }

    fn provider_for(server: &MockServer) -> MusicBrainzProvider {
        MusicBrainzProvider::create_with_retry(config_for(server), test_util::fast_retry(3))
            .expect("provider builds")
    }

    // Fast enough that re-acquiring a token before each retried attempt does not add real wall-clock waits, so a persistent-5xx assertion stays fast and non-flaky.
    const FAST_REFILL: Duration = Duration::from_millis(5);

    fn provider_fast_refill(server: &MockServer) -> MusicBrainzProvider {
        MusicBrainzProvider::create_with_refill(
            config_for(server),
            test_util::fast_retry(3),
            FAST_REFILL,
        )
        .expect("provider builds")
    }

    // Well above a localhost round-trip, so a bucket that let two requests through in one window shows them inside it, and well below the 1 s production ceiling.
    const SPACING_REFILL: Duration = Duration::from_millis(400);

    fn provider_spacing_refill(server: &MockServer) -> Arc<MusicBrainzProvider> {
        Arc::new(
            MusicBrainzProvider::create_with_refill(
                config_for(server),
                test_util::fast_retry(3),
                SPACING_REFILL,
            )
            .expect("provider builds"),
        )
    }

    async fn mount_arrival_recorder(
        server: &MockServer,
        response: ResponseTemplate,
    ) -> Arc<Mutex<Vec<Instant>>> {
        let arrivals = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&arrivals);
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .respond_with(move |_req: &Request| {
                recorder.lock().expect("arrivals lock").push(Instant::now());
                response.clone()
            })
            .mount(server)
            .await;
        arrivals
    }

    // Only lower bounds are checked: a loaded runner can delay a request but never make it early, so this cannot flake, while a bucket releasing two requests in one window fails it.
    fn assert_one_per_window(expected: usize, start: Instant, arrivals: &Mutex<Vec<Instant>>) {
        let mut arrivals = arrivals.lock().expect("arrivals lock").clone();
        arrivals.sort_unstable();
        assert_eq!(
            expected,
            arrivals.len(),
            "exactly {expected} requests reach the mock server"
        );
        let mut floor = Duration::ZERO;
        for (k, arrival) in arrivals.iter().enumerate() {
            let offset = arrival.duration_since(start);
            assert!(
                offset >= floor,
                "request {k} lands no earlier than its window opens, {floor:?} after start; \
                 it landed {offset:?} after start"
            );
            floor += SPACING_REFILL;
        }
    }

    fn artist_search_body() -> serde_json::Value {
        serde_json::json!({
            "created": "2024-01-01T00:00:00.000Z",
            "count": 2,
            "offset": 0,
            "artists": [
                {
                    "id": ARTIST_MBID,
                    "name": "Radiohead",
                    "sort-name": "Radiohead",
                    "disambiguation": "UK rock band",
                    "country": "GB",
                    "score": 100
                },
                {
                    "id": "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d",
                    "name": "Sparse Artist",
                    "score": 50
                }
            ]
        })
    }

    fn artist_lookup_body() -> serde_json::Value {
        serde_json::json!({
            "id": ARTIST_MBID,
            "name": "Radiohead",
            "sort-name": "Radiohead",
            "disambiguation": "UK rock band",
            "country": "GB",
            "type": "Group",
            "genres": [
                { "name": "alternative rock", "count": 12 },
                { "name": "art rock", "count": 7 }
            ]
        })
    }

    fn release_group_browse_body() -> serde_json::Value {
        serde_json::json!({
            "release-group-count": 2,
            "release-groups": [
                {
                    "id": RG_MBID,
                    "title": "OK Computer",
                    "primary-type": "Album",
                    "first-release-date": "1997-05-21"
                },
                {
                    "id": "1b022e01-4da6-387b-8658-8678046e4cef",
                    "title": "Live Album",
                    "primary-type": "Album",
                    "secondary-types": ["Live"],
                    "first-release-date": "2001"
                }
            ]
        })
    }

    fn release_group_releases_body() -> serde_json::Value {
        let row = |id: &str, status: &str, date: &str| {
            serde_json::json!({
                "id": id,
                "title": "OK Computer",
                "status": status,
                "date": date,
                "disambiguation": "",
                "media": [{ "position": 1, "format": "CD", "track-count": 12 }],
                "release-group": { "id": RG_MBID, "title": "OK Computer" }
            })
        };
        serde_json::json!({
            "release-count": 2,
            "release-offset": 0,
            "releases": [
                row(RELEASE_MBID_B, "Promotion", "1996-01-01"),
                row(RELEASE_MBID, "Official", "1997-05-21")
            ]
        })
    }

    fn single_artist_release_body() -> serde_json::Value {
        serde_json::json!({
            "id": RELEASE_MBID,
            "title": "OK Computer",
            "media": [
                {
                    "position": 1,
                    "tracks": [
                        {
                            "number": "1",
                            "position": 1,
                            "title": "Airbag",
                            "length": 284_000,
                            "recording": { "id": RECORDING_MBID, "title": "Airbag" },
                            "artist-credit": [{ "name": "Radiohead", "joinphrase": "" }]
                        },
                        {
                            "number": "2",
                            "position": 2,
                            "title": "Paranoid Android",
                            "length": 383_000,
                            "artist-credit": [{ "name": "Radiohead", "joinphrase": "" }]
                        }
                    ]
                }
            ]
        })
    }

    #[tokio::test]
    async fn search_artist_maps_candidates() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .and(query_param("fmt", "json"))
            .and(query_param("query", "radiohead"))
            .respond_with(ResponseTemplate::new(200).set_body_json(artist_search_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let results = provider.search_artist("radiohead").await.expect("search");
        assert_eq!(2, results.len());
        assert_eq!(ARTIST_MBID, results[0].mb_id.as_str());
        assert_eq!("Radiohead", results[0].name);
        assert_eq!(Some("GB".to_owned()), results[0].country);
        // The sparse row deserialises with only the mandatory fields present.
        assert_eq!("Sparse Artist", results[1].name);
        assert_eq!(None, results[1].country);
        assert_eq!(None, results[1].sort_name);
    }

    #[tokio::test]
    async fn request_url_puts_fmt_json_first() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "offset": 0, "artists": []
            })))
            .mount(&server)
            .await;
        provider_for(&server)
            .search_artist("radiohead")
            .await
            .expect("search");
        let received = server.received_requests().await.expect("recorded requests");
        assert_eq!(
            vec![Some("fmt=json&query=radiohead&limit=25")],
            received
                .iter()
                .map(|request| request.url.query())
                .collect::<Vec<_>>(),
            "fmt=json leads the query, before the search's own parameters",
        );
    }

    #[tokio::test]
    async fn search_artist_empty_results_is_ok_empty_vec() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "offset": 0, "artists": []
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let results = provider.search_artist("nothing").await.expect("search");
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn get_artist_by_mbid_maps_full_record() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
            .and(query_param("fmt", "json"))
            .and(query_param("inc", "genres+url-rels"))
            .respond_with(ResponseTemplate::new(200).set_body_json(artist_lookup_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let artist = provider
            .get_artist_by_mbid(&mbid(ARTIST_MBID))
            .await
            .expect("lookup");
        assert_eq!(ARTIST_MBID, artist.mb_id.as_str());
        assert_eq!("Radiohead", artist.name);
        assert_eq!(Some("UK rock band".to_owned()), artist.disambiguation);
        assert_eq!(
            vec!["alternative rock".to_owned(), "art rock".to_owned()],
            artist.genres,
        );
    }

    #[tokio::test]
    async fn get_artist_unknown_mbid_is_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": "Not Found"
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .get_artist_by_mbid(&mbid(ARTIST_MBID))
            .await
            .expect_err("404 must error");
        assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
    }

    #[tokio::test]
    async fn artist_release_groups_lists_albums() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_group_browse_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let albums = provider
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect("browse");
        assert_eq!(2, albums.len());
        assert_eq!(RG_MBID, albums[0].mb_id.as_str());
        assert_eq!("OK Computer", albums[0].title);
        assert_eq!(ReleaseType::Album, albums[0].release_type);
        assert_eq!(Some(1997), albums[0].year);
        // Secondary "Live" overrides the "Album" primary.
        assert_eq!(ReleaseType::Live, albums[1].release_type);
        // Bare-year partial date parses.
        assert_eq!(Some(2001), albums[1].year);
    }

    #[tokio::test]
    async fn artist_release_groups_lists_only_what_the_artist_page_shows() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(release_group_page(1, &[RG_MBID])),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param_is_missing("release-group-status"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(release_group_page(2, &[RG_MBID, RG_MBID_B])),
            )
            .expect(0)
            .mount(&server)
            .await;

        let albums = provider_for(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect("browse");

        assert_eq!(
            vec![browsed_album(RG_MBID)],
            albums,
            "the browse asks for the artist page's release groups, never every group",
        );
    }

    fn release_group_page(count: usize, ids: &[&str]) -> serde_json::Value {
        let groups: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| {
                serde_json::json!({
                    "id": id,
                    "title": "OK Computer",
                    "primary-type": "Album",
                    "first-release-date": "1997-05-21"
                })
            })
            .collect();
        serde_json::json!({ "release-group-count": count, "release-groups": groups })
    }

    fn browsed_album(id: &str) -> AlbumMetadata {
        AlbumMetadata {
            mb_id: mbid(id),
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Album,
            year: Some(1997),
        }
    }

    async fn mount_release_group_page(server: &MockServer, offset: usize, page: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .and(query_param("limit", "100"))
            .and(query_param("offset", offset.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn artist_release_groups_reads_every_browse_page() {
        let server = MockServer::start().await;
        mount_release_group_page(&server, 0, release_group_page(3, &[RG_MBID, RG_MBID_B])).await;
        mount_release_group_page(&server, 2, release_group_page(3, &[RG_MBID_C])).await;
        let albums = provider_fast_refill(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect("a two-page browse lists the artist's release groups");
        assert_eq!(
            vec![
                browsed_album(RG_MBID),
                browsed_album(RG_MBID_B),
                browsed_album(RG_MBID_C)
            ],
            albums,
            "every release group of both pages, in the provider's order",
        );
    }

    #[tokio::test]
    async fn artist_release_groups_refuses_an_artist_listing_more_than_the_bound() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(release_group_page(1_001, &[RG_MBID])),
            )
            .expect(1)
            .mount(&server)
            .await;
        let err = provider_for(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect_err("an artist listing more release groups than the bound is refused");
        assert!(
            matches!(
                err,
                MetadataError::TooManyReleaseGroups {
                    listed: 1_001,
                    limit: 1_000
                }
            ),
            "the refusal names the listed count and the bound, got {err:?}",
        );
    }

    #[tokio::test]
    async fn artist_release_groups_fails_when_a_later_page_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(release_group_page(3, &[RG_MBID, RG_MBID_B])),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .and(query_param("offset", "2"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let err = provider_fast_refill(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect_err("a refused second page fails the browse");
        assert!(
            matches!(err, MetadataError::RateLimited),
            "a 503 on the second page fails the whole browse as rate limited, got {err:?}",
        );
    }

    #[tokio::test]
    async fn artist_release_groups_fails_when_the_pages_never_reach_the_count() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(|req: &Request| {
                let offset = req
                    .url
                    .query_pairs()
                    .find_map(|(key, value)| (key == "offset").then(|| value.into_owned()))
                    .expect("every browse request names its offset");
                let id = format!("00000000-0000-4000-8000-{offset:0>12}");
                ResponseTemplate::new(200).set_body_json(release_group_page(1_000, &[&id]))
            })
            .up_to_n_times(11)
            .expect(10)
            .mount(&server)
            .await;
        let err = provider_fast_refill(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect_err("a browse whose pages never reach the count is refused");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "pages that never reach the count are malformed, got {err:?}",
        );
    }

    #[tokio::test]
    async fn an_empty_page_before_the_count_is_reached_fails_the_browse() {
        let server = MockServer::start().await;
        mount_release_group_page(&server, 0, release_group_page(3, &[RG_MBID, RG_MBID_B])).await;
        mount_release_group_page(&server, 2, release_group_page(3, &[])).await;
        let err = provider_fast_refill(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect_err("a browse that ends before the listed count is refused");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "a browse listing 3 groups that ends after 2 is not the whole list, got {err:?}",
        );
    }

    #[tokio::test]
    async fn a_page_without_the_count_fails_the_browse() {
        let server = MockServer::start().await;
        let mut page = release_group_page(2, &[RG_MBID, RG_MBID_B]);
        page.as_object_mut()
            .expect("a browse page is a JSON object")
            .remove("release-group-count");
        mount_release_group_page(&server, 0, page).await;
        let err = provider_for(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect_err("a page without the count is refused");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "a page that does not say how many groups the artist lists cannot prove the list whole, got {err:?}",
        );
    }

    #[tokio::test]
    async fn a_page_repeating_a_release_group_already_read_fails_the_browse() {
        let server = MockServer::start().await;
        mount_release_group_page(&server, 0, release_group_page(3, &[RG_MBID, RG_MBID_B])).await;
        mount_release_group_page(&server, 2, release_group_page(3, &[RG_MBID_B])).await;
        let err = provider_fast_refill(&server)
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect_err("a browse whose pages repeat a release group is refused");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "a repeated row standing in for an unread group is not the whole list, got {err:?}",
        );
    }

    #[tokio::test]
    async fn release_group_lookup_maps_the_album() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{RG_MBID}")))
            .and(query_param("fmt", "json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": RG_MBID,
                "title": "OK Computer",
                "primary-type": "Album",
                "secondary-types": [],
                "first-release-date": "1997-05-21",
                "artist-credit": [{ "name": "Radiohead", "artist": { "id": ARTIST_MBID } }],
                "releases": [{ "id": RELEASE_MBID, "status": "Official" }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let lookup = provider_for(&server)
            .release_group(&mbid(RG_MBID))
            .await
            .expect("lookup");
        assert_eq!(
            ReleaseGroupLookup {
                album: AlbumMetadata {
                    mb_id: mbid(RG_MBID),
                    title: "OK Computer".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1997),
                },
                listed_for: vec![mbid(ARTIST_MBID)],
            },
            lookup,
            "the lookup maps the release group's id, title, type and first-release year, and names \
             the artist whose page lists it",
        );
    }

    #[tokio::test]
    async fn a_looked_up_release_group_is_listed_only_as_the_artist_page_view_lists_it() {
        let bootleg = Some("Bootleg");
        let cases = [
            (vec![], true),
            (vec![Some("Official")], true),
            (vec![Some("Withdrawn")], true),
            (vec![bootleg, Some("Official")], true),
            (vec![bootleg], false),
            (vec![Some("Promotion")], false),
            (vec![Some("Pseudo-Release"), bootleg], false),
            (vec![Some("Cancelled")], false),
            (vec![None, None], true),
            (vec![None, bootleg], false),
            (vec![bootleg; 25], false),
        ];
        for (statuses, listed) in cases {
            let server = MockServer::start().await;
            let releases: Vec<serde_json::Value> = statuses
                .iter()
                .map(|status| serde_json::json!({ "id": RELEASE_MBID, "status": status }))
                .collect();
            Mock::given(method("GET"))
                .and(path(format!("/ws/2/release-group/{RG_MBID}")))
                .and(query_param("inc", INC_RELEASE_GROUP_LOOKUP))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": RG_MBID,
                    "title": "OK Computer",
                    "artist-credit": [{ "name": "Radiohead", "artist": { "id": ARTIST_MBID } }],
                    "releases": releases,
                })))
                .expect(2)
                .mount(&server)
                .await;
            let provider = provider_fast_refill(&server);

            let by_id = provider
                .release_group(&mbid(RG_MBID))
                .await
                .expect("the lookup answers");
            let credited = provider
                .credited_release_group(&mbid(ARTIST_MBID), &mbid(RG_MBID))
                .await
                .expect("the lookup answers")
                .expect("the group credits the artist");

            assert_eq!(
                (listed, listed, false),
                (
                    by_id.is_listed_for(&mbid(ARTIST_MBID)),
                    credited.is_listed_for(&mbid(ARTIST_MBID)),
                    by_id.is_listed_for(&mbid(VA_MBID)),
                ),
                "releases of status {statuses:?}, for the credited artist and for another",
            );
        }
    }

    #[tokio::test]
    async fn a_release_group_lookup_without_its_releases_is_malformed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{RG_MBID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": RG_MBID,
                "title": "OK Computer"
            })))
            .mount(&server)
            .await;

        let answer = provider_for(&server).release_group(&mbid(RG_MBID)).await;

        assert!(
            matches!(answer, Err(MetadataError::Malformed { .. })),
            "a missing release list never reads as a group with no release, got {answer:?}",
        );
    }

    #[tokio::test]
    async fn release_group_unknown_mbid_is_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{RG_MBID}")))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": "Not Found"
            })))
            .mount(&server)
            .await;
        let err = provider_for(&server)
            .release_group(&mbid(RG_MBID))
            .await
            .expect_err("404 must error");
        assert!(
            matches!(err, MetadataError::NotFound),
            "a 404 on the release-group lookup is NotFound, got {err:?}",
        );
    }

    // A real answer, read 2026-12-16: a Linkin Park release group whose only releases are Bootleg.
    const CREDITED_RG_MBID: &str = "43091de5-04b6-46e6-b181-b457694f4ce0";
    const CREDITED_ARTIST_MBID: &str = "f59c5520-5f46-4d2c-b2c4-822eabf53419";

    async fn mount_credited_lookup(server: &MockServer, requested: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{requested}")))
            .and(query_param("inc", INC_RELEASE_GROUP_LOOKUP))
            .respond_with(ResponseTemplate::new(200).set_body_json(browse_fixture(
                "release_group_credits_hybrid_theory_43091de5",
            )))
            .expect(1)
            .mount(server)
            .await;
    }

    fn fanmade_hybrid_theory() -> ReleaseGroupLookup {
        ReleaseGroupLookup {
            album: AlbumMetadata {
                mb_id: mbid(CREDITED_RG_MBID),
                title: "Hybrid Theory".to_owned(),
                release_type: ReleaseType::Album,
                year: Some(2023),
            },
            listed_for: Vec::new(),
        }
    }

    #[tokio::test]
    async fn credited_release_group_answers_a_group_crediting_the_artist() {
        let server = MockServer::start().await;
        mount_credited_lookup(&server, CREDITED_RG_MBID).await;

        let album = provider_for(&server)
            .credited_release_group(&mbid(CREDITED_ARTIST_MBID), &mbid(CREDITED_RG_MBID))
            .await
            .expect("the lookup answers");

        assert_eq!(
            Some(fanmade_hybrid_theory()),
            album,
            "a release group whose artist credit names the artist is answered, though its one \
             release is a bootleg, so no artist page lists it",
        );
    }

    #[tokio::test]
    async fn credited_release_group_answers_none_for_a_group_crediting_others() {
        let server = MockServer::start().await;
        mount_credited_lookup(&server, CREDITED_RG_MBID).await;

        let album = provider_for(&server)
            .credited_release_group(&mbid(ARTIST_MBID), &mbid(CREDITED_RG_MBID))
            .await
            .expect("the lookup answers");

        assert_eq!(
            None, album,
            "a release group crediting only another artist is not the artist's",
        );
    }

    #[tokio::test]
    async fn credited_release_group_answers_the_group_a_merged_id_survives_as() {
        let server = MockServer::start().await;
        mount_credited_lookup(&server, RG_MBID).await;

        let album = provider_for(&server)
            .credited_release_group(&mbid(CREDITED_ARTIST_MBID), &mbid(RG_MBID))
            .await
            .expect("the lookup answers");

        assert_eq!(
            Some(fanmade_hybrid_theory()),
            album,
            "the answer carries the id MusicBrainz answered with, not the one asked for",
        );
    }

    #[tokio::test]
    async fn credited_release_group_unknown_mbid_is_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{RG_MBID}")))
            .and(query_param("inc", INC_RELEASE_GROUP_LOOKUP))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": "Not Found"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let err = provider_for(&server)
            .credited_release_group(&mbid(ARTIST_MBID), &mbid(RG_MBID))
            .await
            .expect_err("404 must error");

        assert!(
            matches!(err, MetadataError::NotFound),
            "a 404 on the credited lookup is NotFound, got {err:?}",
        );
    }

    // Canonical MusicBrainz *Various Artists* entity id (the VA-compilation artist-credit target).
    const VA_MBID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

    fn release_group_search_body() -> serde_json::Value {
        serde_json::json!({
            "count": 3,
            "offset": 0,
            "release-groups": [
                {
                    "id": RG_MBID,
                    "title": "OK Computer",
                    "primary-type": "Album",
                    "first-release-date": "1997-05-21",
                    "artist-credit": [
                        { "name": "Radiohead", "artist": { "id": ARTIST_MBID, "name": "Radiohead" } }
                    ],
                    "score": 100
                },
                {
                    "id": "1b022e01-4da6-387b-8658-8678046e4cef",
                    "title": "Now That's Music",
                    "primary-type": "Album",
                    "secondary-types": ["Compilation"],
                    "first-release-date": "2001",
                    "artist-credit": [
                        { "name": "Various Artists", "artist": { "id": VA_MBID, "name": "Various Artists" } }
                    ],
                    "score": 90
                },
                {
                    "id": "c0d8e1a2-3b4c-5d6e-7f80-91a2b3c4d5e6",
                    "title": "Creditless Row",
                    "primary-type": "EP",
                    "score": 10
                }
            ]
        })
    }

    #[tokio::test]
    async fn search_release_group_maps_candidates_with_artist_credit() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("fmt", "json"))
            .and(query_param("query", "ok computer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_group_search_body()))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let results = provider
            .search_release_group("ok computer")
            .await
            .expect("search");
        assert_eq!(
            vec![
                AlbumMetadataSearchResult {
                    mb_id: mbid(RG_MBID),
                    title: "OK Computer".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1997),
                    credit: sole_credit(ARTIST_MBID, "Radiohead"),
                },
                // A VA compilation credits the canonical Various Artists entity,
                // and the Compilation secondary type overrides the Album primary.
                AlbumMetadataSearchResult {
                    mb_id: mbid(RG_MBID_B),
                    title: "Now That's Music".to_owned(),
                    release_type: ReleaseType::Compilation,
                    year: Some(2001),
                    credit: sole_credit(VA_MBID, "Various Artists"),
                },
                // A creditless row maps with no credit rather than failing the
                // page.
                AlbumMetadataSearchResult {
                    mb_id: mbid(RELEASE_MBID_B),
                    title: "Creditless Row".to_owned(),
                    release_type: ReleaseType::Ep,
                    year: None,
                    credit: None,
                },
            ],
            results,
            "each row maps with its release kind, year and credit",
        );
    }

    fn credited(mb_id: &str, name: &str) -> CreditedArtist {
        CreditedArtist {
            mb_id: mbid(mb_id),
            name: name.to_owned(),
        }
    }

    fn sole_credit(mb_id: &str, name: &str) -> Option<AlbumCredit> {
        AlbumCredit::new(name.to_owned(), vec![credited(mb_id, name)])
    }

    #[tokio::test]
    async fn search_release_group_maps_every_artist_credit() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 2,
                "offset": 0,
                "release-groups": [
                    {
                        "id": ANASSA_RG_MBID,
                        "title": "Anassa",
                        "primary-type": "EP",
                        "first-release-date": "2023-08-18",
                        "artist-credit": [
                            { "name": "Billa Qause", "joinphrase": " • ", "artist": { "id": BILLA_QAUSE_MBID } },
                            { "name": "Drips Zacheer", "joinphrase": " • ", "artist": { "id": DRIPS_ZACHEER_MBID } },
                            { "name": "Moderator", "joinphrase": " • ", "artist": { "id": MODERATOR_MBID } },
                            { "name": "Mononome", "joinphrase": "", "artist": { "id": MONONOME_MBID } }
                        ]
                    },
                    {
                        "id": AMAZING_RG_MBID,
                        "title": "Amazing",
                        "primary-type": "Single",
                        "first-release-date": "2022-05-11",
                        "artist-credit": [
                            { "name": "Voltage", "joinphrase": " & ", "artist": { "id": VOLTAGE_MBID } },
                            { "name": "Shy FX", "joinphrase": " feat. ", "artist": { "id": SHY_FX_MBID } },
                            { "name": "Agent Sasco", "joinphrase": "", "artist": { "id": "not-an-mbid" } }
                        ]
                    }
                ]
            })))
            .mount(&server)
            .await;
        let results = provider_for(&server)
            .search_release_group("anassa")
            .await
            .expect("search");
        assert_eq!(
            vec![
                AlbumCredit::new(
                    "Billa Qause • Drips Zacheer • Moderator • Mononome".to_owned(),
                    vec![
                        credited(BILLA_QAUSE_MBID, "Billa Qause"),
                        credited(DRIPS_ZACHEER_MBID, "Drips Zacheer"),
                        credited(MODERATOR_MBID, "Moderator"),
                        credited(MONONOME_MBID, "Mononome"),
                    ],
                ),
                // The credit line keeps an entry whose id is not canonical; the
                // artists leave it out.
                AlbumCredit::new(
                    "Voltage & Shy FX feat. Agent Sasco".to_owned(),
                    vec![
                        credited(VOLTAGE_MBID, "Voltage"),
                        credited(SHY_FX_MBID, "Shy FX"),
                    ],
                ),
            ],
            results
                .into_iter()
                .map(|row| row.credit)
                .collect::<Vec<_>>(),
            "each row credits every artist with a canonical id, in credit order",
        );
    }

    #[test]
    fn release_group_query_escapes_every_lucene_special_character() {
        assert_eq!(
            r#"(releasegroup:(\+\-\&\|\!\(\)\{\}\[\]\^\"\~\*\?\:\\\/ Mix) AND artistname:(AC\/DC))^4 OR releasegroup:(\+\-\&\|\!\(\)\{\}\[\]\^\"\~\*\?\:\\\/ Mix)"#,
            release_group_query(&named(
                &["AC/DC"],
                &[r#"+-&|!(){}[]^"~*?:\/  Mix"#],
                &[],
                &[]
            ))
            .as_deref()
            .unwrap_or_default(),
            "every Lucene special character is escaped and the words are kept",
        );
    }

    #[test]
    fn release_group_query_adds_the_tagged_release_group() {
        assert_eq!(
            Some(format!(
                "rgid:{RG_MBID} OR (releasegroup:(OK Computer) AND artistname:(Radiohead))^4 OR releasegroup:(OK Computer)"
            )),
            release_group_query(&named(
                &["Radiohead"],
                &["OK Computer"],
                &[mbid(RG_MBID)],
                &[]
            )),
            "the tagged release group is asked for beside the title search",
        );
    }

    #[test]
    fn release_group_query_folds_every_name_and_id_into_one_query() {
        assert_eq!(
            Some(format!(
                "rgid:({RG_MBID} OR {RG_MBID_B}) OR reid:{RELEASE_MBID} OR \
                 (releasegroup:(The Barbary Coast EP) AND artistname:(J. Phlip J.Phlip JPhlip))^4 \
                 OR releasegroup:(The Barbary Coast EP)"
            )),
            release_group_query(&named(
                &["J. Phlip", "j. phlip"],
                &["The Barbary Coast EP", "the barbary coast ep"],
                &[mbid(RG_MBID), mbid(RG_MBID_B)],
                &[mbid(RELEASE_MBID)],
            )),
            "the ids, the dotted initials joined and squeezed, and each word once",
        );
    }

    #[test]
    fn release_group_query_without_an_album_asks_for_the_ids_alone() {
        assert_eq!(
            (Some(format!("rgid:{RG_MBID}")), None),
            (
                release_group_query(&named(&["Radiohead"], &[], &[mbid(RG_MBID)], &[])),
                release_group_query(&named(&["Radiohead"], &[], &[], &[])),
            ),
            "with no album to search a unit asks for its ids, and with none nothing",
        );
    }

    fn named<'terms>(
        artists: &'terms [&'terms str],
        albums: &'terms [&'terms str],
        release_groups: &'terms [MbId],
        releases: &'terms [MbId],
    ) -> ReleaseGroupTerms<'terms> {
        ReleaseGroupTerms {
            albums,
            artists,
            release_groups,
            releases,
        }
    }

    #[tokio::test]
    async fn search_release_group_empty_results_is_ok_empty_vec() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "offset": 0, "release-groups": []
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let results = provider
            .search_release_group("nothing")
            .await
            .expect("search");
        assert!(results.is_empty());
    }

    async fn mount_album_tracks(server: &MockServer, release_body: serde_json::Value) {
        mount_browse_page(server, 0, release_group_releases_body()).await;
        mount_release_detail(server, RELEASE_MBID, release_body, 1).await;
    }

    async fn mount_browse_page(server: &MockServer, offset: usize, page: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("release-group", RG_MBID))
            .and(query_param("inc", "media+release-groups"))
            .and(query_param("limit", "100"))
            .and(query_param("offset", offset.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .expect(1)
            .mount(server)
            .await;
    }

    async fn mount_release_detail(
        server: &MockServer,
        id: &str,
        release_body: serde_json::Value,
        times: u64,
    ) {
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release/{id}")))
            .and(query_param("inc", "recordings+artist-credits+media"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_body))
            .expect(times)
            .mount(server)
            .await;
    }

    fn browse_fixture(name: &str) -> serde_json::Value {
        let path = format!(
            "{}/tests/fixtures/musicbrainz/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).expect("fixture reads");
        serde_json::from_str(&text).expect("fixture parses")
    }

    async fn assert_canonical_pick(fixture: &str, page_rows: usize, expected: &str) {
        let server = MockServer::start().await;
        let body = browse_fixture(fixture);
        let releases = body["releases"]
            .as_array()
            .expect("a browse fixture lists its releases");
        for (page, rows) in releases.chunks(page_rows).enumerate() {
            let page_body = serde_json::json!({
                "release-count": body["release-count"],
                "release-offset": page * page_rows,
                "releases": rows
            });
            mount_browse_page(&server, page * page_rows, page_body).await;
        }
        mount_release_detail(&server, expected, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_for(&server), expected).await;
    }

    fn browse_page(group_title: &str, rows: &[(&str, &str, &str)]) -> serde_json::Value {
        let releases: Vec<serde_json::Value> = rows
            .iter()
            .map(|(id, title, date)| {
                serde_json::json!({
                    "id": id,
                    "title": title,
                    "status": "Official",
                    "date": date,
                    "disambiguation": "",
                    "media": [{ "position": 1, "format": "CD", "track-count": 2 }],
                    "release-group": { "id": RG_MBID, "title": group_title }
                })
            })
            .collect();
        serde_json::json!({
            "release-count": releases.len(),
            "release-offset": 0,
            "releases": releases
        })
    }

    async fn assert_album_tracks_from(provider: &MusicBrainzProvider, expected: &str) {
        let tracks = provider
            .album_tracks(&mbid(RG_MBID))
            .await
            .unwrap_or_else(|err| panic!("album_tracks reads release {expected}, got {err:?}"));
        assert_eq!(2, tracks.len(), "release {expected}'s two tracks");
    }

    #[tokio::test]
    async fn canonical_pick_ignores_a_punctuation_only_title_difference() {
        let server = MockServer::start().await;
        let page = browse_page(
            "Classics Vol. 1",
            &[
                (RELEASE_MBID_B, "Classics Vol. 1", "2001-01-01"),
                (RELEASE_MBID, "Classics Vol.1", "2000-01-01"),
            ],
        );
        mount_browse_page(&server, 0, page).await;
        mount_release_detail(&server, RELEASE_MBID, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_for(&server), RELEASE_MBID).await;
    }

    #[tokio::test]
    async fn album_tracks_rejects_a_picked_release_with_a_malformed_mbid() {
        let server = MockServer::start().await;
        let page = browse_page(
            "OK Computer",
            &[("../../../admin?x=1", "OK Computer", "1997-05-21")],
        );
        mount_browse_page(&server, 0, page).await;
        let err = provider_for(&server)
            .album_tracks(&mbid(RG_MBID))
            .await
            .expect_err("a malformed release mbid is refused");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "a malformed release mbid is Malformed, got {err:?}"
        );
    }

    #[tokio::test]
    async fn release_browse_stops_at_an_empty_page() {
        let server = MockServer::start().await;
        let mut first = browse_page(
            "OK Computer",
            &[(RELEASE_MBID, "OK Computer", "1997-05-21")],
        );
        first["release-count"] = serde_json::json!(5);
        mount_browse_page(&server, 0, first).await;
        let empty = serde_json::json!({ "release-count": 5, "release-offset": 1, "releases": [] });
        mount_browse_page(&server, 1, empty).await;
        mount_release_detail(&server, RELEASE_MBID, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_for(&server), RELEASE_MBID).await;
    }

    #[tokio::test]
    async fn release_browse_stops_at_the_page_cap() {
        let server = MockServer::start().await;
        let mut page = browse_page(
            "OK Computer",
            &[(RELEASE_MBID, "OK Computer", "1997-05-21")],
        );
        page["release-count"] = serde_json::json!(1_000_000);
        let cap = u64::try_from(MAX_RELEASE_PAGES).expect("the page cap fits in u64");
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("release-group", RG_MBID))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .up_to_n_times(cap + 1)
            .expect(cap)
            .mount(&server)
            .await;
        mount_release_detail(&server, RELEASE_MBID, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_fast_refill(&server), RELEASE_MBID).await;
    }

    #[tokio::test]
    async fn canonical_pick_prefers_a_marked_digital_edition_over_unmarked_vinyl() {
        let server = MockServer::start().await;
        let mut page = browse_page(
            "Late Night Blues",
            &[
                (RELEASE_MBID_B, "Late Night Blues", "1999-01-01"),
                (
                    RELEASE_MBID,
                    "Late Night Blues (Original 12\" Version)",
                    "2000-01-05",
                ),
            ],
        );
        page["releases"][0]["media"][0]["format"] = serde_json::json!("12\" Vinyl");
        page["releases"][1]["media"][0]["format"] = serde_json::json!("Digital Media");
        mount_browse_page(&server, 0, page).await;
        mount_release_detail(&server, RELEASE_MBID, single_artist_release_body(), 1).await;
        assert_album_tracks_from(&provider_for(&server), RELEASE_MBID).await;
    }

    // Robert Hood — *Minimal Nation*: the 1994 2×12" vinyl (8 tracks) is listed first.
    #[tokio::test]
    async fn canonical_pick_prefers_cd_or_digital_over_vinyl_listed_first() {
        assert_canonical_pick(
            "release_browse_vinyl_first",
            100,
            "a5d86c3b-3f40-469c-be2a-bfee835c3fb4",
        )
        .await;
    }

    // The standard edition is the most common 11-track one, earliest dated.
    #[tokio::test]
    async fn canonical_pick_skips_a_deluxe_edition_listed_first() {
        assert_canonical_pick(
            "release_browse_deluxe_first",
            100,
            "4013fc21-7221-437c-8a66-f1509f5ac84c",
        )
        .await;
    }

    // The standard edition is the unmarked, mixed 22-track CD.
    #[tokio::test]
    async fn canonical_pick_skips_a_disambiguated_release() {
        assert_canonical_pick(
            "release_browse_disambiguated_first",
            100,
            "94a75bed-0d21-46d1-81b2-e8ffffb581b7",
        )
        .await;
    }

    // The standard edition carries the release group's own title.
    #[tokio::test]
    async fn canonical_pick_skips_a_release_titled_beyond_its_group() {
        assert_canonical_pick(
            "release_browse_retitled_first",
            100,
            "e2349c7f-83cb-4ebc-9d41-e67acbe81aa3",
        )
        .await;
    }

    // The standard edition is the 13 tracks most of the group carries, earliest dated.
    #[tokio::test]
    async fn canonical_pick_prefers_the_most_common_track_count_over_the_earliest() {
        assert_canonical_pick(
            "release_browse_bonus_edition_earliest",
            100,
            "9994f7b6-0ef6-42fa-b813-339fdd2c90b8",
        )
        .await;
    }

    // Fatboy Slim — *You've Come a Long Way, Baby*: 33 releases, past the 25 a release-group lookup lists.
    #[tokio::test]
    async fn canonical_pick_pages_through_every_release() {
        assert_canonical_pick(
            "release_browse_over_lookup_cap",
            20,
            "bea082e9-f79d-31d6-8497-f280defb6775",
        )
        .await;
    }

    #[tokio::test]
    async fn canonical_pick_falls_back_to_a_non_official_release() {
        assert_canonical_pick(
            "release_browse_no_official",
            100,
            "148d4ceb-1ec7-4587-b314-b0115846c604",
        )
        .await;
    }

    #[tokio::test]
    async fn album_tracks_is_empty_when_no_release_lists_a_track() {
        let server = MockServer::start().await;
        mount_browse_page(&server, 0, browse_fixture("release_browse_no_tracks")).await;
        mount_release_detail(
            &server,
            "4dbd1598-b229-4698-8cdf-7e5d5b2a95e5",
            single_artist_release_body(),
            0,
        )
        .await;
        let tracks = provider_for(&server)
            .album_tracks(&mbid(RG_MBID))
            .await
            .expect("a group whose releases list no track is not an error");
        assert!(
            tracks.is_empty(),
            "a group whose releases list no track yields no tracks, got {tracks:?}"
        );
    }

    #[tokio::test]
    async fn album_tracks_of_a_group_without_releases_is_not_found() {
        let server = MockServer::start().await;
        let empty = serde_json::json!({ "release-count": 0, "release-offset": 0, "releases": [] });
        mount_browse_page(&server, 0, empty).await;
        let err = provider_for(&server)
            .album_tracks(&mbid(RG_MBID))
            .await
            .expect_err("a group without releases is an error");
        assert!(
            matches!(err, MetadataError::NotFound),
            "a group without releases is NotFound, got {err:?}"
        );
    }

    #[tokio::test]
    async fn release_group_editions_lists_every_release_and_the_standard_pick() {
        let server = MockServer::start().await;
        mount_browse_page(&server, 0, browse_fixture("release_browse_home")).await;

        let editions = provider_for(&server)
            .release_group_editions(&mbid(RG_MBID))
            .await
            .expect("the browse reads");

        let edition = |id: &str, media: &[u32]| EditionSummary {
            id: mbid(id),
            media_track_counts: media.to_vec(),
        };
        assert_eq!(
            Editions::new(vec![
                edition("0f34c5c5-d445-4988-9ac6-5c4d9a3ca807", &[12]),
                edition("82f07beb-9e17-43b7-95a1-c29c8ffeb92e", &[12]),
                edition("90196b13-a32c-4d7c-b487-af413a668e91", &[12]),
                edition("24036e7c-ef22-40db-a688-d30f2b9f4b44", &[12, 6]),
                edition("a0ac90bb-28ba-40d5-a5c1-cbb7876f1819", &[18]),
                edition("35b74978-7991-45f4-945f-8c94c2114f05", &[7, 6]),
            ]),
            editions,
            "Home's six releases, the canonical pick 0f34c5c5 first, then the other unmarked \
             CD and digital ones, the marked ones and the vinyl",
        );
    }

    #[tokio::test]
    async fn release_group_editions_of_a_group_listing_no_track_is_none() {
        let server = MockServer::start().await;
        mount_browse_page(&server, 0, browse_fixture("release_browse_no_tracks")).await;

        let editions = provider_for(&server)
            .release_group_editions(&mbid(RG_MBID))
            .await
            .expect("a group whose releases list no track is not an error");

        assert_eq!(None, editions, "no release lists a track, so no edition");
    }

    #[tokio::test]
    async fn editions_then_album_tracks_browse_the_releases_once() {
        let server = MockServer::start().await;
        mount_browse_page(&server, 0, browse_fixture("release_browse_home")).await;
        mount_release_detail(
            &server,
            "0f34c5c5-d445-4988-9ac6-5c4d9a3ca807",
            single_artist_release_body(),
            1,
        )
        .await;
        let provider = provider_for(&server);

        let editions = provider
            .release_group_editions(&mbid(RG_MBID))
            .await
            .expect("the browse reads");
        let tracks = provider
            .album_tracks(&mbid(RG_MBID))
            .await
            .expect("the standard edition's tracks read");

        assert_eq!(
            (true, false),
            (editions.is_some(), tracks.is_empty()),
            "the tracklist read reuses the editions the first call browsed",
        );
    }

    #[tokio::test]
    async fn edition_tracks_twice_reads_the_release_once() {
        const COLLECTOR: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
        let server = MockServer::start().await;
        mount_release_detail(
            &server,
            COLLECTOR,
            browse_fixture("release_home_24036e7c"),
            1,
        )
        .await;
        let provider = provider_for(&server);

        let first = provider
            .edition_tracks(&mbid(COLLECTOR))
            .await
            .expect("the release lookup reads");
        let second = provider
            .edition_tracks(&mbid(COLLECTOR))
            .await
            .expect("the cached tracks answer");

        assert_eq!(first, second, "the second read answers the cached tracks");
    }

    #[tokio::test]
    async fn edition_tracks_reads_the_named_release() {
        const COLLECTOR: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
        let server = MockServer::start().await;
        mount_release_detail(
            &server,
            COLLECTOR,
            browse_fixture("release_home_24036e7c"),
            1,
        )
        .await;

        let tracks = provider_for(&server)
            .edition_tracks(&mbid(COLLECTOR))
            .await
            .expect("the release lookup reads");

        assert_eq!(
            (
                18,
                Some((
                    Some(mbid("9b29054c-5f30-456e-8bbf-4ba2b240e8cd")),
                    "Devil (20syl remix)",
                    Some(236_000),
                )),
            ),
            (
                tracks.len(),
                tracks
                    .iter()
                    .find(|track| track.disc_number == 2 && track.track_number == 2)
                    .map(|track| (track.mb_id.clone(), track.title.as_str(), track.duration_ms)),
            ),
            "the Edition Collector's 12 + 6 tracks, its second disc holding the 20syl remix at 2",
        );
    }

    async fn mount_recording(server: &MockServer, status: u16, body: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/recording/{RECORDING_MBID}")))
            .and(query_param("fmt", "json"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn recording_length_reads_the_recordings_length_once() {
        let server = MockServer::start().await;
        mount_recording(
            &server,
            200,
            serde_json::json!({ "id": RECORDING_MBID, "title": "Airbag", "length": 284_000 }),
        )
        .await;
        let provider = provider_for(&server);

        let first = provider
            .recording_length(&mbid(RECORDING_MBID))
            .await
            .expect("the recording lookup reads");
        let second = provider
            .recording_length(&mbid(RECORDING_MBID))
            .await
            .expect("the cached length answers");

        assert_eq!(
            (Some(284_000), Some(284_000)),
            (first, second),
            "the recording's length, the second read answered from the cache",
        );
    }

    #[tokio::test]
    async fn recording_length_of_a_recording_with_no_length_is_none() {
        let server = MockServer::start().await;
        mount_recording(
            &server,
            200,
            serde_json::json!({ "id": RECORDING_MBID, "title": "Airbag", "length": null }),
        )
        .await;

        let length = provider_for(&server)
            .recording_length(&mbid(RECORDING_MBID))
            .await
            .expect("the recording lookup reads");

        assert_eq!(
            None, length,
            "MusicBrainz lists no length for the recording"
        );
    }

    #[tokio::test]
    async fn recording_length_of_an_unknown_recording_is_not_found() {
        let server = MockServer::start().await;
        mount_recording(&server, 404, serde_json::json!({ "error": "Not Found" })).await;

        let err = provider_for(&server)
            .recording_length(&mbid(RECORDING_MBID))
            .await
            .expect_err("a 404 is an error");

        assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
    }

    #[tokio::test]
    async fn recording_listed_lengths_reads_every_release_tracks_length_in_the_lengths_lookup() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/recording/{RECORDING_MBID}")))
            .and(query_param("inc", "releases+media"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": RECORDING_MBID,
                "title": "Ghost Ship",
                "length": 241_733,
                "releases": [
                    { "id": RELEASE_MBID, "media": [{ "position": 1, "format": null, "track-count": 14, "tracks": [
                        { "position": 8, "number": "8", "title": "Ghost Ship", "length": 260_000 }
                    ] }] },
                    { "id": RELEASE_MBID_B, "media": [{ "position": 2, "format": "12\" Vinyl", "track-count": 6, "tracks": [
                        { "position": 6, "number": "D3", "title": "Ghost Ship", "length": null }
                    ] }] }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);

        let listed = provider
            .recording_listed_lengths(&mbid(RECORDING_MBID))
            .await
            .expect("the recording lookup reads");
        let own = provider
            .recording_length(&mbid(RECORDING_MBID))
            .await
            .expect("the cached lookup answers");

        assert_eq!(
            (vec![241_733, 260_000], Some(241_733)),
            (listed, own),
            "the recording's own length and each release track's, a null length skipped, one \
             lookup answering the recording's length too",
        );
    }

    // `mount_recording` expects one request, so a second ask must be the cache's.
    async fn listed_twice_and_its_length(server: &MockServer) -> [String; 3] {
        let provider = provider_for(server);
        let first = provider
            .recording_listed_lengths(&mbid(RECORDING_MBID))
            .await
            .expect_err("an unknown or unreadable recording answers its failure");
        let second = provider
            .recording_listed_lengths(&mbid(RECORDING_MBID))
            .await
            .expect_err("the kept answer answers its failure");
        let length = provider
            .recording_length(&mbid(RECORDING_MBID))
            .await
            .expect_err("the length fill still reads the failure");
        [first, second, length].map(|failure| format!("{failure:?}"))
    }

    #[tokio::test]
    async fn a_recording_musicbrainz_does_not_know_is_asked_once() {
        let server = MockServer::start().await;
        mount_recording(&server, 404, serde_json::json!({ "error": "Not Found" })).await;

        let answers = listed_twice_and_its_length(&server).await;

        assert_eq!(
            ["NotFound"; 3].map(str::to_owned),
            answers,
            "an unknown recording is not found for its listings and the length fill alike, \
             kept for the day",
        );
    }

    #[tokio::test]
    async fn a_recording_whose_answer_does_not_read_is_asked_once() {
        let server = MockServer::start().await;
        mount_recording(
            &server,
            200,
            serde_json::json!({ "length": "not a length" }),
        )
        .await;

        let answers = listed_twice_and_its_length(&server).await;

        assert_eq!(
            [true; 3],
            answers
                .clone()
                .map(|answer| answer.starts_with("Malformed")),
            "an unreadable answer is malformed for its listings and the length fill alike, \
             kept for the day: {answers:?}",
        );
    }

    async fn browsed_twice(
        server: &MockServer,
        status: u16,
        body: serde_json::Value,
    ) -> [String; 2] {
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("inc", "recordings"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .mount(server)
            .await;
        let provider = provider_for(server);
        let mut answers = Vec::new();
        for _pass in 0..2 {
            let failure = provider
                .release_group_listings(&mbid(RG_MBID))
                .await
                .expect_err("an unknown or unreadable group answers its failure");
            answers.push(format!("{failure:?}"));
        }
        answers.try_into().expect("two passes")
    }

    #[tokio::test]
    async fn a_release_group_musicbrainz_does_not_know_is_browsed_once() {
        let server = MockServer::start().await;
        let answers =
            browsed_twice(&server, 404, serde_json::json!({ "error": "Not Found" })).await;
        assert_eq!(
            ["NotFound"; 2].map(str::to_owned),
            answers,
            "an unknown group is not found on both passes, the second from the kept answer",
        );
    }

    #[tokio::test]
    async fn a_release_group_whose_answer_does_not_read_is_browsed_once() {
        let server = MockServer::start().await;
        let answers =
            browsed_twice(&server, 200, serde_json::json!({ "release-count": "many" })).await;
        assert_eq!(
            [true; 2],
            answers
                .clone()
                .map(|answer| answer.starts_with("Malformed")),
            "an unreadable answer is malformed on both passes, the second from the kept \
             answer: {answers:?}",
        );
    }

    async fn mount_listing_page(server: &MockServer, offset: usize, page: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("release-group", RG_MBID))
            .and(query_param("inc", "recordings"))
            .and(query_param("limit", "100"))
            .and(query_param("offset", offset.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .expect(1)
            .mount(server)
            .await;
    }

    fn listing_release(id: &str, track: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "id": id, "media": [{ "position": 1, "tracks": [track] }] })
    }

    #[tokio::test]
    async fn release_group_listings_page_on_from_a_page_shorter_than_its_limit() {
        let server = MockServer::start().await;
        mount_listing_page(
            &server,
            0,
            serde_json::json!({ "release-count": 3, "releases": [
                listing_release(RELEASE_MBID, &serde_json::json!({
                    "position": 1, "number": "1", "title": "Airbag", "length": 284_000,
                    "recording": { "id": RECORDING_MBID, "length": 284_000 }
                })),
                listing_release(RELEASE_MBID_B, &serde_json::json!({
                    "position": 1, "number": "A1", "title": "Airbag", "length": null,
                    "recording": { "id": RECORDING_MBID, "length": null }
                })),
            ] }),
        )
        .await;
        mount_listing_page(
            &server,
            2,
            serde_json::json!({ "release-count": 3, "releases": [
                listing_release(RG_MBID_B, &serde_json::json!({
                    "position": 1, "number": "1", "title": "Airbag", "length": 290_000
                })),
            ] }),
        )
        .await;

        let listings = provider_for(&server)
            .release_group_listings(&mbid(RG_MBID))
            .await
            .expect("the listing browse reads");

        assert_eq!(
            vec![
                (1, 1, Some(mbid(RECORDING_MBID)), Some(284_000)),
                (1, 1, Some(mbid(RECORDING_MBID)), None),
                (1, 1, None, Some(290_000)),
            ],
            listings
                .into_iter()
                .map(|track| (
                    track.disc_number,
                    track.track_number,
                    track.mb_id,
                    track.duration_ms
                ))
                .collect::<Vec<_>>(),
            "both pages' tracks, the second asked from the releases the first held, a vinyl \
             `A1` at its position and a null length unknown",
        );
    }

    #[tokio::test]
    async fn release_group_listings_of_a_busy_provider_is_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("inc", "recordings"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let err = provider_fast_refill(&server)
            .release_group_listings(&mbid(RG_MBID))
            .await
            .expect_err("a 503 fails the browse");

        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
    }

    #[tokio::test]
    async fn album_tracks_single_artist_album() {
        let server = MockServer::start().await;
        mount_album_tracks(&server, single_artist_release_body()).await;
        let provider = provider_for(&server);
        let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
        assert_eq!(2, tracks.len());
        assert_eq!(1, tracks[0].disc_number);
        assert_eq!(1, tracks[0].track_number);
        assert_eq!("Airbag", tracks[0].title);
        assert_eq!("Radiohead", tracks[0].artist_credit);
        assert_eq!(
            Some(RECORDING_MBID.to_owned()),
            tracks[0].mb_id.as_ref().map(|id| id.as_str().to_owned())
        );
        assert_eq!(Some(284_000), tracks[0].duration_ms);
        // Every track on a single-artist album carries the same credit.
        assert_eq!("Radiohead", tracks[1].artist_credit);
    }

    #[tokio::test]
    async fn album_tracks_various_artists_compilation_keeps_per_track_credit() {
        let compilation = serde_json::json!({
            "id": RELEASE_MBID,
            "title": "A Compilation",
            "media": [
                {
                    "position": 1,
                    "tracks": [
                        {
                            "number": "1",
                            "position": 1,
                            "title": "Track One",
                            "artist-credit": [{ "name": "Artist Alpha", "joinphrase": "" }]
                        },
                        {
                            "number": "2",
                            "position": 2,
                            "title": "Track Two",
                            "artist-credit": [
                                { "name": "Artist Beta", "joinphrase": " feat. " },
                                { "name": "Artist Gamma", "joinphrase": "" }
                            ]
                        }
                    ]
                }
            ]
        });
        let server = MockServer::start().await;
        mount_album_tracks(&server, compilation).await;
        let provider = provider_for(&server);
        let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
        assert_eq!(2, tracks.len());
        // Per-track credit differs across the compilation — not inherited.
        assert_eq!("Artist Alpha", tracks[0].artist_credit);
        assert_eq!("Artist Beta feat. Artist Gamma", tracks[1].artist_credit);
        assert_ne!(tracks[0].artist_credit, tracks[1].artist_credit);
    }

    #[tokio::test]
    async fn album_tracks_clamps_a_pathological_artist_credit() {
        // A hostile release pads one track's artist-credit with a huge name; the
        // joined credit must be clamped (like every other provider string field)
        // so a 16 MiB body cannot land a multi-MB credit into a stored row.
        let huge_name = "A".repeat(5_000);
        let release = serde_json::json!({
            "id": RELEASE_MBID,
            "title": "Hostile Release",
            "media": [
                {
                    "position": 1,
                    "tracks": [
                        {
                            "number": "1",
                            "position": 1,
                            "title": "Track",
                            "artist-credit": [{ "name": huge_name, "joinphrase": "" }]
                        }
                    ]
                }
            ]
        });
        let server = MockServer::start().await;
        mount_album_tracks(&server, release).await;
        let provider = provider_for(&server);
        let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
        assert_eq!(1, tracks.len());
        assert!(
            tracks[0].artist_credit.chars().count() <= 1024,
            "artist_credit must be clamped to the title bound, got {} chars",
            tracks[0].artist_credit.chars().count(),
        );
    }

    #[tokio::test]
    async fn album_tracks_clamps_pathological_durations() {
        // `track.length` is an untrusted i64 from the MB JSON. A negative value
        // and an absurdly large one (here ~115 days, far past the 24 h bound)
        // must both clamp to `None` ("unknown duration"); a real in-bounds length
        // passes through unchanged.
        let release = serde_json::json!({
            "id": RELEASE_MBID,
            "title": "Hostile Durations",
            "media": [
                {
                    "position": 1,
                    "tracks": [
                        {
                            "number": "1", "position": 1, "title": "Negative",
                            "length": -1,
                            "artist-credit": [{ "name": "X", "joinphrase": "" }]
                        },
                        {
                            "number": "2", "position": 2, "title": "Absurd",
                            "length": 9_999_999_999_i64,
                            "artist-credit": [{ "name": "X", "joinphrase": "" }]
                        },
                        {
                            "number": "3", "position": 3, "title": "Sane",
                            "length": 240_000,
                            "artist-credit": [{ "name": "X", "joinphrase": "" }]
                        }
                    ]
                }
            ]
        });
        let server = MockServer::start().await;
        mount_album_tracks(&server, release).await;
        let provider = provider_for(&server);
        let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
        assert_eq!(3, tracks.len());
        assert_eq!(
            None, tracks[0].duration_ms,
            "negative length clamps to None"
        );
        assert_eq!(
            None, tracks[1].duration_ms,
            "above-24h length clamps to None"
        );
        assert_eq!(
            Some(240_000),
            tracks[2].duration_ms,
            "an in-bounds length passes through unchanged"
        );
    }

    #[tokio::test]
    async fn album_tracks_two_disc_preserves_disc_boundaries() {
        let two_disc = serde_json::json!({
            "id": RELEASE_MBID,
            "title": "A Double Album",
            "media": [
                {
                    "position": 1,
                    "tracks": [
                        { "number": "1", "position": 1, "title": "D1T1", "artist-credit": [{ "name": "X", "joinphrase": "" }] },
                        { "number": "2", "position": 2, "title": "D1T2", "artist-credit": [{ "name": "X", "joinphrase": "" }] }
                    ]
                },
                {
                    "position": 2,
                    "tracks": [
                        { "number": "1", "position": 1, "title": "D2T1", "artist-credit": [{ "name": "X", "joinphrase": "" }] },
                        { "number": "2", "position": 2, "title": "D2T2", "artist-credit": [{ "name": "X", "joinphrase": "" }] }
                    ]
                }
            ]
        });
        let server = MockServer::start().await;
        mount_album_tracks(&server, two_disc).await;
        let provider = provider_for(&server);
        let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
        assert_eq!(4, tracks.len());
        assert_eq!((1, 1), (tracks[0].disc_number, tracks[0].track_number));
        assert_eq!((1, 2), (tracks[1].disc_number, tracks[1].track_number));
        // Disc 2 — numbering restarts per disc.
        assert_eq!((2, 1), (tracks[2].disc_number, tracks[2].track_number));
        assert_eq!((2, 2), (tracks[3].disc_number, tracks[3].track_number));
    }

    // Every retried attempt — not just the first — must pass through the 1-req/sec rate-limit bucket, or a jittered backoff dipping below 1 s could breach MusicBrainz's hard cap.
    #[tokio::test]
    async fn retries_are_rate_limited_too() {
        let server = MockServer::start().await;
        let arrivals = mount_arrival_recorder(&server, ResponseTemplate::new(503)).await;
        let start = Instant::now();
        let provider = provider_spacing_refill(&server);
        let err = provider
            .search_artist("anything")
            .await
            .expect_err("persistent 503 must error");
        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
        assert_one_per_window(3, start, &arrivals);
    }

    #[tokio::test]
    async fn too_many_requests_maps_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let provider = provider_fast_refill(&server);
        let err = provider
            .search_artist("anything")
            .await
            .expect_err("429 must error");
        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
    }

    #[tokio::test]
    async fn malformed_body_maps_to_malformed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                // Missing the mandatory `name`.
                "id": ARTIST_MBID
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .get_artist_by_mbid(&mbid(ARTIST_MBID))
            .await
            .expect_err("missing name must error");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn sparse_artist_record_deserializes_ok() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": ARTIST_MBID,
                "name": "Minimal"
            })))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let artist = provider
            .get_artist_by_mbid(&mbid(ARTIST_MBID))
            .await
            .expect("sparse record is Ok, not Malformed");
        assert_eq!("Minimal", artist.name);
        assert_eq!(None, artist.country);
        assert_eq!(None, artist.disambiguation);
        assert!(artist.genres.is_empty());
    }

    #[tokio::test]
    async fn partial_dates_parse_to_year() {
        let body = serde_json::json!({
            "release-group-count": 2,
            "release-groups": [
                { "id": RG_MBID, "title": "Bare Year", "primary-type": "Album", "first-release-date": "1969" },
                { "id": "1b022e01-4da6-387b-8658-8678046e4cef", "title": "Year Month", "primary-type": "Album", "first-release-date": "1969-08" }
            ]
        });
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let albums = provider
            .artist_release_groups(&mbid(ARTIST_MBID))
            .await
            .expect("browse");
        assert_eq!(Some(1969), albums[0].year);
        assert_eq!(Some(1969), albums[1].year);
    }

    #[test]
    fn empty_user_agent_is_rejected() {
        let err = MusicBrainzConfig::new("   ".to_owned()).expect_err("blank UA rejected");
        assert!(
            matches!(err, MetadataError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn configured_user_agent_is_sent_on_the_wire() {
        let server = MockServer::start().await;
        // Capture the inbound UA: it must equal the configured value, NOT the
        // default `cider/<version>` that the builder stamps.
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .and(wiremock::matchers::header("user-agent", UA))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "offset": 0, "artists": []
            })))
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        provider.search_artist("anything").await.expect("search");
        // The mock's `.expect(1)` with the header matcher asserts the UA; the
        // server verifies on drop.
    }

    // Settings stores the contact as `cider ( <contact> )`, with no version (the SPA has none to give).
    #[tokio::test]
    async fn a_versionless_cider_user_agent_carries_the_version_on_the_wire() {
        let server = MockServer::start().await;
        let expected = format!("cider/{} ( ops@example.com )", env!("CARGO_PKG_VERSION"));
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .and(wiremock::matchers::header("user-agent", expected.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "offset": 0, "artists": []
            })))
            .expect(1)
            .mount(&server)
            .await;
        let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("base url parses");
        let config = MusicBrainzConfig::new("cider ( ops@example.com )".to_owned())
            .expect("a contact-only User-Agent is a valid config")
            .with_base_url(base);
        let provider = MusicBrainzProvider::create_with_retry(config, test_util::fast_retry(3))
            .expect("provider builds");

        provider
            .search_artist("anything")
            .await
            .expect("the versioned User-Agent reaches the mock");
    }

    // Real time is used deliberately, with no sleeps: tokio's paused clock auto-advances whenever the runtime idles on wiremock's real socket I/O, firing the HTTP client's timeouts spuriously.
    #[tokio::test]
    async fn rate_limiter_serialises_concurrent_calls() {
        let server = MockServer::start().await;
        let arrivals = mount_arrival_recorder(
            &server,
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "offset": 0, "artists": []
            })),
        )
        .await;
        let start = Instant::now();
        let provider = provider_spacing_refill(&server);
        let mut handles = Vec::new();
        for _ in 0..3 {
            let p = Arc::clone(&provider);
            handles.push(tokio::spawn(async move { p.search_artist("x").await }));
        }
        for handle in handles {
            handle.await.expect("task joins").expect("search ok");
        }
        assert_one_per_window(3, start, &arrivals);
    }

    // A hostile `Location:` to another host cannot turn the client into an SSRF primitive.
    #[tokio::test]
    async fn cross_host_redirect_is_not_followed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/artist"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "http://cross-host.invalid/landing"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let provider = provider_for(&server);
        let err = provider
            .search_artist("anything")
            .await
            .expect_err("a 302 must fail closed, not follow cross-host");
        assert!(
            matches!(err, MetadataError::Unreachable { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    #[ignore = "hits the live MusicBrainz API; run opt-in"]
    async fn live_musicbrainz_smoke() {
        let ua = std::env::var("MUSICBRAINZ_USER_AGENT")
            .expect("MUSICBRAINZ_USER_AGENT set for live smoke");
        let config = MusicBrainzConfig::new(ua).expect("config");
        let provider = MusicBrainzProvider::create(config).expect("provider");
        let results = provider
            .search_artist("Radiohead")
            .await
            .expect("live search");
        assert!(!results.is_empty(), "Radiohead should return candidates");
    }
}
