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
use std::time::Duration;

use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier, TrackerKind};
use cider_http::cache::CacheStatus;
use cider_indexers::{IndexerCategory, IndexerId};
use cider_storage::{
    AnswerCache, IndexerRecord, IndexerSearchOutcome, SearchDial, SearchOutcomeKind, SitOutChange,
    SourceCause, Storage, StorageError,
};
use jiff::Timestamp;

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
mod queue;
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
pub use queue::{ErrorCause, QueueItemView, QueueStateView};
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
