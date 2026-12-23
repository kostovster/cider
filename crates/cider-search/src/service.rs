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
mod test;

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
