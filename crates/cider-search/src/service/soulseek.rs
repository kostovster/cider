//! The Soulseek leg of a search: asks each slskd and turns the matched folders
//! and files into releases.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cider_common::slsk::SEPARATORS;
use cider_core::{
    QualityProfile, QualityTier, ReleaseProtocol, SoulseekMatch, SourceSignals, TrackerKind,
};
use cider_indexers::{Indexer, IndexerId, Release, SearchRequest};
use cider_storage::{BlocklistSnapshot, IndexerRecord};
use jiff::Timestamp;
use url::Url;

use crate::adapters;
use crate::album_match::{
    AlbumCandidate, Credit, ExpectedAlbum, SoulseekQuery, match_albums, seen_folders,
};
use crate::error::SearchServiceError;
use crate::orchestrator::{
    self, DialDeadline, DialOutcome, DialRun, DialledIndexer, RankedRelease, SearchContext,
    SearchTarget, fanout_deadline,
};
use crate::scoring::{MarkerScope, ReleaseSignals, TierSource, UnmatchedReason, unmatched_reason};

use super::SearchService;
use super::release_view::{Barred, GrabFiles, ReleaseView};
use super::search_result::{IndexerFailures, UnmatchedRelease};

// The Soulseek leg's wall-time cap for one album when the caller passes no
// deadline (the engine loop) is the longest of its searches' own deadlines
// (each its request timeout, the wait for a rate token or a search slot
// included, plus the fan-out margin) plus this margin, so a loop search queued
// behind picker searches still polls a whole ceiling, ends on its own and
// returns its last poll. Further Soulseek rows get only the remainder.
const SOULSEEK_TICK_MARGIN: Duration = Duration::from_secs(5);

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

// What every view of one Soulseek leg shares.
#[derive(Clone, Copy)]
pub(super) struct LegViews<'leg> {
    names: &'leg HashMap<IndexerId, String>,
    blocklist: &'leg BlocklistSnapshot,
    served_by: IndexerId,
    indexers: &'leg BTreeSet<IndexerId>,
    now: Timestamp,
}

pub(super) struct SoulseekLeg<C> {
    pub(super) kept: Vec<ReleaseView>,
    candidates: Vec<C>,
    pub(super) releases: Vec<Release>,
    pub(super) failures: IndexerFailures,
}

// What a Soulseek search found to grab: an album folder or one file.
#[derive(Clone, Copy)]
pub(super) struct SoulseekFind<'find> {
    pub(super) title: &'find str,
    pub(super) download_url: &'find Url,
    pub(super) size_bytes: u64,
    pub(super) source_signals: Option<SourceSignals>,
    pub(super) tier: QualityTier,
    pub(super) matched: &'find SoulseekMatch,
    pub(super) barred: Barred<'find>,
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

struct SoulseekIndexers {
    records: Vec<IndexerRecord>,
    names: HashMap<IndexerId, String>,
    indexers: Vec<(IndexerId, Arc<dyn cider_indexers::Indexer>)>,
    sat_out: IndexerFailures,
}

impl SearchService<'_> {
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
    pub(super) async fn soulseek_leg<C, M, V>(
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
            let hash = adapters::indexer_config_hash(record, None);
            match self.clients.indexer(record.id, hash, |policy| {
                adapters::build_indexer(record, None, policy)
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
    view.files = GrabFiles::AlbumFolder {
        extensions: candidate.audio_extensions.clone(),
        taken: candidate.taken.clone(),
    };
    view
}

// A Soulseek find ranks on its files' tier, never its name, and its release id
// is stamped against the blocklist exactly as a torrent's is.
pub(super) fn soulseek_view(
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

#[cfg(test)]
mod tests;
