use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

use cider_api::config_routes::library_scan::{self as scan_routes, ReviewDecisionLock};
use cider_api::{ReviewDecisionView, ScanReviewExecutor};
use cider_common::error::CiderError;
use cider_core::{CandidateRef, MbId, MediaType, MusicRef, RootFolder};
use cider_import::music::{self as music_import, TookTrack};
use cider_import::place;
use cider_import::{ImportError, UnitFiles};
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, PlexClient};
use cider_metadata::matcher::Candidate;
use cider_parser::LibraryName;
use cider_storage::{ReviewMedia, ReviewStatus, ScanPhase, ScanReviewItem, Storage};

use crate::library_scan::walk::{self, ScanUnit, UnitOnDisk};
use crate::library_scan::{ScanError, ScanPipeline as _};
use crate::music::MusicCollaborators;

use super::music_judge::{Contender, MusicJudging, MusicSearched, PROVEN_CANDIDATES_PER_UNIT};
use super::plex_looks::{AlbumLooks, CoverSources};
use super::plex_merge::SplitAlbumMerges;
use super::{CiderScanPipeline, Halt, REFRESH_SITE, RecordedFiles, music_adopt};

const REJUDGE_SCAN_POLL: Duration = Duration::from_secs(30);

pub(super) const REJUDGE_REPEAT: Duration = Duration::from_mins(15);

// A pending music row is judged again this long after its last judgement, so a
// release MusicBrainz lists later is found without a click.
pub(super) const REJUDGE_AFTER: SignedDuration = SignedDuration::from_hours(7 * 24);

const PENDING_PAGE: u16 = 200;

/// Run the review pass at boot and then every [`REJUDGE_REPEAT`], logging
/// what the boot pass did and every later pass that settled, adopted or kept
/// a row; after each pass `plex` is asked to merge the entries of the moved
/// albums that are due, as [`SplitAlbumMerges`] says, then given the albums'
/// genres and sharper covers, as [`AlbumLooks`] says.
pub async fn run_review_rejudge(
    pipeline: Arc<CiderScanPipeline>,
    plex: Option<Arc<PlexClient>>,
    covers: CoverSources,
) {
    let mut merges = SplitAlbumMerges::new(plex.clone(), Timestamp::now());
    let looks = AlbumLooks::new(plex, covers, pipeline.stop.clone());
    let mut repeat = tokio::time::interval(REJUDGE_REPEAT);
    repeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    repeat.tick().await;
    log_rejudged(pipeline.rejudge_pending_reviews().await);
    merge_split_plex_albums(&pipeline.storage, &mut merges).await;
    look_at_plex_albums(&pipeline.storage, &looks).await;
    loop {
        repeat.tick().await;
        match pipeline.rejudge_pending_reviews().await {
            Ok(tally) if tally.settled + tally.adopted + tally.kept == 0 => {}
            pass => log_rejudged(pass),
        }
        merge_split_plex_albums(&pipeline.storage, &mut merges).await;
        look_at_plex_albums(&pipeline.storage, &looks).await;
    }
}

async fn look_at_plex_albums(storage: &Storage, looks: &AlbumLooks) {
    if let Err(err) = looks.pass(storage, Timestamp::now()).await {
        tracing::warn!(
            error = %err,
            "[scan] the albums' genres and covers could not be read or recorded for Plex",
        );
    }
}

pub(super) async fn merge_split_plex_albums(storage: &Storage, merges: &mut SplitAlbumMerges) {
    if let Err(err) = merges.pass(storage, Timestamp::now()).await {
        tracing::warn!(
            error = %err,
            "[scan] the albums moved into their folders could not be read to merge their Plex entries",
        );
    }
}

fn log_rejudged(pass: Result<Rejudged, ScanError>) {
    match pass {
        Ok(tally) => tracing::info!(
            settled = tally.settled,
            adopted = tally.adopted,
            kept = tally.kept,
            unjudged = tally.unjudged,
            "[scan] judged the pending review rows again",
        ),
        Err(err) => tracing::warn!(
            error = %err,
            "[scan] the pending review rows could not be judged again",
        ),
    }
}

/// What one pass over the pending review rows did, row by row.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rejudged {
    /// Rows of any media resolved as skipped because their folder is gone or
    /// holds no importable file, or the library records every file of it, and
    /// music rows whose files settled as copies of files the library holds.
    pub settled: usize,
    /// Rows adopted onto the candidate their files prove, and resolved.
    pub adopted: usize,
    /// Rows judged and left pending.
    pub kept: usize,
    /// Rows left unjudged: the provider did not answer, or cider failed.
    pub unjudged: usize,
}

impl Rejudged {
    fn count(&mut self, id: i64, judged: Result<Rejudgement, ScanError>) -> bool {
        let unjudged = match judged {
            Ok(Rejudgement::Adopted { .. }) => {
                self.adopted += 1;
                None
            }
            Ok(Rejudgement::Dissolved { resolved: true }) => {
                self.settled += 1;
                None
            }
            Ok(Rejudgement::Dissolved { resolved: false } | Rejudgement::Kept) => {
                self.kept += 1;
                None
            }
            Ok(Rejudgement::Unjudged(reason)) => Some(reason),
            Err(err) => Some(err.to_string()),
        };
        if let Some(reason) = &unjudged {
            tracing::warn!(
                review_item = id,
                reason = %reason,
                "[scan] the review row could not be judged again; it waits for the next pass",
            );
            self.unjudged += 1;
        }
        unjudged.is_none()
    }
}

impl CiderScanPipeline {
    /// Settle every pending review row the system can, then judge each pending
    /// music row not judged in the last 7 days: adopted when its files prove a
    /// candidate, settled when the library holds every file's content, else
    /// stamped, or left unstamped when the provider did not answer.
    ///
    /// # Errors
    /// [`ScanError`] when the pending rows, their folders or the scan's state
    /// cannot be read.
    pub async fn rejudge_pending_reviews(self: &Arc<Self>) -> Result<Rejudged, ScanError> {
        let settled = self.settle_pending_reviews().await?;
        let judged_before = (Timestamp::now() - REJUDGE_AFTER).as_second();
        let pending = self
            .storage
            .scan_review_items()
            .due_pending(ReviewMedia::Music, judged_before)
            .await?;
        let tally = match self.music.clone() {
            Some(bundle) => {
                let adopter = ReviewAdopter {
                    storage: self.storage.clone(),
                    executor: Arc::<Self>::clone(self),
                    decisions: self.decisions.clone(),
                };
                self.rejudge_rows(&bundle, &adopter, pending, judged_before)
                    .await?
            }
            None => Rejudged {
                unjudged: pending.len(),
                ..Rejudged::default()
            },
        };
        Ok(Rejudged {
            settled: settled.strict_add(tally.settled),
            ..tally
        })
    }

    // A gone or emptied folder settles only while its root is not held back by the sanity brake, which counts the root's pending rows.
    async fn settle_pending_reviews(&self) -> Result<usize, ScanError> {
        let rows = self.pending_reviews().await?;
        let roots = self.storage.root_folders().list().await?;
        let mut under: BTreeMap<i64, RootRows<'_>> = BTreeMap::new();
        for row in rows {
            let Some(root) = super::review_root(&roots, &row) else {
                continue;
            };
            let settlement = self.settlement_of(&row, root, &roots).await?;
            let held = under.entry(root.id).or_insert_with(|| RootRows {
                root,
                pending: 0,
                settles: Vec::new(),
            });
            held.pending += 1;
            if let Some(settlement) = settlement {
                held.settles.push((row.id, settlement));
            }
        }
        let mut settled = 0;
        for RootRows {
            root,
            pending: total,
            settles,
        } in under.into_values()
        {
            let missing = settles
                .iter()
                .filter(|(_, settlement)| settlement.is_missing())
                .count();
            let braked = crate::file_reconcile::brake_holds(missing, total);
            if braked {
                tracing::warn!(
                    root_folder = %super::sanitized(&root.path),
                    missing,
                    total,
                    "[scan] half or more of the pending review rows under this root folder name \
                     a folder that is gone; none of them leaves the queue until the root is \
                     checked",
                );
            }
            for (id, settlement) in settles {
                if braked && settlement.is_missing() {
                    continue;
                }
                self.wait_out_a_scan().await?;
                if self.settle_review(id).await? {
                    settled += 1;
                }
            }
        }
        Ok(settled)
    }

    async fn pending_reviews(&self) -> Result<Vec<ScanReviewItem>, ScanError> {
        let page_size = i64::from(PENDING_PAGE);
        let mut rows = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .storage
                .scan_review_items()
                .list_pending(page_size, offset)
                .await?;
            let last = page.len() < usize::from(PENDING_PAGE);
            rows.extend(page);
            if last {
                return Ok(rows);
            }
            offset += page_size;
        }
    }

    pub(super) async fn settlement_of(
        &self,
        row: &ScanReviewItem,
        root: &RootFolder,
        roots: &[RootFolder],
    ) -> Result<Option<Settlement>, ScanError> {
        let on_disk = super::read_under_mounted(row, root, roots)
            .await
            .map_err(|err| ScanError::from(ImportError::from(err)))?;
        Ok(match on_disk {
            None | Some(UnitOnDisk::Unreadable(_) | UnitOnDisk::Partial(_)) => None,
            Some(UnitOnDisk::Gone) => Some(Settlement::Gone),
            Some(UnitOnDisk::Present(unit)) if unit.files.is_empty() => Some(Settlement::Emptied),
            Some(UnitOnDisk::Present(unit)) if unit.media_type == MediaType::Music => {
                self.music_settlement(&unit).await?
            }
            Some(UnitOnDisk::Present(unit)) => self
                .is_adopted(&unit)
                .await?
                .then_some(Settlement::Recorded),
        })
    }

    async fn music_settlement(&self, unit: &ScanUnit) -> Result<Option<Settlement>, ScanError> {
        let recorded = RecordedFiles::of(&self.storage, unit, None).await?;
        let settlement = if 0 < recorded.elsewhere {
            Settlement::Recorded
        } else {
            Settlement::Unreadable
        };
        Ok((UnitFiles::read(&recorded.unrecorded).await?.count() == 0).then_some(settlement))
    }

    async fn rejudge_rows(
        &self,
        bundle: &MusicCollaborators,
        adopter: &ReviewAdopter,
        pending: Vec<i64>,
        judged_before: i64,
    ) -> Result<Rejudged, ScanError> {
        let mut tally = Rejudged::default();
        let mut settled_on_disk = false;
        for id in pending {
            self.wait_out_a_scan().await?;
            if let Some(row) = self
                .storage
                .scan_review_items()
                .due(id, judged_before)
                .await?
            {
                let judged_at = Timestamp::now();
                let judged = self.rejudge(bundle, adopter, &row).await;
                settled_on_disk |= matches!(
                    judged,
                    Ok(Rejudgement::Adopted { removed: true } | Rejudgement::Dissolved { .. })
                );
                if tally.count(id, judged) {
                    self.storage
                        .scan_review_items()
                        .mark_judged(id, judged_at.as_second())
                        .await?;
                }
            }
        }
        // Plex lists a deleted or moved copy until it scans its folder again.
        if settled_on_disk {
            cider_mediaserver::refresh_all(
                bundle.notifiers(),
                MediaType::Music,
                DEFAULT_REFRESH_TIMEOUT,
                REFRESH_SITE,
            )
            .await;
        }
        Ok(tally)
    }

    async fn wait_out_a_scan(&self) -> Result<(), ScanError> {
        while self.storage.scan_run().get().await?.state == ScanPhase::Running {
            tokio::time::sleep(REJUDGE_SCAN_POLL).await;
        }
        Ok(())
    }

    async fn rejudge(
        &self,
        bundle: &MusicCollaborators,
        adopter: &ReviewAdopter,
        row: &ScanReviewItem,
    ) -> Result<Rejudgement, ScanError> {
        let roots = self.storage.root_folders().list().await?;
        let on_disk = walk::read_unit_on_pool(&row.path, MediaType::Music, roots.clone())
            .await
            .map_err(|err| ScanError::from(ImportError::from(err)))?;
        match on_disk {
            UnitOnDisk::Partial(unit) | UnitOnDisk::Present(unit) => {
                let root_folder_id = unit
                    .files
                    .first()
                    .and_then(|file| place::owning_root(&roots, MediaType::Music, Path::new(file)))
                    .map(|root| root.id);
                match root_folder_id {
                    Some(root_folder_id) => {
                        let judging = MusicJudging {
                            bundle,
                            unit: &unit,
                            root_folder_id,
                            now: Timestamp::now(),
                        };
                        match self.rejudge_unit(&judging, adopter, row).await {
                            Ok(judged) => Ok(judged),
                            Err(Halt::Unanswered(unanswered)) => {
                                Ok(Rejudgement::Unjudged(unanswered.as_str().to_owned()))
                            }
                            Err(Halt::Failed(err)) => Err(err),
                        }
                    }
                    None => Ok(Rejudgement::Kept),
                }
            }
            UnitOnDisk::Gone | UnitOnDisk::Unreadable(_) => Ok(Rejudgement::Kept),
        }
    }

    // The proof runs outside the review decision lock; the Adopt takes its turn
    // with the operator's decisions, so one made first stands.
    async fn rejudge_unit(
        &self,
        judging: &MusicJudging<'_>,
        adopter: &ReviewAdopter,
        row: &ScanReviewItem,
    ) -> Result<Rejudgement, Halt> {
        let listed = Contender::listed_on(row)?;
        let tried: HashSet<CandidateRef> = listed.iter().map(Contender::id).collect();
        let mut named: Vec<MbId> = listed
            .iter()
            .map(|contender| contender.artist.clone())
            .collect();
        let contenders = self.unremoved(judging.unit, listed).await?;
        if let Some(contender) = self.first_proven(judging, contenders).await? {
            return Ok(adopter.judged(row.id, &contender).await);
        }
        let Some(MusicSearched {
            parsed, verdict, ..
        }) = self.search_music(judging.bundle, judging.unit).await?
        else {
            return Ok(Rejudgement::Kept);
        };
        let candidates = super::review_order(verdict);
        if !self.relist(row, parsed, &candidates).await? {
            return Ok(Rejudgement::Kept);
        }
        let fresh = Contender::all(candidates.iter())
            .filter(|contender| !tried.contains(&contender.id()))
            .take(PROVEN_CANDIDATES_PER_UNIT)
            .collect();
        let contenders = self.unremoved(judging.unit, fresh).await?;
        if let Some(contender) = self.first_proven(judging, contenders).await? {
            return Ok(adopter.judged(row.id, &contender).await);
        }
        named.extend(Contender::all(candidates.iter()).map(|contender| contender.artist));
        self.dissolve(judging, row, &named)
            .await
            .map_err(Halt::from)
    }

    // `named`: the artists the row's candidates credit, whose tracks the
    // folder's files are also heard against.
    async fn dissolve(
        &self,
        judging: &MusicJudging<'_>,
        row: &ScanReviewItem,
        named: &[MbId],
    ) -> Result<Rejudgement, ScanError> {
        let mut artists = Vec::new();
        for mb_id in named {
            if let Some(artist) = self.storage.artists().by_mb_id(mb_id).await?
                && !artists.contains(&artist.id)
            {
                artists.push(artist.id);
            }
        }
        let settled = {
            let _turn = self.decisions.turn().await;
            let _adopting = self.adoptions.turn().await;
            let pending = self
                .storage
                .scan_review_items()
                .get(row.id)
                .await?
                .is_some_and(|row| row.state == ReviewStatus::Pending);
            let recorded = RecordedFiles::of(&self.storage, judging.unit, None).await?;
            if !pending {
                return Ok(Rejudgement::Kept);
            }
            let unit = UnitFiles::read(&recorded.unrecorded).await?;
            let readable = unit.readable();
            if readable.is_empty() {
                return Ok(Rejudgement::Kept);
            }
            let settled = music_import::settle_library_copies(
                &self.storage,
                None,
                &readable,
                self.listening(&artists),
                judging.now,
            )
            .await?;
            let took: Vec<TookTrack> = settled
                .iter()
                .filter_map(|settled| TookTrack::of(&settled.outcome))
                .collect();
            music_import::drop_partials(&self.storage, unit.unreadable(), &took, judging.now)
                .await?;
            self.tell_settled(&settled, None).await;
            settled
                .iter()
                .filter(|settled| music_adopt::settled_elsewhere(settled))
                .count()
        };
        if settled == 0 {
            return Ok(Rejudgement::Kept);
        }
        Ok(Rejudgement::Dissolved {
            resolved: self.settle_review(row.id).await?,
        })
    }

    // Stores a fresh search's reading and candidates on the row, as the scan
    // does; false when the row is no longer pending.
    async fn relist(
        &self,
        row: &ScanReviewItem,
        parsed: Option<LibraryName>,
        candidates: &[Candidate<MusicRef>],
    ) -> Result<bool, ScanError> {
        let parsed_year = parsed.as_ref().and_then(super::parsed_year);
        let guess = parsed.map(super::parsed_guess);
        Ok(scan_routes::relist(
            &self.storage,
            &self.decisions,
            row.id,
            guess.as_ref(),
            &super::review_candidates(candidates, parsed_year),
        )
        .await?)
    }
}

enum Rejudgement {
    // `removed`: the adoption deleted a file from disk, as a copy or replaced.
    Adopted { removed: bool },
    // `resolved`: the row then left the queue.
    Dissolved { resolved: bool },
    Kept,
    Unjudged(String),
}

impl Rejudgement {
    // A refused Adopt is kept on the row, so only a `5xx`, which a retry can
    // clear, leaves the row for the next pass.
    fn of(adopted: Result<ReviewDecisionView, CiderError>) -> Self {
        match adopted {
            Ok(ReviewDecisionView::AlbumAdopted(album)) => Self::Adopted {
                removed: 0 < album.removed,
            },
            Ok(ReviewDecisionView::Adopted | ReviewDecisionView::Skipped) => {
                Self::Adopted { removed: false }
            }
            Err(err) if err.status().is_server_error() => Self::Unjudged(err.log_text()),
            Err(_) => Self::Kept,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Settlement {
    Gone,
    Emptied,
    Unreadable,
    Recorded,
}

impl Settlement {
    const fn is_missing(self) -> bool {
        matches!(self, Self::Gone | Self::Emptied | Self::Unreadable)
    }

    pub(super) const fn reason(self) -> &'static str {
        match self {
            Self::Gone => "its folder is gone",
            Self::Emptied => "its folder holds no media file",
            Self::Unreadable => "its folder holds no audio file that reads",
            Self::Recorded => "the library records every file of its folder it can place",
        }
    }
}

// The pending rows under one root folder, counted for the sanity brake, and those that would settle.
struct RootRows<'root> {
    root: &'root RootFolder,
    pending: usize,
    settles: Vec<(i64, Settlement)>,
}

struct ReviewAdopter {
    storage: Storage,
    executor: Arc<dyn ScanReviewExecutor>,
    decisions: ReviewDecisionLock,
}

impl ReviewAdopter {
    async fn judged(&self, item_id: i64, proven: &Contender) -> Rejudgement {
        Rejudgement::of(self.adopt(item_id, proven.id()).await)
    }

    async fn adopt(
        &self,
        item_id: i64,
        candidate: CandidateRef,
    ) -> Result<ReviewDecisionView, CiderError> {
        scan_routes::adopt_review_item(
            self.storage.clone(),
            Arc::clone(&self.executor),
            self.decisions.clone(),
            item_id,
            candidate,
        )
        .await
    }
}
