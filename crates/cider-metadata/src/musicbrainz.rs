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
mod test;
