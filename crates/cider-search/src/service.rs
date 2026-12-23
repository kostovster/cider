//! Storage-backed search / grab / queue entry points the REST layer
//! drive.
//!
//! `cider-api` may depend on this orchestrator and `cider-storage`, but
//! never on the adapter crates (`cider-indexers` / `cider-download`)
//! directly. So the
//! adapter-touching work lives here.
//!
//! Search results are ephemeral — there is no server-side cache.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use cider_core::{
    GrabTargetKind, MediaType, ProfileLanguage, QualityProfile, QualityTier, TrackerKind,
};
use cider_download::{
    DownloadClient, DownloadClientExt as _, DownloadClientId, DownloadHandle, QueueItem,
    QueueState, TransferFailures,
};
use cider_http::cache::CacheStatus;
use cider_indexers::{IndexerCategory, IndexerId};
use cider_storage::{
    AnswerCache, DownloadClientRecord, IndexerRecord, IndexerSearchOutcome, SearchDial,
    SearchOutcomeKind, SitOutChange, SourceCause, Storage, StorageError,
};
use futures_util::future;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AdapterCache;
use crate::adapters;
use crate::album_match::ExpectedAlbum;
use crate::error::SearchServiceError;
use crate::orchestrator::{
    self, DialOutcome, DialledIndexer, SearchContext, SearchOrchestrator, SearchOutcome,
    SearchQuery, SearchTarget,
};
use crate::release_fetch;

mod album_search;
#[cfg(test)]
mod fixtures;
mod grab;
mod listing_check;
mod release_view;
mod search_result;
mod soulseek;
mod track_search;

pub use album_search::{
    AlbumCandidates, AlbumRequest, CandidatesFor, FailedLeg, JudgedReleases, PeerFolder,
    peer_file_folder, peer_folder,
};
pub use grab::{
    GrabAck, GrabRelease, MediaTarget, PushError, PushRequest, PushTarget, Pushed, ReleaseOrigin,
};
pub use listing_check::VerifyFor;
#[cfg(feature = "test-util")]
pub use release_view::ReleaseViewParts;
pub use release_view::{ReleaseView, ScoreView, rank_releases};
pub use search_result::{
    Diagnosed, IndexerFailureView, IndexerFailures, ReleaseSearchView, SkippedSourceView,
    SourceCauseView, TargetedSearch, UnmatchedRelease,
};
pub use track_search::{TrackRequest, TrackSearch};

use release_view::Barred;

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
            let built = match release_fetch::load_session_for(self.storage, record.id).await {
                Ok(session) => {
                    let hash = adapters::indexer_config_hash(record, session.as_ref());
                    self.clients.indexer(record.id, hash, |policy| {
                        adapters::build_indexer(record, session, policy)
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
            .filter(
                |record| match adapters::routing_categories(record, &policy) {
                    Ok(served) => {
                        categories.is_empty() || orchestrator::routes(&served, categories)
                    }
                    Err(err) => {
                        tracing::debug!(
                            indexer = %record.name,
                            error = %err,
                            "search: skipping unbuildable indexer row"
                        );
                        false
                    }
                },
            )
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
            let client = adapters::cached_download_client(&self.clients, record)?;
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
        let queue = adapters::cached_download_client(&self.clients, record)?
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
            client: adapters::cached_download_client(clients, record)?,
        })
    }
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

#[cfg(test)]
mod test;
