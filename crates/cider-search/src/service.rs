//! Storage-backed search / grab / queue entry points the REST layer
//! drive.
//!
//! `cider-api` may depend on this orchestrator and `cider-storage`, but
//! never on the adapter crates (`cider-indexers` / `cider-download`)
//! directly. So the
//! adapter-touching work lives here.
//!
//! Search results are ephemeral — there is no server-side cache.

use std::collections::hash_map::DefaultHasher;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use cider_http::cache::CacheStatus;
use cider_http::client::RedirectPolicy;
use cider_http::egress::EgressGuard;
use cider_http::error::{HttpError, read_body_capped};
use futures_util::future;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::sync::OnceCell;
use tokio::task::{JoinError, JoinSet};
use url::{ParseError, Url};
use utoipa::ToSchema;

use cider_common::config::SecretString;
use cider_common::hex;
use cider_common::settings_validation::{
    DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy, INDEXER_URL_LABEL,
};
use cider_common::slsk::{self, SEPARATORS, SlskAddress};
use cider_core::{
    GrabStatus, GrabTargetKind, ImdbId, IndexerTimeout, MediaType, ProfileLanguage, QualityProfile,
    QualityTier, ReleaseLanguages, ReleaseProtocol, SoulseekMatch, Source, SourceSignals,
    TrackerKind,
};
use cider_download::nzb::{Nzb, Unreadable};
use cider_download::{
    CategoryWrites, ClientEndpoint, CopyFault, DownloadClient, DownloadClientConfig,
    DownloadClientExt as _, DownloadClientId, DownloadError, DownloadHandle, EnqueueRequest,
    FileSelection, PathMappings, PeerFile, QueueItem, QueueState, ReleaseUrl, ReleaseUrlKind,
    TransferFailures, WantedFiles, build as build_download,
};
use cider_indexers::{
    Grabbable, Indexer, IndexerCategory, IndexerError, IndexerId, Release, SearchRequest, Session,
    TrackerConfig, build as build_tracker, build_grabbable,
};
use cider_storage::{
    AnswerCache, BlocklistSnapshot, CoveredFile, DownloadClientRecord, GrabRecord,
    GrabRegistration, GrabTarget, GrabbedBy, IndexerRecord, IndexerSearchOutcome, NewGrab,
    SearchDial, SearchOutcomeKind, SitOutChange, SourceCause, SourceNames, Storage, StorageError,
};

use crate::AdapterCache;
use crate::album_match::{
    self, AlbumCandidate, Credit, ExpectedAlbum, SoulseekQuery, match_albums, seen_folders,
};
use crate::orchestrator::{
    self, DialDeadline, DialOutcome, DialRun, DialledIndexer, RankedRelease, SearchContext,
    SearchOrchestrator, SearchOutcome, SearchQuery, SearchTarget, fanout_deadline,
};
use crate::probe;
use crate::release_order::ReleaseOrder;
use crate::scoring::{
    MarkerScope, MatchScore, ReleaseSignals, TierSource, UnmatchedReason, unmatched_reason,
};
use crate::torrent_meta::{self, FileListing};

mod album_search;
mod track_search;

pub use album_search::{
    AlbumCandidates, AlbumRequest, CandidatesFor, FailedLeg, JudgedReleases, PeerFolder,
    peer_file_folder, peer_folder,
};
pub use track_search::{TrackRequest, TrackSearch};

const MAGNET_PREFIX: &str = "magnet:";
// The magnet-URI parameter naming the content by its exact topic, such as `urn:btih:<info-hash>`.
const MAGNET_EXACT_TOPIC: &str = "xt";
const LOCATION_HEADER: &str = "location";
// The egress-guard label a refused `.torrent` download URL is reported under, in the wording the indexer and download-client guards use for their URLs.
const RELEASE_URL_LABEL: &str = "release download url";
const TORRENT_SCHEMES: [&str; 2] = ["http", "https"];
const NZB_NEEDS_USENET_CLIENT: &str =
    "an .nzb release needs an enabled SABnzbd or NZBGet download client";

/// Whether an indexer of `kind` joins the default release fan-out every
/// movie, episode and album search runs: the torrent and Usenet indexers.
///
/// A Soulseek row never does: its raw per-file hits are only meaningful
/// through `search_soulseek_albums` and the album matcher, and in the fan-out
/// they would outrank the folder candidate with per-file URLs no download
/// client accepts.
#[must_use]
pub const fn joins_torrent_fan_out(kind: TrackerKind) -> bool {
    !matches!(kind, TrackerKind::Soulseek)
}

/// Whether a search of `media` asks an indexer of `kind`: a Soulseek row only
/// a music search, every other row a search of any media.
#[must_use]
pub const fn searched_for(media: MediaType, kind: TrackerKind) -> bool {
    matches!(media, MediaType::Music) || joins_torrent_fan_out(kind)
}

fn dialled_record(records: &[IndexerRecord], indexer: IndexerId) -> Option<&IndexerRecord> {
    records.iter().find(|record| record.id == indexer.row())
}

pub const fn answer_cache(cache: CacheStatus) -> AnswerCache {
    match cache {
        CacheStatus::Hit => AnswerCache::Hit,
        CacheStatus::Miss => AnswerCache::Miss,
    }
}

fn search_dial(indexer_id: i64, dialled: &DialledIndexer) -> SearchDial {
    let retry_after = match &dialled.outcome {
        DialOutcome::RateLimited { retry_after, .. } => *retry_after,
        DialOutcome::Answered { .. }
        | DialOutcome::Cut { .. }
        | DialOutcome::TimedOut { .. }
        | DialOutcome::Failed { .. } => None,
    };
    SearchDial {
        outcome: recorded_outcome(indexer_id, dialled),
        reason: dialled
            .failure()
            .map_or_else(String::new, |failure| failure.reason.to_owned()),
        retry_after,
    }
}

fn recorded_outcome(indexer_id: i64, dialled: &DialledIndexer) -> IndexerSearchOutcome {
    let (kind, cache) = match &dialled.outcome {
        DialOutcome::Answered { cache } => (SearchOutcomeKind::Answered, cache.map(answer_cache)),
        DialOutcome::Cut { .. } => (SearchOutcomeKind::Cut, None),
        DialOutcome::TimedOut { .. } => (SearchOutcomeKind::of_cause(SourceCause::TimedOut), None),
        DialOutcome::RateLimited { .. } => {
            (SearchOutcomeKind::of_cause(SourceCause::RateLimited), None)
        }
        DialOutcome::Failed { cause, .. } => (SearchOutcomeKind::of_cause(*cause), None),
    };
    IndexerSearchOutcome {
        indexer_id,
        kind,
        cache,
        duration: dialled.elapsed,
    }
}

// The Soulseek leg's wall-time cap for one album when the caller passes no
// deadline (the engine loop) is the longest of its searches' own deadlines
// (each its request timeout, the wait for a rate token or a search slot
// included, plus the fan-out margin) plus this margin, so a loop search queued
// behind picker searches still polls a whole ceiling, ends on its own and
// returns its last poll. Further Soulseek rows get only the remainder.
const SOULSEEK_TICK_MARGIN: Duration = Duration::from_secs(5);

// Each survivor cost a `.torrent` fetch, so the bound stops a large-discography artist from turning one fallback into dozens of credential-bearing fetches; the candidates are score-ordered, so the best packs are inspected first.
const MAX_PACK_CANDIDATES: usize = 20;

// Enough that one slow tracker does not serialise the pass behind it, few enough not to burst credential-bearing fetches at a tracker.
const VERIFY_CONCURRENCY: usize = 4;

const HTTP_NOT_FOUND: u16 = 404;
const HTTP_GONE: u16 = 410;
const NOT_ON_THE_ALBUM: &str = "an item grab names a track that is not on its album";
const NO_FILE_LIST: &str = "the release has no file list to choose a track's file from";
const NO_TRACK_FILE: &str = "the release's file list holds no file of the track";
const NO_PEER_FILE: &str = "the Soulseek link names no file in a folder";
const NO_EPISODE_FILE: &str = "the release's file list names no episode the grab covers";
const NZB_UNREADABLE: &str = "the NZB does not read";

/// Failure modes of the storage-backed search / grab / queue service.
///
/// Mapped to the API error envelope by `cider-api` via its `From` impl; the
/// orchestrator never renders HTTP itself.
#[derive(Debug, thiserror::Error)]
pub enum SearchServiceError {
    /// A persistence operation failed.
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    /// A download client operation failed.
    #[error("download client error: {0}")]
    Download(#[source] DownloadError),
    /// Fetching the release's `.torrent` or `.nzb` file before enqueue failed,
    /// so the release was not pushed. Carries what was fetched and why it
    /// failed; a link that carries the indexer's API key appears as its origin
    /// only.
    #[error("release fetch failed: {0}")]
    Fetch(String),
    /// The indexer answered the release's `.torrent` or `.nzb` link with 404
    /// Not Found or 410 Gone: that copy of the release cannot be fetched again.
    #[error("release fetch failed: {0}")]
    ReleaseGone(String),
    /// No enabled download client is configured, so the operation cannot
    /// run.
    #[error("no enabled download client configured")]
    NoDownloadClient,
    /// The request was malformed (bad URL, etc.).
    #[error("invalid request: {0}")]
    Invalid(String),
    /// A stored indexer's adapter could not be built from its record.
    #[error("invalid request: {0}")]
    IndexerBuild(#[source] IndexerError),
    #[error("invalid request: indexer URL: {0}")]
    ParseIndexerUrl(#[source] ParseError),
    #[error("invalid request: download-client URL: {0}")]
    ParseDownloadClientUrl(#[source] ParseError),
    /// A release link does not parse; the refusal never echoes the link, which
    /// can carry an indexer key.
    #[error("invalid request: release URL is not a valid URL: {0}")]
    ParseReleaseUrl(#[source] ParseError),
    /// Download clients are enabled, but none of their kinds accepts the
    /// release's transport, so it was never pushed. Carries
    /// [`unserviceable_release_message`]'s text, and renders with the same
    /// prefix and status as [`Self::Invalid`].
    #[error("invalid request: {0}")]
    NoCapableClient(String),
    /// A stored download-client URL is not a permitted egress target under the
    /// operator's policy — by its literal before the dial, or by what its
    /// hostname or a redirect hop resolved to at connect time — so the client
    /// was never reached. Carries the egress
    /// guard's own rejection wording — the same text the API write boundary and
    /// the `/test` probe return.
    #[error("{0}")]
    EgressBlocked(String),
    /// A release's `.torrent` URL — indexer-supplied, not operator-configured —
    /// is not a permitted egress target, so it was never fetched. Distinct from
    /// [`Self::EgressBlocked`] because it condemns the release, not the
    /// operator's configuration: a grab of it fails like any unusable release,
    /// so the automatic loops damp it rather than retry it every tick.
    #[error("{0}")]
    ReleaseEgressBlocked(String),
    /// A download was not removed: an open grab still waits on it.
    #[error("an open grab still waits on this download; its files were kept")]
    StillGrabbed,
}
impl SearchServiceError {
    /// Whether this is one indexer's own unusable row or link, which a search
    /// over several indexers sets aside, rather than a fault every search
    /// shares.
    #[must_use]
    pub const fn is_indexer_fault(&self) -> bool {
        match self {
            Self::Invalid(_)
            | Self::IndexerBuild(_)
            | Self::ParseIndexerUrl(_)
            | Self::ParseDownloadClientUrl(_)
            | Self::ParseReleaseUrl(_) => true,
            Self::Storage(_)
            | Self::Download(_)
            | Self::Fetch(_)
            | Self::ReleaseGone(_)
            | Self::NoDownloadClient
            | Self::NoCapableClient(_)
            | Self::EgressBlocked(_)
            | Self::ReleaseEgressBlocked(_)
            | Self::StillGrabbed => false,
        }
    }

    /// Why `client` could not be read, for the operator, in the words a Test
    /// of it uses.
    #[must_use]
    pub fn client_failure(&self, client: &DownloadClientRecord) -> String {
        match self {
            Self::Download(source) => {
                ClientEndpoint::stored(client.kind, &client.url).failure(source)
            }
            other => probe::redacted_reason(other),
        }
    }
}

/// A download client the connect-time egress guard refused — its hostname
/// resolved to, or a redirect named, a blocked address — is the operator's
/// configuration, exactly as a pre-dial refusal of its stored URL is, so it
/// becomes [`SearchServiceError::EgressBlocked`] rather than an upstream
/// failure.
impl From<DownloadError> for SearchServiceError {
    fn from(err: DownloadError) -> Self {
        let refusal = err.egress_refusal().map(str::to_owned);
        refusal.map_or_else(|| Self::Download(err), Self::EgressBlocked)
    }
}

impl From<SearchServiceError> for cider_common::error::CiderError {
    fn from(err: SearchServiceError) -> Self {
        use SearchServiceError as E;
        match err {
            E::Storage(storage) => storage.into(),
            E::Download(silent @ DownloadError::NoAnswer { .. }) => {
                Self::NoAnswer(silent.to_string())
            }
            // A refused request or copy is a caller error carrying an
            // actionable reason, not an upstream outage hidden behind a bare 502.
            E::Download(download) => download
                .refusal_message()
                .map_or_else(|| Self::Upstream(download.to_string()), Self::Unprocessable),
            E::Fetch(_) | E::ReleaseGone(_) => Self::Upstream(err.to_string()),
            E::NoDownloadClient | E::StillGrabbed => Self::Unprocessable(err.to_string()),
            E::IndexerBuild(build) => Self::BadRequest(build.to_string()),
            E::ParseIndexerUrl(source) => Self::BadRequest(format!("indexer URL: {source}")),
            E::ParseDownloadClientUrl(source) => {
                Self::BadRequest(format!("download-client URL: {source}"))
            }
            E::ParseReleaseUrl(source) => {
                Self::BadRequest(format!("release URL is not a valid URL: {source}"))
            }
            // Same 400 the write boundary and `/test` return for the same stored
            // URL, so the operator reads one verdict wherever the dial is
            // attempted.
            E::Invalid(reason)
            | E::NoCapableClient(reason)
            | E::EgressBlocked(reason)
            | E::ReleaseEgressBlocked(reason) => Self::BadRequest(reason),
        }
    }
}

/// An optional free-form grab target, stored verbatim on the grab's history
/// row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaTarget {
    /// Free-form target hint (e.g. a library folder or label). Optional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The score breakdown, in a wire shape (component name → contribution).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScoreView {
    /// Sum of every component contribution.
    pub total: i32,
    /// Per-component contribution keyed by stable component name.
    pub components: std::collections::BTreeMap<String, i32>,
}

impl From<&MatchScore> for ScoreView {
    fn from(score: &MatchScore) -> Self {
        Self {
            total: score.total,
            components: score
                .components
                .iter()
                .map(|(key, value)| ((*key).to_owned(), *value))
                .collect(),
        }
    }
}

/// One release the search saw on an indexer but dropped before it could become a
/// grab candidate, for a reason that may indicate a parser gap.
///
/// Not a wire type: it never leaves the process.
/// Healthy policy drops are never reported here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmatchedRelease {
    /// Raw release title as the indexer reported it.
    pub title: String,
    /// Coarse, code-derived reason the release could not be classified.
    pub reason: UnmatchedReason,
}

/// What a targeted search kept, dropped and got no answer from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TargetedSearch {
    /// Ranked, non-disqualified releases best → worst — the grab candidates.
    pub kept: Vec<ReleaseView>,
    /// Releases dropped for a parser-gap-suspect reason (never healthy drops).
    pub unmatched: Vec<UnmatchedRelease>,
    /// How many releases the indexers returned that scoring dropped, healthy
    /// drops (a tier or language the profile refuses) included.
    pub refused: usize,
    /// The indexers that failed or timed out, and whether any indexer answered.
    pub failures: IndexerFailures,
}

/// A primary result plus the "seen but unmatched" releases observed while
/// producing it and the indexers that gave no answer.
///
/// Like [`UnmatchedRelease`], never a wire type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosed<T> {
    /// The seam's primary result.
    pub value: T,
    /// Releases dropped for a parser-gap-suspect reason (never healthy drops).
    pub unmatched: Vec<UnmatchedRelease>,
    /// The indexers that failed or timed out, and whether any indexer answered.
    pub failures: IndexerFailures,
}

impl<T> Diagnosed<T> {
    /// This result with `f` applied to its value, its unmatched releases and
    /// failures as they are.
    pub fn map<U, F>(self, f: F) -> Diagnosed<U>
    where
        F: FnOnce(T) -> U,
    {
        Diagnosed {
            value: f(self.value),
            unmatched: self.unmatched,
            failures: self.failures,
        }
    }
}

/// The indexers one or more searches got no answer from, one entry each,
/// whether any indexer those searches asked did answer, and the indexers they
/// would have asked that sat out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexerFailures {
    failed: Vec<(IndexerId, IndexerFailureView)>,
    answered: bool,
    // Dialled, and a wait or cider's own budget ended the dial: rate limited, timed out or cut.
    missed: Vec<(IndexerId, String)>,
    sat_out: Vec<(IndexerId, SatOut)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SatOut {
    name: String,
    cause: SourceCause,
    until: i64,
}

impl IndexerFailures {
    /// These failures followed by `other`'s, still one entry per indexer (its
    /// first reason kept), answered when either was.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let Self {
            failed,
            answered,
            missed,
            sat_out,
        } = other;
        let merged = failed.into_iter().fold(
            Self {
                answered: self.answered || answered,
                ..self
            },
            |failures, (indexer, failure)| failures.with(indexer, failure),
        );
        let merged = missed
            .into_iter()
            .fold(merged, |failures, (indexer, name)| {
                failures.missing(indexer, name)
            });
        sat_out
            .into_iter()
            .fold(merged, |failures, (indexer, run)| {
                failures.sitting(indexer, run)
            })
    }

    /// Whether at least one indexer was asked and none of them answered.
    #[must_use]
    pub fn every_indexer_failed(&self) -> bool {
        !self.answered && !self.failed.is_empty()
    }

    /// The sources the searches missed: ones they would have asked that sat
    /// out for a rate limit or for timeouts, then ones they asked that rate
    /// limited them, timed out or were cut short.
    #[must_use]
    pub fn missed_sources(&self) -> SourceNames {
        SourceNames::new(
            self.waiting_out()
                .chain(self.missed.iter().map(|(_, name)| name.as_str())),
        )
    }

    /// The sources that sat out for a rate limit or for timeouts, when the
    /// searches asked no source and at least one sat out so; else `None`.
    #[must_use]
    pub fn unavailable_sources(&self) -> Option<SourceNames> {
        let asked = self.answered || !self.failed.is_empty();
        let waiting = SourceNames::new(self.waiting_out());
        (!asked && !waiting.is_empty()).then_some(waiting)
    }

    /// Searches that `answered` or not, failed nowhere, missed the dialled
    /// sources `missed` and left out each of `sat_out` (its name, cause and
    /// until).
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn from_parts(
        answered: bool,
        missed: &[&str],
        sat_out: &[(&str, SourceCause, i64)],
    ) -> Self {
        let failures = missed.iter().zip(1..).fold(
            Self {
                answered,
                ..Self::default()
            },
            |failures, (name, row)| failures.missing(IndexerId::new(row), (*name).to_owned()),
        );
        sat_out.iter().zip((1..).skip(missed.len())).fold(
            failures,
            |failures, (&(name, cause, until), row)| {
                failures.sitting(
                    IndexerId::new(row),
                    SatOut {
                        name: name.to_owned(),
                        cause,
                        until,
                    },
                )
            },
        )
    }

    fn waiting_out(&self) -> impl Iterator<Item = &str> {
        self.sat_out
            .iter()
            .filter(|(_, run)| run.cause.is_search_cleared())
            .map(|(_, run)| run.name.as_str())
    }

    fn with(mut self, indexer: IndexerId, failure: IndexerFailureView) -> Self {
        if !self.failed.iter().any(|(kept, _)| *kept == indexer) {
            self.failed.push((indexer, failure));
        }
        self
    }

    fn missing(mut self, indexer: IndexerId, name: String) -> Self {
        if !self.missed.iter().any(|(kept, _)| *kept == indexer) {
            self.missed.push((indexer, name));
        }
        self
    }

    fn sitting(mut self, indexer: IndexerId, run: SatOut) -> Self {
        if !self.sat_out.iter().any(|(kept, _)| *kept == indexer) {
            self.sat_out.push((indexer, run));
        }
        self
    }

    fn of_dials(dialled: &[DialledIndexer], names: &HashMap<IndexerId, String>) -> Self {
        let empty = Self {
            answered: dialled
                .iter()
                .any(|dialled| matches!(dialled.outcome, DialOutcome::Answered { .. })),
            ..Self::default()
        };
        dialled.iter().fold(empty, |failures, dialled| {
            let failures = match dialled.failure() {
                Some(failure) => failures.with(
                    failure.indexer,
                    indexer_failure(names, failure.indexer, failure.reason),
                ),
                None => failures,
            };
            if matches!(
                dialled.outcome,
                DialOutcome::Cut { .. }
                    | DialOutcome::TimedOut { .. }
                    | DialOutcome::RateLimited { .. }
            ) {
                failures.missing(
                    dialled.indexer,
                    indexer_display_name(names, dialled.indexer),
                )
            } else {
                failures
            }
        })
    }

    fn of_runs(records: &[IndexerRecord], sitting: &[i64], now: i64) -> Self {
        records
            .iter()
            .filter(|record| sitting.contains(&record.id))
            .filter_map(|record| {
                let run = record.sit_out.as_ref().filter(|run| run.holds(now))?;
                Some((
                    IndexerId::new(record.id),
                    SatOut {
                        name: record.name.clone(),
                        cause: run.cause(),
                        until: run.until(),
                    },
                ))
            })
            .fold(Self::default(), |failures, (indexer, run)| {
                failures.sitting(indexer, run)
            })
    }
}

/// Why a source sits out the default searches, as served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceCauseView {
    /// Its site is rate limiting cider.
    RateLimited,
    /// It timed out searches in a row.
    TimedOut,
    /// A bot challenge answers in its place.
    Challenged,
    /// It refuses cider's credential or login.
    AuthRefused,
    /// It cannot be reached, or answers an error status.
    Unreachable,
    /// Its answer cannot be read.
    Malformed,
    /// It fails in another way.
    Failed,
    /// The egress policy refuses its stored URL.
    Blocked,
}

impl From<SourceCause> for SourceCauseView {
    fn from(cause: SourceCause) -> Self {
        match cause {
            SourceCause::RateLimited => Self::RateLimited,
            SourceCause::TimedOut => Self::TimedOut,
            SourceCause::Challenged => Self::Challenged,
            SourceCause::AuthRefused => Self::AuthRefused,
            SourceCause::Unreachable => Self::Unreachable,
            SourceCause::Malformed => Self::Malformed,
            SourceCause::Failed => Self::Failed,
            SourceCause::Blocked => Self::Blocked,
        }
    }
}

/// One source a release search would have asked that sat out instead, so
/// the search's result lacks its releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SkippedSourceView {
    /// The source's name.
    pub indexer: String,
    /// Why it sits out.
    pub cause: SourceCauseView,
    /// Unix seconds: when a rate limit or a run of timeouts lets it back into
    /// the searches, or when cider checks it again.
    pub until: i64,
}

/// One indexer a release search got no answer from: it failed or timed out,
/// so the search's result lacks its releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct IndexerFailureView {
    /// The indexer's name.
    pub indexer: String,
    /// Why the indexer gave no answer: one line of bounded length, with any
    /// credential-bearing URL redacted.
    pub reason: String,
}

/// A release search's ranked releases and the indexers it got no answer from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, ToSchema)]
pub struct ReleaseSearchView {
    /// Ranked releases, best first.
    pub releases: Vec<ReleaseView>,
    /// The indexers that failed or timed out, one entry each; `releases` lacks
    /// what they would have returned.
    pub failures: Vec<IndexerFailureView>,
    /// The sources the search would have asked that sat out, one entry each,
    /// but a source a bot challenge parks; `releases` lacks what they would
    /// have returned.
    pub skipped: Vec<SkippedSourceView>,
}

impl ReleaseSearchView {
    /// `releases` beside the indexers `failures` names, in the order they first
    /// failed, and the sources it says sat out.
    #[must_use]
    pub fn new(releases: Vec<ReleaseView>, failures: IndexerFailures) -> Self {
        Self {
            releases,
            failures: failures
                .failed
                .into_iter()
                .map(|(_, failure)| failure)
                .collect(),
            skipped: failures
                .sat_out
                .into_iter()
                .filter(|(_, run)| !run.cause.is_parked())
                .map(|(_, run)| SkippedSourceView {
                    indexer: run.name,
                    cause: run.cause.into(),
                    until: run.until,
                })
                .collect(),
        }
    }
}

/// One ranked release in a wire shape. Its download URL may carry the
/// indexer's API key; a view is served only on admin surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReleaseView {
    /// Stable content-derived id (SHA-256 of `download_url`). Lets the SPA
    /// correlate a result without a server-side cache.
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent`, `.nzb` or `slsk://` URL — the download target.
    pub download_url: String,
    /// The network the release is downloaded over. Never serialised.
    #[serde(skip)]
    pub protocol: ReleaseProtocol,
    /// Total release size in bytes.
    pub size_bytes: u64,
    /// Seeder count, when the tracker reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeders: Option<u32>,
    /// Leecher count, when the tracker reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leechers: Option<u32>,
    /// Resolved quality-tier discriminant for this release.
    pub quality: String,
    /// Publication time as reported by the tracker, Unix seconds. Matches
    /// the project's `i64`-timestamp wire convention (see the config views).
    pub published_at: i64,
    /// Newznab numeric category codes this release belongs to.
    pub categories: Vec<u16>,
    /// The indexer whose copy this is: it served `download_url`, and a grab of
    /// the release is labelled with it.
    pub served_by: String,
    /// Indexer instance ids that returned this release.
    pub indexers: Vec<String>,
    /// The score breakdown against the active profile.
    pub score: ScoreView,
    /// Peer ranking signals for a Soulseek-sourced candidate,
    /// read only to order releases of equal score. `None` for torrent
    /// releases. In-process only — `#[serde(skip)]` because the SPA never
    /// re-ranks, so this stays off the wire and out of the OpenAPI schema.
    #[serde(skip)]
    pub source_signals: Option<SourceSignals>,
    /// The IMDb title the indexer tagged this release with, when it supplies
    /// one — an uploader's claim the movie acceptance predicate reads as
    /// evidence against a different film. In-process only — `#[serde(skip)]`,
    /// like `source_signals`: nothing on the wire reads it, so it stays out of
    /// the OpenAPI schema.
    #[serde(skip)]
    pub imdb_id: Option<ImdbId>,
    /// The source the release name states, if any. Never serialized.
    #[serde(skip)]
    pub source: Option<Source>,
    /// The audio languages and markers the release name states, if any. Never
    /// serialized.
    #[serde(skip)]
    pub languages: Option<ReleaseLanguages>,
    /// The album's expected audio-file count for a Soulseek candidate.
    /// `None` for torrents. Informational search output: the grab-time
    /// count gate no longer reads a client-echoed value — the server persists this
    /// count at match time and looks it up by `release_id` at grab — so
    /// this field is display metadata, not a trust input the grab reads back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_audio_count: Option<u32>,
    /// What the search matched of a Soulseek candidate; `None` for every other
    /// candidate. Never serialized.
    #[serde(skip)]
    pub soulseek_match: Option<SoulseekMatch>,
    /// The torrent-relative paths a grab of this pack-fallback candidate
    /// downloads: the album's files and their folder's non-audio files; `None`
    /// downloads the whole release. Never serialized.
    #[serde(skip)]
    pub pack_files: Option<WantedFiles>,
    /// The audio file a grab of this single-track candidate downloads, as its
    /// release lists it; `None` for every other candidate. Never serialized.
    #[serde(skip)]
    pub track_file: Option<String>,
    /// The NZB an automatic grab's file-list check read; `None` for every
    /// other candidate. Never serialized.
    #[serde(skip)]
    pub nzb: Option<Bytes>,
    /// The extensions of a Soulseek album folder's audio files, as the files
    /// write them; `None` for every other candidate. Never serialized.
    #[serde(skip)]
    pub audio_extensions: Option<BTreeSet<String>>,
    /// Whether the artist pack fallback chose this candidate: a grab of it
    /// downloads only the wanted album's files.
    #[serde(default)]
    pub pack: bool,
    /// Whether this release's `release_id` was on the download blocklist when the
    /// search ran — a snapshot as of that search, not a live verdict, so a
    /// release blocklisted after the search still reads `false` here.
    ///
    /// The automatic acquisition path gates on it: the engine's picker skips a
    /// flagged candidate, so nothing auto-grabs a reconciler-retired release. A
    /// manual grab is not gated — there the flag is displayed, so an operator
    /// re-grabs knowingly. Nothing filters or re-sorts on it: a flagged release is
    /// still returned, still ranked in place.
    //
    // Private — a security gate, not a data field: `pick` auto-grabs anything
    // reading `false`, so `from_ranked` (which takes a `BlocklistSnapshot`) is the
    // only mint outside a `test-util` build. A second release source (Soulseek
    // leg) therefore cannot hand `pick` a `ReleaseView` it stamped itself.
    // Deliberately NOT a doc comment: utoipa publishes `///` verbatim into the
    // OpenAPI `description`, and this rationale is internal, not wire contract.
    // Read it via `Self::blocklisted`; serde still (de)serialises the field, so the
    // wire shape is unchanged.
    blocklisted: bool,
}

impl ReleaseView {
    /// Whether the search that produced this view found `release_id` on the
    /// download blocklist. A snapshot as of that search, never a live check.
    #[must_use]
    pub const fn blocklisted(&self) -> bool {
        self.blocklisted
    }

    /// Whether its indexer reports no seeders for it; an unreported count is
    /// not.
    #[must_use]
    pub const fn is_unseeded(&self) -> bool {
        matches!(self.seeders, Some(0))
    }

    /// The release's link as its grab sends it: [`parse_release_url`]'s
    /// reading, except that the `http(s)` link of a [`ReleaseProtocol::Usenet`]
    /// release is its `.nzb`, never a `.torrent`.
    ///
    /// # Errors
    /// As [`parse_release_url`], for a link no grab accepts.
    pub fn release_url(&self) -> Result<ReleaseUrl, SearchServiceError> {
        parse_release_url(&self.download_url).map(|release_url| {
            match (release_url, self.protocol) {
                (ReleaseUrl::TorrentFile { url, content }, ReleaseProtocol::Usenet) => {
                    ReleaseUrl::NzbFile { url, content }
                }
                (release_url, _) => release_url,
            }
        })
    }

    /// Build a view with an arbitrary blocklist flag. **Test-only.**
    ///
    /// Gated behind the `test-util`
    /// feature so a production build cannot mint a view that fails open.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn from_parts(parts: ReleaseViewParts) -> Self {
        let ReleaseViewParts {
            release_id,
            title,
            download_url,
            protocol,
            size_bytes,
            seeders,
            leechers,
            quality,
            published_at,
            categories,
            served_by,
            indexers,
            score,
            source_signals,
            expected_audio_count,
            blocklisted,
        } = parts;
        let parsed = cider_parser::parse(&title);
        Self {
            release_id,
            title,
            download_url,
            protocol,
            size_bytes,
            seeders,
            leechers,
            quality,
            published_at,
            categories,
            served_by,
            indexers,
            score,
            source_signals,
            imdb_id: None,
            source: parsed.source,
            languages: parsed.language,
            expected_audio_count,
            soulseek_match: None,
            // In-process grab-planning field; a fixture models search output, not a
            // grab plan, so it is never a pack candidate.
            pack_files: None,
            track_file: None,
            nzb: None,
            audio_extensions: None,
            pack: false,
            blocklisted,
        }
    }

    /// The same view with `blocklisted` replaced. **Test-only.**
    ///
    /// For a fake search seam that models the real stamping — read the blocklist
    /// once, stamp every candidate it returns. Gated behind `test-util` for the
    /// same reason as [`Self::from_parts`].
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_blocklisted(mut self, blocklisted: bool) -> Self {
        self.blocklisted = blocklisted;
        self
    }

    fn from_ranked(
        ranked: &RankedRelease,
        names: &HashMap<IndexerId, String>,
        blocklist: &BlocklistSnapshot,
        barred: Barred<'_>,
    ) -> Self {
        let release_id = release_id(&ranked.release);
        let blocklisted = match barred {
            Barred::AnyEntry => blocklist.contains(&release_id),
            Barred::ForATrack { folder } => {
                blocklist.bars_any_title(&release_id)
                    || folder.is_some_and(|folder| {
                        blocklist.bars_any_title(&release_id_of_url(folder.as_str()))
                    })
            }
        };
        Self {
            release_id,
            title: ranked.release.title.clone(),
            download_url: ranked.release.download_url.to_string(),
            protocol: ranked.release.protocol,
            size_bytes: ranked.release.size_bytes,
            seeders: ranked.release.seeders,
            leechers: ranked.release.leechers,
            quality: ranked
                .tier
                .unwrap_or(QualityTier::Unknown)
                .as_str()
                .to_owned(),
            published_at: ranked.release.published_at.as_second(),
            categories: ranked
                .release
                .categories
                .iter()
                .map(|category| category.newznab_code())
                .collect(),
            served_by: indexer_display_name(names, ranked.served_by),
            indexers: ranked
                .indexers
                .iter()
                .map(|id| indexer_display_name(names, *id))
                .collect(),
            score: ScoreView::from(&ranked.score),
            source_signals: ranked.release.source_signals,
            imdb_id: ranked.release.imdb_id.clone(),
            source: ranked.parsed.source,
            languages: ranked.parsed.language.clone(),
            expected_audio_count: None,
            soulseek_match: None,
            pack_files: None,
            track_file: None,
            nzb: None,
            audio_extensions: None,
            pack: false,
            blocklisted,
        }
    }
}

#[derive(Clone, Copy)]
enum Barred<'folder> {
    AnyEntry,
    ForATrack { folder: Option<&'folder Url> },
}

/// Every [`ReleaseView`] field, for [`ReleaseView::from_parts`]. **Test-only.**
///
/// Gated behind `test-util`, which no production build
/// enables — outside a test the flag stays unforgeable.
#[cfg(feature = "test-util")]
pub struct ReleaseViewParts {
    /// Stable content-derived id (SHA-256 of `download_url`).
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent`, `.nzb` or `slsk://` URL — the download target.
    pub download_url: String,
    /// The network the release is downloaded over.
    pub protocol: ReleaseProtocol,
    /// Total release size in bytes.
    pub size_bytes: u64,
    /// Seeder count, when the tracker reported it.
    pub seeders: Option<u32>,
    /// Leecher count, when the tracker reported it.
    pub leechers: Option<u32>,
    /// Resolved quality-tier discriminant.
    pub quality: String,
    /// Publication time, Unix seconds.
    pub published_at: i64,
    /// Newznab numeric category codes.
    pub categories: Vec<u16>,
    /// The indexer whose copy this is.
    pub served_by: String,
    /// Indexer instance names that returned this release.
    pub indexers: Vec<String>,
    /// The score breakdown against the active profile.
    pub score: ScoreView,
    /// Peer ranking signals for a Soulseek candidate, else `None`.
    pub source_signals: Option<SourceSignals>,
    /// Expected audio-file count for a Soulseek candidate, else `None`.
    pub expected_audio_count: Option<u32>,
    /// The blocklist verdict the fixture models.
    pub blocklisted: bool,
}

// Every grab entry point funnels here, so a failed grab is diagnosable from the
// production default filter, not only under RUST_LOG=debug.
fn logged(
    release: &GrabRelease,
    result: Result<GrabAck, SearchServiceError>,
) -> Result<GrabAck, SearchServiceError> {
    if let Err(err) = &result {
        tracing::warn!(title = %cider_common::redact::log_excerpt(&release.title), error = %err, "grab failed");
    }
    result
}

// Surfaced so a folder that could not be matched is visible, not silently dropped.
fn rejected_folder_tally(
    releases: &[Release],
    candidates: &[AlbumCandidate],
) -> Vec<UnmatchedRelease> {
    let accepted: BTreeSet<(String, String)> = candidates
        .iter()
        .map(|candidate| (candidate.peer.clone(), candidate.remote_dir.clone()))
        .collect();
    seen_folders(releases)
        .into_iter()
        .filter(|folder| !accepted.contains(folder))
        .map(|(_, remote_dir)| UnmatchedRelease {
            title: folder_display_name(&remote_dir),
            reason: UnmatchedReason::AlbumFolderRejected,
        })
        .collect()
}

// What every view of one Soulseek leg shares.
#[derive(Clone, Copy)]
struct LegViews<'leg> {
    names: &'leg HashMap<IndexerId, String>,
    blocklist: &'leg BlocklistSnapshot,
    served_by: IndexerId,
    indexers: &'leg BTreeSet<IndexerId>,
    now: Timestamp,
}

struct SoulseekLeg<C> {
    kept: Vec<ReleaseView>,
    candidates: Vec<C>,
    releases: Vec<Release>,
    failures: IndexerFailures,
}

// `target`'s titles are the promo cliff's exemption set.
fn album_candidate_view(
    candidate: &AlbumCandidate,
    profile: &QualityProfile,
    target: &SearchTarget,
    leg: LegViews<'_>,
) -> ReleaseView {
    // A Soulseek folder name carries no quality tokens, so its own title
    // run is the whole name and the target-less rule can never fire. That
    // is the honest answer when the album row has no usable title —
    // better than a `Target` with nothing in it, which would apply the
    // targeted rule's aggression with no exemption to apply.
    let title = folder_display_name(&candidate.remote_dir);
    let scope = MarkerScope::for_search(target.titles(), &title);
    let mut view = soulseek_view(
        SoulseekFind {
            title: &title,
            download_url: &candidate.download_url,
            size_bytes: candidate.total_size_bytes,
            source_signals: candidate.source_signals,
            tier: candidate.tier,
            matched: &candidate.matched,
            barred: Barred::AnyEntry,
        },
        profile,
        leg,
        scope,
    );
    view.audio_extensions = Some(candidate.audio_extensions.clone());
    view
}

// What a Soulseek search found to grab: an album folder or one file.
#[derive(Clone, Copy)]
struct SoulseekFind<'find> {
    title: &'find str,
    download_url: &'find Url,
    size_bytes: u64,
    source_signals: Option<SourceSignals>,
    tier: QualityTier,
    matched: &'find SoulseekMatch,
    barred: Barred<'find>,
}

// A Soulseek find ranks on its files' tier, never its name, and its release id
// is stamped against the blocklist exactly as a torrent's is.
fn soulseek_view(
    find: SoulseekFind<'_>,
    profile: &QualityProfile,
    leg: LegViews<'_>,
    marker_scope: MarkerScope<'_>,
) -> ReleaseView {
    let LegViews {
        names,
        blocklist,
        served_by,
        indexers,
        now,
    } = leg;
    let release = Release {
        title: find.title.to_owned(),
        download_url: find.download_url.clone(),
        protocol: ReleaseProtocol::Soulseek,
        size_bytes: find.size_bytes,
        seeders: None,
        leechers: None,
        published_at: now,
        categories: BTreeSet::new(),
        source_signals: find.source_signals,
        audio: None,
        imdb_id: None,
    };
    let parsed = cider_parser::parse(&release.title);
    let signals = ReleaseSignals {
        title: &release.title,
        marker_scope,
        protocol: release.protocol,
        seeders: None,
        published_at: now,
        now,
        preferred_groups: &[],
        before_home_release: false,
        tier_source: TierSource::Files(find.tier),
        original_language: None,
    };
    let score = crate::scoring::score(&parsed, profile, &signals);
    let unmatched = unmatched_reason(&parsed, &score, signals.tier_source);
    let ranked = RankedRelease {
        tier: Some(find.tier),
        release,
        parsed,
        score,
        served_by,
        indexers: indexers.clone(),
        unmatched_reason: unmatched,
    };
    let mut view = ReleaseView::from_ranked(&ranked, names, blocklist, find.barred);
    view.expected_audio_count = Some(find.matched.audio_files());
    view.soulseek_match = Some(find.matched.clone());
    view
}

// The basename is peer-authored and reaches `ReleaseView.title` on the wire.
fn folder_display_name(remote_dir: &str) -> String {
    remote_dir
        .trim_end_matches(SEPARATORS)
        .rsplit(SEPARATORS)
        .next()
        .unwrap_or(remote_dir)
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// Drop every later copy of a `release_id`, then order the rest best first,
/// in the order every ranked list takes; releases that tie keep their order.
pub fn rank_releases(views: &mut Vec<ReleaseView>) {
    let mut seen = HashSet::new();
    views.retain(|view| seen.insert(view.release_id.clone()));
    views.sort_by_key(ReleaseOrder::of_view);
}

/// Which search chose an album grab's release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOrigin {
    /// The album-scoped search: the release downloads whole.
    AlbumSearch,
    /// The artist pack fallback: only the album's files download.
    PackFallback,
}

/// What [`SearchService::push_release`] pushes and records.
pub struct PushRequest<'release> {
    /// The release; its indexer label tells a `.torrent` from an `.nzb` and is
    /// recorded on the grab.
    pub release: &'release GrabRelease,
    /// Whether the `.torrent` fetch reaches its tracker through the label; else
    /// through the tracker whose host the link names.
    pub fetch_by_label: bool,
    /// The library title the grab is for, and which of its files download.
    pub target: PushTarget,
    /// Who chose the release, recorded on the grab.
    pub by: GrabbedBy,
    /// The operator's free-form hint, recorded verbatim.
    pub hint: Option<String>,
    /// The NZB the release's search read ([`ReleaseView::nzb`]), sent instead
    /// of fetching the link again; `None` fetches it. Read for a Usenet
    /// release only.
    pub nzb: Option<Bytes>,
}

/// The library title a push is for, and which of the release's files download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushTarget {
    /// No library title; every file downloads.
    Untargeted,
    /// A library title, downloading `pack`'s files.
    Title {
        /// The title the grab is recorded against.
        link: GrabTarget,
        /// Which of the release's files download.
        pack: FileSelection,
    },
    /// An album, downloading only its own files, chosen from the fetched
    /// `.torrent` and its tracklist; any other link downloads whole, and so
    /// does a selection keeping every audio and video file.
    AlbumPack {
        /// The album the grab is recorded against.
        album_id: i64,
    },
    /// One track of an album, downloading only the file chosen for it: from
    /// the fetched `.torrent`'s or NZB's file list, or the one file a Soulseek
    /// link names. A link offering no such file is refused, never downloaded
    /// whole for it, though a list holding no other audio or video file is.
    TrackItem {
        /// The album the grab is recorded against.
        album_id: i64,
        /// The album's track the grab covers.
        track_id: i64,
    },
    /// Episodes of a series, downloading only the files whose names read as
    /// one of them, chosen from the fetched `.torrent` or NZB; a link with no
    /// file list, an NZB none of whose files' names reads an episode and a
    /// selection keeping every video file download whole, a file list naming
    /// other episodes only is refused.
    EpisodePack {
        /// The series the grab is recorded against.
        series_id: i64,
        /// The series' episodes the grab covers.
        episode_ids: Vec<i64>,
    },
}

/// A release [`SearchService::push_release`] enqueued and recorded. Its grab
/// stays registered until this value drops.
pub struct Pushed<'storage> {
    pub grab: GrabRecord,
    _registering: GrabRegistration<'storage>,
}

/// Why [`SearchService::push_release`] pushed nothing, or recorded nothing.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// The release's link is not one cider grabs.
    #[error(transparent)]
    Link(SearchServiceError),
    /// A step after the link was read failed.
    #[error(transparent)]
    Push(#[from] SearchServiceError),
}

impl From<PushError> for SearchServiceError {
    fn from(err: PushError) -> Self {
        match err {
            PushError::Link(err) | PushError::Push(err) => err,
        }
    }
}

/// The download client a release was routed to.
#[derive(Clone)]
pub struct RoutedClient {
    /// The client's row id, which the grab is recorded against.
    pub id: i64,
    /// A handle to enqueue the release on.
    pub client: Arc<dyn DownloadClient>,
}

/// Chooses the download client a grab sends its release to.
#[async_trait::async_trait]
pub trait ClientRouter: Send + Sync {
    /// The client `release_url` routes to.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when none is enabled,
    /// [`SearchServiceError::NoCapableClient`] when no enabled kind takes the
    /// release, the lowest-id such client's own failure when none of them can
    /// be used, or a read failure.
    async fn route(&self, release_url: &ReleaseUrl) -> Result<RoutedClient, SearchServiceError>;

    /// Whether a client that can be used takes a release sent as `kind`; a
    /// release of a kind answered false cannot be routed.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when the client rows cannot be read.
    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError>;
}

/// The [`ClientRouter`] over the enabled download-client rows as they stand at
/// its first use.
///
/// A release goes to the lowest-id row whose kind takes it and whose client
/// builds; a row that does not build, egress-blocked or not, is passed over.
/// Each row's verdict is taken once per router.
pub struct StoredClients {
    storage: Storage,
    clients: AdapterCache,
    rows: OnceCell<Vec<StoredRow>>,
}

struct StoredRow {
    record: DownloadClientRecord,
    built: OnceLock<Result<Arc<dyn DownloadClient>, RowFault>>,
}

enum RowFault {
    Blocked(String),
    Unbuildable,
}

impl RowFault {
    const fn block_reason(&self) -> Option<&String> {
        match self {
            Self::Blocked(reason) => Some(reason),
            Self::Unbuildable => None,
        }
    }
}

impl StoredClients {
    /// A router over `storage`'s client rows; reads nothing until it routes.
    #[must_use]
    pub fn new(storage: Storage, clients: AdapterCache) -> Self {
        Self {
            storage,
            clients,
            rows: OnceCell::new(),
        }
    }

    async fn rows(&self) -> Result<&[StoredRow], SearchServiceError> {
        self.rows
            .get_or_try_init(|| async {
                self.storage
                    .download_clients()
                    .enabled()
                    .await
                    .map(|records| {
                        records
                            .into_iter()
                            .map(|record| StoredRow {
                                record,
                                built: OnceLock::new(),
                            })
                            .collect()
                    })
                    .map_err(SearchServiceError::from)
            })
            .await
            .map(Vec::as_slice)
    }

    fn built<'row>(&self, row: &'row StoredRow) -> &'row Result<Arc<dyn DownloadClient>, RowFault> {
        row.built.get_or_init(
            || match cached_download_client(&self.clients, &row.record) {
                Ok(client) => Ok(client),
                Err(err) => {
                    tracing::warn!(
                        client = %row.record.name,
                        client_id = row.record.id,
                        error = %err,
                        "download routing: passing over a client that does not build"
                    );
                    Err(match err {
                        SearchServiceError::EgressBlocked(reason) => RowFault::Blocked(reason),
                        _ => RowFault::Unbuildable,
                    })
                }
            },
        )
    }

    // The failure is not kept (an error does not clone), so an unbuildable row
    // is built once more to answer it; a blocked one answers the verdict read.
    fn refusal(&self, lowest: &StoredRow) -> Result<RoutedClient, SearchServiceError> {
        if let Some(reason) = self
            .built(lowest)
            .as_ref()
            .err()
            .and_then(RowFault::block_reason)
        {
            return Err(SearchServiceError::EgressBlocked(reason.clone()));
        }
        cached_download_client(&self.clients, &lowest.record).map(|client| RoutedClient {
            id: lowest.record.id,
            client,
        })
    }

    /// The egress refusal of the lowest-id enabled row taking one of
    /// `transports` that the policy blocks, when no row taking any of them
    /// builds; `None` while one builds, or when none of them is blocked.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when the client rows cannot be read.
    pub async fn egress_block_leaving_no_client(
        &self,
        transports: &[ReleaseUrlKind],
    ) -> Result<Option<String>, SearchServiceError> {
        self.rows().await.map(|rows| {
            let taking = || {
                rows.iter()
                    .filter(|row| row.record.kind.accepts_any(transports))
            };
            if taking().any(|row| self.built(row).is_ok()) {
                None
            } else {
                taking().find_map(|row| {
                    self.built(row)
                        .as_ref()
                        .err()
                        .and_then(RowFault::block_reason)
                        .cloned()
                })
            }
        })
    }
}

#[async_trait::async_trait]
impl ClientRouter for StoredClients {
    async fn route(&self, release_url: &ReleaseUrl) -> Result<RoutedClient, SearchServiceError> {
        let rows = self.rows().await?;
        if rows.is_empty() {
            return Err(SearchServiceError::NoDownloadClient);
        }
        let transport = ReleaseUrlKind::from(release_url);
        let mut capable = rows
            .iter()
            .filter(|row| row.record.kind.accepts_kind(transport));
        let lowest = capable.clone().next().ok_or_else(|| {
            SearchServiceError::NoCapableClient(unserviceable_release_message(release_url))
        })?;
        capable
            .find_map(|row| {
                self.built(row).as_ref().ok().map(|client| RoutedClient {
                    id: row.record.id,
                    client: Arc::clone(client),
                })
            })
            .map_or_else(|| self.refusal(lowest), Ok)
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
        self.rows().await.map(|rows| {
            rows.iter()
                .filter(|row| row.record.kind.accepts_kind(kind))
                .any(|row| self.built(row).is_ok())
        })
    }
}

/// The actionable release payload `/api/grab` receives. The SPA echoes back
/// the fields it saw in a `ReleaseView`; there is no server-side lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GrabRelease {
    /// Content-derived id echoed from search, recorded for correlation.
    pub release_id: String,
    /// Release title, recorded on the history row.
    pub title: String,
    /// The magnet, `.torrent`, `.nzb` or `slsk://` URL to push to the download client.
    pub download_url: String,
    /// Source indexer label, recorded on the history row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexer: Option<String>,
}

impl From<&ReleaseView> for GrabRelease {
    fn from(release: &ReleaseView) -> Self {
        Self {
            release_id: release.release_id.clone(),
            title: release.title.clone(),
            download_url: release.download_url.clone(),
            indexer: Some(release.served_by.clone()),
        }
    }
}

/// Acknowledgement returned by `SearchService::grab`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GrabAck {
    /// Surrogate primary key of the recorded grab-history row.
    pub id: i64,
    /// Content-derived release id this grab references.
    pub release_id: String,
    /// Terminal grab status (`grabbed`).
    pub status: String,
    /// Client-side handle id (a qBittorrent info-hash, a SABnzbd `nzo_id`, an
    /// NZBGet `<NZBID>:<digest>` or a Soulseek batch id), when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
}

impl From<GrabRecord> for GrabAck {
    fn from(record: GrabRecord) -> Self {
        Self {
            id: record.id,
            release_id: record.release_id,
            status: record.status.as_str().to_owned(),
            external_id: record.external_id,
        }
    }
}

/// Normalised lifecycle state of a queue item, in a wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum QueueStateView {
    /// Waiting in the client's queue.
    Queued,
    /// Actively transferring.
    Downloading,
    /// Paused.
    Paused,
    /// Transfer finished.
    Completed,
    /// The transfer ended and the client is finishing the files (moving,
    /// verifying, repairing, unpacking).
    Relocating,
    /// The client reported an error.
    Errored {
        /// Client-supplied failure reason.
        reason: String,
        /// Why it errored, as far as the client says. Not part of the wire
        /// contract.
        #[serde(skip)]
        cause: ErrorCause,
    },
    /// Present in a prior snapshot but dropped by the client.
    Removed,
}

/// Why a download errored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ErrorCause {
    /// Only the client's own words say why.
    #[default]
    Unspecified,
    /// The files of a peer-folder batch did not transfer, counted by why.
    Undelivered(TransferFailures),
    /// The Usenet provider no longer holds enough of the post to complete it.
    DeadPost,
}

impl From<&QueueState> for QueueStateView {
    fn from(state: &QueueState) -> Self {
        match state {
            QueueState::Queued => Self::Queued,
            QueueState::Downloading => Self::Downloading,
            QueueState::Paused => Self::Paused,
            QueueState::Completed | QueueState::PartiallyCompleted { .. } => Self::Completed,
            QueueState::Relocating => Self::Relocating,
            QueueState::Errored { reason } => Self::Errored {
                reason: reason.clone(),
                cause: ErrorCause::Unspecified,
            },
            QueueState::DeadPost { reason } => Self::Errored {
                reason: reason.clone(),
                cause: ErrorCause::DeadPost,
            },
            QueueState::Undelivered { failures } => Self::Errored {
                reason: failures.to_string(),
                cause: ErrorCause::Undelivered(*failures),
            },
            QueueState::Removed => Self::Removed,
        }
    }
}

/// One queue item in a wire shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct QueueItemView {
    /// Client-side handle id (a qBittorrent info-hash, a SABnzbd `nzo_id`, an
    /// NZBGet `<NZBID>:<digest>` or a Soulseek batch id).
    pub id: String,
    /// Download-client row id this item was fetched from, stamped by
    /// [`SearchService::queue`] as it aggregates across every enabled client.
    /// Lets a consumer attribute an item to its originating client, which
    /// the handle alone cannot: two enabled clients of the same kind can report
    /// the same info-hash for two separate physical downloads, and the reconciler
    /// must judge each grab against its own client's queue. `#[serde(skip)]`
    /// — an internal reconciliation key, not part of the queue wire contract, so
    /// it never reaches the dashboard.
    #[serde(skip)]
    pub client_id: i64,
    /// Display name.
    pub name: String,
    /// Operator-facing display name of the download client this item belongs to.
    pub client: String,
    /// Client-side category.
    pub category: String,
    /// Completion fraction in `0.0..=1.0`.
    pub progress: f32,
    /// Normalised lifecycle state.
    pub state: QueueStateView,
    /// Total size in bytes.
    pub size_bytes: u64,
    /// Bytes transferred so far.
    pub downloaded_bytes: u64,
    /// Current download rate in bytes per second, as reported by the client.
    pub speed_bytes_per_sec: u64,
    /// Estimated seconds to completion, when the client reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u64>,
    /// Where the item is being written.
    pub save_path: String,
    /// Library movie row this download lands into, resolved from the grab that
    /// created it, or `None` for a series/album/unmatched item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movie_id: Option<i64>,
    /// Library series row this download lands into, resolved from the grab that
    /// created it, or `None` for a movie/album/unmatched item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<i64>,
    /// Poster URL of the resolved movie/series, or `None` when unmatched or the
    /// title carries no poster. Lets the queue surfaces show cover art without a
    /// second per-item fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    /// Library album row this download lands into, resolved from the grab that
    /// created it, or `None` for a movie/series/unmatched item and for a grab
    /// whose album was deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_id: Option<i64>,
    /// Owning artist of the resolved album, or `None` when unmatched or the
    /// album row no longer exists. Lets the queue surfaces group a music
    /// download under its artist without a second per-item fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<i64>,
    /// Title of the resolved movie, series or album, or `None` when unmatched
    /// or the library row no longer exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Name of the resolved album's artist, or `None` for a movie, a series,
    /// an unmatched item or an album row that no longer exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
}

impl QueueItemView {
    fn from_item(item: &QueueItem) -> Self {
        Self {
            id: item.handle.external_id.clone(),
            client_id: item.handle.client_id.row(),
            name: item.name.clone(),
            client: item.client.clone(),
            category: item.category.clone(),
            progress: item.progress,
            state: QueueStateView::from(&item.state),
            size_bytes: item.size_bytes,
            downloaded_bytes: item.downloaded_bytes,
            speed_bytes_per_sec: item.speed_bytes_per_sec,
            eta_secs: item.eta.map(|d| d.as_secs()),
            save_path: item.save_path.to_string_lossy().into_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }
    }
}

// One grab read, then one batched read per media kind and fact, so the cost
// does not grow with the queue. An item with no grab row, or whose library row
// is gone, keeps the facts it could not resolve as `None`.
async fn resolve_queue_media(
    storage: &Storage,
    items: &mut [QueueItemView],
) -> Result<(), SearchServiceError> {
    if items.is_empty() {
        return Ok(());
    }
    let external_ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
    let targets = storage
        .grab_history()
        .media_targets_for(&external_ids)
        .await?;
    if targets.is_empty() {
        return Ok(());
    }
    let mut movie_ids: Vec<i64> = Vec::new();
    let mut series_ids: Vec<i64> = Vec::new();
    let mut album_ids: Vec<i64> = Vec::new();
    for target in targets.values() {
        match target.kind {
            GrabTargetKind::Movie => movie_ids.push(target.id),
            GrabTargetKind::Series => series_ids.push(target.id),
            GrabTargetKind::Album => album_ids.push(target.id),
        }
    }
    let movie_posters = storage.movies().posters_for(&movie_ids).await?;
    let series_posters = storage.series().posters_for(&series_ids).await?;
    let album_artists = storage.albums().artists_for(&album_ids).await?;
    let album_covers = storage.albums().covers_for(&album_ids).await?;
    let movie_titles = storage.movies().titles_for(&movie_ids).await?;
    let series_titles = storage.series().titles_for(&series_ids).await?;
    let album_titles = storage.albums().titles_for(&album_ids).await?;
    for item in items {
        let Some(target) = targets.get(&item.id) else {
            continue;
        };
        match target.kind {
            GrabTargetKind::Movie => {
                item.movie_id = Some(target.id);
                item.poster_url = movie_posters.get(&target.id).cloned();
                item.title = movie_titles.get(&target.id).cloned();
            }
            GrabTargetKind::Series => {
                item.series_id = Some(target.id);
                item.poster_url = series_posters.get(&target.id).cloned();
                item.title = series_titles.get(&target.id).cloned();
            }
            GrabTargetKind::Album => {
                item.album_id = Some(target.id);
                item.artist_id = album_artists.get(&target.id).copied();
                item.poster_url = album_covers.get(&target.id).cloned();
                if let Some(album) = album_titles.get(&target.id) {
                    item.title = Some(album.title.clone());
                    item.artist = Some(album.artist.clone());
                }
            }
        }
    }
    Ok(())
}

/// Storage-backed search / grab / queue orchestration over the configured
/// indexers and download client.
///
/// Cheap to construct (borrows [`Storage`], holds a clone of the app-scoped
/// [`AdapterCache`] — an `Arc` handle); built per request by the API.
pub struct SearchService<'a> {
    storage: &'a Storage,
    clients: AdapterCache,
    budget: Option<Duration>,
    // Which kinds of indexer a fan-out asks.
    joins: fn(TrackerKind) -> bool,
}

// How long a queue read waits for a client: its own time limits and retries, or
// the few seconds somebody waiting has.
#[derive(Clone, Copy)]
enum Patience {
    Full,
    Prompt,
}

// The map lets the [`ReleaseView`] projection resolve indexer ids back to record names.
struct SearchRun {
    outcome: SearchOutcome,
    indexer_names: HashMap<IndexerId, String>,
    sat_out: IndexerFailures,
}

impl SearchRun {
    fn failures(&self) -> IndexerFailures {
        IndexerFailures::of_dials(&self.outcome.dialled, &self.indexer_names)
            .merge(self.sat_out.clone())
    }
}

struct Chosen {
    link: Option<GrabTarget>,
    release_url: ReleaseUrl,
    files: FileChoice,
}

struct Selection {
    files: FileSelection,
    covered: Option<CoveredFile>,
}

// An item's covered file is relative to the content path its download client
// reports for the grab.
enum FileChoice {
    Files(FileSelection),
    ListedItem {
        files: FileSelection,
        covered: CoveredFile,
    },
    PeerItem {
        name: String,
        covered: CoveredFile,
    },
}

impl FileChoice {
    fn into_selection(self) -> Selection {
        match self {
            Self::Files(files) => Selection {
                files,
                covered: None,
            },
            Self::ListedItem { files, covered } => Selection {
                files,
                covered: Some(covered),
            },
            Self::PeerItem { name, covered } => Selection {
                files: FileSelection::Only(WantedFiles::one(name)),
                covered: Some(covered),
            },
        }
    }
}

// An NZB that does not read at the push is the copy's own fault, as a daemon's refusal of it is.
fn unreadable_nzb(unreadable: &Unreadable) -> SearchServiceError {
    SearchServiceError::Download(DownloadError::CopyRefused {
        reason: format!("{NZB_UNREADABLE}: {unreadable}"),
        fault: CopyFault::Release,
    })
}

fn listed_item(
    listing: &FileListing,
    track_id: i64,
    title: &str,
) -> Result<FileChoice, SearchServiceError> {
    listing
        .track_file(title)
        .ok_or_else(|| SearchServiceError::Invalid(NO_TRACK_FILE.to_owned()))
        .map(|file| FileChoice::ListedItem {
            files: listing.selecting(WantedFiles::one(file.clone())),
            covered: CoveredFile { track_id, file },
        })
}

impl<'a> SearchService<'a> {
    /// Bind a service to `storage` and the app-scoped adapter cache.
    #[must_use]
    pub const fn new(storage: &'a Storage, clients: AdapterCache) -> Self {
        Self {
            storage,
            clients,
            budget: None,
            joins: joins_torrent_fan_out,
        }
    }

    /// Cap every indexer's deadline in this service's searches ([`Self::search`]
    /// and the targeted searches) at `budget` — what a caller's own budget has
    /// left — so a search spends no more than that and still keeps the releases
    /// of the indexers that answered inside it. `None` leaves each indexer its
    /// own deadline.
    #[must_use]
    pub fn with_budget(self, budget: Option<Duration>) -> Self {
        Self { budget, ..self }
    }

    /// Fan a query out across the enabled indexers, optionally filtered to
    /// the named indexer instances, and return the ranked releases with
    /// their score breakdown, plus the indexers that failed or timed out.
    ///
    /// An empty `categories` means "every category the enabled indexers
    /// support". A stored indexer of a known kind whose adapter does not build
    /// (a bad URL) is skipped, never aborting the search; one of an unknown
    /// kind fails the indexer read.
    ///
    /// # Errors
    /// Returns [`SearchServiceError::Storage`] on a persistence failure.
    pub async fn search(
        &self,
        text: &str,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        profile: QualityProfile,
    ) -> Result<ReleaseSearchView, SearchServiceError> {
        let run = self
            .run_search(
                text,
                categories,
                indexer_filter,
                profile,
                SearchTarget::free_text(),
            )
            .await?;
        // One blocklist read per search (not per release): the returned views
        // carry a display-only `blocklisted` flag so the manual picker can warn
        // when a candidate was reconciler-retired. A read failure propagates
        // rather than degrading to "assume nothing is blocklisted".
        let blocklist = self.storage.blocklist().release_ids().await?;
        Ok(ReleaseSearchView::new(
            run.outcome
                .ranked
                .iter()
                .map(|ranked| {
                    ReleaseView::from_ranked(
                        ranked,
                        &run.indexer_names,
                        &blocklist,
                        Barred::AnyEntry,
                    )
                })
                .collect(),
            run.failures(),
        ))
    }

    /// Target-aware variant of [`Self::search`], plus the "seen but unmatched"
    /// diagnostics the RSS/search loops log and the indexers that failed
    /// or timed out.
    ///
    /// Identical fan-out and ranking, with two differences: any disqualified
    /// release (a tier outside `profile.allowed`, the prerelease
    /// drop, the promo, disc-or-3D and release-language cliffs) is
    /// left out of `kept` rather than ranked last; and the scorer reads `target`.
    ///
    /// The `kept` field holds the ranked, non-disqualified releases best →
    /// worst. The `unmatched` field
    /// carries the releases the fan-out saw on an indexer but dropped for a
    /// reason worth surfacing (an [`UnmatchedReason`] classifies each).
    /// The healthy drops — a
    /// classified tier the profile excludes, or a prerelease drop —
    /// are absent from both fields.
    ///
    /// # Errors
    /// As [`Self::search`].
    pub async fn search_targeted_diagnosed(
        &self,
        text: &str,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        profile: QualityProfile,
        target: SearchTarget,
    ) -> Result<TargetedSearch, SearchServiceError> {
        // Boxed: the fan-out's future is large, and every music search awaits it.
        Box::pin(self.targeted(
            text,
            categories,
            indexer_filter,
            profile,
            target,
            Barred::AnyEntry,
        ))
        .await
    }

    async fn targeted(
        &self,
        text: &str,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        profile: QualityProfile,
        target: SearchTarget,
        barred: Barred<'_>,
    ) -> Result<TargetedSearch, SearchServiceError> {
        let run = self
            .run_search(text, categories, indexer_filter, profile, target)
            .await?;
        // One blocklist read per search (not per kept release), same as
        // [`Self::search`]; a read failure propagates. The read follows the
        // fan-out, so the stamped verdict is a sub-second snapshot of the grab
        // rather than one taken while indexers are still running.
        let blocklist = self.storage.blocklist().release_ids().await?;
        let mut kept = Vec::new();
        let mut unmatched = Vec::new();
        let mut refused = 0;
        for ranked in &run.outcome.ranked {
            if ranked.score.is_disqualified() {
                refused += 1;
                if let Some(reason) = ranked.unmatched_reason {
                    unmatched.push(UnmatchedRelease {
                        title: ranked.release.title.clone(),
                        reason,
                    });
                }
            } else {
                kept.push(ReleaseView::from_ranked(
                    ranked,
                    &run.indexer_names,
                    &blocklist,
                    barred,
                ));
            }
        }
        Ok(TargetedSearch {
            kept,
            unmatched,
            refused,
            failures: run.failures(),
        })
    }

    /// The torrent `candidates` whose `.torrent` holds the wanted album in one
    /// folder, in input order, each marked a pack and stamped with the files to
    /// download as its `pack_files` (`None` when they are every audio and video
    /// file it lists). A magnet, an unreadable list or one without the album is
    /// dropped; how far the pass checks is `purpose`'s ([`VerifyFor`]). Never
    /// errors.
    pub(crate) async fn verify_pack_candidates(
        &self,
        candidates: Vec<ReleaseView>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        deadline: Option<Duration>,
        purpose: VerifyFor,
    ) -> Vec<ReleaseView> {
        self.verify(candidates, expected, now, deadline, Fit::Pack, purpose)
            .await
    }

    /// The album-scoped `candidates` whose files can be the wanted album, in
    /// input order: a `.torrent` or NZB whose list holds it, a magnet or an NZB
    /// naming no audio file on its name alone; one whose list could not be
    /// read is kept for the picker only ([`VerifyFor`]), and an NZB a grab
    /// keeps carries its bytes ([`ReleaseView::nzb`]). Never errors.
    pub(crate) async fn verify_album_candidates(
        &self,
        candidates: Vec<ReleaseView>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        deadline: Option<Duration>,
        purpose: VerifyFor,
    ) -> Vec<ReleaseView> {
        self.verify(candidates, expected, now, deadline, Fit::Album, purpose)
            .await
    }

    async fn verify(
        &self,
        candidates: Vec<ReleaseView>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        deadline: Option<Duration>,
        fit: Fit,
        purpose: VerifyFor,
    ) -> Vec<ReleaseView> {
        let policy = self.clients.policy();
        let pass = VerifyPass {
            storage: self.storage,
            check: ListingCheck {
                policy: &policy,
                expected,
                fit,
                purpose,
                until: deadline.and_then(|limit| Instant::now().checked_add(limit)),
            },
            now_unix: now.as_second(),
        };
        match purpose {
            VerifyFor::Grab => pass.first_kept(candidates).await,
            VerifyFor::Picker => pass.every_kept(candidates).await,
        }
    }

    /// Run the Soulseek leg for one album: every enabled Soulseek indexer's
    /// matched folders as scored releases, the rejected folders' unmatched tally,
    /// and the indexers that failed or timed out (empty lists with no such
    /// indexer). Waiting for a row's rate window, shared by every call through
    /// the adapter cache, counts against `deadline`.
    ///
    /// # Errors
    /// Returns [`SearchServiceError::Storage`] when the indexers or the blocklist cannot be read.
    pub async fn search_soulseek_albums(
        &self,
        query: &SoulseekQuery,
        expected: &ExpectedAlbum,
        credit: &Credit,
        profile: &QualityProfile,
        target: &SearchTarget,
        deadline: Option<Duration>,
    ) -> Result<SoulseekAlbumSearch, SearchServiceError> {
        let leg = self
            .soulseek_leg(
                query,
                deadline,
                |releases| match_albums(releases, expected, credit, &profile.ranked_tiers()),
                |candidate, views| album_candidate_view(candidate, profile, target, views),
            )
            .await?;
        Ok(SoulseekAlbumSearch {
            kept: leg.kept,
            unmatched: rejected_folder_tally(&leg.releases, &leg.candidates),
            failures: leg.failures,
        })
    }

    // Every enabled Soulseek indexer's answers to `query`, the candidates
    // `matched` takes from them and each one's view.
    async fn soulseek_leg<C, M, V>(
        &self,
        query: &SoulseekQuery,
        deadline: Option<Duration>,
        matched: M,
        view: V,
    ) -> Result<SoulseekLeg<C>, SearchServiceError>
    where
        M: FnOnce(&[Release]) -> Vec<C>,
        V: Fn(&C, LegViews<'_>) -> ReleaseView,
    {
        let soulseek = self.soulseek_indexers().await?;
        // Inertness: no configured Soulseek indexer means no leg at all.
        let Some((first_id, _first)) = soulseek.indexers.first() else {
            return Ok(SoulseekLeg {
                kept: Vec::new(),
                candidates: Vec::new(),
                releases: Vec::new(),
                failures: soulseek.sat_out,
            });
        };
        let budget = soulseek_leg_budget(&soulseek.indexers, deadline);
        let answers = self
            .ask_soulseek_indexers(&soulseek, query.as_str(), budget)
            .await;
        let SoulseekIndexers {
            names, indexers, ..
        } = &soulseek;
        let candidates = matched(&answers.releases);
        let blocklist = self.storage.blocklist().release_ids().await?;
        let now = Timestamp::now();
        // Attribute the matched folders to whichever indexers answered (grouping
        // drops per-file indexer identity), the first of them serving each
        // folder's link; fall back to every built indexer if none answered but
        // the matcher somehow produced a candidate.
        let served_by = *answers.answered.first().unwrap_or(first_id);
        let display: BTreeSet<IndexerId> = if answers.answered.is_empty() {
            indexers.iter().map(|(id, _)| *id).collect()
        } else {
            answers.answered
        };
        let views = LegViews {
            names,
            blocklist: &blocklist,
            served_by,
            indexers: &display,
            now,
        };
        let kept: Vec<ReleaseView> = candidates
            .iter()
            .map(|candidate| view(candidate, views))
            .collect();
        // Record each matched folder's match-time audio-file count and the
        // folders holding those files server-side (keyed by release_id) before
        // it can be grabbed, so the grab path's fail-closed count gate reads a
        // server-owned expectation instead of a client-echoed wire value. Every mint site lands here — the manual
        // picker search, the automatic loop and the item search.
        self.persist_match_expectations(&kept, now.as_second())
            .await?;
        Ok(SoulseekLeg {
            kept,
            candidates,
            releases: answers.releases,
            failures: answers.failures,
        })
    }

    // Keyed by `release_id`, so the grab path's fail-closed count gate reads a server-owned expectation rather than a client-echoed wire value.
    async fn persist_match_expectations(
        &self,
        kept: &[ReleaseView],
        matched_at: i64,
    ) -> Result<(), SearchServiceError> {
        let matches: Vec<(&str, &SoulseekMatch)> = kept
            .iter()
            .filter_map(|view| {
                view.soulseek_match
                    .as_ref()
                    .map(|matched| (view.release_id.as_str(), matched))
            })
            .collect();
        self.storage
            .soulseek_expectations()
            .record(&matches, matched_at)
            .await
            .map_err(SearchServiceError::from)
    }

    // Runs under the API clamp; Soulseek, the one leg needing longer, has a path of its own.
    async fn run_search(
        &self,
        text: &str,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        profile: QualityProfile,
        target: SearchTarget,
    ) -> Result<SearchRun, SearchServiceError> {
        let records = self.storage.indexers().list().await?;
        let indexer_names = records
            .iter()
            .map(|record| (IndexerId::new(record.id), record.name.clone()))
            .collect::<HashMap<IndexerId, String>>();
        let now = Timestamp::now().as_second();
        let mut indexers = Vec::new();
        let mut unbuildable = 0_usize;
        for record in &records {
            if !record.enabled {
                continue;
            }
            if !(self.joins)(record.kind) {
                continue;
            }
            if !indexer_filter.is_empty() && !indexer_filter.iter().any(|name| name == &record.name)
            {
                continue;
            }
            // The skip shows in GET /api/indexers, not here: a cider_search log
            // would be dropped by the production filter.
            if indexer_filter.is_empty() && record.sits_out_default_search(now) {
                tracing::debug!(
                    indexer = %record.name,
                    "search: leaving an indexer whose run holds out of the default fan-out"
                );
                continue;
            }
            // A stored row no adapter can build — a malformed URL, a stored
            // session that no longer reads — must not abort the whole search:
            // skip it and fan out over the buildable indexers, matching the
            // fan-out's one-bad-indexer-never-aborts philosophy. The row itself
            // still surfaces to the operator through `/test` and the re-probe
            // loop. A storage fault is no indexer's own and still fails it.
            let built = match load_session_for(self.storage, record.id).await {
                Ok(session) => {
                    let hash = indexer_config_hash(record, session.as_ref());
                    self.clients.indexer(record.id, hash, |policy| {
                        build_indexer(record, session, policy)
                    })
                }
                Err(SearchServiceError::Storage(err)) => return Err(err.into()),
                Err(err) => Err(err),
            };
            match built {
                Ok(indexer) => indexers.push(indexer),
                Err(err) => {
                    unbuildable += 1;
                    tracing::debug!(
                        indexer = %record.name,
                        error = %err,
                        "search: skipping unbuildable indexer row"
                    );
                }
            }
        }
        if unbuildable > 0 {
            tracing::debug!(
                unbuildable,
                "search: skipped unbuildable indexer rows this fan-out"
            );
        }
        let sat_out = if indexer_filter.is_empty() {
            self.routed_sitting_out(&records, categories, now)
        } else {
            IndexerFailures::default()
        };
        let supported = indexers
            .iter()
            .flat_map(|indexer| indexer.supported_categories().iter().copied())
            .collect::<BTreeSet<_>>();
        let route = if categories.is_empty() {
            supported
        } else {
            categories.clone()
        };
        let orchestrator = SearchOrchestrator::new(indexers);
        let outcome = orchestrator
            .search(SearchQuery {
                text: text.to_owned(),
                categories: route,
                limit: None,
                profile,
                preferred_groups: Vec::new(),
                target,
                context: SearchContext::ApiRequest,
                budget: self.budget,
            })
            .await;
        self.note_dialled(&records, &outcome.dialled).await;
        Ok(SearchRun {
            outcome,
            indexer_names,
            sat_out,
        })
    }

    /// The enabled torrent and Usenet sources a search of `categories`
    /// would ask whose run holds now, each with its run, as failures that
    /// answered nothing and asked nothing.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when the indexers cannot be read.
    pub async fn sitting_out(
        &self,
        categories: &BTreeSet<IndexerCategory>,
    ) -> Result<IndexerFailures, SearchServiceError> {
        let records = self.storage.indexers().list().await?;
        Ok(self.routed_sitting_out(&records, categories, Timestamp::now().as_second()))
    }

    // The URL check a dial makes is left out on purpose: a `blocked` run's URL is exactly what it
    // refuses, and the adapter is never dialled.
    fn routed_sitting_out(
        &self,
        records: &[IndexerRecord],
        categories: &BTreeSet<IndexerCategory>,
        now: i64,
    ) -> IndexerFailures {
        let policy = self.clients.policy();
        let sitting: Vec<i64> = records
            .iter()
            .filter(|record| {
                record.enabled && (self.joins)(record.kind) && record.sits_out_default_search(now)
            })
            .filter(|record| match routing_categories(record, &policy) {
                Ok(served) => categories.is_empty() || orchestrator::routes(&served, categories),
                Err(err) => {
                    tracing::debug!(
                        indexer = %record.name,
                        error = %err,
                        "search: skipping unbuildable indexer row"
                    );
                    false
                }
            })
            .map(|record| record.id)
            .collect();
        IndexerFailures::of_runs(records, &sitting, now)
    }

    // Best-effort: a failed write never fails the search.
    async fn note_dialled(&self, records: &[IndexerRecord], dialled: &[DialledIndexer]) {
        let (named, dials): (Vec<&IndexerRecord>, Vec<SearchDial>) = dialled
            .iter()
            .filter_map(|dialled| {
                dialled_record(records, dialled.indexer)
                    .map(|record| (record, search_dial(record.id, dialled)))
            })
            .unzip();
        match self
            .storage
            .sit_outs()
            .note_search(Timestamp::now().as_second(), &dials)
            .await
        {
            Ok(notes) => {
                for ((record, dial), note) in named.iter().zip(&dials).zip(notes) {
                    self.announce_dial(record, dial, note.change);
                }
            }
            Err(err) => tracing::warn!(
                error = %err,
                "search: could not record the indexers' search outcomes"
            ),
        }
    }

    fn announce_dial(&self, record: &IndexerRecord, dial: &SearchDial, change: SitOutChange) {
        crate::health::announce(&self.clients, &record.name, change, &dial.reason);
        match change {
            SitOutChange::Began(SourceCause::RateLimited) => tracing::warn!(
                indexer = %record.name,
                "search: indexer rate limited; leaving it out of the default fan-out until its \
                 wait is over"
            ),
            SitOutChange::Began(cause) => tracing::warn!(
                indexer = %record.name,
                cause = cause.as_str(),
                "search: indexer failed searches in a row; leaving it out of the default fan-out"
            ),
            SitOutChange::Grew { .. } | SitOutChange::Ended | SitOutChange::Unchanged => {}
        }
    }

    /// Push a release to the enabled download client that takes it and record
    /// its grab. `target` is the free-form operator hint carried verbatim on the
    /// row; `media_target` is the typed library link the import loop resolves a
    /// completed download to, `None` for a grab from the raw search surface.
    /// Never restricts the download to some of its files.
    ///
    /// # Errors
    /// [`SearchServiceError`] for a link cider cannot grab, or when classifying,
    /// routing, fetching, enqueueing or recording fails.
    pub async fn grab(
        &self,
        release: &GrabRelease,
        target: Option<MediaTarget>,
        media_target: Option<GrabTarget>,
        now_unix: i64,
    ) -> Result<GrabAck, SearchServiceError> {
        let request = PushRequest {
            release,
            fetch_by_label: true,
            target: media_target.map_or(PushTarget::Untargeted, |link| PushTarget::Title {
                link,
                pack: FileSelection::Whole,
            }),
            by: GrabbedBy::Cider,
            hint: target.and_then(|target| target.hint),
            nzb: None,
        };
        logged(
            release,
            self.push_with_stored_clients(request, now_unix).await,
        )
    }

    /// Push a release to the enabled download client that takes it for album
    /// `album_id` and record its grab; only a release the pack fallback chose
    /// is cut down to the album's files.
    ///
    /// # Errors
    /// [`SearchServiceError`] for a link cider cannot grab, or when classifying,
    /// routing, fetching, enqueueing or recording fails.
    pub async fn grab_album(
        &self,
        release: &GrabRelease,
        album_id: i64,
        origin: ReleaseOrigin,
        now_unix: i64,
    ) -> Result<GrabAck, SearchServiceError> {
        let request = PushRequest {
            release,
            fetch_by_label: true,
            target: match origin {
                ReleaseOrigin::AlbumSearch => PushTarget::Title {
                    link: GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: album_id,
                    },
                    pack: FileSelection::Whole,
                },
                ReleaseOrigin::PackFallback => PushTarget::AlbumPack { album_id },
            },
            by: GrabbedBy::Operator { episode_id: None },
            hint: None,
            nzb: None,
        };
        logged(
            release,
            self.push_with_stored_clients(request, now_unix).await,
        )
    }

    async fn push_with_stored_clients(
        &self,
        request: PushRequest<'_>,
        now_unix: i64,
    ) -> Result<GrabAck, SearchServiceError> {
        let router = StoredClients::new(self.storage.clone(), self.clients.clone());
        let pushed = self.push_release(request, &router, now_unix).await?;
        Ok(GrabAck::from(pushed.grab))
    }

    /// Push `request`'s release to the client `router` picks and record its
    /// grab with an item push's coverage, the grab registering until the
    /// returned [`Pushed`] drops.
    ///
    /// # Errors
    /// [`PushError::Link`] for a link cider cannot grab; [`PushError::Push`]
    /// when a later step fails or an item push is refused. A pack whose file
    /// selection fails is removed from its client again.
    pub async fn push_release(
        &self,
        request: PushRequest<'_>,
        router: &dyn ClientRouter,
        now_unix: i64,
    ) -> Result<Pushed<'a>, PushError> {
        let release = request.release;
        let link = parse_release_url(&release.download_url).map_err(PushError::Link)?;
        let parsed =
            match classify_release_for_indexer(self.storage, release.indexer.as_deref(), link)
                .await?
            {
                ReleaseUrl::NzbFile { url, content: None } => ReleaseUrl::NzbFile {
                    url,
                    content: request.nzb,
                },
                classified => classified,
            };
        let destination = router.route(&parsed).await?;
        let release_url = resolve_release_content_for_indexer(
            self.storage,
            release
                .indexer
                .as_deref()
                .filter(|_label| request.fetch_by_label),
            parsed,
            now_unix,
            &self.clients.policy(),
        )
        .await?;
        // The match comes from the search this server recorded, keyed by
        // the link the grab fetches, never from the caller's release id.
        let soulseek_match = self
            .storage
            .soulseek_expectations()
            .get(&release_id_of_url(&release.download_url))
            .await
            .map_err(SearchServiceError::from)?;
        let Chosen {
            link,
            release_url,
            files,
        } = self
            .chosen_files(request.target, release_url, &release.title)
            .await?;
        let Selection {
            files: selection,
            covered,
        } = files.into_selection();
        let registering = self.storage.grab_registration();
        let enqueued = destination
            .client
            .enqueue(EnqueueRequest {
                release_url,
                title: release.title.clone(),
                save_path: None,
                files: selection,
                soulseek_match,
            })
            .await;
        let handle = match enqueued {
            Ok(handle) => handle,
            // A download that cannot take its selection is removed, never left
            // half-configured; the info-hash stays out of the log.
            Err(DownloadError::SelectionRefused { handle, source }) => {
                if let Err(cleanup) = crate::removal::remove_from_client(
                    self.storage,
                    destination.client.as_ref(),
                    &handle,
                    true,
                )
                .await
                {
                    tracing::warn!(
                        error = %cleanup,
                        "could not remove a download whose file selection failed",
                    );
                }
                return Err(SearchServiceError::from(*source).into());
            }
            Err(err) => return Err(SearchServiceError::from(err).into()),
        };
        let new_grab = NewGrab {
            release_id: release.release_id.clone(),
            title: release.title.clone(),
            indexer: release.indexer.clone(),
            download_client: destination.id,
            external_id: Some(handle.external_id),
            target: request.hint,
            media_target: link,
            by: request.by,
            status: GrabStatus::Grabbed,
            grabbed_at: now_unix,
        };
        Ok(Pushed {
            grab: self.record_grab(&new_grab, covered.as_slice()).await?,
            _registering: registering,
        })
    }

    async fn chosen_files(
        &self,
        target: PushTarget,
        release_url: ReleaseUrl,
        release_title: &str,
    ) -> Result<Chosen, SearchServiceError> {
        match target {
            PushTarget::Untargeted => Ok(Chosen {
                link: None,
                release_url,
                files: FileChoice::Files(FileSelection::Whole),
            }),
            PushTarget::Title { link, pack } => Ok(Chosen {
                link: Some(link),
                release_url,
                files: FileChoice::Files(pack),
            }),
            PushTarget::AlbumPack { album_id } => self
                .album_pack_files(album_id, &release_url)
                .await
                .map(|pack| Chosen {
                    link: Some(GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: album_id,
                    }),
                    files: FileChoice::Files(pack),
                    release_url,
                }),
            PushTarget::TrackItem { album_id, track_id } => {
                self.item_files(album_id, track_id, release_url, release_title)
                    .await
            }
            PushTarget::EpisodePack {
                series_id,
                episode_ids,
            } => self
                .episode_pack_files(series_id, &episode_ids, &release_url, release_title)
                .await
                .map(|files| Chosen {
                    link: Some(GrabTarget {
                        kind: GrabTargetKind::Series,
                        id: series_id,
                    }),
                    files: FileChoice::Files(files),
                    release_url,
                }),
        }
    }

    async fn record_grab(
        &self,
        grab: &NewGrab,
        covered: &[CoveredFile],
    ) -> Result<GrabRecord, SearchServiceError> {
        if covered.is_empty() {
            self.storage
                .grab_history()
                .insert(grab)
                .await
                .map_err(SearchServiceError::from)
        } else {
            self.storage
                .grab_tracks()
                .insert_item_grab(grab, covered)
                .await
                .map_err(SearchServiceError::from)
                .and_then(|record| {
                    record.ok_or_else(|| SearchServiceError::Invalid(NOT_ON_THE_ALBUM.to_owned()))
                })
        }
    }

    // The files come from storage and the link or the fetched metainfo, never
    // from a caller, so a hand-crafted grab cannot choose them.
    async fn item_files(
        &self,
        album_id: i64,
        track_id: i64,
        release_url: ReleaseUrl,
        release_title: &str,
    ) -> Result<Chosen, SearchServiceError> {
        let link = Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        });
        let track = self
            .storage
            .tracks()
            .by_id(track_id)
            .await?
            .filter(|track| track.album_id == album_id)
            .ok_or_else(|| SearchServiceError::Invalid(NOT_ON_THE_ALBUM.to_owned()))?;
        match release_url {
            ReleaseUrl::TorrentFile {
                content: Some(ref bytes),
                ..
            } => torrent_meta::parse_torrent_meta(bytes)
                .ok_or_else(|| SearchServiceError::Invalid(NO_FILE_LIST.to_owned()))
                .and_then(|listing| listed_item(&listing, track_id, &track.title))
                .map(|files| Chosen {
                    link,
                    release_url,
                    files,
                }),
            // An NZB naming no audio or video file, or any archive part, has no list, so it is no item.
            ReleaseUrl::NzbFile {
                content: Some(ref bytes),
                ..
            } => Nzb::parse(bytes)
                .map_err(|unreadable| unreadable_nzb(&unreadable))
                .and_then(|nzb| {
                    FileListing::of_nzb(&nzb, release_title)
                        .ok_or_else(|| SearchServiceError::Invalid(NO_FILE_LIST.to_owned()))
                })
                .and_then(|listing| listed_item(&listing, track_id, &track.title))
                .map(|files| Chosen {
                    link,
                    release_url,
                    files,
                }),
            ReleaseUrl::PeerFolder { peer, remote_dir } => PeerFile::of(&remote_dir)
                .ok_or_else(|| SearchServiceError::Invalid(NO_PEER_FILE.to_owned()))
                .map(|file| Chosen {
                    link,
                    files: FileChoice::PeerItem {
                        name: file.name().to_owned(),
                        covered: CoveredFile {
                            track_id,
                            file: file.content_file(),
                        },
                    },
                    release_url: ReleaseUrl::PeerFolder {
                        peer,
                        remote_dir: file.folder().to_owned(),
                    },
                }),
            ReleaseUrl::TorrentFile { content: None, .. }
            | ReleaseUrl::Magnet(_)
            | ReleaseUrl::NzbFile { content: None, .. } => {
                Err(SearchServiceError::Invalid(NO_FILE_LIST.to_owned()))
            }
        }
    }

    // The episodes come from storage and the files from the fetched metainfo,
    // so a hand-crafted grab cannot choose its files.
    async fn episode_pack_files(
        &self,
        series_id: i64,
        episode_ids: &[i64],
        release_url: &ReleaseUrl,
        release_title: &str,
    ) -> Result<FileSelection, SearchServiceError> {
        let listed = match release_url {
            ReleaseUrl::TorrentFile {
                content: Some(bytes),
                ..
            } => torrent_meta::parse_torrent_meta(bytes)
                .map(|listing| (listing, false))
                .or_else(|| {
                    tracing::warn!(
                        series_id,
                        release_title = %cider_common::redact::log_excerpt(release_title),
                        "a series pack's .torrent did not decode, so it downloads whole",
                    );
                    None
                }),
            // One that does not read goes to the daemon as it is, which refuses it.
            ReleaseUrl::NzbFile {
                content: Some(bytes),
                ..
            } => Nzb::parse(bytes)
                .inspect_err(|unreadable| {
                    tracing::warn!(
                        series_id,
                        release_title = %cider_common::redact::log_excerpt(release_title),
                        error = %unreadable,
                        "a series pack's NZB does not read, so it goes to the client as fetched",
                    );
                })
                .ok()
                .and_then(|nzb| FileListing::of_nzb(&nzb, release_title))
                .map(|listing| (listing, true)),
            ReleaseUrl::TorrentFile { content: None, .. }
            | ReleaseUrl::NzbFile { content: None, .. }
            | ReleaseUrl::Magnet(_)
            | ReleaseUrl::PeerFolder { .. } => None,
        };
        match listed {
            Some((listing, names_alone)) => {
                self.episode_selection(series_id, episode_ids, &listing, names_alone)
                    .await
            }
            None => Ok(FileSelection::Whole),
        }
    }

    // An NZB that names no episode by its files' names (`names_alone`) is judged by its name, so it downloads whole.
    async fn episode_selection(
        &self,
        series_id: i64,
        episode_ids: &[i64],
        listing: &FileListing,
        names_alone: bool,
    ) -> Result<FileSelection, SearchServiceError> {
        let seasons = self.storage.seasons().numbers(series_id).await?;
        let episodes = self.storage.episodes().by_series(series_id).await?;
        let index = cider_core::EpisodeIndex::of_series(&seasons, &episodes);
        let covered: BTreeSet<(u16, u16)> = episodes
            .iter()
            .filter(|episode| episode_ids.contains(&episode.id))
            .filter_map(|episode| {
                seasons
                    .number_of(episode.season_id)
                    .map(|season| (season, episode.number))
            })
            .collect();
        let files = listing.episode_files(&index, |numbers| {
            numbers
                .episodes()
                .iter()
                .any(|&episode| covered.contains(&(numbers.season(), episode)))
        });
        match WantedFiles::new(files) {
            Some(wanted) => Ok(listing.selecting(wanted)),
            None if names_alone && listing.episode_files(&index, |_numbers| true).is_empty() => {
                Ok(FileSelection::Whole)
            }
            None => Err(SearchServiceError::Download(DownloadError::CopyRefused {
                reason: NO_EPISODE_FILE.to_owned(),
                fault: CopyFault::Release,
            })),
        }
    }

    // The tracklist comes from storage and the files from the fetched metainfo,
    // never a client-supplied list, so a hand-crafted grab cannot choose its files.
    async fn album_pack_files(
        &self,
        album_id: i64,
        release_url: &ReleaseUrl,
    ) -> Result<FileSelection, SearchServiceError> {
        let listing = match release_url {
            ReleaseUrl::TorrentFile {
                content: Some(bytes),
                ..
            } => torrent_meta::parse_torrent_meta(bytes),
            ReleaseUrl::TorrentFile { content: None, .. }
            | ReleaseUrl::NzbFile { .. }
            | ReleaseUrl::Magnet(_)
            | ReleaseUrl::PeerFolder { .. } => None,
        };
        match listing {
            Some(listing) => ExpectedAlbum::wanted(self.storage, album_id)
                .await
                .map_err(SearchServiceError::from)
                .map(|expected| {
                    listing
                        .album_files(&expected)
                        .map_or(FileSelection::Whole, |wanted| listing.selecting(wanted))
                }),
            None => Ok(FileSelection::Whole),
        }
    }

    /// Every enabled download client's queue, lowest id first; never a partial view.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when none is enabled;
    /// [`SearchServiceError::EgressBlocked`] when the egress policy refuses a
    /// client's URL, else the first unreadable client's error;
    /// [`SearchServiceError::Storage`].
    pub async fn queue(&self) -> Result<Vec<QueueItemView>, SearchServiceError> {
        self.every_queue(Patience::Full).await
    }

    /// Every enabled download client's queue, lowest id first, for a caller
    /// that somebody waits on; never a partial view.
    ///
    /// # Errors
    /// [`DownloadError::NoAnswer`] when a client takes no connection or more
    /// than a few seconds, [`SearchServiceError::NoDownloadClient`] when none
    /// is enabled, any other [`SearchServiceError`] when a queue does not read.
    pub async fn prompt_queue(&self) -> Result<Vec<QueueItemView>, SearchServiceError> {
        self.every_queue(Patience::Prompt).await
    }

    async fn every_queue(
        &self,
        patience: Patience,
    ) -> Result<Vec<QueueItemView>, SearchServiceError> {
        let records = self.enabled_download_clients().await?;
        if records.is_empty() {
            return Err(SearchServiceError::NoDownloadClient);
        }
        let reads = future::join_all(records.iter().map(|record| async move {
            let client = cached_download_client(&self.clients, record)?;
            let queue = match patience {
                Patience::Full => client.queue().await,
                Patience::Prompt => client.prompt_queue().await,
            };
            queue.map_err(SearchServiceError::from)
        }))
        .await;
        let mut items: Vec<QueueItemView> = Vec::new();
        let mut failures: Vec<SearchServiceError> = Vec::new();
        for read in reads {
            match read {
                Ok(queue) => items.extend(queue.iter().map(QueueItemView::from_item)),
                Err(failure) => failures.push(failure),
            }
        }
        // A refused address is the operator's configuration, whichever client else is silent.
        failures.sort_by_key(|error| !matches!(error, SearchServiceError::EgressBlocked(_)));
        match failures.into_iter().next() {
            Some(failure) => Err(failure),
            None => resolve_queue_media(self.storage, &mut items)
                .await
                .map(|()| items),
        }
    }

    /// The queue of one stored download client.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when what its downloads are for cannot
    /// be read; any other error is the client's.
    pub async fn client_queue(
        &self,
        record: &DownloadClientRecord,
    ) -> Result<Vec<QueueItemView>, SearchServiceError> {
        let queue = cached_download_client(&self.clients, record)?
            .queue()
            .await?;
        let mut items: Vec<QueueItemView> = queue.iter().map(QueueItemView::from_item).collect();
        resolve_queue_media(self.storage, &mut items).await?;
        Ok(items)
    }

    /// Pause a queue item by its client-side handle id.
    ///
    /// # Errors
    /// [`DownloadError::NoAnswer`] when a client takes no connection or more
    /// than a few seconds for its queue, any other [`SearchServiceError`] when
    /// a queue does not read or the client holding the item refuses.
    pub async fn pause(&self, external_id: &str) -> Result<(), SearchServiceError> {
        let target = self.queued(external_id).await?;
        target.client.pause(&target.handle).await?;
        Ok(())
    }

    /// Resume a queue item by its client-side handle id.
    ///
    /// # Errors
    /// [`DownloadError::NoAnswer`] when a client takes no connection or more
    /// than a few seconds for its queue, any other [`SearchServiceError`] when
    /// a queue does not read or the client holding the item refuses.
    pub async fn resume(&self, external_id: &str) -> Result<(), SearchServiceError> {
        let target = self.queued(external_id).await?;
        target.client.resume(&target.handle).await?;
        Ok(())
    }

    /// Remove a queue item by its client-side handle id, optionally deleting
    /// its files, for the operator: a running download goes though a grab waits
    /// on it.
    ///
    /// # Errors
    /// [`SearchServiceError::StillGrabbed`] for a finished job whose completed
    /// output a grab still waits on, [`DownloadError::NoAnswer`] for a client
    /// silent for a few seconds, any other [`SearchServiceError`] as it fails.
    pub async fn remove(
        &self,
        external_id: &str,
        delete_files: bool,
    ) -> Result<(), SearchServiceError> {
        let target = self.queued(external_id).await?;
        crate::removal::remove_on_request(
            self.storage,
            target.client.as_ref(),
            &target.handle,
            delete_files,
        )
        .await
    }

    async fn queued(&self, external_id: &str) -> Result<HandleOnClient, SearchServiceError> {
        let record = self.resolve_queue_client(external_id).await?;
        HandleOnClient::new(&self.clients, &record, external_id)
    }

    // Two same-kind clients can report the same info-hash for two distinct downloads, so a first-enabled resolve could pause/resume/remove the wrong instance.
    async fn resolve_queue_client(
        &self,
        external_id: &str,
    ) -> Result<DownloadClientRecord, SearchServiceError> {
        let owners: BTreeSet<i64> = self
            .prompt_queue()
            .await?
            .into_iter()
            .filter(|item| item.id == external_id)
            .map(|item| item.client_id)
            .collect();
        let mut reporters = owners.iter().copied();
        let chosen = match (reporters.next(), reporters.next()) {
            // No enabled client reports the handle: fall back to the first enabled
            // client — a stale/gone handle behaves as before.
            (None, _) => return self.enabled_download_client().await,
            (Some(only), None) => only,
            (Some(_), Some(_)) => self.disambiguate_queue_owner(external_id, &owners).await?,
        };
        self.client_row(chosen).await
    }

    async fn client_row(&self, id: i64) -> Result<DownloadClientRecord, SearchServiceError> {
        self.storage
            .download_clients()
            .by_id(id)
            .await?
            .ok_or(SearchServiceError::NoDownloadClient)
    }

    // A handle no grab claims — or whose grab points at a client not among the reporters — is rejected as ambiguous: guessing could act on the wrong live download.
    async fn disambiguate_queue_owner(
        &self,
        external_id: &str,
        owners: &BTreeSet<i64>,
    ) -> Result<i64, SearchServiceError> {
        let claimed = self
            .storage
            .grab_history()
            .by_external_id(external_id)
            .await?
            .map(|grab| grab.download_client);
        match claimed {
            Some(client_id) if owners.contains(&client_id) => Ok(client_id),
            _ => Err(SearchServiceError::Invalid(format!(
                "queue handle is reported by {} download clients and no grab \
                 unambiguously claims it; refusing to guess which to act on",
                owners.len(),
            ))),
        }
    }

    /// Remove a queue item from the download client with row id `download_client`,
    /// with its files when `delete_files`.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when the client row is absent,
    /// [`SearchServiceError::StillGrabbed`] while an open grab waits on the
    /// download, else a read or client failure.
    pub async fn remove_on_client(
        &self,
        download_client: i64,
        external_id: &str,
        delete_files: bool,
    ) -> Result<(), SearchServiceError> {
        let target = self.handle_on_client(download_client, external_id).await?;
        crate::removal::remove_from_client(
            self.storage,
            target.client.as_ref(),
            &target.handle,
            delete_files,
        )
        .await
    }

    /// Resume a queue item on the download client with row id `download_client`.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when the client row is absent,
    /// [`SearchServiceError::Storage`] on a read failure, [`SearchServiceError::EgressBlocked`]
    /// or [`SearchServiceError::ParseDownloadClientUrl`] when the stored client cannot be
    /// built, [`SearchServiceError::Download`] on a client failure.
    pub async fn resume_on_client(
        &self,
        download_client: i64,
        external_id: &str,
    ) -> Result<(), SearchServiceError> {
        let target = self.handle_on_client(download_client, external_id).await?;
        target
            .client
            .resume(&target.handle)
            .await
            .map_err(Into::into)
    }

    async fn handle_on_client(
        &self,
        download_client: i64,
        external_id: &str,
    ) -> Result<HandleOnClient, SearchServiceError> {
        let record = self.client_row(download_client).await?;
        HandleOnClient::new(&self.clients, &record, external_id)
    }

    async fn enabled_download_client(&self) -> Result<DownloadClientRecord, SearchServiceError> {
        self.enabled_download_clients()
            .await?
            .into_iter()
            .next()
            .ok_or(SearchServiceError::NoDownloadClient)
    }

    async fn enabled_download_clients(
        &self,
    ) -> Result<Vec<DownloadClientRecord>, SearchServiceError> {
        self.storage
            .download_clients()
            .enabled()
            .await
            .map_err(Into::into)
    }
}

/// The profile a free-text search scores against: every video tier with a
/// source, allowed and preferred best first, in any language.
#[must_use]
pub fn default_profile() -> QualityProfile {
    let order = vec![
        QualityTier::BluRay2160p,
        QualityTier::WebDl2160p,
        QualityTier::BluRay1080p,
        QualityTier::WebDl1080p,
        QualityTier::BluRay720p,
        QualityTier::WebDl720p,
        QualityTier::BluRay480p,
        QualityTier::WebDl480p,
        QualityTier::Sdtv,
    ];
    QualityProfile {
        name: "default".to_owned(),
        media_type: MediaType::Movies,
        allowed: order.iter().copied().collect(),
        preferred_order: order,
        upgrade_allowed: true,
        cutoff: QualityTier::BluRay2160p,
        language: ProfileLanguage::Any,
    }
}

fn indexer_display_name(names: &HashMap<IndexerId, String>, id: IndexerId) -> String {
    names
        .get(&id)
        .cloned()
        .unwrap_or_else(|| id.row().to_string())
}

fn indexer_failure(
    names: &HashMap<IndexerId, String>,
    id: IndexerId,
    reason: &str,
) -> IndexerFailureView {
    IndexerFailureView {
        indexer: indexer_display_name(names, id),
        reason: cider_common::redact::log_excerpt(reason),
    }
}

struct SoulseekAnswers {
    releases: Vec<Release>,
    answered: BTreeSet<IndexerId>,
    failures: IndexerFailures,
}

impl SoulseekAnswers {
    fn of(
        releases: Vec<Release>,
        dialled: &[DialledIndexer],
        names: &HashMap<IndexerId, String>,
    ) -> Self {
        let answered: BTreeSet<IndexerId> = dialled
            .iter()
            .filter(|dialled| matches!(dialled.outcome, DialOutcome::Answered { .. }))
            .map(|dialled| dialled.indexer)
            .collect();
        Self {
            releases,
            answered,
            failures: IndexerFailures::of_dials(dialled, names),
        }
    }
}

fn soulseek_search_deadline(indexer: &dyn Indexer) -> Duration {
    fanout_deadline(indexer.request_timeout(), SearchContext::Background)
}

// The caller's aggregate deadline (search-missing passes one) or, for the
// engine loop's `None`, the longest search's own deadline plus a margin, so a
// stall-farming peer cannot inflate one leg past its searches' ceilings. A
// running search still self-truncates at its own ceiling.
fn soulseek_leg_budget(
    indexers: &[(IndexerId, Arc<dyn cider_indexers::Indexer>)],
    deadline: Option<Duration>,
) -> Duration {
    deadline.unwrap_or_else(|| {
        indexers
            .iter()
            .map(|(_id, indexer)| soulseek_search_deadline(indexer.as_ref()))
            .fold(Duration::ZERO, Duration::max)
            + SOULSEEK_TICK_MARGIN
    })
}

struct SoulseekIndexers {
    records: Vec<IndexerRecord>,
    names: HashMap<IndexerId, String>,
    indexers: Vec<(IndexerId, Arc<dyn cider_indexers::Indexer>)>,
    sat_out: IndexerFailures,
}

impl SearchService<'_> {
    async fn ask_soulseek_indexers(
        &self,
        soulseek: &SoulseekIndexers,
        query: &str,
        budget: Duration,
    ) -> SoulseekAnswers {
        let mut releases: Vec<Release> = Vec::new();
        let mut dialled: Vec<DialledIndexer> = Vec::new();
        let leg_start = Instant::now();
        for (_id, indexer) in &soulseek.indexers {
            let elapsed = leg_start.elapsed();
            if budget <= elapsed {
                tracing::debug!(
                    "soulseek search: album leg budget exhausted; not starting further indexers"
                );
                break;
            }
            let request = SearchRequest {
                query: query.to_owned(),
                categories: indexer.supported_categories().clone(),
                limit: None,
                tv: None,
            };
            let deadline = DialDeadline::of(
                soulseek_search_deadline(indexer.as_ref()),
                Some(budget.saturating_sub(elapsed)),
            );
            let DialRun {
                dialled: answer,
                releases: mut found,
            } = orchestrator::dial(Arc::clone(indexer), request, deadline).await;
            releases.append(&mut found);
            dialled.push(answer);
        }
        self.note_dialled(&soulseek.records, &dialled).await;
        let mut answers = SoulseekAnswers::of(releases, &dialled, &soulseek.names);
        answers.failures = answers.failures.merge(soulseek.sat_out.clone());
        answers
    }

    async fn soulseek_indexers(&self) -> Result<SoulseekIndexers, SearchServiceError> {
        let records = self.storage.indexers().list().await?;
        let names = records
            .iter()
            .map(|record| (IndexerId::new(record.id), record.name.clone()))
            .collect::<HashMap<IndexerId, String>>();
        let mut indexers: Vec<(IndexerId, Arc<dyn cider_indexers::Indexer>)> = Vec::new();
        let mut sitting = Vec::new();
        let now = Timestamp::now().as_second();
        for record in &records {
            if !record.enabled || !matches!(record.kind, TrackerKind::Soulseek) {
                continue;
            }
            // Same skip the torrent fan-out applies.
            if record.sits_out_default_search(now) {
                sitting.push(record.id);
                continue;
            }
            let hash = indexer_config_hash(record, None);
            match self.clients.indexer(record.id, hash, |policy| {
                build_indexer(record, None, policy)
            }) {
                Ok(indexer) => {
                    indexers.push((IndexerId::new(record.id), indexer));
                }
                Err(err) => tracing::debug!(
                    indexer = %record.name,
                    error = %err,
                    "soulseek search: skipping unbuildable indexer row"
                ),
            }
        }
        let sat_out = IndexerFailures::of_runs(&records, &sitting, now);
        Ok(SoulseekIndexers {
            records,
            names,
            indexers,
            sat_out,
        })
    }
}

struct HandleOnClient {
    handle: DownloadHandle,
    client: Arc<dyn DownloadClient>,
}

impl HandleOnClient {
    fn new(
        clients: &AdapterCache,
        record: &DownloadClientRecord,
        external_id: &str,
    ) -> Result<Self, SearchServiceError> {
        Ok(Self {
            handle: DownloadHandle {
                client_id: DownloadClientId::new(record.id),
                external_id: external_id.to_owned(),
            },
            client: cached_download_client(clients, record)?,
        })
    }
}

/// The operator-actionable message when no enabled download client can service a
/// release's transport, naming the client kind the release needs.
#[must_use]
pub fn unserviceable_release_message(release_url: &ReleaseUrl) -> String {
    let needs = match release_url {
        ReleaseUrl::PeerFolder { .. } => {
            "a Soulseek peer-folder (slsk://) release needs an enabled Soulseek download client"
        }
        ReleaseUrl::Magnet(_) | ReleaseUrl::TorrentFile { .. } => {
            "a magnet / .torrent release needs an enabled qBittorrent download client"
        }
        ReleaseUrl::NzbFile { .. } => NZB_NEEDS_USENET_CLIENT,
    };
    format!("no enabled download client can service this release: {needs}")
}

// The sit-out skip is no egress guard: an explicit `indexers=` filter bypasses it by design, and a row with no run, such as a private row never probed, is dialled on the first default fan-out, before the health loop's first tick.
fn build_indexer(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<Box<dyn cider_indexers::Indexer>, SearchServiceError> {
    if let Some(reason) = policy.block_reason(&record.url, INDEXER_URL_LABEL) {
        return Err(SearchServiceError::EgressBlocked(reason));
    }
    adapter_of(record, session, policy)
}

fn adapter_of(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<Box<dyn cider_indexers::Indexer>, SearchServiceError> {
    tracker_config(record, session, policy).and_then(|config| {
        build_tracker(record.kind, config).map_err(SearchServiceError::IndexerBuild)
    })
}

// Built with no session and dropped at once: never cached, so no dial can reach it.
fn routing_categories(
    record: &IndexerRecord,
    policy: &EgressPolicy,
) -> Result<BTreeSet<IndexerCategory>, SearchServiceError> {
    adapter_of(record, None, policy).map(|adapter| adapter.supported_categories().clone())
}

/// The adapter config a stored indexer record and its `session` describe, its
/// clients guarded by `policy`.
///
/// # Errors
/// [`SearchServiceError::ParseIndexerUrl`] when the stored URL does not parse.
pub fn tracker_config(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<TrackerConfig, SearchServiceError> {
    let base_url = url::Url::parse(&record.url).map_err(SearchServiceError::ParseIndexerUrl)?;
    let mut config = TrackerConfig::new(
        IndexerId::new(record.id),
        record.name.clone(),
        base_url,
        EgressGuard::for_policy(policy.clone(), INDEXER_URL_LABEL),
    );
    config.auth = record.auth.clone();
    config.session = session;
    config.categories = record.categories.iter().copied().collect();
    config.timeout = record.timeout_secs.map(IndexerTimeout::duration);
    Ok(config)
}

/// The matched + rejected result of one album's Soulseek leg
/// ([`SearchService::search_soulseek_albums`]).
#[derive(Debug, Default)]
pub struct SoulseekAlbumSearch {
    /// Matched folders as scored views, ready to merge before the source-aware
    /// rank. Empty when no Soulseek indexer is configured (the inert path).
    pub kept: Vec<ReleaseView>,
    /// Folders the matcher saw but rejected, for the per-tick unmatched tally.
    pub unmatched: Vec<UnmatchedRelease>,
    /// The Soulseek indexers that failed or timed out, and whether any answered.
    pub failures: IndexerFailures,
}

impl ExpectedAlbum {
    /// Album `album_id`'s wanted track titles: every track but the ones
    /// optional off its standard edition.
    ///
    /// # Errors
    /// [`StorageError`] when the album's tracks cannot be read.
    pub(crate) async fn wanted(storage: &Storage, album_id: i64) -> Result<Self, StorageError> {
        Ok(Self {
            track_titles: storage
                .tracks()
                .wanted_by_album(album_id)
                .await?
                .into_iter()
                .map(|track| track.title)
                .collect(),
        })
    }
}

// Only the cookie-authenticated private trackers implement [`Grabbable`]; a torznab / public-tracker record yields [`None`].
fn build_grabbable_indexer(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<Option<Box<dyn Grabbable>>, SearchServiceError> {
    tracker_config(record, session, policy).and_then(|config| {
        build_grabbable(record.kind, config).map_err(SearchServiceError::IndexerBuild)
    })
}

/// The client configuration a stored download-client record describes, its
/// connections guarded by `policy`.
///
/// # Errors
/// [`SearchServiceError::EgressBlocked`] when `policy` refuses the stored URL;
/// [`SearchServiceError::ParseDownloadClientUrl`] when it does not parse.
pub fn download_client_config(
    record: &DownloadClientRecord,
    policy: &EgressPolicy,
) -> Result<DownloadClientConfig, SearchServiceError> {
    if let Some(reason) = policy.block_reason(&record.url, DOWNLOAD_CLIENT_URL_LABEL) {
        return Err(SearchServiceError::EgressBlocked(reason));
    }
    let url = url::Url::parse(&record.url).map_err(SearchServiceError::ParseDownloadClientUrl)?;
    Ok(DownloadClientConfig {
        id: DownloadClientId::new(record.id),
        name: record.name.clone(),
        url,
        auth_kind: record.auth_kind,
        username: record.username.clone().map(SecretString::new),
        password: record.password.clone().map(SecretString::new),
        category_writes: CategoryWrites::CreateWhenMissing,
        path_mappings: PathMappings::from_pairs(
            record
                .path_mappings
                .iter()
                .map(|pair| (pair.remote.clone(), pair.local.clone())),
        ),
        downloads_dir: record.downloads_dir.clone(),
        egress: EgressGuard::for_policy(policy.clone(), DOWNLOAD_CLIENT_URL_LABEL),
    })
}

fn build_download_client(
    record: &DownloadClientRecord,
    policy: &EgressPolicy,
) -> Result<Box<dyn DownloadClient>, SearchServiceError> {
    let config = download_client_config(record, policy)?;
    Ok(build_download(record.kind, config)?)
}

/// The client `clients` holds for a stored download-client record, built on the
/// first call and again once the record changes.
///
/// # Errors
/// When the client is built: [`SearchServiceError::EgressBlocked`] or
/// [`SearchServiceError::ParseDownloadClientUrl`] for the record, and
/// [`SearchServiceError::Download`] when the adapter refuses its configuration.
pub fn cached_download_client(
    clients: &AdapterCache,
    record: &DownloadClientRecord,
) -> Result<Arc<dyn DownloadClient>, SearchServiceError> {
    clients.download(record.id, download_config_hash(record), |policy| {
        build_download_client(record, policy)
    })
}

// Health-probe columns are excluded (they mutate on every probe and would spuriously invalidate); there is no `updated_at` column to key on by design.
fn indexer_config_hash(record: &IndexerRecord, session: Option<&Session>) -> u64 {
    let mut hasher = DefaultHasher::new();
    record.kind.hash(&mut hasher);
    record.url.hash(&mut hasher);
    record.name.hash(&mut hasher);
    hash_serialized(&mut hasher, &record.auth);
    record.categories.hash(&mut hasher);
    record.timeout_secs.hash(&mut hasher);
    hash_serialized(&mut hasher, &session);
    hasher.finish()
}

// Every record field the translator turns into the client, so any edit the
// client would see rebuilds it; the cookie jar inside the cached client is the
// session kept across calls, so it is not hashed.
fn download_config_hash(record: &DownloadClientRecord) -> u64 {
    let mut hasher = DefaultHasher::new();
    record.kind.hash(&mut hasher);
    record.url.hash(&mut hasher);
    record.name.hash(&mut hasher);
    record.auth_kind.hash(&mut hasher);
    record.username.hash(&mut hasher);
    record.password.hash(&mut hasher);
    for pair in &record.path_mappings {
        pair.remote.hash(&mut hasher);
        pair.local.hash(&mut hasher);
    }
    record.downloads_dir.hash(&mut hasher);
    hasher.finish()
}

// A serialization failure contributes nothing rather than panicking; at worst it widens an entry's validity window, acceptable for a cache key that only gates a rebuild.
fn hash_serialized<T: Serialize>(hasher: &mut DefaultHasher, value: &T) {
    if let Ok(bytes) = serde_json::to_vec(value) {
        bytes.hash(hasher);
    }
}

/// Parse a release URL string into a [`ReleaseUrl`] — the single scheme check
/// every grab path delegates to.
///
/// A `magnet:` URI is a
/// magnet; an `http`/`https` URL is a [`ReleaseUrl::TorrentFile`]; an
/// `slsk://<peer>/<dir>` URI is a peer-addressed folder.
/// Any other scheme (`ftp:`, `file:`, …) is rejected.
pub fn parse_release_url(raw: &str) -> Result<ReleaseUrl, SearchServiceError> {
    if raw.starts_with(MAGNET_PREFIX) {
        return Ok(ReleaseUrl::Magnet(raw.to_owned()));
    }
    if raw.starts_with(slsk::SCHEME) {
        return parse_peer_folder(raw);
    }
    // A link can carry the indexer's key in its path or query, so a refusal
    // names what is wrong with it, never the link itself.
    let url = url::Url::parse(raw).map_err(SearchServiceError::ParseReleaseUrl)?;
    if !TORRENT_SCHEMES.contains(&url.scheme()) {
        return Err(SearchServiceError::Invalid(format!(
            "release URL scheme `{}` is not a magnet: URI, an http(s) .torrent or .nzb URL, or an slsk:// peer-folder URI",
            url.scheme()
        )));
    }
    Ok(ReleaseUrl::TorrentFile { url, content: None })
}

// Parsed by hand rather than through [`url::Url`]: a Soulseek username is case-sensitive and the directory is a verbatim (often Windows, backslashed) path, both of which `url`'s host / opaque-path normalisation would corrupt.
// `remote_dir` is an opaque slskd argument, never a local filesystem path; `..`, drive letters, and UNC prefixes pass through by design.
fn parse_peer_folder(raw: &str) -> Result<ReleaseUrl, SearchServiceError> {
    SlskAddress::parse(raw)
        .filter(SlskAddress::is_well_formed)
        .map(|SlskAddress { peer, path }| ReleaseUrl::PeerFolder {
            peer,
            remote_dir: path,
        })
        .ok_or_else(|| {
            SearchServiceError::Invalid(
                "release URL is not a valid slsk:// peer-folder URI (expected slsk://<peer>/<dir>)"
                    .to_owned(),
            )
        })
}

/// Tell an `.nzb` release from a `.torrent` one by the indexer that serves it.
///
/// An `http(s)` release link ([`ReleaseUrl::TorrentFile`] with no bytes)
/// becomes a [`ReleaseUrl::NzbFile`] when the enabled indexer it belongs to is
/// a Usenet kind; every other release is returned as it came, and a `magnet:`
/// URI stays a magnet whatever its indexer's kind. The indexer is the enabled one named `label`, else, with no
/// label, the one whose configured host is the link's host; a link no enabled
/// indexer owns stays a `.torrent`.
///
/// # Errors
/// [`SearchServiceError::Storage`] when the indexers cannot be read, or
/// [`SearchServiceError::Invalid`] when, with no label, more than one enabled
/// indexer shares the link's host.
pub async fn classify_release_for_indexer(
    storage: &Storage,
    label: Option<&str>,
    release: ReleaseUrl,
) -> Result<ReleaseUrl, SearchServiceError> {
    let ReleaseUrl::TorrentFile { url, content: None } = release else {
        return Ok(release);
    };
    let serves_usenet = matching_indexer(storage, label, &url)
        .await?
        .is_some_and(|record| matches!(record.kind.protocol(), ReleaseProtocol::Usenet));
    Ok(if serves_usenet {
        ReleaseUrl::NzbFile { url, content: None }
    } else {
        ReleaseUrl::TorrentFile { url, content: None }
    })
}

/// Materialise inline `.torrent` or `.nzb` content before enqueue, routing a
/// `.torrent` fetch through a cookie-authenticated tracker adapter when the
/// release came from one.
///
/// A `.torrent` or `.nzb` URL with no pre-fetched bytes is fetched and
/// returned with its bytes inlined, except that a `.torrent` URL fetched
/// cookie-blind and answered by a redirect to a `magnet:` URI carrying an
/// exact-topic (`xt`) parameter returns that magnet, which is never dialled.
/// Magnets, peer folders and already-populated content pass through
/// untouched, short-circuiting before any storage lookup.
///
/// The URL's host — every address a hostname resolves to — is checked against
/// the operator's egress `policy` before it is dialled: a refused host is never
/// fetched. Any other redirect off the URL's origin is never followed. A body
/// that is not the file is refused; a newznab error reply is reported with the
/// indexer's own code and description.
///
/// # Errors
/// [`SearchServiceError::ReleaseEgressBlocked`] when `policy` refuses the URL's
/// host, [`SearchServiceError::Fetch`] when the host does not resolve or the
/// file cannot be fetched or is not the file it should be,
/// [`SearchServiceError::Download`] when an NZB breaks after its `<nzb>` root,
/// [`SearchServiceError::Storage`] on a persistence failure resolving the
/// indexer / session, or [`SearchServiceError::Invalid`],
/// [`SearchServiceError::ParseIndexerUrl`] or [`SearchServiceError::IndexerBuild`]
/// when a matched indexer record is misconfigured.
pub async fn resolve_release_content_for_indexer(
    storage: &Storage,
    label: Option<&str>,
    release: ReleaseUrl,
    now_unix: i64,
    policy: &EgressPolicy,
) -> Result<ReleaseUrl, SearchServiceError> {
    match release {
        ReleaseUrl::TorrentFile { url, content: None } => {
            let tracker = grabbable_for_release(storage, label, &url, policy).await?;
            let served = fetch_torrent(tracker.as_ref(), &url, policy).await?;
            if let Some(resolved) = &tracker {
                persist_refreshed_session(storage, resolved, now_unix).await;
            }
            Ok(served.into_release(url))
        }
        ReleaseUrl::NzbFile { url, content: None } => {
            let bytes = fetch_nzb_bytes(&url, policy).await?;
            Ok(ReleaseUrl::NzbFile {
                url,
                content: Some(bytes),
            })
        }
        resolved @ (ReleaseUrl::Magnet(_)
        | ReleaseUrl::TorrentFile {
            content: Some(_), ..
        }
        | ReleaseUrl::NzbFile {
            content: Some(_), ..
        }
        | ReleaseUrl::PeerFolder { .. }) => Ok(resolved),
    }
}

// The one place every `.torrent` fetch passes, so the operator's egress `policy` is enforced once for all of them.
async fn fetch_torrent(
    tracker: Option<&ResolvedGrabbable>,
    url: &url::Url,
    policy: &EgressPolicy,
) -> Result<Served, SearchServiceError> {
    if let Some(reason) = release_url_block_reason(url, policy) {
        return Err(SearchServiceError::ReleaseEgressBlocked(reason));
    }
    match tracker {
        Some(resolved) => resolved
            .grabbable
            .grab(url)
            .await
            .map(Served::File)
            .map_err(|err| match err {
                cider_indexers::IndexerError::Unreachable {
                    source: HttpError::EgressRefused(refused),
                } => SearchServiceError::ReleaseEgressBlocked(refused.reason().to_owned()),
                cider_indexers::IndexerError::Unreachable { ref source }
                    if source
                        .status()
                        .is_some_and(|status| names_a_gone_release(status.as_u16())) =>
                {
                    SearchServiceError::ReleaseGone(redact_indexer_error(&err, url))
                }
                other => SearchServiceError::Fetch(redact_indexer_error(&other, url)),
            }),
        None => {
            fetch_release_file::<Served>(
                url,
                EgressGuard::for_policy(policy.clone(), RELEASE_URL_LABEL),
            )
            .await
        }
    }
}

async fn fetch_nzb_bytes(
    url: &url::Url,
    policy: &EgressPolicy,
) -> Result<Bytes, SearchServiceError> {
    match release_url_block_reason(url, policy) {
        Some(reason) => Err(SearchServiceError::ReleaseEgressBlocked(reason)),
        None => {
            fetch_release_file::<Bytes>(
                url,
                EgressGuard::for_policy(policy.clone(), RELEASE_URL_LABEL),
            )
            .await
        }
    }
}

// Enough to judge what a picker may offer; a fetch also judges what the host resolves to ([`fetch_torrent`]).
fn release_url_block_reason(url: &url::Url, policy: &EgressPolicy) -> Option<String> {
    policy.block_reason(url.as_str(), RELEASE_URL_LABEL)
}

/// Who a verification pass answers, deciding how far it checks and what
/// becomes of a candidate whose file list it could not read.
///
/// Either way each tracker's adapter is built once per pass, so its fetches
/// share one session and one rate limit and run one at a time, and a fetch
/// still running when the deadline elapses is abandoned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyFor {
    /// An automatic grab, which takes the top candidate only: candidates are
    /// checked one at a time in rank order up to the first one kept that its
    /// indexer does not report unseeded. One whose file list cannot be read is
    /// dropped. A blocklisted one is not fetched: an album-scoped one keeps
    /// its place, a pack is dropped.
    Grab,
    /// The operator's picker, which offers every candidate: all are checked,
    /// up to `VERIFY_CONCURRENCY` trackers at once. An album-scoped release
    /// whose file list could not be read is still offered, since the operator
    /// chooses; one whose files show it is not the album is dropped, and so is
    /// one whose `.torrent` or `.nzb` URL the egress policy refuses, which no
    /// grab could fetch. A pack is offered only once proven.
    Picker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    // A magnet has no file list to find the folder in, so it is never one.
    Pack,
    // A magnet has no file list to check, so its name stands.
    Album,
    // A magnet has no file list to find the track's file in, so it is never one.
    Track,
}

struct PendingListing {
    rank: usize,
    release: ReleaseView,
    link: ListedLink,
}

enum ListedLink {
    Torrent(url::Url),
    Nzb(url::Url),
}

impl ListedLink {
    fn of(release: &ReleaseView) -> Option<Self> {
        match release.release_url() {
            Ok(ReleaseUrl::TorrentFile { url, .. }) => Some(Self::Torrent(url)),
            Ok(ReleaseUrl::NzbFile { url, .. }) => Some(Self::Nzb(url)),
            Ok(ReleaseUrl::Magnet(_) | ReleaseUrl::PeerFolder { .. }) | Err(_) => None,
        }
    }

    const fn url(&self) -> &url::Url {
        match self {
            Self::Torrent(url) | Self::Nzb(url) => url,
        }
    }
}

struct ListingVerdict {
    rank: usize,
    checked: Checked,
    nzb: Option<NzbCheck>,
}

struct NzbCheck {
    origin: String,
    // Whether the NZB was requested from its indexer, spending one of its downloads.
    dialled: bool,
}

enum Checked {
    // The candidate fits the album: its files do, and it is planned as a pack when it is one, or, under the album fit, it serves a magnet.
    Fits(ReleaseView),
    // The candidate does not fit: its files were read and are not the album, or, under the pack fit, it serves a magnet.
    Wrong,
    // The operator's egress policy refuses the `.torrent` URL, so the release can never be fetched, verified or grabbed while the policy stands.
    Refused,
    // The file list could not be read — the fetch failed, was still running at the deadline, or never started.
    Unread(ReleaseView),
}

enum Fetched {
    Bytes(Bytes),
    // A magnet, served in place of the file; it lists no files.
    Magnet,
    // The egress policy refused the URL; nothing was dialled.
    Refused,
    // Nothing usable: the fetch failed or was still running at the deadline.
    Nothing,
    // The deadline had passed, or the host's route could not be built, so nothing was dialled.
    NotStarted,
}

enum Listing {
    Read(FileListing),
    // A magnet served in place of the file, or an NZB naming no audio or video file, or any archive part: only its name can be judged.
    NameOnly,
    // Nothing usable was fetched, or the bytes did not decode.
    Unread,
    // The egress policy refused the URL; nothing was dialled.
    Refused,
}

impl Listing {
    // The parse runs here, after the fetch and outside its deadline.
    fn of(fetched: &Fetched, link: &ListedLink, title: &str) -> Self {
        match (fetched, link) {
            (Fetched::Bytes(bytes), ListedLink::Torrent(_)) => {
                torrent_meta::parse_torrent_meta(bytes).map_or(Self::Unread, Self::Read)
            }
            (Fetched::Bytes(bytes), ListedLink::Nzb(_)) => Nzb::parse(bytes)
                .inspect_err(|unreadable| {
                    tracing::debug!(error = %unreadable, "file-list check: an NZB does not read");
                })
                .ok()
                .map_or(Self::Unread, |nzb| {
                    FileListing::of_nzb(&nzb, title).map_or(Self::NameOnly, Self::Read)
                }),
            (Fetched::Magnet, _) => Self::NameOnly,
            (Fetched::Refused, _) => Self::Refused,
            (Fetched::Nothing | Fetched::NotStarted, _) => Self::Unread,
        }
    }
}

enum HostOwner {
    Indexer(Box<IndexerRecord>),
    // No enabled indexer: the files are fetched cookie-blind.
    Nobody,
    // Whose files they are cannot be told — two enabled indexers share the host, or the indexers could not be read — so no session may be applied and nothing is fetched.
    Unresolved,
}

impl HostOwner {
    // The owner of `url`'s host among `enabled`, unresolved when the enabled indexers could not be read.
    fn of(enabled: Option<&[IndexerRecord]>, url: &url::Url) -> Self {
        match enabled.map(|records| host_match(records, url)) {
            Some(Ok(Some(record))) => Self::Indexer(Box::new(record)),
            Some(Ok(None)) => Self::Nobody,
            Some(Err(err)) => {
                tracing::debug!(error = %err, "file-list check: no single indexer owns the host");
                Self::Unresolved
            }
            None => Self::Unresolved,
        }
    }

    // Whose fetches must run one at a time: the owning indexer's, or the origin's when no indexer owns the host.
    fn queue_key(&self, url: &url::Url) -> String {
        match self {
            Self::Indexer(record) => format!("indexer:{}", record.id),
            Self::Nobody | Self::Unresolved => format!(
                "origin:{}:{}",
                url.host_str().unwrap_or_default().to_ascii_lowercase(),
                url.port_or_known_default().unwrap_or_default(),
            ),
        }
    }
}

enum FetchRoute {
    // The owner's cookie tracker, built once for the pass so every fetch shares one session and one rate limit.
    Tracker(ResolvedGrabbable),
    // A host no cookie tracker serves: fetched cookie-blind.
    Direct,
    // The owner's route could not be built — the host is ambiguous, or the indexer record or its stored session is unusable — so nothing is fetched.
    Unavailable,
}

impl FetchRoute {
    async fn resolve(storage: &Storage, owner: HostOwner, policy: &EgressPolicy) -> Self {
        match owner {
            HostOwner::Indexer(record) => {
                match grabbable_for_record(storage, &record, policy).await {
                    Ok(Some(resolved)) => Self::Tracker(resolved),
                    Ok(None) => Self::Direct,
                    Err(err) => {
                        tracing::debug!(error = %err, "file-list check: the indexer's tracker could not be built");
                        Self::Unavailable
                    }
                }
            }
            HostOwner::Nobody => Self::Direct,
            HostOwner::Unresolved => Self::Unavailable,
        }
    }

    async fn persist_session(&self, storage: &Storage, now_unix: i64) {
        if let Self::Tracker(resolved) = self {
            persist_refreshed_session(storage, resolved, now_unix).await;
        }
    }
}

struct ListingCheck<'pass> {
    policy: &'pass EgressPolicy,
    expected: &'pass ExpectedAlbum,
    fit: Fit,
    purpose: VerifyFor,
    until: Option<Instant>,
}

impl ListingCheck<'_> {
    // Every candidate is judged so before anything else, so the picker never offers one no grab could fetch — whether or not the pass reaches it; a fetch also resolves the host.
    fn permits(&self, url: &url::Url) -> bool {
        let reason = release_url_block_reason(url, self.policy);
        if let Some(reason) = &reason {
            tracing::debug!(%reason, "file-list check: the egress policy refuses a release file's URL");
        }
        reason.is_none()
    }

    async fn run(&self, route: &FetchRoute, pending: PendingListing) -> ListingVerdict {
        let PendingListing {
            rank,
            release,
            link,
        } = pending;
        let fetched = match (&link, route) {
            (_, FetchRoute::Unavailable) => Fetched::NotStarted,
            (ListedLink::Torrent(url), FetchRoute::Tracker(resolved)) => {
                self.within_deadline(fetch_torrent(Some(resolved), url, self.policy))
                    .await
            }
            (ListedLink::Torrent(url), FetchRoute::Direct) => {
                self.within_deadline(fetch_torrent(None, url, self.policy))
                    .await
            }
            // An NZB is fetched by its link alone, with no tracker session.
            (ListedLink::Nzb(url), FetchRoute::Tracker(_) | FetchRoute::Direct) => {
                self.within_deadline(async {
                    fetch_nzb_bytes(url, self.policy).await.map(Served::File)
                })
                .await
            }
        };
        let listing = Listing::of(&fetched, &link, &release.title);
        let nzb = match &link {
            ListedLink::Nzb(url) => Some(NzbCheck {
                origin: nzb_origin(url),
                dialled: !matches!(fetched, Fetched::NotStarted | Fetched::Refused),
            }),
            ListedLink::Torrent(_) => None,
        };
        let checked = match (self.judge(listing, release), fetched, &link) {
            (Checked::Fits(mut release), Fetched::Bytes(nzb), ListedLink::Nzb(_))
                if self.purpose == VerifyFor::Grab =>
            {
                release.nzb = Some(nzb);
                Checked::Fits(release)
            }
            (checked, ..) => checked,
        };
        ListingVerdict { rank, checked, nzb }
    }

    fn judge(&self, listing: Listing, release: ReleaseView) -> Checked {
        match listing {
            Listing::Refused => Checked::Refused,
            Listing::Unread => Checked::Unread(release),
            Listing::NameOnly => match self.fit {
                Fit::Album => Checked::Fits(release),
                Fit::Pack | Fit::Track => Checked::Wrong,
            },
            Listing::Read(files) => self.judge_files(&files, release),
        }
    }

    fn judge_files(&self, files: &FileListing, mut release: ReleaseView) -> Checked {
        match self.fit {
            Fit::Pack => match files.album_files(self.expected) {
                Some(wanted) => {
                    release.pack_files = match files.selecting(wanted) {
                        FileSelection::Whole => None,
                        FileSelection::Only(wanted) => Some(wanted),
                    };
                    release.pack = true;
                    Checked::Fits(release)
                }
                None => Checked::Wrong,
            },
            Fit::Album if files.holds_album(self.expected) => Checked::Fits(release),
            Fit::Album => Checked::Wrong,
            // One title, the wanted track's; only a file its retag writes lands.
            Fit::Track => match self.expected.track_titles.as_slice() {
                [title] => match files
                    .track_file(title)
                    .filter(|file| album_match::writes_tags(file))
                {
                    Some(file) => {
                        release.track_file = Some(file);
                        Checked::Fits(release)
                    }
                    None => Checked::Wrong,
                },
                _ => Checked::Wrong,
            },
        }
    }

    // Once the deadline has passed nothing is started.
    async fn within_deadline<F>(&self, fetch: F) -> Fetched
    where
        F: Future<Output = Result<Served, SearchServiceError>>,
    {
        let fetched = match self.until {
            None => Some(fetch.await),
            Some(until) => match until.saturating_duration_since(Instant::now()) {
                left if left.is_zero() => return Fetched::NotStarted,
                left => tokio::time::timeout(left, fetch).await.ok(),
            },
        };
        match fetched {
            Some(Ok(Served::File(bytes))) => Fetched::Bytes(bytes),
            Some(Ok(Served::Magnet(_))) => Fetched::Magnet,
            Some(Err(SearchServiceError::ReleaseEgressBlocked(reason))) => {
                tracing::debug!(%reason, "file-list check: the egress policy refuses a release file's URL");
                Fetched::Refused
            }
            // An `.nzb` fetch's error names the link by its origin only.
            Some(Err(err)) => {
                tracing::debug!(error = %err, "file-list check: a release file could not be fetched");
                Fetched::Nothing
            }
            None => Fetched::Nothing,
        }
    }
}

struct VerifyPass<'pass> {
    storage: &'pass Storage,
    check: ListingCheck<'pass>,
    now_unix: i64,
}

impl VerifyPass<'_> {
    async fn first_kept(&self, candidates: Vec<ReleaseView>) -> Vec<ReleaseView> {
        let enabled = if candidates.iter().any(is_fetchable) {
            enabled_indexers(self.storage).await
        } else {
            None
        };
        let mut routes: HashMap<String, FetchRoute> = HashMap::new();
        let mut kept = Vec::new();
        let mut nzb_checks = NzbChecks::default();
        let mut fetched = 0_usize;
        for (rank, release) in candidates.into_iter().enumerate() {
            if release.blocklisted() {
                if self.check.fit == Fit::Album {
                    kept.push(release);
                }
                continue;
            }
            if self.check.fit == Fit::Album
                && matches!(release.release_url(), Ok(ReleaseUrl::Magnet(_)))
            {
                // The engine's pick passes over an unseeded copy while a seeded one
                // is left, so the pass looks on past one.
                let unseeded = release.is_unseeded();
                kept.push(release);
                if !unseeded {
                    break;
                }
                continue;
            }
            let Some(link) = ListedLink::of(&release)
                .filter(|link| fetched < MAX_PACK_CANDIDATES && self.check.permits(link.url()))
            else {
                continue;
            };
            fetched += 1;
            let owner = HostOwner::of(enabled.as_deref(), link.url());
            let route = match routes.entry(owner.queue_key(link.url())) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    entry.insert(FetchRoute::resolve(self.storage, owner, self.check.policy).await)
                }
            };
            let verdict = self
                .check
                .run(
                    route,
                    PendingListing {
                        rank,
                        release,
                        link,
                    },
                )
                .await;
            nzb_checks.count(&verdict);
            if let Checked::Fits(release) = verdict.checked {
                let unseeded = release.is_unseeded();
                kept.push(release);
                if !unseeded {
                    break;
                }
            }
        }
        for route in routes.values() {
            route.persist_session(self.storage, self.now_unix).await;
        }
        nzb_checks.log(self.check.fit);
        kept
    }

    async fn every_kept(&self, candidates: Vec<ReleaseView>) -> Vec<ReleaseView> {
        let mut kept: Vec<(usize, ReleaseView)> = Vec::new();
        let mut listed: Vec<PendingListing> = Vec::new();
        for (rank, release) in candidates.into_iter().enumerate() {
            if self.check.fit == Fit::Album
                && matches!(release.release_url(), Ok(ReleaseUrl::Magnet(_)))
            {
                kept.push((rank, release));
            } else if let Some(link) =
                ListedLink::of(&release).filter(|link| self.check.permits(link.url()))
            {
                listed.push(PendingListing {
                    rank,
                    release,
                    link,
                });
            }
        }
        let unchecked = listed.split_off(listed.len().min(MAX_PACK_CANDIDATES));
        let verdicts: Vec<ListingVerdict> = self
            .check_by_owner(listed)
            .await
            .into_iter()
            .chain(unchecked.into_iter().map(|pending| ListingVerdict {
                rank: pending.rank,
                nzb: match &pending.link {
                    ListedLink::Nzb(url) => Some(NzbCheck {
                        origin: nzb_origin(url),
                        dialled: false,
                    }),
                    ListedLink::Torrent(_) => None,
                },
                checked: Checked::Unread(pending.release),
            }))
            .collect();
        let mut nzb_checks = NzbChecks::default();
        for verdict in &verdicts {
            nzb_checks.count(verdict);
        }
        nzb_checks.log(self.check.fit);
        kept.extend(
            verdicts
                .into_iter()
                .filter_map(|ListingVerdict { rank, checked, .. }| match checked {
                    Checked::Fits(release) => Some((rank, release)),
                    Checked::Unread(release) if self.check.fit == Fit::Album => {
                        Some((rank, release))
                    }
                    Checked::Unread(_) | Checked::Wrong | Checked::Refused => None,
                }),
        );
        kept.sort_by_key(|(rank, _)| *rank);
        kept.into_iter().map(|(_, release)| release).collect()
    }

    async fn check_by_owner(&self, listed: Vec<PendingListing>) -> Vec<ListingVerdict> {
        if listed.is_empty() {
            return Vec::new();
        }
        let enabled = enabled_indexers(self.storage).await;
        let mut queues: Vec<OwnerQueue> = Vec::new();
        for pending in listed {
            let owner = HostOwner::of(enabled.as_deref(), pending.link.url());
            let key = owner.queue_key(pending.link.url());
            match queues.iter_mut().find(|queue| queue.key == key) {
                Some(queue) => queue.listed.push(pending),
                None => queues.push(OwnerQueue {
                    key,
                    owner,
                    listed: vec![pending],
                }),
            }
        }
        let shared = OwnerQueueShared {
            storage: self.storage.clone(),
            policy: self.check.policy.clone(),
            expected: Arc::new(self.check.expected.clone()),
            fit: self.check.fit,
            purpose: self.check.purpose,
            until: self.check.until,
            now_unix: self.now_unix,
        };
        let mut waiting = queues.into_iter();
        let mut running: JoinSet<Vec<ListingVerdict>> = JoinSet::new();
        let mut verdicts = Vec::new();
        loop {
            while running.len() < VERIFY_CONCURRENCY {
                let Some(queue) = waiting.next() else {
                    break;
                };
                running.spawn(shared.clone().check_queue(queue.owner, queue.listed));
            }
            match running.join_next().await {
                None => break,
                Some(Ok(queue_verdicts)) => verdicts.extend(queue_verdicts),
                Some(Err(err)) => log_failed_queue(&err),
            }
        }
        verdicts
    }
}

struct OwnerQueue {
    key: String,
    owner: HostOwner,
    listed: Vec<PendingListing>,
}

// Everything an owner's check task needs, owned so the task can run on its own.
#[derive(Clone)]
struct OwnerQueueShared {
    storage: Storage,
    policy: EgressPolicy,
    expected: Arc<ExpectedAlbum>,
    fit: Fit,
    purpose: VerifyFor,
    until: Option<Instant>,
    now_unix: i64,
}

impl OwnerQueueShared {
    async fn check_queue(
        self,
        owner: HostOwner,
        queue: Vec<PendingListing>,
    ) -> Vec<ListingVerdict> {
        let route = FetchRoute::resolve(&self.storage, owner, &self.policy).await;
        let check = ListingCheck {
            policy: &self.policy,
            expected: &self.expected,
            fit: self.fit,
            purpose: self.purpose,
            until: self.until,
        };
        let mut verdicts = Vec::with_capacity(queue.len());
        for pending in queue {
            verdicts.push(check.run(&route, pending).await);
        }
        route.persist_session(&self.storage, self.now_unix).await;
        verdicts
    }
}

#[derive(Default)]
struct NzbChecks {
    origins: BTreeSet<String>,
    kept: usize,
    wrong: usize,
    unread: usize,
    // Never requested: refused by the egress policy, past the deadline or the candidate budget, or with no route.
    unchecked: usize,
}

impl NzbChecks {
    fn count(&mut self, verdict: &ListingVerdict) {
        if let Some(check) = &verdict.nzb {
            self.origins.insert(check.origin.clone());
            match (check.dialled, &verdict.checked) {
                (false, _) | (true, Checked::Refused) => self.unchecked += 1,
                (true, Checked::Fits(_)) => self.kept += 1,
                (true, Checked::Wrong) => self.wrong += 1,
                (true, Checked::Unread(_)) => self.unread += 1,
            }
        }
    }

    // One line per pass: kept, wrong and unread sum to the NZBs it requested of the indexers' daily downloads.
    fn log(&self, fit: Fit) {
        if !self.origins.is_empty() {
            tracing::info!(
                fit = ?fit,
                kept = self.kept,
                wrong = self.wrong,
                unread = self.unread,
                unchecked = self.unchecked,
                indexers = %self.origins.iter().map(String::as_str).collect::<Vec<_>>().join(", "),
                "NZB file-list check",
            );
        }
    }
}

// Only a panic ends one early — the pass never aborts them — so its candidates are lost.
fn log_failed_queue(err: &JoinError) {
    tracing::warn!(error = %err, "file-list check: an indexer's checks ended without verdicts");
}

// The enabled indexer records, or `None` when they cannot be read — no host's owner can then be told, so nothing is fetched.
async fn enabled_indexers(storage: &Storage) -> Option<Vec<IndexerRecord>> {
    storage
        .indexers()
        .list()
        .await
        .inspect_err(|err| {
            tracing::warn!(error = %err, "file-list check: could not read the indexers; fetching nothing");
        })
        .ok()
        .map(|records| records.into_iter().filter(|record| record.enabled).collect())
}

fn is_fetchable(release: &ReleaseView) -> bool {
    !release.blocklisted() && ListedLink::of(release).is_some()
}

// The serialized session that was loaded from storage (or `None` when none was provisioned), so a post-grab refresh can be detected and persisted.
struct ResolvedGrabbable {
    grabbable: Box<dyn Grabbable>,
    indexer_id: i64,
    loaded_session: Option<Vec<u8>>,
}

async fn grabbable_for_release(
    storage: &Storage,
    label: Option<&str>,
    url: &url::Url,
    policy: &EgressPolicy,
) -> Result<Option<ResolvedGrabbable>, SearchServiceError> {
    let Some(record) = matching_indexer(storage, label, url).await? else {
        return Ok(None);
    };
    grabbable_for_record(storage, &record, policy).await
}

async fn grabbable_for_record(
    storage: &Storage,
    record: &IndexerRecord,
    policy: &EgressPolicy,
) -> Result<Option<ResolvedGrabbable>, SearchServiceError> {
    let loaded_session = load_session_bytes(storage, record.id).await?;
    let session = loaded_session
        .as_deref()
        .map(deserialize_session)
        .transpose()?;
    Ok(
        build_grabbable_indexer(record, session, policy)?.map(|grabbable| ResolvedGrabbable {
            grabbable,
            indexer_id: record.id,
            loaded_session,
        }),
    )
}

// Non-fatal: a write-back failure is logged, never propagated — the grab bytes are already in hand.
async fn persist_refreshed_session(storage: &Storage, resolved: &ResolvedGrabbable, now_unix: i64) {
    let Some(current) = resolved.grabbable.current_session().await else {
        return;
    };
    let serialized = match serde_json::to_vec(&current) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(indexer_id = resolved.indexer_id, error = %err, "grab: could not serialize refreshed session");
            return;
        }
    };
    if resolved.loaded_session.as_deref() == Some(serialized.as_slice()) {
        return;
    }
    if let Err(err) = storage
        .tracker_sessions()
        .upsert(
            resolved.indexer_id,
            &serialized,
            current.expires_at(),
            now_unix,
        )
        .await
    {
        tracing::warn!(indexer_id = resolved.indexer_id, error = %err, "grab: could not persist refreshed session");
    }
}

// Picking the first would apply one account's session cookie to the other's grab, so when more than one enabled indexer matches the host this returns [`SearchServiceError::Invalid`] asking for an indexer label rather than guessing.
async fn matching_indexer(
    storage: &Storage,
    label: Option<&str>,
    url: &url::Url,
) -> Result<Option<IndexerRecord>, SearchServiceError> {
    let enabled = storage
        .indexers()
        .list()
        .await?
        .into_iter()
        .filter(|record| record.enabled);
    match label {
        Some(label) => Ok(enabled.into_iter().find(|record| record.name == label)),
        None => host_match(&enabled.collect::<Vec<_>>(), url),
    }
}

fn host_match(
    enabled: &[IndexerRecord],
    url: &url::Url,
) -> Result<Option<IndexerRecord>, SearchServiceError> {
    let mut matches: Vec<IndexerRecord> = enabled
        .iter()
        .filter(|record| indexer_host_matches(record, url))
        .cloned()
        .collect();
    if matches.len() > 1 {
        Err(SearchServiceError::Invalid(format!(
            "ambiguous indexer host match: {} enabled indexers share host {}; grab needs an indexer label",
            matches.len(),
            url.host_str().unwrap_or_default(),
        )))
    } else {
        Ok(matches.pop())
    }
}

fn indexer_host_matches(record: &IndexerRecord, url: &url::Url) -> bool {
    url::Url::parse(&record.url)
        .ok()
        .as_ref()
        .and_then(url::Url::host_str)
        .is_some_and(|host| Some(host) == url.host_str())
}

async fn load_session_for(
    storage: &Storage,
    indexer_id: i64,
) -> Result<Option<Session>, SearchServiceError> {
    load_session_bytes(storage, indexer_id)
        .await?
        .as_deref()
        .map(deserialize_session)
        .transpose()
}

async fn load_session_bytes(
    storage: &Storage,
    indexer_id: i64,
) -> Result<Option<Vec<u8>>, SearchServiceError> {
    Ok(storage
        .tracker_sessions()
        .get(indexer_id)
        .await?
        .map(|stored| stored.session))
}

fn deserialize_session(bytes: &[u8]) -> Result<Session, SearchServiceError> {
    serde_json::from_slice::<Session>(bytes)
        .map_err(|err| SearchServiceError::Invalid(format!("stored session: {err}")))
}

// The release `url` carries the indexer apikey in its query and the request carried the session cookie, so the URL is redacted and the error's own `Display` (status / typed reason — never the request URL or cookie) is appended.
fn redact_indexer_error(err: &cider_indexers::IndexerError, url: &url::Url) -> String {
    format!(
        "torrent fetch for {} failed: {err}",
        cider_common::redact::redact_url_for_display(url.as_str())
    )
}

const INVALID_PAYLOAD_PREVIEW_LEN: usize = 48;

// Mapping any non-printable-ASCII byte to `.`, so a Cloudflare / login / rate-limit HTML page is recognisable without letting control / ANSI bytes reach a log or UI.
fn payload_preview(body: &[u8]) -> String {
    body.iter()
        .take(INVALID_PAYLOAD_PREVIEW_LEN)
        .map(|&byte| {
            if byte.is_ascii_graphic() || byte == b' ' {
                char::from(byte)
            } else {
                '.'
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
enum ReleaseFile {
    Torrent,
    Nzb,
}

impl ReleaseFile {
    // An NZB that breaks after its `<nzb>` root is the copy's own fault, as a daemon's refusal of it is.
    fn refusal(
        self,
        url: &url::Url,
        content_type: &str,
        body: &[u8],
    ) -> Option<SearchServiceError> {
        match self {
            Self::Torrent => (!cider_indexers::looks_like_torrent(body))
                .then(|| SearchServiceError::Fetch(self.payload_failure(url, content_type, body))),
            Self::Nzb => match Nzb::parse(body) {
                Ok(_nzb) => None,
                Err(Unreadable::NotAnNzb { .. }) => Some(SearchServiceError::Fetch(
                    self.payload_failure(url, content_type, body),
                )),
                Err(malformed @ Unreadable::Malformed { .. }) => {
                    Some(SearchServiceError::Download(DownloadError::CopyRefused {
                        reason: self.failure(url, &malformed.to_string()),
                        fault: CopyFault::Release,
                    }))
                }
            },
        }
    }

    // An `.nzb` link is named by its origin only.
    fn failure(self, url: &url::Url, detail: &str) -> String {
        match self {
            Self::Torrent => detail.to_owned(),
            Self::Nzb => format!("NZB fetch from {}: {detail}", nzb_origin(url)),
        }
    }

    fn status_failure<S>(self, url: &url::Url, status: S) -> String
    where
        S: fmt::Display,
    {
        match self {
            Self::Torrent => format!("torrent fetch returned status {status}"),
            Self::Nzb => self.failure(url, &format!("the indexer answered status {status}")),
        }
    }

    // A newznab error reply is named by the indexer's own code and description.
    fn payload_failure(self, url: &url::Url, content_type: &str, body: &[u8]) -> String {
        match self {
            // The host (never the query string) identifies the offending
            // indexer; the apikey lives in the query and is not included.
            Self::Torrent => format!(
                "torrent fetch from {host} returned a non-torrent payload \
                 (content-type: {content_type}; body starts: {preview})",
                host = url.host_str().unwrap_or("<unknown host>"),
                preview = payload_preview(body),
            ),
            Self::Nzb => cider_indexers::newznab_error(body).map_or_else(
                || {
                    format!(
                        "NZB fetch from {origin} returned a non-NZB payload \
                         (content-type: {content_type}; body starts: {preview})",
                        origin = nzb_origin(url),
                        preview = payload_preview(body),
                    )
                },
                |reply| {
                    self.failure(
                        url,
                        &format!(
                            "the indexer answered error {}: {}",
                            cider_common::redact::log_excerpt(&reply.code),
                            cider_common::redact::log_excerpt(&reply.description),
                        ),
                    )
                },
            ),
        }
    }
}

trait ReleaseFetch: Sized {
    const FILE: ReleaseFile;

    // What the link serves in place of the file when it answers with a redirect to `location`, or `None` when the redirect fails the fetch.
    fn redirected(location: &str) -> Option<Self>;

    fn fetched(bytes: Bytes) -> Self;
}

#[derive(Debug)]
enum Served {
    File(Bytes),
    // A `magnet:` URI naming the content by a non-empty exact-topic (`xt`) parameter, in place of the file.
    Magnet(String),
}

impl Served {
    fn into_release(self, url: url::Url) -> ReleaseUrl {
        match self {
            Self::File(bytes) => ReleaseUrl::TorrentFile {
                url,
                content: Some(bytes),
            },
            Self::Magnet(magnet) => ReleaseUrl::Magnet(magnet),
        }
    }
}

impl ReleaseFetch for Served {
    const FILE: ReleaseFile = ReleaseFile::Torrent;

    fn redirected(location: &str) -> Option<Self> {
        is_magnet_with_exact_topic(location).then(|| Self::Magnet(location.to_owned()))
    }

    fn fetched(bytes: Bytes) -> Self {
        Self::File(bytes)
    }
}

// An `.nzb` link serves the file's bytes, and nothing in their place.
impl ReleaseFetch for Bytes {
    const FILE: ReleaseFile = ReleaseFile::Nzb;

    fn redirected(_location: &str) -> Option<Self> {
        None
    }

    fn fetched(bytes: Bytes) -> Self {
        bytes
    }
}

fn is_magnet_with_exact_topic(uri: &str) -> bool {
    uri.starts_with(MAGNET_PREFIX)
        && url::Url::parse(uri).is_ok_and(|magnet| {
            magnet
                .query_pairs()
                .any(|(key, topic)| key == MAGNET_EXACT_TOPIC && !topic.is_empty())
        })
}

fn nzb_origin(url: &url::Url) -> String {
    // Either the path or the query may carry the indexer's API key.
    cider_common::redact::redact_url_to_origin(url.as_str())
}

// A redirect is followed only within the URL's origin (no host change, no https→http downgrade, no port shift); one off it fails the fetch unless the link serves something in the file's place ([`ReleaseFetch::redirected`]), which is returned undialled.
async fn fetch_release_file<S>(url: &url::Url, egress: EgressGuard) -> Result<S, SearchServiceError>
where
    S: ReleaseFetch,
{
    let file = S::FILE;
    // The URL is indexer-supplied and carries its apikey: a cross-origin hop
    // would replay the key to another endpoint (SSRF / credential leak).
    let client = cider_http::client::Builder::new()
        .with_redirect_policy(RedirectPolicy::SameOriginOnly)
        .with_egress_guard(egress)
        .build()
        .map_err(|err| SearchServiceError::Fetch(format!("http client build: {err}")))?;
    let response = client
        .get(url.clone())
        .send()
        .await
        // Drop the URL from the reqwest error before formatting: a release link
        // carries the indexer apikey, and reqwest's error Display embeds the
        // full URL — without this the credential would reach the grab-error log
        // / API envelope.
        .map_err(|err| match HttpError::from(err.without_url()) {
            HttpError::EgressRefused(refused) => {
                SearchServiceError::ReleaseEgressBlocked(refused.reason().to_owned())
            }
            other => SearchServiceError::Fetch(file.failure(url, &other.to_string())),
        })?;
    if !response.status().is_success() {
        // Prowlarr and Jackett answer the link of a magnet-only tracker's
        // release with a redirect to its magnet; the torrent client fetches
        // what it names.
        return response
            .headers()
            .get(LOCATION_HEADER)
            .filter(|_location| response.status().is_redirection())
            .and_then(|location| location.to_str().ok())
            .and_then(S::redirected)
            .ok_or_else(|| {
                let failure = file.status_failure(url, response.status());
                if names_a_gone_release(response.status().as_u16()) {
                    SearchServiceError::ReleaseGone(failure)
                } else {
                    SearchServiceError::Fetch(failure)
                }
            });
    }
    // Capture the declared content-type before the body reader consumes the
    // response — the message names it so the operator can tell an HTML challenge
    // page from a bencoded-error dict.
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bytes = read_body_capped(response)
        .await
        .map_err(|err| SearchServiceError::Fetch(file.failure(url, &err.to_string())))?;
    // A 200 does not prove the body is the file: a Cloudflare challenge, a
    // login or rate-limit page and a newznab error reply all answer 200, and
    // handed to a client verbatim fail there opaquely.
    file.refusal(url, &content_type, &bytes)
        .map_or_else(|| Ok(S::fetched(Bytes::from(bytes))), Err)
}

// A release's file link answered so says the copy is gone, not that the
// indexer failed.
fn names_a_gone_release(status: u16) -> bool {
    matches!(status, HTTP_NOT_FOUND | HTTP_GONE)
}

fn release_id(release: &Release) -> String {
    release_id_of_url(release.download_url.as_str())
}

// The one derivation both the search-result stamping and the grab-time expectation lookup key on, so a grab derives its key from the URL it will actually fetch rather than a client-echoed `release_id`.
fn release_id_of_url(download_url: &str) -> String {
    hex::lower(&Sha256::digest(download_url.as_bytes()))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::{BTreeSet, HashMap, HashSet};
    use std::error::Error;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use cider_common::error::CiderError;
    use cider_common::path::percent_decode;
    use cider_core::{
        ApiKeyCredential, Artist, DownloadClientAuthKind, DownloadClientKind, GrabStatus,
        GrabTargetKind, IndexerAuth, IndexerCategory, IndexerTimeout, Language, LanguageCode,
        MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseProtocol, ReleaseType,
        SoulseekMatch, TitledAlbum, TrackerKind,
    };
    use cider_download::{
        ClientEndpoint, CopyFault, DownloadClient, DownloadClientId, DownloadHandle,
        EnqueueRequest, FileSelection, FinishedOutput, NetworkSession, QueueItem, ReleaseUrl,
        ReleaseUrlKind, WantedFiles,
    };
    use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
    use cider_indexers::{IndexerError, IndexerId, Release, Session, TvSearch};
    use cider_storage::test_util::{self, Placement, TestStorage, seed_title, storage};
    use cider_storage::{
        DownloadClientUpdate, GrabTarget, GrabbedBy, IndexerRecord, IndexerSearchOutcome,
        IndexerUpdate, Judge, NewBlocklistEntry, NewDownloadClient, NewGrab, NewIndexer,
        ProbeReport, ProbeVerdict, Prober, SearchDial, SearchOutcomeKind, SourceCause, SourceNames,
        Storage,
    };
    use cider_test_support::mocks::{self, FeedItem};
    use jiff::Timestamp;
    use jiff::fmt::rfc2822;
    use jiff::tz::TimeZone;
    use url::{ParseError, Url};
    use wiremock::matchers::{
        body_partial_json, body_string_contains, header, method, path, path_regex, query_param,
    };
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use crate::{AdapterCache, Credit, SoulseekQuery, WantedTrack};

    use super::{
        AlbumRequest, CandidatesFor, ClientRouter as _, DialOutcome, DialledIndexer, DownloadError,
        EgressGuard, EgressPolicy, GrabAck, GrabRelease, IndexerFailureView, IndexerFailures,
        JudgedReleases, MediaTarget, NZB_NEEDS_USENET_CLIENT, QueueItemView, QueueStateView,
        ReleaseOrigin, ReleaseSearchView, RoutedClient, SearchService, SearchServiceError,
        SearchTarget, SourceCauseView, StoredClients, TrackRequest, UnmatchedReason, VerifyFor,
        resolve_queue_media,
    };
    use cider_storage::DownloadClientRecord;

    const BASTILLE_ITALIAN: &str =
        "Bastille Day - Il colpo del secolo (2016) WEBRip 1080p x264 EAC3 ITA-Lullozzo";
    // Music names the parser reads a language or the original marker in, or once did.
    const MUSIC_NAMES_WITH_LANGUAGE_WORDS: [&str; 5] = [
        "Little Feat - Chinese Work Songs [2000] [FLAC]",
        "Dread a Dub",
        "Enter Shikari - The Mindsweep (2015) [Japanese Edition]",
        "Orchestral Manoeuvres in the Dark - 1981 - Architecture and Morality {Virgin – CDID12} (1983 German Reissue) [FLAC]",
        "Blu - Album - 2021 - The Original Color Blue Demos",
    ];

    const ANIMALS_QUERY: &str = "Pink Floyd Animals";
    const PINK_FLOYD_QUERY: &str = "Pink Floyd";
    const QBIT_HASH: &str = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    const QBIT_ADD: &str = "/api/v2/torrents/add";
    const SLSKD_BATCHES: &str = "/api/v0/transfers/downloads/batches";
    const QUEUED_HASH: &str = "abc0abc0abc0abc0abc0abc0abc0abc0abc0abc0";
    // The info-hash one qBittorrent of two holds.
    const HELD_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    // The info-hash two qBittorrents report for two downloads.
    const SHARED_HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    // The key a Usenet indexer embeds in its NZB links, which no download client may ever receive.
    const INDEXER_KEY: &str = "indexer-secret-key-0123";
    const BROKEN_NZB: &[u8] =
        b"<nzb><file subject=\"&quot;02 - Track 2.flac&quot;\"><segments></segments>";

    // Every fixture points at a wiremock server on `127.0.0.1`, which the fail-closed default policy refuses.
    fn dialling_cache() -> crate::AdapterCache {
        crate::AdapterCache::with_policy(EgressPolicy::new(true))
    }

    #[test]
    fn a_partly_transferred_batch_reads_completed_so_the_reconciler_leaves_its_files() {
        assert_eq!(
            QueueStateView::Completed,
            QueueStateView::from(&cider_download::QueueState::PartiallyCompleted {
                failures: cider_download::TransferFailures::of([
                    cider_download::TransferOutcome::Transferred,
                    cider_download::TransferOutcome::Rejected,
                ])
                .expect("one refused file"),
            }),
            "a partly transferred batch reads completed, which the reconciler leaves alone",
        );
    }

    #[test]
    fn an_undelivered_batch_reads_errored_carrying_its_failure_counts() {
        let failures = cider_download::TransferFailures::of([
            cider_download::TransferOutcome::TimedOut,
            cider_download::TransferOutcome::Rejected,
        ])
        .expect("two failed files");
        assert_eq!(
            QueueStateView::Errored {
                reason: "no file transferred: 1 rejected by the peer, 1 timed out".to_owned(),
                cause: super::ErrorCause::Undelivered(failures),
            },
            QueueStateView::from(&cider_download::QueueState::Undelivered { failures }),
            "the reconciler retires it as errored and can see which files timed out",
        );
    }

    #[test]
    fn a_dead_post_reads_errored_on_the_wire_and_names_its_cause_to_the_reconciler() {
        let dead = QueueStateView::from(&cider_download::QueueState::DeadPost {
            reason: "Aborted".to_owned(),
        });
        assert_eq!(
            (
                QueueStateView::Errored {
                    reason: "Aborted".to_owned(),
                    cause: super::ErrorCause::DeadPost,
                },
                serde_json::json!({"kind": "errored", "reason": "Aborted"}),
            ),
            (dead.clone(), serde_json::to_value(dead).expect("json")),
        );
    }

    #[test]
    fn download_rejection_maps_to_unprocessable_with_the_reason() {
        // The rejection is a caller error; it must surface as a 422 carrying
        // the reason, not a bare 502 diagnosable only at debug level.
        let err = SearchServiceError::Download(DownloadError::Rejected {
            reason: "qBittorrent cannot download an NZB".to_owned(),
        });
        let cider: cider_common::error::CiderError = err.into();
        assert!(matches!(
            &cider,
            cider_common::error::CiderError::Unprocessable(msg)
                if msg.contains("qBittorrent cannot download an NZB")
        ));
    }

    #[test]
    fn a_refused_copy_maps_to_unprocessable_without_naming_a_client() {
        let err = SearchServiceError::Download(DownloadError::CopyRefused {
            reason: super::NO_EPISODE_FILE.to_owned(),
            fault: cider_download::CopyFault::Release,
        });
        let cider: cider_common::error::CiderError = err.into();
        assert!(
            matches!(
                &cider,
                cider_common::error::CiderError::Unprocessable(msg)
                    if msg == "the release's copy was refused: the release's file list names no episode the grab covers"
            ),
            "the push's own refusal reads as the copy's, not a client's: {cider:?}",
        );
    }

    #[test]
    fn parse_release_url_accepts_magnet_and_http_schemes() {
        assert!(super::parse_release_url("magnet:?xt=urn:btih:abc").is_ok());
        assert!(super::parse_release_url("http://tracker.example/dl/1.torrent").is_ok());
        assert!(super::parse_release_url("https://tracker.example/dl/1.torrent?apikey=k").is_ok());
    }

    #[test]
    fn parse_release_url_rejects_a_non_torrent_scheme() {
        // `ftp:`/`file:` parse as URLs but are not a fetchable `.torrent` target;
        // the enqueue path must reject them rather than attempt an outbound fetch.
        assert!(matches!(
            super::parse_release_url("ftp://evil.example/payload"),
            Err(super::SearchServiceError::Invalid(_))
        ));
        assert!(matches!(
            super::parse_release_url("file:///etc/passwd"),
            Err(super::SearchServiceError::Invalid(_))
        ));
    }

    // A malformed `.torrent` URL carrying an indexer apikey must not surface the
    // apikey in the parse error (rendered into the API envelope / grab-error log).
    #[test]
    fn parse_release_url_error_does_not_leak_the_apikey() {
        const SECRET_APIKEY: &str = "supersecretapikey";
        // A space in the host makes `Url::parse` fail while the apikey rides in
        // the query — the exact shape that would leak before redaction.
        let bad_url = format!("http://bad host/dl/file.torrent?apikey={SECRET_APIKEY}");
        let err = super::parse_release_url(&bad_url).expect_err("malformed url must fail to parse");
        assert!(
            !err.to_string().contains(SECRET_APIKEY),
            "the apikey must not appear in the parse error: {err}",
        );
    }

    // A link can carry the indexer's key in its path as well as its query, so a
    // refusal names what is wrong with the link, never the link.
    #[test]
    fn parse_release_url_never_echoes_a_link_it_refuses() {
        const PATH_KEY: &str = "pathsecretkey0123456789";
        let refusals = [
            (
                format!("http://idx.example:99999/getnzb/{PATH_KEY}/1.nzb"),
                "invalid request: release URL is not a valid URL: invalid port number",
            ),
            (
                format!("ftp://idx.example/getnzb/{PATH_KEY}/1.nzb"),
                "invalid request: release URL scheme `ftp` is not a magnet: URI, an http(s) \
                 .torrent or .nzb URL, or an slsk:// peer-folder URI",
            ),
        ];
        for (link, expected) in refusals {
            let err = super::parse_release_url(&link).expect_err("the link is refused");
            assert_eq!(expected, err.to_string(), "the refusal of {link}");
        }
    }

    #[test]
    fn an_indexer_build_error_keeps_its_cause_and_its_texts() {
        let err = SearchServiceError::IndexerBuild(IndexerError::AuthFailed {
            reason: "refused".to_owned(),
        });
        assert_eq!(
            "invalid request: indexer auth failed: refused",
            err.to_string(),
            "the build error renders behind the invalid-request prefix",
        );
        let cause = Error::source(&err).and_then(|source| source.downcast_ref::<IndexerError>());
        assert!(
            matches!(cause, Some(IndexerError::AuthFailed { reason }) if reason == "refused"),
            "the source is the indexer's own error, got {cause:?}",
        );
        assert!(
            matches!(
                CiderError::from(err),
                CiderError::BadRequest(body) if body == "indexer auth failed: refused"
            ),
            "the 400 body is the build error's own text",
        );
    }

    #[test]
    fn a_release_url_that_does_not_parse_keeps_the_parse_error_as_its_source() {
        let err = super::parse_release_url("http://idx.example:99999/1.nzb")
            .expect_err("the port is out of range");
        let source = Error::source(&err).and_then(|source| source.downcast_ref::<ParseError>());
        assert_eq!(
            Some(&ParseError::InvalidPort),
            source,
            "the refusal carries the URL parser's own error",
        );
        assert!(
            matches!(
                CiderError::from(err),
                CiderError::BadRequest(body)
                    if body == "release URL is not a valid URL: invalid port number"
            ),
            "the 400 body is unchanged",
        );
    }

    #[tokio::test]
    async fn a_grab_through_an_indexer_whose_url_does_not_parse_keeps_the_parse_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::None,
                ..test_util::new_indexer(
                    "rt",
                    TrackerKind::Rutracker,
                    "http://tracker.example:99999/forum/",
                    &[],
                )
            })
            .await
            .expect("create indexer");
        let release = super::parse_release_url("http://tracker.example/dl/1.torrent")
            .expect("an http .torrent URL parses");

        let err = super::resolve_release_content_for_indexer(
            &storage,
            Some("rt"),
            release,
            100,
            &EgressPolicy::new(true),
        )
        .await
        .expect_err("an indexer URL that does not parse builds no grabbable");

        let source = Error::source(&err).and_then(|source| source.downcast_ref::<ParseError>());
        assert_eq!(
            Some(&ParseError::InvalidPort),
            source,
            "the refusal carries the URL parser's own error",
        );
        assert_eq!(
            "invalid request: indexer URL: invalid port number",
            err.to_string(),
            "the refusal's text is unchanged",
        );
        assert!(
            matches!(
                CiderError::from(err),
                CiderError::BadRequest(body) if body == "indexer URL: invalid port number"
            ),
            "the 400 body is unchanged",
        );
        storage.close().await;
    }

    #[test]
    fn parse_release_url_accepts_slsk_and_preserves_the_peer_case() {
        // slsk://<pct-enc peer>/<pct-enc dir> classifies to PeerFolder with both
        // fields percent-decoded; the case-sensitive peer and the verbatim
        // (backslash) share path must survive.
        let release = super::parse_release_url("slsk://MixedCasePeer/Music%5CFLAC%5CAlbum")
            .expect("slsk:// must classify");
        assert!(
            matches!(
                &release,
                cider_download::ReleaseUrl::PeerFolder { peer, remote_dir }
                    if peer == "MixedCasePeer" && remote_dir == r"Music\FLAC\Album"
            ),
            "expected a decoded PeerFolder, got {release:?}",
        );
    }

    #[test]
    fn parse_release_url_rejects_a_malformed_slsk_uri() {
        for bad in [
            "slsk://peer-no-separator",
            "slsk:///dir-only",
            "slsk://peer/",
            "slsk://peer/dir%2",
        ] {
            assert!(
                matches!(
                    super::parse_release_url(bad),
                    Err(super::SearchServiceError::Invalid(_))
                ),
                "{bad} must be rejected",
            );
        }
    }

    #[test]
    fn parse_release_url_rejects_control_bytes_in_slsk_segments() {
        // A control byte in either decoded segment is refused at the seam
        // (log/terminal-injection + NUL-in-path hazard), whatever the escape.
        for bad in [
            "slsk://pe%00er/dir",
            "slsk://pe%0Aer/dir",
            "slsk://pe%1Ber/dir",
            "slsk://peer/di%00r",
            "slsk://peer/di%0Ar",
            "slsk://peer/di%1Br",
        ] {
            assert!(
                matches!(
                    super::parse_release_url(bad),
                    Err(super::SearchServiceError::Invalid(_))
                ),
                "{bad} must be rejected",
            );
        }
    }

    #[test]
    fn percent_decode_handles_escapes_literals_and_bad_input() {
        assert_eq!(Some("a/b".to_owned()), percent_decode("a%2Fb"));
        assert_eq!(Some(r"a\b".to_owned()), percent_decode("a%5Cb"));
        assert_eq!(Some("a b".to_owned()), percent_decode("a%20b"));
        // `+` is a literal in a path segment, never a space.
        assert_eq!(Some("a+b".to_owned()), percent_decode("a+b"));
        // Truncated and non-hex escapes fail closed.
        assert_eq!(None, percent_decode("a%2"));
        assert_eq!(None, percent_decode("a%2G"));
    }

    // The album matcher's pinned folder links: their grabs and blocklist rows
    // key on these release ids.
    #[test]
    fn a_folder_link_keeps_the_release_id_its_blocklist_rows_carry() {
        let ids: Vec<String> = [
            "slsk://Peer/Album",
            "slsk://MixedCase/Album%2F",
            "slsk://a%2Fb/Music%5CAlbum%5C",
            "slsk://ev%2Fil%3Fx%23y/Music%5C..",
            "slsk://%C3%9Cn%C3%AF/a.b",
            "slsk://Peer/D%C3%A9j%C3%A0%20Vu",
            "slsk://Peer/",
            "slsk://x.y/Album",
        ]
        .into_iter()
        .map(super::release_id_of_url)
        .collect();
        assert_eq!(
            vec![
                "32c0d664221761674a1cb0384476a27af4d16c0f841eedb736511d017d4f61ec",
                "15549ef3b617eaa68c2df627105cb3e1fbb5dabb2260c5226d24bc8ebfceb255",
                "ff42af09e4446c6fe543cc125c86c256726e721efc48f6bbb7da5d15efc15f18",
                "5282ba13dda87122b1721bb8f3892cfaf57c1142e9ba1abf7f963cd434e81b66",
                "acabe5cd60a611fa207ecee66a35d2012e561275e8ba83c4d5921186786c8bc1",
                "1e5f027afdaa7bc70f2ab91f461f0308116640073bc8a5f456381b1b8fb67b50",
                "875a5a5c5ea7b29cf5b4af41bf1b648c732ddcee268045526413b45e30b2a384",
                "fa9086b0617512b0a82405287d414750a57c9218855711c9578c328ae446d866",
            ],
            ids,
        );
    }

    fn some_album() -> SoulseekQuery {
        SoulseekQuery::of("some", "album")
    }

    fn someone() -> Credit {
        credited("some")
    }

    fn credited(name: &str) -> Credit {
        Credit::of(&Artist {
            id: 1,
            mb_id: None,
            name: name.to_owned(),
            sort_name: name.to_owned(),
            country: None,
            genres: Vec::new(),
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: Timestamp::UNIX_EPOCH,
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        })
    }

    fn profile() -> QualityProfile {
        test_util::quality_profile(
            "all",
            MediaType::Movies,
            &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
            QualityTier::WebDl1080p,
        )
    }

    // A newznab mock returning a kept HD release alongside an unparseable one, so a diagnosed search can be asserted to keep the good release and report the unparseable one as "seen but unmatched".
    async fn newznab_mixed_mock() -> MockServer {
        let server = MockServer::start().await;
        let body = mocks::feed(&[
            FeedItem {
                length: 1000,
                seeders: Some(42),
                ..mocks::torznab_item(
                    "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
                    "magnet:?xt=urn:btih:good",
                    2040,
                )
            },
            FeedItem {
                length: 2000,
                seeders: Some(7),
                ..mocks::torznab_item(
                    "untitled bootleg no quality tokens",
                    "magnet:?xt=urn:btih:bad",
                    2040,
                )
            },
        ]);
        mocks::mount_search(&server, None, &body, None).await;
        server
    }

    #[tokio::test]
    async fn diagnosed_search_keeps_hd_and_reports_the_unparseable_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_mixed_mock().await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Torznab,
                &format!("{}/api", server.uri()),
                &[2040],
            ))
            .await
            .expect("create indexer");
        let service = SearchService::new(&storage, dialling_cache());

        let found = service
            .search_targeted_diagnosed(
                "the matrix",
                &BTreeSet::from([IndexerCategory::MoviesHD]),
                &[],
                profile(),
                SearchTarget::free_text(),
            )
            .await
            .expect("diagnosed search");

        // The HD release is the grab candidate; the unparseable one is surfaced
        // as unmatched rather than silently dropped.
        assert_eq!(1, found.kept.len(), "only the HD release is a candidate");
        assert_eq!(
            "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
            found.kept[0].title
        );
        assert_eq!(
            1,
            found.unmatched.len(),
            "the unparseable release is reported"
        );
        assert_eq!(
            "untitled bootleg no quality tokens",
            found.unmatched[0].title
        );
        assert_eq!(UnmatchedReason::Unparsed, found.unmatched[0].reason);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_language_release_is_dropped_and_reported_unmatched() {
        const ENGLISH_RELEASE: &str = "Bastille.Day.2016.ENG.1080p.WEBRip.x264-GRP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_titles_mock(&[BASTILLE_ITALIAN, ENGLISH_RELEASE], 2040).await;
        create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;

        let found = SearchService::new(&storage, dialling_cache())
            .search_targeted_diagnosed(
                "bastille day",
                &BTreeSet::from([IndexerCategory::MoviesHD]),
                &[],
                english_profile(),
                SearchTarget::for_library(["Bastille Day".to_owned()])
                    .with_original_language(LanguageCode::parse("en")),
            )
            .await
            .expect("diagnosed search");

        assert_eq!(
            vec![ENGLISH_RELEASE],
            found
                .kept
                .iter()
                .map(|r| r.title.as_str())
                .collect::<Vec<_>>(),
            "only the English release stays a candidate",
        );
        assert_eq!(
            vec![(BASTILLE_ITALIAN, UnmatchedReason::WrongLanguage)],
            found
                .unmatched
                .iter()
                .map(|r| (r.title.as_str(), r.reason))
                .collect::<Vec<_>>(),
            "the Italian-only release is reported as wrong_language",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_disc_image_or_3d_copy_is_dropped_and_reported_while_a_remux_stays() {
        const DISC_IMAGE: &str = "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BD25.3D.Blu-ray.Re-Encoded.MVC.DTS-HD.MA.5.1-LEGiON-Rakuvfinhel";
        const REMUX: &str =
            "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BluRay.remux.AVC.TrueHD.7.1-GRP";
        const ENCODE: &str =
            "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BluRay.x264-SPARKS";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_titles_mock(&[DISC_IMAGE, REMUX, ENCODE], 2040).await;
        create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;
        let blu_ray = QualityProfile {
            allowed: BTreeSet::from([QualityTier::BluRay1080p]),
            preferred_order: vec![QualityTier::BluRay1080p],
            cutoff: QualityTier::BluRay1080p,
            ..profile()
        };

        let found = SearchService::new(&storage, dialling_cache())
            .search_targeted_diagnosed(
                "fantastic beasts and where to find them",
                &BTreeSet::from([IndexerCategory::MoviesHD]),
                &[],
                blu_ray,
                SearchTarget::for_library(["Fantastic Beasts and Where to Find Them".to_owned()]),
            )
            .await
            .expect("diagnosed search");

        let mut kept: Vec<&str> = found.kept.iter().map(|r| r.title.as_str()).collect();
        kept.sort_unstable();
        assert_eq!(
            vec![REMUX, ENCODE],
            kept,
            "the remux and the encode stay candidates"
        );
        assert_eq!(
            vec![(DISC_IMAGE, UnmatchedReason::DiscImageOr3d)],
            found
                .unmatched
                .iter()
                .map(|r| (r.title.as_str(), r.reason))
                .collect::<Vec<_>>(),
            "the disc image is reported as disc_image_or_3d",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_target_carries_its_original_language_into_scoring() {
        // A Korean-original title admits its KOREAN release under an English
        // profile; with the original unknown the same release is refused.
        const KOREAN: &str = "Parasite.2019.KOREAN.1080p.WEB-DL.x264-GRP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_titles_mock(&[KOREAN], 2040).await;
        create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;
        let service = SearchService::new(&storage, dialling_cache());
        let kept_for = |original: Option<&str>| {
            let target = SearchTarget::for_library(["Parasite".to_owned()])
                .with_original_language(original.and_then(LanguageCode::parse));
            let service = &service;
            async move {
                service
                    .search_targeted_diagnosed(
                        "parasite",
                        &BTreeSet::from([IndexerCategory::MoviesHD]),
                        &[],
                        english_profile(),
                        target,
                    )
                    .await
                    .expect("diagnosed search")
                    .kept
                    .len()
            }
        };

        assert_eq!(
            1,
            kept_for(Some("ko")).await,
            "a Korean original keeps its KOREAN release"
        );
        assert_eq!(0, kept_for(None).await, "an unknown original refuses it");
        storage.close().await;
    }

    #[tokio::test]
    async fn free_text_search_keeps_every_language() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_titles_mock(&[BASTILLE_ITALIAN], 2040).await;
        create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;

        let results = SearchService::new(&storage, dialling_cache())
            .search(
                "bastille day",
                &BTreeSet::new(),
                &[],
                super::default_profile(),
            )
            .await
            .expect("search")
            .releases;

        assert_eq!(
            vec![BASTILLE_ITALIAN],
            results.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
            "the free-text search ranks the Italian-only release",
        );
        assert_eq!(
            Some(&0),
            results[0].score.components.get("language"),
            "the free-text profile never fires the language cliff",
        );
        assert!(
            0 < results[0].score.total,
            "the free-text profile keeps the Italian-only release a candidate",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_under_the_music_profile_keeps_names_that_read_like_languages() {
        // Music is safe because its profiles are `any`; three of
        // these names do read a language or the original marker.
        const SEEDED_MUSIC_PROFILE: i64 = 3;
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_titles_mock(&MUSIC_NAMES_WITH_LANGUAGE_WORDS, 3040).await;
        create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 3040).await;
        let music = storage
            .quality_profiles()
            .by_id(SEEDED_MUSIC_PROFILE)
            .await
            .expect("profile read")
            .expect("the seeded music profile")
            .profile;
        assert_eq!(
            ProfileLanguage::Any,
            music.language,
            "the seeded music profile admits any language",
        );

        let found = SearchService::new(&storage, dialling_cache())
            .search_targeted_diagnosed(
                "music",
                &BTreeSet::from([IndexerCategory::MusicLossless]),
                &[],
                music,
                SearchTarget::free_text(),
            )
            .await
            .expect("diagnosed search");

        let kept: BTreeSet<&str> = found.kept.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            BTreeSet::from(MUSIC_NAMES_WITH_LANGUAGE_WORDS),
            kept,
            "every music name stays a candidate",
        );
        assert!(
            found.unmatched.is_empty(),
            "no music name is reported unmatched",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_codec_less_music_release_shows_the_tier_its_lossless_category_scored_it_on() {
        const SEEDED_MUSIC_PROFILE: i64 = 3;
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_titles_mock(&["Nine Inch Nails - Ghosts I-IV (2008)"], 3040).await;
        create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 3040).await;
        let music = storage
            .quality_profiles()
            .by_id(SEEDED_MUSIC_PROFILE)
            .await
            .expect("profile read")
            .expect("the seeded music profile")
            .profile;

        let found = SearchService::new(&storage, dialling_cache())
            .search_targeted_diagnosed(
                "music",
                &BTreeSet::from([IndexerCategory::MusicLossless]),
                &[],
                music,
                SearchTarget::free_text(),
            )
            .await
            .expect("diagnosed search");

        assert_eq!(
            vec!["Flac"],
            found
                .kept
                .iter()
                .map(|release| release.quality.as_str())
                .collect::<Vec<_>>(),
            "the picker names the tier the release was ranked on, never Unknown",
        );
        storage.close().await;
    }

    fn english_profile() -> QualityProfile {
        QualityProfile {
            language: ProfileLanguage::Only(Language::English),
            ..profile()
        }
    }

    async fn newznab_titles_mock(titles: &[&str], category: u16) -> MockServer {
        let server = MockServer::start().await;
        let links: Vec<String> = (0..titles.len())
            .map(|index| format!("magnet:?xt=urn:btih:{index:040x}"))
            .collect();
        let items: Vec<FeedItem<'_>> = titles
            .iter()
            .zip(&links)
            .map(|(title, link)| FeedItem {
                length: 1000,
                seeders: Some(42),
                ..mocks::torznab_item(title, link, category)
            })
            .collect();
        mocks::mount_search(&server, None, &mocks::feed(&items), None).await;
        server
    }

    #[tokio::test]
    async fn search_fans_out_and_returns_ranked_with_breakdown() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_search_mock(None).await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Torznab,
                &format!("{}/api", server.uri()),
                &[2040],
            ))
            .await
            .expect("create indexer");

        let service = SearchService::new(&storage, dialling_cache());
        let results = service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search")
            .releases;
        assert_eq!(1, results.len());
        let release = &results[0];
        assert_eq!("The.Matrix.1999.1080p.WEB-DL-FLUX", release.title);
        assert!(!release.release_id.is_empty());
        assert!(release.score.components.contains_key("tier"));
        assert!(release.indexers.contains(&"primary".to_owned()));
        storage.close().await;
    }

    async fn one_matrix_release(
        link: &str,
        published: Timestamp,
        seeders: Option<u32>,
    ) -> MockServer {
        let seeders = seeders.map_or_else(String::new, |count| {
            format!(r#"<torznab:attr name="seeders" value="{count}"/>"#)
        });
        let body = format!(
            r#"<?xml version="1.0"?><rss><channel><item>
                <title>The.Matrix.1999.1080p.WEB-DL.x264-FLUX</title>
                <enclosure url="{link}" length="1000"/>
                <pubDate>{}</pubDate>
                {seeders}
                <torznab:attr name="category" value="2040"/>
            </item></channel></rss>"#,
            rfc2822::to_string(&published.to_zoned(TimeZone::UTC)).expect("an rfc 2822 date"),
        );
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        server
    }

    // A torznab indexer `torrents` and a newznab indexer `usenet` each offering one copy of a release, scoring equal; returns the servers and the `.nzb` link.
    async fn a_torrent_and_a_usenet_copy(storage: &Storage) -> (MockServer, MockServer, String) {
        let torrents = one_matrix_release(
            "magnet:?xt=urn:btih:matrixcopy",
            Timestamp::now(),
            Some(150),
        )
        .await;
        create_indexer_of_kind(
            storage,
            "torrents",
            TrackerKind::Torznab,
            format!("{}/api", torrents.uri()),
        )
        .await;
        let usenet = MockServer::start().await;
        let nzb = format!("{}/getnzb/1.nzb", usenet.uri());
        let feed = one_matrix_release(
            &nzb,
            Timestamp::from_second(1_700_000_000).expect("valid timestamp"),
            None,
        )
        .await;
        create_indexer_of_kind(
            storage,
            "usenet",
            TrackerKind::Newznab,
            format!("{}/api", feed.uri()),
        )
        .await;
        (torrents, feed, nzb)
    }

    fn targets(views: &[super::ReleaseView]) -> Vec<(String, Vec<String>)> {
        views
            .iter()
            .map(|view| (view.download_url.clone(), view.indexers.clone()))
            .collect()
    }

    #[tokio::test]
    async fn both_copies_of_a_release_stay_candidates() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_torrents, _usenet, nzb) = a_torrent_and_a_usenet_copy(&storage).await;
        let service = SearchService::new(&storage, dialling_cache());

        let kept = service
            .search_targeted_diagnosed(
                "the matrix",
                &BTreeSet::from([IndexerCategory::MoviesHD]),
                &[],
                profile(),
                SearchTarget::for_library(["The Matrix".to_owned()]),
            )
            .await
            .expect("search")
            .kept;

        assert_eq!(
            vec![
                (nzb, vec!["usenet".to_owned()]),
                (
                    "magnet:?xt=urn:btih:matrixcopy".to_owned(),
                    vec!["torrents".to_owned()],
                ),
            ],
            targets(&kept),
            "the torrent and the Usenet copy both stay candidates, the Usenet copy first",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn free_text_search_orders_the_same_way() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_torrents, _usenet, nzb) = a_torrent_and_a_usenet_copy(&storage).await;
        let service = SearchService::new(&storage, dialling_cache());

        let results = service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search")
            .releases;

        assert_eq!(
            vec![
                (nzb, vec!["usenet".to_owned()]),
                (
                    "magnet:?xt=urn:btih:matrixcopy".to_owned(),
                    vec!["torrents".to_owned()],
                ),
            ],
            targets(&results),
            "a free-text search lists the Usenet copy first on a tie too",
        );
        storage.close().await;
    }

    // Different download URLs derive different `release_id`s, so a blocklist entry can flag exactly one of them.
    async fn newznab_two_release_mock() -> MockServer {
        let server = MockServer::start().await;
        let body = mocks::feed(&[
            FeedItem {
                length: 1000,
                seeders: Some(42),
                ..mocks::torznab_item(
                    "The.Matrix.1999.1080p.WEB-DL-FLUX",
                    "magnet:?xt=urn:btih:aaaa",
                    2040,
                )
            },
            FeedItem {
                length: 900,
                seeders: Some(20),
                ..mocks::torznab_item(
                    "The.Matrix.1999.720p.WEB-DL-FLUX",
                    "magnet:?xt=urn:btih:bbbb",
                    2040,
                )
            },
        ]);
        mocks::mount_search(&server, None, &body, None).await;
        server
    }

    #[tokio::test]
    async fn search_flags_only_the_blocklisted_release() {
        const BLOCKLISTED_TITLE: &str = "The.Matrix.1999.720p.WEB-DL-FLUX";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_two_release_mock().await;
        create_indexer(&storage, "primary", format!("{}/api", server.uri())).await;
        let service = SearchService::new(&storage, dialling_cache());

        // First pass, empty blocklist: nothing is flagged, and we learn the
        // release's content-derived id to blocklist by.
        let clean = service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search")
            .releases;
        assert_eq!(2, clean.len());
        assert!(
            clean.iter().all(|release| !release.blocklisted),
            "nothing is flagged before any release is blocklisted",
        );
        let target = clean
            .iter()
            .find(|release| release.title == BLOCKLISTED_TITLE)
            .expect("the 720p release is present");
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: target.release_id.clone(),
                title: Some(target.title.clone()),
                target: None,
                reason: "retired by the reconciler".to_owned(),
                indexer: None,
                blocklisted_at: 1,
            })
            .await
            .expect("blocklist insert");

        // Second pass: exactly the blocklisted release carries the flag, the
        // other stays clean, and the candidate set is unchanged — the flag is
        // display-only, it never filters or re-sorts.
        let flagged = service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search")
            .releases;
        assert_eq!(
            2,
            flagged.len(),
            "the blocklisted release is flagged, not filtered out",
        );
        for release in &flagged {
            assert_eq!(
                release.title == BLOCKLISTED_TITLE,
                release.blocklisted,
                "only the blocklisted release is flagged: {}",
                release.title,
            );
        }
        storage.close().await;
    }

    // A newznab search mock that returns one HD-movie release, with a call expectation the caller pins (`Some(n)` → exactly `n`).
    async fn newznab_search_mock(expect: Option<u64>) -> MockServer {
        let server = MockServer::start().await;
        let body = mocks::feed(&[FeedItem {
            length: 1000,
            seeders: Some(42),
            ..mocks::torznab_item(
                "The.Matrix.1999.1080p.WEB-DL-FLUX",
                "magnet:?xt=urn:btih:deadbeef",
                2040,
            )
        }]);
        let mut mock = Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body));
        if let Some(times) = expect {
            mock = mock.expect(times);
        }
        mock.mount(&server).await;
        server
    }

    async fn create_indexer(storage: &Storage, name: &str, url: String) -> i64 {
        create_indexer_in(storage, name, url, 2040).await
    }

    async fn create_indexer_in(storage: &Storage, name: &str, url: String, category: u16) -> i64 {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Torznab,
                &url,
                &[category],
            ))
            .await
            .expect("create indexer")
            .id
    }

    async fn mark_unhealthy(storage: &Storage, id: i64) {
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: id,
                probed_at: 1,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_secs(1),
                verdict: ProbeVerdict::Failed {
                    cause: SourceCause::Unreachable,
                    reason: "connection refused".to_owned(),
                },
            })
            .await
            .expect("a failed probe");
    }

    fn dial_of(indexer_id: i64, kind: SearchOutcomeKind, wait: Option<Duration>) -> SearchDial {
        SearchDial {
            outcome: IndexerSearchOutcome {
                indexer_id,
                kind,
                cache: None,
                duration: Duration::from_secs(28),
            },
            reason: format!("indexer said {}", kind.as_str()),
            retry_after: wait,
        }
    }

    async fn throttle(storage: &Storage, id: i64, since: i64, until: i64) {
        let wait = Duration::from_secs(u64::try_from(until - since).expect("a wait"));
        storage
            .sit_outs()
            .note_search(
                since,
                &[dial_of(id, SearchOutcomeKind::RateLimited, Some(wait))],
            )
            .await
            .expect("throttle");
    }

    #[tokio::test]
    async fn default_search_skips_stored_unhealthy_but_queries_healthy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // The unhealthy indexer's endpoint must receive zero requests.
        let dead = newznab_search_mock(Some(0)).await;
        let healthy = newznab_search_mock(Some(1)).await;
        let dead_id = create_indexer(&storage, "dead", format!("{}/api", dead.uri())).await;
        mark_unhealthy(&storage, dead_id).await;
        create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;

        let results = SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search")
            .releases;

        // Only the healthy indexer contributed; the dead one was never queried.
        assert_eq!(1, results.len());
        assert_eq!(vec!["healthy".to_owned()], results[0].indexers);
        dead.verify().await;
        healthy.verify().await;
        storage.close().await;
    }

    // A stored session that no longer reads is that indexer's own unusable
    // row: the fan-out skips it like an unbuildable one and keeps the others.
    #[tokio::test]
    async fn an_indexer_whose_stored_session_cannot_be_read_is_skipped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let broken = newznab_search_mock(Some(0)).await;
        let healthy = newznab_search_mock(Some(1)).await;
        let broken_id = create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;
        storage
            .tracker_sessions()
            .upsert(broken_id, b"not a session", None, 100)
            .await
            .expect("store an unreadable session");
        create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;

        let results = SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("the search succeeds without the broken indexer")
            .releases;

        assert_eq!(
            vec![vec!["healthy".to_owned()]],
            results
                .iter()
                .map(|release| release.indexers.clone())
                .collect::<Vec<_>>(),
        );
        broken.verify().await;
        healthy.verify().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn an_indexer_that_timed_out_three_searches_in_a_row_sits_out_the_default_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let slow = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(3)))
            .mount(&slow)
            .await;
        let healthy = newznab_search_mock(Some(2)).await;
        let slow_id = create_indexer(&storage, "slow", format!("{}/api", slow.uri())).await;
        sqlx::query("UPDATE indexers SET timeout_secs = 1 WHERE id = ?1")
            .bind(slow_id)
            .execute(storage.pool().write())
            .await
            .expect("give the slow indexer a 1 s request timeout");
        create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
        let now = Timestamp::now().as_second();
        for searched_at in [now - 200, now - 100] {
            storage
                .sit_outs()
                .note_search(
                    searched_at,
                    &[dial_of(slow_id, SearchOutcomeKind::TimedOut, None)],
                )
                .await
                .expect("record a timed-out search");
        }
        let (hook, cache, dispatcher) = failure_hook().await;
        let service = SearchService::new(&storage, cache);

        service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("the third search");
        let dialled_by_three = slow.received_requests().await.expect("recording").len();
        let fourth = service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("the fourth search")
            .releases;

        assert_eq!(
            (vec![vec!["healthy".to_owned()]], dialled_by_three),
            (
                fourth
                    .into_iter()
                    .map(|release| release.indexers)
                    .collect::<Vec<_>>(),
                slow.received_requests().await.expect("recording").len()
            ),
            "after its third timeout in a row the slow indexer is not dialled",
        );
        drop(service);
        assert_eq!(
            vec!["indexer/slow".to_owned()],
            failures_published(&hook, dispatcher).await,
            "the third timeout publishes the failure once",
        );
        healthy.verify().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn unbuildable_indexer_row_is_skipped_not_search_aborting() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let healthy = newznab_search_mock(Some(1)).await;
        // A row no adapter can build — created straight through the repo, since
        // the API write boundary would reject its URL.
        storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::None,
                ..test_util::new_indexer("leftover", TrackerKind::Torznab, "not a url", &[2040])
            })
            .await
            .expect("create leftover row");
        create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;

        let results = SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("an unbuildable row must not abort the search")
            .releases;

        assert_eq!(1, results.len());
        assert_eq!(vec!["healthy".to_owned()], results[0].indexers);
        healthy.verify().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stored_indexer_of_an_unknown_kind_fails_the_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "INSERT INTO indexers (name, kind, url, auth_kind, auth_secret_enc, categories, \
             enabled, priority, timeout_secs, created_at) \
             VALUES ('leftover', 'cardigann', 'https://indexer.example/api', 'none', NULL, \
             '[\"2040\"]', 1, 0, NULL, 1)",
        )
        .execute(storage.pool().write())
        .await
        .expect("the row holds a leftover kind");

        let searched = SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await;

        assert!(
            matches!(
                searched,
                Err(SearchServiceError::Storage(
                    cider_storage::StorageError::MalformedData(_)
                ))
            ),
            "{:?}",
            searched.err()
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn explicitly_named_unhealthy_indexer_is_still_queried() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Named explicitly, the unhealthy indexer MUST be tried (a manual search
        // can revive it — the re-probe then flips its health back).
        let dead = newznab_search_mock(Some(1)).await;
        let dead_id = create_indexer(&storage, "dead", format!("{}/api", dead.uri())).await;
        mark_unhealthy(&storage, dead_id).await;

        let results = SearchService::new(&storage, dialling_cache())
            .search(
                "the matrix",
                &BTreeSet::new(),
                &["dead".to_owned()],
                profile(),
            )
            .await
            .expect("search")
            .releases;

        assert_eq!(1, results.len());
        dead.verify().await;
        storage.close().await;
    }

    async fn rate_limiting(retry_after: Option<&str>) -> MockServer {
        let answer = retry_after.map_or_else(
            || ResponseTemplate::new(429),
            |wait| ResponseTemplate::new(429).insert_header("Retry-After", wait),
        );
        answering_mock(answer).await
    }

    async fn stored_indexer(storage: &Storage, id: i64) -> IndexerRecord {
        storage
            .indexers()
            .by_id(id)
            .await
            .expect("read indexer")
            .expect("indexer row")
    }

    #[tokio::test]
    async fn a_rate_limited_indexer_is_neither_stored_unhealthy_nor_announced() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let limited = rate_limiting(None).await;
        let id = create_indexer(&storage, "limited", format!("{}/api", limited.uri())).await;
        let (hook, cache, dispatcher) = failure_hook().await;
        let service = SearchService::new(&storage, cache);

        service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search");
        drop(service);

        let record = stored_indexer(&storage, id).await;
        assert_eq!(
            Some(SourceCause::RateLimited),
            record.sit_out.map(|run| run.cause()),
            "a rate limit sits the indexer out as a rate limit",
        );
        assert!(
            failures_published(&hook, dispatcher).await.is_empty(),
            "a rate limit publishes no indexer failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_rate_limit_throttles_the_indexer_for_the_wait_its_site_named() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let limited = rate_limiting(Some("600")).await;
        let id = create_indexer(&storage, "limited", format!("{}/api", limited.uri())).await;
        let service = SearchService::new(&storage, dialling_cache());

        let before = Timestamp::now().as_second();
        service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("first search");
        let after = Timestamp::now().as_second();
        let dialled = limited.received_requests().await.expect("recording").len();
        service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("second search");

        assert_eq!(1, dialled, "the 429 is asked once");
        assert_eq!(
            dialled,
            limited.received_requests().await.expect("recording").len(),
            "the throttle keeps the indexer out of the next default fan-out",
        );
        let throttle = stored_indexer(&storage, id)
            .await
            .sit_out
            .expect("the rate limit starts a run");
        assert!(
            (before..=after).contains(&throttle.since())
                && (before + 600..=after + 600).contains(&throttle.until()),
            "the run starts at the search and lasts the site's wait: {throttle:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_throttled_indexer_is_dialled_again_once_its_wait_is_over_and_an_answer_ends_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_search_mock(Some(1)).await;
        let id = create_indexer(&storage, "slowed", format!("{}/api", server.uri())).await;
        let now = Timestamp::now().as_second();
        throttle(&storage, id, now - 3_600, now - 1).await;

        let results = SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search")
            .releases;

        assert_eq!(1, results.len(), "the default fan-out dials it again");
        assert_eq!(
            None,
            stored_indexer(&storage, id).await.sit_out,
            "its answer ends the run",
        );
        server.verify().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_throttle_holding_still_leaves_the_indexer_to_an_explicit_search_only() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_search_mock(Some(1)).await;
        let id = create_indexer(&storage, "slowed", format!("{}/api", server.uri())).await;
        let now = Timestamp::now().as_second();
        throttle(&storage, id, now, now + 3_600).await;
        let service = SearchService::new(&storage, dialling_cache());

        let default = service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("default search")
            .releases;
        let named = service
            .search(
                "the matrix",
                &BTreeSet::new(),
                &["slowed".to_owned()],
                profile(),
            )
            .await
            .expect("named search")
            .releases;

        assert_eq!((0, 1), (default.len(), named.len()));
        server.verify().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn each_rate_limit_of_a_run_without_a_wait_backs_off_longer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let limited = rate_limiting(None).await;
        let id = create_indexer(&storage, "limited", format!("{}/api", limited.uri())).await;
        let service = SearchService::new(&storage, dialling_cache());
        let mut runs = Vec::new();
        for _ in 0..3 {
            let before = Timestamp::now().as_second();
            service
                .search("the matrix", &BTreeSet::new(), &[], profile())
                .await
                .expect("search");
            let run = stored_indexer(&storage, id)
                .await
                .sit_out
                .expect("throttled");
            runs.push((run.since(), run.until() - before));
            // Its wait passes, so the next default search dials it again.
            sqlx::query("UPDATE indexers SET sit_out_until = sit_out_since WHERE id = ?1")
                .bind(id)
                .execute(storage.pool().write())
                .await
                .expect("the wait passes");
        }

        let start = runs[0].0;
        assert!(
            runs.iter().all(|(since, _)| *since == start),
            "one run keeps its start: {runs:?}"
        );
        let waits: Vec<i64> = runs.iter().map(|(_, wait)| *wait).collect();
        assert!(
            (120..=121).contains(&waits[0])
                && (240..=241).contains(&waits[1])
                && (480..=481).contains(&waits[2]),
            "2, 4 then 8 minutes: {waits:?}",
        );
        storage.close().await;
    }

    async fn failure_hook() -> (MockServer, crate::AdapterCache, tokio::task::JoinHandle<()>) {
        let hook = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&hook)
            .await;
        let subscriber = Subscriber::new(
            "ops",
            SafeWebhookUrl::from_url_trusted(
                Url::parse(&format!("{}/hook", hook.uri())).expect("the hook url parses"),
            ),
            None,
            vec!["cider.indexer.*".to_owned()],
        );
        let (bus, dispatcher) = EventBus::start(BusConfig::default(), vec![subscriber])
            .expect("the webhook bus starts");
        (
            hook,
            crate::AdapterCache::new(EgressPolicy::new(true), Arc::new(bus)),
            dispatcher,
        )
    }

    // The subjects of the indexer failures `hook` received, once every handle of
    // its bus is dropped.
    async fn failures_published(
        hook: &MockServer,
        dispatcher: tokio::task::JoinHandle<()>,
    ) -> Vec<String> {
        dispatcher.await.expect("the bus delivers its events");
        hook.received_requests()
            .await
            .expect("recording")
            .iter()
            .map(|request| {
                let event: serde_json::Value =
                    serde_json::from_slice(&request.body).expect("a CloudEvent body");
                assert_eq!(
                    "cider.indexer.failed.v1", event["type"],
                    "an indexer failure"
                );
                event["subject"].as_str().expect("a subject").to_owned()
            })
            .collect()
    }

    const ERROR_REPLY_REASON: &str =
        "indexer error: the indexer answered error 100: Incorrect user credentials";

    fn failure(indexer: &str, reason: &str) -> IndexerFailureView {
        IndexerFailureView {
            indexer: indexer.to_owned(),
            reason: reason.to_owned(),
        }
    }

    #[tokio::test]
    async fn a_search_names_the_indexer_that_failed_beside_the_releases_of_the_others() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let healthy = newznab_search_mock(Some(1)).await;
        let broken = mocks::newznab_error_mock().await;
        create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
        create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;

        let found = SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("a failing indexer does not fail the search");

        assert_eq!(
            (
                vec!["The.Matrix.1999.1080p.WEB-DL-FLUX"],
                vec![failure("broken", ERROR_REPLY_REASON)],
            ),
            (
                found
                    .releases
                    .iter()
                    .map(|release| release.title.as_str())
                    .collect::<Vec<_>>(),
                found.failures,
            ),
            "the healthy indexer's release is listed and the broken indexer is named with its reason",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_records_each_dialled_indexers_outcome() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let healthy = newznab_search_mock(Some(1)).await;
        let broken = mocks::newznab_error_mock().await;
        create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
        create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;

        SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("a failing indexer does not fail the search");
        let recorded: Vec<(String, String)> = sqlx::query_as(
            "SELECT i.name, o.outcome FROM indexer_search_outcome o
               JOIN indexers i ON i.id = o.indexer_id ORDER BY i.name",
        )
        .fetch_all(storage.pool().read())
        .await
        .expect("the indexer search outcomes read");

        assert_eq!(
            vec![
                ("broken".to_owned(), "failed".to_owned()),
                ("healthy".to_owned(), "answered".to_owned()),
            ],
            recorded,
            "one outcome is stored per indexer the search dialled",
        );
        storage.close().await;
    }

    async fn answering_mock(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    async fn recorded_outcomes(storage: &Storage) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as(
            "SELECT i.name, o.outcome, o.cache FROM indexer_search_outcome o
               JOIN indexers i ON i.id = o.indexer_id ORDER BY i.name, o.id",
        )
        .fetch_all(storage.pool().read())
        .await
        .expect("the indexer search outcomes read")
    }

    #[tokio::test]
    async fn a_search_records_why_each_failed_indexer_failed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut servers = Vec::new();
        for (name, response) in [
            ("auth", ResponseTemplate::new(401)),
            (
                "challenged",
                ResponseTemplate::new(403).insert_header("cf-mitigated", "challenge"),
            ),
            ("limited", ResponseTemplate::new(429)),
            (
                "malformed",
                ResponseTemplate::new(200).set_body_string("<rss><item></wrong></rss>"),
            ),
            (
                "other",
                ResponseTemplate::new(200).set_body_string(
                    r#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#,
                ),
            ),
            ("unreachable", ResponseTemplate::new(500)),
        ] {
            servers.push((name, answering_mock(response).await));
        }
        for (name, server) in &servers {
            create_indexer(&storage, name, format!("{}/api", server.uri())).await;
        }

        SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("failing indexers do not fail the search");

        let failed = |name: &str, outcome: &str| (name.to_owned(), outcome.to_owned(), None);
        assert_eq!(
            vec![
                failed("auth", "auth_refused"),
                failed("challenged", "challenged"),
                failed("limited", "rate_limited"),
                failed("malformed", "malformed"),
                failed("other", "failed"),
                failed("unreachable", "unreachable"),
            ],
            recorded_outcomes(&storage).await,
            "each failed search is recorded with why it failed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_answer_a_cache_served_is_recorded_as_a_cache_hit() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/q.php"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("cf-cache-status", "HIT")
                    .set_body_string("[]"),
            )
            .mount(&server)
            .await;
        storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::None,
                ..test_util::new_indexer(
                    "The Pirate Bay",
                    TrackerKind::ThePirateBay,
                    &format!("{}/", server.uri()),
                    &[2040],
                )
            })
            .await
            .expect("create the tracker");

        SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search");

        assert_eq!(
            vec![(
                "The Pirate Bay".to_owned(),
                "answered".to_owned(),
                Some("hit".to_owned())
            )],
            recorded_outcomes(&storage).await,
            "the answer is recorded with the cache status it carried",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_the_budget_cut_is_recorded_cut_and_three_bench_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let slow =
            answering_mock(ResponseTemplate::new(200).set_delay(Duration::from_secs(3))).await;
        let slow_id = create_indexer(&storage, "slow", format!("{}/api", slow.uri())).await;
        let service = SearchService::new(&storage, dialling_cache())
            .with_budget(Some(Duration::from_millis(200)));

        for _ in 0..3 {
            service
                .search("the matrix", &BTreeSet::new(), &[], profile())
                .await
                .expect("a cut search");
        }
        let record = stored_indexer(&storage, slow_id).await;

        assert_eq!(
            (
                vec![
                    ("slow".to_owned(), "cut".to_owned(), None),
                    ("slow".to_owned(), "cut".to_owned(), None),
                    ("slow".to_owned(), "cut".to_owned(), None),
                ],
                None,
                false,
            ),
            (
                recorded_outcomes(&storage).await,
                record.sit_out.clone(),
                record.sits_out_default_search(Timestamp::now().as_second()),
            ),
            "a search the caller's budget ended is recorded cut, never a timeout, so three \
             of them leave the indexer in the default searches",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_whose_every_indexer_failed_says_so() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let broken = mocks::newznab_error_mock().await;
        create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;

        let found = SearchService::new(&storage, dialling_cache())
            .search_targeted_diagnosed(
                "the matrix",
                &BTreeSet::new(),
                &[],
                profile(),
                SearchTarget::free_text(),
            )
            .await
            .expect("a failing indexer does not fail the search");

        assert!(
            found.failures.every_indexer_failed(),
            "the only indexer the search asked failed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_indexer_answering_with_nothing_is_not_a_failure() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let broken = mocks::newznab_error_mock().await;
        let empty =
            answering_mock(ResponseTemplate::new(200).set_body_string(mocks::EMPTY_FEED)).await;
        create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;
        create_indexer(&storage, "empty", format!("{}/api", empty.uri())).await;

        let found = SearchService::new(&storage, dialling_cache())
            .search_targeted_diagnosed(
                "the matrix",
                &BTreeSet::new(),
                &[],
                profile(),
                SearchTarget::free_text(),
            )
            .await
            .expect("a failing indexer does not fail the search");

        assert_eq!(
            (false, vec![failure("broken", ERROR_REPLY_REASON)]),
            (
                found.failures.every_indexer_failed(),
                ReleaseSearchView::new(Vec::new(), found.failures).failures,
            ),
            "the empty indexer answered, so only the broken one failed",
        );
        storage.close().await;
    }

    #[test]
    fn merged_failures_keep_one_entry_per_indexer_and_any_answer() {
        let id = cider_indexers::IndexerId::new;
        let album = IndexerFailures {
            failed: vec![(id(1), failure("tpb", "deadline has elapsed"))],
            answered: false,
            ..IndexerFailures::default()
        };
        let fallback = IndexerFailures {
            failed: vec![
                (id(1), failure("tpb", "HTTP 500")),
                (id(2), failure("rutracker", "login wall")),
            ],
            answered: true,
            ..IndexerFailures::default()
        };

        let merged = album.merge(fallback);

        assert_eq!(
            (
                false,
                vec![
                    failure("tpb", "deadline has elapsed"),
                    failure("rutracker", "login wall"),
                ],
            ),
            (
                merged.every_indexer_failed(),
                ReleaseSearchView::new(Vec::new(), merged).failures,
            ),
            "an indexer keeps its first reason, and an answer in either search counts",
        );
    }

    fn dialled(indexer: i64, outcome: DialOutcome) -> DialledIndexer {
        DialledIndexer {
            indexer: cider_indexers::IndexerId::new(indexer),
            outcome,
            elapsed: Duration::from_secs(1),
        }
    }

    fn sat_out(indexer: i64, name: &str, cause: SourceCause) -> IndexerFailures {
        IndexerFailures::default().sitting(
            cider_indexers::IndexerId::new(indexer),
            super::SatOut {
                name: name.to_owned(),
                cause,
                until: 1_000,
            },
        )
    }

    #[test]
    fn a_dial_a_wait_or_the_budget_ended_is_missed_and_a_failing_one_is_not() {
        let names: HashMap<cider_indexers::IndexerId, String> = [
            (1, "Answering"),
            (2, "Rate Limiting"),
            (3, "Slow"),
            (4, "Cut Short"),
            (5, "Refusing"),
            (6, "Broken"),
        ]
        .into_iter()
        .map(|(id, name)| (cider_indexers::IndexerId::new(id), name.to_owned()))
        .collect();
        let reason = |text: &str| text.to_owned();
        let failures = IndexerFailures::of_dials(
            &[
                dialled(1, DialOutcome::Answered { cache: None }),
                dialled(
                    2,
                    DialOutcome::RateLimited {
                        reason: reason("HTTP 429"),
                        retry_after: None,
                    },
                ),
                dialled(
                    3,
                    DialOutcome::TimedOut {
                        reason: reason("deadline has elapsed"),
                    },
                ),
                dialled(
                    4,
                    DialOutcome::Cut {
                        reason: reason("budget spent"),
                    },
                ),
                dialled(
                    5,
                    DialOutcome::Failed {
                        reason: reason("login refused"),
                        cause: SourceCause::AuthRefused,
                    },
                ),
                dialled(
                    6,
                    DialOutcome::Failed {
                        reason: reason("HTTP 500"),
                        cause: SourceCause::Failed,
                    },
                ),
            ],
            &names,
        );

        assert_eq!(
            (
                SourceNames::new(["Rate Limiting", "Slow", "Cut Short"]),
                None,
                5,
            ),
            (
                failures.missed_sources(),
                failures.unavailable_sources(),
                ReleaseSearchView::new(Vec::new(), failures).failures.len(),
            ),
            "a rate limited, timed-out or cut dial is missed; a refused or failed one is a \
             failure only, and a search that asked sources has some available",
        );
    }

    #[test]
    fn only_a_source_waiting_out_a_rate_limit_or_timeouts_is_missed_or_unavailable() {
        let waiting = sat_out(1, "The Pirate Bay", SourceCause::RateLimited)
            .merge(sat_out(2, "Slow", SourceCause::TimedOut))
            .merge(sat_out(3, "RuTracker", SourceCause::Challenged))
            .merge(sat_out(4, "Dead", SourceCause::Unreachable));
        let parked_only = sat_out(3, "RuTracker", SourceCause::Challenged);
        let asked = waiting.clone().merge(IndexerFailures {
            answered: true,
            ..IndexerFailures::default()
        });

        assert_eq!(
            (
                SourceNames::new(["The Pirate Bay", "Slow"]),
                Some(SourceNames::new(["The Pirate Bay", "Slow"])),
                (SourceNames::default(), None),
                None,
            ),
            (
                waiting.missed_sources(),
                waiting.unavailable_sources(),
                (
                    parked_only.missed_sources(),
                    parked_only.unavailable_sources()
                ),
                asked.unavailable_sources(),
            ),
            "a rate limit or a run of timeouts is missed, and with no source asked leaves no \
             source available; a challenge or an unreachable source is neither, like a \
             disabled one",
        );
    }

    #[tokio::test]
    async fn a_default_search_lists_the_routed_sources_that_sat_out_but_a_parked_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let healthy = newznab_search_mock(Some(1)).await;
        let unasked = newznab_search_mock(Some(0)).await;
        create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
        let now = Timestamp::now().as_second();
        let tpb =
            create_indexer(&storage, "The Pirate Bay", format!("{}/api", unasked.uri())).await;
        throttle(&storage, tpb, now - 60, now + 600).await;
        let dead = create_indexer(&storage, "Dead", format!("{}/api", unasked.uri())).await;
        mark_unhealthy(&storage, dead).await;
        let parked = create_indexer(&storage, "RuTracker", format!("{}/api", unasked.uri())).await;
        storage
            .sit_outs()
            .note_probe(&cider_storage::ProbeReport {
                indexer_id: parked,
                probed_at: 1,
                by: cider_storage::Prober::Loop,
                judge: cider_storage::Judge::Probe,
                duration: Duration::from_secs(1),
                verdict: cider_storage::ProbeVerdict::Failed {
                    cause: SourceCause::Challenged,
                    reason: "Cloudflare bot challenge".to_owned(),
                },
            })
            .await
            .expect("a challenged probe");
        let music = create_indexer_in(
            &storage,
            "Music Only",
            format!("{}/api", unasked.uri()),
            3040,
        )
        .await;
        throttle(&storage, music, now - 60, now + 600).await;

        let view = SearchService::new(&storage, dialling_cache())
            .search(
                "the matrix",
                &BTreeSet::from([IndexerCategory::MoviesHD]),
                &[],
                profile(),
            )
            .await
            .expect("the search");

        assert_eq!(
            (
                vec![
                    (
                        "The Pirate Bay".to_owned(),
                        SourceCauseView::RateLimited,
                        Some(now + 600)
                    ),
                    ("Dead".to_owned(), SourceCauseView::Unreachable, None),
                ],
                0,
            ),
            (
                view.skipped
                    .iter()
                    .map(|skipped| (
                        skipped.indexer.clone(),
                        skipped.cause,
                        (skipped.cause == SourceCauseView::RateLimited).then_some(skipped.until),
                    ))
                    .collect::<Vec<_>>(),
                unasked.received_requests().await.expect("recording").len(),
            ),
            "the search lists each source it would have asked that sat out, with its cause and \
             until, but a parked one and one that carries none of its categories, and dials none",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_picker_lists_a_source_sitting_out_because_its_address_is_not_allowed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let lan = storage
            .indexers()
            .create(&test_util::new_indexer(
                "LAN Tracker",
                TrackerKind::Newznab,
                "http://192.168.1.50:9117/api",
                &[2040],
            ))
            .await
            .expect("create indexer")
            .id;
        storage
            .sit_outs()
            .note_blocked(
                lan,
                1,
                "the indexer URL points to a private network address",
            )
            .await
            .expect("a blocked run");

        let view = SearchService::new(
            &storage,
            crate::AdapterCache::with_policy(EgressPolicy::new(false)),
        )
        .search(
            "the matrix",
            &BTreeSet::from([IndexerCategory::MoviesHD]),
            &[],
            profile(),
        )
        .await
        .expect("the search");

        assert_eq!(
            vec![("LAN Tracker".to_owned(), SourceCauseView::Blocked)],
            view.skipped
                .iter()
                .map(|skipped| (skipped.indexer.clone(), skipped.cause))
                .collect::<Vec<_>>(),
            "a source sitting out for a refused address is listed in the picker's skipped sources",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_sitting_out_slskd_is_missed_by_an_album_search_and_not_by_a_movie_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = settled_slskd_mock().await;
        let slskd = seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
        let now = Timestamp::now().as_second();
        throttle(&storage, slskd, now - 60, now + 600).await;
        let service = SearchService::new(&storage, dialling_cache());
        let expected = super::ExpectedAlbum {
            track_titles: vec!["Track 1".to_owned()],
        };
        let target = SearchTarget::for_library(["Some Album".to_owned()]);

        let album = service
            .search_soulseek_albums(
                &some_album(),
                &expected,
                &someone(),
                &profile(),
                &target,
                None,
            )
            .await
            .expect("the soulseek leg");
        let movie = service
            .search_targeted_diagnosed(
                "the matrix",
                &BTreeSet::from([IndexerCategory::MoviesHD]),
                &[],
                profile(),
                SearchTarget::free_text(),
            )
            .await
            .expect("the movie search");

        assert_eq!(
            (
                (
                    SourceNames::new(["slskd"]),
                    Some(SourceNames::new(["slskd"]))
                ),
                (SourceNames::default(), None),
            ),
            (
                (
                    album.failures.missed_sources(),
                    album.failures.unavailable_sources()
                ),
                (
                    movie.failures.missed_sources(),
                    movie.failures.unavailable_sources()
                ),
            ),
            "a rate-limited slskd is a source the album search missed, and no source a movie \
             search would have asked",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_sources_sitting_out_a_search_are_the_ones_its_categories_route() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let unasked = newznab_search_mock(Some(0)).await;
        let slskd_server = MockServer::start().await;
        let now = Timestamp::now().as_second();
        let tv = create_indexer_in(&storage, "TV", format!("{}/api", unasked.uri()), 5040).await;
        let movies =
            create_indexer_in(&storage, "Movies", format!("{}/api", unasked.uri()), 2040).await;
        let slskd = seed_soulseek_indexer_with(&storage, &slskd_server, Vec::new()).await;
        for id in [tv, movies, slskd] {
            throttle(&storage, id, now - 60, now + 600).await;
        }

        let sat_out = SearchService::new(&storage, dialling_cache())
            .sitting_out(&BTreeSet::from([IndexerCategory::TVHD]))
            .await
            .expect("the sitting-out read");

        assert_eq!(
            Some(SourceNames::new(["TV"])),
            sat_out.unavailable_sources(),
            "a TV search's sources sitting out are the rows its categories route, never slskd",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_track_search_carries_its_legs_sources_that_sat_out() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let unasked = newznab_search_mock(Some(0)).await;
        let slskd_server = MockServer::start().await;
        let now = Timestamp::now().as_second();
        let torrents =
            create_indexer_in(&storage, "Torrents", format!("{}/api", unasked.uri()), 3040).await;
        let slskd = seed_soulseek_indexer_with(&storage, &slskd_server, Vec::new()).await;
        for id in [torrents, slskd] {
            throttle(&storage, id, now - 60, now + 600).await;
        }
        let target = SearchTarget::for_library(["Some Album".to_owned()]);

        let found = SearchService::new(&storage, dialling_cache())
            .search_track(&TrackRequest {
                query: "artist track 1",
                categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                wanted: &WantedTrack {
                    title: "Track 1".to_owned(),
                    album: "Some Album".to_owned(),
                    artist: "Artist".to_owned(),
                    credit: credited("Artist"),
                    length: None,
                },
                profile: &profile(),
                target: &target,
                judged: &HashSet::new(),
                deadline: None,
            })
            .await
            .expect("the track search");

        assert_eq!(
            Some(SourceNames::new(["Torrents", "slskd"])),
            found.failures.unavailable_sources(),
            "the item search's torrent and Soulseek legs both carry the sources that sat out",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_item_search_keeps_a_usenet_copy_naming_the_track() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        let link = format!("{}/getnzb/3.nzb?apikey={INDEXER_KEY}", indexer.uri());
        let feed = format!(
            r#"<?xml version="1.0"?><rss><channel><item>
                <title>Pink Floyd - Animals [FLAC]</title>
                <enclosure url="{}" length="1000" type="application/x-nzb"/>
                <pubDate>{}</pubDate>
                <newznab:attr name="category" value="3040"/>
            </item></channel></rss>"#,
            link.replace('&', "&amp;"),
            jiff::fmt::rfc2822::to_string(&Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC))
                .expect("an rfc 2822 date"),
        );
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string(feed))
            .mount(&indexer)
            .await;
        let body = nzb_naming(&[
            "01 - Pigs on the Wing.flac",
            "02 - Pigs.flac",
            "Animals.par2",
        ]);
        mount_counted_nzb(&indexer, "/getnzb/3.nzb", body.clone(), 1).await;
        storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::ApiKey(ApiKeyCredential::new(INDEXER_KEY.to_owned())),
                ..test_util::new_indexer(
                    "usenet",
                    TrackerKind::Newznab,
                    &format!("{}/api", indexer.uri()),
                    &[3040],
                )
            })
            .await
            .expect("create indexer");
        let target = SearchTarget::for_library(["Animals".to_owned()]);
        let music = QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "music",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            )
        };

        let found = SearchService::new(&storage, dialling_cache())
            .search_track(&TrackRequest {
                query: "pink floyd pigs",
                categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                wanted: &WantedTrack {
                    title: "Pigs".to_owned(),
                    album: "Animals".to_owned(),
                    artist: "Pink Floyd".to_owned(),
                    credit: credited("Pink Floyd"),
                    length: None,
                },
                profile: &music,
                target: &target,
                judged: &HashSet::new(),
                deadline: None,
            })
            .await
            .expect("the track search");

        assert_eq!(
            vec![(
                ReleaseProtocol::Usenet,
                Some("02 - Pigs.flac".to_owned()),
                Some(bytes::Bytes::from(body)),
            )],
            found
                .kept
                .iter()
                .map(|view| (view.protocol, view.track_file.clone(), view.nzb.clone()))
                .collect::<Vec<_>>(),
            "the Usenet post naming the track's file is kept with that file and the NZB its \
             check read",
        );
        storage.close().await;
    }

    // Indexer names are not unique: two indexers sharing a name that both fail
    // are two failures, each under that name.
    #[tokio::test]
    async fn two_failed_indexers_sharing_a_name_are_two_failures() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let first = mocks::newznab_error_mock().await;
        let second = mocks::newznab_error_mock().await;
        create_indexer(&storage, "broken", format!("{}/api", first.uri())).await;
        create_indexer(&storage, "broken", format!("{}/api", second.uri())).await;

        let found = SearchService::new(&storage, dialling_cache())
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("failing indexers do not fail the search");

        assert_eq!(
            vec![
                failure("broken", ERROR_REPLY_REASON),
                failure("broken", ERROR_REPLY_REASON),
            ],
            found.failures,
            "each failed indexer has its own entry",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_explicitly_named_blocked_indexer_is_not_dialled() {
        // The `indexers=` filter deliberately bypasses the sit-out skip
        // so a manual search can revive a dead row. It does NOT bypass the egress
        // guard: the guard sits inside `build_indexer`, below the health
        // check, so a named private row is never dialled. The fan-out isolates
        // every build failure uniformly, so the observable result is an empty
        // result set — the row is left out, not the request rejected.
        let TestStorage { storage, dir: _dir } = storage().await;
        let blocked = newznab_search_mock(Some(0)).await;
        create_indexer(&storage, "private", format!("{}/api", blocked.uri())).await;

        let results = SearchService::new(&storage, crate::AdapterCache::default())
            .search(
                "the matrix",
                &BTreeSet::new(),
                &["private".to_owned()],
                profile(),
            )
            .await
            .expect("a blocked row is isolated, not fatal to the search")
            .releases;

        assert_eq!(
            0,
            results.len(),
            "a blocked indexer contributes nothing; naming it explicitly does not dial it",
        );
        blocked.verify().await;
        storage.close().await;
    }

    // The mock REQUIRES `t=search` and the exact `q=`, so a dropped or misrouted term fails the request rather than passing silently.
    #[tokio::test]
    async fn free_text_search_forwards_the_term_to_the_indexer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let body = r#"<?xml version="1.0"?><rss><channel></channel></rss>"#;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param("q", "unique-marker-167"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Newznab,
                &format!("{}/api", server.uri()),
                &[2040],
            ))
            .await
            .expect("create indexer");
        SearchService::new(&storage, dialling_cache())
            .search("unique-marker-167", &BTreeSet::new(), &[], profile())
            .await
            .expect("search");
        server.verify().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn targeted_tv_search_issues_tvsearch_to_the_indexer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let body = r#"<?xml version="1.0"?><rss><channel></channel></rss>"#;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "tvsearch"))
            .and(query_param("q", "Some Show"))
            .and(query_param("season", "2"))
            .and(query_param("ep", "8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Newznab,
                &format!("{}/api", server.uri()),
                &[5040],
            ))
            .await
            .expect("create indexer");
        SearchService::new(&storage, dialling_cache())
            .search_targeted_diagnosed(
                "Some Show S02E08",
                &BTreeSet::from([IndexerCategory::TVHD]),
                &[],
                profile(),
                SearchTarget::for_library(["Some Show".to_owned()]).with_tv(TvSearch {
                    title: "Some Show".to_owned(),
                    season: 2,
                    episode: Some(8),
                }),
            )
            .await
            .expect("tv search");
        server.verify().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn persisted_session_is_loaded_into_the_built_config() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let created = storage
            .indexers()
            .create(&test_util::new_indexer(
                "private",
                TrackerKind::Newznab,
                "https://tracker.example/api",
                &[2040],
            ))
            .await
            .expect("create indexer");
        let session = Session::new("uid=1; pass=abc".to_owned(), Some(9_999));
        let blob = serde_json::to_vec(&session).expect("serialize session");
        storage
            .tracker_sessions()
            .upsert(created.id, &blob, Some(9_999), 100)
            .await
            .expect("upsert session");

        let loaded = super::load_session_for(&storage, created.id)
            .await
            .expect("load session")
            .expect("session present");
        assert_eq!(session, loaded);

        let built = super::build_indexer(&created, Some(loaded), &EgressPolicy::new(true))
            .expect("build indexer");
        assert_eq!("private", built.name());
        storage.close().await;
    }

    #[tokio::test]
    async fn absent_session_loads_as_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let created = storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::None,
                ..test_util::new_indexer(
                    "no-session",
                    TrackerKind::Newznab,
                    "https://tracker.example/api",
                    &[2040],
                )
            })
            .await
            .expect("create indexer");
        assert_eq!(
            None,
            super::load_session_for(&storage, created.id)
                .await
                .expect("load")
        );
        storage.close().await;
    }

    async fn qbit_add_mock() -> MockServer {
        let server = MockServer::start().await;
        list_under_the_adds_tag(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&server)
            .await;
        server
    }

    async fn list_under_the_adds_tag(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(|request: &Request| {
                let tagged = request.url.query_pairs().any(|(name, _)| name == "tag");
                let listed = if tagged {
                    serde_json::json!([{
                        "hash": QBIT_HASH, "name": "New", "category": "cider",
                        "progress": 0.0_f32, "state": "downloading", "size": 1000_u64,
                        "downloaded": 0_u64, "dlspeed": 0_u64, "eta": -1_i64, "save_path": "/dl", "content_path": "/dl/New"
                    }])
                } else {
                    serde_json::json!([])
                };
                ResponseTemplate::new(200).set_body_json(listed)
            })
            .mount(server)
            .await;
    }

    async fn with_qbit(storage: &Storage, server: &MockServer) {
        storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                &server.uri(),
            ))
            .await
            .expect("create client");
    }

    #[tokio::test]
    async fn grab_writes_history_row_and_returns_ack() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbit_add_mock().await;
        with_qbit(&storage, &server).await;

        let service = SearchService::new(&storage, dialling_cache());
        let ack = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                    indexer: Some("primary".to_owned()),
                },
                Some(MediaTarget {
                    hint: Some("movies".to_owned()),
                }),
                None,
                100,
            )
            .await
            .expect("grab");
        assert_eq!("grabbed", ack.status);
        assert_eq!(
            Some(QBIT_HASH.to_owned()),
            ack.external_id,
            "the ack carries the new torrent hash"
        );

        let history = storage.grab_history().list().await.expect("list");
        assert_eq!(1, history.len());
        assert_eq!("rid", history[0].release_id);
        assert_eq!(Some("movies".to_owned()), history[0].target);
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_s_release_list_grab_is_the_operators_and_a_grab_naming_no_title_is_not() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let server = qbit_add_mock().await;
        with_qbit(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());
        let release = |release_id: &str| GrabRelease {
            release_id: release_id.to_owned(),
            title: "Pink Floyd - Animals".to_owned(),
            download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
            indexer: None,
        };

        service
            .grab_album(
                &release("picked"),
                album_id,
                ReleaseOrigin::AlbumSearch,
                100,
            )
            .await
            .expect("the album's release list grabs");
        service
            .grab(&release("raw"), None, None, 200)
            .await
            .expect("the raw grab");

        let mut chosen: Vec<(String, GrabbedBy)> = storage
            .grab_history()
            .list()
            .await
            .expect("the grabs read")
            .into_iter()
            .map(|grab| (grab.release_id, grab.by))
            .collect();
        chosen.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            vec![
                (
                    "picked".to_owned(),
                    GrabbedBy::Operator { episode_id: None },
                ),
                ("raw".to_owned(), GrabbedBy::Cider),
            ],
            chosen,
            "only a grab made for a title's release list is recorded as picked by hand",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_grab_hands_its_release_over_while_registering_it() {
        // An import loop snapshotting the queue while the client holds the
        // release but the grab row is not written yet defers its tick
        // (`try_settled_grabs` is `None`) rather than claiming the download
        // with no row to link it by.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbit_add_mock().await;
        let probe = storage.clone();
        let settled_at_push = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = std::sync::Arc::clone(&settled_at_push);
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(move |_req: &Request| {
                observed
                    .lock()
                    .expect("probe lock")
                    .push(probe.try_settled_grabs().is_some());
                ResponseTemplate::new(200).set_body_string("Ok.")
            })
            .with_priority(1)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;

        SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("grab");

        assert_eq!(
            (vec![false], true),
            (
                settled_at_push.lock().expect("probe lock").clone(),
                storage.try_settled_grabs().is_some(),
            ),
            "the push lands mid-registration, and the registration ends with the grab",
        );
        storage.close().await;
    }

    // A download client the connect-time guard refuses is the operator's
    // configuration, not an unreachable upstream: the grab fails with the same
    // typed `EgressBlocked` a pre-dial refusal gets, so it answers 400 and the
    // acquisition loops exempt it from the backoff.
    #[tokio::test]
    async fn a_grab_the_connect_time_guard_refuses_is_egress_blocked() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        Mock::given(path_regex("^/api/v2/"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "http://169.254.169.254/latest/meta-data"),
            )
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;

        let err = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("the redirect to the metadata address is refused");

        assert!(
            matches!(&err, SearchServiceError::EgressBlocked(reason) if reason.contains("link-local")),
            "a connect-time refusal is typed as the operator's egress block: {err:?}",
        );
        storage.close().await;
    }

    fn pack_torrent_bytes(name: &str, files: &[(&[&str], u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"d4:infod5:filesl");
        for (path, length) in files {
            out.extend_from_slice(format!("d6:lengthi{length}e4:pathl").as_bytes());
            for component in *path {
                out.extend_from_slice(format!("{}:{component}", component.len()).as_bytes());
            }
            out.extend_from_slice(b"ee");
        }
        out.push(b'e');
        out.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
        out.extend_from_slice(b"ee");
        out
    }

    async fn seed_album_two_tracks(storage: &Storage) -> i64 {
        use cider_storage::{NewAlbum, NewArtist, NewTrack};

        let ts = |secs: i64| Timestamp::from_second(secs).expect("timestamp");
        let placement = Placement::seed(
            storage,
            "/music",
            QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "Lossless",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                )
            },
        )
        .await;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                added_at: ts(2),
                ..test_util::new_artist("Pink Floyd", placement, metadata)
            })
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(ts(100)),
                monitored: true,
            })
            .await
            .expect("album");
        for number in 1..=2 {
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("Track {number}"),
                    duration_ms: Some(200_000),
                })
                .await
                .expect("track");
        }
        album.id
    }

    // The qBittorrent mock requires exactly one `filePrio` and one `resume`.
    async fn grab_the_discography_pack(storage: &Storage, album_id: i64) -> String {
        grab_pack(
            storage,
            album_id,
            &[
                (&["Animals", "01 - Track 1.flac"], 10),
                (&["Animals", "02 - Track 2.flac"], 10),
                (&["Meddle", "01 - Echoes.flac"], 10),
            ],
        )
        .await
    }

    async fn grab_pack(storage: &Storage, album_id: i64, files: &[(&[&str], u64)]) -> String {
        let server = qbit_add_mock().await;
        let listing: Vec<serde_json::Value> = files
            .iter()
            .map(|(parts, _)| serde_json::json!({ "name": format!("Discography/{}", parts.join("/")) }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(listing))
            .mount(&server)
            .await;
        let prio_body = std::sync::Arc::new(std::sync::Mutex::new(Option::<String>::None));
        let capture = std::sync::Arc::clone(&prio_body);
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/filePrio"))
            .and(body_string_contains("hash="))
            .respond_with(move |req: &Request| {
                *capture.lock().expect("lock") =
                    Some(String::from_utf8_lossy(&req.body).into_owned());
                ResponseTemplate::new(200)
            })
            .expect(1)
            .mount(&server)
            .await;
        // The pack path resumes the paused torrent after setting priorities.
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/start"))
            .and(body_string_contains("hashes="))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        with_qbit(storage, &server).await;

        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/pack.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                pack_torrent_bytes("Discography", files),
                "application/x-bittorrent",
            ))
            .mount(&tracker)
            .await;
        let download_url = format!("{}/dl/pack.torrent", tracker.uri());

        let ack = SearchService::new(storage, dialling_cache())
            .grab_album(
                &GrabRelease {
                    release_id: "packid".to_owned(),
                    title: "Pink Floyd Discography".to_owned(),
                    download_url,
                    indexer: None,
                },
                album_id,
                ReleaseOrigin::PackFallback,
                100,
            )
            .await
            .expect("pack grab");
        assert_eq!(
            "grabbed", ack.status,
            "the pack grab is recorded as grabbed"
        );
        let body = prio_body.lock().expect("lock").clone();
        body.expect("filePrio must be called for a pack grab")
    }

    #[tokio::test]
    async fn manual_album_grab_of_a_pack_restricts_to_the_wanted_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;

        let body = grab_the_discography_pack(&storage, album_id).await;

        // filePrio fired with the "Meddle" file's index (2) set to skip (priority 0).
        assert!(body.contains("priority=0"), "body: {body}");
        assert!(
            body.contains("id=2"),
            "the unwanted sibling-album file (index 2) is deprioritized; body: {body}",
        );
        storage.close().await;
    }

    // The pack's album folder holds the standard edition; the album's extra
    // track, optional because the standard edition lacks it, is not looked for.
    #[tokio::test]
    async fn a_pack_grab_selects_the_standard_edition_of_an_album_whose_extra_track_is_optional() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let bonus = storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 3,
                title: "Bonus".to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("bonus track")
            .id;
        storage
            .tracks()
            .mark_edition_extras(
                album_id,
                &[bonus],
                Timestamp::from_second(50).expect("timestamp"),
            )
            .await
            .expect("the bonus track is marked optional");

        let body = grab_the_discography_pack(&storage, album_id).await;

        assert!(
            body.contains("id=2") && body.contains("priority=0"),
            "the album's two-track folder is selected and the sibling album skipped; body: {body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_albums_wanted_titles_leave_out_its_optional_track() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let bonus = storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 3,
                title: "Bonus".to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("bonus track")
            .id;
        storage
            .tracks()
            .mark_edition_extras(
                album_id,
                &[bonus],
                Timestamp::from_second(50).expect("timestamp"),
            )
            .await
            .expect("the bonus track is marked optional");

        let wanted = super::ExpectedAlbum::wanted(&storage, album_id)
            .await
            .expect("the wanted titles read");

        assert_eq!(
            super::ExpectedAlbum {
                track_titles: vec!["Track 1".to_owned(), "Track 2".to_owned()],
            },
            wanted,
            "the album's own tracks are wanted, its optional bonus track is not",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_grab_of_a_flat_discography_downloads_only_the_albums_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;

        let body = grab_pack(
            &storage,
            album_id,
            &[
                (&["Meddle - 01 - Echoes.flac"], 10),
                (&["Animals - 01 - Track 1.flac"], 10),
                (&["Animals - 02 - Track 2.flac"], 10),
            ],
        )
        .await;

        assert_eq!(format!("hash={QBIT_HASH}&id=0&priority=0"), body);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_grab_leaves_an_extra_track_of_the_albums_folder_undownloaded() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;

        let body = grab_pack(
            &storage,
            album_id,
            &[
                (&["Animals", "01 - Track 1.flac"], 10),
                (&["Animals", "02 - Track 2.flac"], 10),
                (&["Animals", "03 - Bonus Beat.flac"], 10),
                (&["Meddle", "01 - Echoes.flac"], 10),
            ],
        )
        .await;

        assert_eq!(
            format!("hash={QBIT_HASH}&id=2%7C3&priority=0"),
            body,
            "the folder's extra track (2) and the sibling album (3) are skipped",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_torrent_item_push_downloads_only_the_track_s_file() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let torrent = item_torrent(
            &storage,
            "Compilation",
            &[
                (&["01 - Another Song.flac"], 10),
                (&["02 - Track 2.flac"], 10),
                (&["03 - Track 22 Remix.flac"], 10),
                (&["cover.jpg"], 1),
            ],
        )
        .await;

        push_item(&storage, &torrent.download_url, album_id, track_2)
            .await
            .expect("the item push is grabbed");

        assert_eq!(
            vec![format!("hash={QBIT_HASH}&id=0%7C2%7C3&priority=0")],
            torrent
                .prio
                .lock()
                .expect("the file selection capture is not poisoned")
                .clone(),
            "every file but the track's own is skipped, the artwork included",
        );
        storage.close().await;
    }

    // Only the search judges whether the retag writes the file's format; an
    // item push downloads the file its track names.
    #[tokio::test]
    async fn a_torrent_item_push_downloads_a_track_file_its_retag_cannot_write() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let torrent = item_torrent(
            &storage,
            "Compilation",
            &[
                (&["01 - Another Song.flac"], 10),
                (&["02 - Track 2.ogg"], 10),
            ],
        )
        .await;

        push_item(&storage, &torrent.download_url, album_id, track_2)
            .await
            .expect("the item push is grabbed");

        assert_eq!(
            vec![format!("hash={QBIT_HASH}&id=0&priority=0")],
            torrent
                .prio
                .lock()
                .expect("the file selection capture is not poisoned")
                .clone(),
            "the Ogg file the track names is the one left to download",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_torrent_item_push_with_no_file_list_is_refused_not_downloaded_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;

        let pushed = push_item(
            &storage,
            "magnet:?xt=urn:btih:deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            album_id,
            track_2,
        )
        .await;

        assert_refused_unrecorded(super::NO_FILE_LIST, &storage, &qbit, &pushed).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_torrent_item_push_whose_file_list_lacks_the_track_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let torrent = item_torrent(&storage, "Compilation", &[(&["01 - Other.flac"], 10)]).await;

        let pushed = push_item(&storage, &torrent.download_url, album_id, track_2).await;

        assert_refused_unrecorded(super::NO_TRACK_FILE, &storage, &torrent.qbit, &pushed).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn an_item_push_records_a_file_relative_to_the_download_s_content_path() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let torrent = item_torrent(
            &storage,
            "Compilation",
            &[
                (&["CD1", "01 - Other.flac"], 10),
                (&["CD1", "02 - Track 2.flac"], 10),
            ],
        )
        .await;

        let grab = push_item(&storage, &torrent.download_url, album_id, track_2)
            .await
            .expect("the item push is grabbed");
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "hash": QBIT_HASH, "name": "Compilation", "category": "cider",
                    "progress": 1.0_f32, "state": "uploading", "size": 20_u64,
                    "downloaded": 20_u64, "dlspeed": 0_u64, "eta": 0_i64,
                    "save_path": "/dl", "content_path": "/dl/Compilation"
                }])),
            )
            .with_priority(1)
            .mount(&torrent.qbit)
            .await;
        let client = super::ClientRouter::route(
            &super::StoredClients::new(storage.clone(), dialling_cache()),
            &ReleaseUrl::Magnet(
                "magnet:?xt=urn:btih:deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_owned(),
            ),
        )
        .await
        .expect("the qBittorrent client routes")
        .client;
        let queued = client.queue().await.expect("qBittorrent's queue reads");
        let file = storage
            .grab_tracks()
            .for_grab(grab.id)
            .await
            .expect("the grab's coverage reads")
            .into_iter()
            .map(|row| row.file)
            .collect::<Vec<_>>();

        assert_eq!(
            vec![PathBuf::from("/dl/Compilation/CD1/02 - Track 2.flac")],
            queued
                .iter()
                .flat_map(|item| file.iter().map(|file| item.content_path.join(file)))
                .collect::<Vec<_>>(),
            "qBittorrent's content path joined with the recorded file is the selected file",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_single_file_torrent_item_push_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/single.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                b"d4:infod6:lengthi10e4:name17:02 - Track 2.flacee".to_vec(),
                "application/x-bittorrent",
            ))
            .mount(&tracker)
            .await;

        // qBittorrent's content path of a single-file torrent is the file itself.
        let pushed = push_item(
            &storage,
            &format!("{}/dl/single.torrent", tracker.uri()),
            album_id,
            track_2,
        )
        .await;

        assert_refused_unrecorded(super::NO_TRACK_FILE, &storage, &qbit, &pushed).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn an_item_push_records_its_coverage_before_the_grab_is_released() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let torrent = item_torrent(&storage, "Compilation", &[(&["02 - Track 2.flac"], 10)]).await;
        let router = super::StoredClients::new(storage.clone(), dialling_cache());
        let service = SearchService::new(&storage, dialling_cache());

        let pushed = service
            .push_release(
                super::PushRequest {
                    release: &item_release(&torrent.download_url),
                    fetch_by_label: false,
                    target: super::PushTarget::TrackItem {
                        album_id,
                        track_id: track_2,
                    },
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb: None,
                },
                &router,
                100,
            )
            .await
            .expect("the item push is grabbed");
        let while_registered = (
            storage.try_settled_grabs().is_none(),
            storage
                .grab_tracks()
                .for_grab(pushed.grab.id)
                .await
                .expect("the grab's coverage reads")
                .len(),
        );
        drop(pushed);

        assert_eq!(
            ((true, 1), true),
            (while_registered, storage.try_settled_grabs().is_some()),
            "the coverage row is there while the grab is still registering",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_item_push_records_the_file_it_selected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let server = item_slskd(
            &storage,
            r"Music\Comp\CD2",
            &["04 - Other.flac", "05 - Track 2.flac"],
        )
        .await;
        let link = item_link(&storage, r"Music\Comp\CD2\05 - Track 2.flac").await;

        let grab = push_item(&storage, &link, album_id, track_2)
            .await
            .expect("the item push is grabbed");

        assert_eq!(
            (
                Some(format!(
                    "slsk://peer/{}",
                    cider_common::path::encode_path_segment(r"Music\Comp")
                )),
                vec![cider_storage::GrabTrack {
                    track_id: Some(track_2),
                    file: "Disc 2/05 - Track 2.flac".to_owned(),
                }],
                vec![
                    serde_json::json!([{"filename": r"Music\Comp\CD2\05 - Track 2.flac", "size": 100}])
                ],
            ),
            (
                grab.external_id.clone(),
                storage
                    .grab_tracks()
                    .for_grab(grab.id)
                    .await
                    .expect("the grab's coverage reads"),
                request_bodies(&server, SLSKD_BATCHES)
                    .await
                    .iter()
                    .map(|body| body["files"].clone())
                    .collect::<Vec<_>>(),
            ),
            "the grab is the album folder's batch queueing only the named file, recorded in the batch's disc folder",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_file_url_splits_into_its_folder_and_file_on_a_backslashed_path() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let server = item_slskd(&storage, r"@@abc\Music\Comp", &["05 - Track 2.flac"]).await;
        let link = item_link(&storage, r"@@abc\Music\Comp\05 - Track 2.flac").await;

        push_item(&storage, &link, album_id, track_2)
            .await
            .expect("the item push is grabbed");

        assert_eq!(
            (
                vec![serde_json::json!({"directory": r"@@abc\Music\Comp"})],
                vec![
                    serde_json::json!([{"filename": r"@@abc\Music\Comp\05 - Track 2.flac", "size": 100}])
                ],
            ),
            (
                request_bodies(&server, "/api/v0/users/peer/directory").await,
                request_bodies(&server, SLSKD_BATCHES)
                    .await
                    .iter()
                    .map(|body| body["files"].clone())
                    .collect::<Vec<_>>(),
            ),
            "the folder before the last backslash is listed and the name after it queued",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_soulseek_item_push_of_a_link_naming_no_file_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let server = item_slskd(&storage, r"Music\Comp", &["05 - Track 2.flac"]).await;
        let link = item_link(&storage, r"Music\Comp\").await;

        let pushed = push_item(&storage, &link, album_id, track_2).await;

        assert_refused_unrecorded(super::NO_PEER_FILE, &storage, &server, &pushed).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_track_item_push_naming_a_track_of_another_album_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("the album reads")
            .expect("the seeded album exists")
            .artist_id;
        let other = storage
            .albums()
            .create(&cider_storage::NewAlbum {
                artist_id,
                mb_id: None,
                title: "Meddle".to_owned(),
                release_type: cider_core::ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("the other album is created");
        let foreign = storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id: other.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Track 2".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("the other album's track is created")
            .id;
        let torrent = item_torrent(&storage, "Compilation", &[(&["02 - Track 2.flac"], 10)]).await;

        let pushed = push_item(&storage, &torrent.download_url, album_id, foreign).await;

        assert_refused_unrecorded(super::NOT_ON_THE_ALBUM, &storage, &torrent.qbit, &pushed).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_pack_push_downloads_only_the_covered_episodes_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2, 3]).await;
        let torrent = item_torrent(
            &storage,
            "Show.S03.1080p.WEB-DL",
            &[
                (&["Show.S03E01.1080p.WEB-DL.mkv"], 10),
                (&["Show.S03E02.1080p.WEB-DL.mkv"], 10),
                (&["Show.S03E02.1080p.WEB-DL.en.srt"], 1),
                (&["Show.S03E03E04.1080p.WEB-DL.mkv"], 10),
                (&["Show.S03.1080p.WEB-DL.nfo"], 1),
            ],
        )
        .await;

        let grab = push_episode_pack(
            &storage,
            &torrent.download_url,
            series_id,
            vec![episodes[1], episodes[2]],
        )
        .await
        .expect("the pack is grabbed");

        assert_eq!(
            (
                vec![format!("hash={QBIT_HASH}&id=0%7C4&priority=0")],
                Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
            ),
            (
                torrent
                    .prio
                    .lock()
                    .expect("the file selection capture is not poisoned")
                    .clone(),
                grab.media_target,
            ),
            "the files naming a covered episode download, a subtitle and a two-episode file included; the held episode's file and the pack's own sidecar are skipped",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_push_keeping_every_media_file_downloads_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let torrent = item_torrent(
            &storage,
            "Show.S03E02.1080p.WEB-DL",
            &[
                (&["show.s03e02.1080p.mkv"], 10),
                (&["show.s03e02.1080p.en.srt"], 1),
                (&["Show.S03E02.1080p.WEB-DL.nfo"], 1),
            ],
        )
        .await;

        let grab = push_episode_pack(
            &storage,
            &torrent.download_url,
            series_id,
            vec![episodes[1]],
        )
        .await
        .expect("the episode is grabbed");

        assert_pushed_whole(&torrent.qbit, &grab).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_from_a_magnet_downloads_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;

        let grab = push_episode_pack(
            &storage,
            "magnet:?xt=urn:btih:deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            series_id,
            episodes,
        )
        .await
        .expect("a magnet pack is grabbed");

        assert_pushed_whole(&qbit, &grab).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_whose_torrent_does_not_decode_downloads_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/pack.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                b"d8:announce4:test4:infod4:name4:packee".to_vec(),
                "application/x-bittorrent",
            ))
            .mount(&tracker)
            .await;

        let grab = push_episode_pack(
            &storage,
            &format!("{}/dl/pack.torrent", tracker.uri()),
            series_id,
            episodes,
        )
        .await
        .expect("a pack whose file list cannot be read is grabbed");

        assert_pushed_whole(&qbit, &grab).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_whose_file_selection_fails_is_removed_with_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let qbit = qbit_add_mock().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "name": "Show.S03.1080p.WEB-DL/Show.S03E01.1080p.WEB-DL.mkv" },
                { "name": "Show.S03.1080p.WEB-DL/Show.S03E02.1080p.WEB-DL.mkv" },
            ])))
            .mount(&qbit)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/filePrio"))
            .and(body_string_contains("hash="))
            .respond_with(ResponseTemplate::new(500))
            .mount(&qbit)
            .await;
        answer_deletes(&qbit).await;
        with_qbit(&storage, &qbit).await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/pack.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                pack_torrent_bytes(
                    "Show.S03.1080p.WEB-DL",
                    &[
                        (&["Show.S03E01.1080p.WEB-DL.mkv"], 10),
                        (&["Show.S03E02.1080p.WEB-DL.mkv"], 10),
                    ],
                ),
                "application/x-bittorrent",
            ))
            .mount(&tracker)
            .await;

        let pushed = push_episode_pack(
            &storage,
            &format!("{}/dl/pack.torrent", tracker.uri()),
            series_id,
            vec![episodes[1]],
        )
        .await;

        let deletes: Vec<String> = qbit
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| request.url.path() == "/api/v2/torrents/delete")
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect();
        assert_eq!(
            (
                true,
                vec![format!("hashes={QBIT_HASH}&deleteFiles=true")],
                0,
                true,
            ),
            (
                pushed.is_err(),
                deletes,
                storage
                    .grab_history()
                    .list()
                    .await
                    .expect("the grab history reads")
                    .len(),
                storage.try_settled_grabs().is_some(),
            ),
            "a pack whose file selection fails is removed with its files, records no grab and releases its registration: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_pushed_as_a_magnet_already_in_qbittorrent_leaves_that_torrent_alone() {
        // A push that set priorities would remove the listed torrent when
        // qBittorrent refused them, and restrict it when it took them.
        for file_prio_status in [409, 200] {
            assert_listed_magnet_left_alone(file_prio_status).await;
        }
    }

    async fn assert_listed_magnet_left_alone(file_prio_status: u16) {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let qbit = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "hash": QBIT_HASH, "name": "Listed", "category": "cider",
                "progress": 0.0_f32, "state": "downloading", "size": 1000_u64,
                "downloaded": 0_u64, "dlspeed": 0_u64, "eta": -1_i64, "save_path": "/dl", "content_path": "/dl/Listed"
            }])))
            .mount(&qbit)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "name": "Discography/Animals/01 - Track 1.flac" },
                { "name": "Discography/Meddle/01 - Echoes.flac" },
            ])))
            .mount(&qbit)
            .await;
        for (endpoint, field, status) in [
            ("/api/v2/torrents/filePrio", "hash=", file_prio_status),
            ("/api/v2/torrents/start", "hashes=", 200),
        ] {
            Mock::given(method("POST"))
                .and(path(endpoint))
                .and(body_string_contains(field))
                .respond_with(ResponseTemplate::new(status))
                .mount(&qbit)
                .await;
        }
        answer_deletes(&qbit).await;
        with_qbit(&storage, &qbit).await;
        let router = super::StoredClients::new(storage.clone(), dialling_cache());

        let pushed = SearchService::new(&storage, dialling_cache())
            .push_release(
                super::PushRequest {
                    release: &GrabRelease {
                        release_id: "packid".to_owned(),
                        title: "Pink Floyd Discography".to_owned(),
                        download_url: format!("magnet:?xt=urn:btih:{QBIT_HASH}"),
                        indexer: None,
                    },
                    fetch_by_label: false,
                    target: super::PushTarget::Title {
                        link: GrabTarget {
                            kind: GrabTargetKind::Album,
                            id: album_id,
                        },
                        pack: FileSelection::Only(WantedFiles::one(
                            "Animals/01 - Track 1.flac".to_owned(),
                        )),
                    },
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb: None,
                },
                &router,
                100,
            )
            .await
            .map(|pushed| pushed.grab.external_id);

        let calls: Vec<String> = qbit
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| request.url.path().to_owned())
            .collect();
        assert_eq!(
            (true, Vec::<String>::new(), 0, true),
            (
                matches!(
                    &pushed,
                    Err(super::PushError::Push(SearchServiceError::Download(
                        DownloadError::CopyRefused {
                            fault: CopyFault::Release,
                            ..
                        }
                    )))
                ),
                calls,
                storage
                    .grab_history()
                    .list()
                    .await
                    .expect("the grab history reads")
                    .len(),
                storage.try_settled_grabs().is_some(),
            ),
            "with priorities answered {file_prio_status}, the copy is refused, the listed torrent \
             neither restricted nor removed, no grab recorded and the registration released: \
             {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_push_choosing_files_adds_its_torrent_stopped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_2 = second_track(&storage, album_id).await;
        let torrent = item_torrent(
            &storage,
            "Compilation",
            &[
                (&["01 - Another Song.flac"], 10),
                (&["02 - Track 2.flac"], 10),
            ],
        )
        .await;

        push_item(&storage, &torrent.download_url, album_id, track_2)
            .await
            .expect("the item push is grabbed");

        assert_eq!(
            vec![Some("true".to_owned())],
            added_stopped(&torrent.qbit).await
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_whole_push_adds_its_torrent_started() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;

        push_episode_pack(
            &storage,
            &format!("magnet:?xt=urn:btih:{QBIT_HASH}"),
            series_id,
            episodes,
        )
        .await
        .expect("a magnet pack is grabbed");

        assert_eq!(vec![Some("false".to_owned())], added_stopped(&qbit).await);
        storage.close().await;
    }

    async fn added_stopped(qbit: &MockServer) -> Vec<Option<String>> {
        qbit.received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| request.url.path() == QBIT_ADD)
            .map(|request| {
                String::from_utf8_lossy(&request.body)
                    .split_once("name=\"stopped\"\r\n\r\n")
                    .and_then(|(_, rest)| rest.split_once("\r\n"))
                    .map(|(value, _)| value.to_owned())
            })
            .collect()
    }

    #[tokio::test]
    async fn a_download_whose_file_selection_fails_is_removed_through_remove_from_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let client = Arc::new(RefusesTheSelection::default());

        let pushed = SearchService::new(&storage, dialling_cache())
            .push_release(
                super::PushRequest {
                    release: &GrabRelease {
                        release_id: "packid".to_owned(),
                        title: "Pink Floyd Discography".to_owned(),
                        download_url: format!("magnet:?xt=urn:btih:{QBIT_HASH}"),
                        indexer: None,
                    },
                    fetch_by_label: false,
                    target: super::PushTarget::Title {
                        link: GrabTarget {
                            kind: GrabTargetKind::Album,
                            id: album_id,
                        },
                        pack: FileSelection::Only(WantedFiles::one(
                            "Animals/01 - Track 1.flac".to_owned(),
                        )),
                    },
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb: None,
                },
                &OneClient(Arc::<RefusesTheSelection>::clone(&client)),
                100,
            )
            .await
            .map(|pushed| pushed.grab.id);

        assert!(
            matches!(
                pushed,
                Err(super::PushError::Push(SearchServiceError::Download(
                    DownloadError::CopyRefused {
                        fault: CopyFault::Release,
                        ..
                    }
                )))
            ),
            "the push answers the selection's own failure: {pushed:?}",
        );
        assert_eq!(
            (
                vec![
                    "finished_output".to_owned(),
                    format!("remove {QBIT_HASH} with files"),
                ],
                0,
            ),
            (
                client.calls(),
                storage
                    .grab_history()
                    .list()
                    .await
                    .expect("the grab history reads")
                    .len(),
            ),
            "the added download is removed the way every removal with files is, its finished output asked first",
        );
        storage.close().await;
    }

    #[derive(Default)]
    struct RefusesTheSelection {
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl RefusesTheSelection {
        fn log(&self, call: String) {
            self.calls.lock().expect("the call log").push(call);
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("the call log").clone()
        }
    }

    #[async_trait::async_trait]
    impl DownloadClient for RefusesTheSelection {
        fn id(&self) -> DownloadClientId {
            DownloadClientId::new(1)
        }

        fn name(&self) -> &'static str {
            "refuses-the-selection"
        }

        fn endpoint(&self) -> ClientEndpoint {
            ClientEndpoint::stored(DownloadClientKind::Qbittorrent, "http://qbit.test:8080/")
        }

        async fn enqueue(&self, _request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
            Err(DownloadError::SelectionRefused {
                handle: DownloadHandle {
                    client_id: self.id(),
                    external_id: QBIT_HASH.to_owned(),
                },
                source: Box::new(DownloadError::CopyRefused {
                    reason: "no file matched".to_owned(),
                    fault: CopyFault::Release,
                }),
            })
        }

        async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
            Ok(Vec::new())
        }

        async fn pause(&self, _handle: &DownloadHandle) -> Result<(), DownloadError> {
            Ok(())
        }

        async fn resume(&self, _handle: &DownloadHandle) -> Result<(), DownloadError> {
            Ok(())
        }

        async fn remove(
            &self,
            handle: &DownloadHandle,
            delete_files: bool,
        ) -> Result<(), DownloadError> {
            let files = if delete_files { "with" } else { "without" };
            self.log(format!("remove {} {files} files", handle.external_id));
            Ok(())
        }

        async fn finished_output(
            &self,
            _handle: &DownloadHandle,
        ) -> Result<Option<FinishedOutput>, DownloadError> {
            self.log("finished_output".to_owned());
            Ok(None)
        }

        async fn health(&self) -> Result<(), DownloadError> {
            Ok(())
        }

        async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
            Ok(PathBuf::from("/downloads"))
        }

        fn network_session(&self) -> Option<&dyn NetworkSession> {
            None
        }
    }

    struct OneClient(Arc<dyn DownloadClient>);

    #[async_trait::async_trait]
    impl super::ClientRouter for OneClient {
        async fn route(
            &self,
            _release_url: &ReleaseUrl,
        ) -> Result<super::RoutedClient, SearchServiceError> {
            Ok(super::RoutedClient {
                id: 1,
                client: Arc::clone(&self.0),
            })
        }

        async fn accepts_any(&self, _kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
            Ok(true)
        }
    }

    // Its NZB's one file quotes no name, so the post lists nothing to choose
    // from and is judged by its name.
    #[tokio::test]
    async fn a_usenet_series_pack_naming_no_file_downloads_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
        with_sabnzbd(&storage, &sabnzbd).await;
        let indexer = usenet_indexer_serving_the_nzb(&storage).await;
        let router = super::StoredClients::new(storage.clone(), dialling_cache());

        let pushed = SearchService::new(&storage, dialling_cache())
            .push_release(
                super::PushRequest {
                    release: &GrabRelease {
                        release_id: "packid".to_owned(),
                        title: "Show.S03.1080p.WEB-DL".to_owned(),
                        download_url: format!(
                            "{}/getnzb/1.nzb?apikey={INDEXER_KEY}",
                            indexer.uri()
                        ),
                        indexer: Some("usenet".to_owned()),
                    },
                    fetch_by_label: true,
                    target: super::PushTarget::EpisodePack {
                        series_id,
                        episode_ids: episodes,
                    },
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb: None,
                },
                &router,
                100,
            )
            .await
            .map(|pushed| pushed.grab.status);

        assert!(
            matches!(pushed, Ok(GrabStatus::Grabbed)),
            "the Usenet pack is grabbed whole: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_usenet_item_push_uploads_the_nzb_trimmed_to_the_track_s_file() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_id = second_track(&storage, album_id).await;
        let body = nzb_naming(&[
            "01 - Track 1.flac",
            "02 - Track 2.flac",
            "Animals.nfo",
            "Animals.par2",
            "Animals.sfv",
        ]);

        let (pushed, uploads) = push_usenet(
            &storage,
            "Pink Floyd - Animals [FLAC]",
            body,
            super::PushTarget::TrackItem { album_id, track_id },
            None,
            1,
        )
        .await;

        assert_eq!(
            (true, vec![(true, false, false, false, false)]),
            (
                pushed.is_ok(),
                uploads
                    .iter()
                    .map(|upload| (
                        holds(upload, "02 - Track 2.flac"),
                        holds(upload, "01 - Track 1.flac"),
                        holds(upload, "Animals.nfo"),
                        holds(upload, ".par2"),
                        holds(upload, ".sfv"),
                    ))
                    .collect::<Vec<_>>(),
            ),
            "SABnzbd receives the NZB holding the track's file alone: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_archived_usenet_item_push_is_refused_not_downloaded_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_id = second_track(&storage, album_id).await;

        let (pushed, uploads) = push_usenet(
            &storage,
            "Pink Floyd - Animals [FLAC]",
            nzb_naming(&["animals.part01.rar", "animals.part02.rar"]),
            super::PushTarget::TrackItem { album_id, track_id },
            None,
            0,
        )
        .await;

        assert!(
            matches!(&pushed, Err(super::PushError::Push(SearchServiceError::Invalid(reason))) if reason == super::NO_FILE_LIST)
                && uploads.is_empty(),
            "an archived post lists no file of the track, so it is refused: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_usenet_series_pack_naming_its_episodes_uploads_only_the_covered_episodes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2, 3]).await;
        let body = nzb_naming(&[
            "Show.S03E01.1080p.WEB-DL.mkv",
            "Show.S03E02.1080p.WEB-DL.mkv",
            "Show.S03E03.1080p.WEB-DL.mkv",
            "Show.S03.1080p.WEB-DL.par2",
        ]);

        let (pushed, uploads) = push_usenet(
            &storage,
            "Show.S03.1080p.WEB-DL",
            body,
            super::PushTarget::EpisodePack {
                series_id,
                episode_ids: vec![episodes[1]],
            },
            None,
            1,
        )
        .await;

        assert_eq!(
            (true, vec![(true, false, false, false)]),
            (
                pushed.is_ok(),
                uploads
                    .iter()
                    .map(|upload| (
                        holds(upload, "S03E02"),
                        holds(upload, "S03E01"),
                        holds(upload, "S03E03"),
                        holds(upload, ".par2"),
                    ))
                    .collect::<Vec<_>>(),
            ),
            "SABnzbd receives the covered episode's file alone: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_usenet_series_pack_naming_no_covered_episode_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2, 3]).await;

        let (pushed, uploads) = push_usenet(
            &storage,
            "Show.S03.1080p.WEB-DL",
            nzb_naming(&[
                "Show.S03E01.1080p.WEB-DL.mkv",
                "Show.S03E03.1080p.WEB-DL.mkv",
            ]),
            super::PushTarget::EpisodePack {
                series_id,
                episode_ids: vec![episodes[1]],
            },
            None,
            0,
        )
        .await;

        assert!(
            matches!(
                &pushed,
                Err(super::PushError::Push(SearchServiceError::Download(
                    cider_download::DownloadError::CopyRefused {
                        fault: CopyFault::Release,
                        ..
                    }
                )))
            ) && uploads.is_empty(),
            "a post naming other episodes only is refused as the copy's fault: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_single_episode_nzb_naming_its_file_uploads_verbatim() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let body = nzb_naming(&[
            "show.s03e02.1080p.mkv",
            "Show.S03E02.1080p.WEB-DL.nfo",
            "Show.S03E02.1080p.WEB-DL.par2",
            "Show.S03E02.1080p.WEB-DL.sfv",
        ]);

        let (pushed, uploads) = push_usenet(
            &storage,
            "Show.S03E02.1080p.WEB-DL-GRP",
            body.clone(),
            super::PushTarget::EpisodePack {
                series_id,
                episode_ids: vec![episodes[1]],
            },
            None,
            1,
        )
        .await;

        assert_eq!(
            (true, vec![true]),
            (
                pushed.is_ok(),
                uploads
                    .iter()
                    .map(|upload| holds_bytes(upload, &body))
                    .collect::<Vec<_>>(),
            ),
            "the one episode's file is every video file, so the NZB goes as fetched, par2 \
             included: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_usenet_series_pack_whose_media_are_all_covered_uploads_verbatim() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let body = nzb_naming(&[
            "Show.S03E01.1080p.WEB-DL.mkv",
            "Show.S03E02.1080p.WEB-DL.mkv",
            "Show.S03.1080p.WEB-DL.par2",
        ]);

        let (pushed, uploads) = push_usenet(
            &storage,
            "Show.S03.1080p.WEB-DL",
            body.clone(),
            super::PushTarget::EpisodePack {
                series_id,
                episode_ids: episodes,
            },
            None,
            1,
        )
        .await;

        assert_eq!(
            (true, vec![true]),
            (
                pushed.is_ok(),
                uploads
                    .iter()
                    .map(|upload| holds_bytes(upload, &body))
                    .collect::<Vec<_>>(),
            ),
            "covering every episode file keeps every video file: {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_obfuscated_single_episode_nzb_downloads_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let body = nzb_naming(&["a1b2c3d4e5f60718.mkv", "a1b2c3d4e5f60718.par2"]);

        let (pushed, uploads) = push_usenet(
            &storage,
            "Show.S03E02.1080p.WEB-DL-GRP",
            body.clone(),
            super::PushTarget::EpisodePack {
                series_id,
                episode_ids: vec![episodes[1]],
            },
            None,
            1,
        )
        .await;

        assert_eq!(
            (true, vec![true]),
            (
                pushed.is_ok(),
                uploads
                    .iter()
                    .map(|upload| holds_bytes(upload, &body))
                    .collect::<Vec<_>>(),
            ),
            "a post whose names read no episode is judged by its name and goes whole: \
             {pushed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_that_does_not_read_at_an_item_push_refuses_the_copy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let track_id = second_track(&storage, album_id).await;

        let (pushed, uploads) = push_usenet(
            &storage,
            "Pink Floyd - Animals [FLAC]",
            nzb_naming(&["02 - Track 2.flac"]),
            super::PushTarget::TrackItem { album_id, track_id },
            Some(bytes::Bytes::from_static(BROKEN_NZB)),
            0,
        )
        .await;

        assert_refused_as_the_copy_s(&pushed, &uploads);
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_that_does_not_read_at_a_series_push_goes_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;

        let (pushed, uploads) = push_usenet(
            &storage,
            "Show.S03.1080p.WEB-DL",
            nzb_naming(&["Show.S03E02.1080p.WEB-DL.mkv"]),
            super::PushTarget::EpisodePack {
                series_id,
                episode_ids: vec![episodes[1]],
            },
            Some(bytes::Bytes::from_static(BROKEN_NZB)),
            1,
        )
        .await;

        assert_eq!(
            (true, vec![true]),
            (
                pushed.is_ok(),
                uploads
                    .iter()
                    .map(|upload| holds_bytes(upload, BROKEN_NZB))
                    .collect::<Vec<_>>(),
            ),
            "the bytes go to the daemon as they are, which refuses them as it does today: \
             {pushed:?}",
        );
        storage.close().await;
    }

    async fn push_usenet(
        storage: &Storage,
        title: &str,
        body: Vec<u8>,
        target: super::PushTarget,
        nzb: Option<bytes::Bytes>,
        uploads: u64,
    ) -> (
        Result<cider_storage::GrabRecord, super::PushError>,
        Vec<Vec<u8>>,
    ) {
        let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", uploads).await;
        with_sabnzbd(storage, &sabnzbd).await;
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/getnzb/2.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/x-nzb"))
            .mount(&indexer)
            .await;
        create_indexer_of_kind(
            storage,
            "usenet",
            TrackerKind::Newznab,
            format!("{}/api", indexer.uri()),
        )
        .await;
        let pushed = SearchService::new(storage, dialling_cache())
            .push_release(
                super::PushRequest {
                    release: &GrabRelease {
                        release_id: "usenetid".to_owned(),
                        title: title.to_owned(),
                        download_url: format!(
                            "{}/getnzb/2.nzb?apikey={INDEXER_KEY}",
                            indexer.uri()
                        ),
                        indexer: Some("usenet".to_owned()),
                    },
                    fetch_by_label: true,
                    target,
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb,
                },
                &super::StoredClients::new(storage.clone(), dialling_cache()),
                100,
            )
            .await
            .map(|pushed| pushed.grab);
        let received = sabnzbd
            .received_requests()
            .await
            .expect("the mock server records requests")
            .into_iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| request.body)
            .collect();
        (pushed, received)
    }

    fn holds(upload: &[u8], name: &str) -> bool {
        holds_bytes(upload, name.as_bytes())
    }

    fn holds_bytes(upload: &[u8], wanted: &[u8]) -> bool {
        upload.windows(wanted.len()).any(|window| window == wanted)
    }

    fn assert_refused_as_the_copy_s(
        pushed: &Result<cider_storage::GrabRecord, super::PushError>,
        uploads: &[Vec<u8>],
    ) {
        assert!(
            matches!(
                pushed,
                Err(super::PushError::Push(SearchServiceError::Download(
                    cider_download::DownloadError::CopyRefused {
                        fault: CopyFault::Release,
                        ..
                    }
                )))
            ) && uploads.is_empty(),
            "an NZB that does not read is refused as the copy's fault, before any upload: \
             {pushed:?}",
        );
    }

    #[tokio::test]
    async fn a_pack_file_list_naming_no_wanted_episode_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
        let torrent = item_torrent(
            &storage,
            "Show.S03.1080p.WEB-DL",
            &[
                (&["Show.S03E01.1080p.WEB-DL.mkv"], 10),
                (&["Show.S04E02.1080p.WEB-DL.mkv"], 10),
            ],
        )
        .await;

        let pushed = push_episode_pack(
            &storage,
            &torrent.download_url,
            series_id,
            vec![episodes[1]],
        )
        .await;

        assert_pack_refused(&storage, &torrent.qbit, &pushed).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_whose_episode_numbers_are_only_in_season_folders_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_episodes(&storage, 1, &[1, 2]).await;
        let torrent = item_torrent(
            &storage,
            "Show",
            &[
                (&["Season 1", "01 - Pilot.mkv"], 10),
                (&["Season 1", "02 - Second.mkv"], 10),
            ],
        )
        .await;

        let pushed = push_episode_pack(&storage, &torrent.download_url, series_id, episodes).await;

        assert_pack_refused(&storage, &torrent.qbit, &pushed).await;
        storage.close().await;
    }

    // ROKU numbers Great Greek Myths otherwise than TMDB, and writes the
    // episode title after the number: its S01E03 is Hades, cider's E04, and
    // its S01E04 Orpheus, cider's E13.
    #[tokio::test]
    async fn an_episode_pack_push_keeps_the_file_whose_title_names_a_covered_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_titled_series_episodes(
            &storage,
            1,
            &[
                (3, Some("Prometheus, The Rebel of Olympus")),
                (4, Some("Hades, A Reluctant King")),
                (13, Some("Orpheus, A Hymn of Impossible Love")),
            ],
        )
        .await;
        let torrent = item_torrent(
            &storage,
            "Great.Greek.Myths.2015.S01.1080p.ROKU.WEB-DL",
            &[
                (
                    &["Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL.AAC2.0.H.264.mkv"],
                    10,
                ),
                (
                    &["Great.Greek.Myths.2015.S01E04.Orpheus.An.Hymn.of.Impossible.Love.1080p.ROKU.WEB-DL.AAC2.0.H.264.mkv"],
                    10,
                ),
            ],
        )
        .await;

        push_episode_pack(
            &storage,
            &torrent.download_url,
            series_id,
            vec![episodes[1]],
        )
        .await
        .expect("the pack is grabbed");

        assert_eq!(
            vec![format!("hash={QBIT_HASH}&id=1&priority=0")],
            torrent
                .prio
                .lock()
                .expect("the file selection capture is not poisoned")
                .clone(),
            "covering E04 keeps the Hades file, numbered E03, and skips the Orpheus file, numbered E04",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn manual_album_grab_of_a_single_album_downloads_whole() {
        grab_downloads_whole(&[(&["01 - Track 1.flac"], 10), (&["02 - Track 2.flac"], 10)]).await;
    }

    #[tokio::test]
    async fn manual_album_grab_of_a_single_album_with_an_extra_track_downloads_whole() {
        grab_downloads_whole(&[
            (&["01 - Track 1.flac"], 10),
            (&["02 - Track 2.flac"], 10),
            (&["03 - Bonus Beat.flac"], 10),
        ])
        .await;
    }

    #[tokio::test]
    async fn an_album_scoped_grab_of_a_torrent_holding_other_albums_downloads_whole() {
        grab_downloads_whole(&[
            (&["Animals", "01 - Track 1.flac"], 10),
            (&["Animals", "02 - Track 2.flac"], 10),
            (&["Meddle", "01 - Echoes.flac"], 10),
        ])
        .await;
    }

    #[tokio::test]
    async fn an_album_scoped_grab_with_a_bonus_audio_subfolder_downloads_whole() {
        grab_downloads_whole(&[
            (&["01 - Track 1.flac"], 10),
            (&["02 - Track 2.flac"], 10),
            (&["Bonus", "01 - Bonus Beat.flac"], 10),
        ])
        .await;
    }

    #[tokio::test]
    async fn an_album_scoped_grab_with_scans_and_an_extra_track_downloads_whole() {
        grab_downloads_whole(&[
            (&["01 - Track 1.flac"], 10),
            (&["02 - Track 2.flac"], 10),
            (&["03 - Bonus Beat.flac"], 10),
            (&["Scans", "front.jpg"], 10),
        ])
        .await;
    }

    #[tokio::test]
    async fn an_album_scoped_grab_with_disc_folders_and_scans_downloads_whole() {
        grab_downloads_whole(&[
            (&["CD1", "01 - Track 1.flac"], 10),
            (&["CD1", "02 - Track 2.flac"], 10),
            (&["CD2", "01 - Bonus Beat.flac"], 10),
            (&["Scans", "front.jpg"], 10),
        ])
        .await;
    }

    async fn grab_downloads_whole(files: &[(&[&str], u64)]) {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;

        let server = qbit_add_mock().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/filePrio"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/start"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;

        // A single-album torrent: root "Animals", its files directly under it —
        // the matched folder is the whole torrent, so NOT a pack.
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/album.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                pack_torrent_bytes("Animals", files),
                "application/x-bittorrent",
            ))
            .mount(&tracker)
            .await;
        let download_url = format!("{}/dl/album.torrent", tracker.uri());

        let ack = SearchService::new(&storage, dialling_cache())
            .grab_album(
                &GrabRelease {
                    release_id: "albumid".to_owned(),
                    title: "Pink Floyd - Animals".to_owned(),
                    download_url,
                    indexer: None,
                },
                album_id,
                ReleaseOrigin::AlbumSearch,
                100,
            )
            .await
            .expect("single-album grab");
        assert_eq!("grabbed", ack.status);
        // filePrio / resume `expect(0)` are verified on the server's drop.
        storage.close().await;
    }

    #[test]
    fn rank_releases_keeps_the_first_copy_then_orders_by_score_and_protocol() {
        let scored = |id: &str, protocol: ReleaseProtocol, total: i32| super::ReleaseView {
            protocol,
            score: super::ScoreView {
                total,
                components: std::collections::BTreeMap::new(),
            },
            ..album_candidate(id, &format!("magnet:?xt=urn:btih:{id}"))
        };
        let mut views = vec![
            scored("twice", ReleaseProtocol::Torrent, 100),
            scored("torrent", ReleaseProtocol::Torrent, 200),
            scored("twice", ReleaseProtocol::Torrent, 300),
            scored("usenet", ReleaseProtocol::Usenet, 200),
        ];

        super::rank_releases(&mut views);

        assert_eq!(
            vec![("usenet", 200), ("torrent", 200), ("twice", 100)],
            views
                .iter()
                .map(|view| (view.release_id.as_str(), view.score.total))
                .collect::<Vec<_>>(),
            "the later copy of `twice` is dropped, then Usenet wins the tie at 200",
        );
    }

    #[tokio::test]
    async fn rank_releases_puts_a_clean_copy_before_a_multi_one_of_equal_score() {
        const MULTI: &str = "Dune.2021.MULTi.2160p.WEB-DL.DDP5.1-DDD";
        const CLEAN: &str = "Dune.2021.2160p.WEB-DL.DDP5.1-CCC";
        let TestStorage { storage, dir: _dir } = storage().await;
        let blocklist = storage
            .blocklist()
            .release_ids()
            .await
            .expect("the blocklist reads");
        let names = HashMap::new();
        let view = |title: &str| {
            super::ReleaseView::from_ranked(
                &usenet_4k(title),
                &names,
                &blocklist,
                super::Barred::AnyEntry,
            )
        };
        let mut views = vec![view(MULTI), view(CLEAN)];

        super::rank_releases(&mut views);

        assert_eq!(
            vec![CLEAN, MULTI],
            views
                .iter()
                .map(|view| view.title.as_str())
                .collect::<Vec<_>>(),
            "a picker lists a clean copy before a MULTi one of equal score and quality",
        );
        storage.close().await;
    }

    fn usenet_4k(title: &str) -> super::RankedRelease {
        super::RankedRelease {
            release: Release {
                title: title.to_owned(),
                download_url: Url::parse(&format!("https://indexer.invalid/{title}.nzb"))
                    .expect("the fixture link parses"),
                protocol: ReleaseProtocol::Usenet,
                size_bytes: 1,
                seeders: None,
                leechers: None,
                published_at: Timestamp::UNIX_EPOCH,
                categories: BTreeSet::new(),
                source_signals: None,
                audio: None,
                imdb_id: None,
            },
            parsed: cider_parser::parse(title),
            score: super::MatchScore {
                total: 1040,
                components: std::collections::BTreeMap::from([
                    ("availability", 20),
                    ("source", 20),
                    ("tier", 1000),
                ]),
            },
            tier: Some(QualityTier::WebDl2160p),
            served_by: IndexerId::new(1),
            indexers: BTreeSet::from([IndexerId::new(1)]),
            unmatched_reason: None,
        }
    }

    fn album_candidate(id: &str, url: &str) -> super::ReleaseView {
        super::ReleaseView {
            release_id: id.to_owned(),
            title: format!("Pink Floyd - Animals {id}"),
            download_url: url.to_owned(),
            protocol: ReleaseProtocol::Torrent,
            size_bytes: 100,
            seeders: Some(10),
            leechers: None,
            quality: "flac".to_owned(),
            published_at: 0,
            categories: vec![3040],
            served_by: "primary".to_owned(),
            indexers: vec!["primary".to_owned()],
            score: super::ScoreView {
                total: 1,
                components: std::collections::BTreeMap::new(),
            },
            source_signals: None,
            imdb_id: None,
            source: None,
            languages: None,
            expected_audio_count: None,
            soulseek_match: None,
            pack_files: None,
            track_file: None,
            nzb: None,
            audio_extensions: None,
            pack: false,
            blocklisted: false,
        }
    }

    async fn mount_torrent_file(
        server: &MockServer,
        at_path: &str,
        bytes: Vec<u8>,
        delay: std::time::Duration,
    ) {
        Mock::given(method("GET"))
            .and(path(at_path))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(bytes, "application/x-bittorrent")
                    .set_delay(delay),
            )
            .mount(server)
            .await;
    }

    fn animals() -> super::ExpectedAlbum {
        super::ExpectedAlbum {
            track_titles: vec!["Track 1".to_owned(), "Track 2".to_owned()],
        }
    }

    fn whole_album() -> Vec<u8> {
        pack_torrent_bytes(
            "Animals",
            &[(&["01 - Track 1.flac"], 10), (&["02 - Track 2.flac"], 10)],
        )
    }

    // A `.torrent` holding only one of the album's tracks — too small to be it.
    fn one_track() -> Vec<u8> {
        pack_torrent_bytes("Animals", &[(&["01 - Track 1.flac"], 10)])
    }

    async fn mount_counted_torrent(server: &MockServer, at_path: &str, bytes: Vec<u8>, times: u64) {
        Mock::given(method("GET"))
            .and(path(at_path))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(bytes, "application/x-bittorrent"),
            )
            .expect(times)
            .mount(server)
            .await;
    }

    fn verified_at() -> Timestamp {
        Timestamp::from_second(10_000).expect("a fixed timestamp is representable")
    }

    // The picker is offered every album-scoped candidate verification did not
    // prove wrong, in rank order and unplanned: a torrent holding the album (a
    // multi-disc rip included), a magnet on its name, and a torrent whose file
    // list could not be read — only the torrent too small to be the album goes.
    #[tokio::test]
    async fn verify_album_candidates_offers_the_picker_every_candidate_not_proven_wrong() {
        use std::time::Duration;
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        mount_torrent_file(&tracker, "/whole.torrent", whole_album(), Duration::ZERO).await;
        mount_torrent_file(&tracker, "/singles.torrent", one_track(), Duration::ZERO).await;
        mount_torrent_file(
            &tracker,
            "/discs.torrent",
            pack_torrent_bytes(
                "Animals",
                &[
                    (&["CD1", "01 - Track 1.flac"], 10),
                    (&["CD2", "01 - Track 2.flac"], 10),
                ],
            ),
            Duration::ZERO,
        )
        .await;
        let at = |slug: &str| format!("{}/{slug}.torrent", tracker.uri());
        let whole = album_candidate("whole", &at("whole"));
        let magnet = album_candidate("magnet", "magnet:?xt=urn:btih:animals");
        let discs = album_candidate("discs", &at("discs"));
        let unserved = album_candidate("unserved", &at("unserved"));
        let candidates = vec![
            whole.clone(),
            album_candidate("singles", &at("singles")),
            magnet.clone(),
            discs.clone(),
            unserved.clone(),
        ];

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                candidates,
                &animals(),
                verified_at(),
                None,
                VerifyFor::Picker,
            )
            .await;

        assert_eq!(
            vec![whole, magnet, discs, unserved],
            kept,
            "everything but the torrent too small to be the album is offered, in rank order",
        );
        storage.close().await;
    }

    // A grab never trusts a torrent it could not check: one whose fetch is
    // still running when the budget runs out is dropped, and none is started
    // after it. The pass answers at its budget, not when the slow tracker does.
    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_drops_what_it_could_not_check_in_time() {
        use std::time::Duration;
        const BUDGET: Duration = Duration::from_secs(2);
        const STALL: Duration = Duration::from_secs(10);
        let TestStorage { storage, dir: _dir } = storage().await;
        let slow = MockServer::start().await;
        let prompt = MockServer::start().await;
        mount_torrent_file(&slow, "/stalled.torrent", whole_album(), STALL).await;
        mount_counted_torrent(&prompt, "/prompt.torrent", whole_album(), 0).await;
        let candidates = vec![
            album_candidate("stalled", &format!("{}/stalled.torrent", slow.uri())),
            album_candidate("prompt", &format!("{}/prompt.torrent", prompt.uri())),
        ];

        let started = std::time::Instant::now();
        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                candidates,
                &animals(),
                verified_at(),
                Some(BUDGET),
                VerifyFor::Grab,
            )
            .await;
        let elapsed = started.elapsed();

        assert!(
            kept.is_empty(),
            "nothing unchecked survives a grab's pass: {kept:?}"
        );
        assert!(
            elapsed < Duration::from_secs(6),
            "the pass answers at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
        );
        storage.close().await;
    }

    // An automatic grab takes the top candidate only, so its pass checks the
    // candidates in rank order and stops at the first that holds the album: a
    // torrent ranked below it is never fetched.
    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_stops_at_the_first_torrent_holding_the_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        mount_counted_torrent(&tracker, "/singles.torrent", one_track(), 1).await;
        mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 1).await;
        mount_counted_torrent(&tracker, "/discs.torrent", whole_album(), 0).await;
        let at = |slug: &str| format!("{}/{slug}.torrent", tracker.uri());
        let whole = album_candidate("whole", &at("whole"));
        let candidates = vec![
            album_candidate("singles", &at("singles")),
            whole.clone(),
            album_candidate("discs", &at("discs")),
        ];

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(candidates, &animals(), verified_at(), None, VerifyFor::Grab)
            .await;

        assert_eq!(
            vec![whole],
            kept,
            "the grab gets the first torrent holding the album and nothing below it",
        );
        // Each mock's `expect` verifies on drop: `discs` was never fetched.
        storage.close().await;
    }

    #[tokio::test]
    async fn the_track_search_keeps_no_torrent_whose_track_file_its_retag_cannot_write() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        let listing = |track_file: &str| {
            pack_torrent_bytes(
                "Compilation",
                &[(&["01 - Another Song.flac"], 10), (&[track_file], 10)],
            )
        };
        mount_counted_torrent(&tracker, "/ogg.torrent", listing("02 - Track 2.ogg"), 1).await;
        mount_counted_torrent(&tracker, "/flac.torrent", listing("02 - Track 2.flac"), 1).await;
        let service = SearchService::new(&storage, dialling_cache());
        let track = super::ExpectedAlbum {
            track_titles: vec!["Track 2".to_owned()],
        };
        let track_search = |slug: &str| {
            service.verify(
                vec![album_candidate(
                    slug,
                    &format!("{}/{slug}.torrent", tracker.uri()),
                )],
                &track,
                verified_at(),
                None,
                super::Fit::Track,
                VerifyFor::Grab,
            )
        };

        let (ogg, flac) = (track_search("ogg").await, track_search("flac").await);

        assert_eq!(
            (Vec::new(), vec![Some("02 - Track 2.flac".to_owned())]),
            (
                ogg.into_iter()
                    .map(|kept| kept.track_file)
                    .collect::<Vec<_>>(),
                flac.into_iter()
                    .map(|kept| kept.track_file)
                    .collect::<Vec<_>>(),
            ),
            "the Ogg copy is not kept; the FLAC copy is, with its track file",
        );
        storage.close().await;
    }

    // The engine's pick passes over a copy its indexer reports no seeders for
    // while a seeded one is left, so a grab's pass must not stop at an
    // unseeded copy: it keeps looking and hands both on, in rank order.
    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_looks_past_an_unseeded_copy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let unseeded = super::ReleaseView {
            seeders: Some(0),
            ..album_candidate("unseeded", "magnet:?xt=urn:btih:unseeded")
        };
        let seeded = album_candidate("seeded", "magnet:?xt=urn:btih:seeded");

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![unseeded.clone(), seeded.clone()],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Grab,
            )
            .await;

        assert_eq!(
            vec![unseeded, seeded],
            kept,
            "the pass goes on past the unseeded copy to the seeded one",
        );
        storage.close().await;
    }

    // Prowlarr and Jackett answer the link of a magnet-only tracker's release
    // with a redirect to its magnet: a grab's pass takes that link on its name,
    // as it would the magnet, and fetches nothing ranked below it.
    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_keeps_a_torrent_link_redirecting_to_a_magnet() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/1/download"))
            .respond_with(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET))
            .expect(1)
            .mount(&tracker)
            .await;
        mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 0).await;
        let redirected = album_candidate("redirected", &format!("{}/1/download", tracker.uri()));
        let candidates = vec![
            redirected.clone(),
            album_candidate("whole", &format!("{}/whole.torrent", tracker.uri())),
        ];

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(candidates, &animals(), verified_at(), None, VerifyFor::Grab)
            .await;

        assert_eq!(
            vec![redirected],
            kept,
            "the grab takes the link redirecting to a magnet on its name and checks nothing below it",
        );
        // Each mock's `expect` verifies on drop: `whole` was never fetched.
        storage.close().await;
    }

    // A pack is proven only by its file list, and a magnet has none: a
    // `.torrent` link redirecting to a magnet is never a pack, in either pass.
    #[tokio::test]
    async fn verify_pack_candidates_drops_a_torrent_link_redirecting_to_a_magnet() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/1/download"))
            .respond_with(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET))
            .expect(2)
            .mount(&tracker)
            .await;
        let redirected = album_candidate("redirected", &format!("{}/1/download", tracker.uri()));
        let service = SearchService::new(&storage, dialling_cache());

        let mut kept = Vec::new();
        for purpose in [VerifyFor::Grab, VerifyFor::Picker] {
            kept.extend(
                service
                    .verify_pack_candidates(
                        vec![redirected.clone()],
                        &animals(),
                        verified_at(),
                        None,
                        purpose,
                    )
                    .await,
            );
        }

        assert!(
            kept.is_empty(),
            "neither pass keeps the magnet as a pack: {kept:?}"
        );
        // The link's `expect(2)` verifies on drop: each pass fetched it once.
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_pack_candidates_keeps_only_packs_containing_the_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        mount_torrent_file(
            &server,
            "/pack.torrent",
            pack_torrent_bytes(
                "Pink Floyd Discography",
                &[
                    (&["Wish You Were Here", "01 - Have a Cigar.flac"], 10),
                    (&["Animals", "01 - Track 1.flac"], 10),
                    (&["Animals", "02 - Track 2.flac"], 10),
                ],
            ),
            std::time::Duration::ZERO,
        )
        .await;
        mount_torrent_file(
            &server,
            "/other.torrent",
            pack_torrent_bytes("Other", &[(&["Meddle", "01 - Echoes.flac"], 10)]),
            std::time::Duration::ZERO,
        )
        .await;
        let pack = album_candidate("pack", &format!("{}/pack.torrent", server.uri()));
        let candidates = vec![
            pack.clone(),
            album_candidate("other", &format!("{}/other.torrent", server.uri())),
        ];

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_pack_candidates(
                candidates,
                &animals(),
                verified_at(),
                None,
                VerifyFor::Picker,
            )
            .await;

        assert_eq!(
            vec![super::ReleaseView {
                pack: true,
                pack_files: WantedFiles::new(vec![
                    "Animals/01 - Track 1.flac".to_owned(),
                    "Animals/02 - Track 2.flac".to_owned(),
                ]),
                ..pack
            }],
            kept,
            "only the pack holding the album survives, a pack carrying the album's files",
        );
        storage.close().await;
    }

    // Both indexers answer the artist query: the Usenet one with another album
    // of the artist, which ranks first.
    #[tokio::test]
    async fn the_artist_pack_fallback_reads_no_nzb_and_asks_no_usenet_indexer() {
        const PACK: &str = "Pink Floyd - Discography [FLAC]";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let usenet = MockServer::start().await;
        let tracker = MockServer::start().await;
        // Two indexers on one host have no single owner of a link, so nothing would be fetched.
        let tracker_url = format!("http://localhost:{}", tracker.address().port());
        for (kind, server, url, title, file) in [
            (
                TrackerKind::Newznab,
                &usenet,
                usenet.uri(),
                "Pink Floyd - Meddle [FLAC]",
                "meddle.nzb",
            ),
            (
                TrackerKind::Torznab,
                &tracker,
                tracker_url,
                PACK,
                "pack.torrent",
            ),
        ] {
            let item = music_item(title, &format!("{url}/{file}"));
            artist_only_indexer(&storage, kind, server, &url, &item).await;
        }
        Mock::given(method("GET"))
            .and(path("/meddle.nzb"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(nzb_naming(&["01 - Echoes.flac"]), "application/x-nzb"),
            )
            .mount(&usenet)
            .await;
        mount_torrent_file(
            &tracker,
            "/pack.torrent",
            pack_torrent_bytes(
                "Pink Floyd Discography",
                &[
                    (&["Animals", "01 - Track 1.flac"], 10),
                    (&["Animals", "02 - Track 2.flac"], 10),
                    (&["Meddle", "01 - Echoes.flac"], 10),
                ],
            ),
            Duration::ZERO,
        )
        .await;
        let judged = JudgedReleases::new(Vec::new());

        let mut kept = Vec::new();
        for purpose in [
            CandidatesFor::Grab {
                judged: &judged,
                deadline: None,
            },
            CandidatesFor::Picker {
                budget: Duration::from_secs(20),
                grace: Duration::from_secs(2),
            },
        ] {
            kept.push(animals_found(&storage, album_id, purpose).await);
        }

        let the_pack = vec![(PACK.to_owned(), true)];
        let the_album_asked = format!("/api {ANIMALS_QUERY}");
        assert_eq!(
            (
                vec![the_pack.clone(), the_pack],
                vec![the_album_asked.clone(), the_album_asked],
            ),
            (kept, requests_with_query(&usenet).await),
            "the loop and the picker each keep the torrent pack; the Usenet indexer is asked for \
             the album alone and none of its NZBs is fetched",
        );
        storage.close().await;
    }

    // An indexer at `url` that finds nothing for the album and `item` for its artist.
    async fn artist_only_indexer(
        storage: &Storage,
        kind: TrackerKind,
        server: &MockServer,
        url: &str,
        item: &str,
    ) {
        for (query, items) in [(ANIMALS_QUERY, ""), (PINK_FLOYD_QUERY, item)] {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("q", query))
                .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                    r#"<?xml version="1.0"?><rss><channel>{items}</channel></rss>"#
                )))
                .mount(server)
                .await;
        }
        storage
            .indexers()
            .create(&test_util::new_indexer(
                &kind.to_string(),
                kind,
                &format!("{url}/api"),
                &[3040],
            ))
            .await
            .expect("create indexer");
    }

    // The title and pack mark of each candidate kept for Pink Floyd's *Animals*.
    async fn animals_found(
        storage: &Storage,
        album_id: i64,
        purpose: CandidatesFor<'_>,
    ) -> Vec<(String, bool)> {
        let target = SearchTarget::for_library(["Pink Floyd".to_owned(), "Animals".to_owned()]);
        SearchService::new(storage, dialling_cache())
            .album_candidates(
                &AlbumRequest {
                    album: TitledAlbum {
                        artist: "Pink Floyd",
                        title: "Animals",
                        release_type: ReleaseType::Album,
                    },
                    album_id,
                    credit: &credited("Pink Floyd"),
                    album_query: ANIMALS_QUERY,
                    album_target: &target,
                    artist_query: PINK_FLOYD_QUERY,
                    artist_target: &target,
                    categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                    profile: &QualityProfile {
                        upgrade_allowed: false,
                        ..test_util::quality_profile(
                            "music",
                            MediaType::Music,
                            &[QualityTier::Flac],
                            QualityTier::Flac,
                        )
                    },
                    held: &HashSet::new(),
                    purpose,
                },
                verified_at(),
            )
            .await
            .expect("the album search")
            .kept
            .into_iter()
            .map(|release| (release.title, release.pack))
            .collect()
    }

    fn music_item(title: &str, link: &str) -> String {
        format!(
            r#"<item>
                <title>{title}</title>
                <enclosure url="{link}" length="1000"/>
                <pubDate>{}</pubDate>
                <newznab:attr name="category" value="3040"/>
            </item>"#,
            rfc2822::to_string(&Timestamp::now().to_zoned(TimeZone::UTC))
                .expect("an rfc 2822 date"),
        )
    }

    // Each request's path, followed by its `q` when it carries one.
    async fn requests_with_query(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(name, _value)| name == "q")
                    .map_or_else(
                        || request.url.path().to_owned(),
                        |(_name, query)| format!("{} {query}", request.url.path()),
                    )
            })
            .collect()
    }

    #[tokio::test]
    async fn the_album_search_sends_soulseek_its_own_spelling_and_torrents_the_scene_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_two_tracks(&storage).await;
        let slskd = settled_slskd_mock().await;
        seed_soulseek_indexer_with(&storage, &slskd, Vec::new()).await;
        let torznab = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"<?xml version="1.0"?><rss><channel></channel></rss>"#),
            )
            .mount(&torznab)
            .await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "torznab",
                TrackerKind::Torznab,
                &format!("{}/api", torznab.uri()),
                &[3040],
            ))
            .await
            .expect("create the torznab indexer");
        let target = SearchTarget::for_library([
            "Brock Berrigan".to_owned(),
            "April's Neck Brace".to_owned(),
        ]);

        SearchService::new(&storage, dialling_cache())
            .album_candidates(
                &AlbumRequest {
                    album: TitledAlbum {
                        artist: "Brock Berrigan",
                        title: "April's Neck Brace",
                        release_type: ReleaseType::Album,
                    },
                    album_id,
                    credit: &credited("Brock Berrigan"),
                    album_query: "Brock Berrigan Aprils Neck Brace",
                    album_target: &target,
                    artist_query: "Brock Berrigan",
                    artist_target: &target,
                    categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                    profile: &profile(),
                    held: &HashSet::new(),
                    purpose: CandidatesFor::Grab {
                        judged: &JudgedReleases::new(Vec::new()),
                        deadline: None,
                    },
                },
                verified_at(),
            )
            .await
            .expect("the album search");

        let soulseek_texts: Vec<String> = slskd
            .received_requests()
            .await
            .expect("the slskd mock records requests")
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .filter_map(|request| {
                serde_json::from_slice::<serde_json::Value>(&request.body)
                    .ok()
                    .and_then(|body| body["searchText"].as_str().map(str::to_owned))
            })
            .collect();
        let torrent_queries: Vec<String> = torznab
            .received_requests()
            .await
            .expect("the torznab mock records requests")
            .iter()
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(name, _value)| name == "q")
                    .map(|(_name, query)| query.into_owned())
            })
            .collect();
        assert_eq!(
            (
                vec!["Brock Berrigan Neck Brace".to_owned()],
                vec![
                    "Brock Berrigan Aprils Neck Brace".to_owned(),
                    "Brock Berrigan".to_owned(),
                ],
            ),
            (soulseek_texts, torrent_queries),
            "slskd is asked without the word holding an apostrophe; the torrent search keeps \
             the scene spelling, then falls back to the artist",
        );
        storage.close().await;
    }

    #[test]
    fn a_soulseek_row_is_searched_only_for_music() {
        let searched = |media| {
            [
                TrackerKind::Soulseek,
                TrackerKind::Torznab,
                TrackerKind::Newznab,
            ]
            .map(|kind| super::searched_for(media, kind))
        };
        assert_eq!(
            [[false, true, true], [false, true, true], [true, true, true]],
            [MediaType::Movies, MediaType::Tv, MediaType::Music].map(searched),
        );
    }

    #[test]
    fn a_release_link_reads_as_its_grab_sends_it() {
        let link = "http://indexer.example/get/1";
        let of = |url: &str, protocol: ReleaseProtocol| {
            super::ReleaseView {
                protocol,
                ..album_candidate("one", url)
            }
            .release_url()
            .expect("the link parses")
        };

        assert!(
            matches!(
                (
                    of(link, ReleaseProtocol::Usenet),
                    of(link, ReleaseProtocol::Torrent),
                    of("magnet:?xt=urn:btih:one", ReleaseProtocol::Usenet),
                ),
                (
                    ReleaseUrl::NzbFile { url: nzb, content: None },
                    ReleaseUrl::TorrentFile { url: torrent, content: None },
                    ReleaseUrl::Magnet(_),
                ) if nzb.as_str() == link && torrent.as_str() == link
            ),
            "a Usenet release's http link is its NZB; any other link reads as it parses",
        );
    }

    // A Usenet release's http(s) link is its NZB, so neither pass fetches it
    // as a `.torrent` for a file-list check (spending an indexer grab call on
    // a fetch that can only fail): it is not a torrent candidate at all.
    #[tokio::test]
    async fn a_usenet_release_is_checked_through_its_nzb_never_as_a_torrent() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        let other_album = nzb_naming(&["01 - Other 1.flac", "02 - Other 2.flac"]);
        mount_counted_nzb(&indexer, "/usenet.nzb", other_album, 2).await;
        mount_counted_torrent(&indexer, "/whole.torrent", whole_album(), 2).await;
        let usenet = usenet_candidate("usenet", &format!("{}/usenet.nzb", indexer.uri()));
        let whole = album_candidate("whole", &format!("{}/whole.torrent", indexer.uri()));
        let service = SearchService::new(&storage, dialling_cache());

        let mut kept = Vec::new();
        for purpose in [VerifyFor::Grab, VerifyFor::Picker] {
            kept.push(
                service
                    .verify_album_candidates(
                        vec![usenet.clone(), whole.clone()],
                        &animals(),
                        verified_at(),
                        None,
                        purpose,
                    )
                    .await,
            );
        }

        assert_eq!(
            vec![vec![whole.clone()], vec![whole]],
            kept,
            "both passes read the NZB, which names another album, and keep the torrent",
        );
        // Each mock's `expect` verifies on drop: the NZB link was fetched once a pass,
        // never through the torrent fetch, which would refuse its bytes.
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_keeps_an_nzb_whose_files_hold_the_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        let body = nzb_naming(&["01 - Track 1.flac", "02 - Track 2.flac", "Animals.nfo"]);
        mount_counted_nzb(&indexer, "/animals.nzb", body.clone(), 1).await;
        let usenet = usenet_candidate("usenet", &format!("{}/animals.nzb", indexer.uri()));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![usenet.clone()],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Grab,
            )
            .await;

        assert_eq!(
            vec![super::ReleaseView {
                nzb: Some(bytes::Bytes::from(body)),
                ..usenet
            }],
            kept,
            "the NZB naming the album's files is kept, carrying the bytes its check read",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_drops_an_nzb_whose_files_are_another_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        mount_counted_nzb(
            &indexer,
            "/singles.nzb",
            nzb_naming(&["01 - Track 1.flac", "Animals.nfo"]),
            1,
        )
        .await;
        let usenet = usenet_candidate("usenet", &format!("{}/singles.nzb", indexer.uri()));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![usenet],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Grab,
            )
            .await;

        assert_eq!(
            Vec::<super::ReleaseView>::new(),
            kept,
            "an NZB whose files cannot hold the album is dropped",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_keeps_an_archived_nzb_on_its_name() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        let body = nzb_naming(&["animals.part01.rar", "animals.part02.rar", "animals.par2"]);
        mount_counted_nzb(&indexer, "/archived.nzb", body.clone(), 1).await;
        let usenet = usenet_candidate("usenet", &format!("{}/archived.nzb", indexer.uri()));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![usenet.clone()],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Grab,
            )
            .await;

        assert_eq!(
            vec![super::ReleaseView {
                nzb: Some(bytes::Bytes::from(body)),
                ..usenet
            }],
            kept,
            "an NZB naming no audio file is judged by its name, as a magnet is, and the grab \
             sends the bytes the check read",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_album_candidates_offers_the_picker_an_nzb_it_could_not_fetch_without_its_bytes()
    {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/failing.nzb"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&indexer)
            .await;
        mount_counted_nzb(
            &indexer,
            "/animals.nzb",
            nzb_naming(&["01 - Track 1.flac", "02 - Track 2.flac"]),
            1,
        )
        .await;
        let failing = usenet_candidate("failing", &format!("{}/failing.nzb", indexer.uri()));
        let held = usenet_candidate("held", &format!("{}/animals.nzb", indexer.uri()));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![failing.clone(), held.clone()],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Picker,
            )
            .await;

        assert_eq!(
            vec![failing, held],
            kept,
            "the picker is offered the NZB it could not read and the one holding the album, \
             neither carrying bytes, since a picker's views cross the wire",
        );
        storage.close().await;
    }

    #[test]
    fn an_nzb_never_requested_counts_as_unchecked_never_as_unread() {
        let verdict = |dialled: bool, checked: super::Checked| super::ListingVerdict {
            rank: 0,
            checked,
            nzb: Some(super::NzbCheck {
                origin: "https://indexer.invalid".to_owned(),
                dialled,
            }),
        };
        let unread =
            || super::Checked::Unread(album_candidate("a", "https://indexer.invalid/a.nzb"));
        let mut checks = super::NzbChecks::default();

        for checked in [
            verdict(true, unread()),
            verdict(false, unread()),
            verdict(false, super::Checked::Refused),
            verdict(true, super::Checked::Wrong),
        ] {
            checks.count(&checked);
        }

        assert_eq!(
            (0, 1, 1, 2),
            (checks.kept, checks.wrong, checks.unread, checks.unchecked),
            "only a requested NZB counts among the outcomes that spend a download",
        );
    }

    #[tokio::test]
    async fn nzb_and_torrent_fetches_share_the_candidate_budget() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        let half = super::MAX_PACK_CANDIDATES / 2;
        let mut candidates = Vec::new();
        for index in 0..half {
            let slug = format!("nzb-{index}");
            mount_counted_nzb(
                &indexer,
                &format!("/{slug}.nzb"),
                nzb_naming(&["01 - Other 1.flac", "02 - Other 2.flac"]),
                1,
            )
            .await;
            candidates.push(usenet_candidate(
                &slug,
                &format!("{}/{slug}.nzb", indexer.uri()),
            ));
            let slug = format!("torrent-{index}");
            mount_counted_torrent(&indexer, &format!("/{slug}.torrent"), one_track(), 1).await;
            candidates.push(album_candidate(
                &slug,
                &format!("{}/{slug}.torrent", indexer.uri()),
            ));
        }
        mount_counted_nzb(
            &indexer,
            "/beyond.nzb",
            nzb_naming(&["01 - Track 1.flac", "02 - Track 2.flac"]),
            0,
        )
        .await;
        candidates.push(usenet_candidate(
            "beyond",
            &format!("{}/beyond.nzb", indexer.uri()),
        ));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(candidates, &animals(), verified_at(), None, VerifyFor::Grab)
            .await;

        assert_eq!(
            Vec::<super::ReleaseView>::new(),
            kept,
            "a grab's pass fetches MAX_PACK_CANDIDATES lists of either kind and none past them",
        );
        // Each mock's `expect` verifies on drop: the candidate past the budget was never fetched.
        storage.close().await;
    }

    fn usenet_candidate(id: &str, url: &str) -> super::ReleaseView {
        super::ReleaseView {
            protocol: ReleaseProtocol::Usenet,
            seeders: None,
            ..album_candidate(id, url)
        }
    }

    fn nzb_naming(names: &[&str]) -> Vec<u8> {
        let files = names
            .iter()
            .map(|name| {
                format!(
                    "<file poster=\"p@example.invalid\" subject=\"[1/1] - &quot;{name}&quot; yEnc (1/1)\">\
                     <segments><segment bytes=\"1\" number=\"1\">s@news.example.invalid</segment></segments></file>"
                )
            })
            .collect::<Vec<_>>()
            .concat();
        format!("<?xml version=\"1.0\"?><nzb>{files}</nzb>").into_bytes()
    }

    async fn mount_counted_nzb(server: &MockServer, at_path: &str, bytes: Vec<u8>, times: u64) {
        Mock::given(method("GET"))
            .and(path(at_path))
            .respond_with(ResponseTemplate::new(200).set_body_raw(bytes, "application/x-nzb"))
            .expect(times)
            .mount(server)
            .await;
    }

    // A blocklisted candidate is never grabbed, so a grab's pass does not fetch
    // it; it keeps its place, so a search whose releases are all blocklisted
    // still reads as one.
    #[tokio::test]
    async fn verify_album_candidates_for_a_grab_does_not_fetch_a_blocklisted_torrent() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        mount_counted_torrent(&tracker, "/retired.torrent", whole_album(), 0).await;
        mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 1).await;
        let at = |slug: &str| format!("{}/{slug}.torrent", tracker.uri());
        let retired = super::ReleaseView {
            blocklisted: true,
            ..album_candidate("retired", &at("retired"))
        };
        let whole = album_candidate("whole", &at("whole"));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![retired.clone(), whole.clone()],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Grab,
            )
            .await;

        assert_eq!(
            vec![retired, whole],
            kept,
            "the blocklisted release keeps its place unfetched ahead of the verified one",
        );
        storage.close().await;
    }

    // The picker checks every tracker's candidates at once, so one tracker
    // stalling past the budget holds up none of the others; the release it
    // could not check in time is still offered — the operator chooses — while
    // the other tracker's torrent too small to be the album is proven wrong.
    #[tokio::test]
    async fn verify_album_candidates_offers_the_picker_what_it_could_not_check_in_time() {
        use std::time::Duration;
        const BUDGET: Duration = Duration::from_secs(2);
        const STALL: Duration = Duration::from_secs(10);
        let TestStorage { storage, dir: _dir } = storage().await;
        let slow = MockServer::start().await;
        let prompt = MockServer::start().await;
        mount_torrent_file(&slow, "/stalled.torrent", whole_album(), STALL).await;
        mount_counted_torrent(&prompt, "/whole.torrent", whole_album(), 1).await;
        mount_counted_torrent(&prompt, "/singles.torrent", one_track(), 1).await;
        let stalled = album_candidate("stalled", &format!("{}/stalled.torrent", slow.uri()));
        let whole = album_candidate("whole", &format!("{}/whole.torrent", prompt.uri()));
        let candidates = vec![
            stalled.clone(),
            whole.clone(),
            album_candidate("singles", &format!("{}/singles.torrent", prompt.uri())),
        ];

        let started = std::time::Instant::now();
        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                candidates,
                &animals(),
                verified_at(),
                Some(BUDGET),
                VerifyFor::Picker,
            )
            .await;
        let elapsed = started.elapsed();

        assert_eq!(
            vec![stalled, whole],
            kept,
            "the unchecked release is offered and the proven-wrong one is not",
        );
        assert!(
            elapsed < Duration::from_secs(6),
            "the picker answers at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
        );
        storage.close().await;
    }

    // The picker still offers a release it could not check, but not one whose
    // `.torrent` URL the egress policy refuses: no grab of it could ever be
    // fetched, so offering it would only set the operator up for a refusal.
    #[tokio::test]
    async fn verify_album_candidates_never_offers_a_torrent_the_egress_policy_refuses() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 0).await;
        let magnet = album_candidate("magnet", "magnet:?xt=urn:btih:animals");
        let candidates = vec![
            album_candidate("whole", &format!("{}/whole.torrent", tracker.uri())),
            magnet.clone(),
        ];

        let kept = SearchService::new(&storage, crate::AdapterCache::default())
            .verify_album_candidates(
                candidates,
                &animals(),
                verified_at(),
                None,
                VerifyFor::Picker,
            )
            .await;

        assert_eq!(
            vec![magnet],
            kept,
            "the loopback .torrent is refused without the private-egress opt-in",
        );
        // The tracker's `expect(0)` verifies on drop: nothing was dialled.
        storage.close().await;
    }

    // With the budget already spent nothing is fetched; a grab keeps only what
    // needs no fetch — the magnet — and the picker still offers the unchecked
    // torrent beside it.
    #[tokio::test]
    async fn verify_album_candidates_fetches_nothing_once_the_budget_is_spent() {
        use std::time::Duration;
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&tracker)
            .await;
        let whole = album_candidate("whole", &format!("{}/whole.torrent", tracker.uri()));
        let magnet = album_candidate("magnet", "magnet:?xt=urn:btih:animals");
        let service = SearchService::new(&storage, dialling_cache());

        for (purpose, expected) in [
            (VerifyFor::Grab, vec![magnet.clone()]),
            (VerifyFor::Picker, vec![whole.clone(), magnet.clone()]),
        ] {
            let kept = service
                .verify_album_candidates(
                    vec![whole.clone(), magnet.clone()],
                    &animals(),
                    verified_at(),
                    Some(Duration::ZERO),
                    purpose,
                )
                .await;
            assert_eq!(expected, kept, "what {purpose:?} keeps from a spent budget");
        }
        // The tracker's `expect(0)` verifies on drop: no fetch was started.
        storage.close().await;
    }

    // A deadline too far off to add to the clock is no deadline, not a panic.
    #[tokio::test]
    async fn verify_album_candidates_treats_an_unrepresentable_deadline_as_none() {
        use std::time::Duration;
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        mount_torrent_file(
            &tracker,
            "/whole.torrent",
            pack_torrent_bytes(
                "Animals",
                &[(&["01 - Track 1.flac"], 10), (&["02 - Track 2.flac"], 10)],
            ),
            Duration::ZERO,
        )
        .await;
        let whole = album_candidate("whole", &format!("{}/whole.torrent", tracker.uri()));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![whole.clone()],
                &animals(),
                Timestamp::from_second(10_000).expect("timestamp"),
                Some(Duration::MAX),
                VerifyFor::Grab,
            )
            .await;

        assert_eq!(
            vec![whole],
            kept,
            "the torrent is verified as with no deadline"
        );
        storage.close().await;
    }

    // One pass builds a cookie tracker's adapter once, so every candidate it
    // serves shares one session and one rate limit: two of its releases cost a
    // single login, not one each — the burst that trips captchas and lockouts.
    #[tokio::test]
    async fn verify_album_candidates_logs_in_to_a_cookie_tracker_once_per_pass() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/forum/login.php"))
            .respond_with(
                ResponseTemplate::new(302)
                    .append_header("location", "/forum/index.php")
                    .append_header("set-cookie", "bb_session=fresh; Path=/; HttpOnly")
                    .append_header("set-cookie", "bb_ssl=1; Path=/"),
            )
            .expect(1)
            .mount(&tracker)
            .await;
        Mock::given(method("GET"))
            .and(path("/forum/dl.php"))
            .and(header("cookie", "bb_session=fresh; bb_ssl=1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(whole_album(), "application/x-bittorrent"),
            )
            .expect(2)
            .mount(&tracker)
            .await;
        let indexer_id = storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::FormLogin(cider_core::FormLoginCredential::new(
                    "alice".to_owned(),
                    "hunter2".to_owned(),
                )),
                ..test_util::new_indexer(
                    "rut",
                    TrackerKind::Rutracker,
                    &format!("{}/", tracker.uri()),
                    &[2040],
                )
            })
            .await
            .expect("create the form-login tracker")
            .id;
        let first = album_candidate("first", &format!("{}/forum/dl.php?t=1", tracker.uri()));
        let second = album_candidate("second", &format!("{}/forum/dl.php?t=2", tracker.uri()));

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                vec![first.clone(), second.clone()],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Picker,
            )
            .await;

        assert_eq!(
            vec![first, second],
            kept,
            "both releases are verified through the one session",
        );
        assert!(
            storage
                .tracker_sessions()
                .get(indexer_id)
                .await
                .expect("the session read succeeds")
                .is_some(),
            "the session the pass logged in with is kept for the next fetch",
        );
        // The login mock's `expect(1)` verifies on drop: one login for both.
        storage.close().await;
    }

    // Every candidate's URL is judged before anything else, so the picker never
    // offers a `.torrent` no grab could fetch, even one the pass never reaches:
    // here the budget is already spent, and the last refused URL is also past
    // the candidate cap.
    #[tokio::test]
    async fn verify_album_candidates_never_offers_a_refused_torrent_it_did_not_reach() {
        use std::time::Duration;
        const REFUSED: &str = "http://169.254.169.254/animals.torrent";
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&tracker)
            .await;
        let permitted: Vec<super::ReleaseView> = (0..super::MAX_PACK_CANDIDATES)
            .map(|index| {
                album_candidate(
                    &format!("lan-{index}"),
                    &format!("{}/{index}.torrent", tracker.uri()),
                )
            })
            .collect();
        let candidates = std::iter::once(album_candidate("metadata", REFUSED))
            .chain(permitted.iter().cloned())
            .chain(std::iter::once(album_candidate("past-the-cap", REFUSED)))
            .collect();

        let kept = SearchService::new(&storage, dialling_cache())
            .verify_album_candidates(
                candidates,
                &animals(),
                verified_at(),
                Some(Duration::ZERO),
                VerifyFor::Picker,
            )
            .await;

        assert_eq!(
            permitted, kept,
            "only the URLs the policy permits are offered unchecked",
        );
        // The tracker's `expect(0)` verifies on drop: the spent budget fetched nothing.
        storage.close().await;
    }

    // When no single indexer owns a `.torrent`'s host — two enabled indexers
    // share it — no session may be applied, so nothing is fetched there: a grab
    // drops the candidate it could not read, and the picker offers it unread.
    #[tokio::test]
    async fn verify_album_candidates_fetches_nothing_from_a_host_two_indexers_share() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        mount_counted_torrent(&tracker, "/whole.torrent", whole_album(), 0).await;
        for name in ["first", "second"] {
            storage
                .indexers()
                .create(&test_util::new_indexer(
                    name,
                    TrackerKind::Torznab,
                    &format!("{}/api", tracker.uri()),
                    &[3040],
                ))
                .await
                .expect("create an indexer on the shared host");
        }
        let shared = album_candidate("shared", &format!("{}/whole.torrent", tracker.uri()));
        let service = SearchService::new(&storage, dialling_cache());

        for (purpose, expected) in [
            (VerifyFor::Grab, Vec::new()),
            (VerifyFor::Picker, vec![shared.clone()]),
        ] {
            let kept = service
                .verify_album_candidates(
                    vec![shared.clone()],
                    &animals(),
                    verified_at(),
                    None,
                    purpose,
                )
                .await;
            assert_eq!(
                expected, kept,
                "what {purpose:?} keeps from a host no single indexer owns",
            );
        }
        // The tracker's `expect(0)` verifies on drop: nothing was fetched.
        storage.close().await;
    }

    #[tokio::test]
    async fn a_non_torrent_grab_payload_is_rejected_before_enqueue() {
        // A tracker that answers a `.torrent` GET with a `200` HTML error
        // page (Cloudflare challenge, expired-passkey / login page, rate-limit
        // page) must not have that payload handed to qBittorrent as a torrent —
        // enqueue would fail opaquely with a 415. The fetch validates the bytes are
        // a bencoded metainfo file and fails visibly naming the served host +
        // content-type, so the operator sees WHICH indexer served garbage.
        let TestStorage { storage, dir: _dir } = storage().await;
        with_qbit(&storage, &qbit_add_mock().await).await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/1.torrent"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(
                    "<!doctype html><html><body>Attention Required! Cloudflare</body></html>"
                        .as_bytes(),
                    "text/html",
                ),
            )
            .mount(&tracker)
            .await;
        let download_url = format!("{}/dl/1.torrent", tracker.uri());

        let err = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Some.Album.2024".to_owned(),
                    download_url,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("a non-torrent payload must be rejected before enqueue");
        assert!(
            matches!(err, super::SearchServiceError::Fetch(_)),
            "expected a Fetch rejection, got {err:?}",
        );
        let msg = err.to_string();
        assert!(
            msg.contains("non-torrent payload") && msg.contains("text/html"),
            "message must name the payload problem and content-type, got: {msg}",
        );
        assert!(
            storage
                .grab_history()
                .list()
                .await
                .expect("list")
                .is_empty(),
            "a rejected fetch records no grab",
        );
        storage.close().await;
    }

    // The grab can only succeed if a match-time expectation persisted server-side reached the fail-closed gate — with no persisted row it is rejected before any of these mocks is hit.
    async fn slskd_mock(audio_files: usize) -> MockServer {
        let server = MockServer::start().await;
        let files: Vec<serde_json::Value> = (0..audio_files)
            .map(|n| serde_json::json!({"filename": format!("{n:02}.flac"), "size": 100}))
            .collect();
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "fileCount": audio_files,
                    "files": files,
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/transfers/downloads/batches"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                "failures": []
            })))
            .mount(&server)
            .await;
        server
    }

    fn folder_match(audio_files: u32, folder: &str) -> SoulseekMatch {
        SoulseekMatch::of_folders(audio_files, BTreeSet::from([folder.to_owned()]))
            .expect("a named folder makes a match")
    }

    async fn with_soulseek(storage: &Storage, server: &MockServer) {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("k".to_owned()),
                ..test_util::new_download_client(
                    "slskd",
                    DownloadClientKind::Soulseek,
                    &server.uri(),
                )
            })
            .await
            .expect("create soulseek client");
    }

    async fn client_id_of_kind(storage: &Storage, kind: DownloadClientKind) -> i64 {
        storage
            .download_clients()
            .list()
            .await
            .expect("list clients")
            .into_iter()
            .find(|record| record.kind == kind)
            .expect("a client of the requested kind")
            .id
    }

    #[tokio::test]
    async fn manual_grab_of_a_slsk_release_routes_to_the_soulseek_client() {
        // With BOTH a qBittorrent (first-enabled) and a Soulseek client
        // enabled, a manual grab of a slsk:// release must be enqueued on the
        // Soulseek client, never the first-enabled qBittorrent client, which
        // rejects a peer-folder with a typed "cannot service a peer-folder"
        // error.
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;
        let slskd = slskd_mock(2).await;
        with_soulseek(&storage, &slskd).await;
        storage
            .soulseek_expectations()
            .record(
                &[(
                    &super::release_id_of_url("slsk://peer/Album"),
                    &folder_match(2, "Album"),
                )],
                100,
            )
            .await
            .expect("persist the match-time expectation");

        let ack = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Some Artist - Some Album".to_owned(),
                    download_url: "slsk://peer/Album".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("a slsk:// grab must route to the soulseek client, not qBittorrent");
        assert_eq!("grabbed", ack.status);
        let soulseek_id = client_id_of_kind(&storage, DownloadClientKind::Soulseek).await;
        let history = storage.grab_history().list().await.expect("list");
        assert_eq!(
            soulseek_id, history[0].download_client,
            "the grab is recorded against the soulseek client, proving it was enqueued there",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn manual_grab_of_a_slsk_release_without_a_soulseek_client_is_rejected() {
        // Only a qBittorrent client is enabled. A slsk:// grab must fail with
        // a typed, operator-actionable error at routing — before any enqueue — not
        // qBittorrent's opaque adapter rejection.
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;

        let err = SearchService::new(&storage, crate::AdapterCache::default())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Some Artist - Some Album".to_owned(),
                    download_url: "slsk://peer/Album".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("a slsk:// grab with no soulseek client must be rejected");
        assert!(
            matches!(err, super::SearchServiceError::NoCapableClient(_)),
            "expected a typed capability-routing rejection, got {err:?}",
        );
        assert!(
            storage
                .grab_history()
                .list()
                .await
                .expect("list")
                .is_empty(),
            "no grab is recorded for an unserviceable release",
        );
        storage.close().await;
    }

    #[test]
    fn an_nzb_release_names_the_usenet_clients_it_needs() {
        let nzb = ReleaseUrl::NzbFile {
            url: Url::parse("http://indexer.example/get/1.nzb").expect("nzb url parses"),
            content: None,
        };
        assert_eq!(
            format!(
                "no enabled download client can service this release: {NZB_NEEDS_USENET_CLIENT}"
            ),
            super::unserviceable_release_message(&nzb),
        );
    }

    #[tokio::test]
    async fn manual_grab_of_a_torrent_still_routes_to_qbittorrent() {
        // With both clients enabled, a magnet/torrent
        // release still routes to qBittorrent — capability routing must not regress
        // the torrent path.
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbit_add_mock().await;
        with_qbit(&storage, &qbit).await;
        let slskd = slskd_mock(2).await;
        with_soulseek(&storage, &slskd).await;

        let ack = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("a torrent grab must route to qBittorrent");
        assert_eq!("grabbed", ack.status);
        let qbit_id = client_id_of_kind(&storage, DownloadClientKind::Qbittorrent).await;
        let history = storage.grab_history().list().await.expect("list");
        assert_eq!(
            qbit_id, history[0].download_client,
            "the torrent grab is recorded against the qBittorrent client",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_of_a_soulseek_release_reads_the_persisted_match_expectation() {
        // The Soulseek count gate reads the match-time audio-file count
        // PERSISTED server-side, keyed by the id derived from the DOWNLOAD URL
        // (never a client-echoed value) — so a grab whose `GrabRelease` carries no
        // count still passes the gate when the server recorded the expectation
        // under this URL's key at match time.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = slskd_mock(2).await;
        with_soulseek(&storage, &server).await;
        let key = super::release_id_of_url("slsk://peer/Album");
        storage
            .soulseek_expectations()
            .record(&[(&key, &folder_match(2, "Album"))], 100)
            .await
            .expect("persist the match-time expectation");

        let ack = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Some Artist - Some Album".to_owned(),
                    download_url: "slsk://peer/Album".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("a soulseek grab with a persisted expectation must pass the gate");
        assert_eq!("grabbed", ack.status);

        let history = storage.grab_history().list().await.expect("list");
        assert_eq!(1, history.len());
        assert_eq!("rid", history[0].release_id);
        storage.close().await;
    }

    // slskd 0.26.2 as the two-disc grab meets it: a search finding a copy kept
    // in two disc folders that share a file name, an album folder listing that
    // flattens both discs, and a batch route refusing a request naming one file
    // twice.
    async fn two_disc_slskd() -> MockServer {
        let server = MockServer::start().await;
        let found = serde_json::json!({"id": "search", "isComplete": true, "responses": [{
            "username": "peer", "hasFreeUploadSlot": true, "uploadSpeed": 1000, "queueLength": 0,
            "files": [
                {"filename": r"Music\Album\CD1\01 One.flac", "size": 100},
                {"filename": r"Music\Album\CD1\02 Two.flac", "size": 100},
                {"filename": r"Music\Album\CD2\01 One.flac", "size": 100},
                {"filename": r"Music\Album\CD2\02 Three.flac", "size": 100},
                {"filename": r"Music\Album\CD2\03 Four.flac", "size": 100}
            ]
        }]});
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(found))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let flat = |names: &[&str]| -> serde_json::Value {
            names
                .iter()
                .map(|name| serde_json::json!({"filename": name, "size": 100}))
                .collect()
        };
        for (directory, files) in [
            (
                r"Music\Album",
                flat(&[
                    "01 One.flac",
                    "02 Two.flac",
                    "01 One.flac",
                    "02 Three.flac",
                    "03 Four.flac",
                ]),
            ),
            (r"Music\Album\CD1", flat(&["01 One.flac", "02 Two.flac"])),
            (
                r"Music\Album\CD2",
                flat(&["01 One.flac", "02 Three.flac", "03 Four.flac"]),
            ),
        ] {
            Mock::given(method("POST"))
                .and(path("/api/v0/users/peer/directory"))
                .and(wiremock::matchers::body_json(
                    serde_json::json!({"directory": directory}),
                ))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!([{"name": directory, "files": files}])),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path(SLSKD_BATCHES))
            .and(|request: &Request| slskd_batch_files(request).is_some())
            .respond_with(|request: &Request| {
                let files = slskd_batch_files(request).unwrap_or_default();
                let distinct: BTreeSet<&String> = files.iter().collect();
                if distinct.len() < files.len() {
                    ResponseTemplate::new(400)
                        .set_body_string("Two or more files in the request are repeated")
                } else {
                    ResponseTemplate::new(201).set_body_json(serde_json::json!({
                        "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                        "failures": []
                    }))
                }
            })
            .mount(&server)
            .await;
        server
    }

    // The fields slskd's batch route reads: the peer, each file's name and size,
    // and the destination.
    fn slskd_batch_files(request: &Request) -> Option<Vec<String>> {
        let body: serde_json::Value = serde_json::from_slice(&request.body).ok()?;
        body["username"].as_str()?;
        body["options"]["destination"].as_str()?;
        body["files"]
            .as_array()?
            .iter()
            .map(|file| {
                file["size"].as_u64()?;
                file["filename"].as_str().map(str::to_owned)
            })
            .collect()
    }

    #[tokio::test]
    async fn a_two_disc_soulseek_folder_the_search_found_is_grabbed_disc_by_disc() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = two_disc_slskd().await;
        seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
        with_soulseek(&storage, &server).await;
        let music = QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "music",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            )
        };
        let service = SearchService::new(&storage, dialling_cache());
        let found = service
            .search_soulseek_albums(
                &some_album(),
                &super::ExpectedAlbum {
                    track_titles: ["One", "Two", "Three", "Four"].map(str::to_owned).to_vec(),
                },
                &someone(),
                &music,
                &SearchTarget::for_library(["Album".to_owned()]),
                None,
            )
            .await
            .expect("the album leg");
        let [copy] = found.kept.as_slice() else {
            panic!("the two-disc folder is the one candidate: {:?}", found.kept);
        };
        let recorded = storage
            .soulseek_expectations()
            .get(&super::release_id_of_url(&copy.download_url))
            .await
            .expect("the expectation reads");

        let ack = service
            .grab(
                &GrabRelease {
                    release_id: copy.release_id.clone(),
                    title: copy.title.clone(),
                    download_url: copy.download_url.clone(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("each disc is grabbed from its own folder");

        assert_eq!(
            (
                SoulseekMatch::of_folders(
                    5,
                    BTreeSet::from([r"Music\Album\CD1".to_owned(), r"Music\Album\CD2".to_owned()]),
                ),
                "grabbed",
                vec![
                    serde_json::json!({
                        "username": "peer",
                        "files": [
                            {"filename": r"Music\Album\CD1\01 One.flac", "size": 100},
                            {"filename": r"Music\Album\CD1\02 Two.flac", "size": 100}
                        ],
                        "options": {"destination": "Album/Disc 1"}
                    }),
                    serde_json::json!({
                        "username": "peer",
                        "files": [
                            {"filename": r"Music\Album\CD2\01 One.flac", "size": 100},
                            {"filename": r"Music\Album\CD2\02 Three.flac", "size": 100},
                            {"filename": r"Music\Album\CD2\03 Four.flac", "size": 100}
                        ],
                        "options": {"destination": "Album/Disc 2"}
                    }),
                ],
            ),
            (
                recorded,
                ack.status.as_str(),
                slskd_batch_bodies(&server).await
            ),
            "the search records both disc folders, and the grab queues each disc from its own \
             folder into its own disc folder",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_search_records_every_folder_it_matched() {
        const PEERS: [&str; 3] = ["anna", "boris", "clara"];
        let TestStorage { storage, dir: _dir } = storage().await;
        let answers = PEERS.map(|peer| {
            serde_json::json!({
                "username": peer, "hasFreeUploadSlot": true, "uploadSpeed": 1000, "queueLength": 0,
                "files": [
                    {"filename": format!(r"{peer}\Some\Album\01 One.flac"), "size": 100},
                    {"filename": format!(r"{peer}\Some\Album\02 Two.flac"), "size": 100}
                ]
            })
        });
        let server = slskd_finding(serde_json::json!(answers)).await;
        seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;

        let found = SearchService::new(&storage, dialling_cache())
            .search_soulseek_albums(
                &some_album(),
                &super::ExpectedAlbum {
                    track_titles: ["One", "Two"].map(str::to_owned).to_vec(),
                },
                &someone(),
                &test_util::quality_profile(
                    "music",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                ),
                &SearchTarget::for_library(["Album".to_owned()]),
                None,
            )
            .await
            .expect("the album leg");

        let mut links: Vec<String> = found
            .kept
            .into_iter()
            .map(|copy| copy.download_url)
            .collect();
        links.sort();
        let mut recorded = Vec::new();
        for link in &links {
            recorded.push(
                storage
                    .soulseek_expectations()
                    .get(&super::release_id_of_url(link))
                    .await
                    .expect("the expectation reads"),
            );
        }
        assert_eq!(
            PEERS
                .map(|peer| Some(folder_match(2, &format!(r"{peer}\Some\Album"))))
                .to_vec(),
            recorded,
            "each offered folder is recorded under its own link: {links:?}",
        );
        storage.close().await;
    }

    async fn slskd_batch_bodies(server: &MockServer) -> Vec<serde_json::Value> {
        server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .filter(|request| request.url.path() == SLSKD_BATCHES)
            .map(|request| serde_json::from_slice(&request.body).expect("batch body is json"))
            .collect()
    }

    #[tokio::test]
    async fn grab_of_a_soulseek_release_without_a_persisted_expectation_fails_closed() {
        // A soulseek grab for a release the server never matched (no
        // persisted expectation) fails closed — a caller cannot satisfy the drift
        // gate by supplying its own count, because the wire count no longer exists
        // in the trust path.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = slskd_mock(2).await;
        with_soulseek(&storage, &server).await;

        let err = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Some Artist - Some Album".to_owned(),
                    download_url: "slsk://peer/Album".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("a soulseek grab with no persisted expectation must fail closed");
        assert!(
            matches!(
                err,
                super::SearchServiceError::Download(DownloadError::Rejected { .. })
            ),
            "expected a fail-closed rejection, got {err:?}",
        );
        assert!(
            storage
                .grab_history()
                .list()
                .await
                .expect("list")
                .is_empty(),
            "a rejected grab records no history",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_cannot_borrow_another_folders_expectation_via_the_wire_release_id() {
        // The expectation is keyed by the DOWNLOAD URL, not the
        // client-echoed `release_id`. A caller pairs the served folder's
        // download_url with a DIFFERENT matched folder's `release_id` — whose
        // expectation happens to match the served folder's live count — to try to
        // satisfy the gate. It must fail closed, because the lookup key is derived
        // from the URL that will actually be fetched, for which no expectation was
        // recorded.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = slskd_mock(2).await;
        with_soulseek(&storage, &server).await;
        // An expectation exists ONLY for another folder, with the same count (2)
        // the served folder happens to have.
        let other_key = super::release_id_of_url("slsk://peer/OtherAlbum");
        storage
            .soulseek_expectations()
            .record(&[(&other_key, &folder_match(2, "OtherAlbum"))], 100)
            .await
            .expect("persist the other folder's expectation");

        let err = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    // The caller echoes the OTHER folder's release_id...
                    release_id: other_key.clone(),
                    title: "Some Artist - Some Album".to_owned(),
                    // ...while the download URL points at the served folder, which
                    // has no persisted expectation of its own.
                    download_url: "slsk://peer/Album".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("the swap must fail closed: the URL-derived key has no expectation");
        assert!(
            matches!(
                err,
                super::SearchServiceError::Download(DownloadError::Rejected { .. })
            ),
            "expected a fail-closed rejection, got {err:?}",
        );
        assert!(
            storage
                .grab_history()
                .list()
                .await
                .expect("list")
                .is_empty(),
            "the swapped grab records no history",
        );
        storage.close().await;
    }

    fn release_view_with_count(expected_audio_count: Option<u32>) -> super::ReleaseView {
        super::ReleaseView {
            release_id: "rid".to_owned(),
            title: "Some Artist - Some Album".to_owned(),
            download_url: "slsk://peer/Album".to_owned(),
            protocol: ReleaseProtocol::Soulseek,
            size_bytes: 100,
            seeders: None,
            leechers: None,
            quality: "flac".to_owned(),
            published_at: 0,
            categories: Vec::new(),
            served_by: "slskd".to_owned(),
            indexers: vec!["slskd".to_owned()],
            score: super::ScoreView {
                total: 0,
                components: std::collections::BTreeMap::new(),
            },
            source_signals: None,
            imdb_id: None,
            source: None,
            languages: None,
            expected_audio_count,
            soulseek_match: None,
            pack_files: None,
            track_file: None,
            nzb: None,
            audio_extensions: None,
            pack: false,
            blocklisted: false,
        }
    }

    #[test]
    fn release_view_puts_expected_audio_count_on_the_wire() {
        // The count stays visible as informational search output (a matched
        // folder's expected audio-file count); it is no longer a grab trust input
        // — the grab gate reads the server-persisted expectation.
        let json = serde_json::to_value(release_view_with_count(Some(9))).expect("serialize");
        assert_eq!(Some(9), json["expected_audio_count"].as_u64());
        // A torrent view (None) omits the key entirely (skip_serializing_if).
        let torrent = serde_json::to_value(release_view_with_count(None)).expect("serialize");
        assert!(torrent.get("expected_audio_count").is_none());
    }

    #[tokio::test]
    async fn grab_rejects_a_non_torrent_download_url() {
        // The `/api/grab` REST route reaches the client
        // through this `grab` seam; an `ftp:`/`file:` URL must be rejected with
        // `Invalid` (→ 400) before any download client is touched.
        let TestStorage { storage, dir: _dir } = storage().await;
        with_qbit(&storage, &qbit_add_mock().await).await;

        let err = SearchService::new(&storage, crate::AdapterCache::default())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Some.Movie.2024.1080p".to_owned(),
                    download_url: "ftp://evil.example/payload".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("a non-torrent scheme must be rejected");
        assert!(
            matches!(err, super::SearchServiceError::Invalid(_)),
            "expected Invalid, got {err:?}"
        );
        assert!(
            storage
                .grab_history()
                .list()
                .await
                .expect("list")
                .is_empty(),
            "a rejected grab records no history",
        );
        storage.close().await;
    }

    // The grab path must fetch these and hand them to qBittorrent as a multipart file part.
    const TORRENT_BYTES: &[u8] = b"d8:announce4:test4:infod4:name4:Filee";

    // The magnet URI Prowlarr's download link for a magnet-only tracker's release redirects to.
    const REDIRECT_MAGNET: &str = "magnet:?xt=urn:btih:c9e15763f722f23e98a29decdfae341b98d53056&dn=The.Matrix.1999.1080p.WEB-DL-FLUX&tr=udp%3A%2F%2Ftracker.example%3A1337%2Fannounce";

    async fn qbit_capturing_add_mock(
        server: &MockServer,
        captured: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    ) {
        list_under_the_adds_tag(server).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(move |req: &Request| {
                captured
                    .lock()
                    .expect("lock add body")
                    .extend_from_slice(&req.body);
                ResponseTemplate::new(200).set_body_string("Ok.")
            })
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn grab_fetches_torrent_and_sends_bytes_as_file_part() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        // The `.torrent` fetch endpoint, served by the same mock server.
        Mock::given(method("GET"))
            .and(path("/dl/file.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(1)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;

        let torrent_url = format!("{}/dl/file.torrent", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let ack = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: torrent_url,
                    indexer: Some("primary".to_owned()),
                },
                None,
                None,
                100,
            )
            .await
            .expect("grab");
        assert_eq!("grabbed", ack.status);

        let body = captured.lock().expect("lock add body").clone();
        // The multipart body must carry the torrent as a file part under the
        // `torrents` field (synchronous registration), never the URL under
        // `urls` (the unreliable async path).
        let needle_part = b"name=\"torrents\"";
        let needle_url = b"name=\"urls\"";
        assert!(
            body.windows(needle_part.len()).any(|w| w == needle_part),
            "add body must contain a `torrents` file part",
        );
        assert!(
            !body.windows(needle_url.len()).any(|w| w == needle_url),
            "add body must NOT fall back to the `urls` field",
        );
        assert!(
            body.windows(TORRENT_BYTES.len())
                .any(|w| w == TORRENT_BYTES),
            "add body must contain the fetched torrent bytes verbatim",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_hands_qbittorrent_the_magnet_a_torrent_link_redirects_to() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        // Prowlarr answers the download link of a magnet-only tracker's release
        // with a redirect to the magnet, served here by the same mock server.
        Mock::given(method("GET"))
            .and(path("/1/download"))
            .respond_with(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET))
            .expect(1)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;

        let link = format!("{}/1/download?apikey=key&file=The.Matrix", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let ack = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: link,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("a grab whose link redirects to a magnet succeeds");
        assert_eq!("grabbed", ack.status);

        let body = captured.lock().expect("lock add body").clone();
        let urls_field = b"name=\"urls\"";
        assert!(
            body.windows(urls_field.len()).any(|w| w == urls_field),
            "the add carries the release in the `urls` field",
        );
        assert!(
            body.windows(REDIRECT_MAGNET.len())
                .any(|w| w == REDIRECT_MAGNET.as_bytes()),
            "the add carries the magnet the link redirects to verbatim",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_torrent_fetch_does_not_follow_cross_host_redirect() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        // The `.torrent` URL 302-redirects to a different host. A cross-host
        // hop is an SSRF vector and must be stopped: the fetch fails closed and
        // the grab returns a `Fetch` error rather than enqueuing anything.
        Mock::given(method("GET"))
            .and(path("/dl/file.torrent"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "http://cross-host.invalid/evil.torrent"),
            )
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;

        let torrent_url = format!("{}/dl/file.torrent", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Evil".to_owned(),
                    download_url: torrent_url,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("cross-host redirect must abort the grab");
        assert!(matches!(err, super::SearchServiceError::Fetch(_)));
        assert!(
            captured.lock().expect("lock add body").is_empty(),
            "no add request may be sent when the fetch is blocked",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_torrent_fetch_does_not_follow_same_host_port_shift_redirect() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        // The `.torrent` URL 302-redirects to the SAME host on a different port.
        // The host matches but the origin (scheme+host+port) does not, so the
        // apikey-bearing URL would be replayed to a different endpoint — a
        // credential-leak / SSRF vector. The same-origin policy must stop it.
        let host = server
            .uri()
            .replace("http://", "")
            .split(':')
            .next()
            .expect("host")
            .to_owned();
        Mock::given(method("GET"))
            .and(path("/dl/file.torrent"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("http://{host}:1/evil.torrent")),
            )
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;

        let torrent_url = format!("{}/dl/file.torrent", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Evil".to_owned(),
                    download_url: torrent_url,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("same-host port-shift redirect must abort the grab");
        assert!(matches!(err, super::SearchServiceError::Fetch(_)));
        assert!(
            captured.lock().expect("lock add body").is_empty(),
            "no add request may be sent when the redirect is blocked",
        );
        storage.close().await;
    }

    // Resolve the `.torrent` at `link`, a release of no named indexer, under the private-egress opt-in.
    async fn resolve_torrent(
        storage: &Storage,
        link: &str,
    ) -> Result<super::ReleaseUrl, SearchServiceError> {
        super::resolve_release_content_for_indexer(
            storage,
            None,
            super::parse_release_url(link).expect("an http .torrent link parses"),
            100,
            &EgressPolicy::new(true),
        )
        .await
    }

    async fn redirecting_indexer(location: &str) -> MockServer {
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(301).insert_header("location", location))
            .expect(1)
            .mount(&indexer)
            .await;
        indexer
    }

    #[tokio::test]
    async fn a_torrent_link_redirecting_to_a_magnet_resolves_to_that_magnet() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = redirecting_indexer(REDIRECT_MAGNET).await;

        let resolved = resolve_torrent(
            &storage,
            &format!("{}/1/download?apikey=key", indexer.uri()),
        )
        .await
        .expect("a redirect to a magnet resolves the release");

        let super::ReleaseUrl::Magnet(magnet) = resolved else {
            panic!("the release resolves to the magnet its link redirects to: {resolved:?}");
        };
        assert_eq!(REDIRECT_MAGNET, magnet);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_torrent_link_redirecting_to_a_magnet_without_xt_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        for location in [
            "magnet:?dn=The.Matrix.1999.1080p&tr=udp%3A%2F%2Ftracker.example%3A1337%2Fannounce",
            "magnet:?xt=&dn=The.Matrix.1999.1080p",
        ] {
            let indexer = redirecting_indexer(location).await;

            let result = resolve_torrent(&storage, &format!("{}/1/download", indexer.uri())).await;

            assert!(
                matches!(&result, Err(SearchServiceError::Fetch(message))
                    if message == "torrent fetch returned status 301 Moved Permanently"),
                "a redirect to {location} fails the fetch: {result:?}",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn a_torrent_link_redirecting_to_another_origin_is_still_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let elsewhere = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(0)
            .mount(&elsewhere)
            .await;
        let indexer = redirecting_indexer(&format!("{}/dl/file.torrent", elsewhere.uri())).await;

        let result = resolve_torrent(&storage, &format!("{}/1/download", indexer.uri())).await;

        assert!(
            matches!(&result, Err(SearchServiceError::Fetch(message))
                if message == "torrent fetch returned status 301 Moved Permanently"),
            "a redirect to another origin fails the fetch: {result:?}",
        );
        // `elsewhere`'s `expect(0)` verifies on drop: the redirect was not followed.
        storage.close().await;
    }

    #[tokio::test]
    async fn torrent_fetch_error_does_not_leak_the_apikey_in_the_url() {
        const SECRET_APIKEY: &str = "supersecretapikey";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        with_qbit(&storage, &server).await;
        // A `.torrent` URL on a port with no listener (connection refused) carries
        // the indexer apikey as a query param. The transport error must NOT carry
        // the URL — reqwest's error Display would otherwise embed the credential.
        // The private-egress opt-in lets the loopback client and URL through, so
        // the grab reaches that transport error.
        let torrent_url = format!("http://127.0.0.1:1/dl/file.torrent?apikey={SECRET_APIKEY}");
        let service = SearchService::new(&storage, dialling_cache());
        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Refused".to_owned(),
                    download_url: torrent_url,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("a refused connection must abort the grab");
        let super::SearchServiceError::Fetch(message) = err else {
            panic!("the grab fails on the .torrent fetch's transport error: {err}");
        };
        assert!(
            !message.contains(SECRET_APIKEY),
            "the apikey must not appear in the fetch error: {message}",
        );
        storage.close().await;
    }

    // A `.torrent` URL comes from an indexer, so the fetch seam checks it
    // against the operator's egress policy before dialling, like a stored
    // indexer URL: without the private-egress opt-in a loopback tracker is
    // never contacted.
    #[tokio::test]
    async fn a_torrent_url_the_egress_policy_refuses_is_never_fetched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(0)
            .mount(&tracker)
            .await;
        let release = super::parse_release_url(&format!("{}/dl/file.torrent", tracker.uri()))
            .expect("an http .torrent URL parses");

        let err = super::resolve_release_content_for_indexer(
            &storage,
            None,
            release,
            100,
            &EgressPolicy::default(),
        )
        .await
        .expect_err("a loopback .torrent URL is refused without the opt-in");

        match err {
            SearchServiceError::ReleaseEgressBlocked(reason) => assert!(
                reason.contains(
                    "release download url host must not be a loopback or private address"
                ),
                "the refusal names the release URL and the private-host rule: {reason}",
            ),
            other => panic!("expected an egress refusal, got {other:?}"),
        }
        // The tracker's `expect(0)` verifies on drop: nothing was dialled.
        storage.close().await;
    }

    const NZB_BYTES: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="p@example.invalid" date="1700000000" subject="Movie [1/1]"><groups><group>alt.binaries.test</group></groups><segments><segment bytes="4400" number="1">a@news.test</segment></segments></file></nzb>"#;

    fn nzb_link(raw: &str) -> super::ReleaseUrl {
        super::ReleaseUrl::NzbFile {
            url: url::Url::parse(raw).expect("the NZB URL parses"),
            content: None,
        }
    }

    async fn nzb_indexer(response: ResponseTemplate) -> MockServer {
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(response)
            .mount(&indexer)
            .await;
        indexer
    }

    // Resolve the `.nzb` at `link` under the private-egress opt-in.
    async fn resolve_nzb(
        storage: &Storage,
        link: &str,
    ) -> Result<super::ReleaseUrl, SearchServiceError> {
        super::resolve_release_content_for_indexer(
            storage,
            None,
            nzb_link(link),
            100,
            &EgressPolicy::new(true),
        )
        .await
    }

    fn fetch_failure(result: Result<super::ReleaseUrl, SearchServiceError>) -> String {
        match result {
            Err(SearchServiceError::Fetch(message)) => message,
            other => panic!("expected the NZB fetch to fail, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_resolver_fetches_an_nzb_and_inlines_its_bytes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/getnzb/1.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
            .expect(1)
            .mount(&indexer)
            .await;
        let link = format!("{}/getnzb/1.nzb", indexer.uri());

        let resolved = resolve_nzb(&storage, &link)
            .await
            .expect("the NZB is fetched");

        assert!(
            matches!(&resolved, super::ReleaseUrl::NzbFile { url, content: Some(bytes) }
                if url.as_str() == link && bytes.as_ref() == NZB_BYTES),
            "the NZB bytes are inlined on the same link: {resolved:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_fetch_names_a_newznab_error_behind_an_xml_prolog() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = nzb_indexer(
            ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<error code="100" description="Incorrect user credentials"/>"#
                    .as_slice(),
                "application/xml",
            ),
        )
        .await;

        let message =
            fetch_failure(resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await);

        assert_eq!(
            format!(
                "NZB fetch from {}/<redacted>: the indexer answered error 100: Incorrect user credentials",
                indexer.uri()
            ),
            message,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_fetch_refuses_a_non_nzb_body_naming_the_host() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = nzb_indexer(ResponseTemplate::new(200).set_body_raw(
            "<!doctype html><html><body>Rate limited</body></html>".as_bytes(),
            "text/html",
        ))
        .await;

        let message =
            fetch_failure(resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await);

        assert_eq!(
            format!(
                "NZB fetch from {}/<redacted> returned a non-NZB payload (content-type: text/html; \
                 body starts: <!doctype html><html><body>Rate limited</body></)",
                indexer.uri()
            ),
            message,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_fetch_whose_markup_breaks_after_its_root_refuses_the_copy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = nzb_indexer(
            ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file subject="&quot;movie.mkv&quot;"><segments>"#
                    .as_slice(),
                "application/x-nzb",
            ),
        )
        .await;

        let result = resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await;

        let expected = format!(
            "NZB fetch from {}/<redacted>: the NZB breaks at byte 136: it ends before </nzb>",
            indexer.uri()
        );
        assert!(
            matches!(
                &result,
                Err(SearchServiceError::Download(DownloadError::CopyRefused {
                    reason,
                    fault: CopyFault::Release,
                })) if *reason == expected
            ),
            "the broken NZB is refused as the copy's fault: {result:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_fetch_does_not_follow_a_cross_origin_redirect() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let elsewhere = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
            .expect(0)
            .mount(&elsewhere)
            .await;
        let indexer = nzb_indexer(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/getnzb/1.nzb", elsewhere.uri()).as_str(),
        ))
        .await;

        let result = resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await;

        assert!(
            matches!(&result, Err(SearchServiceError::Fetch(_))),
            "a redirect to another origin fails the fetch: {result:?}",
        );
        // `elsewhere`'s `expect(0)` verifies on drop: the redirect was not followed.
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_link_redirecting_to_a_magnet_is_still_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer =
            nzb_indexer(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET))
                .await;

        let message =
            fetch_failure(resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await);

        assert_eq!(
            format!(
                "NZB fetch from {}/<redacted>: the indexer answered status 301 Moved Permanently",
                indexer.uri()
            ),
            message,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_fetch_refuses_an_egress_blocked_host() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
            .expect(0)
            .mount(&indexer)
            .await;

        let err = super::resolve_release_content_for_indexer(
            &storage,
            None,
            nzb_link(&format!("{}/getnzb/1.nzb", indexer.uri())),
            100,
            &EgressPolicy::default(),
        )
        .await
        .expect_err("a loopback NZB link is refused without the opt-in");

        assert!(
            matches!(&err, SearchServiceError::ReleaseEgressBlocked(reason)
                if reason.contains("release download url host must not be a loopback or private address")),
            "the refusal names the release URL and the private-host rule: {err:?}",
        );
        // The indexer's `expect(0)` verifies on drop: nothing was dialled.
        storage.close().await;
    }

    #[tokio::test]
    async fn an_nzb_link_with_a_path_key_never_reaches_a_log_or_error() {
        const PATH_KEY: &str = "pathsecretkey0123456789";
        let TestStorage { storage, dir: _dir } = storage().await;
        let refusals = [
            ResponseTemplate::new(200).set_body_raw(b"<html>nope</html>".as_slice(), "text/html"),
            ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0"?><error code="429" description="Request limit reached"/>"#
                    .as_slice(),
                "application/xml",
            ),
            ResponseTemplate::new(503),
        ];
        let mut origins_and_messages = Vec::new();
        for refusal in refusals {
            let indexer = nzb_indexer(refusal).await;
            let link = format!(
                "{}/getnzb/{PATH_KEY}/123.nzb?apikey={PATH_KEY}",
                indexer.uri()
            );
            origins_and_messages.push((
                indexer.uri(),
                fetch_failure(resolve_nzb(&storage, &link).await),
            ));
        }
        let unreachable = format!("http://127.0.0.1:1/getnzb/{PATH_KEY}/123.nzb");
        origins_and_messages.push((
            "http://127.0.0.1:1".to_owned(),
            fetch_failure(resolve_nzb(&storage, &unreachable).await),
        ));

        for (origin, message) in origins_and_messages {
            assert!(
                message.starts_with(&format!("NZB fetch from {origin}/<redacted>")),
                "the failure names the link by its origin: {message}",
            );
            assert!(
                !message.contains(PATH_KEY) && !message.contains("getnzb"),
                "neither the path nor the query of the link appears: {message}",
            );
        }
        storage.close().await;
    }

    // A grab whose `.torrent` URL points at the cloud-metadata address is
    // refused outright, opt-in or not — an indexer cannot turn a grab into a
    // request to the link-local metadata service.
    #[tokio::test]
    async fn a_grab_of_a_link_local_torrent_url_is_refused_before_any_dial() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbit_add_mock().await;
        with_qbit(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());

        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Metadata".to_owned(),
                    download_url: "http://169.254.169.254/latest/meta-data.torrent".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("a link-local .torrent URL aborts the grab");

        assert!(
            matches!(&err, SearchServiceError::ReleaseEgressBlocked(reason) if reason.contains("link-local")),
            "the grab is refused by the egress guard, not a failed dial: {err}",
        );
        storage.close().await;
    }

    // `localhost` and every name under it always resolve to the local host
    // (RFC 6761), so they are refused as loopback without the private-egress
    // opt-in — before anything is resolved or dialled.
    #[tokio::test]
    async fn a_localhost_torrent_url_is_refused_without_the_private_opt_in() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(0)
            .mount(&tracker)
            .await;
        let port = tracker.address().port();

        for host in ["localhost", "LocalHost.", "api.localhost", "api.localhost."] {
            let release =
                super::parse_release_url(&format!("http://{host}:{port}/dl/file.torrent"))
                    .expect("an http .torrent URL parses");
            let err = super::resolve_release_content_for_indexer(
                &storage,
                None,
                release,
                100,
                &EgressPolicy::default(),
            )
            .await
            .expect_err("a localhost .torrent URL is refused without the opt-in");
            assert!(
                matches!(&err, SearchServiceError::ReleaseEgressBlocked(reason) if reason.contains("loopback")),
                "{host} is refused as the loopback address it names: {err}",
            );
        }
        // The tracker's `expect(0)` verifies on drop: nothing was dialled.
        storage.close().await;
    }

    // The egress guard `fetch_release_file` is handed for `policy`, answering the tracker name with `addresses` instead of asking DNS.
    fn release_guard(allow_private: bool, addresses: Vec<std::net::IpAddr>) -> EgressGuard {
        EgressGuard::for_policy(EgressPolicy::new(allow_private), super::RELEASE_URL_LABEL)
            .with_lookup(move |_name| {
                let answer = addresses.clone();
                Box::pin(async move { Ok(answer) })
            })
    }

    // A hostname is judged by every address it resolves to, exactly as a
    // literal address would be: a name an indexer points at loopback, a LAN range
    // or the cloud-metadata address is refused before any dial, and one hiding a
    // single internal address among public ones is refused too. The connection
    // uses the addresses judged, so the permitted case reaches the mock tracker
    // by a name no real resolver knows.
    #[tokio::test]
    async fn a_release_host_is_judged_by_every_address_it_resolves_to() {
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .mount(&tracker)
            .await;
        let url = url::Url::parse(&format!(
            "http://tracker.example:{}/dl/file.torrent",
            tracker.address().port()
        ))
        .expect("a hostname URL parses");
        for (addresses, allow_private, refused) in [
            (vec!["127.0.0.1"], false, true),
            (vec!["127.0.0.1"], true, false),
            (vec!["10.1.2.3"], false, true),
            (vec!["169.254.169.254"], true, true),
            (vec!["93.184.216.34", "192.168.1.9"], false, true),
        ] {
            let resolved = addresses
                .iter()
                .map(|address| address.parse().expect("a literal address parses"))
                .collect();
            let verdict = super::fetch_release_file::<super::Served>(
                &url,
                release_guard(allow_private, resolved),
            )
            .await;
            if refused {
                assert!(
                    matches!(&verdict, Err(SearchServiceError::ReleaseEgressBlocked(reason)) if reason.contains("release download url")),
                    "{addresses:?} with allow_private={allow_private} is refused: {verdict:?}",
                );
            } else {
                assert!(
                    matches!(&verdict, Ok(super::Served::File(bytes)) if bytes.as_ref() == TORRENT_BYTES),
                    "{addresses:?} with allow_private={allow_private} is fetched: {verdict:?}",
                );
            }
        }
    }

    // A name that does not resolve cannot be judged, so it is not fetched.
    #[tokio::test]
    async fn a_release_host_that_does_not_resolve_is_not_fetched() {
        let url = url::Url::parse("http://tracker.example/dl/file.torrent")
            .expect("a hostname URL parses");
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lookup_asked = std::sync::Arc::clone(&asked);
        let guard = EgressGuard::for_policy(EgressPolicy::new(true), super::RELEASE_URL_LABEL)
            .with_lookup(move |_name| {
                lookup_asked.store(true, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Err(std::io::Error::other("no such host")) })
            });
        let verdict = super::fetch_release_file::<super::Served>(&url, guard).await;
        assert!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            "the release host is resolved through the guard's lookup",
        );
        assert!(
            matches!(&verdict, Err(SearchServiceError::Fetch(reason)) if reason.starts_with("connect:")),
            "an unresolvable host fails the fetch at connect, not before: {verdict:?}",
        );
    }

    #[tokio::test]
    async fn grab_without_client_is_no_download_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let service = SearchService::new(&storage, crate::AdapterCache::default());
        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "x".to_owned(),
                    download_url: "magnet:?xt=urn:btih:x".to_owned(),
                    indexer: None,
                },
                None,
                None,
                1,
            )
            .await
            .expect_err("should fail");
        assert!(matches!(err, super::SearchServiceError::NoDownloadClient));
        storage.close().await;
    }

    // The adapter sends exactly this `Cookie` on a grab.
    const RUTRACKER_COOKIE: &str = "bb_session=abc";

    // The indexer is looked up by name / host at grab time.
    async fn seed_rutracker(storage: &Storage, server: &MockServer, name: &str) -> i64 {
        storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::CaptchaGatedCookie(cider_core::CaptchaCookieCredential::new(
                    RUTRACKER_COOKIE.to_owned(),
                )),
                ..test_util::new_indexer(
                    name,
                    TrackerKind::Rutracker,
                    &format!("{}/", server.uri()),
                    &[2040],
                )
            })
            .await
            .expect("create rutracker indexer")
            .id
    }

    #[tokio::test]
    async fn grab_routes_through_grabbable_when_indexer_is_a_cookie_tracker() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        // The `.torrent` endpoint answers only when the provisioned session
        // cookie is present: a cookie-blind GET would miss this mock entirely.
        Mock::given(method("GET"))
            .and(path("/download.php"))
            .and(header("cookie", RUTRACKER_COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(1)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        seed_rutracker(&storage, &server, "rut").await;

        let torrent_url = format!("{}/download.php?id=1", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let ack = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Cyrillic.Movie.1080p".to_owned(),
                    download_url: torrent_url,
                    indexer: Some("rut".to_owned()),
                },
                None,
                None,
                100,
            )
            .await
            .expect("grab routed through the cookie tracker");
        assert_eq!("grabbed", ack.status);
        let body = captured.lock().expect("lock add body").clone();
        assert!(
            body.windows(TORRENT_BYTES.len())
                .any(|w| w == TORRENT_BYTES),
            "the cookie-authenticated torrent bytes must reach qBittorrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_resolves_indexer_by_host_when_label_absent() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        Mock::given(method("GET"))
            .and(path("/download.php"))
            .and(header("cookie", RUTRACKER_COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(1)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        seed_rutracker(&storage, &server, "rut").await;

        // No indexer label (the RSS-loop shape): the resolver must match the
        // release URL host against the enabled indexer's configured host.
        let torrent_url = format!("{}/download.php?id=1", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Cyrillic.Movie.1080p".to_owned(),
                    download_url: torrent_url,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("grab routed through the cookie tracker by host");
        let body = captured.lock().expect("lock add body").clone();
        assert!(
            body.windows(TORRENT_BYTES.len())
                .any(|w| w == TORRENT_BYTES),
            "host-resolved cookie torrent bytes must reach qBittorrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_ambiguous_host_match_without_label_fails_closed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        Mock::given(method("GET"))
            .and(path("/download.php"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        // Two enabled cookie indexers share the mock host. With no label the
        // resolver cannot tell which account's session to apply, so it must fail
        // closed rather than guess and replay the wrong cookie.
        seed_rutracker(&storage, &server, "rut-a").await;
        seed_rutracker(&storage, &server, "rut-b").await;

        let torrent_url = format!("{}/download.php?id=1", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Ambiguous".to_owned(),
                    download_url: torrent_url,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("an ambiguous host match must fail closed");
        match err {
            super::SearchServiceError::Invalid(reason) => {
                assert!(
                    reason.contains("ambiguous indexer host match"),
                    "got: {reason}"
                );
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        assert!(
            captured.lock().expect("lock add body").is_empty(),
            "no grab may be enqueued when the host match is ambiguous",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_falls_back_to_cookie_blind_fetch_for_torznab() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        // A torznab indexer is not a Grabbable; its `.torrent` is fetched
        // cookie-blind. The endpoint must NOT require a cookie.
        Mock::given(method("GET"))
            .and(path("/dl/file.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(1)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "tz",
                TrackerKind::Torznab,
                &format!("{}/api", server.uri()),
                &[2040],
            ))
            .await
            .expect("create torznab indexer");

        let torrent_url = format!("{}/dl/file.torrent", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let ack = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1080p".to_owned(),
                    download_url: torrent_url,
                    indexer: Some("tz".to_owned()),
                },
                None,
                None,
                100,
            )
            .await
            .expect("torznab grab uses the cookie-blind fetch");
        assert_eq!("grabbed", ack.status);
        let body = captured.lock().expect("lock add body").clone();
        assert!(
            body.windows(TORRENT_BYTES.len())
                .any(|w| w == TORRENT_BYTES),
            "torznab torrent bytes must reach qBittorrent unchanged",
        );
        storage.close().await;
    }

    async fn create_indexer_of_kind(storage: &Storage, name: &str, kind: TrackerKind, url: String) {
        storage
            .indexers()
            .create(&test_util::new_indexer(name, kind, &url, &[2040]))
            .await
            .expect("create indexer");
    }

    fn parsed(raw: &str) -> super::ReleaseUrl {
        super::parse_release_url(raw).expect("the release URL parses")
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Classified {
        variant: &'static str,
        url: String,
    }

    // `release`'s variant and URL; asserts nothing was fetched.
    fn shape(release: &super::ReleaseUrl) -> Classified {
        let (variant, url) = match release {
            super::ReleaseUrl::Magnet(uri) => ("magnet", uri.clone()),
            super::ReleaseUrl::TorrentFile { url, content } => {
                assert!(content.is_none(), "classification fetches nothing");
                ("torrent", url.to_string())
            }
            super::ReleaseUrl::NzbFile { url, content } => {
                assert!(content.is_none(), "classification fetches nothing");
                ("nzb", url.to_string())
            }
            super::ReleaseUrl::PeerFolder { peer, remote_dir } => {
                ("peer folder", format!("{peer}/{remote_dir}"))
            }
        };
        Classified { variant, url }
    }

    #[tokio::test]
    async fn a_newznab_release_classifies_as_an_nzb_by_label() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create_indexer_of_kind(
            &storage,
            "usenet",
            TrackerKind::Newznab,
            "https://indexer.example/api".to_owned(),
        )
        .await;
        let link = "https://links.example/getnzb/1.nzb?apikey=k";

        let classified =
            super::classify_release_for_indexer(&storage, Some("usenet"), parsed(link))
                .await
                .expect("the release classifies");

        assert_eq!(
            Classified {
                variant: "nzb",
                url: link.to_owned(),
            },
            shape(&classified)
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_newznab_release_classifies_as_an_nzb_by_host() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create_indexer_of_kind(
            &storage,
            "usenet",
            TrackerKind::Newznab,
            "https://indexer.example/api".to_owned(),
        )
        .await;
        let link = "https://indexer.example/getnzb/1.nzb?apikey=k";

        let classified = super::classify_release_for_indexer(&storage, None, parsed(link))
            .await
            .expect("the release classifies");

        assert_eq!(
            Classified {
                variant: "nzb",
                url: link.to_owned(),
            },
            shape(&classified)
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_magnet_from_a_newznab_row_is_a_torrent() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create_indexer_of_kind(
            &storage,
            "usenet",
            TrackerKind::Newznab,
            "https://indexer.example/api".to_owned(),
        )
        .await;
        let magnet = "magnet:?xt=urn:btih:deadbeef";

        let classified =
            super::classify_release_for_indexer(&storage, Some("usenet"), parsed(magnet))
                .await
                .expect("the release classifies");

        assert_eq!(
            Classified {
                variant: "magnet",
                url: magnet.to_owned(),
            },
            shape(&classified)
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_torznab_release_classifies_as_a_torrent_file() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create_indexer_of_kind(
            &storage,
            "tz",
            TrackerKind::Torznab,
            "https://tracker.example/api".to_owned(),
        )
        .await;
        let link = "https://tracker.example/dl/1.torrent?apikey=k";

        let classified = super::classify_release_for_indexer(&storage, Some("tz"), parsed(link))
            .await
            .expect("the release classifies");

        assert_eq!(
            Classified {
                variant: "torrent",
                url: link.to_owned(),
            },
            shape(&classified)
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_unmatched_http_release_stays_a_torrent_file() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create_indexer_of_kind(
            &storage,
            "usenet",
            TrackerKind::Newznab,
            "https://indexer.example/api".to_owned(),
        )
        .await;
        let link = "https://elsewhere.example/dl/1.torrent";

        let classified = super::classify_release_for_indexer(&storage, None, parsed(link))
            .await
            .expect("the release classifies");

        assert_eq!(
            Classified {
                variant: "torrent",
                url: link.to_owned(),
            },
            shape(&classified)
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn classification_fails_closed_when_two_indexers_share_the_host() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create_indexer_of_kind(
            &storage,
            "usenet",
            TrackerKind::Newznab,
            "https://shared.example/api".to_owned(),
        )
        .await;
        create_indexer_of_kind(
            &storage,
            "tz",
            TrackerKind::Torznab,
            "https://shared.example/torznab".to_owned(),
        )
        .await;

        let err = super::classify_release_for_indexer(
            &storage,
            None,
            parsed("https://shared.example/getnzb/1.nzb"),
        )
        .await
        .expect_err("a host two indexers share cannot tell the protocol");

        assert!(
            matches!(&err, SearchServiceError::Invalid(reason) if reason.starts_with("ambiguous indexer host match")),
            "the refusal asks for an indexer label: {err:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_usenet_grab_with_no_usenet_client_is_refused_before_any_fetch() {
        let TestStorage { storage, dir: _dir } = storage().await;
        with_qbit(&storage, &qbit_add_mock().await).await;
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
            .expect(0)
            .mount(&indexer)
            .await;
        create_indexer_of_kind(
            &storage,
            "usenet",
            TrackerKind::Newznab,
            format!("{}/api", indexer.uri()),
        )
        .await;

        let err = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: format!("{}/getnzb/1.nzb?apikey=k", indexer.uri()),
                    indexer: Some("usenet".to_owned()),
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("no enabled client takes an NZB");

        assert!(
            matches!(
                cider_common::error::CiderError::from(err),
                cider_common::error::CiderError::BadRequest(reason)
                    if reason == "no enabled download client can service this release: an .nzb \
                                  release needs an enabled SABnzbd or NZBGet download client"
            ),
            "the grab is a 400 naming the clients an NZB needs",
        );
        assert!(
            storage
                .grab_history()
                .list()
                .await
                .expect("list")
                .is_empty(),
            "a refused grab records nothing",
        );
        // The indexer's `expect(0)` verifies on drop: the NZB was never fetched.
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_fetches_the_nzb_and_sends_its_bytes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
        let sab_id = with_sabnzbd(&storage, &sabnzbd).await;
        let indexer = usenet_indexer_serving_the_nzb(&storage).await;

        let ack = grab_the_nzb(&storage, &indexer).await;

        assert_eq!(
            grabbed_as("SABnzbd_nzo_1"),
            ack,
            "the grab acknowledges SABnzbd's job"
        );
        assert_eq!(
            vec![sab_id],
            grabbed_on(&storage).await,
            "the grab is recorded on SABnzbd"
        );
        let received = sabnzbd.received_requests().await.expect("recorded");
        let upload = received
            .iter()
            .find(|request| request.method.as_str() == "POST")
            .expect("the NZB was uploaded");
        assert!(
            upload
                .body
                .windows(NZB_BYTES.len())
                .any(|window| window == NZB_BYTES),
            "SABnzbd receives the fetched NZB bytes",
        );
        assert!(
            received
                .iter()
                .all(|request| !request.url.as_str().contains(INDEXER_KEY)
                    && !request
                        .body
                        .windows(INDEXER_KEY.len())
                        .any(|window| window == INDEXER_KEY.as_bytes())),
            "the indexer key never reaches SABnzbd",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_loop_grab_sends_the_nzb_its_search_checked_without_fetching_it_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
        with_sabnzbd(&storage, &sabnzbd).await;
        let indexer = usenet_indexer_serving_the_nzb(&storage).await;
        let candidate = super::ReleaseView {
            served_by: "usenet".to_owned(),
            ..usenet_candidate(
                "usenet",
                &format!("{}/getnzb/1.nzb?apikey={INDEXER_KEY}", indexer.uri()),
            )
        };
        let service = SearchService::new(&storage, dialling_cache());
        let checked = service
            .verify_album_candidates(
                vec![candidate],
                &animals(),
                verified_at(),
                None,
                VerifyFor::Grab,
            )
            .await;
        let release = checked.first().expect("the NZB is kept on its name");

        service
            .push_release(
                super::PushRequest {
                    release: &GrabRelease::from(release),
                    fetch_by_label: false,
                    target: super::PushTarget::Untargeted,
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb: release.nzb.clone(),
                },
                &super::StoredClients::new(storage.clone(), dialling_cache()),
                100,
            )
            .await
            .expect("the grab is pushed");

        let received = sabnzbd.received_requests().await.expect("recorded");
        assert!(
            received
                .iter()
                .any(|request| request.method.as_str() == "POST"
                    && request
                        .body
                        .windows(NZB_BYTES.len())
                        .any(|window| window == NZB_BYTES)),
            "SABnzbd receives the NZB the search read",
        );
        // The indexer's mock expects one request: the check's, never a second at the grab.
        storage.close().await;
    }

    #[tokio::test]
    async fn a_newznab_release_routes_to_sabnzbd_beside_qbittorrent() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbittorrent = MockServer::builder().start().await;
        with_qbit(&storage, &qbittorrent).await;
        let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
        let sab_id = with_sabnzbd(&storage, &sabnzbd).await;
        let indexer = usenet_indexer_serving_the_nzb(&storage).await;

        grab_the_nzb(&storage, &indexer).await;

        assert_eq!(
            vec![sab_id],
            grabbed_on(&storage).await,
            "the NZB went to SABnzbd"
        );
        assert!(
            qbittorrent
                .received_requests()
                .await
                .expect("recorded")
                .is_empty(),
            "qBittorrent, the lower id, is never asked",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_newznab_release_routes_to_nzbget_when_it_is_the_lowest_usenet_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let nzbget = nzbget_accepting().await;
        let nzbget_id = with_nzbget(&storage, &nzbget).await;
        let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 0).await;
        with_sabnzbd(&storage, &sabnzbd).await;
        let indexer = usenet_indexer_serving_the_nzb(&storage).await;

        let ack = grab_the_nzb(&storage, &indexer).await;

        // Job 11, the first 16 hex of the SHA-256 of its NZB file name.
        assert_eq!(
            grabbed_as("11:7d30fdb5f53b11e9"),
            ack,
            "the lower-id NZBGet takes the job"
        );
        assert_eq!(
            vec![nzbget_id],
            grabbed_on(&storage).await,
            "the grab is recorded on NZBGet"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn two_usenet_clients_route_to_the_lowest_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let first = sabnzbd_accepting("SABnzbd_nzo_first", 1).await;
        let first_id = with_sabnzbd(&storage, &first).await;
        let second = sabnzbd_accepting("SABnzbd_nzo_second", 0).await;
        with_sabnzbd(&storage, &second).await;
        let indexer = usenet_indexer_serving_the_nzb(&storage).await;

        let ack = grab_the_nzb(&storage, &indexer).await;

        assert_eq!(
            grabbed_as("SABnzbd_nzo_first"),
            ack,
            "the lower-id SABnzbd takes the job"
        );
        assert_eq!(
            vec![first_id],
            grabbed_on(&storage).await,
            "the grab is recorded on the lower-id SABnzbd"
        );
        storage.close().await;
    }

    // Link-local: refused whatever the operator's opt-in says.
    const ALWAYS_BLOCKED_CLIENT_URL: &str = "http://169.254.169.254:8080";
    // Refused until the operator turns on local-network addresses.
    const PRIVATE_CLIENT_URL: &str = "http://192.168.1.10:8080";
    // A public host; building its client dials nothing.
    const PUBLIC_CLIENT_URL: &str = "https://qbit.example";

    // Password mode with no username or password: permitted, but it does not build.
    fn qbit_without_login() -> NewDownloadClient {
        NewDownloadClient {
            auth_kind: DownloadClientAuthKind::Password,
            ..qbit_row(PUBLIC_CLIENT_URL)
        }
    }

    fn qbit_row(url: &str) -> NewDownloadClient {
        test_util::new_download_client(
            &format!("qbit at {url}"),
            DownloadClientKind::Qbittorrent,
            url,
        )
    }

    #[tokio::test]
    async fn a_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .download_clients()
            .create(&qbit_row(ALWAYS_BLOCKED_CLIENT_URL))
            .await
            .expect("create the blocked client");
        let server = qbit_add_mock().await;
        with_qbit(&storage, &server).await;

        let ack = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .map(|ack| ack.external_id);

        assert_eq!(
            (Ok(Some(QBIT_HASH.to_owned())), vec![2]),
            (
                ack.map_err(|err| err.to_string()),
                grabbed_on(&storage).await
            ),
            "the grab passes over the blocked client 1 and lands on client 2",
        );
        storage.close().await;
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Routed {
        To(i64),
        EgressBlocked,
        Unbuildable,
        Other(String),
    }

    fn routed(outcome: &Result<RoutedClient, SearchServiceError>) -> Routed {
        match outcome {
            Ok(chosen) => Routed::To(chosen.id),
            Err(SearchServiceError::EgressBlocked(_)) => Routed::EgressBlocked,
            Err(SearchServiceError::Download(DownloadError::Rejected { .. })) => {
                Routed::Unbuildable
            }
            Err(other) => Routed::Other(other.to_string()),
        }
    }

    // A flip of the opt-in between the two routes would let the private row
    // build; one router keeps the verdict its first route read.
    #[tokio::test]
    async fn a_router_answers_accepts_any_exactly_when_a_route_lands_and_takes_each_verdict_once() {
        let magnet = ReleaseUrl::Magnet("magnet:?xt=urn:btih:deadbeef".to_owned());
        let cases = [
            (
                "blocked, permitted",
                vec![qbit_row(PRIVATE_CLIENT_URL), qbit_row(PUBLIC_CLIENT_URL)],
            ),
            ("blocked alone", vec![qbit_row(PRIVATE_CLIENT_URL)]),
            (
                "unbuildable, permitted",
                vec![qbit_without_login(), qbit_row(PUBLIC_CLIENT_URL)],
            ),
            ("unbuildable alone", vec![qbit_without_login()]),
        ];
        let mut seen = Vec::new();
        for (case, rows) in cases {
            let TestStorage { storage, dir: _dir } = storage().await;
            for row in &rows {
                storage
                    .download_clients()
                    .create(row)
                    .await
                    .expect("create client");
            }
            let policy = EgressPolicy::new(false);
            let router =
                StoredClients::new(storage.clone(), AdapterCache::with_policy(policy.clone()));

            let accepts = router
                .accepts_any(ReleaseUrlKind::Magnet)
                .await
                .expect("the rows read");
            let first = router.route(&magnet).await;
            policy.set_allow_private(true);
            let second = router.route(&magnet).await;
            let same_client = match (&first, &second) {
                (Ok(first), Ok(second)) => Arc::ptr_eq(&first.client, &second.client),
                _ => true,
            };
            seen.push((case, accepts, routed(&first), routed(&second), same_client));
            storage.close().await;
        }

        assert_eq!(
            vec![
                (
                    "blocked, permitted",
                    true,
                    Routed::To(2),
                    Routed::To(2),
                    true
                ),
                (
                    "blocked alone",
                    false,
                    Routed::EgressBlocked,
                    Routed::EgressBlocked,
                    true
                ),
                (
                    "unbuildable, permitted",
                    true,
                    Routed::To(2),
                    Routed::To(2),
                    true
                ),
                (
                    "unbuildable alone",
                    false,
                    Routed::Unbuildable,
                    Routed::Unbuildable,
                    true
                ),
            ],
            seen,
            "accepts_any is false exactly when the route fails, and a second route of one \
             router answers what the first did, with the same client",
        );
    }

    #[tokio::test]
    async fn a_torrent_grab_is_unchanged() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        Mock::given(method("GET"))
            .and(path("/dl/file.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .expect(1)
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        create_indexer_of_kind(
            &storage,
            "usenet",
            TrackerKind::Newznab,
            "https://indexer.example/api".to_owned(),
        )
        .await;
        create_indexer_of_kind(
            &storage,
            "tz",
            TrackerKind::Torznab,
            format!("{}/api", server.uri()),
        )
        .await;

        let ack = SearchService::new(&storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: format!("{}/dl/file.torrent", server.uri()),
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await
            .expect("a torznab .torrent grab goes through beside a Usenet indexer");

        assert_eq!(
            ("grabbed", Some(QBIT_HASH)),
            (ack.status.as_str(), ack.external_id.as_deref())
        );
        let body = captured.lock().expect("lock add body").clone();
        assert!(
            body.windows(TORRENT_BYTES.len())
                .any(|w| w == TORRENT_BYTES),
            "the fetched torrent bytes reach qBittorrent unchanged",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_magnet_is_unchanged() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        with_qbit(&storage, &server).await;
        // A cookie tracker is configured, but a magnet must short-circuit before
        // any indexer lookup or HTTP fetch — no `.torrent` endpoint is mounted,
        // so any fetch attempt would fail the grab.
        seed_rutracker(&storage, &server, "rut").await;

        let service = SearchService::new(&storage, dialling_cache());
        let ack = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Magnet.Release".to_owned(),
                    download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                    indexer: Some("rut".to_owned()),
                },
                None,
                None,
                100,
            )
            .await
            .expect("magnet grab succeeds without any fetch");
        assert_eq!("grabbed", ack.status);
        let body = captured.lock().expect("lock add body").clone();
        let urls_field = b"name=\"urls\"";
        assert!(
            body.windows(urls_field.len()).any(|w| w == urls_field),
            "a magnet must be enqueued via the urls field, not fetched",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_cookie_tracker_fetch_error_leaks_no_credentials() {
        const SECRET_APIKEY: &str = "supersecretapikey";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        with_qbit(&storage, &server).await;
        // A RuTracker indexer whose base host matches the unreachable download
        // host, so the grab routes through the cookie adapter and fails on a
        // refused connection. Neither the apikey (in the URL query) nor the
        // session cookie may appear in the surfaced error.
        storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::CaptchaGatedCookie(cider_core::CaptchaCookieCredential::new(
                    "bb_session=secretcookie".to_owned(),
                )),
                ..test_util::new_indexer(
                    "rut",
                    TrackerKind::Rutracker,
                    "http://127.0.0.1:1/",
                    &[2040],
                )
            })
            .await
            .expect("create rutracker indexer");

        let torrent_url = format!("http://127.0.0.1:1/forum/dl.php?apikey={SECRET_APIKEY}");
        let service = SearchService::new(&storage, crate::AdapterCache::default());
        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Refused".to_owned(),
                    download_url: torrent_url,
                    indexer: Some("rut".to_owned()),
                },
                None,
                None,
                100,
            )
            .await
            .expect_err("a refused cookie-tracker fetch must abort the grab");
        let message = err.to_string();
        assert!(
            !message.contains(SECRET_APIKEY),
            "the apikey must not appear in the fetch error: {message}",
        );
        assert!(
            !message.contains("secretcookie"),
            "the session cookie must not appear in the fetch error: {message}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_persists_resolved_session_when_none_stored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        Mock::given(method("GET"))
            .and(path("/forum/dl.php"))
            .and(header("cookie", RUTRACKER_COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        // No stored session: the adapter resolves the provisioned cookie into a
        // session during the grab, and the write-back must persist it so a later
        // grab reuses it instead of re-resolving.
        let indexer_id = seed_rutracker(&storage, &server, "rut").await;
        assert!(
            storage
                .tracker_sessions()
                .get(indexer_id)
                .await
                .expect("get session")
                .is_none(),
            "precondition: no session stored before the grab",
        );

        let torrent_url = format!("{}/forum/dl.php?t=1", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Movie".to_owned(),
                    download_url: torrent_url,
                    indexer: Some("rut".to_owned()),
                },
                None,
                None,
                4242,
            )
            .await
            .expect("grab succeeds and persists the session");

        let stored = storage
            .tracker_sessions()
            .get(indexer_id)
            .await
            .expect("get session")
            .expect("session persisted after grab");
        let persisted: Session = serde_json::from_slice(&stored.session).expect("deserialize");
        assert_eq!(Session::new(RUTRACKER_COOKIE.to_owned(), None), persisted);
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_does_not_rewrite_an_unchanged_session() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
        Mock::given(method("GET"))
            .and(path("/forum/dl.php"))
            .and(header("cookie", RUTRACKER_COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        let indexer_id = seed_rutracker(&storage, &server, "rut").await;
        // Pre-seed a session equal to the one the adapter will use, so the grab
        // finds nothing to refresh and must not churn the row.
        let session = Session::new(RUTRACKER_COOKIE.to_owned(), None);
        let blob = serde_json::to_vec(&session).expect("serialize");
        storage
            .tracker_sessions()
            .upsert(indexer_id, &blob, None, 1)
            .await
            .expect("seed session");

        let torrent_url = format!("{}/forum/dl.php?t=1", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Movie".to_owned(),
                    download_url: torrent_url,
                    indexer: Some("rut".to_owned()),
                },
                None,
                None,
                4242,
            )
            .await
            .expect("grab succeeds with the stored session");

        let stored = storage
            .tracker_sessions()
            .get(indexer_id)
            .await
            .expect("get session")
            .expect("session still present");
        assert_eq!(
            blob, stored.session,
            "an unchanged session must not be rewritten",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn grab_failure_does_not_persist_a_session() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        // The download endpoint returns a logged-out page, so the captcha-gated
        // adapter fails with a re-provision error and writes no session.
        Mock::given(method("GET"))
            .and(path("/forum/dl.php"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture_rutracker_logged_out()))
            .mount(&server)
            .await;
        with_qbit(&storage, &server).await;
        let indexer_id = seed_rutracker(&storage, &server, "rut").await;

        let torrent_url = format!("{}/forum/dl.php?t=1", server.uri());
        let service = SearchService::new(&storage, dialling_cache());
        let err = service
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "Movie".to_owned(),
                    download_url: torrent_url,
                    indexer: Some("rut".to_owned()),
                },
                None,
                None,
                4242,
            )
            .await
            .expect_err("a logged-out grab must fail");
        assert!(
            matches!(err, super::SearchServiceError::Fetch(_)),
            "got {err:?}"
        );
        assert!(
            storage
                .tracker_sessions()
                .get(indexer_id)
                .await
                .expect("get session")
                .is_none(),
            "a failed grab must not persist a session",
        );
        storage.close().await;
    }

    // HTML without the `id="logged-in-username"` marker, so the adapter's structural check treats it as a login wall.
    fn fixture_rutracker_logged_out() -> Vec<u8> {
        b"<html><body><form id=\"login-form\">login</form></body></html>".to_vec()
    }

    async fn qbit_queue_mock() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "hash": QUEUED_HASH, "name": "Show.S01E01", "category": "cider",
                    "progress": 0.5_f32, "state": "downloading", "size": 1000_u64,
                    "downloaded": 500_u64, "dlspeed": 300_u64, "eta": 120_i64, "save_path": "/dl", "content_path": "/dl/The.Matrix"
                }])),
            )
            .mount(&server)
            .await;
        answer_queue_verbs(&server).await;
        server
    }

    #[tokio::test]
    async fn queue_list_pause_resume_remove_drive_the_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbit_queue_mock().await;
        with_qbit(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());

        let items = service.queue().await.expect("queue");
        assert_eq!(1, items.len());
        assert_eq!(
            QUEUED_HASH, items[0].id,
            "the queue reports the torrent by its hash"
        );
        assert_eq!(Some(120), items[0].eta_secs);
        assert_eq!("Show.S01E01", items[0].name);

        service.pause(QUEUED_HASH).await.expect("pause");
        service.resume(QUEUED_HASH).await.expect("resume");
        service.remove(QUEUED_HASH, true).await.expect("remove");
        storage.close().await;
    }

    // A qBittorrent mock that only answers the remove (`delete`) endpoint — enough to observe which client a removal was routed to.
    async fn qbit_delete_mock() -> MockServer {
        let server = MockServer::start().await;
        answer_deletes(&server).await;
        server
    }

    async fn answer_queue_verbs(server: &MockServer) {
        for endpoint in ["stop", "start"] {
            Mock::given(method("POST"))
                .and(path(format!("/api/v2/torrents/{endpoint}")))
                .and(body_string_contains("hashes="))
                .respond_with(ResponseTemplate::new(200))
                .mount(server)
                .await;
        }
        answer_deletes(server).await;
    }

    async fn answer_deletes(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .and(body_string_contains("hashes="))
            .and(body_string_contains("deleteFiles="))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }

    async fn saw_delete(server: &MockServer) -> bool {
        server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .any(|request| request.url.path() == "/api/v2/torrents/delete")
    }

    // A qBittorrent mock whose queue reports `holds` (a single info-hash) or nothing (`None`), and answers pause/resume/delete — enough to observe which client an operator verb was routed to.
    async fn qbit_mock_holding(holds: Option<&str>) -> MockServer {
        let server = MockServer::start().await;
        let body = holds.map_or_else(
            || serde_json::json!([]),
            |hash| {
                serde_json::json!([{
                    "hash": hash, "name": "Show.S01E01", "category": "cider",
                    "progress": 0.5_f32, "state": "downloading", "size": 1000_u64,
                    "downloaded": 500_u64, "dlspeed": 0_u64, "eta": -1_i64,
                    "save_path": "/dl", "content_path": "/dl/Show"
                }])
            },
        );
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        answer_queue_verbs(&server).await;
        server
    }

    async fn create_qbit_client(
        storage: &Storage,
        name: &str,
        server: &MockServer,
        created_at: i64,
    ) -> DownloadClientRecord {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                created_at,
                ..test_util::new_download_client(
                    name,
                    DownloadClientKind::Qbittorrent,
                    &server.uri(),
                )
            })
            .await
            .expect("create qbit client")
    }

    async fn seed_grab_on(storage: &Storage, handle: &str, download_client: i64) {
        storage
            .grab_history()
            .insert(&NewGrab {
                indexer: Some("primary".to_owned()),
                download_client,
                external_id: Some(handle.to_owned()),
                ..test_util::new_grab(&format!("rid-{handle}"), &format!("{handle} release"), 100)
            })
            .await
            .expect("seed grab");
    }

    #[tokio::test]
    async fn remove_routes_to_the_client_that_holds_the_handle_not_the_first_enabled() {
        // With two enabled qBittorrent clients, the handle lives on client B
        // only. remove() must act on B — resolving by the first-enabled client A
        // would target the wrong instance.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server_a = qbit_mock_holding(None).await;
        with_qbit(&storage, &server_a).await;
        let server_b = qbit_mock_holding(Some(HELD_HASH)).await;
        create_qbit_client(&storage, "qbit-b", &server_b, 2).await;

        SearchService::new(&storage, dialling_cache())
            .remove(HELD_HASH, true)
            .await
            .expect("remove the handle held by client B");
        assert!(
            saw_delete(&server_b).await,
            "removal is routed to the client that reports the handle",
        );
        assert!(
            !saw_delete(&server_a).await,
            "the first-enabled client is not contacted for a handle it does not hold",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn remove_disambiguates_a_shared_handle_via_grab_history() {
        // Both clients report the SAME info-hash. The grab was
        // recorded against B, so remove acts on B, not the first-enabled A.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server_a = qbit_mock_holding(Some(SHARED_HASH)).await;
        with_qbit(&storage, &server_a).await;
        let server_b = qbit_mock_holding(Some(SHARED_HASH)).await;
        let client_b = create_qbit_client(&storage, "qbit-b", &server_b, 2).await;
        seed_grab_on(&storage, SHARED_HASH, client_b.id).await;

        SearchService::new(&storage, dialling_cache())
            .remove(SHARED_HASH, true)
            .await
            .expect("remove the shared handle on its grab's client");
        assert!(
            saw_delete(&server_b).await,
            "the grab's client B is targeted"
        );
        assert!(
            !saw_delete(&server_a).await,
            "the first-enabled client A (not the grab's client) is not contacted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn remove_rejects_an_ambiguous_shared_handle_with_no_grab() {
        // Both clients report the same handle and NO grab claims it: acting on
        // either could remove the wrong download, so the verb refuses.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server_a = qbit_mock_holding(Some(SHARED_HASH)).await;
        with_qbit(&storage, &server_a).await;
        let server_b = qbit_mock_holding(Some(SHARED_HASH)).await;
        create_qbit_client(&storage, "qbit-b", &server_b, 2).await;

        let err = SearchService::new(&storage, dialling_cache())
            .remove(SHARED_HASH, true)
            .await
            .expect_err("an unclaimed duplicate handle must be rejected");
        assert!(
            matches!(err, super::SearchServiceError::Invalid(_)),
            "expected an ambiguity rejection, got {err:?}",
        );
        assert!(
            !saw_delete(&server_a).await && !saw_delete(&server_b).await,
            "no client is contacted for an ambiguous handle",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn remove_on_client_targets_the_named_client_not_the_first_enabled() {
        // With two enabled qBittorrent clients both holding the same
        // info-hash, a removal must go to the client the grab was recorded
        // against, bypassing queue-snapshot resolution entirely.
        let TestStorage { storage, dir: _dir } = storage().await;
        let server_a = qbit_delete_mock().await;
        with_qbit(&storage, &server_a).await;
        let server_b = qbit_delete_mock().await;
        let client_b = storage
            .download_clients()
            .create(&NewDownloadClient {
                created_at: 2,
                ..test_util::new_download_client(
                    "qbit-b",
                    DownloadClientKind::Qbittorrent,
                    &server_b.uri(),
                )
            })
            .await
            .expect("create client B");

        let service = SearchService::new(&storage, dialling_cache());
        service
            .remove_on_client(client_b.id, SHARED_HASH, true)
            .await
            .expect("remove on client B");

        assert!(
            saw_delete(&server_b).await,
            "the removal is routed to client B, the client the grab belongs to",
        );
        assert!(
            !saw_delete(&server_a).await,
            "the first-enabled client A is never contacted for a grab it does not own",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn remove_on_client_absent_client_is_no_download_client() {
        // A grab pointing at a since-deleted client row has nothing to remove.
        let TestStorage { storage, dir: _dir } = storage().await;
        let service = SearchService::new(&storage, crate::AdapterCache::default());
        assert!(
            matches!(
                service.remove_on_client(999, "hash-gone", true).await,
                Err(super::SearchServiceError::NoDownloadClient)
            ),
            "an absent client id surfaces NoDownloadClient rather than a spurious removal",
        );
        storage.close().await;
    }

    fn queue_view(id: &str) -> QueueItemView {
        QueueItemView {
            id: id.to_owned(),
            client_id: 1,
            name: id.to_owned(),
            client: "qbit".to_owned(),
            category: "movies".to_owned(),
            progress: 0.5,
            state: QueueStateView::Downloading,
            size_bytes: 100,
            downloaded_bytes: 50,
            speed_bytes_per_sec: 0,
            eta_secs: None,
            save_path: "/data".to_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }
    }

    async fn seed_grab(storage: &Storage, handle: &str, target: Option<GrabTarget>) {
        if let Some(target) = target {
            seed_title(storage, target).await;
        }
        storage
            .grab_history()
            .insert(&NewGrab {
                indexer: Some("primary".to_owned()),
                external_id: Some(handle.to_owned()),
                media_target: target,
                ..test_util::new_grab(&format!("rid-{handle}"), &format!("{handle} release"), 100)
            })
            .await
            .expect("seed grab");
    }

    #[tokio::test]
    async fn resolve_queue_media_maps_grab_targets_and_leaves_unmatched_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_grab(
            &storage,
            "h-movie",
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            }),
        )
        .await;
        seed_grab(
            &storage,
            "h-series",
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: 9,
            }),
        )
        .await;

        let mut items = vec![
            queue_view("h-movie"),
            queue_view("h-series"),
            queue_view("h-unmatched"),
        ];
        resolve_queue_media(&storage, &mut items)
            .await
            .expect("resolve");

        assert_eq!(Some(7), items[0].movie_id);
        assert_eq!(None, items[0].series_id);
        // Movie 7 is seeded with no poster, so the id maps but the poster
        // stays absent.
        assert_eq!(None, items[0].poster_url);

        assert_eq!(Some(9), items[1].series_id);
        assert_eq!(None, items[1].movie_id);
        assert_eq!(None, items[1].poster_url);

        // A handle cider never grabbed keeps every enrichment field None.
        assert_eq!(None, items[2].movie_id);
        assert_eq!(None, items[2].series_id);
        assert_eq!(None, items[2].poster_url);

        storage.close().await;
    }

    const ALBUM_COVER_MB: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";

    // Seed a root folder, quality + metadata profiles, an artist, and one album carrying [`ALBUM_COVER_MB`] (so a Cover Art Archive URL derives on create).
    async fn seed_music_album(storage: &Storage) -> (i64, i64) {
        use cider_core::{MbId, ReleaseType};
        use cider_storage::repo::{NewAlbum, NewArtist};
        use cider_storage::{NewQualityProfile, NewRootFolder};

        let created_at = Timestamp::from_second(1).expect("timestamp");
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/music".to_owned(),
                media_type: MediaType::Music,
                created_at,
            })
            .await
            .expect("root folder")
            .id;
        let quality = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: test_util::quality_profile(
                    "Lossless",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                ),
                created_at,
            })
            .await
            .expect("quality profile")
            .id;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let artist_id = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(MbId::try_from("b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").expect("mbid")),
                path: Some("/data/music/Artist".to_owned()),
                ..test_util::new_artist(
                    "Artist",
                    Placement {
                        root_folder_id: root,
                        quality_profile_id: quality,
                    },
                    metadata,
                )
            })
            .await
            .expect("artist")
            .id;
        let album_id = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: Some(MbId::try_from(ALBUM_COVER_MB).expect("mbid")),
                title: "Album".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album")
            .id;
        (artist_id, album_id)
    }

    #[tokio::test]
    async fn resolve_queue_media_fills_album_and_artist_ids_for_music_grabs() {
        use cider_core::MbId;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id) = seed_music_album(&storage).await;

        seed_grab(
            &storage,
            "h-album",
            Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
        )
        .await;
        // A grab whose album was deleted mid-download names no album any more.
        seed_grab(
            &storage,
            "h-album-gone",
            Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: 9_999,
            }),
        )
        .await;
        storage
            .albums()
            .delete(9_999)
            .await
            .expect("the album is deleted");

        let mut items = vec![queue_view("h-album"), queue_view("h-album-gone")];
        resolve_queue_media(&storage, &mut items)
            .await
            .expect("resolve");

        assert_eq!(Some(album_id), items[0].album_id);
        assert_eq!(Some(artist_id), items[0].artist_id);
        assert_eq!(None, items[0].movie_id);
        assert_eq!(None, items[0].series_id);
        assert_eq!(
            Some(cider_core::release_group_cover_art_url(
                &MbId::try_from(ALBUM_COVER_MB).expect("mbid")
            )),
            items[0].poster_url,
            "the album's derived Cover Art Archive cover surfaces on the queue item",
        );

        assert_eq!(None, items[1].album_id);
        assert_eq!(None, items[1].artist_id);
        assert_eq!(
            None, items[1].poster_url,
            "a grab whose album was deleted maps no album and so no cover",
        );

        storage.close().await;
    }

    // Seed the movie "Heat" and the series "Severance" under one root folder,
    // returning their ids.
    async fn seed_movie_and_series(storage: &Storage) -> (i64, i64) {
        let created_at = Timestamp::from_second(1).expect("timestamp");
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/video".to_owned(),
                media_type: MediaType::Movies,
                created_at,
            })
            .await
            .expect("root folder")
            .id;
        let profile = storage
            .quality_profiles()
            .list()
            .await
            .expect("quality profiles")
            .first()
            .expect("a seeded quality profile")
            .id;
        let placement = Placement {
            root_folder_id: root,
            quality_profile_id: profile,
        };
        let movie_id = storage
            .movies()
            .create(&cider_storage::NewMovie {
                year: Some(1995),
                ..test_util::new_movie(949, "Heat", placement)
            })
            .await
            .expect("movie")
            .id;
        let series_id = storage
            .series()
            .create(&cider_storage::NewSeries {
                year: Some(2022),
                ..test_util::new_series(371_980, "Severance", placement)
            })
            .await
            .expect("series")
            .id;
        (movie_id, series_id)
    }

    #[tokio::test]
    async fn resolve_queue_media_names_each_item_by_its_library_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id) = seed_music_album(&storage).await;
        let (movie_id, series_id) = seed_movie_and_series(&storage).await;
        for (handle, kind, id) in [
            ("h-movie", GrabTargetKind::Movie, movie_id),
            ("h-series", GrabTargetKind::Series, series_id),
            ("h-album", GrabTargetKind::Album, album_id),
            ("h-album-gone", GrabTargetKind::Album, 9_999),
        ] {
            seed_grab(&storage, handle, Some(GrabTarget { kind, id })).await;
        }
        storage
            .albums()
            .delete(9_999)
            .await
            .expect("the album is deleted");

        let mut items = vec![
            queue_view("h-movie"),
            queue_view("h-series"),
            queue_view("h-album"),
            queue_view("h-album-gone"),
            queue_view("h-unmatched"),
        ];
        resolve_queue_media(&storage, &mut items)
            .await
            .expect("resolve");

        assert_eq!(
            vec![
                (Some("Heat".to_owned()), None),
                (Some("Severance".to_owned()), None),
                (Some("Album".to_owned()), Some("Artist".to_owned())),
                (None, None),
                (None, None),
            ],
            items
                .iter()
                .map(|item| (item.title.clone(), item.artist.clone()))
                .collect::<Vec<_>>(),
            "each grabbed item carries its library title, an album its artist too; a gone \
             album and an ungrabbed download carry neither",
        );
        storage.close().await;
    }

    // `categories` matters: the UI forces empty, but a direct API write can set music categories — the state this exclusion must be safe in.
    async fn seed_soulseek_indexer_with(
        storage: &Storage,
        server: &MockServer,
        categories: Vec<IndexerCategory>,
    ) -> i64 {
        storage
            .indexers()
            .create(&NewIndexer {
                categories,
                ..test_util::new_indexer("slskd", TrackerKind::Soulseek, &server.uri(), &[])
            })
            .await
            .expect("create soulseek indexer")
            .id
    }

    // The torrent fan-out (`run_search`) MUST NOT query a soulseek-kind
    // indexer — its raw per-file hits only make sense through the album matcher,
    // and here they would outrank the folder candidate with an unenqueueable
    // per-file URL. A music-category soulseek row (creatable by a direct API
    // write) would otherwise be pulled into the torrent path; the kind exclusion
    // drops it. `expect(0)` on the slskd search endpoint verifies it is never hit.
    #[tokio::test]
    async fn run_search_excludes_a_soulseek_indexer_from_the_torrent_fan_out() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;
        // Music categories — absent the exclusion this row matches the query and
        // is fanned out on the torrent path.
        seed_soulseek_indexer_with(&storage, &server, test_util::categories(&[3040])).await;
        let service = SearchService::new(&storage, crate::AdapterCache::default());

        let found = service
            .search_targeted_diagnosed(
                "some album",
                &BTreeSet::from([IndexerCategory::MusicLossless]),
                &[],
                profile(),
                SearchTarget::free_text(),
            )
            .await
            .expect("diagnosed search");

        assert!(
            found.kept.is_empty(),
            "a soulseek indexer yields zero torrent-path candidates",
        );
        // MockServer's expect(0) verifies on drop: the torrent fan-out never
        // reached the soulseek /searches endpoint.
        storage.close().await;
    }

    // The sequential soulseek leg must honor the aggregate
    // deadline so a stall-farming peer can't inflate one album's leg without
    // bound. With a tiny budget and a first indexer whose search never settles in
    // time, the leg must break before starting the second — `expect(0)` on the
    // second server's search endpoint proves it is never queried.
    #[tokio::test]
    async fn soulseek_leg_honors_the_deadline_and_skips_later_indexers() {
        use std::time::Duration;
        let TestStorage { storage, dir: _dir } = storage().await;

        // First indexer: its search response is delayed far past the budget, so
        // the clamped per-search timeout consumes the whole budget.
        let slow = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_delay(Duration::from_secs(30)))
            .mount(&slow)
            .await;
        seed_soulseek_indexer_with(&storage, &slow, Vec::new()).await;

        // Second indexer: must never be queried once the budget is spent.
        let never = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&never)
            .await;
        seed_soulseek_indexer_with(&storage, &never, Vec::new()).await;

        let service = SearchService::new(&storage, dialling_cache());
        let expected = super::ExpectedAlbum {
            track_titles: vec!["Track 1".to_owned(), "Track 2".to_owned()],
        };

        let result = service
            .search_soulseek_albums(
                &some_album(),
                &expected,
                &someone(),
                &profile(),
                &SearchTarget::for_library(["Some Album".to_owned()]),
                Some(Duration::from_millis(100)),
            )
            .await
            .expect("soulseek leg");
        assert!(
            result.kept.is_empty(),
            "the slow indexer settled nothing in time"
        );
        // `never`'s expect(0) verifies on drop: the second indexer was skipped
        // once the budget elapsed on the first.
        storage.close().await;
    }

    #[derive(Debug, Clone, Copy)]
    enum SoulseekLeg {
        Album,
        Track,
    }

    async fn soulseek_leg_records(
        leg: SoulseekLeg,
        start: ResponseTemplate,
        timeout_secs: Option<u32>,
        deadline: Option<Duration>,
    ) -> Vec<(String, String, Option<String>)> {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(start)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "search",
                "isComplete": true,
                "responses": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let id = seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
        sqlx::query("UPDATE indexers SET timeout_secs = ?1 WHERE id = ?2")
            .bind(timeout_secs)
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("the slskd row takes its request timeout");
        let service = SearchService::new(&storage, dialling_cache());
        let target = SearchTarget::for_library(["Some Album".to_owned()]);
        match leg {
            SoulseekLeg::Album => {
                service
                    .search_soulseek_albums(
                        &some_album(),
                        &super::ExpectedAlbum {
                            track_titles: vec!["Track 1".to_owned()],
                        },
                        &someone(),
                        &profile(),
                        &target,
                        deadline,
                    )
                    .await
                    .expect("the album leg");
            }
            SoulseekLeg::Track => {
                service
                    .search_track(&TrackRequest {
                        query: "artist track 1",
                        categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                        wanted: &WantedTrack {
                            title: "Track 1".to_owned(),
                            album: "Some Album".to_owned(),
                            artist: "Artist".to_owned(),
                            credit: credited("Artist"),
                            length: None,
                        },
                        profile: &profile(),
                        target: &target,
                        judged: &HashSet::new(),
                        deadline,
                    })
                    .await
                    .expect("the track search");
            }
        }
        let recorded = recorded_outcomes(&storage).await;
        storage.close().await;
        recorded
    }

    #[tokio::test]
    async fn each_soulseek_leg_records_how_slskd_answered_under_its_row() {
        let mut recorded = Vec::new();
        for leg in [SoulseekLeg::Album, SoulseekLeg::Track] {
            for (start, timeout_secs, deadline) in [
                (ResponseTemplate::new(201), None, None),
                (
                    ResponseTemplate::new(201).set_delay(Duration::from_secs(3)),
                    Some(1),
                    None,
                ),
                (
                    ResponseTemplate::new(201).set_delay(Duration::from_secs(30)),
                    None,
                    Some(Duration::from_millis(200)),
                ),
                (ResponseTemplate::new(401), None, None),
            ] {
                recorded.push((
                    format!("{leg:?}"),
                    soulseek_leg_records(leg, start, timeout_secs, deadline).await,
                ));
            }
        }

        let slskd = |outcome: &str| vec![("slskd".to_owned(), outcome.to_owned(), None)];
        let expected = ["Album", "Track"]
            .into_iter()
            .flat_map(|leg| {
                ["answered", "timed_out", "cut", "auth_refused"]
                    .map(|outcome| (leg.to_owned(), slskd(outcome)))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            expected, recorded,
            "the album leg and the track search's Soulseek leg each record one outcome under \
             slskd's row: an answer, its own request timing out, the caller's deadline cutting \
             it, and a refused key",
        );
    }

    #[tokio::test]
    async fn the_other_peers_copies_are_offered_beside_a_peer_with_a_control_character_in_its_path()
    {
        let TestStorage { storage, dir: _dir } = storage().await;
        let peer = |username: &str, folder: &str| {
            serde_json::json!({
                "username": username, "hasFreeUploadSlot": true, "uploadSpeed": 1000,
                "queueLength": 0,
                "files": [
                    {"filename": format!(r"{folder}\01 One.flac"), "size": 100},
                    {"filename": format!(r"{folder}\02 Two.flac"), "size": 100}
                ]
            })
        };
        let server = slskd_finding(serde_json::json!([
            peer("odd", "\0\\Some\\Album"),
            peer("plain", r"Some\Album"),
        ]))
        .await;
        seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;

        let found = SearchService::new(&storage, dialling_cache())
            .search_soulseek_albums(
                &some_album(),
                &super::ExpectedAlbum {
                    track_titles: ["One", "Two"].map(str::to_owned).to_vec(),
                },
                &someone(),
                &test_util::quality_profile(
                    "music",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                ),
                &SearchTarget::for_library(["Album".to_owned()]),
                None,
            )
            .await
            .map(|found| {
                found
                    .kept
                    .iter()
                    .map(|copy| copy.download_url.clone())
                    .collect::<Vec<_>>()
            });

        assert!(
            found
                .as_ref()
                .is_ok_and(|links| *links == ["slsk://plain/Some%5CAlbum"]),
            "the plain peer's folder is the one copy offered: {found:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_folder_offered_beside_an_extra_file_with_a_control_character_can_be_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let names = ["01 One.flac", "02 Two.flac", "03 Bonus\n.flac"];
        let files = |folder: &str| {
            names
                .map(|name| serde_json::json!({"filename": format!("{folder}{name}"), "size": 100}))
                .to_vec()
        };
        let server = slskd_finding(serde_json::json!([{
            "username": "peer", "hasFreeUploadSlot": true, "uploadSpeed": 1000,
            "queueLength": 0, "files": files(r"Some\Album\")
        }]))
        .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"name": r"Some\Album", "files": files("")}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(SLSKD_BATCHES))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                "failures": []
            })))
            .mount(&server)
            .await;
        seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
        with_soulseek(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());

        let offered = service
            .search_soulseek_albums(
                &some_album(),
                &super::ExpectedAlbum {
                    track_titles: ["One", "Two"].map(str::to_owned).to_vec(),
                },
                &someone(),
                &test_util::quality_profile(
                    "music",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                ),
                &SearchTarget::for_library(["Album".to_owned()]),
                None,
            )
            .await
            .expect("the search succeeds")
            .kept
            .into_iter()
            .next()
            .expect("the folder is offered on its two other files");
        let grabbed = service
            .grab(
                &GrabRelease {
                    release_id: offered.release_id,
                    title: offered.title,
                    download_url: offered.download_url,
                    indexer: None,
                },
                None,
                None,
                100,
            )
            .await;

        assert!(
            grabbed.is_ok(),
            "the offered folder can be grabbed: {grabbed:?}",
        );
        storage.close().await;
    }

    const SLSKD_WINDOW_SEARCHES: usize = 30;

    // slskd search-rate budget (30 searches per 220 s window)
    // must hold across albums, not per call: once a window's searches are spent,
    // the next album's search waits for the window instead of starting afresh.
    #[tokio::test]
    async fn soulseek_leg_shares_one_search_rate_window_across_albums() {
        use std::time::Duration;
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = settled_slskd_mock().await;
        seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
        let cache = dialling_cache();
        let expected = super::ExpectedAlbum {
            track_titles: vec!["Track 1".to_owned()],
        };
        let target = SearchTarget::for_library(["Some Album".to_owned()]);

        for _ in 0..SLSKD_WINDOW_SEARCHES {
            SearchService::new(&storage, cache.clone())
                .search_soulseek_albums(
                    &some_album(),
                    &expected,
                    &someone(),
                    &profile(),
                    &target,
                    None,
                )
                .await
                .expect("soulseek leg");
        }
        assert_eq!(
            SLSKD_WINDOW_SEARCHES,
            initiated_searches(&server).await,
            "every search inside the window starts",
        );

        SearchService::new(&storage, cache.clone())
            .search_soulseek_albums(
                &some_album(),
                &expected,
                &someone(),
                &profile(),
                &target,
                Some(Duration::from_millis(500)),
            )
            .await
            .expect("soulseek leg");
        assert_eq!(
            SLSKD_WINDOW_SEARCHES,
            initiated_searches(&server).await,
            "a search past the window's budget waits for the window instead of starting",
        );
        storage.close().await;
    }

    // An edited per-request timeout has to reach the next search, so the edit
    // must rebuild the cached adapter. A rebuilt Soulseek adapter starts a fresh
    // search window, which makes the rebuild observable: after one window's
    // searches, the edit alone lets the next search start.
    #[tokio::test]
    async fn editing_an_indexer_timeout_rebuilds_its_cached_adapter() {
        let started = searches_started_after_editing_the_indexer(IndexerUpdate {
            timeout_secs: Some(IndexerTimeout::new(20).expect("a timeout in range")),
            ..IndexerUpdate::default()
        })
        .await;
        assert_eq!(
            SLSKD_WINDOW_SEARCHES + 1,
            started,
            "the edited timeout rebuilt the adapter, whose fresh window lets the search start",
        );
    }

    // The adapter reports its row's name and falls back to it as its rate-limit
    // key, so a rename must rebuild the cached adapter too.
    #[tokio::test]
    async fn renaming_an_indexer_rebuilds_its_cached_adapter() {
        let started = searches_started_after_editing_the_indexer(IndexerUpdate {
            name: Some("slskd-renamed".to_owned()),
            ..IndexerUpdate::default()
        })
        .await;
        assert_eq!(
            SLSKD_WINDOW_SEARCHES + 1,
            started,
            "the rename rebuilt the adapter, whose fresh window lets the search start",
        );
    }

    // Return how many searches the mocked slskd was asked to start in all: one window's worth when the edit kept the cached adapter, one more when it rebuilt it.
    async fn searches_started_after_editing_the_indexer(edit: IndexerUpdate) -> usize {
        use std::time::Duration;
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = settled_slskd_mock().await;
        let indexer_id = seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
        let cache = dialling_cache();
        let expected = super::ExpectedAlbum {
            track_titles: vec!["Track 1".to_owned()],
        };
        let target = SearchTarget::for_library(["Some Album".to_owned()]);
        for _ in 0..SLSKD_WINDOW_SEARCHES {
            SearchService::new(&storage, cache.clone())
                .search_soulseek_albums(
                    &some_album(),
                    &expected,
                    &someone(),
                    &profile(),
                    &target,
                    None,
                )
                .await
                .expect("soulseek leg");
        }

        storage
            .indexers()
            .update(indexer_id, &edit, 1_000)
            .await
            .expect("edit the indexer");
        SearchService::new(&storage, cache.clone())
            .search_soulseek_albums(
                &some_album(),
                &expected,
                &someone(),
                &profile(),
                &target,
                Some(Duration::from_millis(500)),
            )
            .await
            .expect("soulseek leg");

        let started = initiated_searches(&server).await;
        storage.close().await;
        started
    }

    // A download client's directory decides where an import looks for a
    // finished transfer, so an edit must rebuild the cached client. A Soulseek
    // client reports that directory as its default save path, straight from the
    // config it was built with.
    #[tokio::test]
    async fn editing_a_download_client_directory_rebuilds_its_cached_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = slskd_queue_mock().await;
        with_soulseek_dir(&storage, &server, "/downloads/slskd").await;
        let client_id = client_id_of_kind(&storage, DownloadClientKind::Soulseek).await;
        let cache = dialling_cache();
        assert_eq!(
            PathBuf::from("/downloads/slskd"),
            enabled_client_save_path(&storage, &cache).await,
            "the client reports its configured directory",
        );

        set_downloads_dir(&storage, client_id, "/mnt/slskd").await;

        assert_eq!(
            PathBuf::from("/mnt/slskd"),
            enabled_client_save_path(&storage, &cache).await,
            "the edited directory rebuilt the cached client",
        );
        storage.close().await;
    }

    // The enabled client's save path, through the cache the way every seam
    // builds its client.
    async fn enabled_client_save_path(storage: &Storage, cache: &crate::AdapterCache) -> PathBuf {
        let record = SearchService::new(storage, cache.clone())
            .enabled_download_client()
            .await
            .expect("an enabled client");
        let client = super::cached_download_client(cache, &record).expect("the client builds");
        client.default_save_path().await.expect("save path")
    }

    // Every queue item a client reports carries the client's name, so a rename
    // must rebuild the cached client as well.
    #[tokio::test]
    async fn renaming_a_download_client_rebuilds_its_cached_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = slskd_queue_mock().await;
        with_soulseek_dir(&storage, &server, "/downloads").await;
        let client_id = client_id_of_kind(&storage, DownloadClientKind::Soulseek).await;
        let cache = dialling_cache();
        let before = SearchService::new(&storage, cache.clone())
            .queue()
            .await
            .expect("queue");
        assert_eq!(
            vec!["slskd"],
            before
                .iter()
                .map(|item| item.client.as_str())
                .collect::<Vec<_>>(),
            "the queue item carries the client's name",
        );

        storage
            .download_clients()
            .update(
                client_id,
                &DownloadClientUpdate {
                    name: Some("slskd-main".to_owned()),
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await
            .expect("rename the client");

        let after = SearchService::new(&storage, cache.clone())
            .queue()
            .await
            .expect("queue");
        assert_eq!(
            vec!["slskd-main"],
            after
                .iter()
                .map(|item| item.client.as_str())
                .collect::<Vec<_>>(),
            "the rename rebuilt the cached client",
        );
        storage.close().await;
    }

    async fn set_downloads_dir(storage: &Storage, client_id: i64, dir: &str) {
        storage
            .download_clients()
            .update(
                client_id,
                &DownloadClientUpdate {
                    downloads_dir: Some(dir.to_owned()),
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await
            .expect("set the downloads directory");
    }

    // A mocked slskd whose every search settles at once with no results.
    async fn settled_slskd_mock() -> MockServer {
        slskd_finding(serde_json::json!([])).await
    }

    // A mocked slskd whose every search settles at once with these peers' answers.
    async fn slskd_finding(responses: serde_json::Value) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "search",
                "isComplete": true,
                "responses": responses
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        server
    }

    async fn initiated_searches(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("wiremock records requests")
            .iter()
            .filter(|request| {
                request.method.as_str() == "POST" && request.url.path() == "/api/v0/searches"
            })
            .count()
    }

    // A slskd mock whose `transfers/downloads` reports one completed batch (the array shape).
    async fn slskd_queue_mock() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100, "bytesTransferred": 100}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        server
    }

    // A slskd mock whose `transfers/downloads` fails (500) — the sub-queue failure the fail-closed contract must surface.
    async fn slskd_error_mock() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        server
    }

    // Create an enabled soulseek client with a downloads dir (so queue folders resolve a host path), keyed after `with_qbit` so qBittorrent is lower-id.
    async fn with_soulseek_dir(storage: &Storage, server: &MockServer, downloads_dir: &str) {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("k".to_owned()),
                downloads_dir: Some(downloads_dir.to_owned()),
                created_at: 2,
                ..test_util::new_download_client(
                    "slskd",
                    DownloadClientKind::Soulseek,
                    &server.uri(),
                )
            })
            .await
            .expect("create soulseek client");
    }

    #[tokio::test]
    async fn queue_aggregates_across_all_enabled_clients() {
        // With qBittorrent (lowest id) and slskd both enabled, the snapshot must carry
        // BOTH clients' items.
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbit_queue_mock().await;
        with_qbit(&storage, &qbit).await;
        let slskd = slskd_queue_mock().await;
        with_soulseek_dir(&storage, &slskd, "/downloads").await;

        let views = SearchService::new(&storage, dialling_cache())
            .queue()
            .await
            .expect("queue");

        assert_eq!(2, views.len(), "both clients' queues must be concatenated");
        let ids: std::collections::BTreeSet<&str> = views.iter().map(|v| v.id.as_str()).collect();
        assert!(
            ids.contains(QUEUED_HASH),
            "qBittorrent item present: {ids:?}"
        );
        assert!(
            ids.contains("slsk://peer/Album"),
            "soulseek batch present: {ids:?}",
        );
        // Each aggregated item is stamped with its own download-client row
        // id, so a consumer can attribute it to the client it came from rather
        // than conflating two clients by the handle alone.
        let qbit_view = views
            .iter()
            .find(|v| v.id == QUEUED_HASH)
            .expect("qbit item");
        let slsk_view = views
            .iter()
            .find(|v| v.id == "slsk://peer/Album")
            .expect("slsk item");
        assert_ne!(
            qbit_view.client_id, slsk_view.client_id,
            "each item carries its originating client's row id, not a shared key",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn queue_fails_closed_when_one_enabled_client_errors() {
        // If any enabled client's sub-queue fails,
        // queue() returns Err rather than a partial snapshot. The reconciler
        // skips its tick on a queue error, so it never retires a live grab that
        // belongs to the failed client on a view that structurally excludes it.
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbit_queue_mock().await;
        with_qbit(&storage, &qbit).await;
        let slskd = slskd_error_mock().await;
        with_soulseek_dir(&storage, &slskd, "/downloads").await;

        let err = SearchService::new(&storage, dialling_cache())
            .queue()
            .await
            .expect_err("a failed sub-queue must fail the whole snapshot");
        assert!(
            matches!(err, SearchServiceError::Download(_)),
            "got {err:?}"
        );
        storage.close().await;
    }

    // A row the write boundary would refuse, at an address no setting permits.
    async fn with_a_refused_address(storage: &Storage) -> i64 {
        storage
            .download_clients()
            .create(&test_util::new_download_client(
                "refused",
                DownloadClientKind::Qbittorrent,
                "http://169.254.169.254:8080",
            ))
            .await
            .expect("create client")
            .id
    }

    #[tokio::test]
    async fn each_client_s_queue_reads_alone_and_a_failure_uses_a_test_s_words() {
        let TestStorage { storage, dir: _dir } = storage().await;
        with_a_refused_address(&storage).await;
        let slskd = slskd_error_mock().await;
        with_soulseek_dir(&storage, &slskd, "/downloads").await;
        let qbit = qbit_queue_mock().await;
        with_qbit(&storage, &qbit).await;
        let service = SearchService::new(&storage, dialling_cache());

        let mut reads: Vec<Result<Vec<String>, String>> = Vec::new();
        for client in storage.download_clients().enabled().await.expect("clients") {
            reads.push(
                service
                    .client_queue(&client)
                    .await
                    .map(|items| items.into_iter().map(|item| item.id).collect())
                    .map_err(|err| err.client_failure(&client)),
            );
        }

        assert!(
            matches!(
                reads.as_slice(),
                [Err(address), Err(silent), Ok(queued)]
                    if address.starts_with("download-client url host")
                        && silent.contains(" answered with an error (")
                        && queued == &[QUEUED_HASH]
            ),
            "{reads:?}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_address_is_the_whole_read_s_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let slskd = slskd_error_mock().await;
        with_soulseek_dir(&storage, &slskd, "/downloads").await;
        with_a_refused_address(&storage).await;

        let queue = SearchService::new(&storage, dialling_cache()).queue().await;

        assert!(
            matches!(&queue, Err(SearchServiceError::EgressBlocked(_))),
            "the refusal goes before a silent client's error: {queue:?}"
        );
        storage.close().await;
    }

    // A SABnzbd that holds the `cider` category and answers each upload with `nzo_id`; `uploads` uploads are expected.
    async fn sabnzbd_accepting(nzo_id: &str, uploads: u64) -> MockServer {
        let server = MockServer::start().await;
        // Assembled: SABnzbd's category list and its reply to an upload.
        Mock::given(method("GET"))
            .and(query_param("mode", "get_cats"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"categories": ["*", "cider"]})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(query_param("mode", "addfile"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"status": true, "nzo_ids": [nzo_id]})),
            )
            .expect(uploads)
            .mount(&server)
            .await;
        server
    }

    // An NZBGet that takes one NZB as job 11 and then lists it.
    async fn nzbget_accepting() -> MockServer {
        let server = MockServer::start().await;
        // Assembled: NZBGet's reply to an append and its group list after it.
        Mock::given(method("POST"))
            .and(body_partial_json(serde_json::json!({"method": "append"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"version": "1.1", "result": 11})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(
                serde_json::json!({"method": "listgroups"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "version": "1.1",
                "result": [{
                    "NZBID": 11,
                    "NZBName": "The.Matrix.1999.1080p.WEB-DL-FLUX",
                    "NZBFilename": "The.Matrix.1999.1080p.WEB-DL-FLUX.nzb",
                    "Kind": "NZB",
                    "Category": "cider",
                    "Status": "QUEUED",
                    "FileSizeLo": 4400,
                    "FileSizeHi": 0,
                    "RemainingSizeLo": 4400,
                    "RemainingSizeHi": 0
                }]
            })))
            .mount(&server)
            .await;
        server
    }

    async fn with_nzbget(storage: &Storage, server: &MockServer) -> i64 {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::Password,
                username: Some("nzbget".to_owned()),
                password: Some("nzbget-pass".to_owned()),
                ..test_util::new_download_client(
                    "nzbget",
                    DownloadClientKind::Nzbget,
                    &server.uri(),
                )
            })
            .await
            .expect("create client")
            .id
    }

    async fn with_sabnzbd(storage: &Storage, server: &MockServer) -> i64 {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("sab-key".to_owned()),
                ..test_util::new_download_client("sab", DownloadClientKind::Sabnzbd, &server.uri())
            })
            .await
            .expect("create client")
            .id
    }

    // A `newznab` indexer named `usenet` that serves [`NZB_BYTES`] once.
    async fn usenet_indexer_serving_the_nzb(storage: &Storage) -> MockServer {
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/getnzb/1.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
            .expect(1)
            .mount(&indexer)
            .await;
        create_indexer_of_kind(
            storage,
            "usenet",
            TrackerKind::Newznab,
            format!("{}/api", indexer.uri()),
        )
        .await;
        indexer
    }

    // Grab the `usenet` indexer's NZB, its link carrying [`INDEXER_KEY`].
    async fn grab_the_nzb(storage: &Storage, indexer: &MockServer) -> GrabAck {
        SearchService::new(storage, dialling_cache())
            .grab(
                &GrabRelease {
                    release_id: "rid".to_owned(),
                    title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                    download_url: format!("{}/getnzb/1.nzb?apikey={INDEXER_KEY}", indexer.uri()),
                    indexer: Some("usenet".to_owned()),
                },
                None,
                None,
                100,
            )
            .await
            .expect("the NZB is grabbed")
    }

    async fn grabbed_on(storage: &Storage) -> Vec<i64> {
        storage
            .grab_history()
            .list()
            .await
            .expect("list")
            .into_iter()
            .map(|grab| grab.download_client)
            .collect()
    }

    fn grabbed_as(external_id: &str) -> GrabAck {
        GrabAck {
            id: 1,
            release_id: "rid".to_owned(),
            status: "grabbed".to_owned(),
            external_id: Some(external_id.to_owned()),
        }
    }

    struct ItemTorrent {
        download_url: String,
        prio: Arc<std::sync::Mutex<Vec<String>>>,
        qbit: MockServer,
        _tracker: MockServer,
    }

    async fn item_torrent(storage: &Storage, name: &str, files: &[(&[&str], u64)]) -> ItemTorrent {
        let qbit = qbit_add_mock().await;
        let listing: Vec<serde_json::Value> = files
            .iter()
            .map(|(parts, _)| serde_json::json!({ "name": format!("{name}/{}", parts.join("/")) }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(listing))
            .mount(&qbit)
            .await;
        let prio = Arc::new(std::sync::Mutex::new(Vec::new()));
        let capture = Arc::clone(&prio);
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/filePrio"))
            .and(body_string_contains("hash="))
            .respond_with(move |req: &Request| {
                capture
                    .lock()
                    .expect("the file selection capture is not poisoned")
                    .push(String::from_utf8_lossy(&req.body).into_owned());
                ResponseTemplate::new(200)
            })
            .mount(&qbit)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/start"))
            .and(body_string_contains("hashes="))
            .respond_with(ResponseTemplate::new(200))
            .mount(&qbit)
            .await;
        with_qbit(storage, &qbit).await;
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/item.torrent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(pack_torrent_bytes(name, files), "application/x-bittorrent"),
            )
            .mount(&tracker)
            .await;
        ItemTorrent {
            download_url: format!("{}/dl/item.torrent", tracker.uri()),
            prio,
            qbit,
            _tracker: tracker,
        }
    }

    async fn item_slskd(storage: &Storage, folder: &str, files: &[&str]) -> MockServer {
        let server = MockServer::start().await;
        let listed: Vec<serde_json::Value> = files
            .iter()
            .map(|file| serde_json::json!({"filename": file, "size": 100}))
            .collect();
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{"name": folder, "files": listed}])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(SLSKD_BATCHES))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                "failures": []
            })))
            .mount(&server)
            .await;
        with_soulseek(storage, &server).await;
        server
    }

    // The item matcher records an expectation of one file in its own folder
    // under the file's link.
    async fn item_link(storage: &Storage, peer_path: &str) -> String {
        let link = format!(
            "slsk://peer/{}",
            cider_common::path::encode_path_segment(peer_path)
        );
        let folder = peer_path
            .rsplit_once(['\\', '/'])
            .map_or(peer_path, |(folder, _name)| folder)
            .to_owned();
        storage
            .soulseek_expectations()
            .record(
                &[(
                    &super::release_id_of_url(&link),
                    &SoulseekMatch::one_file(folder),
                )],
                100,
            )
            .await
            .expect("the item's match-time expectation is stored");
        link
    }

    fn item_release(download_url: &str) -> GrabRelease {
        GrabRelease {
            release_id: "itemid".to_owned(),
            title: "Various Artists - Compilation".to_owned(),
            download_url: download_url.to_owned(),
            indexer: None,
        }
    }

    async fn push_item(
        storage: &Storage,
        download_url: &str,
        album_id: i64,
        track_id: i64,
    ) -> Result<cider_storage::GrabRecord, super::PushError> {
        let router = super::StoredClients::new(storage.clone(), dialling_cache());
        SearchService::new(storage, dialling_cache())
            .push_release(
                super::PushRequest {
                    release: &item_release(download_url),
                    fetch_by_label: false,
                    target: super::PushTarget::TrackItem { album_id, track_id },
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb: None,
                },
                &router,
                100,
            )
            .await
            .map(|pushed| pushed.grab)
    }

    async fn second_track(storage: &Storage, album_id: i64) -> i64 {
        storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("the album's tracks read")
            .get(1)
            .expect("the seeded album has a second track")
            .id
    }

    async fn request_bodies(server: &MockServer, endpoint: &str) -> Vec<serde_json::Value> {
        server
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| request.url.path() == endpoint)
            .map(|request| serde_json::from_slice(&request.body).expect("the request body is JSON"))
            .collect()
    }

    async fn assert_refused_unrecorded(
        reason: &str,
        storage: &Storage,
        client: &MockServer,
        pushed: &Result<cider_storage::GrabRecord, super::PushError>,
    ) {
        let enqueues = client
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| [QBIT_ADD, SLSKD_BATCHES].contains(&request.url.path()))
            .count();
        assert!(
            matches!(
                pushed,
                Err(super::PushError::Push(SearchServiceError::Invalid(refused))) if refused == reason
            ),
            "the item push is refused as `{reason}`: {pushed:?}",
        );
        assert_eq!(
            (0, 0),
            (
                enqueues,
                storage
                    .grab_history()
                    .list()
                    .await
                    .expect("the grab history reads")
                    .len(),
            ),
            "a refused item push enqueues nothing and records no grab",
        );
    }

    async fn seed_series_episodes(
        storage: &Storage,
        season: u16,
        numbers: &[u16],
    ) -> (i64, Vec<i64>) {
        let untitled: Vec<(u16, Option<&str>)> =
            numbers.iter().map(|&number| (number, None)).collect();
        seed_titled_series_episodes(storage, season, &untitled).await
    }

    async fn seed_titled_series_episodes(
        storage: &Storage,
        season: u16,
        episodes: &[(u16, Option<&str>)],
    ) -> (i64, Vec<i64>) {
        use cider_storage::{NewEpisode, NewSeason, NewSeries};

        let ts = |secs: i64| Timestamp::from_second(secs).expect("timestamp");
        let placement = Placement {
            root_folder_id: test_util::seed_root_folder(storage, "/tv", MediaType::Tv).await,
            quality_profile_id: test_util::seed_quality_profile(storage, super::default_profile())
                .await,
        };
        let series = storage
            .series()
            .create(&NewSeries {
                year: Some(2008),
                ..test_util::new_series(81_189, "Show", placement)
            })
            .await
            .expect("series");
        let season_id = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: season,
                monitored: true,
            })
            .await
            .expect("season")
            .id;
        let mut ids = Vec::with_capacity(episodes.len());
        for &(number, title) in episodes {
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id,
                    number,
                    absolute_number: None,
                    title: title.map(str::to_owned),
                    aired_at: Some(ts(1_000)),
                    monitored: true,
                })
                .await
                .expect("episode");
            ids.push(episode.id);
        }
        (series.id, ids)
    }

    async fn push_episode_pack(
        storage: &Storage,
        download_url: &str,
        series_id: i64,
        episode_ids: Vec<i64>,
    ) -> Result<cider_storage::GrabRecord, super::PushError> {
        let router = super::StoredClients::new(storage.clone(), dialling_cache());
        SearchService::new(storage, dialling_cache())
            .push_release(
                super::PushRequest {
                    release: &GrabRelease {
                        release_id: "packid".to_owned(),
                        title: "Show.S03.1080p.WEB-DL".to_owned(),
                        download_url: download_url.to_owned(),
                        indexer: None,
                    },
                    fetch_by_label: false,
                    target: super::PushTarget::EpisodePack {
                        series_id,
                        episode_ids,
                    },
                    by: GrabbedBy::Cider,
                    hint: None,
                    nzb: None,
                },
                &router,
                100,
            )
            .await
            .map(|pushed| pushed.grab)
    }

    async fn assert_pushed_whole(qbit: &MockServer, grab: &cider_storage::GrabRecord) {
        let paths: Vec<String> = qbit
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .map(|request| request.url.path().to_owned())
            .filter(|path| {
                [
                    QBIT_ADD,
                    "/api/v2/torrents/files",
                    "/api/v2/torrents/filePrio",
                    "/api/v2/torrents/start",
                ]
                .contains(&path.as_str())
            })
            .collect();
        assert_eq!(
            (vec![QBIT_ADD.to_owned()], GrabStatus::Grabbed),
            (paths, grab.status),
            "a pack with no readable file list is added once, with no file selection and no resume",
        );
    }

    async fn assert_pack_refused(
        storage: &Storage,
        client: &MockServer,
        pushed: &Result<cider_storage::GrabRecord, super::PushError>,
    ) {
        let enqueues = client
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| request.url.path() == QBIT_ADD)
            .count();
        assert!(
            matches!(
                pushed,
                Err(super::PushError::Push(SearchServiceError::Download(
                    cider_download::DownloadError::CopyRefused {
                        reason,
                        fault: cider_download::CopyFault::Release,
                    }
                ))) if reason == super::NO_EPISODE_FILE
            ),
            "the pack is refused as the copy's own fault: {pushed:?}",
        );
        assert_eq!(
            (0, 0),
            (
                enqueues,
                storage
                    .grab_history()
                    .list()
                    .await
                    .expect("the grab history reads")
                    .len(),
            ),
            "a refused pack enqueues nothing and records no grab",
        );
    }
}

#[cfg(test)]
mod folder_display_name_tests {
    use super::folder_display_name;

    #[test]
    fn folder_display_name_is_the_basename_across_separators() {
        assert_eq!("Album", folder_display_name(r"Music\Artist\Album"));
        assert_eq!("Album", folder_display_name("Music/Artist/Album/"));
        assert_eq!("Album", folder_display_name("Album"));
        assert_eq!("Album", folder_display_name(r"Mixed/Sep\Album\"));
    }
}
