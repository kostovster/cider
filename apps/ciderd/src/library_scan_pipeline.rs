//! Production [`ScanPipeline`] for the first-run library scan.
//!
//! # Adoption ordering
//! A confident unit is added UNMONITORED (upsert by provider id) and its files
//! are adopted in place. So a scan never makes
//! media already on disk wanted, never makes an aired, fileless item monitored,
//! and a rescan leaves every other flag as it found it.
//!
//! # Rate limiting
//! All MusicBrainz traffic runs through the ONE shared `MusicBrainzProvider`
//! instance [`MusicCollaborators`] holds, so every music match shares its
//! single `PerHostBucket` (1 req/s).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::future;
use std::io;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt as _, TryStreamExt as _};
use jiff::{SignedDuration, Timestamp};

use cider_api::config_routes::library_scan::{
    self as scan_routes, ReviewDecisionLock, ReviewQuery,
};
use cider_api::movie_routes::handlers::MOVIES_DISABLED;
use cider_api::music_routes::handlers::MUSIC_DISABLED;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_api::{
    AddArtist, AddSeries, AdoptionOutcome, Agreement, AlbumAdoption, FileTagsView, FolderView,
    MatchWhy, MovieLibrary, ReviewCandidate, ReviewDecisionView, ReviewFileView, ReviewFilesView,
    ReviewSearch, ScanReviewError, ScanReviewExecutor, SeasonMonitor, SeriesLibrary, SeriesSource,
    UnrecordedCause, UnrecordedFile, YearAgreement,
};
use cider_common::error::CiderError;
use cider_core::{
    Album, Artist, CandidateRef, MbId, MediaType, Movie, MusicRef, RootFolder, Series,
    SeriesCandidate, TmdbId, Track, TvdbId,
};
use cider_events::{EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher};
use cider_import::fs::FileOpError;
use cider_import::music::{
    self as music_import, HeldFiles, LibraryCopies, Listening, MusicImportOutcome,
    MusicImportPipeline, SettledCopy, TookTrack, parse,
};
use cider_import::place;
use cider_import::reference;
use cider_import::settle::fingerprint::Program;
use cider_import::sidecar::{self, SidecarIds};
use cider_import::tv::{TvImportOutcome, TvImportPipeline};
use cider_import::{
    AddMovie, AdoptionLock, AlbumIdentity, ImportError, ImportOutcome, ImportPipeline, UnitFiles,
};
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, PlexClient};
use cider_metadata::matcher::{self, Candidate, CandidateFacts, MatchVerdict, MusicNames};
use cider_metadata::{MetadataError, SeriesMetadataProviderCore};
use cider_parser::LibraryName;
use cider_storage::repo::{
    NewScanReviewItem, ParsedGuess, ReviewMedia, ReviewStatus, ScanPhase, ScanReviewItem,
};
use cider_storage::{Storage, StorageError};

use crate::library_publisher;
use crate::library_scan::{
    Deferral, ScanError, ScanPipeline, ScanUnit, Unanswered, UnitOnDisk, UnitVerdict,
};
use crate::movies::MovieCollaborators;
use crate::music::{AlbumAdd, ArtistAdd, ListedTracks, MusicCollaborators, Tracklist};
use crate::tv::TvCollaborators;

use self::reading::Reading;

mod plex_merge;
mod reading;

const REFRESH_SITE: &str = "scan";

const NO_FILE_RECORDED: &str = "no file in the folder was recorded on the chosen album";

const DUPLICATES_HELD_TRACKS: &str =
    "every file in the folder duplicates a track that already holds a file";

const NO_EPISODE_MATCHED: &str = "no file in the folder matched an episode of the chosen series";

const RECORDED_FOR_ANOTHER_EPISODE: &str =
    "every file in the folder is already recorded for another episode";

const RECORDED_FOR_ANOTHER_MOVIE: &str =
    "the file in the folder is already recorded for another movie";

const MOVIE_COPY_UNSETTLED: &str = "the file in the folder is a copy of the movie's file that \
     could not be deleted or take its place";

const EPISODE_COPIES_UNSETTLED: &str = "no file in the folder could be recorded: each is a copy \
     of an episode's file that could not be deleted or take its place";

const SERIES_ADD_COLLIDES: &str =
    "the series could not be added: a stored series already uses one of its ids";

const MOVIE_ADD_VANISHED: &str = "the movie was removed while the adoption added it; try again";

const REVIEW_FOLDER_EMPTY: &str = "the folder holds no file to adopt now: it was moved, emptied \
    or deleted; skip the row, or scan again";

const REVIEW_ROOT_UNMOUNTED: &str =
    "the root folder is empty or cannot be read, as when its disk is not mounted";

const REVIEW_FOLDER_READ_IN_PART: &str = "no file to adopt was read, and a folder or a file in it \
    cannot be read or has a name that is not UTF-8";

const REVIEW_FOLDER_OUTSIDE_ROOTS: &str = "the folder is no longer under a library root folder; \
    skip the row, or add its root folder and scan again";

const UNKNOWN_RELEASE_GROUP: &str =
    "the picked release group could not be resolved to an album of this artist";

const ADOPT_UNANSWERED: &str =
    "the metadata provider did not answer a lookup the adoption needs; try again";

const REVIEW_SEARCH_UNANSWERED: &str = "the metadata provider did not answer the search; try again";

const REVIEW_SEARCH_NO_ARTIST: &str =
    "this folder names no artist to search under; rename it as Artist/Album and scan again";

const UNKNOWN_ARTIST: &str = "the picked artist could not be resolved at the metadata provider";

const TRACKLIST_UNLISTED: &str = "the chosen album lists no tracks";

// A refused review Adopt names at most this many files per cause, so its 422
// sentence stays short for a folder of any size.
const NAMED_FILES_PER_CAUSE: usize = 3;

const ONE_FILE: &str = "1 file";

const UNKNOWN_LENGTH: &str = "of unknown length";

const MS_PER_SECOND: NonZeroU64 = match NonZeroU64::new(1_000) {
    Some(ms) => ms,
    None => unreachable!(),
};

const SECONDS_PER_MINUTE: NonZeroU64 = match NonZeroU64::new(60) {
    Some(seconds) => seconds,
    None => unreachable!(),
};

// The most candidates of one music unit its files are tried against, in review
// order, before it waits on the review screen; each try of an album the
// library lacks costs up to four MusicBrainz requests at one a second.
const PROVEN_CANDIDATES_PER_UNIT: usize = 4;

const REJUDGE_SCAN_POLL: Duration = Duration::from_secs(30);

const REJUDGE_REPEAT: Duration = Duration::from_mins(15);

// A pending music row is judged again this long after its last judgement, so a
// release MusicBrainz lists later is found without a click.
const REJUDGE_AFTER: SignedDuration = SignedDuration::from_hours(7 * 24);

const PENDING_PAGE: u16 = 200;

// Counted AFTER de-duplication, because an auto-adopt is an unattended DB write: if a page's first rows all collapse onto one id, the runner-up that would demote the unit to review must still be reached.
const KEYED_CANDIDATES_PER_UNIT: usize = 5;

// Hard ceiling on per-id tvdb lookups for one match unit, so the search for
// [`KEYED_CANDIDATES_PER_UNIT`] distinct candidates cannot walk a whole page.
//
// Twice the target leaves room for the common collapse (several rows resolving
// onto one series) without letting a 20-row page cost 20 lookups.
// In HTTP terms the true ceiling is higher than it reads: each lookup is a
// `cider-http` call carrying its own retry budget, and a deferred unit re-runs
// the whole walk next tick.
// **Residual:** a page where more than this many rows collapse onto the same
// id still stops short of the target, so a runner-up sitting past the ceiling
// is missed and such a unit can auto-adopt where a full walk would have sent it
// to review. Bounded provider spend is worth that tail; a wider bound only
// moves it.
const MAX_RESOLVE_ATTEMPTS_PER_UNIT: usize = 2 * KEYED_CANDIDATES_PER_UNIT;

// `ScanError` carries no metadata arm, so it is mapped onto the persistence arm with the provider message preserved.
impl From<MetadataError> for ScanError {
    fn from(err: MetadataError) -> Self {
        Self::Storage(StorageError::MalformedData(format!(
            "scan metadata provider: {err}"
        )))
    }
}

impl From<ImportError> for ScanError {
    fn from(err: ImportError) -> Self {
        match err {
            ImportError::Storage(inner) => Self::Storage(inner),
            // A stored download-client url the egress guard refuses is operator
            // misconfiguration, not corrupt data — folding it into
            // `MalformedData` would tell the operator their database is damaged.
            // The scan itself never dials; it reaches this only when a
            // library port it calls answers one.
            ImportError::EgressBlocked { detail } => Self::Config(detail),
            other => Self::Storage(StorageError::MalformedData(format!("scan import: {other}"))),
        }
    }
}

// `?` carries an unanswered lookup up to the boundary that defers the unit, so the engine's `ScanError` never stands for a deferral.
enum Halt {
    Unanswered(Unanswered),
    Failed(ScanError),
}

impl Halt {
    fn of(media: MediaType, err: MetadataError) -> Self {
        match Unanswered::of(media, err) {
            Ok(unanswered) => Self::Unanswered(unanswered),
            Err(err) => Self::Failed(ScanError::from(err)),
        }
    }
}

impl From<Unanswered> for Halt {
    fn from(unanswered: Unanswered) -> Self {
        Self::Unanswered(unanswered)
    }
}

impl From<ScanError> for Halt {
    fn from(err: ScanError) -> Self {
        Self::Failed(err)
    }
}

impl From<StorageError> for Halt {
    fn from(err: StorageError) -> Self {
        Self::Failed(ScanError::from(err))
    }
}

impl From<ImportError> for Halt {
    fn from(err: ImportError) -> Self {
        Self::Failed(ScanError::from(err))
    }
}

/// Run the review pass at boot and then every [`REJUDGE_REPEAT`], logging
/// what the boot pass did and every later pass that settled, adopted or kept
/// a row; after each pass `plex` is asked to merge the album entries a move of
/// an album's files split.
pub async fn run_review_rejudge(pipeline: Arc<CiderScanPipeline>, plex: Option<Arc<PlexClient>>) {
    let mut repeat = tokio::time::interval(REJUDGE_REPEAT);
    repeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    repeat.tick().await;
    log_rejudged(pipeline.rejudge_pending_reviews().await);
    merge_split_plex_albums(&pipeline.storage, plex.as_deref()).await;
    loop {
        repeat.tick().await;
        match pipeline.rejudge_pending_reviews().await {
            Ok(tally) if tally.settled + tally.adopted + tally.kept == 0 => {}
            pass => log_rejudged(pass),
        }
        merge_split_plex_albums(&pipeline.storage, plex.as_deref()).await;
    }
}

async fn merge_split_plex_albums(storage: &Storage, plex: Option<&PlexClient>) {
    if let Err(err) = plex_merge::merge_moved_albums(storage, plex, Timestamp::now()).await {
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

/// The per-media collaborator bundles a scan adopts through, each `None` while
/// its provider is unconfigured.
pub struct ScanCollaborators {
    pub movie: Option<Arc<MovieCollaborators>>,
    pub tv: Option<Arc<TvCollaborators>>,
    pub music: Option<Arc<MusicCollaborators>>,
    /// The program the music settle fingerprints audio through; with none,
    /// it compares no audio by fingerprint.
    pub fingerprints: Option<Program>,
}

/// The real per-unit pipeline the composition root wires.
///
/// A media leg with no collaborator bundle defers its units. Adoptions, the
/// scan's and the review screen's alike, run one at a time and never beside an
/// album rescan.
pub struct CiderScanPipeline {
    storage: Storage,
    events: Arc<EventBus>,
    library: Arc<dyn LibraryPublisher>,
    movie: Option<Arc<MovieCollaborators>>,
    tv: Option<Arc<TvCollaborators>>,
    music: Option<Arc<MusicCollaborators>>,
    fingerprints: Option<Program>,
    adoptions: AdoptionLock,
    decisions: ReviewDecisionLock,
}

impl CiderScanPipeline {
    #[must_use]
    pub fn new(
        storage: Storage,
        events: Arc<EventBus>,
        library: Arc<dyn LibraryPublisher>,
        collaborators: ScanCollaborators,
        adoptions: AdoptionLock,
        decisions: ReviewDecisionLock,
    ) -> Self {
        Self {
            storage,
            events,
            library,
            movie: collaborators.movie,
            tv: collaborators.tv,
            music: collaborators.music,
            fingerprints: collaborators.fingerprints,
            adoptions,
            decisions,
        }
    }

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
            let Some(root) = review_root(&roots, &row) else {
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
                    root_folder = %sanitized(&root.path),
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

    async fn settlement_of(
        &self,
        row: &ScanReviewItem,
        root: &RootFolder,
        roots: &[RootFolder],
    ) -> Result<Option<Settlement>, ScanError> {
        let on_disk = read_under_mounted(row, root, roots)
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

    async fn review_roots(&self) -> Result<Vec<RootFolder>, ScanReviewError> {
        self.storage
            .root_folders()
            .list()
            .await
            .map_err(|err| scan_err_to_review(&ScanError::from(err)))
    }

    async fn default_quality_profile(&self, media: MediaType) -> Result<i64, ScanError> {
        self.storage
            .quality_profiles()
            .default_for(media)
            .await?
            .ok_or_else(|| ScanError::Config(format!("no {media} quality profile configured")))
    }

    async fn default_metadata_profile(&self) -> Result<i64, ScanError> {
        Ok(self.storage.metadata_profiles().default_profile().await?.id)
    }

    async fn enqueue_review<Id>(
        &self,
        unit: &ScanUnit,
        parsed: Option<LibraryName>,
        candidates: &[Candidate<Id>],
        now: Timestamp,
    ) -> Result<i64, ScanError>
    where
        Id: Clone + Into<CandidateRef> + Sync,
    {
        let listed = review_candidates(candidates, parsed.as_ref().and_then(parsed_year));
        self.enqueue_listed(unit, parsed, &listed, now).await
    }

    async fn enqueue_listed(
        &self,
        unit: &ScanUnit,
        parsed: Option<LibraryName>,
        candidates: &[ReviewCandidate],
        now: Timestamp,
    ) -> Result<i64, ScanError> {
        let item = NewScanReviewItem {
            media_type: unit.media_type.into(),
            path: unit.key.clone(),
            parsed_guess: parsed.map(parsed_guess),
            candidates: ReviewCandidate::encode_list(candidates),
            created_at: now.as_second(),
        };
        let row = self.storage.scan_review_items().upsert(&item).await?;
        Ok(row.id)
    }

    async fn enqueue_match<Id>(
        &self,
        unit: &ScanUnit,
        parsed: Option<LibraryName>,
        pick: Candidate<Id>,
        runners_up: Vec<Candidate<Id>>,
        refused: Option<ScanReviewError>,
        now: Timestamp,
    ) -> Result<(), ScanError>
    where
        Id: Clone + Into<CandidateRef> + Send + Sync,
    {
        let named = pick.id.clone().into();
        let review = pick_first(pick, runners_up);
        self.enqueue_judged(unit, parsed, &review, named, refused, now)
            .await
    }

    async fn enqueue_judged<Id>(
        &self,
        unit: &ScanUnit,
        parsed: Option<LibraryName>,
        review: &[Candidate<Id>],
        named: CandidateRef,
        refused: Option<ScanReviewError>,
        now: Timestamp,
    ) -> Result<(), ScanError>
    where
        Id: Clone + Into<CandidateRef> + Sync,
    {
        let row = self.enqueue_review(unit, parsed, review, now).await?;
        let reviews = self.storage.scan_review_items();
        match refused {
            Some(refused) => {
                reviews
                    .record_refusal(
                        row,
                        &refused.kept(named.to_string(), now.as_second()).refusal,
                    )
                    .await?;
            }
            // The rescan read the folder afresh, so a refusal an earlier scan or
            // Adopt left may be stale; an Adopt refused again records it again.
            None => reviews.clear_refusal(row).await?,
        }
        Ok(())
    }

    async fn process_movie(&self, unit: &ScanUnit, now: Timestamp) -> Result<UnitVerdict, Halt> {
        let Some(bundle) = self.movie.clone() else {
            return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                MOVIES_DISABLED.to_owned(),
            )));
        };
        let (Some(file), Some(reading)) = (
            unit.files.first(),
            self.sidecar_reading_of(unit, sidecar::movie_ids(unit.key_path()))
                .await?,
        ) else {
            self.enqueue_listed(unit, None, &[], now).await?;
            return Ok(UnitVerdict::NoMatch);
        };
        let searched =
            reading::movie_verdict(&*bundle.tmdb(), reading.parsed.as_ref(), &reading.evidence)
                .await;
        self.judge_sidecar_verdict(
            unit,
            reading,
            searched,
            move |tmdb_id, root_folder_id| async move {
                self.adopt_movie_in_place(bundle.as_ref(), tmdb_id, root_folder_id, file, now)
                    .await
            },
            now,
        )
        .await
    }

    async fn process_tv(&self, unit: &ScanUnit, now: Timestamp) -> Result<UnitVerdict, Halt> {
        let Some(bundle) = self.tv.clone() else {
            return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                SERIES_DISABLED.to_owned(),
            )));
        };
        let Some(reading) = self
            .sidecar_reading_of(unit, sidecar::series_ids(unit.key_path()))
            .await?
        else {
            self.enqueue_listed(unit, None, &[], now).await?;
            return Ok(UnitVerdict::NoMatch);
        };
        let series_title = match &reading.parsed {
            Some(LibraryName::Episode { series_title, .. }) => Some(series_title.as_str()),
            _ => None,
        };
        let searched =
            reading::series_verdict(&*bundle.series(), series_title, &reading.evidence).await;
        self.judge_sidecar_verdict(
            unit,
            reading,
            searched,
            move |tvdb_id, root_folder_id| async move {
                self.adopt_series_in_place(bundle.as_ref(), tvdb_id, root_folder_id, unit, now)
                    .await
            },
            now,
        )
        .await
    }

    async fn judge_sidecar_verdict<Id, Adopt, Adopting>(
        &self,
        unit: &ScanUnit,
        reading: Reading<SidecarIds>,
        searched: Result<MatchVerdict<Id>, MetadataError>,
        adopt: Adopt,
        now: Timestamp,
    ) -> Result<UnitVerdict, Halt>
    where
        Id: Clone + Into<CandidateRef> + Send + Sync,
        Adopt: FnOnce(Id, i64) -> Adopting + Send,
        Adopting:
            Future<Output = Result<Result<AdoptionOutcome, ScanReviewError>, ScanError>> + Send,
    {
        let verdict = searched.map_err(|err| Halt::of(unit.media_type, err))?;
        let parsed = reading.parsed;
        match verdict {
            MatchVerdict::Confident { pick, runners_up } => {
                match adopt(pick.id.clone(), reading.root_folder_id).await? {
                    Ok(_) => Ok(UnitVerdict::Confident),
                    // Never counted confident and searched again on every rescan.
                    Err(refused) => {
                        self.enqueue_match(unit, parsed, pick, runners_up, Some(refused), now)
                            .await?;
                        Ok(UnitVerdict::NeedsReview)
                    }
                }
            }
            MatchVerdict::NeedsReview(candidates) => {
                self.enqueue_review(unit, parsed, &candidates, now).await?;
                Ok(UnitVerdict::NeedsReview)
            }
            MatchVerdict::NoMatch => {
                self.enqueue_listed(unit, parsed, &[], now).await?;
                Ok(UnitVerdict::NoMatch)
            }
        }
    }

    async fn music_reading_of(
        &self,
        unit: &ScanUnit,
    ) -> Result<Option<Reading<MusicNames>>, ScanError> {
        let roots = self.storage.root_folders().list().await?;
        reading::read_music(unit, &roots, PROVEN_CANDIDATES_PER_UNIT).await
    }

    async fn sidecar_reading_of(
        &self,
        unit: &ScanUnit,
        ids: impl Future<Output = SidecarIds>,
    ) -> Result<Option<Reading<SidecarIds>>, ScanError> {
        let roots = self.storage.root_folders().list().await?;
        Ok(reading::read_sidecar(unit, &roots, ids).await)
    }

    async fn parsed_again(&self, unit: &ScanUnit) -> Result<Option<LibraryName>, ScanReviewError> {
        Ok(reading::parsed(unit, &self.review_roots().await?))
    }

    // All matching runs through the one shared MusicBrainz instance the bundle
    // holds. `None`: the folder reads as nothing and its files name nothing, so
    // nothing was asked.
    async fn search_music(
        &self,
        bundle: &MusicCollaborators,
        unit: &ScanUnit,
    ) -> Result<Option<MusicSearched>, Halt> {
        let Some(reading) = self.music_reading_of(unit).await? else {
            return Ok(None);
        };
        let Reading {
            root_folder_id,
            parsed,
            evidence: names,
        } = reading;
        let provider = bundle.metadata();
        let searched = matcher::match_music(&*provider, &names).await;
        drop(provider);
        let verdict = searched.map_err(|err| Halt::of(MediaType::Music, err))?;
        Ok(Some(MusicSearched {
            root_folder_id,
            parsed,
            verdict,
        }))
    }

    async fn process_music(&self, unit: &ScanUnit, now: Timestamp) -> Result<UnitVerdict, Halt> {
        let Some(bundle) = self.music.clone() else {
            return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                MUSIC_DISABLED.to_owned(),
            )));
        };
        let Some(MusicSearched {
            root_folder_id,
            parsed,
            verdict,
        }) = self.search_music(&bundle, unit).await?
        else {
            self.enqueue_listed(unit, None, &[], now).await?;
            return Ok(UnitVerdict::NoMatch);
        };

        let judging = MusicJudging {
            bundle: bundle.as_ref(),
            unit,
            root_folder_id,
            now,
        };
        let tried: Vec<Contender> = match &verdict {
            MatchVerdict::Confident { pick, runners_up } => {
                Contender::all(std::iter::once(pick).chain(runners_up)).collect()
            }
            MatchVerdict::NeedsReview(candidates) => Contender::all(candidates.iter()).collect(),
            MatchVerdict::NoMatch => Vec::new(),
        };
        let removed = self
            .removed_among(unit, &tried[..tried.len().min(PROVEN_CANDIDATES_PER_UNIT)])
            .await?;
        match verdict {
            MatchVerdict::Confident { pick, runners_up } => {
                self.judge_confident(&judging, parsed, pick, runners_up, &removed)
                    .await
            }
            MatchVerdict::NeedsReview(candidates) => {
                self.judge_for_review(&judging, parsed, candidates, &removed)
                    .await
            }
            MatchVerdict::NoMatch => {
                self.enqueue_listed(unit, parsed, &[], now).await?;
                Ok(UnitVerdict::NoMatch)
            }
        }
    }

    async fn adopt_movie_in_place(
        &self,
        bundle: &MovieCollaborators,
        tmdb_id: TmdbId,
        root_folder_id: i64,
        file: &str,
        now: Timestamp,
    ) -> Result<Result<AdoptionOutcome, ScanReviewError>, ScanError> {
        let _adopting = self.adoptions.turn().await;
        if self.records_another_movie(tmdb_id, file).await? {
            return Ok(Err(no_file(RECORDED_FOR_ANOTHER_MOVIE)));
        }
        let (movie, is_new) = match self.movie_for(bundle, tmdb_id, root_folder_id, now).await? {
            Added::Created(movie) => (movie, true),
            Added::Stored(movie) => (movie, false),
            Added::Collided => return Ok(Err(ScanReviewError::Conflict(MOVIE_ADD_VANISHED))),
        };
        let notifiers = bundle.notifiers();
        let pipeline = ImportPipeline::new(
            &self.storage,
            &self.events,
            notifiers,
            self.adoptions.clone(),
        );
        let adopted = pipeline
            .adopt_in_place(&movie, Path::new(file), now)
            .await
            .map(|outcome| movie_answer(&outcome))
            .map_err(ScanError::from);
        let landed = matches!(adopted, Ok(Ok(_)));
        self.tell(MediaType::Movies, movie.id, Adoption { is_new, landed });
        adopted
    }

    async fn records_another_movie(&self, tmdb_id: TmdbId, file: &str) -> Result<bool, ScanError> {
        let Some(recorded) = self.storage.movie_files().by_path(file).await? else {
            return Ok(false);
        };
        let candidate = self.storage.movies().by_tmdb_id(tmdb_id).await?;
        Ok(candidate.is_none_or(|movie| movie.id != recorded.movie_id))
    }

    // One a manual add stored since the adoption looked is taken as it is.
    async fn movie_for(
        &self,
        bundle: &MovieCollaborators,
        tmdb_id: TmdbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Added<Movie>, ScanError> {
        if let Some(movie) = self.storage.movies().by_tmdb_id(tmdb_id).await? {
            return Ok(Added::Stored(movie));
        }
        let request = AddMovie {
            tmdb_id,
            root_folder_id,
            quality_profile_id: self.default_quality_profile(MediaType::Movies).await?,
            monitored: false,
        };
        created_else_stored(
            MovieLibrary::add(bundle, &request, now).await,
            self.storage.movies().by_tmdb_id(tmdb_id),
        )
        .await
    }

    async fn adopt_series_in_place(
        &self,
        bundle: &TvCollaborators,
        tvdb_id: TvdbId,
        root_folder_id: i64,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<Result<AdoptionOutcome, ScanReviewError>, ScanError> {
        let _adopting = self.adoptions.turn().await;
        let (series, is_new) = match self
            .series_for(bundle, tvdb_id, root_folder_id, now)
            .await?
        {
            Added::Created(series) => (series, true),
            Added::Stored(series) => (series, false),
            Added::Collided => return Ok(Err(ScanReviewError::Conflict(SERIES_ADD_COLLIDES))),
        };
        let notifiers = bundle.notifiers();
        let pipeline = TvImportPipeline::new(
            &self.storage,
            &self.events,
            notifiers,
            self.adoptions.clone(),
        );
        let adopted = pipeline
            .adopt_in_place(&series, unit.key_path(), &unit.file_paths(), now)
            .await
            .map(|outcomes| series_answer(&outcomes))
            .map_err(ScanError::from);
        let landed = matches!(adopted, Ok(Ok(_)));
        self.tell(MediaType::Tv, series.id, Adoption { is_new, landed });
        adopted
    }

    // One a manual add stored since the adoption looked is taken as it is.
    async fn series_for(
        &self,
        bundle: &TvCollaborators,
        tvdb_id: TvdbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Added<Series>, ScanError> {
        if let Some(series) = self.storage.series().by_tvdb_id(tvdb_id).await? {
            return Ok(Added::Stored(series));
        }
        let request = AddSeries {
            source: SeriesSource::Tvdb(tvdb_id),
            root_folder_id,
            quality_profile_id: self.default_quality_profile(MediaType::Tv).await?,
            monitored: false,
            season_monitor: SeasonMonitor::None,
        };
        created_else_stored(
            SeriesLibrary::add(bundle, &request, now).await,
            self.storage.series().by_tvdb_id(tvdb_id),
        )
        .await
    }

    async fn adopt_music_in_place(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        release_group: MbId,
        root_folder_id: i64,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, Halt> {
        let _adopting = self.adoptions.turn().await;
        match self
            .music_target(bundle, artist_mb_id, &release_group, root_folder_id, now)
            .await?
        {
            MusicTarget::Album { album, created } => {
                self.adopt_and_clean_up(bundle, &album, created, &release_group, unit, now)
                    .await
            }
            MusicTarget::Refused(outcome) => Ok(outcome),
        }
    }

    async fn judge_confident(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        pick: Candidate<MusicRef>,
        runners_up: Vec<Candidate<MusicRef>>,
        removed: &HashSet<CandidateRef>,
    ) -> Result<UnitVerdict, Halt> {
        let named = CandidateRef::from(pick.id.clone());
        if removed.contains(&named) {
            self.judge_for_review(judging, parsed, pick_first(pick, runners_up), removed)
                .await
        } else {
            let adoption = judging
                .adopt(self, pick.id.artist.clone(), pick.id.release_group.clone())
                .await?;
            if adoption.whole() {
                Ok(UnitVerdict::Confident)
            } else {
                let review = pick_first(pick, runners_up);
                self.judge_runners_up(judging, parsed, &review, named, adoption, removed)
                    .await
            }
        }
    }

    async fn judge_runners_up(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        review: &[Candidate<MusicRef>],
        named: CandidateRef,
        adoption: MusicAdoption,
        removed: &HashSet<CandidateRef>,
    ) -> Result<UnitVerdict, Halt> {
        let runners_up = Contender::all(review.iter().skip(1))
            .take(PROVEN_CANDIDATES_PER_UNIT - 1)
            .collect();
        let (named, adoption) = match self.adopt_proven(judging, runners_up, removed).await? {
            Some(proven) => (proven.contender.id(), proven.adoption),
            None => (named, adoption),
        };
        self.settle_music(judging, parsed, review, named, adoption)
            .await
            .map_err(Halt::from)
    }

    async fn judge_for_review(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        candidates: Vec<Candidate<MusicRef>>,
        removed: &HashSet<CandidateRef>,
    ) -> Result<UnitVerdict, Halt> {
        let contenders = Contender::all(candidates.iter())
            .take(PROVEN_CANDIDATES_PER_UNIT)
            .collect();
        let Some(proven) = self.adopt_proven(judging, contenders, removed).await? else {
            self.enqueue_review(judging.unit, parsed, &candidates, judging.now)
                .await?;
            return Ok(UnitVerdict::NeedsReview);
        };
        self.settle_music(
            judging,
            parsed,
            &candidates,
            proven.contender.id(),
            proven.adoption,
        )
        .await
        .map_err(Halt::from)
    }

    // A unit the adoption could not record whole goes to review with `review`,
    // and with why when it recorded nothing, never counted confident and
    // searched again on every rescan.
    async fn settle_music(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        review: &[Candidate<MusicRef>],
        named: CandidateRef,
        adoption: MusicAdoption,
    ) -> Result<UnitVerdict, ScanError> {
        if adoption.whole() {
            return Ok(UnitVerdict::Confident);
        }
        let refused = music_review_answer(adoption, judging.unit.key_path()).err();
        self.enqueue_judged(judging.unit, parsed, review, named, refused, judging.now)
            .await?;
        Ok(UnitVerdict::NeedsReview)
    }

    async fn adopt_proven(
        &self,
        judging: &MusicJudging<'_>,
        contenders: Vec<Contender>,
        removed: &HashSet<CandidateRef>,
    ) -> Result<Option<ProvenAdoption>, Halt> {
        let contenders = without(contenders, removed);
        let Some(contender) = self.first_proven(judging, contenders).await? else {
            return Ok(None);
        };
        let adoption = judging
            .adopt(
                self,
                contender.artist.clone(),
                contender.release_group.clone(),
            )
            .await?;
        Ok(Some(ProvenAdoption {
            contender,
            adoption,
        }))
    }

    // A provider that does not answer a proof ends the tries.
    async fn first_proven(
        &self,
        judging: &MusicJudging<'_>,
        contenders: Vec<Contender>,
    ) -> Result<Option<Contender>, Halt> {
        for contender in contenders {
            if self
                .proves(judging.bundle, &contender, judging.unit)
                .await?
            {
                return Ok(Some(contender));
            }
        }
        Ok(None)
    }

    // A file another album records proves nothing.
    async fn proves(
        &self,
        bundle: &MusicCollaborators,
        contender: &Contender,
        unit: &ScanUnit,
    ) -> Result<bool, Halt> {
        let stored = self
            .storage
            .albums()
            .holding(&contender.release_group)
            .await?;
        let recorded = RecordedFiles::of(&self.storage, unit, stored.as_ref()).await?;
        if unit.files.is_empty() || 0 < recorded.elsewhere {
            Ok(false)
        } else {
            let tracks = match &stored {
                Some(album) => self.storage.tracks().by_album(album.id).await?,
                None => Vec::new(),
            };
            self.proves_unrecorded(
                bundle,
                contender,
                stored,
                tracks,
                &recorded.unrecorded,
                !recorded.on_album.is_empty(),
            )
            .await
        }
    }

    // `held_on_album`: the album records a file of the unit already.
    async fn proves_unrecorded(
        &self,
        bundle: &MusicCollaborators,
        contender: &Contender,
        stored: Option<Album>,
        tracks: Vec<Track>,
        unrecorded: &[PathBuf],
        held_on_album: bool,
    ) -> Result<bool, Halt> {
        let unit = UnitFiles::read(unrecorded).await.map_err(ScanError::from)?;
        let artist = match &stored {
            Some(album) => self.storage.artists().by_id(album.artist_id).await?,
            None => self.storage.artists().by_mb_id(&contender.artist).await?,
        };
        match (&stored, &artist) {
            (Some(album), Some(artist)) if !tracks.is_empty() => {
                let mut held = HeldFiles::read(&self.storage, album, &tracks)
                    .await
                    .map_err(ScanError::from)?;
                unit.measure(&mut held).await.map_err(ScanError::from)?;
                let identity = AlbumIdentity::of(album, artist);
                if let Some(program) = &self.fingerprints {
                    unit.listen(identity, tracks.clone(), &mut held, program)
                        .await;
                }
                let left_out = unit.left_out_among(identity, tracks.clone(), &held);
                let landing = unit.count().strict_sub(left_out.len());
                if (held_on_album || 0 < landing)
                    && (left_out.is_empty() || self.library_holds(album, &left_out).await?)
                {
                    Ok(true)
                } else {
                    let edition = self
                        .storage
                        .albums()
                        .edition(album.id)
                        .await?
                        .ok_or(ImportError::AlbumNotFound { id: album.id })?;
                    let listed = ListedTracks {
                        tracks: &tracks,
                        edition,
                    };
                    self.edition_proves(bundle, contender, identity, &unit, &held, Some(listed))
                        .await
                }
            }
            (Some(album), Some(artist)) => {
                let ranked_by = self.storage.artists().by_mb_id(&contender.artist).await?;
                let held = self.copies_ranked_by(ranked_by.as_ref()).await?;
                self.edition_proves(
                    bundle,
                    contender,
                    AlbumIdentity::of(album, artist),
                    &unit,
                    &held,
                    None,
                )
                .await
            }
            (Some(album), None) => Err(Halt::from(ImportError::AlbumNotFound { id: album.id })),
            (None, artist) => {
                let credit = artist
                    .as_ref()
                    .map(|artist| artist.name.as_str())
                    .or(contender.credit.as_deref());
                let album =
                    AlbumIdentity::listed(&contender.release_group, &contender.title, credit);
                let held = self.copies_ranked_by(artist.as_ref()).await?;
                self.edition_proves(bundle, contender, album, &unit, &held, None)
                    .await
            }
        }
    }

    async fn library_holds(&self, album: &Album, files: &[PathBuf]) -> Result<bool, ScanError> {
        let artists = [album.artist_id];
        let listening = self.listening(&artists);
        Ok(
            LibraryCopies::read(&self.storage, Some(album), files, listening)
                .await?
                .hold_every_file(),
        )
    }

    fn listening<'unit>(&'unit self, artists: &'unit [i64]) -> Option<Listening<'unit>> {
        self.fingerprints
            .as_ref()
            .map(|program| Listening { program, artists })
    }

    async fn copies_ranked_by(&self, artist: Option<&Artist>) -> Result<HeldFiles, ScanError> {
        let id = match artist {
            Some(artist) => artist.quality_profile_id,
            None => self.default_quality_profile(MediaType::Music).await?,
        };
        let profile = reference::quality_profile(&self.storage, id).await?;
        Ok(HeldFiles::none(profile))
    }

    async fn edition_proves(
        &self,
        bundle: &MusicCollaborators,
        contender: &Contender,
        album: AlbumIdentity<'_>,
        unit: &UnitFiles,
        held: &HeldFiles,
        listed: Option<ListedTracks<'_>>,
    ) -> Result<bool, Halt> {
        let provider = bundle.metadata();
        let judged = crate::music::edition_takes_every_file(
            &*provider,
            album,
            &contender.release_group,
            unit,
            held,
            listed,
        )
        .await;
        drop(provider);
        match judged {
            Ok(proven) => Ok(proven),
            Err(err) => match Unanswered::of(MediaType::Music, err) {
                Ok(unanswered) => Err(Halt::Unanswered(unanswered)),
                Err(err) => {
                    tracing::debug!(
                        release_group = contender.release_group.as_str(),
                        error = %err,
                        "[scan] a candidate's editions could not be read, so its tracklist proves nothing",
                    );
                    Ok(false)
                }
            },
        }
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
        let on_disk =
            crate::library_scan::read_unit_on_pool(&row.path, MediaType::Music, roots.clone())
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
        let candidates = review_order(verdict);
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
                .filter(|settled| settled_elsewhere(settled))
                .count()
        };
        if settled == 0 {
            return Ok(Rejudgement::Kept);
        }
        Ok(Rejudgement::Dissolved {
            resolved: self.settle_review(row.id).await?,
        })
    }

    // The scan and the review pass never adopt onto an artist or album the
    // operator removed; the operator's own Adopt still can.
    async fn removed_among(
        &self,
        unit: &ScanUnit,
        contenders: &[Contender],
    ) -> Result<HashSet<CandidateRef>, ScanError> {
        let mut removed = HashSet::new();
        for contender in contenders {
            if self
                .storage
                .albums()
                .is_removed(&contender.artist, &contender.release_group)
                .await?
            {
                let candidate = contender.id();
                tracing::info!(
                    folder = %sanitized(&unit.key),
                    candidate = %candidate,
                    "[scan] a candidate whose artist or album the operator removed is left \
                     out; only an Adopt adds it back",
                );
                removed.insert(candidate);
            }
        }
        Ok(removed)
    }

    async fn unremoved(
        &self,
        unit: &ScanUnit,
        contenders: Vec<Contender>,
    ) -> Result<Vec<Contender>, ScanError> {
        let removed = self.removed_among(unit, &contenders).await?;
        Ok(without(contenders, &removed))
    }

    // Stores a fresh search's reading and candidates on the row, as the scan
    // does; false when the row is no longer pending.
    async fn relist(
        &self,
        row: &ScanReviewItem,
        parsed: Option<LibraryName>,
        candidates: &[Candidate<MusicRef>],
    ) -> Result<bool, ScanError> {
        let parsed_year = parsed.as_ref().and_then(parsed_year);
        let guess = parsed.map(parsed_guess);
        Ok(scan_routes::relist(
            &self.storage,
            &self.decisions,
            row.id,
            guess.as_ref(),
            &review_candidates(candidates, parsed_year),
        )
        .await?)
    }

    async fn adopt_and_clean_up(
        &self,
        bundle: &MusicCollaborators,
        album: &Album,
        created: CreatedRows,
        release_group: &MbId,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, Halt> {
        let adopted = self
            .adopt_into_album(bundle, album, release_group, unit, now)
            .await;
        let is_new = self.remove_fileless(created).await.any();
        let landed = matches!(
            &adopted,
            Ok(MusicAdoption::Adopted(files)) if matches!(files.landing, Landing::Recorded { .. })
        );
        self.tell(
            MediaType::Music,
            album.artist_id,
            Adoption { is_new, landed },
        );
        adopted
    }

    // Of the artists whose albums `settled` changed; the adoption tells of
    // `adopting`, its own.
    async fn tell_settled(&self, settled: &[SettledCopy], adopting: Option<i64>) {
        let albums: Vec<i64> = settled
            .iter()
            .filter_map(|settled| {
                if let MusicImportOutcome::RemovedAsCopy { album_id, .. }
                | MusicImportOutcome::Replaced { album_id, .. } = &settled.outcome
                {
                    Some(*album_id)
                } else {
                    None
                }
            })
            .collect();
        match self.storage.albums().artists_for(&albums).await {
            Ok(artists) => library_publisher::publish_changed(
                self.library.as_ref(),
                MediaType::Music,
                &artists
                    .into_values()
                    .filter(|artist| Some(*artist) != adopting)
                    .collect(),
            ),
            Err(err) => {
                tracing::warn!(error = %err, "the artists of the albums a settle changed could not be read; open pages are not told");
            }
        }
    }

    fn tell(&self, media: MediaType, id: i64, Adoption { is_new, landed }: Adoption) {
        let action = if is_new {
            Some(LibraryChangeAction::Added)
        } else {
            landed.then_some(LibraryChangeAction::Changed)
        };
        if let Some(action) = action {
            self.library
                .publish_library(LibraryChange::new(media, action, id));
        }
    }

    // A refusal leaves no row this adoption added.
    async fn music_target(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        release_group: &MbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<MusicTarget, Halt> {
        if let Some(album) = self.storage.albums().holding(release_group).await? {
            return Ok(MusicTarget::stored(album));
        }
        match self
            .artist_for(bundle, artist_mb_id, root_folder_id, now)
            .await?
        {
            Ok((artist, added)) => self.album_for(bundle, &artist, added, release_group).await,
            Err(refused) => Ok(MusicTarget::Refused(refused)),
        }
    }

    async fn artist_for(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Result<(Artist, bool), MusicAdoption>, Halt> {
        match self.storage.artists().by_mb_id(&artist_mb_id).await? {
            Some(artist) => Ok(Ok((artist, false))),
            None => {
                self.add_artist(bundle, artist_mb_id, root_folder_id, now)
                    .await
            }
        }
    }

    // A refusal leaves no row this adoption added.
    async fn album_for(
        &self,
        bundle: &MusicCollaborators,
        artist: &Artist,
        artist_added: bool,
        release_group: &MbId,
    ) -> Result<MusicTarget, Halt> {
        let created = CreatedRows {
            artist: artist_added.then_some(artist.id),
            album: None,
        };
        let target = bundle
            .add_album(artist, release_group)
            .await
            .map(|add| add.map(|add| MusicTarget::of(add, created)));
        if !matches!(target, Ok(Ok(MusicTarget::Album { .. }))) {
            self.remove_fileless(created).await;
        }
        Ok(target??)
    }

    async fn add_artist(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Result<(Artist, bool), MusicAdoption>, Halt> {
        let request = AddArtist {
            mb_id: artist_mb_id,
            root_folder_id,
            quality_profile_id: self.default_quality_profile(MediaType::Music).await?,
            metadata_profile_id: self.default_metadata_profile().await?,
            monitored: false,
            release_group: None,
        };
        let added = bundle
            .add_artist_without_discography(&request, now)
            .await??;
        Ok(added_artist(added))
    }

    async fn adopt_into_album(
        &self,
        bundle: &MusicCollaborators,
        album: &Album,
        release_group: &MbId,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, Halt> {
        // An artist or album add materialises the album TRACKLESS (tracks are
        // lazy), and in-place adoption tag-matches files to existing
        // track rows — so without populating the album first, a confident first
        // pass lands no file and the resume guard never latches. Fill it now,
        // from the edition that holds the unit's files, through the shared
        // provider the background refresh loop uses; a re-scan is a no-op.
        let provider = bundle.metadata();
        let tracklist = crate::music::ensure_album_tracks(
            &self.storage,
            &*provider,
            album,
            release_group,
            &unit.file_paths(),
        )
        .await;
        drop(provider);
        match tracklist?? {
            Tracklist::Held => self
                .adopt_tracks(bundle, album, unit, now)
                .await
                .map_err(Halt::from),
            Tracklist::Unlisted => Ok(MusicAdoption::TracklistUnlisted),
        }
    }

    async fn adopt_tracks(
        &self,
        bundle: &MusicCollaborators,
        album: &Album,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, ScanError> {
        let notifiers = bundle.notifiers();
        let pipeline = MusicImportPipeline::new(
            &self.storage,
            &self.events,
            notifiers,
            self.adoptions.clone(),
        )
        .fingerprinted_by(self.fingerprints.as_ref());
        let read = UnitFiles::read(&unit.file_paths()).await?;
        let readable = read.readable();
        let outcomes = pipeline.adopt_album_in_place(album, &readable, now).await?;
        let elsewhere = self.settle_left_out(album, &outcomes, now).await?;
        let on_album = RecordedFiles::of(&self.storage, unit, Some(album))
            .await?
            .on_album;
        let took: Vec<TookTrack> = outcomes
            .iter()
            .chain(elsewhere.iter().map(|settled| &settled.outcome))
            .filter_map(TookTrack::of)
            .chain(
                on_album
                    .iter()
                    .filter(|file| readable.contains(file))
                    .map(|file| TookTrack::recorded(file.clone(), album.id)),
            )
            .collect();
        music_import::drop_partials(&self.storage, read.unreadable(), &took, now).await?;
        let mut left_out = Vec::new();
        for (outcome, unrecorded) in outcomes
            .iter()
            .filter_map(|outcome| unrecorded_file(outcome).map(|file| (outcome, file)))
            .filter(|(_, unrecorded)| {
                !elsewhere
                    .iter()
                    .any(|settled| settled.source.as_os_str() == unrecorded.file)
            })
        {
            left_out.push(
                self.left_out_file(&pipeline, album.id, outcome, unrecorded)
                    .await?,
            );
        }
        for left in &left_out {
            tracing::info!(
                album_id = album.id,
                file = %sanitized(&left.path.to_string_lossy()),
                reason = %sanitized(&left.sentence()),
                "[scan] the adoption left a file of the folder unrecorded on its album",
            );
        }
        let on_album = on_album.len();
        let settled = SettledFiles::of(&outcomes, unit);
        let removed = settled.removed.strict_add(elsewhere.len());
        let landing = if 0 < on_album + settled.imported + removed {
            Landing::Recorded {
                imported: settled.imported,
                // Every file the adoption imported where it lies is recorded on the album.
                already_recorded: on_album.strict_sub(settled.imported_in_place),
                removed,
            }
        } else if every_file_duplicates_a_held_track(&outcomes) {
            Landing::EveryFileHeld
        } else {
            Landing::NothingRecorded
        };
        let artist = reference::album_artist(&self.storage, album).await?;
        let monitored = self
            .storage
            .albums()
            .by_id(album.id)
            .await?
            .is_some_and(|stored| stored.monitored);
        Ok(MusicAdoption::Adopted(AlbumFiles {
            album_id: album.id,
            artist: artist.name,
            title: album.title.clone(),
            monitored,
            left_out,
            landing,
        }))
    }

    // A file the adoption could not judge keeps every file.
    async fn settle_left_out(
        &self,
        album: &Album,
        outcomes: &[MusicImportOutcome],
        now: Timestamp,
    ) -> Result<Vec<SettledCopy>, ScanError> {
        let mut left = Vec::new();
        for outcome in outcomes {
            match outcome {
                MusicImportOutcome::NoTrackMatch { source }
                | MusicImportOutcome::LengthRefused { source, .. }
                | MusicImportOutcome::ContestedSlot { source, .. }
                | MusicImportOutcome::TaggedForAnotherAlbum { source, .. } => {
                    left.push(PathBuf::from(source));
                }
                MusicImportOutcome::Conflict { .. }
                | MusicImportOutcome::SkippedNonUtf8Path { .. } => return Ok(Vec::new()),
                MusicImportOutcome::Imported { .. }
                | MusicImportOutcome::SkippedIdentical { .. }
                | MusicImportOutcome::RemovedAsCopy { .. }
                | MusicImportOutcome::Replaced { .. }
                | MusicImportOutcome::RecordedOnAnotherAlbum { .. } => {}
            }
        }
        if left.is_empty() {
            return Ok(Vec::new());
        }
        let artists = [album.artist_id];
        let settled = music_import::settle_library_copies(
            &self.storage,
            Some(album),
            &left,
            self.listening(&artists),
            now,
        )
        .await?;
        self.tell_settled(&settled, Some(album.artist_id)).await;
        Ok(settled.into_iter().filter(settled_elsewhere).collect())
    }

    async fn left_out_file(
        &self,
        pipeline: &MusicImportPipeline<'_>,
        album_id: i64,
        outcome: &MusicImportOutcome,
        unrecorded: Unrecorded<'_>,
    ) -> Result<LeftOutFile, ScanError> {
        let path = PathBuf::from(unrecorded.file);
        let (cause, detail) = match outcome {
            MusicImportOutcome::NoTrackMatch { .. } => {
                (explained_cause(pipeline, &path, album_id).await, None)
            }
            MusicImportOutcome::ContestedSlot {
                track_id,
                duration_ms,
                held: true,
                ..
            } => (
                unrecorded.cause,
                self.held_track(*track_id, *duration_ms).await?,
            ),
            _ => (unrecorded.cause, None),
        };
        Ok(LeftOutFile {
            path,
            cause,
            detail,
        })
    }

    async fn held_track(
        &self,
        track_id: i64,
        file_ms: Option<i64>,
    ) -> Result<Option<String>, ScanError> {
        let Some(track) = self.storage.tracks().by_id(track_id).await? else {
            tracing::warn!(
                track_id,
                "[scan] the track a file of the folder duplicates is gone; its refusal names no track",
            );
            return Ok(None);
        };
        let held = self.storage.track_files().by_track(track_id).await?;
        let held_by = held
            .first()
            .and_then(|file| Path::new(&file.path).file_name())
            .and_then(OsStr::to_str);
        Ok(Some(describe_held_track(&track, file_ms, held_by)))
    }

    async fn remove_fileless(&self, created: CreatedRows) -> CreatedRows {
        let mut kept = CreatedRows::default();
        if let Some(album_id) = created.album
            && !self.remove_album_if_fileless(album_id).await
        {
            kept.album = Some(album_id);
        }
        if let Some(artist_id) = created.artist
            && !self.remove_artist_if_empty(artist_id).await
        {
            kept.artist = Some(artist_id);
        }
        kept
    }

    async fn remove_album_if_fileless(&self, album_id: i64) -> bool {
        let held = self
            .storage
            .track_files()
            .album_track_ids_with_files(album_id)
            .await;
        let removed = match held {
            Ok(held) if !held.is_empty() => Ok(false),
            Ok(_) => self.storage.albums().delete(album_id).await.map(|()| true),
            Err(err) => Err(err),
        };
        removed.unwrap_or_else(|err| {
            tracing::warn!(
                album_id,
                error = %err,
                "library scan could not remove an album its adoption added without a file",
            );
            false
        })
    }

    async fn remove_artist_if_empty(&self, artist_id: i64) -> bool {
        let removed = match self.storage.albums().by_artist(artist_id).await {
            Ok(albums) if albums.is_empty() => self
                .storage
                .artists()
                .delete(artist_id)
                .await
                .map(|()| true),
            Ok(_) => Ok(false),
            Err(err) => Err(err),
        };
        removed.unwrap_or_else(|err| {
            tracing::warn!(
                artist_id,
                error = %err,
                "library scan could not remove an artist its adoption added",
            );
            false
        })
    }
}

struct RecordedFiles {
    on_album: Vec<PathBuf>,
    elsewhere: usize,
    unrecorded: Vec<PathBuf>,
}

impl RecordedFiles {
    // With no album, every recorded file is recorded elsewhere.
    async fn of(
        storage: &Storage,
        unit: &ScanUnit,
        album: Option<&Album>,
    ) -> Result<Self, StorageError> {
        let held = match album {
            Some(album) => {
                storage
                    .track_files()
                    .album_track_ids_with_files(album.id)
                    .await?
            }
            None => HashSet::new(),
        };
        let mut recorded = Self {
            on_album: Vec::new(),
            elsewhere: 0,
            unrecorded: Vec::new(),
        };
        for file in &unit.files {
            match storage.track_files().by_path(file).await? {
                Some(row) if held.contains(&row.track_id) => {
                    recorded.on_album.push(PathBuf::from(file));
                }
                Some(_) => recorded.elsewhere += 1,
                None => recorded.unrecorded.push(PathBuf::from(file)),
            }
        }
        Ok(recorded)
    }
}

#[async_trait]
impl ScanPipeline for CiderScanPipeline {
    async fn is_adopted(&self, unit: &ScanUnit) -> Result<bool, ScanError> {
        if unit.files.is_empty() {
            return Ok(false);
        }
        match unit.media_type {
            MediaType::Movies => stream::iter(&unit.files)
                .then(|file| async move { self.storage.movie_files().by_path(file).await })
                .try_all(|row| future::ready(row.is_some()))
                .await
                .map_err(ScanError::from),
            MediaType::Tv => stream::iter(&unit.files)
                .then(|file| async move { self.storage.episode_files().by_path(file).await })
                .try_all(|row| future::ready(row.is_some()))
                .await
                .map_err(ScanError::from),
            MediaType::Music => {
                let recorded = RecordedFiles::of(&self.storage, unit, None).await?;
                Ok(recorded.unrecorded.is_empty())
            }
        }
    }

    async fn process(&self, unit: &ScanUnit, now: i64) -> Result<UnitVerdict, ScanError> {
        let now = Timestamp::from_second(now)
            .ok()
            .unwrap_or_else(Timestamp::now);
        let judged = match unit.media_type {
            MediaType::Movies => self.process_movie(unit, now).await,
            MediaType::Tv => self.process_tv(unit, now).await,
            MediaType::Music => self.process_music(unit, now).await,
        };
        match judged {
            Ok(verdict) => Ok(verdict),
            Err(Halt::Unanswered(unanswered)) => {
                Ok(UnitVerdict::Deferred(Deferral::Unanswered(unanswered)))
            }
            Err(Halt::Failed(err)) => Err(err),
        }
    }

    // Takes its turn with the review decisions, then the adoptions, as a review Adopt does, so it never lands between a decision's read of its row and its resolve, nor beside an adoption recording the row's files.
    async fn settle_review(&self, id: i64) -> Result<bool, ScanError> {
        let _turn = self.decisions.turn().await;
        let _adopting = self.adoptions.turn().await;
        let reviews = self.storage.scan_review_items();
        let Some(row) = reviews
            .get(id)
            .await?
            .filter(|row| row.state == ReviewStatus::Pending)
        else {
            return Ok(false);
        };
        let roots = self.storage.root_folders().list().await?;
        let Some(root) = review_root(&roots, &row) else {
            return Ok(false);
        };
        let Some(settlement) = self.settlement_of(&row, root, &roots).await? else {
            return Ok(false);
        };
        let resolved = reviews
            .resolve(id, ReviewStatus::Skipped, Timestamp::now().as_second())
            .await?;
        if resolved {
            tracing::info!(
                review_item = id,
                folder = %sanitized(&row.path),
                reason = settlement.reason(),
                "[scan] the review row left the queue on its own",
            );
        }
        Ok(resolved)
    }

    /// One scan-grain refresh per wired media type (never per file), asking
    /// every media server at once, non-fatal and time-boxed.
    async fn finalize(&self) {
        if let Some(bundle) = self.movie.clone() {
            let notifiers = bundle.notifiers();
            cider_mediaserver::refresh_all(
                notifiers,
                MediaType::Movies,
                DEFAULT_REFRESH_TIMEOUT,
                REFRESH_SITE,
            )
            .await;
        }
        if let Some(bundle) = self.tv.clone() {
            let notifiers = bundle.notifiers();
            cider_mediaserver::refresh_all(
                notifiers,
                MediaType::Tv,
                DEFAULT_REFRESH_TIMEOUT,
                REFRESH_SITE,
            )
            .await;
        }
        if let Some(bundle) = self.music.clone() {
            let notifiers = bundle.notifiers();
            cider_mediaserver::refresh_all(
                notifiers,
                MediaType::Music,
                DEFAULT_REFRESH_TIMEOUT,
                REFRESH_SITE,
            )
            .await;
        }
    }
}

// What an adoption did to its title: whether it added a row it kept, and whether
// a file of the unit is recorded there now.
#[derive(Debug, Clone, Copy)]
struct Adoption {
    is_new: bool,
    landed: bool,
}

enum MusicAdoption {
    Adopted(AlbumFiles),
    UnknownArtist,
    UnknownReleaseGroup,
    TracklistUnlisted,
}

impl MusicAdoption {
    fn whole(&self) -> bool {
        matches!(self, Self::Adopted(files) if files.whole())
    }
}

struct Contender {
    artist: MbId,
    release_group: MbId,
    title: String,
    credit: Option<String>,
}

struct ProvenAdoption {
    contender: Contender,
    adoption: MusicAdoption,
}

impl Contender {
    fn all<'candidates, I>(candidates: I) -> impl Iterator<Item = Self> + use<'candidates, I>
    where
        I: Iterator<Item = &'candidates Candidate<MusicRef>>,
    {
        candidates.map(|candidate| Self {
            artist: candidate.id.artist.clone(),
            release_group: candidate.id.release_group.clone(),
            title: candidate.title.clone(),
            credit: candidate.facts.credit.clone(),
        })
    }
}

impl Contender {
    fn listed_on(row: &ScanReviewItem) -> Result<Vec<Self>, ScanError> {
        let candidates =
            ReviewCandidate::decode_list(&row.candidates).map_err(StorageError::from)?;
        Ok(candidates
            .iter()
            .filter_map(|candidate| {
                let listed = Self::listed(candidate);
                if listed.is_none() {
                    tracing::warn!(
                        review_item = row.id,
                        candidate = %candidate.id,
                        "[scan] a review row lists a candidate that names no music release group; the pass leaves it out",
                    );
                }
                listed
            })
            .take(PROVEN_CANDIDATES_PER_UNIT)
            .collect())
    }

    fn listed(candidate: &ReviewCandidate) -> Option<Self> {
        match &candidate.id {
            CandidateRef::Music(MusicRef {
                artist,
                release_group,
            }) => Some(Self {
                artist: artist.clone(),
                release_group: release_group.clone(),
                title: candidate.title.clone(),
                credit: candidate.artist.clone(),
            }),
            CandidateRef::Movie(_) | CandidateRef::Series(_) => None,
        }
    }

    fn id(&self) -> CandidateRef {
        CandidateRef::Music(MusicRef {
            artist: self.artist.clone(),
            release_group: self.release_group.clone(),
        })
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
enum Settlement {
    Gone,
    Emptied,
    Unreadable,
    Recorded,
}

impl Settlement {
    const fn is_missing(self) -> bool {
        matches!(self, Self::Gone | Self::Emptied | Self::Unreadable)
    }

    const fn reason(self) -> &'static str {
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

struct MusicSearched {
    root_folder_id: i64,
    parsed: Option<LibraryName>,
    verdict: MatchVerdict<MusicRef>,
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

struct MusicJudging<'unit> {
    bundle: &'unit MusicCollaborators,
    unit: &'unit ScanUnit,
    root_folder_id: i64,
    now: Timestamp,
}

impl MusicJudging<'_> {
    async fn adopt(
        &self,
        pipeline: &CiderScanPipeline,
        artist: MbId,
        release_group: MbId,
    ) -> Result<MusicAdoption, Halt> {
        pipeline
            .adopt_music_in_place(
                self.bundle,
                artist,
                release_group,
                self.root_folder_id,
                self.unit,
                self.now,
            )
            .await
    }
}

struct AlbumFiles {
    album_id: i64,
    artist: String,
    title: String,
    monitored: bool,
    left_out: Vec<LeftOutFile>,
    landing: Landing,
}

impl AlbumFiles {
    fn whole(&self) -> bool {
        matches!(self.landing, Landing::Recorded { .. }) && self.left_out.is_empty()
    }

    fn review_answer(self, unit: &Path) -> Result<AdoptionOutcome, ScanReviewError> {
        match self.landing {
            Landing::Recorded {
                imported,
                already_recorded,
                removed,
            } => Ok(AdoptionOutcome::Album(AlbumAdoption {
                album_id: self.album_id,
                artist: self.artist,
                title: self.title,
                recorded: imported,
                already_recorded,
                removed,
                unrecorded: self
                    .left_out
                    .iter()
                    .filter_map(|left| left.unrecorded(unit))
                    .collect(),
                monitored: self.monitored,
            })),
            Landing::EveryFileHeld => Err(self.refusal(DUPLICATES_HELD_TRACKS, unit)),
            Landing::NothingRecorded => Err(self.refusal(NO_FILE_RECORDED, unit)),
        }
    }

    fn refusal(&self, lead: &str, unit: &Path) -> ScanReviewError {
        let mut causes: Vec<(UnrecordedCause, Vec<String>)> = Vec::new();
        for left in &self.left_out {
            let Some(named) = left.named(unit) else {
                continue;
            };
            match causes.iter_mut().find(|(cause, _)| *cause == left.cause) {
                Some((_, files)) => files.push(named),
                None => causes.push((left.cause, vec![named])),
            }
        }
        let causes: Vec<String> = causes
            .iter()
            .map(|(cause, files)| refusal_cause(cause.sentence(), files))
            .collect();
        let sentence = if causes.is_empty() {
            lead.to_owned()
        } else {
            format!("{lead}: {}", causes.join("; "))
        };
        ScanReviewError::NoFileMatched {
            message: Cow::Owned(sentence),
            files: self
                .left_out
                .iter()
                .filter_map(|left| left.unrecorded(unit))
                .collect(),
        }
    }
}

struct SettledFiles {
    imported: usize,
    imported_in_place: usize,
    removed: usize,
}

impl SettledFiles {
    fn of(outcomes: &[MusicImportOutcome], unit: &ScanUnit) -> Self {
        let in_place = |path: &str| unit.files.iter().any(|file| file == path);
        outcomes.iter().fold(
            Self {
                imported: 0,
                imported_in_place: 0,
                removed: 0,
            },
            |tally, outcome| match outcome {
                MusicImportOutcome::Imported { landed, .. } => Self {
                    imported: tally.imported.strict_add(1),
                    imported_in_place: tally
                        .imported_in_place
                        .strict_add(usize::from(in_place(&landed.path))),
                    ..tally
                },
                MusicImportOutcome::Replaced { landed, .. } => Self {
                    imported: tally.imported.strict_add(1),
                    imported_in_place: tally
                        .imported_in_place
                        .strict_add(usize::from(in_place(&landed.path))),
                    removed: tally.removed.strict_add(1),
                },
                MusicImportOutcome::RemovedAsCopy { .. } => Self {
                    removed: tally.removed.strict_add(1),
                    ..tally
                },
                MusicImportOutcome::SkippedIdentical { .. }
                | MusicImportOutcome::Conflict { .. }
                | MusicImportOutcome::NoTrackMatch { .. }
                | MusicImportOutcome::LengthRefused { .. }
                | MusicImportOutcome::ContestedSlot { .. }
                | MusicImportOutcome::RecordedOnAnotherAlbum { .. }
                | MusicImportOutcome::TaggedForAnotherAlbum { .. }
                | MusicImportOutcome::SkippedNonUtf8Path { .. } => tally,
            },
        )
    }
}

enum Landing {
    // At least one of the unit's files is on the album, by this adoption or an
    // earlier one, or was deleted as a copy of a file the album keeps.
    Recorded {
        imported: usize,
        already_recorded: usize,
        removed: usize,
    },
    // None is, and every one duplicates a track that already holds a file.
    EveryFileHeld,
    NothingRecorded,
}

struct LeftOutFile {
    path: PathBuf,
    cause: UnrecordedCause,
    detail: Option<String>,
}

impl LeftOutFile {
    fn sentence(&self) -> String {
        self.cause.told_with(self.detail.as_deref())
    }

    fn file_in(&self, unit: &Path) -> Option<&str> {
        let file = UnrecordedFile::relative_path(unit, &self.path);
        debug_assert!(
            file.is_some(),
            "a left-out file comes from the walk of its unit folder, so lies inside it as UTF-8"
        );
        file
    }

    fn unrecorded(&self, unit: &Path) -> Option<UnrecordedFile> {
        self.file_in(unit)?;
        UnrecordedFile::new(unit, &self.path, self.cause, self.detail.as_deref())
    }

    fn named(&self, unit: &Path) -> Option<String> {
        let file = self.file_in(unit)?;
        Some(self.detail.as_ref().map_or_else(
            || format!("\"{file}\""),
            |detail| format!("\"{file}\" ({detail})"),
        ))
    }
}

// A collision no stored row explains is the unit's outcome, not the run's.
enum Added<T> {
    Created(T),
    Stored(T),
    Collided,
}

// A create that collides takes the row a manual add stored meanwhile.
async fn created_else_stored<T, F>(
    created: Result<T, ImportError>,
    stored_meanwhile: F,
) -> Result<Added<T>, ScanError>
where
    F: Future<Output = Result<Option<T>, StorageError>>,
{
    match created {
        Ok(row) => Ok(Added::Created(row)),
        Err(ImportError::Storage(StorageError::AlreadyExists(_))) => Ok(stored_meanwhile
            .await?
            .map_or(Added::Collided, Added::Stored)),
        Err(err) => Err(ScanError::from(err)),
    }
}

fn series_answer(outcomes: &[TvImportOutcome]) -> Result<AdoptionOutcome, ScanReviewError> {
    let landed = |outcome: &TvImportOutcome| {
        matches!(
            outcome,
            TvImportOutcome::Imported { .. }
                | TvImportOutcome::Upgraded { .. }
                | TvImportOutcome::SkippedIdentical { .. }
                | TvImportOutcome::RemovedAsCopy { .. }
        )
    };
    let elsewhere = |outcome: &TvImportOutcome| matches!(outcome, TvImportOutcome::Conflict { .. });
    let unsettled =
        |outcome: &TvImportOutcome| matches!(outcome, TvImportOutcome::Unsettled { .. });
    if outcomes.iter().any(landed) {
        Ok(AdoptionOutcome::Recorded)
    } else if !outcomes.is_empty() && outcomes.iter().all(elsewhere) {
        Err(no_file(RECORDED_FOR_ANOTHER_EPISODE))
    } else if outcomes.iter().any(unsettled) {
        Err(no_file(EPISODE_COPIES_UNSETTLED))
    } else {
        Err(no_file(NO_EPISODE_MATCHED))
    }
}

fn movie_answer(outcome: &ImportOutcome) -> Result<AdoptionOutcome, ScanReviewError> {
    match outcome {
        ImportOutcome::Conflict { .. } => Err(no_file(RECORDED_FOR_ANOTHER_MOVIE)),
        ImportOutcome::Unsettled { .. } => Err(no_file(MOVIE_COPY_UNSETTLED)),
        ImportOutcome::Imported { .. }
        | ImportOutcome::Upgraded { .. }
        | ImportOutcome::SkippedIdentical { .. }
        | ImportOutcome::RemovedAsCopy { .. } => Ok(AdoptionOutcome::Recorded),
    }
}

const fn no_file(message: &'static str) -> ScanReviewError {
    ScanReviewError::NoFileMatched {
        message: Cow::Borrowed(message),
        files: Vec::new(),
    }
}

enum MusicTarget {
    Album { album: Album, created: CreatedRows },
    Refused(MusicAdoption),
}

impl MusicTarget {
    fn stored(album: Album) -> Self {
        Self::Album {
            album,
            created: CreatedRows::default(),
        }
    }

    fn of(add: AlbumAdd, created: CreatedRows) -> Self {
        match add {
            AlbumAdd::Created(album) => Self::added(album, created),
            AlbumAdd::Stored(album) => Self::Album { album, created },
            AlbumAdd::Unknown => Self::Refused(MusicAdoption::UnknownReleaseGroup),
        }
    }

    fn added(album: Album, created: CreatedRows) -> Self {
        let created = CreatedRows {
            album: Some(album.id),
            ..created
        };
        Self::Album { album, created }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct CreatedRows {
    artist: Option<i64>,
    album: Option<i64>,
}

impl CreatedRows {
    const fn any(self) -> bool {
        self.artist.is_some() || self.album.is_some()
    }
}

fn added_artist(add: ArtistAdd) -> Result<(Artist, bool), MusicAdoption> {
    match add {
        ArtistAdd::Created(artist) => Ok((artist, true)),
        ArtistAdd::Stored(artist) => Ok((artist, false)),
        ArtistAdd::Unknown => Err(MusicAdoption::UnknownArtist),
    }
}

enum SeriesKeying {
    Keyed(Vec<Candidate<TvdbId>>),
    ProviderFailed(MetadataError),
}

async fn keyed_series_candidates(
    service: &dyn SeriesMetadataProviderCore,
    series_title: &str,
) -> SeriesKeying {
    let raw = match service.search_series(series_title, None).await {
        Ok(raw) => raw,
        Err(err) => return SeriesKeying::ProviderFailed(err),
    };
    let mut scored: Vec<(f64, SeriesCandidate)> = raw
        .into_iter()
        .map(|candidate| {
            (
                matcher::title_score(series_title, &candidate.title),
                candidate,
            )
        })
        // `decide` drops these anyway, so no lookup is spent resolving them.
        .filter(|(title_score, _)| matcher::REVIEW_FLOOR <= *title_score)
        .collect();
    scored.sort_by(|(left, _), (right, _)| right.total_cmp(left));

    let mut candidates: Vec<Candidate<TvdbId>> = Vec::with_capacity(KEYED_CANDIDATES_PER_UNIT);
    let mut unkeyable = 0usize;
    let mut attempts = 0usize;
    for (title_score, candidate) in scored {
        if KEYED_CANDIDATES_PER_UNIT <= candidates.len()
            || MAX_RESOLVE_ATTEMPTS_PER_UNIT <= attempts
        {
            break;
        }
        let keyed = match candidate.tmdb_id {
            Some(tmdb_id) => {
                attempts += 1;
                match service.resolve_tvdb_from_tmdb(tmdb_id).await {
                    Ok(keyed) => keyed,
                    Err(err) => return SeriesKeying::ProviderFailed(err),
                }
            }
            None => None,
        };
        let Some(tvdb_id) = keyed else {
            unkeyable += 1;
            tracing::debug!(
                candidate = %sanitized(&candidate.title),
                series = %sanitized(series_title),
                "[scan] series candidate has no tvdb cross-reference; dropped from the verdict",
            );
            continue;
        };
        keep_first(
            &mut candidates,
            Candidate {
                id: tvdb_id,
                title_score,
                numbers_agree: matcher::numbers_agree(series_title, &candidate.title),
                title: candidate.title,
                year: candidate.year,
                poster_url: candidate.poster_url.map(Box::new),
                facts: CandidateFacts::titled(title_score),
            },
        );
    }
    if candidates.is_empty() && 0 < unkeyable {
        tracing::warn!(
            series = %sanitized(series_title),
            unkeyable,
            "[scan] no series candidate carries a tvdb id; the unit goes to review",
        );
    }
    SeriesKeying::Keyed(candidates)
}

// The caller walks its rows best score first, so the first row kept for a series
// is its best-scoring one.
fn keep_first(candidates: &mut Vec<Candidate<TvdbId>>, kept: Candidate<TvdbId>) {
    if !candidates.iter().any(|seen| seen.id == kept.id) {
        candidates.push(kept);
    }
}

// A candidate title is community-editable at TMDB and a parsed series title comes off a release-shaped directory name, so both are untrusted the same way an indexer release title is.
fn sanitized(text: &str) -> std::borrow::Cow<'_, str> {
    crate::acquire::shared::sanitize_release_title(text)
}

fn without(contenders: Vec<Contender>, removed: &HashSet<CandidateRef>) -> Vec<Contender> {
    contenders
        .into_iter()
        .filter(|contender| !removed.contains(&contender.id()))
        .collect()
}

fn review_order<Id>(verdict: MatchVerdict<Id>) -> Vec<Candidate<Id>> {
    match verdict {
        MatchVerdict::Confident { pick, runners_up } => pick_first(pick, runners_up),
        MatchVerdict::NeedsReview(candidates) => candidates,
        MatchVerdict::NoMatch => Vec::new(),
    }
}

fn pick_first<Id>(pick: Candidate<Id>, runners_up: Vec<Candidate<Id>>) -> Vec<Candidate<Id>> {
    std::iter::once(pick).chain(runners_up).collect()
}

fn review_root<'roots>(
    roots: &'roots [RootFolder],
    row: &ScanReviewItem,
) -> Option<&'roots RootFolder> {
    place::owning_root(roots, row.media_type.into(), Path::new(&row.path))
}

// `None` under a root folder that looks unmounted, where a row's folder reads as gone or empty whatever its disk holds.
async fn read_under_mounted(
    row: &ScanReviewItem,
    root: &RootFolder,
    roots: &[RootFolder],
) -> Result<Option<UnitOnDisk>, FileOpError> {
    let root_path = root.path.clone();
    let key = row.path.clone();
    let media = root.media_type;
    let roots = roots.to_vec();
    cider_import::fs::blocking(Path::new(&row.path), move || {
        Ok(crate::file_reconcile::root_is_mounted(&root_path)
            .then(|| crate::library_scan::read_unit(key, media, &roots)))
    })
    .await
}

fn scan_err_to_review(err: &ScanError) -> ScanReviewError {
    ScanReviewError::Failed(err.to_string())
}

// A no-match row (`[]`) lists nothing, so any adopt against it is unlisted.
fn candidate_is_listed(
    candidates_json: &str,
    picked: &CandidateRef,
) -> Result<bool, ScanReviewError> {
    let candidates = ReviewCandidate::decode_list(candidates_json).map_err(|err| {
        ScanReviewError::Failed(format!("stored candidates are not valid JSON: {err}"))
    })?;
    Ok(candidates.iter().any(|candidate| candidate.id == *picked))
}

fn configured<T>(
    collaborators: Option<&Arc<T>>,
    disabled: &'static str,
) -> Result<Arc<T>, ScanReviewError> {
    collaborators
        .cloned()
        .ok_or(ScanReviewError::Unconfigured(disabled))
}

// The walk of the unit key runs on the blocking pool (`std::fs`), never the async runtime.
#[async_trait]
impl ScanReviewExecutor for CiderScanPipeline {
    async fn adopt(
        &self,
        item: &ScanReviewItem,
        candidate: &CandidateRef,
        now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        let media = MediaType::from(item.media_type);
        // The picked id must be one the review row actually offered: reject
        // an unlisted id BEFORE any add/adopt side effect, so an operator can
        // only adopt a candidate the scan surfaced.
        if !candidate_is_listed(&item.candidates, candidate)? {
            return Err(ScanReviewError::unlisted(&candidate.to_string()));
        }
        let roots = self.review_roots().await?;
        let root = review_root(&roots, item)
            .ok_or(ScanReviewError::FolderMissing(REVIEW_FOLDER_OUTSIDE_ROOTS))?;
        let root_folder_id = root.id;
        let on_disk = read_under_mounted(item, root, &roots)
            .await
            .map_err(|err| review_read_failed(&err))?;
        let unreadable = |path: &str, source| {
            review_read_failed(&FileOpError::Io {
                path: path.to_owned(),
                source,
            })
        };
        let unit = match on_disk {
            None => {
                return Err(unreadable(
                    &root.path,
                    io::Error::other(REVIEW_ROOT_UNMOUNTED),
                ));
            }
            Some(UnitOnDisk::Gone) => {
                return Err(ScanReviewError::FolderMissing(REVIEW_FOLDER_EMPTY));
            }
            Some(UnitOnDisk::Unreadable(err)) => return Err(unreadable(&item.path, err)),
            Some(UnitOnDisk::Partial(unit)) if unit.files.is_empty() => {
                return Err(unreadable(
                    &item.path,
                    io::Error::other(REVIEW_FOLDER_READ_IN_PART),
                ));
            }
            Some(UnitOnDisk::Partial(unit) | UnitOnDisk::Present(unit)) => unit,
        };
        let Some(file) = unit.files.first() else {
            return Err(ScanReviewError::FolderMissing(REVIEW_FOLDER_EMPTY));
        };
        match (media, candidate) {
            (MediaType::Movies, CandidateRef::Movie(tmdb_id)) => {
                let bundle = configured(self.movie.as_ref(), MOVIES_DISABLED)?;
                self.adopt_movie_in_place(bundle.as_ref(), *tmdb_id, root_folder_id, file, now)
                    .await
                    .map_err(|err| scan_err_to_review(&err))?
            }
            (MediaType::Tv, CandidateRef::Series(tvdb_id)) => {
                let bundle = configured(self.tv.as_ref(), SERIES_DISABLED)?;
                self.adopt_series_in_place(bundle.as_ref(), *tvdb_id, root_folder_id, &unit, now)
                    .await
                    .map_err(|err| scan_err_to_review(&err))?
            }
            (
                MediaType::Music,
                CandidateRef::Music(MusicRef {
                    artist,
                    release_group,
                }),
            ) => {
                let bundle = configured(self.music.as_ref(), MUSIC_DISABLED)?;
                let outcome = self
                    .adopt_music_in_place(
                        bundle.as_ref(),
                        artist.clone(),
                        release_group.clone(),
                        root_folder_id,
                        &unit,
                        now,
                    )
                    .await
                    .map_err(|halt| match halt {
                        Halt::Unanswered(_) => ScanReviewError::ProviderFailed(ADOPT_UNANSWERED),
                        Halt::Failed(err) => scan_err_to_review(&err),
                    })?;
                music_review_answer(outcome, unit.key_path())
            }
            // A row lists only its own library's candidates.
            _ => Err(ScanReviewError::UnknownCandidate(format!(
                "`{candidate}` is not a valid candidate id"
            ))),
        }
    }

    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        let roots = self.review_roots().await?;
        let units: Vec<(String, MediaType)> = items
            .iter()
            .map(|item| (item.path.clone(), item.media_type.into()))
            .collect();
        let context = units
            .first()
            .map_or_else(PathBuf::new, |(key, _)| PathBuf::from(key));
        cider_import::fs::blocking(&context, move || {
            Ok(units
                .into_iter()
                .map(|(key, media)| {
                    folder_view_blocking(&listed_files_blocking(&key, media, &roots))
                })
                .collect())
        })
        .await
        .map_err(|err: FileOpError| review_read_failed(&err))
    }

    async fn files(&self, item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        let media = MediaType::from(item.media_type);
        let roots = self.review_roots().await?;
        let key = item.path.clone();
        let listed = cider_import::fs::blocking(Path::new(&item.path), move || {
            Ok(listed_files_blocking(&key, media, &roots))
        })
        .await
        .map_err(|err: FileOpError| review_read_failed(&err))?;
        ReviewFilesView::listing(listed, |file| async move {
            let tags = if media == MediaType::Music {
                let tags = parse::read_tags(&file.path)
                    .await
                    .map_err(|err| review_read_failed(&err))?;
                let length_ms = tags.length_ms();
                Some(FileTagsView {
                    album: tags.album_title,
                    artist: tags.artist,
                    disc: tags.disc,
                    track: tags.track,
                    length_ms,
                })
            } else {
                None
            };
            Ok(ReviewFileView {
                name: file.name,
                size_bytes: file.size_bytes,
                format: file.format,
                tags,
                refusal: None,
            })
        })
        .await
    }

    async fn search(
        &self,
        item: &ScanReviewItem,
        query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        let media = MediaType::from(item.media_type);
        let title = query.as_str();
        let roots = self.review_roots().await?;
        let on_disk = crate::library_scan::read_unit_on_pool(&item.path, media, roots)
            .await
            .map_err(|err| review_read_failed(&err))?;
        // A unit read with no file is searched as its key names it, so a movie row keeps the guess its name reads.
        let unit = match on_disk {
            UnitOnDisk::Partial(unit) | UnitOnDisk::Present(unit) if !unit.files.is_empty() => unit,
            UnitOnDisk::Gone
            | UnitOnDisk::Unreadable(_)
            | UnitOnDisk::Partial(_)
            | UnitOnDisk::Present(_) => ScanUnit::named(item.path.clone(), media),
        };
        let (parsed, candidates) = match media {
            MediaType::Movies => {
                let bundle = configured(self.movie.as_ref(), MOVIES_DISABLED)?;
                let parsed = self.parsed_again(&unit).await?;
                let provider = bundle.tmdb();
                let verdict = matcher::match_movie(&*provider, title, None)
                    .await
                    .map_err(|err| search_unanswered(&err))?;
                (parsed, review_candidates(&review_order(verdict), None))
            }
            MediaType::Tv => {
                let bundle = configured(self.tv.as_ref(), SERIES_DISABLED)?;
                let parsed = self.parsed_again(&unit).await?;
                let service = bundle.series();
                let verdict = match keyed_series_candidates(&*service, title).await {
                    SeriesKeying::Keyed(candidates) => matcher::decide(candidates, None, None),
                    SeriesKeying::ProviderFailed(err) => return Err(search_unanswered(&err)),
                };
                (parsed, review_candidates(&review_order(verdict), None))
            }
            MediaType::Music => {
                let bundle = configured(self.music.as_ref(), MUSIC_DISABLED)?;
                let read = self
                    .music_reading_of(&unit)
                    .await
                    .map_err(|err| scan_err_to_review(&err))?;
                let (parsed, names) = read.map_or((None, None), |read| {
                    (read.parsed, reading::searched(read.evidence, title))
                });
                let names = names.ok_or(ScanReviewError::Unsearchable(REVIEW_SEARCH_NO_ARTIST))?;
                let provider = bundle.metadata();
                let verdict = matcher::match_music(&*provider, &names)
                    .await
                    .map_err(|err| search_unanswered(&err))?;
                (parsed, review_candidates(&review_order(verdict), None))
            }
        };
        Ok(ReviewSearch {
            parsed_guess: parsed.map(parsed_guess),
            candidates,
        })
    }
}

fn review_read_failed(err: &FileOpError) -> ScanReviewError {
    ScanReviewError::Failed(format!("review folder read failed: {err}"))
}

fn search_unanswered(err: &MetadataError) -> ScanReviewError {
    tracing::warn!(error = %err, "[scan] a review search got no answer from the metadata provider");
    ScanReviewError::ProviderFailed(REVIEW_SEARCH_UNANSWERED)
}

struct ListedFile {
    path: PathBuf,
    name: String,
    size_bytes: u64,
    format: String,
}

fn listed_files_blocking(key: &str, media: MediaType, roots: &[RootFolder]) -> Vec<ListedFile> {
    let unit = match crate::library_scan::read_unit(key.to_owned(), media, roots) {
        UnitOnDisk::Partial(unit) | UnitOnDisk::Present(unit) => unit,
        UnitOnDisk::Gone | UnitOnDisk::Unreadable(_) => return Vec::new(),
    };
    // A movie unit is its one file; the folder its name is relative to holds it.
    let folder = match media {
        MediaType::Movies => {
            let Some(parent) = Path::new(key).parent() else {
                unreachable!(
                    "invariant: a movie unit's key is a file the scan walk found under a root"
                )
            };
            parent.to_path_buf()
        }
        MediaType::Tv | MediaType::Music => PathBuf::from(key),
    };
    unit.files
        .into_iter()
        .filter_map(|path| listed_file_blocking(&folder, PathBuf::from(path)))
        .collect()
}

fn listed_file_blocking(folder: &Path, path: PathBuf) -> Option<ListedFile> {
    let size_bytes = match std::fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(err) => {
            tracing::warn!(
                file = %sanitized(&path.to_string_lossy()),
                error = %err,
                "[scan] a review folder's file could not be read; it is left out",
            );
            return None;
        }
    };
    let (name, format) = listed_name_and_format(folder, &path);
    Some(ListedFile {
        path,
        name,
        size_bytes,
        format,
    })
}

fn listed_name_and_format(folder: &Path, path: &Path) -> (String, String) {
    let Some(name) = UnrecordedFile::relative_path(folder, path) else {
        unreachable!("invariant: the scan walk lists UTF-8 files inside the unit's folder")
    };
    let Some(extension) = Path::new(name).extension().and_then(OsStr::to_str) else {
        unreachable!("invariant: the scan walk lists only files with an importable extension")
    };
    (name.to_owned(), extension.to_ascii_uppercase())
}

fn folder_view_blocking(files: &[ListedFile]) -> FolderView {
    let counts = files
        .iter()
        .fold(BTreeMap::<&str, usize>::new(), |mut counts, file| {
            *counts.entry(file.format.as_str()).or_default() += 1;
            counts
        });
    let mut formats: Vec<(&str, usize)> = counts.into_iter().collect();
    formats.sort_by(|(left, left_count), (right, right_count)| {
        right_count.cmp(left_count).then_with(|| left.cmp(right))
    });
    FolderView {
        file_count: files.len(),
        size_bytes: files.iter().map(|file| file.size_bytes).sum(),
        formats: formats
            .into_iter()
            .map(|(format, _)| format.to_owned())
            .collect(),
    }
}

fn music_review_answer(
    outcome: MusicAdoption,
    unit: &Path,
) -> Result<AdoptionOutcome, ScanReviewError> {
    match outcome {
        MusicAdoption::Adopted(files) => files.review_answer(unit),
        MusicAdoption::UnknownArtist => {
            Err(ScanReviewError::UnknownCandidate(UNKNOWN_ARTIST.to_owned()))
        }
        MusicAdoption::UnknownReleaseGroup => Err(ScanReviewError::UnknownCandidate(
            UNKNOWN_RELEASE_GROUP.to_owned(),
        )),
        MusicAdoption::TracklistUnlisted => Err(no_file(TRACKLIST_UNLISTED)),
    }
}

fn refusal_cause(reason: &str, files: &[String]) -> String {
    let count = match files {
        [_] => ONE_FILE.to_owned(),
        _ => format!("{} files", files.len()),
    };
    let named = files
        .iter()
        .take(NAMED_FILES_PER_CAUSE)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let unnamed = files
        .get(NAMED_FILES_PER_CAUSE..)
        .map_or(0, <[String]>::len);
    let more = if unnamed == 0 {
        String::new()
    } else {
        format!(" and {unnamed} more")
    };
    format!("{reason} ({count}): {named}{more}")
}

fn describe_held_track(track: &Track, file_ms: Option<i64>, held_by: Option<&str>) -> String {
    let holder = held_by.map_or_else(String::new, |name| format!(" and held by \"{name}\""));
    format!(
        "this file is {}; track {} \"{}\" is {}{holder}",
        length(file_ms),
        track.track_number,
        track.title,
        length(track.duration_ms),
    )
}

fn length(ms: Option<i64>) -> String {
    ms.and_then(|ms| u64::try_from(ms).ok()).map_or_else(
        || UNKNOWN_LENGTH.to_owned(),
        |ms| {
            let seconds = ms / MS_PER_SECOND;
            format!(
                "{}:{:02}",
                seconds / SECONDS_PER_MINUTE,
                seconds % SECONDS_PER_MINUTE
            )
        },
    )
}

async fn explained_cause(
    pipeline: &MusicImportPipeline<'_>,
    source: &Path,
    album_id: i64,
) -> UnrecordedCause {
    match pipeline.explain_refusal(source, album_id).await {
        Ok(refusal) => UnrecordedCause::from(refusal.reason),
        Err(err) => {
            tracing::warn!(
                album_id,
                file = %sanitized(&source.to_string_lossy()),
                error = %err,
                "[scan] could not say why a file of the folder matched no track of its album",
            );
            UnrecordedCause::NoTrack
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Unrecorded<'outcome> {
    file: &'outcome str,
    cause: UnrecordedCause,
}

fn unrecorded_file(outcome: &MusicImportOutcome) -> Option<Unrecorded<'_>> {
    let unrecorded = match outcome {
        MusicImportOutcome::Imported { .. }
        | MusicImportOutcome::SkippedIdentical { .. }
        | MusicImportOutcome::RemovedAsCopy { .. }
        | MusicImportOutcome::Replaced { .. } => None,
        MusicImportOutcome::Conflict { source, .. } => Some((source, UnrecordedCause::Conflict)),
        MusicImportOutcome::NoTrackMatch { source }
        | MusicImportOutcome::LengthRefused { source, .. } => {
            Some((source, UnrecordedCause::NoTrack))
        }
        MusicImportOutcome::ContestedSlot {
            source, held: true, ..
        } => Some((source, UnrecordedCause::HeldTrack)),
        MusicImportOutcome::ContestedSlot {
            source,
            held: false,
            ..
        } => Some((source, UnrecordedCause::CompetingClaim)),
        MusicImportOutcome::RecordedOnAnotherAlbum { source, .. } => {
            Some((source, UnrecordedCause::OnAnotherAlbum))
        }
        MusicImportOutcome::TaggedForAnotherAlbum { source, .. } => {
            Some((source, UnrecordedCause::TaggedForAnotherAlbum))
        }
        MusicImportOutcome::SkippedNonUtf8Path { path } => {
            Some((path, UnrecordedCause::NonUtf8Path))
        }
    };
    unrecorded.map(|(file, cause)| Unrecorded { file, cause })
}

fn settled_elsewhere(settled: &SettledCopy) -> bool {
    let (album_id, how) = match &settled.outcome {
        MusicImportOutcome::RemovedAsCopy { album_id, .. } => (*album_id, "deleted as a copy"),
        MusicImportOutcome::Replaced { album_id, .. } => (*album_id, "replaced the album's file"),
        MusicImportOutcome::Imported { .. }
        | MusicImportOutcome::SkippedIdentical { .. }
        | MusicImportOutcome::Conflict { .. }
        | MusicImportOutcome::NoTrackMatch { .. }
        | MusicImportOutcome::LengthRefused { .. }
        | MusicImportOutcome::ContestedSlot { .. }
        | MusicImportOutcome::RecordedOnAnotherAlbum { .. }
        | MusicImportOutcome::TaggedForAnotherAlbum { .. }
        | MusicImportOutcome::SkippedNonUtf8Path { .. } => return false,
    };
    tracing::info!(
        album_id,
        file = %sanitized(&settled.source.to_string_lossy()),
        how,
        "[scan] a file of the folder settled against the album holding its content",
    );
    true
}

fn every_file_duplicates_a_held_track(outcomes: &[MusicImportOutcome]) -> bool {
    debug_assert!(
        !outcomes.is_empty(),
        "precondition: an adoption that recorded no file reports each of the unit's files"
    );
    outcomes.iter().all(|outcome| {
        matches!(
            outcome,
            MusicImportOutcome::ContestedSlot { held: true, .. }
        )
    })
}

fn parsed_guess(parsed: LibraryName) -> ParsedGuess {
    match parsed {
        LibraryName::Movie { title, year } => ParsedGuess::Movie { title, year },
        LibraryName::Episode {
            series_title,
            season,
            episode,
            episode_title,
        } => ParsedGuess::Episode {
            series_title,
            season,
            episode,
            episode_title,
        },
        LibraryName::Track {
            artist,
            album,
            album_year,
            track_number,
        } => ParsedGuess::Track {
            artist,
            album,
            album_year,
            track_number,
        },
    }
}

const fn parsed_year(parsed: &LibraryName) -> Option<u16> {
    match parsed {
        LibraryName::Movie { year, .. } => *year,
        LibraryName::Track { album_year, .. } => *album_year,
        LibraryName::Episode { .. } => None,
    }
}

fn review_candidates<Id>(
    candidates: &[Candidate<Id>],
    parsed_year: Option<u16>,
) -> Vec<ReviewCandidate>
where
    Id: Clone + Into<CandidateRef>,
{
    candidates
        .iter()
        .map(|candidate| review_candidate(candidate, parsed_year))
        .collect()
}

fn review_candidate<Id>(candidate: &Candidate<Id>, parsed_year: Option<u16>) -> ReviewCandidate
where
    Id: Clone + Into<CandidateRef>,
{
    let id: CandidateRef = candidate.id.clone().into();
    // A MusicBrainz search carries no artwork; an album's cover is its release
    // group's Cover Art Archive front, derived without a request.
    let poster_url = match &id {
        CandidateRef::Music(music) => Some(cider_core::release_group_cover_art_url(
            &music.release_group,
        )),
        CandidateRef::Movie(_) | CandidateRef::Series(_) => {
            candidate.poster_url.as_deref().map(ToString::to_string)
        }
    };
    let facts = &candidate.facts;
    ReviewCandidate {
        id,
        title: candidate.title.clone(),
        artist: facts.credit.clone(),
        year: candidate.year,
        poster_url,
        release_type: facts.release_type.map(|kind| kind.as_str().to_owned()),
        score: candidate.title_score,
        why: Some(MatchWhy {
            artist: facts.artist_agrees.map(Agreement::of),
            title: Agreement::of(facts.title_agrees),
            year: match parsed_year {
                None => YearAgreement::Unknown,
                Some(_) if matcher::year_agrees(parsed_year, candidate.year) => {
                    YearAgreement::Matches
                }
                Some(_) => YearAgreement::Differs,
            },
        }),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeMap;
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};
    use tempfile::TempDir;
    use tokio::sync::Notify;

    use axum::http::StatusCode;
    use cider_api::config_routes::library_scan::{
        ReviewDecisionLock, ReviewQuery, adopt_review_item,
    };
    use cider_api::{
        AdoptionOutcome, Agreement, EventHub, FolderView, MatchWhy, ReviewCandidate,
        ScanReviewError, ScanReviewExecutor as _, UnrecordedFile, YearAgreement,
    };
    use cider_common::base_url::BaseUrl;
    use cider_common::error::CiderError;
    use cider_core::{
        Album, AlbumCredit, AlbumEdition, AlbumMetadata, AlbumMetadataSearchResult, Artist,
        ArtistMetadata, CandidateRef, CreditedArtist, EpisodeDetail, EpisodeFile, MbId, MediaType,
        MovieFile, QualityTier, ReleaseType, SeriesCandidate, SeriesDetail, SeriesStatus, TmdbId,
        Track, TrackMetadata, TvdbId,
    };
    use cider_events::{
        BusConfig, EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher,
        NoopLibraryPublisher,
    };
    use cider_import::{HeldFileKept, ImportOutcome, TvImportOutcome};
    use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
    use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
    use cider_metadata::{MetadataError, MusicMetadataProviderCore, SeriesMetadataProviderCore};
    use cider_storage::repo::{
        NewScanReviewItem, ParsedGuess, ReviewMedia, ReviewStatus, ScanEnd, ScanReviewItem,
    };
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewRootFolder, NewTrack, Storage};
    use cider_test_support::fake_music_metadata::MusicCall;
    use cider_test_support::fake_series_metadata::{FakeSeriesMetadataProvider, SeriesCall};
    use cider_test_support::media_files::{self, AudioTags};
    use cider_test_support::{FakeFailure, FakeMusicMetadataProvider};
    use lofty::config::WriteOptions;
    use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
    use lofty::tag::{Tag, TagType};
    use url::Url;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{
        AdoptionLock, CiderScanPipeline, Rejudged, ScanCollaborators, movie_answer, series_answer,
    };
    use crate::library_publisher::test::RecordingLibrary;
    use crate::library_scan::{
        Deferral, LibraryScanEngine, ScanError, ScanPipeline, ScanUnit, Unanswered, UnitVerdict,
    };
    use crate::movies::MovieCollaborators;
    use crate::music::MusicCollaborators;
    use crate::tv::TvCollaborators;

    // Real time: a paused clock would run the window out while the second adoption still waits on real I/O.
    const SECOND_ADOPTION_WINDOW: Duration = Duration::from_millis(500);

    const ADOPTION_DEADLOCK_GUARD: Duration = Duration::from_secs(10);

    // A remix single MusicBrainz credits to its remixer, its one track titled
    // with a dashed qualifier, as the wiremock MusicBrainz of
    // [`remix_single_musicbrainz`] serves it.
    const REMIXER_MB: &str = "816b7b52-7271-4e42-9efa-094746eb17dd";
    const REMIX_RELEASE_GROUP_MB: &str = "85b0b917-b725-47ed-a0ba-4a91b588f668";
    const REMIX_RELEASE_MB: &str = "6a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    const REMIX_SINGLE: &str = "Choo Choo (Alligatorz Remix)";
    const MUSICBRAINZ_USER_AGENT: &str =
        "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";

    const SHOW_TITLE: &str = "Show";
    const SHOW_TVDB: i64 = 121_361;
    const SHOW_TMDB: i64 = 1396;
    const OTHER_SERIES_TMDB: i64 = 2266;
    const OTHER_SERIES_TVDB: i64 = 707_070;

    fn scan_collaborators(
        movie: Option<Arc<MovieCollaborators>>,
        tv: Option<Arc<TvCollaborators>>,
        music: Option<Arc<MusicCollaborators>>,
    ) -> ScanCollaborators {
        ScanCollaborators {
            movie,
            tv,
            music,
            fingerprints: None,
        }
    }

    fn episode(season: u16, number: u16) -> EpisodeDetail {
        EpisodeDetail {
            season_number: season,
            episode_number: number,
            absolute_number: Some(number),
            title: Some(format!("S{season:02}E{number:02}")),
            aired_at: None,
            overview: None,
        }
    }

    fn aired_episode(season: u16, number: u16, aired_at: i64) -> EpisodeDetail {
        EpisodeDetail {
            aired_at: Timestamp::from_second(aired_at).ok(),
            ..episode(season, number)
        }
    }

    fn confident(episodes: Vec<EpisodeDetail>) -> FakeSeriesMetadataProvider {
        let show = TvdbId::try_from(SHOW_TVDB).expect("tvdb");
        let other = TvdbId::try_from(OTHER_SERIES_TVDB).expect("tvdb");
        FakeSeriesMetadataProvider::new()
            .with_candidates(vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)])
            .with_tvdb_id(TmdbId::try_from(SHOW_TMDB).expect("tmdb"), show)
            .with_series(show, show_detail(show))
            .with_episodes(show, episodes.clone())
            .with_series(other, show_detail(other))
            .with_episodes(other, episodes)
    }

    struct TmdbShapedSeries {
        rows: Vec<SeriesCandidate>,
        episodes: Vec<EpisodeDetail>,
        resolve: ResolveAnswer,
        crosses: BTreeMap<i64, i64>,
    }

    #[derive(Clone, Copy)]
    enum ResolveAnswer {
        Cross(TvdbId),
        NoCrossRef,
        Fails,
        FailsTerminally,
        FailsWithHostileBody,
    }

    impl TmdbShapedSeries {
        fn one_row(resolve: ResolveAnswer) -> Self {
            Self {
                rows: vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)],
                episodes: vec![episode(1, 1)],
                resolve,
                crosses: BTreeMap::new(),
            }
        }

        fn fake(self) -> FakeSeriesMetadataProvider {
            let episodes = self.episodes;
            self.rows.iter().filter_map(|row| row.tmdb_id).fold(
                FakeSeriesMetadataProvider::new().with_candidates(self.rows.clone()),
                |fake, tmdb_id| {
                    let crossed = self
                        .crosses
                        .get(&i64::from(tmdb_id.get()))
                        .map(|crossed| TvdbId::try_from(*crossed).expect("tvdb"));
                    let failure = match self.resolve {
                        ResolveAnswer::Cross(_) | ResolveAnswer::NoCrossRef => None,
                        ResolveAnswer::Fails => Some(FakeFailure::RateLimited),
                        ResolveAnswer::FailsTerminally => {
                            Some(FakeFailure::AuthFailed("tmdb api key rejected".to_owned()))
                        }
                        ResolveAnswer::FailsWithHostileBody => {
                            Some(FakeFailure::Unreachable(hostile_body()))
                        }
                    };
                    let tvdb = crossed.or(match self.resolve {
                        ResolveAnswer::Cross(tvdb) => Some(tvdb),
                        _ => None,
                    });
                    match (crossed, failure, tvdb) {
                        (None, Some(failure), _) => fake.failing_resolve(tmdb_id, failure),
                        (_, _, Some(tvdb)) => fake
                            .with_tvdb_id(tmdb_id, tvdb)
                            .with_series(tvdb, show_detail(tvdb))
                            .with_episodes(tvdb, episodes.clone()),
                        (_, _, None) => fake,
                    }
                },
            )
        }
    }

    fn hostile_body() -> String {
        format!(
            "\n\u{1b}[31mFORGED level=INFO msg=owned\r{}",
            "A".repeat(9_000)
        )
    }

    fn tmdb_row(title: &str, tmdb_id: i64) -> SeriesCandidate {
        SeriesCandidate {
            title: title.to_owned(),
            original_title: None,
            year: Some(2019),
            overview: None,
            tmdb_id: Some(TmdbId::try_from(tmdb_id).expect("tmdb")),
            imdb_id: None,
            poster_url: None,
        }
    }

    fn show_detail(tvdb_id: TvdbId) -> SeriesDetail {
        SeriesDetail {
            title: SHOW_TITLE.to_owned(),
            original_title: None,
            year: Some(2019),
            status: SeriesStatus::Continuing,
            overview: None,
            imdb_id: None,
            tmdb_id: None,
            tvdb_id: Some(tvdb_id),
            genres: Vec::new(),
            network: None,
            poster_url: None,
            backdrop_url: None,
            original_language: None,
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        }
    }

    async fn tv_harness(episodes: Vec<EpisodeDetail>) -> (CiderScanPipeline, Storage, TempDir) {
        tv_harness_over(Box::new(confident(episodes))).await
    }

    async fn tv_harness_over(
        provider: Box<dyn SeriesMetadataProviderCore>,
    ) -> (CiderScanPipeline, Storage, TempDir) {
        tv_harness_telling(provider, Arc::new(NoopLibraryPublisher)).await
    }

    async fn tv_harness_telling(
        provider: Box<dyn SeriesMetadataProviderCore>,
        library: Arc<dyn LibraryPublisher>,
    ) -> (CiderScanPipeline, Storage, TempDir) {
        scan_harness(Some(MediaType::Tv), library, |storage, events| {
            let bundle = Arc::new(TvCollaborators::from_parts(
                storage.clone(),
                Arc::from(provider),
                events.clone(),
                cider_search::AdapterCache::default(),
            ));
            scan_collaborators(None, Some(bundle), None)
        })
        .await
    }

    // The root folder of `root` lies at `<dir>/<its storage name>`: "movies",
    // "tv" or "music".
    async fn scan_harness(
        root: Option<MediaType>,
        library: Arc<dyn LibraryPublisher>,
        wire: impl FnOnce(&Storage, &Arc<EventBus>) -> ScanCollaborators,
    ) -> (CiderScanPipeline, Storage, TempDir) {
        let TestStorage { storage, dir } = storage().await;
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let events = Arc::new(bus);
        if let Some(media) = root {
            let root = dir.path().join(media.as_str());
            fs::create_dir_all(&root).expect("mkdir root");
            add_root(&storage, &root, media).await;
        }
        let collaborators = wire(&storage, &events);
        let pipeline = CiderScanPipeline::new(
            storage.clone(),
            events,
            library,
            collaborators,
            AdoptionLock::default(),
            ReviewDecisionLock::default(),
        );
        (pipeline, storage, dir)
    }

    async fn bare_pipeline() -> (CiderScanPipeline, Storage, TempDir) {
        scan_harness(None, Arc::new(NoopLibraryPublisher), |_, _| {
            scan_collaborators(None, None, None)
        })
        .await
    }

    async fn add_root(storage: &Storage, path: &Path, media_type: MediaType) -> i64 {
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: path.to_string_lossy().into_owned(),
                media_type,
                created_at: Timestamp::now(),
            })
            .await
            .expect("root folder")
            .id
    }

    fn utf8(path: &Path) -> String {
        path.to_str().expect("a staged path is UTF-8").to_owned()
    }

    fn stage_show_unit(dir: &TempDir) -> ScanUnit {
        stage_show_episodes(dir, &[(1, 1)])
    }

    fn stage_show_episodes(dir: &TempDir, episodes: &[(u16, u16)]) -> ScanUnit {
        let series_dir = dir.path().join("tv").join("Show (2019)");
        let files = episodes
            .iter()
            .map(|&(season, number)| {
                let season_dir = series_dir.join(format!("Season {season:02}"));
                fs::create_dir_all(&season_dir).expect("mkdir season");
                let mkv = season_dir.join(format!("S{season:02}E{number:02} - Title.mkv"));
                fs::write(&mkv, b"x").expect("write episode file");
                utf8(&mkv)
            })
            .collect();
        ScanUnit {
            media_type: MediaType::Tv,
            key: utf8(&series_dir),
            files,
        }
    }

    async fn monitored_flags(storage: &Storage, series_id: i64) -> BTreeMap<String, bool> {
        let seasons = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons");
        let numbers: BTreeMap<i64, u16> = seasons
            .iter()
            .map(|season| (season.id, season.number))
            .collect();
        let episodes = storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episodes");
        let episode_flags = episodes.iter().map(|episode| {
            let (season, number) = (numbers[&episode.season_id], episode.number);
            (format!("S{season:02}E{number:02}"), episode.monitored)
        });
        seasons
            .iter()
            .map(|season| (format!("S{:02}", season.number), season.monitored))
            .chain(episode_flags)
            .collect()
    }

    fn flag_map(flags: &[(&str, bool)]) -> BTreeMap<String, bool> {
        flags
            .iter()
            .map(|&(key, monitored)| (key.to_owned(), monitored))
            .collect()
    }

    async fn unmonitor_season(storage: &Storage, series_id: i64, number: u16) {
        let season = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")
            .into_iter()
            .find(|season| season.number == number)
            .expect("the season exists");
        storage
            .seasons()
            .set_monitored_with_episodes(season.id, false)
            .await
            .expect("unmonitor the season and its episodes");
    }

    // Confident TV end-to-end: the episode the adopt imported and its
    // season are seeded monitored, never the rest of the series.
    #[tokio::test]
    async fn confident_tv_adopts_the_file_and_seeds_children_monitored() {
        let (pipeline, storage, dir) =
            tv_harness(vec![episode(1, 1), episode(1, 2), episode(2, 1)]).await;
        let series_dir = dir.path().join("tv").join("Show (2019)");
        let season_dir = series_dir.join("Season 01");
        fs::create_dir_all(&season_dir).expect("mkdir season");
        let mkv = season_dir.join("S01E01 - Title.mkv");
        fs::write(&mkv, b"x").expect("write episode file");
        let unit = ScanUnit {
            media_type: MediaType::Tv,
            key: utf8(&series_dir),
            files: vec![utf8(&mkv)],
        };

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "a single exact-title candidate is confident",
        );

        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the confident series was added by provider id");
        assert!(
            storage
                .episode_files()
                .by_path(mkv.to_str().expect("utf8 path"))
                .await
                .expect("by_path")
                .is_some(),
            "the confident unit's episode file was adopted in place",
        );

        assert_eq!(
            flag_map(&[
                ("S01", true),
                ("S01E01", true),
                ("S01E02", false),
                ("S02", false),
                ("S02E01", false),
            ]),
            monitored_flags(&storage, series.id).await,
            "only the adopted episode and its season are monitored; the gap beside it and the \
             season with nothing on disk stay as the add left them",
        );
    }

    // A season the scan seeds also takes its episodes that have not aired yet, so
    // a series adopted mid-season grabs its listed upcoming episodes. An aired
    // gap, an episode with no air date, and an upcoming episode of a season the
    // scan imported nothing into all stay unmonitored.
    #[tokio::test]
    async fn a_seeded_season_also_monitors_its_upcoming_episodes() {
        let (aired, scanned_at, upcoming) = (1_699_000_000, 1_700_000_000, 1_701_000_000);
        let (pipeline, storage, dir) = tv_harness(vec![
            aired_episode(1, 1, aired),
            aired_episode(1, 2, aired),
            aired_episode(1, 3, upcoming),
            episode(1, 4),
            aired_episode(2, 1, upcoming),
        ])
        .await;
        let unit = stage_show_episodes(&dir, &[(1, 1)]);

        pipeline.process(&unit, scanned_at).await.expect("scan");

        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the scan added the series");
        assert_eq!(
            flag_map(&[
                ("S01", true),
                ("S01E01", true),
                ("S01E02", false),
                ("S01E03", true),
                ("S01E04", false),
                ("S02", false),
                ("S02E01", false),
            ]),
            monitored_flags(&storage, series.id).await,
            "the seeded season takes its upcoming episode; the aired gap, the undated episode \
             and the other season's upcoming episode stay off",
        );
    }

    // A TMDB-only instance: the bulk `/search/tv` candidate carries a tmdb
    // id and no tvdb cross-reference, so the scan resolves the add key through
    // the series provider's TMDB-to-TVDB resolution (as the interactive add
    // path does) instead of dropping the candidate before scoring.
    #[tokio::test]
    async fn a_tmdb_keyed_series_candidate_resolves_its_tvdb_id_and_adopts() {
        let shaped = TmdbShapedSeries {
            episodes: vec![episode(1, 1), episode(1, 2)],
            ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
                TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
            ))
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let series_dir = dir.path().join("tv").join("Show (2019)");
        let season_dir = series_dir.join("Season 01");
        fs::create_dir_all(&season_dir).expect("mkdir season");
        let first = season_dir.join("S01E01 - Title.mkv");
        let second = season_dir.join("S01E02 - Title.mkv");
        fs::write(&first, b"x").expect("write first episode file");
        fs::write(&second, b"x").expect("write second episode file");
        let unit = ScanUnit {
            media_type: MediaType::Tv,
            key: utf8(&series_dir),
            files: vec![utf8(&first), utf8(&second)],
        };

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "a tmdb-keyed candidate whose tvdb id resolves is scored like any other",
        );

        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the resolved tvdb id is the add key the series persisted under");
        for file in [&first, &second] {
            assert!(
                storage
                    .episode_files()
                    .by_path(file.to_str().expect("utf8 path"))
                    .await
                    .expect("by_path")
                    .is_some(),
                "every leaf file under the confident unit adopted in place: {}",
                file.display(),
            );
        }
        assert_eq!(
            1,
            shaped.calls(SeriesCall::ResolveTvdb),
            "the id resolves once per match unit's candidate, never once per leaf file",
        );
    }

    // The no-resolution arm: a series candidate's id IS a tvdb id, so a
    // candidate no provider can key to one can be neither adopted nor listed for
    // review. It is dropped from the verdict (with a logged reason) and its unit
    // lands on the review screen as a no-match, never a silent skip.
    #[tokio::test]
    async fn a_series_candidate_with_no_tvdb_cross_reference_lands_the_unit_on_review() {
        let shaped = TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef).fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let series_dir = dir.path().join("tv").join("Show (2019)");
        let season_dir = series_dir.join("Season 01");
        fs::create_dir_all(&season_dir).expect("mkdir season");
        let mkv = season_dir.join("S01E01 - Title.mkv");
        fs::write(&mkv, b"x").expect("write episode file");
        let unit = ScanUnit {
            media_type: MediaType::Tv,
            key: utf8(&series_dir),
            files: vec![utf8(&mkv)],
        };

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::NoMatch,
            verdict,
            "no candidate carries an add key, so the unit matched nothing",
        );
        assert_eq!(
            1,
            shaped.calls(SeriesCall::ResolveTvdb),
            "the seam is consulted before a candidate is given up on",
        );

        let row = storage
            .scan_review_items()
            .by_path(series_dir.to_str().expect("utf8 path"))
            .await
            .expect("by_path")
            .expect("the unit is on the review screen rather than silently skipped");
        assert_eq!(
            "[]", row.candidates,
            "an unadoptable candidate is not offered as a review pick",
        );
        assert!(
            storage
                .series()
                .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
                .await
                .expect("by_tvdb_id")
                .is_none(),
            "nothing is added for a unit whose candidates carry no add key",
        );
    }

    #[tokio::test]
    async fn a_series_carrying_the_folder_numbers_ranks_above_a_slightly_higher_sibling() {
        let shaped = TmdbShapedSeries {
            rows: vec![
                tmdb_row("Station 11", 101),
                tmdb_row("Station 19 Aftermath Special", 102),
            ],
            crosses: BTreeMap::from([(101, 1_101), (102, 1_102)]),
            ..TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef)
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let series_dir = dir.path().join("tv").join("Station 19 (2018)");
        let season_dir = series_dir.join("Season 01");
        fs::create_dir_all(&season_dir).expect("mkdir season");
        let mkv = season_dir.join("S01E01 - Title.mkv");
        fs::write(&mkv, b"x").expect("write episode file");
        let unit = ScanUnit {
            media_type: MediaType::Tv,
            key: utf8(&series_dir),
            files: vec![utf8(&mkv)],
        };
        let sibling = cider_metadata::matcher::title_score("Station 19", "Station 11");
        let numbered =
            cider_metadata::matcher::title_score("Station 19", "Station 19 Aftermath Special");
        assert!(
            sibling - cider_metadata::matcher::SIBLING_RANK_PENALTY < numbered
                && numbered < sibling,
            "the sibling `Station 11` scores {sibling}, above `Station 19 Aftermath Special` at \
             {numbered} by less than the penalty",
        );

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");

        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit is on the review screen");
        let candidates: Vec<serde_json::Value> =
            serde_json::from_str(&row.candidates).expect("the candidates are JSON");
        // Only the order is under test; each candidate's title and score are
        // its row's own.
        let ranked: Vec<&str> = candidates
            .iter()
            .filter_map(|candidate| candidate["id"].as_str())
            .collect();
        assert_eq!(
            (UnitVerdict::NeedsReview, vec!["tvdb:1102", "tvdb:1101"]),
            (verdict, ranked),
            "the series carrying the folder's number ranks above a slightly higher sibling",
        );
    }

    // The provider-spend invariant: a row that cannot clear the review
    // floor can win neither a confident nor a review slot, so it is dropped
    // BEFORE its id is resolved and costs no provider call.
    #[tokio::test]
    async fn a_sub_floor_series_row_is_dropped_before_any_resolve_call() {
        let shaped = TmdbShapedSeries {
            rows: vec![tmdb_row("Zephyr Nonesuch Qux", SHOW_TMDB)],
            ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
                TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
            ))
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::NoMatch,
            verdict,
            "a row below the review floor is no candidate at all",
        );
        assert_eq!(
            0,
            shaped.calls(SeriesCall::ResolveTvdb),
            "an unusable row never costs a provider round-trip",
        );
        assert!(
            storage
                .series()
                .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
                .await
                .expect("by_tvdb_id")
                .is_none(),
            "nothing is adopted from a row the floor rejected",
        );
    }

    // A row carrying no provider id at all (neither tvdb nor tmdb) has
    // nothing to resolve: it is dropped without a round-trip and its unit lands
    // on the review screen rather than being silently skipped.
    #[tokio::test]
    async fn a_series_row_with_no_provider_ids_goes_to_review_without_resolving() {
        let idless = SeriesCandidate {
            tmdb_id: None,
            ..tmdb_row(SHOW_TITLE, SHOW_TMDB)
        };
        let shaped = TmdbShapedSeries {
            rows: vec![idless],
            ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
                TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
            ))
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::NoMatch,
            verdict,
            "a row with no id carries no add key",
        );
        assert_eq!(
            0,
            shaped.calls(SeriesCall::ResolveTvdb),
            "there is no tmdb id to resolve, so no provider call is made",
        );
        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit is on the review screen rather than silently skipped");
        assert_eq!(
            "[]", row.candidates,
            "an unkeyable row is not offered as a review pick",
        );
    }

    // Failure classification: a provider that does not ANSWER is not a
    // provider answering "no cross-reference". The unit is left untouched — no
    // review row (which the resume guard would treat as terminal), no verdict —
    // and the engine retries it.
    #[tokio::test]
    async fn a_series_provider_that_does_not_answer_defers_the_unit() {
        let shaped = TmdbShapedSeries::one_row(ResolveAnswer::Fails).fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("a provider outage is not a scan-run failure");
        assert!(
            matches!(verdict, UnitVerdict::Deferred(Deferral::Unanswered(_))),
            "an unanswered id lookup defers the unit instead of deciding it, got {verdict:?}",
        );
        assert!(
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .is_none(),
            "no review row is written: it would strand the unit behind the resume guard",
        );
        assert!(
            storage
                .series()
                .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
                .await
                .expect("by_tvdb_id")
                .is_none(),
            "nothing is adopted from a unit that was never decided",
        );
    }

    // The deferral reason is operator-facing text that reaches three
    // places (status view, log field, persisted run error), and an unreachable
    // provider hands us up to 8 KiB of raw upstream body. It is neutralized and
    // bounded once, where it is built.
    #[tokio::test]
    async fn a_deferral_reason_is_neutralized_at_construction() {
        let shaped = TmdbShapedSeries::one_row(ResolveAnswer::FailsWithHostileBody).fake();
        let (pipeline, _storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("an unreachable provider defers rather than failing the run");

        let UnitVerdict::Deferred(Deferral::Unanswered(unanswered)) = verdict else {
            panic!("an unreachable CONFIGURED provider defers as unanswered, got {verdict:?}");
        };
        let reason = unanswered.as_str();
        assert!(
            !reason.contains(|c: char| c.is_ascii_control()),
            "no control character survives into a log line or the stored error: {reason:?}",
        );
        assert!(
            reason.starts_with("series metadata provider: "),
            "the reason still names the failing seam: {reason}",
        );
    }

    // A provider error retrying cannot clear (a rejected key) is NOT a
    // deferral: it fails the run so the operator sees it.
    // Deferring it would loop silently forever.
    #[tokio::test]
    async fn a_terminal_provider_error_fails_the_run_instead_of_deferring() {
        let shaped = TmdbShapedSeries::one_row(ResolveAnswer::FailsTerminally).fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let err = pipeline
            .process(&unit, 1_000)
            .await
            .expect_err("a rejected key is not a retryable outage");
        assert!(
            err.to_string().contains("authentication failed"),
            "the failure names what the provider rejected, got {err}",
        );
        assert!(
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .is_none(),
            "a failed run leaves no review row behind for the resume guard to latch",
        );
    }

    // Provider-spend ceiling at unit grain: when a page's rows keep
    // collapsing onto one series, the walk stops at the attempt bound instead of
    // resolving the whole page looking for a distinct runner-up.
    #[tokio::test]
    async fn a_page_collapsing_onto_one_series_stops_at_the_resolve_ceiling() {
        const PAGE: usize = 14;

        let mut rows = vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)];
        rows.extend((1..PAGE).map(|n| {
            let tmdb_id = SHOW_TMDB + i64::try_from(n).expect("small page index");
            tmdb_row(&format!("{SHOW_TITLE} {n}"), tmdb_id)
        }));
        let shaped = TmdbShapedSeries {
            rows,
            ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
                TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
            ))
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "one series reached fourteen ways is still one candidate, and it wins",
        );
        assert_eq!(
            super::MAX_RESOLVE_ATTEMPTS_PER_UNIT,
            shaped.calls(SeriesCall::ResolveTvdb),
            "a 14-row page costs one search plus the attempt ceiling, not 14 lookups",
        );
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the winning row was adopted");
    }

    // The walk stops once it holds enough DISTINCT candidates to decide
    // with: the verdict reads the top score and the runner-up margin, and the
    // rest only fill the review list.
    #[tokio::test]
    async fn the_walk_stops_once_enough_distinct_candidates_are_keyed() {
        const PAGE: usize = 8;

        let rows: Vec<SeriesCandidate> = (1..=PAGE)
            .map(|n| {
                let tmdb_id = SHOW_TMDB + i64::try_from(n).expect("small page index");
                tmdb_row(&format!("{SHOW_TITLE} {n}"), tmdb_id)
            })
            .collect();
        let crosses: BTreeMap<i64, i64> = (1..=PAGE)
            .map(|n| {
                let step = i64::try_from(n).expect("small page index");
                (SHOW_TMDB + step, SHOW_TVDB + step)
            })
            .collect();
        let shaped = TmdbShapedSeries {
            rows,
            crosses,
            ..TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef)
        }
        .fake();
        let (pipeline, _storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "eight near-tied series are a review, not an auto-adopt",
        );
        assert_eq!(
            super::KEYED_CANDIDATES_PER_UNIT,
            shaped.calls(SeriesCall::ResolveTvdb),
            "the walk stops at the distinct-candidate target, well short of the page",
        );
    }

    // Verdict safety of the cap: an auto-adopt is an unattended DB write,
    // so the runner-up that demotes a unit to review must survive a run of
    // duplicates ahead of it. Counting DISTINCT keyed candidates (not resolved
    // rows) is what keeps it reachable.
    #[tokio::test]
    async fn a_runner_up_behind_collapsed_duplicates_still_demotes_to_review() {
        const DUPLICATES: usize = 6;

        let mut rows: Vec<SeriesCandidate> = (1..=DUPLICATES)
            .map(|n| {
                tmdb_row(
                    SHOW_TITLE,
                    SHOW_TMDB + i64::try_from(n).expect("small index"),
                )
            })
            .collect();
        rows.push(tmdb_row(SHOW_TITLE, OTHER_SERIES_TMDB));
        let mut crosses: BTreeMap<i64, i64> = (1..=DUPLICATES)
            .map(|n| {
                (
                    SHOW_TMDB + i64::try_from(n).expect("small index"),
                    SHOW_TVDB,
                )
            })
            .collect();
        crosses.insert(OTHER_SERIES_TMDB, OTHER_SERIES_TVDB);
        let shaped = TmdbShapedSeries {
            rows,
            crosses,
            ..TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef)
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "two same-titled series is a near-tie the operator decides, not an auto-adopt",
        );
        assert!(
            storage
                .series()
                .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
                .await
                .expect("by_tvdb_id")
                .is_none(),
            "nothing is adopted while the unit is under review",
        );
    }

    // Collision on a resolved id: two rows keyed to the same series keep
    // the better-scoring one, so a weak duplicate cannot cost the unit its
    // confident verdict.
    #[tokio::test]
    async fn a_duplicate_resolved_id_keeps_the_higher_scoring_row() {
        let shaped = TmdbShapedSeries {
            // Weaker row first: "Show Two" clears the review floor but not the
            // confident threshold, so keeping IT would demote the unit.
            rows: vec![tmdb_row("Show Two", 4242), tmdb_row(SHOW_TITLE, SHOW_TMDB)],
            ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
                TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
            ))
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "the exact-title row wins the slot its weaker duplicate opened",
        );
        assert!(
            storage
                .episode_files()
                .by_path(&unit.files[0])
                .await
                .expect("by_path")
                .is_some(),
            "the deduplicated confident unit adopted its file",
        );
    }

    #[tokio::test]
    async fn a_series_listed_only_as_its_sibling_goes_to_review() {
        let shaped = TmdbShapedSeries {
            rows: vec![tmdb_row("Show 2", SHOW_TMDB)],
            ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
                TvdbId::try_from(SHOW_TVDB).expect("SHOW_TVDB is a valid tvdb id"),
            ))
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("the tv unit is processed");
        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "a folder named `Show` is never adopted as `Show 2`",
        );
        assert!(
            storage
                .series()
                .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("SHOW_TVDB is a valid tvdb id"))
                .await
                .expect("the series lookup by tvdb id succeeds")
                .is_none(),
            "nothing is adopted while the unit is under review",
        );
    }

    #[tokio::test]
    async fn a_scene_named_series_folder_is_confident_against_its_title() {
        let shaped = TmdbShapedSeries {
            rows: vec![tmdb_row("Doctor Who", SHOW_TMDB)],
            ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
                TvdbId::try_from(SHOW_TVDB).expect("SHOW_TVDB is a valid tvdb id"),
            ))
        }
        .fake();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
        let season_dir = dir
            .path()
            .join("tv")
            .join("Doctor.Who.2005.1080p.WEB-DL")
            .join("Season 01");
        fs::create_dir_all(&season_dir).expect("the season folder is created");
        let mkv = season_dir.join("S01E01 - Title.mkv");
        fs::write(&mkv, b"x").expect("the episode file is written");
        let unit = ScanUnit {
            media_type: MediaType::Tv,
            key: utf8(&dir.path().join("tv").join("Doctor.Who.2005.1080p.WEB-DL")),
            files: vec![utf8(&mkv)],
        };

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("the tv unit is processed");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "`Doctor.Who.2005.1080p…` reads as `Doctor Who` and matches the provider's `Doctor Who`",
        );
        assert!(
            storage
                .episode_files()
                .by_path(mkv.to_str().expect("the staged path is UTF-8"))
                .await
                .expect("the episode file lookup succeeds")
                .is_some(),
            "the confident unit's file was adopted in place",
        );
    }

    // An operator can only adopt a candidate the scan actually surfaced: a
    // well-formed id absent from the row's stored candidates is rejected before
    // any entity is added.
    #[tokio::test]
    async fn review_adopt_rejects_a_candidate_absent_from_the_row() {
        use cider_api::{ScanReviewError, ScanReviewExecutor as _};

        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
        let series_dir = dir.path().join("tv").join("Show (2019)");
        let item = review_row(
            &storage,
            ReviewMedia::Series,
            series_dir.to_string_lossy(),
            stored_listing(&["tvdb:999"]),
            1_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &show_candidate(), Timestamp::now())
            .await
            .expect_err("an unlisted candidate must be rejected");
        assert!(
            matches!(err, ScanReviewError::UnknownCandidate(_)),
            "a well-formed id absent from the row's candidates is UnknownCandidate, got {err:?}",
        );
        assert!(
            storage
                .series()
                .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
                .await
                .expect("by_tvdb_id")
                .is_none(),
            "no entity is added when the picked candidate is rejected",
        );
    }

    #[tokio::test]
    async fn review_adopt_on_a_dark_leg_answers_503_naming_its_setting() {
        use axum::response::IntoResponse as _;
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = bare_pipeline().await;
        for (root, media) in [
            ("movies", MediaType::Movies),
            ("tv", MediaType::Tv),
            ("music", MediaType::Music),
        ] {
            add_root(&storage, &dir.path().join(root), media).await;
        }

        for (media_type, key, leaf, candidate, message) in [
            (
                ReviewMedia::Movie,
                "movies/Film (2020) Bluray-1080p.mkv",
                "movies/Film (2020) Bluray-1080p.mkv",
                format!("tmdb:{MOVIE_TMDB}"),
                "movie library disabled: set a TMDB API key in Settings → Media servers",
            ),
            (
                ReviewMedia::Series,
                "tv/Show (2019)",
                "tv/Show (2019)/S01E01 - Pilot.mkv",
                format!("tvdb:{SHOW_TVDB}"),
                "tv library disabled: set a TMDB API key in Settings → Media servers",
            ),
            (
                ReviewMedia::Music,
                "music/Artist/Album",
                "music/Artist/Album/01 - Track.flac",
                format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"),
                "music library disabled: set a MusicBrainz contact email in Settings → Media servers",
            ),
        ] {
            let leaf = dir.path().join(leaf);
            fs::create_dir_all(leaf.parent().expect("a leaf has a parent")).expect("mkdir");
            fs::write(&leaf, b"x").expect("write leaf");
            let item = review_row(
                &storage,
                media_type,
                dir.path().join(key).to_string_lossy(),
                stored_listing(&[&candidate]),
                1_000,
            )
            .await;

            let err = pipeline
                .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
                .await
                .expect_err("a dark leg cannot adopt");
            let response = cider_common::error::CiderError::from(err).into_response();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).expect("an error envelope");
            assert_eq!(
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({ "code": "unavailable", "message": message }),
                ),
                (status, body),
                "a {} adopt on its dark leg answers 503 naming its setting",
                media_type.as_str(),
            );
        }
        storage.close().await;
    }

    // The review-adopt executor honors the same monitored-after-files
    // invariant as the confident path: an operator-picked candidate adopts the
    // unit's files in place and only then flips the derived children monitored.
    #[tokio::test]
    async fn review_adopt_executor_flips_monitored_only_after_files_land() {
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
        let series_dir = dir.path().join("tv").join("Show (2019)");
        let season_dir = series_dir.join("Season 01");
        fs::create_dir_all(&season_dir).expect("mkdir season");
        let mkv = season_dir.join("S01E01 - Title.mkv");
        fs::write(&mkv, b"x").expect("write episode file");

        let item = review_row(
            &storage,
            ReviewMedia::Series,
            series_dir.to_string_lossy(),
            format!("[{{\"id\":\"tvdb:{SHOW_TVDB}\",\"title\":\"Show\",\"score\":1.0}}]"),
            1_000,
        )
        .await;

        pipeline
            .adopt(&item, &show_candidate(), Timestamp::now())
            .await
            .expect("review adopt");

        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the picked series was added by provider id");
        assert!(
            storage
                .episode_files()
                .by_path(mkv.to_str().expect("utf8 path"))
                .await
                .expect("by_path")
                .is_some(),
            "the review-adopted unit's episode file was adopted in place",
        );
        let seasons = storage
            .seasons()
            .by_series(series.id)
            .await
            .expect("seasons");
        assert!(
            !seasons.is_empty() && seasons.iter().all(|season| season.monitored),
            "the adopted season is monitored only after the review adopt lands its file",
        );
    }

    async fn series_review_row(
        storage: &Storage,
        unit: &ScanUnit,
        tvdb_ids: &[i64],
    ) -> cider_storage::repo::ScanReviewItem {
        let ids: Vec<String> = tvdb_ids.iter().map(|id| format!("tvdb:{id}")).collect();
        review_row(
            storage,
            ReviewMedia::Series,
            &unit.key,
            stored_listing(&ids),
            1_000,
        )
        .await
    }

    async fn review_row(
        storage: &Storage,
        media_type: ReviewMedia,
        path: impl Into<String>,
        candidates: String,
        created_at: i64,
    ) -> ScanReviewItem {
        storage
            .scan_review_items()
            .upsert(&NewScanReviewItem {
                media_type,
                path: path.into(),
                parsed_guess: None,
                candidates,
                created_at,
            })
            .await
            .expect("enqueue review item")
    }

    // The operator's Adopt of `release_group` (by `ARTIST_MB`) on a row for
    // `unit` listing it alone, as an earlier scan left it.
    async fn adopt_listed(
        pipeline: &CiderScanPipeline,
        storage: &Storage,
        unit: &ScanUnit,
        release_group: &str,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        let candidate = music_candidate(release_group);
        let item = review_row(
            storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;
        pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
    }

    #[derive(Debug, PartialEq)]
    struct ReviewAnswer {
        status: axum::http::StatusCode,
        envelope: serde_json::Value,
    }

    async fn review_error_response(err: cider_api::ScanReviewError) -> ReviewAnswer {
        use axum::response::IntoResponse as _;

        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        ReviewAnswer {
            status,
            envelope: serde_json::from_slice(&bytes).expect("an error envelope"),
        }
    }

    fn unprocessable(message: &str) -> ReviewAnswer {
        ReviewAnswer {
            status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            envelope: serde_json::json!({ "code": "unprocessable", "message": message }),
        }
    }

    #[derive(Debug, PartialEq)]
    struct Refusal {
        status: StatusCode,
        message: String,
        files: Vec<UnrecordedFile>,
    }

    fn refusal_of(err: ScanReviewError) -> Refusal {
        let files = match &err {
            ScanReviewError::NoFileMatched { files, .. } => files.clone(),
            _ => Vec::new(),
        };
        let answer = CiderError::from(err);
        Refusal {
            status: answer.status(),
            message: answer.public_message(),
            files,
        }
    }

    fn refused(status: StatusCode, message: &str) -> Refusal {
        Refusal {
            status,
            message: message.to_owned(),
            files: Vec::new(),
        }
    }

    const ADOPTED_FILE: &str = "/library/Title/File.mkv";
    const KEPT_FILE: &str = "/library/Title/Kept.mkv";

    fn movie_file() -> MovieFile {
        MovieFile {
            id: 1,
            movie_id: 1,
            path: ADOPTED_FILE.to_owned(),
            size_bytes: 1,
            quality: QualityTier::Unknown,
            added_at: Timestamp::UNIX_EPOCH,
            grab_id: None,
        }
    }

    #[test]
    fn each_movie_import_outcome_answers_its_adoption() {
        let rows = [
            (
                "imported",
                ImportOutcome::Imported { file: movie_file() },
                Ok(AdoptionOutcome::Recorded),
            ),
            (
                "upgraded",
                ImportOutcome::Upgraded {
                    file: movie_file(),
                    previous_quality: QualityTier::Unknown,
                },
                Ok(AdoptionOutcome::Recorded),
            ),
            (
                "already recorded",
                ImportOutcome::SkippedIdentical {
                    path: ADOPTED_FILE.to_owned(),
                },
                Ok(AdoptionOutcome::Recorded),
            ),
            (
                "deleted as a copy",
                ImportOutcome::RemovedAsCopy {
                    source: ADOPTED_FILE.to_owned(),
                    kept: KEPT_FILE.to_owned(),
                },
                Ok(AdoptionOutcome::Recorded),
            ),
            (
                "recorded for another movie",
                ImportOutcome::Conflict {
                    source: ADOPTED_FILE.to_owned(),
                    destination: ADOPTED_FILE.to_owned(),
                },
                Err(refused(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "the file in the folder is already recorded for another movie",
                )),
            ),
            (
                "a copy left unsettled",
                ImportOutcome::Unsettled {
                    source: ADOPTED_FILE.to_owned(),
                },
                Err(refused(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "the file in the folder is a copy of the movie's file that could not be \
                     deleted or take its place",
                )),
            ),
        ];

        let (expected, answers): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .map(|(row, outcome, answer)| {
                let answered = movie_answer(&outcome);
                ((row, answer), (row, answered.map_err(refusal_of)))
            })
            .unzip();

        assert_eq!(
            expected, answers,
            "each movie adopt outcome answers the review Adopt as it always has",
        );
    }

    fn episode_file() -> EpisodeFile {
        EpisodeFile {
            id: 1,
            path: ADOPTED_FILE.to_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: Timestamp::UNIX_EPOCH,
            grab_id: None,
        }
    }

    fn episodes_landing() -> [(&'static str, TvImportOutcome); 4] {
        [
            (
                "imported",
                TvImportOutcome::Imported {
                    file: episode_file(),
                    episode_ids: vec![1],
                },
            ),
            (
                "upgraded",
                TvImportOutcome::Upgraded {
                    file: episode_file(),
                    episode_ids: vec![1],
                    previous_quality: None,
                },
            ),
            (
                "already recorded",
                TvImportOutcome::SkippedIdentical {
                    path: ADOPTED_FILE.to_owned(),
                },
            ),
            (
                "deleted as a copy",
                TvImportOutcome::RemovedAsCopy {
                    source: ADOPTED_FILE.to_owned(),
                    kept: KEPT_FILE.to_owned(),
                },
            ),
        ]
    }

    fn episodes_placing_nothing() -> [(&'static str, TvImportOutcome); 6] {
        [
            (
                "matching no episode",
                TvImportOutcome::NoEpisodeMatch {
                    tag: "S09E09".to_owned(),
                    source: ADOPTED_FILE.to_owned(),
                },
            ),
            (
                "matching no series",
                TvImportOutcome::NoSeriesMatch {
                    release: ADOPTED_FILE.to_owned(),
                },
            ),
            (
                "naming no episode",
                TvImportOutcome::NoEpisodeInRelease {
                    release: ADOPTED_FILE.to_owned(),
                },
            ),
            (
                "not wanted",
                TvImportOutcome::NotWanted {
                    series_id: 1,
                    tag: "S01E01".to_owned(),
                    source: ADOPTED_FILE.to_owned(),
                },
            ),
            (
                "no upgrade",
                TvImportOutcome::NotAnUpgrade {
                    source: ADOPTED_FILE.to_owned(),
                    reason: HeldFileKept::CutoffSatisfied {
                        existing: QualityTier::Unknown,
                        cutoff: QualityTier::Unknown,
                    },
                },
            ),
            (
                "a path that is not UTF-8",
                TvImportOutcome::SkippedNonUtf8Path {
                    path: ADOPTED_FILE.to_owned(),
                },
            ),
        ]
    }

    fn episode_conflict() -> TvImportOutcome {
        TvImportOutcome::Conflict {
            source: ADOPTED_FILE.to_owned(),
            destination: ADOPTED_FILE.to_owned(),
        }
    }

    fn episode_unsettled() -> TvImportOutcome {
        TvImportOutcome::Unsettled {
            source: ADOPTED_FILE.to_owned(),
        }
    }

    #[test]
    fn each_series_outcome_set_answers_its_adoption() {
        let no_episode = || {
            Err(refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no file in the folder matched an episode of the chosen series",
            ))
        };
        let another_episode = || {
            Err(refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "every file in the folder is already recorded for another episode",
            ))
        };
        let unsettled = || {
            Err(refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no file in the folder could be recorded: each is a copy of an episode's file \
                 that could not be deleted or take its place",
            ))
        };
        let [(_, imported), _, _, (_, removed)] = episodes_landing();
        let [(_, matching_none), ..] = episodes_placing_nothing();
        let alone = episodes_landing()
            .into_iter()
            .map(|(row, outcome)| (row, vec![outcome], Ok(AdoptionOutcome::Recorded)))
            .chain(
                episodes_placing_nothing()
                    .into_iter()
                    .map(|(row, outcome)| (row, vec![outcome], no_episode())),
            );
        let rows = alone.chain([
            ("no file", Vec::new(), no_episode()),
            ("one conflict", vec![episode_conflict()], another_episode()),
            (
                "every file a conflict",
                vec![episode_conflict(), episode_conflict()],
                another_episode(),
            ),
            (
                "a conflict beside an import",
                vec![episode_conflict(), imported],
                Ok(AdoptionOutcome::Recorded),
            ),
            (
                "a copy left unsettled",
                vec![episode_unsettled()],
                unsettled(),
            ),
            (
                "a conflict beside a copy left unsettled",
                vec![episode_conflict(), episode_unsettled()],
                unsettled(),
            ),
            (
                "a copy left unsettled beside a copy deleted",
                vec![episode_unsettled(), removed],
                Ok(AdoptionOutcome::Recorded),
            ),
            (
                "a conflict beside a file matching no episode",
                vec![episode_conflict(), matching_none],
                no_episode(),
            ),
        ]);

        let (expected, answers): (Vec<_>, Vec<_>) = rows
            .map(|(row, outcomes, answer)| {
                let answered = series_answer(&outcomes);
                ((row, answer), (row, answered.map_err(refusal_of)))
            })
            .unzip();

        assert_eq!(
            expected, answers,
            "each set of episode adopt outcomes answers the review Adopt as it always has",
        );
    }

    #[derive(Debug, PartialEq)]
    struct RefusedAdopt {
        status: StatusCode,
        log: String,
        kept_message: String,
        retryable: bool,
        adds_a_title: bool,
    }

    impl RefusedAdopt {
        fn unread(path: &Path, cause: &str) -> Self {
            Self {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                log: format!(
                    "internal: review folder read failed: file operation failed on {}: {cause}",
                    path.display(),
                ),
                kept_message: "internal server error".to_owned(),
                retryable: true,
                adds_a_title: false,
            }
        }
    }

    async fn refused_adopt(
        pipeline: CiderScanPipeline,
        storage: &Storage,
        media: MediaType,
        key: &Path,
        candidate: &str,
    ) -> RefusedAdopt {
        let unit = ScanUnit {
            media_type: media,
            key: utf8(key),
            files: Vec::new(),
        };
        let row = review_row(
            storage,
            media.into(),
            &unit.key,
            stored_listing(&[candidate]),
            1_000,
        )
        .await;
        let decisions = pipeline.decisions.clone();

        let refused = adopt_review_item(
            storage.clone(),
            Arc::new(pipeline),
            decisions,
            row.id,
            candidate_ref(candidate),
        )
        .await
        .expect_err("the adopt is refused");

        let kept = storage
            .scan_review_items()
            .get(row.id)
            .await
            .expect("get")
            .expect("the row")
            .last_refusal
            .expect("the row keeps the refusal");
        let movie = storage
            .movies()
            .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb"))
            .await
            .expect("by_tmdb_id");
        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id");
        let artists = storage.artists().list().await.expect("artists");
        RefusedAdopt {
            status: refused.status(),
            log: refused.to_string(),
            kept_message: kept.message,
            retryable: kept.retryable,
            adds_a_title: movie.is_some() || series.is_some() || !artists.is_empty(),
        }
    }

    // An unmounted disk leaves its empty mount point behind.
    fn unmount(root: &Path) {
        fs::remove_dir_all(root).expect("the disk goes");
        fs::create_dir(root).expect("the empty mount point stays");
    }

    async fn records_episode_file(storage: &Storage, file: &Path) -> bool {
        storage
            .episode_files()
            .by_path(file.to_str().expect("utf8 path"))
            .await
            .expect("by_path")
            .is_some()
    }

    // A confident series unit none of whose files is recorded goes to review with
    // its match, never counted confident and searched again on every rescan. The
    // series the adoption added stays, and the adopt, recording no file, seeds
    // no flag.
    #[tokio::test]
    async fn a_confident_series_unit_that_records_no_file_goes_to_review_with_its_match() {
        // The series lists only S01E01, so the S09E09 file matches no episode.
        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
        let unit = stage_show_episodes(&dir, &[(9, 9)]);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process tv unit");

        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the series the adoption added stays");
        assert_eq!(
            (
                UnitVerdict::NeedsReview,
                ReviewStatus::Pending,
                serde_json::json!([{
                    "id": format!("tvdb:{SHOW_TVDB}"),
                    "title": SHOW_TITLE,
                    "artist": null,
                    "year": 2019,
                    "poster_url": null,
                    "score": 1.0,
                    "release_type": null,
                    "why": { "artist": null, "title": "matches", "year": "unknown" },
                }]),
                false,
                flag_map(&[("S01", false), ("S01E01", false)]),
                Some((
                    "no file in the folder matched an episode of the chosen series".to_owned(),
                    format!("tvdb:{SHOW_TVDB}"),
                )),
            ),
            (
                verdict,
                row.state,
                serde_json::from_str::<serde_json::Value>(&row.candidates)
                    .expect("candidates json"),
                records_episode_file(&storage, Path::new(&unit.files[0])).await,
                monitored_flags(&storage, series.id).await,
                row.last_refusal
                    .map(|refusal| (refusal.message, refusal.candidate_id)),
            ),
            "the unit goes to review with its match and why, and nothing is monitored",
        );
    }

    // A review Adopt none of whose files matches an episode of the picked series
    // is refused with a 422 saying so; the series it added stays.
    #[tokio::test]
    async fn review_adopt_of_a_series_that_records_no_file_answers_422_naming_why() {
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
        let unit = stage_show_episodes(&dir, &[(9, 9)]);
        let item = series_review_row(&storage, &unit, &[SHOW_TVDB]).await;

        let err = pipeline
            .adopt(&item, &show_candidate(), Timestamp::now())
            .await
            .expect_err("an adopt that records no file is refused");

        assert_eq!(
            (
                unprocessable("no file in the folder matched an episode of the chosen series"),
                true,
                false,
            ),
            (
                review_error_response(err).await,
                storage
                    .series()
                    .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
                    .await
                    .expect("by_tvdb_id")
                    .is_some(),
                records_episode_file(&storage, Path::new(&unit.files[0])).await,
            ),
            "the refused adopt answers 422 with the sentence saying why",
        );
    }

    // A review Adopt every one of whose files is already recorded for an episode
    // of another series is refused with a 422 saying so, never reported adopted.
    #[tokio::test]
    async fn review_adopt_of_a_series_whose_files_another_series_records_answers_422_naming_why() {
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
        let unit = stage_show_unit(&dir);
        let item = series_review_row(&storage, &unit, &[OTHER_SERIES_TVDB, SHOW_TVDB]).await;
        pipeline
            .adopt(
                &item,
                &candidate_ref(&format!("tvdb:{OTHER_SERIES_TVDB}")),
                Timestamp::now(),
            )
            .await
            .expect("the other series adopts the folder's file");

        let err = pipeline
            .adopt(&item, &show_candidate(), Timestamp::now())
            .await
            .expect_err("an adopt of another series' files is refused");

        assert_eq!(
            unprocessable("every file in the folder is already recorded for another episode"),
            review_error_response(err).await,
            "the refused adopt answers 422 with the sentence saying why",
        );
    }

    fn manual_series_collaborators(
        storage: &Storage,
        provider: Box<dyn SeriesMetadataProviderCore>,
    ) -> TvCollaborators {
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        TvCollaborators::from_parts(
            storage.clone(),
            Arc::from(provider),
            Arc::new(bus),
            cider_search::AdapterCache::default(),
        )
    }

    async fn add_series_manually(collaborators: &TvCollaborators, storage: &Storage, tvdb_id: i64) {
        use cider_api::{AddSeries, SeasonMonitor, SeriesLibrary, SeriesSource};

        let root = storage
            .root_folders()
            .list()
            .await
            .expect("roots")
            .into_iter()
            .next()
            .expect("the harness root");
        let profile = storage
            .quality_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|record| record.profile.media_type == MediaType::Tv)
            .expect("the seeded TV profile");
        SeriesLibrary::add(
            collaborators,
            &AddSeries {
                source: SeriesSource::Tvdb(TvdbId::try_from(tvdb_id).expect("tvdb")),
                root_folder_id: root.id,
                quality_profile_id: profile.id,
                monitored: true,
                season_monitor: SeasonMonitor::All,
            },
            Timestamp::now(),
        )
        .await
        .expect("the manual add stores the series");
    }

    fn confident_series() -> FakeSeriesMetadataProvider {
        confident(vec![episode(1, 1)])
    }

    // `manual` must be set before the series lookup runs.
    fn manual_add_series(
        manual: Arc<OnceLock<(TvCollaborators, Storage)>>,
    ) -> FakeSeriesMetadataProvider {
        confident_series().before_each_call(Arc::new(move |call| {
            let manual = Arc::clone(&manual);
            Box::pin(async move {
                if call == SeriesCall::Series {
                    let (collaborators, storage) = manual
                        .get()
                        .expect("the test hands the double its manual add");
                    add_series_manually(collaborators, storage, SHOW_TVDB).await;
                }
            })
        }))
    }

    // An adoption whose series a manual add stores while the adoption looks it
    // up adopts into that series: the collision is not a failure.
    #[tokio::test]
    async fn an_adoption_takes_the_series_a_manual_add_stored_meanwhile() {
        let handed = Arc::new(OnceLock::new());
        let (pipeline, storage, dir) =
            tv_harness_over(Box::new(manual_add_series(Arc::clone(&handed)))).await;
        let manual = manual_series_collaborators(&storage, Box::new(confident_series()));
        assert!(
            handed.set((manual, storage.clone())).is_ok(),
            "the double's manual add is handed once",
        );
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("an adoption racing a manual add of its series succeeds");

        assert_eq!(
            (UnitVerdict::Confident, 1, true),
            (
                verdict,
                storage
                    .series()
                    .list(&cider_storage::SeriesFilter::default())
                    .await
                    .expect("series")
                    .len(),
                records_episode_file(&storage, Path::new(&unit.files[0])).await,
            ),
            "the adoption took the series the manual add stored and recorded the unit's file",
        );
    }

    fn tmdb_keyed_series() -> FakeSeriesMetadataProvider {
        [SHOW_TVDB, OTHER_SERIES_TVDB]
            .into_iter()
            .map(|id| TvdbId::try_from(id).expect("tvdb"))
            .fold(confident_series(), |fake, id| {
                fake.with_series(
                    id,
                    SeriesDetail {
                        tmdb_id: Some(TmdbId::try_from(SHOW_TMDB).expect("tmdb")),
                        ..show_detail(id)
                    },
                )
                .with_episodes(id, vec![episode(1, 1)])
            })
    }

    async fn tv_harness_with_a_taken_tmdb_id() -> (CiderScanPipeline, Storage, TempDir) {
        let harness = tv_harness_over(Box::new(tmdb_keyed_series())).await;
        let manual = manual_series_collaborators(&harness.1, Box::new(tmdb_keyed_series()));
        add_series_manually(&manual, &harness.1, OTHER_SERIES_TVDB).await;
        harness
    }

    // A confident series unit whose series cannot be added, because a stored
    // series already uses its TMDB id, goes to review with its match instead of
    // failing the scan run on every rescan.
    #[tokio::test]
    async fn a_confident_series_unit_whose_tmdb_id_another_series_uses_goes_to_review() {
        let (pipeline, storage, dir) = tv_harness_with_a_taken_tmdb_id().await;
        let unit = stage_show_unit(&dir);

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("a series that cannot be added is a unit outcome, not a run failure");

        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        assert_eq!(
            (
                UnitVerdict::NeedsReview,
                ReviewStatus::Pending,
                serde_json::json!([{
                    "id": format!("tvdb:{SHOW_TVDB}"),
                    "title": SHOW_TITLE,
                    "artist": null,
                    "year": 2019,
                    "poster_url": null,
                    "score": 1.0,
                    "release_type": null,
                    "why": { "artist": null, "title": "matches", "year": "unknown" },
                }]),
                false,
            ),
            (
                verdict,
                row.state,
                serde_json::from_str::<serde_json::Value>(&row.candidates)
                    .expect("candidates json"),
                records_episode_file(&storage, Path::new(&unit.files[0])).await,
            ),
            "the unit goes to review with its match and records nothing",
        );
    }

    // A review Adopt whose series cannot be added, because a stored series
    // already uses its TMDB id, answers 409 naming the conflict.
    #[tokio::test]
    async fn review_adopt_of_a_series_whose_tmdb_id_another_series_uses_answers_409_naming_why() {
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = tv_harness_with_a_taken_tmdb_id().await;
        let unit = stage_show_unit(&dir);
        let item = series_review_row(&storage, &unit, &[SHOW_TVDB]).await;

        let err = pipeline
            .adopt(&item, &show_candidate(), Timestamp::now())
            .await
            .expect_err("a series that cannot be added is refused");

        assert_eq!(
            (
                ReviewAnswer {
                    status: axum::http::StatusCode::CONFLICT,
                    envelope: serde_json::json!({
                        "code": "conflict",
                        "message": "the series could not be added: a stored series already uses one of its ids",
                    }),
                },
                false,
            ),
            (
                review_error_response(err).await,
                records_episode_file(&storage, Path::new(&unit.files[0])).await,
            ),
            "the refused adopt answers 409 with the sentence saying why",
        );
    }

    #[tokio::test]
    async fn a_review_adopt_of_a_stored_series_asks_the_provider_nothing() {
        use cider_api::ScanReviewExecutor as _;

        let provider = confident_series();
        let (pipeline, storage, dir) = tv_harness_over(Box::new(provider.clone())).await;
        let manual = manual_series_collaborators(&storage, Box::new(confident_series()));
        add_series_manually(&manual, &storage, SHOW_TVDB).await;
        let unit = stage_show_unit(&dir);
        let item = series_review_row(&storage, &unit, &[SHOW_TVDB]).await;

        pipeline
            .adopt(&item, &show_candidate(), Timestamp::now())
            .await
            .expect("the review Adopt adopts into the stored series");

        assert_eq!(
            ([0, 0, 0], true),
            (
                [
                    SeriesCall::ResolveTvdb,
                    SeriesCall::Series,
                    SeriesCall::Episodes,
                ]
                .map(|call| provider.calls(call)),
                records_episode_file(&storage, Path::new(&unit.files[0])).await,
            ),
            "the Adopt recorded the unit's file on the stored series without a provider call",
        );
    }

    // A rescan that adopts one new episode monitors that episode and its season
    // and nothing else: the season the operator unmonitored after the first scan
    // keeps its flags, so the acquisition loops never grab its backlog.
    #[tokio::test]
    async fn a_rescan_adopting_a_new_episode_keeps_the_operators_other_flags() {
        let (pipeline, storage, dir) = tv_harness(vec![
            episode(1, 1),
            episode(1, 2),
            episode(2, 1),
            episode(2, 2),
        ])
        .await;
        let first_scan = stage_show_episodes(&dir, &[(1, 1), (2, 1)]);
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the first scan added the series");
        unmonitor_season(&storage, series.id, 1).await;

        let rescan = stage_show_episodes(&dir, &[(1, 1), (2, 1), (2, 2)]);
        let verdict = pipeline.process(&rescan, 2_000).await.expect("rescan");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "the rescan adopts the new episode file",
        );

        assert_eq!(
            flag_map(&[
                ("S01", false),
                ("S01E01", false),
                ("S01E02", false),
                ("S02", true),
                ("S02E01", true),
                ("S02E02", true),
            ]),
            monitored_flags(&storage, series.id).await,
            "only the adopted episode turned on; season 1 kept the operator's flags",
        );
    }

    // A unit holding a file that matches no episode never latches, so every
    // rescan processes it again; its recorded file comes back `SkippedIdentical`,
    // imports nothing, and so monitors nothing.
    #[tokio::test]
    async fn a_rescan_importing_nothing_flips_no_monitored_flag() {
        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
        let unit = stage_show_episodes(&dir, &[(1, 1), (1, 9)]);
        pipeline.process(&unit, 1_000).await.expect("first scan");
        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the first scan added the series");
        storage
            .series()
            .set_series_monitored(series.id, false)
            .await
            .expect("the operator unmonitors the series");
        assert!(
            !pipeline.is_adopted(&unit).await.expect("is_adopted"),
            "S01E09 matches no episode, so the engine hands the unit back on every rescan",
        );

        pipeline.process(&unit, 2_000).await.expect("rescan");

        assert_eq!(
            flag_map(&[("S01", false), ("S01E01", false)]),
            monitored_flags(&storage, series.id).await,
            "re-walking a recorded file imported nothing, so the series stays unmonitored",
        );
    }

    // An adopt that fails part-way has recorded, and seeded, every file before
    // the failure, so the retry, which finds those files recorded, leaves none of
    // the episodes it imported, nor their seasons, unmonitored.
    #[tokio::test]
    async fn an_episode_imported_before_an_adopt_error_is_seeded_on_the_retry() {
        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1), episode(2, 1)]).await;
        let unit = stage_show_episodes(&dir, &[(1, 1), (2, 1)]);
        let late = unit.files[1].clone();
        fs::remove_file(&late).expect("the second file is not there yet");
        assert!(
            pipeline.process(&unit, 1_000).await.is_err(),
            "the adopt fails on the missing second file after recording the first",
        );
        fs::write(&late, b"x").expect("the second file arrives");

        pipeline.process(&unit, 2_000).await.expect("retry");

        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the scan added the series");
        assert_eq!(
            flag_map(&[
                ("S01", true),
                ("S01E01", true),
                ("S02", true),
                ("S02E01", true),
            ]),
            monitored_flags(&storage, series.id).await,
            "both episodes the scan imported, and their seasons, are monitored",
        );
    }

    fn counting_music() -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new().with_release_group_hits(Vec::new())
    }

    // MusicBrainz single-instance rate limiting: N album units, N
    // provider calls, ALL through the one shared provider instance.
    #[tokio::test]
    async fn music_matching_funnels_through_one_shared_provider_instance() {
        const ALBUMS: usize = 3;

        let fake = counting_music();
        let (pipeline, _storage, dir) =
            music_harness_telling(Box::new(fake.clone()), Arc::new(NoopLibraryPublisher)).await;
        let root = dir.path().join("music");

        let mut verdicts = Vec::with_capacity(ALBUMS);
        for n in 0..ALBUMS {
            let album_dir = root.join(format!("Artist {n}")).join("Album (2020)");
            fs::create_dir_all(&album_dir).expect("mkdir album");
            let flac = album_dir.join("01 - Track.flac");
            fs::write(&flac, b"x").expect("write track file");
            let unit = ScanUnit {
                media_type: MediaType::Music,
                key: utf8(&album_dir),
                files: vec![utf8(&flac)],
            };
            verdicts.push(
                pipeline
                    .process(&unit, 1_000)
                    .await
                    .expect("process music unit"),
            );
        }

        assert!(
            verdicts
                .iter()
                .all(|verdict| *verdict == UnitVerdict::NoMatch),
            "an empty candidate list routes each album to a no-match review row",
        );
        assert_eq!(
            ALBUMS,
            fake.calls(MusicCall::SearchReleaseGroup),
            "every music match went through the ONE shared provider instance — the \
             single funnel for MusicBrainz's PerHostBucket",
        );
    }

    const MOVIE_TMDB: u32 = 550;

    fn movie_search_body() -> serde_json::Value {
        serde_json::json!({
            "page": 1,
            "results": [{
                "id": MOVIE_TMDB,
                "title": "Film",
                "release_date": "2020-10-15",
                "overview": "",
                "poster_path": null
            }]
        })
    }

    fn movie_detail_body() -> serde_json::Value {
        serde_json::json!({
            "id": MOVIE_TMDB,
            "title": "Film",
            "original_title": "Film",
            "release_date": "2020-10-15",
            "runtime": 100,
            "imdb_id": "tt0137523",
            "overview": "",
            "original_language": "en",
            "genres": [],
            "poster_path": null,
            "backdrop_path": null,
            "videos": { "results": [] },
            "credits": { "cast": [] },
            "release_dates": {
                "results": [{
                    "iso_3166_1": "US",
                    "release_dates": [
                        { "type": 3, "release_date": "2020-10-15T00:00:00.000Z", "certification": "PG" }
                    ]
                }]
            }
        })
    }

    // A leg whose provider is unwired
    // used to enqueue a no-match review row, which the resume guard treats as
    // terminal, so the unit was stranded even after the operator
    // supplied the key. It must defer instead, leaving NO row behind.
    #[tokio::test]
    async fn an_unwired_leg_defers_its_unit_and_writes_no_review_row() {
        let (pipeline, storage, dir) = bare_pipeline().await;

        for (media, dir_name, file_name, setting) in [
            (
                MediaType::Movies,
                "movies",
                "Film (2020) Bluray-1080p.mkv",
                "TMDB API key",
            ),
            (MediaType::Tv, "tv", "S01E01 - Pilot.mkv", "TMDB API key"),
            (
                MediaType::Music,
                "music",
                "01 - Track.flac",
                "MusicBrainz contact email",
            ),
        ] {
            let media_dir = dir.path().join(dir_name);
            fs::create_dir_all(&media_dir).expect("mkdir");
            let file = media_dir.join(file_name);
            fs::write(&file, b"x").expect("write");
            let unit = ScanUnit {
                media_type: media,
                key: utf8(&file),
                files: vec![utf8(&file)],
            };

            let verdict = pipeline
                .process(&unit, 1_000)
                .await
                .expect("an unconfigured provider is not a run failure");
            assert!(
                matches!(
                    &verdict,
                    UnitVerdict::Deferred(Deferral::Unconfigured(reason)) if reason.contains(setting)
                ),
                "{media:?} with no provider defers rather than deciding, naming the \
                 {setting} setting as Settings labels it, got {verdict:?}",
            );
        }
        assert_eq!(
            0,
            storage
                .scan_review_items()
                .count_pending()
                .await
                .expect("review count"),
            "not one unit was written to the review queue, so all three stay re-classifiable",
        );
        storage.close().await;
    }

    async fn movie_harness(server: &MockServer) -> (CiderScanPipeline, Storage, TempDir) {
        movie_harness_telling(server, Arc::new(NoopLibraryPublisher)).await
    }

    async fn movie_harness_telling(
        server: &MockServer,
        library: Arc<dyn LibraryPublisher>,
    ) -> (CiderScanPipeline, Storage, TempDir) {
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_search_body()))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/3/movie/{MOVIE_TMDB}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_detail_body()))
            .mount(server)
            .await;

        scan_harness(Some(MediaType::Movies), library, |storage, events| {
            let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
            let image = Url::parse("https://img.test/").expect("image url");
            let config = TmdbConfig::new("test-key".to_owned())
                .expect("config")
                .with_base_urls(base, image)
                .with_region("US".to_owned());
            let provider = TmdbProvider::create(config).expect("provider builds");
            let bundle = Arc::new(MovieCollaborators::from_parts(
                storage.clone(),
                provider,
                events.clone(),
                cider_search::AdapterCache::default(),
            ));
            scan_collaborators(Some(bundle), None, None)
        })
        .await
    }

    fn stage_movie_unit(dir: &TempDir) -> ScanUnit {
        let movie_dir = dir.path().join("movies").join("Film (2020)");
        fs::create_dir_all(&movie_dir).expect("mkdir movie");
        let mkv = movie_dir.join("Film (2020) Bluray-1080p.mkv");
        fs::write(&mkv, b"x").expect("write movie file");
        ScanUnit {
            media_type: MediaType::Movies,
            key: utf8(&mkv),
            files: vec![utf8(&mkv)],
        }
    }

    // Confident movie end-to-end over a wiremocked TMDB provider: the
    // file is adopted in place, and monitored flips once the file row lands.
    #[tokio::test]
    async fn movie_confident_adopts_the_file_in_place_and_flips_monitored() {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        let mkv = unit.key.clone();

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process movie unit");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "a single exact-title candidate is confident",
        );

        let movie = storage
            .movies()
            .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb id"))
            .await
            .expect("by_tmdb_id")
            .expect("the confident movie was added by provider id");
        assert!(
            storage
                .movie_files()
                .by_path(&mkv)
                .await
                .expect("by_path")
                .is_some(),
            "the confident unit's movie file was adopted in place",
        );
        assert!(
            movie.monitored,
            "adopt landed the file, so monitored was flipped",
        );
    }

    #[tokio::test]
    async fn a_scene_named_movie_folder_is_confident_against_its_title() {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let movie_dir = dir
            .path()
            .join("movies")
            .join("Film.2020.1080p.BluRay.x264-GRP");
        fs::create_dir_all(&movie_dir).expect("the movie folder is created");
        let mkv = movie_dir.join("Film.2020.1080p.BluRay.x264-GRP.mkv");
        fs::write(&mkv, b"x").expect("the movie file is written");
        let unit = ScanUnit {
            media_type: MediaType::Movies,
            key: utf8(&mkv),
            files: vec![utf8(&mkv)],
        };

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("the movie unit is processed");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "`Film.2020.1080p…` reads as `Film` of 2020 and matches the TMDB `Film` (2020)",
        );
        assert!(
            storage
                .movie_files()
                .by_path(mkv.to_str().expect("the staged path is UTF-8"))
                .await
                .expect("the movie file lookup succeeds")
                .is_some(),
            "the confident unit's file was adopted in place",
        );
    }

    // Re-adopting a movie file that is already recorded imports nothing, so it
    // monitors nothing: the movie the operator (or the cutoff rule) unmonitored
    // after the first scan stays unmonitored.
    #[tokio::test]
    async fn re_adopting_a_recorded_movie_file_keeps_the_movie_unmonitored() {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        pipeline.process(&unit, 1_000).await.expect("first scan");
        let tmdb_id = TmdbId::try_from(MOVIE_TMDB).expect("tmdb id");
        let movie = storage
            .movies()
            .by_tmdb_id(tmdb_id)
            .await
            .expect("by_tmdb_id")
            .expect("the first scan added the movie");
        storage
            .movies()
            .set_monitored(movie.id, false)
            .await
            .expect("the operator unmonitors the movie");

        pipeline.process(&unit, 2_000).await.expect("re-adopt");

        let movie = storage
            .movies()
            .by_tmdb_id(tmdb_id)
            .await
            .expect("by_tmdb_id")
            .expect("the movie is still in the library");
        assert!(
            !movie.monitored,
            "the file was already recorded, so the re-adopt imported nothing and left the movie \
             unmonitored",
        );
    }

    const OTHER_MOVIE_TMDB: u32 = 551;

    async fn record_for_another_movie(
        pipeline: &CiderScanPipeline,
        storage: &Storage,
        server: &MockServer,
        unit: &ScanUnit,
    ) {
        use cider_api::ScanReviewExecutor as _;

        Mock::given(method("GET"))
            .and(path(format!("/3/movie/{OTHER_MOVIE_TMDB}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(movie_detail_body()))
            .mount(server)
            .await;
        let item = review_row(
            storage,
            ReviewMedia::Movie,
            &unit.key,
            stored_listing(&[format!("tmdb:{OTHER_MOVIE_TMDB}")]),
            1_000,
        )
        .await;
        pipeline
            .adopt(
                &item,
                &candidate_ref(&format!("tmdb:{OTHER_MOVIE_TMDB}")),
                Timestamp::now(),
            )
            .await
            .expect("the other movie adopts the file");
    }

    #[tokio::test]
    async fn a_confident_movie_unit_whose_file_another_movie_records_goes_to_review_with_its_match()
    {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        record_for_another_movie(&pipeline, &storage, &server, &unit).await;

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("process movie unit");

        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        assert_eq!(
            (
                UnitVerdict::NeedsReview,
                ReviewStatus::Pending,
                serde_json::json!([{
                    "id": format!("tmdb:{MOVIE_TMDB}"),
                    "title": "Film",
                    "artist": null,
                    "year": 2020,
                    "poster_url": null,
                    "score": 1.0,
                    "release_type": null,
                    "why": { "artist": null, "title": "matches", "year": "matches" },
                }]),
                Some((
                    "the file in the folder is already recorded for another movie".to_owned(),
                    format!("tmdb:{MOVIE_TMDB}"),
                )),
            ),
            (
                verdict,
                row.state,
                serde_json::from_str::<serde_json::Value>(&row.candidates)
                    .expect("candidates json"),
                row.last_refusal
                    .map(|refusal| (refusal.message, refusal.candidate_id)),
            ),
            "the unit goes to review with its match and why",
        );
    }

    // A review Adopt of a movie unit whose file another movie records is refused
    // with a 422 saying so, never reported adopted.
    #[tokio::test]
    async fn review_adopt_of_a_movie_whose_file_another_movie_records_answers_422_naming_why() {
        use cider_api::ScanReviewExecutor as _;

        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        record_for_another_movie(&pipeline, &storage, &server, &unit).await;
        let item = review_row(
            &storage,
            ReviewMedia::Movie,
            &unit.key,
            stored_listing(&[format!("tmdb:{MOVIE_TMDB}")]),
            1_000,
        )
        .await;

        let err = pipeline
            .adopt(
                &item,
                &candidate_ref(&format!("tmdb:{MOVIE_TMDB}")),
                Timestamp::now(),
            )
            .await
            .expect_err("an adopt of another movie's file is refused");

        assert_eq!(
            (
                unprocessable("the file in the folder is already recorded for another movie"),
                false,
            ),
            (
                review_error_response(err).await,
                storage
                    .movies()
                    .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb"))
                    .await
                    .expect("by_tmdb_id")
                    .is_some(),
            ),
            "the refused adopt answers 422 with the sentence saying why and adds no movie",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_movie_row_whose_file_is_gone_answers_409_and_adds_no_movie() {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        let candidate = format!("tmdb:{MOVIE_TMDB}");
        let item = review_row(
            &storage,
            ReviewMedia::Movie,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;
        fs::remove_file(&unit.key).expect("the movie file goes");

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("an adopt of a file that is gone is refused");

        assert_eq!(
            (
                ReviewAnswer {
                    status: StatusCode::CONFLICT,
                    envelope: serde_json::json!({
                        "code": "conflict",
                        "message": super::REVIEW_FOLDER_EMPTY,
                    }),
                },
                false,
            ),
            (
                review_error_response(err).await,
                storage
                    .movies()
                    .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb"))
                    .await
                    .expect("by_tmdb_id")
                    .is_some(),
            ),
            "the refused adopt says the file is gone and adds no movie",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_movie_row_under_an_unmounted_root_answers_500_and_stays_retryable() {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        let root = dir.path().join("movies");
        unmount(&root);

        let refused = refused_adopt(
            pipeline,
            &storage,
            MediaType::Movies,
            unit.key_path(),
            &format!("tmdb:{MOVIE_TMDB}"),
        )
        .await;

        assert_eq!(
            RefusedAdopt::unread(&root, super::REVIEW_ROOT_UNMOUNTED),
            refused,
            "a movie whose disk is unmounted is not gone: the log names the root folder",
        );
    }

    async fn add_movie_manually(storage: &Storage) {
        use cider_storage::NewMovie;

        let root = storage
            .root_folders()
            .list()
            .await
            .expect("roots")
            .into_iter()
            .next()
            .expect("the harness root");
        let profile = storage
            .quality_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|record| record.profile.media_type == MediaType::Movies)
            .expect("the seeded movie profile");
        storage
            .movies()
            .create(&NewMovie {
                tmdb_id: TmdbId::try_from(MOVIE_TMDB).expect("tmdb"),
                imdb_id: None,
                title: "Film".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2020),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id: root.id,
                quality_profile_id: profile.id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: Timestamp::now(),
            })
            .await
            .expect("the manual add stores the movie");
    }

    // A review Adopt whose movie a manual add stores while the adoption fetches
    // the movie's detail adopts into that movie: the collision is not a failure.
    // The detail answer is held until the manual add has stored the movie.
    #[tokio::test]
    async fn a_review_adopt_takes_the_movie_a_manual_add_stored_meanwhile() {
        use cider_api::ScanReviewExecutor as _;

        let server = MockServer::builder().start().await;
        let (requested, mut detail_requested) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = std::sync::Mutex::new(released);
        Mock::given(method("GET"))
            .and(path(format!("/3/movie/{MOVIE_TMDB}")))
            .respond_with(move |_request: &wiremock::Request| {
                requested
                    .send(())
                    .expect("the test awaits the detail request");
                released
                    .lock()
                    .expect("release lock")
                    .recv()
                    .expect("the test releases the detail answer");
                ResponseTemplate::new(200).set_body_json(movie_detail_body())
            })
            .with_priority(1)
            .mount(&server)
            .await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        let item = review_row(
            &storage,
            ReviewMedia::Movie,
            &unit.key,
            stored_listing(&[format!("tmdb:{MOVIE_TMDB}")]),
            1_000,
        )
        .await;
        let adopting = tokio::spawn(async move {
            pipeline
                .adopt(
                    &item,
                    &candidate_ref(&format!("tmdb:{MOVIE_TMDB}")),
                    Timestamp::now(),
                )
                .await
        });
        tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, detail_requested.recv())
            .await
            .expect("the adoption fetches the movie's detail")
            .expect("the responder reports the request");

        add_movie_manually(&storage).await;
        release.send(()).expect("the responder holds the answer");
        let adopted = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, adopting)
            .await
            .expect("the adoption finishes")
            .expect("the adoption task");

        assert_eq!(
            (true, 1, 1),
            (
                adopted.is_ok(),
                storage
                    .movies()
                    .list(&cider_storage::MovieFilter::default())
                    .await
                    .expect("movies")
                    .len(),
                storage
                    .movie_files()
                    .by_path(&unit.key)
                    .await
                    .expect("by_path")
                    .into_iter()
                    .count(),
            ),
            "the adoption took the movie the manual add stored and recorded its file: {adopted:?}",
        );
    }

    const ARTIST_MB: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const RELEASE_GROUP_MB: &str = "b1392450-e666-3926-a536-22c65f834433";
    const MUSIC_ARTIST: &str = "Artist";
    const MUSIC_ALBUM: &str = "Album";
    const OTHER_RELEASE_GROUP_MB: &str = "c2c3e0a4-5f1d-4c2b-9d6e-7f8a9b0c1d2e";
    // Shares no letter with `MUSIC_ALBUM`, so each album's unit scores the other
    // album at zero and resolves to its own.
    const OTHER_MUSIC_ALBUM: &str = "Zenith";
    const GAP_RELEASE_GROUP_MB: &str = "d1e2f3a4-b5c6-4d7e-8f90-a1b2c3d4e5f6";
    // Shares no letter with `MUSIC_ALBUM` or `OTHER_MUSIC_ALBUM`; the artist's
    // discography does not list it.
    const GAP_MUSIC_ALBUM: &str = "Gypsy";
    const VANISHED_RELEASE_GROUP_MB: &str = "e5f6a7b8-c9d0-4e1f-a2b3-c4d5e6f7a8b9";
    // Shares no letter with the other albums; the search lists it, the lookup by
    // id no longer knows it.
    const VANISHED_MUSIC_ALBUM: &str = "Frock";
    // A release group MusicBrainz merged into `RELEASE_GROUP_MB`: its lookup
    // answers with the surviving group.
    const MERGED_RELEASE_GROUP_MB: &str = "f0e1d2c3-b4a5-4968-8776-a5b4c3d2e1f0";
    const OTHER_ARTIST_MB: &str = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("mbid parses")
    }

    fn cover_art(release_group: &str) -> String {
        format!("https://coverartarchive.org/release-group/{release_group}/front-500")
    }

    fn music_records(tracklists: bool) -> FakeMusicMetadataProvider {
        let track = TrackMetadata {
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Track".to_owned(),
            artist_credit: MUSIC_ARTIST.to_owned(),
            duration_ms: None,
        };
        let records = FakeMusicMetadataProvider::new()
            .with_artist(music_artist())
            .with_release_group_hits(vec![
                release_group_hit(RELEASE_GROUP_MB, MUSIC_ALBUM, 2020),
                release_group_hit(OTHER_RELEASE_GROUP_MB, OTHER_MUSIC_ALBUM, 2021),
                release_group_hit(GAP_RELEASE_GROUP_MB, GAP_MUSIC_ALBUM, 2019),
                release_group_hit(VANISHED_RELEASE_GROUP_MB, VANISHED_MUSIC_ALBUM, 2018),
            ])
            .with_release_groups(
                &mbid(ARTIST_MB),
                vec![
                    album_record(RELEASE_GROUP_MB, MUSIC_ALBUM, 2020),
                    album_record(OTHER_RELEASE_GROUP_MB, OTHER_MUSIC_ALBUM, 2021),
                    album_record(GAP_RELEASE_GROUP_MB, GAP_MUSIC_ALBUM, 2019),
                ],
            )
            .with_release_group(
                &mbid(MERGED_RELEASE_GROUP_MB),
                album_record(RELEASE_GROUP_MB, MUSIC_ALBUM, 2020),
            );
        if tracklists {
            [
                RELEASE_GROUP_MB,
                OTHER_RELEASE_GROUP_MB,
                GAP_RELEASE_GROUP_MB,
                VANISHED_RELEASE_GROUP_MB,
                MERGED_RELEASE_GROUP_MB,
            ]
            .into_iter()
            .fold(records, |records, id| {
                records.with_tracks(&mbid(id), vec![track.clone()])
            })
        } else {
            records
        }
    }

    fn music_artist() -> ArtistMetadata {
        ArtistMetadata {
            mb_id: mbid(ARTIST_MB),
            name: MUSIC_ARTIST.to_owned(),
            sort_name: None,
            disambiguation: None,
            country: None,
            genres: Vec::new(),
            wikidata_qid: None,
        }
    }

    fn assert_never_searched_or_browsed(call: MusicCall) {
        assert!(
            !matches!(
                call,
                MusicCall::SearchArtist | MusicCall::ArtistReleaseGroups
            ),
            "the confident music scan path never searches an artist or browses a discography, got {call:?}",
        );
    }

    fn fake_music() -> FakeMusicMetadataProvider {
        music_records(true).before_each_call(Arc::new(|call| {
            Box::pin(async move { assert_never_searched_or_browsed(call) })
        }))
    }

    fn album_record(mb_id: &str, title: &str, year: u16) -> AlbumMetadata {
        AlbumMetadata {
            mb_id: mbid(mb_id),
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            year: Some(year),
        }
    }

    fn release_group_hit(mb_id: &str, title: &str, year: u16) -> AlbumMetadataSearchResult {
        AlbumMetadataSearchResult {
            mb_id: mbid(mb_id),
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            year: Some(year),
            credit: AlbumCredit::new(
                MUSIC_ARTIST.to_owned(),
                vec![CreditedArtist {
                    mb_id: mbid(ARTIST_MB),
                    name: MUSIC_ARTIST.to_owned(),
                }],
            ),
        }
    }

    fn write_flac_track(path: &Path, album: &str, release_group: &str) {
        write_flac_numbered(path, 1, "Track", album, release_group);
    }

    fn write_flac_numbered(
        path: &Path,
        number: u32,
        title: &str,
        album: &str,
        release_group: &str,
    ) {
        media_files::write_tagged_flac(
            path,
            None,
            &music_tags(number, title, album, release_group),
        );
    }

    fn write_flac_lasting(path: &Path, duration_ms: u64, number: u32, title: &str) {
        media_files::write_tagged_flac(
            path,
            Some(Duration::from_millis(duration_ms)),
            &music_tags(number, title, MUSIC_ALBUM, RELEASE_GROUP_MB),
        );
    }

    fn music_tags<'tags>(
        number: u32,
        title: &'tags str,
        album: &'tags str,
        release_group: &'tags str,
    ) -> AudioTags<'tags> {
        AudioTags {
            track: Some(number),
            title: Some(title),
            artist: Some(MUSIC_ARTIST),
            album: Some(album),
            album_artist: Some(MUSIC_ARTIST),
            release_group: Some(release_group),
            ..AudioTags::default()
        }
    }

    fn stage_album_unit(dir: &TempDir, album: &str, year: u16, release_group: &str) -> ScanUnit {
        stage_unit_tagged_for(dir, album, year, album, release_group)
    }

    fn stage_unit_tagged_for(
        dir: &TempDir,
        folder_album: &str,
        year: u16,
        tag_album: &str,
        release_group: &str,
    ) -> ScanUnit {
        let album_dir = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join(format!("{folder_album} ({year})"));
        fs::create_dir_all(&album_dir).expect("mkdir album");
        let flac = album_dir.join("01 - Track.flac");
        write_flac_track(&flac, tag_album, release_group);
        ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&album_dir),
            files: vec![utf8(&flac)],
        }
    }

    fn stage_unit_with_an_unmatched_file(dir: &TempDir) -> ScanUnit {
        let mut unit = stage_album_unit(dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let other = unit.key_path().join("02 - Other.flac");
        write_flac_numbered(&other, 2, "Other", MUSIC_ALBUM, RELEASE_GROUP_MB);
        unit.files.push(utf8(&other));
        unit
    }

    async fn monitored_albums(storage: &Storage, artist_id: i64) -> BTreeMap<String, bool> {
        storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("albums")
            .into_iter()
            .map(|album| (album.title, album.monitored))
            .collect()
    }

    async fn music_harness() -> (CiderScanPipeline, Storage, TempDir) {
        music_harness_with(Box::new(fake_music())).await
    }

    async fn music_harness_with(
        provider: Box<dyn MusicMetadataProviderCore>,
    ) -> (CiderScanPipeline, Storage, TempDir) {
        music_harness_telling(provider, Arc::new(NoopLibraryPublisher)).await
    }

    async fn music_harness_telling(
        provider: Box<dyn MusicMetadataProviderCore>,
        library: Arc<dyn LibraryPublisher>,
    ) -> (CiderScanPipeline, Storage, TempDir) {
        scan_harness(Some(MediaType::Music), library, |storage, events| {
            let bundle = Arc::new(MusicCollaborators::new(
                storage.clone(),
                provider,
                events.clone(),
                None,
                None,
                cider_search::AdapterCache::default(),
            ));
            scan_collaborators(None, None, Some(bundle))
        })
        .await
    }

    #[tokio::test]
    async fn a_music_unit_searches_with_its_files_release_group_tag() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param(
                "query",
                format!(
                    "rgid:{RELEASE_GROUP_MB} OR (releasegroup:({MUSIC_ALBUM}) AND \
                     artistname:({MUSIC_ARTIST}))^4 OR releasegroup:({MUSIC_ALBUM})"
                ),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0,
                "offset": 0,
                "release-groups": []
            })))
            .expect(1)
            .named("the folder artist's album and the files' release group")
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("query", format!("rgid:{RELEASE_GROUP_MB}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0,
                "offset": 0,
                "release-groups": []
            })))
            .expect(1)
            .named("the files' release group the first search left out")
            .mount(&server)
            .await;
        let (pipeline, _storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

        pipeline.process(&unit, 1_000).await.expect("music pass");

        server.verify().await;
    }

    // Confident music end-to-end on a SINGLE pass: the artist is added
    // without its discography (the fake's browse asserts it is never reached), the matched
    // album is added to it, the on-demand track refresh populates its tracks,
    // then in-place adoption lands the track file and monitors that album — no
    // second pass and no hand-seeded track row.
    #[tokio::test]
    async fn music_confident_adopts_a_materialised_album_and_flips_monitored() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let flac = unit.files.first().cloned().expect("the staged track file");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "a single confident pass adds the artist, populates the materialised album, and adopts the file",
        );

        assert!(
            storage
                .artists()
                .by_mb_id(&mbid(ARTIST_MB))
                .await
                .expect("by_mb_id")
                .is_some(),
            "the confident artist was added by provider id",
        );
        let album = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the album persists by release-group id");
        assert!(
            storage
                .track_files()
                .by_path(&flac)
                .await
                .expect("by_path")
                .is_some(),
            "the confident unit's track file was adopted in place",
        );
        assert_eq!(
            flag_map(&[(MUSIC_ALBUM, true)]),
            monitored_albums(&storage, album.artist_id).await,
            "the added artist holds only the album the scan adopted, monitored with its file",
        );
    }

    #[tokio::test]
    async fn a_scan_unit_tagged_with_a_merged_group_adopts_into_the_survivor() {
        use cider_storage::{AlbumMerge, NewAlbum};

        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let survivor = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the first scan added the album");
        let track = storage
            .tracks()
            .by_album(survivor.id)
            .await
            .expect("tracks")
            .remove(0);
        let first_file = first_scan.files[0].clone();
        let first_row = storage
            .track_files()
            .by_path(&first_file)
            .await
            .expect("by_path")
            .expect("the first scan's file");
        fs::remove_file(&first_scan.files[0]).expect("the first file goes");
        storage
            .track_files()
            .delete_vanished(first_row.id, &first_file, track.id, Timestamp::now())
            .await
            .expect("the gone file is retired");
        let merged = storage
            .albums()
            .create(&NewAlbum {
                artist_id: survivor.artist_id,
                mb_id: Some(mbid(OTHER_RELEASE_GROUP_MB)),
                title: OTHER_MUSIC_ALBUM.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("the album listed twice");
        assert!(
            storage
                .albums()
                .merge_into(AlbumMerge {
                    kept: survivor.id,
                    removed: merged.id,
                })
                .await
                .expect("merge"),
            "the album listed twice is merged into the survivor",
        );
        let unit = stage_unit_tagged_for(
            &dir,
            OTHER_MUSIC_ALBUM,
            2021,
            OTHER_MUSIC_ALBUM,
            OTHER_RELEASE_GROUP_MB,
        );

        let verdict = pipeline.process(&unit, 2_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::Confident, vec![unit.files[0].clone()], None),
            (
                verdict,
                storage
                    .track_files()
                    .by_track(track.id)
                    .await
                    .expect("files")
                    .into_iter()
                    .map(|file| file.path)
                    .collect::<Vec<_>>(),
                storage
                    .albums()
                    .by_mb_id(&mbid(OTHER_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "a unit tagged with the merged release group adopts onto the album kept in its \
             place, and the merged album is not added again",
        );
    }

    // A rescan that adopts another album of an artist the first scan added
    // monitors that album alone: the album the operator unmonitored after the
    // first scan stays unmonitored, so the music loop never grabs the rest of the
    // discography.
    #[tokio::test]
    async fn a_rescan_adopting_another_album_keeps_the_operators_album_flags() {
        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let first = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the first scan added the album");
        storage
            .albums()
            .set_monitored(first.id, false)
            .await
            .expect("the operator unmonitors the first album");

        let rescan = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
        let verdict = pipeline.process(&rescan, 2_000).await.expect("rescan");
        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "the rescan adopts the artist's other album",
        );

        assert_eq!(
            flag_map(&[(MUSIC_ALBUM, false), (OTHER_MUSIC_ALBUM, true)]),
            monitored_albums(&storage, first.artist_id).await,
            "only the album the rescan adopted turned on; the first kept the operator's flag",
        );
    }

    // A confident release group the discography of an artist already in the
    // library lacks is added to that artist and adopted into, never sent to
    // review; the added album turns monitored with its file.
    #[tokio::test]
    async fn a_confident_release_group_missing_from_the_discography_is_added_and_adopted() {
        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let flac = unit.files.first().cloned().expect("the staged track file");

        let verdict = pipeline.process(&unit, 2_000).await.expect("rescan");

        assert_eq!(
            UnitVerdict::Confident,
            verdict,
            "the missing album is added and adopted, not sent to review",
        );
        assert!(
            storage
                .track_files()
                .by_path(&flac)
                .await
                .expect("by_path")
                .is_some(),
            "the unit's track file was adopted into the added album",
        );
        let artist = storage
            .artists()
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .expect("the first scan added the artist");
        assert_eq!(
            flag_map(&[(MUSIC_ALBUM, true), (GAP_MUSIC_ALBUM, true)]),
            monitored_albums(&storage, artist.id).await,
            "the added album turned monitored with its file; the first album kept its flag",
        );
    }

    // A review Adopt of a release group the library lacks, for an artist it
    // lacks too, adds the artist and that album and records the unit's files.
    #[tokio::test]
    async fn review_adopt_of_a_release_group_missing_from_the_discography_records_the_files() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let flac = unit.files.first().cloned().expect("the staged track file");
        adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
            .await
            .expect("review adopt");

        assert!(
            storage
                .track_files()
                .by_path(&flac)
                .await
                .expect("by_path")
                .is_some(),
            "the review-adopted unit's track file was recorded",
        );
        let artist = storage
            .artists()
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .expect("the review adopt added the artist");
        assert_eq!(
            flag_map(&[(GAP_MUSIC_ALBUM, true)]),
            monitored_albums(&storage, artist.id).await,
            "the added artist holds only the added album, monitored with its file",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_folder_gone_or_outside_every_root_answers_409_naming_why() {
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = music_harness().await;
        let gone = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join("Gone (2019)");
        let emptied = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join("Emptied (2019)");
        fs::create_dir_all(&emptied).expect("mkdir the emptied folder");
        let outside = dir
            .path()
            .join("elsewhere")
            .join(MUSIC_ARTIST)
            .join("Moved (2019)");
        fs::create_dir_all(&outside).expect("mkdir the folder outside every root");
        write_flac_track(
            &outside.join("01 - Track.flac"),
            GAP_MUSIC_ALBUM,
            GAP_RELEASE_GROUP_MB,
        );
        let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
        let mut answers = Vec::new();
        for folder in [&gone, &emptied, &outside] {
            let item = review_row(
                &storage,
                ReviewMedia::Music,
                folder.to_string_lossy(),
                stored_listing(&[&candidate]),
                1_000,
            )
            .await;
            let refused = pipeline
                .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
                .await
                .map(|_adopted| ())
                .map_err(cider_common::error::CiderError::from);
            answers.push(refused.map_err(|err| (err.status(), err.public_message())));
        }

        let gone_answer = Err((
            axum::http::StatusCode::CONFLICT,
            super::REVIEW_FOLDER_EMPTY.to_owned(),
        ));
        assert_eq!(
            (
                vec![
                    gone_answer.clone(),
                    gone_answer,
                    Err((
                        axum::http::StatusCode::CONFLICT,
                        super::REVIEW_FOLDER_OUTSIDE_ROOTS.to_owned(),
                    )),
                ],
                true,
            ),
            (
                answers,
                storage.artists().list().await.expect("artists").is_empty()
            ),
            "a gone or emptied folder and one outside every root folder answer 409 saying so, \
             and nothing is added",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_folder_whose_stat_fails_answers_500_and_stays_retryable() {
        let (pipeline, storage, dir) = music_harness().await;
        let staged = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let through_a_file = Path::new(&staged.files[0]).join("Inner");

        let refused = refused_adopt(
            pipeline,
            &storage,
            MediaType::Music,
            &through_a_file,
            &format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
        )
        .await;

        assert_eq!(
            RefusedAdopt::unread(&through_a_file, "Not a directory (os error 20)"),
            refused,
            "a stat error other than not-found is a read failure the operator can retry",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_folder_holding_only_a_file_of_a_non_utf8_name_answers_500() {
        let (pipeline, storage, dir) = music_harness().await;
        let garbled = music_folder(&dir, "Garbled (2019)");
        fs::create_dir_all(&garbled).expect("mkdir album");
        fs::write(
            garbled.join(OsStr::from_bytes(b"01 - \xff\xfe.flac")),
            media_files::bare_flac(),
        )
        .expect("write a file whose name is not UTF-8");

        let refused = refused_adopt(
            pipeline,
            &storage,
            MediaType::Music,
            &garbled,
            &format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
        )
        .await;

        assert_eq!(
            RefusedAdopt::unread(&garbled, super::REVIEW_FOLDER_READ_IN_PART),
            refused,
            "a folder that holds a file cider cannot name is not an emptied one",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_an_album_under_an_unmounted_root_answers_500_and_stays_retryable() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let root = dir.path().join("music");
        unmount(&root);

        let refused = refused_adopt(
            pipeline,
            &storage,
            MediaType::Music,
            unit.key_path(),
            &format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
        )
        .await;

        assert_eq!(
            RefusedAdopt::unread(&root, super::REVIEW_ROOT_UNMOUNTED),
            refused,
            "an album whose disk is unmounted is not gone: the log names the root folder",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_folder_read_in_part_adopts_the_files_it_read() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        fs::write(
            Path::new(&unit.key).join(OsStr::from_bytes(b"02 - \xff\xfe.flac")),
            media_files::bare_flac(),
        )
        .expect("write a file whose name is not UTF-8");
        let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
        let row = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;

        pipeline
            .adopt(&row, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect("review adopt");

        assert!(
            storage
                .track_files()
                .by_path(&unit.files[0])
                .await
                .expect("by_path")
                .is_some(),
            "the readable track beside the file cider cannot name is recorded",
        );
    }

    // A review Adopt of a remix single MusicBrainz credits to its remixer records
    // the folder's file tagged for the original artist: the unit's album vouches
    // for it, and its bracketed qualifier reads as the track's dashed one.
    #[tokio::test]
    async fn review_adopt_of_a_remix_credited_to_its_remixer_records_the_file() {
        use cider_api::ScanReviewExecutor as _;

        let server = remix_single_musicbrainz().await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let album_dir = dir
            .path()
            .join("music")
            .join("AllttA")
            .join("Alltta - Choo Choo (Alligatorz Remix)");
        fs::create_dir_all(&album_dir).expect("the album folder is created");
        let flac = album_dir.join("01 - Choo Choo (Alligatorz Remix).flac");
        write_flac_by(&flac, REMIX_SINGLE, "AllttA", REMIX_SINGLE);
        let candidate = format!("mbid:{REMIXER_MB}:{REMIX_RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            album_dir.to_string_lossy(),
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;

        pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect("the review Adopt of the remix single succeeds");

        let album = storage
            .albums()
            .by_mb_id(&mbid(REMIX_RELEASE_GROUP_MB))
            .await
            .expect("the album lookup succeeds")
            .expect("the adopt added the remix single");
        let tracks = storage
            .tracks()
            .by_album(album.id)
            .await
            .expect("the album's tracks read back");
        let recorded = storage
            .track_files()
            .by_path(flac.to_str().expect("the staged path is UTF-8"))
            .await
            .expect("the track file lookup succeeds")
            .expect("the AllttA-tagged file is recorded");
        assert_eq!(
            (REMIX_SINGLE, vec![(1, 1, recorded.track_id)]),
            (
                album.title.as_str(),
                tracks
                    .iter()
                    .map(|track| (track.disc_number, track.track_number, track.id))
                    .collect::<Vec<_>>(),
            ),
            "the file is recorded on track 1 of the Alligatorz single, its only track",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_bonus_disc_file_adopts_onto_the_edition_that_holds_it() {
        let server = edition_musicbrainz(&HOME, &[(HOME_COLLECTOR, 1), (HOME_STANDARD, 1)]).await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);

        let adoption = review_adopt_edition(&pipeline, &storage, &HOME, &unit).await;
        let album = edition_album(&storage, &HOME).await;

        assert_eq!(
            (
                (1, true, false),
                18,
                Some(HOME_COLLECTOR.to_owned()),
                Some((2, 2)),
                (1..=12).map(|number| (1, number)).collect::<Vec<_>>(),
            ),
            (
                adoption_summary(&adoption),
                storage
                    .tracks()
                    .by_album(album.id)
                    .await
                    .expect("the album's tracks read")
                    .len(),
                album_release(&storage, album.id).await,
                recorded_slot(&storage, &unit[0]).await,
                wanted_slots(&storage, album.id).await,
            ),
            "the Edition Collector's 18 tracks are stored, the remix lands at 2-2, the album \
             stays unmonitored, and only the 12 tracks of the standard edition are wanted",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_reissue_unit_adopts_onto_the_reissue_and_monitors_it() {
        let server = edition_musicbrainz(
            &MUSHROOM_JAZZ,
            &[(MUSHROOM_JAZZ_REISSUE, 1), (MUSHROOM_JAZZ_STANDARD, 1)],
        )
        .await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_edition_unit(&dir, &MUSHROOM_JAZZ, &MUSHROOM_JAZZ_FILES);

        let adoption = review_adopt_edition(&pipeline, &storage, &MUSHROOM_JAZZ, &unit).await;
        let album = edition_album(&storage, &MUSHROOM_JAZZ).await;

        assert_eq!(
            (
                (12, true, true),
                Some(MUSHROOM_JAZZ_REISSUE.to_owned()),
                vec![1, 3, 5, 7],
            ),
            (
                adoption_summary(&adoption),
                album_release(&storage, album.id).await,
                optional_numbers(&storage, album.id).await,
            ),
            "all 12 files land on the reissue, which is monitored; its four tracks the 1996 \
             edition lacks are optional",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_deluxe_second_disc_file_adopts_onto_the_deluxe_edition() {
        let server = edition_musicbrainz(&OLDER, &[(OLDER_DELUXE, 1), (OLDER_STANDARD, 1)]).await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_edition_unit(&dir, &OLDER, &[OLDER_REMIX_FILE]);

        let adoption = review_adopt_edition(&pipeline, &storage, &OLDER, &unit).await;
        let album = edition_album(&storage, &OLDER).await;

        assert_eq!(
            (
                (1, true, false),
                Some(OLDER_DELUXE.to_owned()),
                Some((2, 3)),
                (1..=11).map(|number| (1, number)).collect::<Vec<_>>(),
            ),
            (
                adoption_summary(&adoption),
                album_release(&storage, album.id).await,
                recorded_slot(&storage, &unit[0]).await,
                wanted_slots(&storage, album.id).await,
            ),
            "the remix lands at 2-3 of the Deluxe Edition; the second disc's \"Coward\" and \
             \"Trapped\" are not the first disc's recordings and stay optional with the rest",
        );
    }

    #[tokio::test]
    async fn the_chosen_editions_extra_tracks_never_make_the_album_wanted() {
        let server = edition_musicbrainz(
            &LIQUID_SPIRIT,
            &[(LIQUID_SPIRIT_DELUXE, 1), (LIQUID_SPIRIT_STANDARD, 1)],
        )
        .await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_edition_unit(&dir, &LIQUID_SPIRIT, &liquid_spirit_deluxe_files());

        let adoption = review_adopt_edition(&pipeline, &storage, &LIQUID_SPIRIT, &unit).await;
        let album = edition_album(&storage, &LIQUID_SPIRIT).await;
        let wanted = storage
            .tracks()
            .wanted_by_album(album.id)
            .await
            .expect("the wanted tracks read");
        let filed = storage
            .track_files()
            .track_ids_with_files(&wanted.iter().map(|track| track.id).collect::<Vec<_>>())
            .await
            .expect("the filed tracks read");

        assert_eq!(
            ((15, true, true), vec![15, 16, 17, 18], 14, 14),
            (
                adoption_summary(&adoption),
                optional_numbers(&storage, album.id).await,
                wanted.len(),
                filed.len(),
            ),
            "the 15 files land on the deluxe edition and the album is monitored; its four \
             tracks past the standard 14, the second Water Under Bridges included, are \
             optional, and every wanted track holds a file",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_an_untagged_remix_tries_the_editions_that_can_hold_it() {
        let server = edition_musicbrainz(
            &LIQUID_SPIRIT,
            &[(LIQUID_SPIRIT_STANDARD, 1), (LIQUID_SPIRIT_DIGITAL, 1)],
        )
        .await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let untagged = EditionFile {
            release: None,
            ..LIQUID_SPIRIT_REMIX_FILE
        };
        let unit = stage_edition_unit(&dir, &LIQUID_SPIRIT, &[untagged]);

        let adoption = review_adopt_edition(&pipeline, &storage, &LIQUID_SPIRIT, &unit).await;
        let album = edition_album(&storage, &LIQUID_SPIRIT).await;

        assert_eq!(
            (
                (1, true, false),
                Some(LIQUID_SPIRIT_DIGITAL.to_owned()),
                Some((1, 23)),
            ),
            (
                adoption_summary(&adoption),
                album_release(&storage, album.id).await,
                recorded_slot(&storage, &unit[0]).await,
            ),
            "the standard edition holds no slot for the remix, so the 23-track digital \
             edition, the first that can hold track 18, is read and the remix lands at 23 by \
             its title",
        );
    }

    #[tokio::test]
    async fn an_adoption_reads_at_most_three_editions() {
        let server = edition_musicbrainz(
            &LIQUID_SPIRIT,
            &[
                (LIQUID_SPIRIT_STANDARD, 1),
                (LIQUID_SPIRIT_DIGITAL, 1),
                ("149f85bd-5c0c-4b67-a6fb-11f2341a7b64", 1),
                (LIQUID_SPIRIT_DELUXE, 0),
            ],
        )
        .await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unlisted = EditionFile {
            title: "Liquid Spirit (Unlisted Remix)",
            release: None,
            ..LIQUID_SPIRIT_REMIX_FILE
        };
        let unit = stage_edition_unit(&dir, &LIQUID_SPIRIT, &[unlisted]);
        let item = enqueue_edition_review(&storage, &LIQUID_SPIRIT, &unit).await;

        let refused = pipeline
            .adopt(&item, &edition_candidate(&LIQUID_SPIRIT), Timestamp::now())
            .await;

        assert!(
            matches!(
                refused,
                Err(cider_api::ScanReviewError::NoFileMatched { .. })
            ),
            "no edition lists the remix: the standard edition and the two next ones that can \
             hold track 18 are read, the deluxe one is not, and the Adopt refuses",
        );
    }

    #[tokio::test]
    async fn review_adopt_of_a_file_tagged_without_the_albums_qualifier_records_it() {
        let server = edition_musicbrainz(&CREME, &[(CREME_STANDARD, 1)]).await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_edition_unit(&dir, &CREME, &[CREME_REMIX_FILE]);

        let adoption = review_adopt_edition(&pipeline, &storage, &CREME, &unit).await;
        let album = edition_album(&storage, &CREME).await;

        assert_eq!(
            ((1, true, false), None, Some((1, 23))),
            (
                adoption_summary(&adoption),
                album_release(&storage, album.id).await,
                recorded_slot(&storage, &unit[0]).await,
            ),
            "the file tagged \"Crème 2 la crème\" lands at 23 of the standard edition of \
             \"Crème 2 la crème (Summertape)\"",
        );
    }

    #[tokio::test]
    async fn a_unit_the_standard_edition_holds_makes_no_extra_provider_call() {
        let server = edition_musicbrainz(&CREME, &[(CREME_STANDARD, 1)]).await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_edition_unit(&dir, &CREME, &[CREME_REMIX_FILE]);

        review_adopt_edition(&pipeline, &storage, &CREME, &unit).await;
        let requests: Vec<String> = server
            .received_requests()
            .await
            .expect("the mock records its requests")
            .iter()
            .map(|request| request.url.path().to_owned())
            .collect();

        assert_eq!(
            vec![
                format!("/ws/2/artist/{}", CREME.artist),
                format!("/ws/2/release-group/{}", CREME.release_group),
                "/ws/2/release".to_owned(),
                format!("/ws/2/release/{CREME_STANDARD}"),
            ],
            requests,
            "the adoption reads the artist, the release group, one browse and the standard \
             edition, as it did before editions were compared",
        );
    }

    #[tokio::test]
    async fn an_adoption_onto_an_album_with_a_tracklist_chooses_the_edition_again() {
        let server = home_editions_served(home_vinyl_listing(&[])).await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let album =
            seed_artist_with_album(&storage, HOME.artist, HOME.release_group, HOME.title).await;
        let devil = store_home_standard(&storage, album.id)
            .await
            .into_iter()
            .next()
            .expect("the standard edition opens with Devil");
        let recorded = record_home_file(&storage, &dir, &devil, "01 - Devil.flac").await;
        let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);
        let item = enqueue_edition_review(&storage, &HOME, &unit).await;

        let adopted = pipeline
            .adopt(&item, &edition_candidate(&HOME), Timestamp::now())
            .await
            .as_ref()
            .map(adoption_summary)
            .map_err(|refused| format!("{refused:?}"));

        assert_eq!(
            (
                Ok((1, true, false)),
                Some(HOME_COLLECTOR.to_owned()),
                18,
                Some((2, 2)),
                Some((1, 1)),
                Some(devil.id),
            ),
            (
                adopted,
                album_release(&storage, album.id).await,
                storage
                    .tracks()
                    .by_album(album.id)
                    .await
                    .expect("the album's tracks read")
                    .len(),
                recorded_slot(&storage, &unit[0]).await,
                recorded_slot(&storage, &recorded).await,
                recorded_track(&storage, &recorded).await,
            ),
            "the Edition Collector holds the remix, so the album takes its 18 tracks, the \
             remix lands at 2-2 and Devil's recorded file keeps its track",
        );
    }

    #[tokio::test]
    async fn an_edition_that_would_orphan_a_recorded_file_leaves_the_tracklist_as_it_is() {
        let server = home_editions_served(home_vinyl_listing(&[])).await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let album =
            seed_artist_with_album(&storage, HOME.artist, HOME.release_group, HOME.title).await;
        store_home_standard(&storage, album.id).await;
        let outro = storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 13,
                title: "Hidden Outro".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("the track no edition lists is stored");
        let recorded = record_home_file(&storage, &dir, &outro, "13 - Hidden Outro.flac").await;
        let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);
        let item = enqueue_edition_review(&storage, &HOME, &unit).await;

        let refused = pipeline
            .adopt(&item, &edition_candidate(&HOME), Timestamp::now())
            .await;

        assert_eq!(
            (true, 13, None, Some((1, 13))),
            (
                matches!(
                    refused,
                    Err(cider_api::ScanReviewError::NoFileMatched { .. })
                ),
                storage
                    .tracks()
                    .by_album(album.id)
                    .await
                    .expect("the album's tracks read")
                    .len(),
                album_release(&storage, album.id).await,
                recorded_slot(&storage, &recorded).await,
            ),
            "no edition lists the recorded Hidden Outro, so the album keeps its 13 tracks: the \
             remix of disc 2 finds no slot and the Adopt refuses",
        );
    }

    #[tokio::test]
    async fn an_adoption_tries_further_editions_until_one_keeps_every_recorded_file() {
        let server = home_editions_served(home_vinyl_listing(&["Hidden Outro"])).await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let album =
            seed_artist_with_album(&storage, HOME.artist, HOME.release_group, HOME.title).await;
        store_home_standard(&storage, album.id).await;
        let outro = storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 13,
                title: "Hidden Outro".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("the track only the vinyl edition lists is stored");
        let recorded = record_home_file(&storage, &dir, &outro, "13 - Hidden Outro.flac").await;
        let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);
        let item = enqueue_edition_review(&storage, &HOME, &unit).await;

        let adopted = pipeline
            .adopt(&item, &edition_candidate(&HOME), Timestamp::now())
            .await
            .as_ref()
            .map(adoption_summary)
            .map_err(|refused| format!("{refused:?}"));

        assert_eq!(
            (
                Ok((1, true, false)),
                Some(HOME_VINYL.to_owned()),
                Some((2, 2)),
                Some((1, 13)),
                Some(outro.id),
            ),
            (
                adopted,
                album_release(&storage, album.id).await,
                recorded_slot(&storage, &unit[0]).await,
                recorded_slot(&storage, &recorded).await,
                recorded_track(&storage, &recorded).await,
            ),
            "the tagged Edition Collector lands the remix but lacks the recorded Hidden \
             Outro, so the choice goes on to the vinyl edition, which lists both",
        );
    }

    #[derive(Default)]
    struct ArtistLookupGate {
        lookups: AtomicUsize,
        first_entered: Notify,
        release: Notify,
    }

    impl ArtistLookupGate {
        async fn run_while_held<F>(&self, mut second: F) -> F::Output
        where
            F: Future + Send + Unpin,
            F::Output: Send,
        {
            tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, self.first_entered.notified())
                .await
                .expect("the first adoption reaches its artist lookup");
            // Taking turns, the second adoption cannot finish inside the
            // window, so the window elapsing is the success case; one running
            // beside the held adoption passes its own artist check in
            // milliseconds.
            let early = tokio::time::timeout(SECOND_ADOPTION_WINDOW, &mut second).await;
            self.release.notify_one();
            match early {
                Ok(output) => output,
                Err(_elapsed) => tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, second)
                    .await
                    .expect("the second adoption ends once the held one ends"),
            }
        }
    }

    fn gated_artist_music(gate: Arc<ArtistLookupGate>) -> FakeMusicMetadataProvider {
        music_records(true).before_each_call(Arc::new(move |call| {
            let gate = Arc::clone(&gate);
            Box::pin(async move {
                assert_never_searched_or_browsed(call);
                if call == MusicCall::Artist && gate.lookups.fetch_add(1, Ordering::SeqCst) == 0 {
                    gate.first_entered.notify_one();
                    gate.release.notified().await;
                }
            })
        }))
    }

    async fn records_its_file(storage: &Storage, unit: &ScanUnit) -> bool {
        let file = unit.files.first().expect("the unit's track file");
        storage
            .track_files()
            .by_path(file)
            .await
            .expect("by_path")
            .is_some()
    }

    // Two review Adopts naming albums of one artist the library lacks, decided
    // at once: the second waits for the first, finds the artist it added and
    // adopts into it, instead of both finding the artist missing and the second
    // add failing on the stored one.
    #[tokio::test]
    async fn concurrent_review_adopts_naming_one_new_artist_both_record_their_files() {
        use cider_api::ScanReviewExecutor as _;

        let gate = Arc::new(ArtistLookupGate::default());
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(gated_artist_music(Arc::clone(&gate)))).await;
        let album = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let zenith = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
        let album_pick = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
        let zenith_pick = format!("mbid:{ARTIST_MB}:{OTHER_RELEASE_GROUP_MB}");
        let album_item = review_row(
            &storage,
            ReviewMedia::Music,
            &album.key,
            stored_listing(&[&album_pick]),
            1_000,
        )
        .await;
        let zenith_item = review_row(
            &storage,
            ReviewMedia::Music,
            &zenith.key,
            stored_listing(&[&zenith_pick]),
            1_000,
        )
        .await;
        let now = Timestamp::now();

        let album_pick = candidate_ref(&album_pick);
        let zenith_pick = candidate_ref(&zenith_pick);
        let (first, second) = tokio::join!(
            pipeline.adopt(&album_item, &album_pick, now),
            gate.run_while_held(pipeline.adopt(&zenith_item, &zenith_pick, now)),
        );

        assert!(
            matches!((&first, &second), (Ok(_), Ok(_))),
            "both adoptions succeed: {first:?}, {second:?}",
        );
        assert_eq!(
            (1, true, true),
            (
                storage.artists().list().await.expect("artists").len(),
                records_its_file(&storage, &album).await,
                records_its_file(&storage, &zenith).await,
            ),
            "one artist holds both adopted albums, and both units' track files are recorded",
        );
    }

    // A review Adopt sent while the scan adopts an album of the same new artist
    // waits for that adoption, finds the artist it added and adopts into it.
    #[tokio::test]
    async fn a_review_adopt_during_a_scan_adoption_waits_for_it_and_both_record_their_files() {
        use cider_api::ScanReviewExecutor as _;

        let gate = Arc::new(ArtistLookupGate::default());
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(gated_artist_music(Arc::clone(&gate)))).await;
        let album = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let zenith = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
        let zenith_pick = format!("mbid:{ARTIST_MB}:{OTHER_RELEASE_GROUP_MB}");
        let zenith_item = review_row(
            &storage,
            ReviewMedia::Music,
            &zenith.key,
            stored_listing(&[&zenith_pick]),
            1_000,
        )
        .await;

        let zenith_pick = candidate_ref(&zenith_pick);
        let (scanned, reviewed) = tokio::join!(
            pipeline.process(&album, 1_000),
            gate.run_while_held(pipeline.adopt(&zenith_item, &zenith_pick, Timestamp::now())),
        );

        assert!(
            matches!((&scanned, &reviewed), (Ok(UnitVerdict::Confident), Ok(_))),
            "the scan adopts its unit and the review Adopt succeeds: {scanned:?}, {reviewed:?}",
        );
        assert_eq!(
            (1, true, true),
            (
                storage.artists().list().await.expect("artists").len(),
                records_its_file(&storage, &album).await,
                records_its_file(&storage, &zenith).await,
            ),
            "one artist holds both adopted albums, and both units' track files are recorded",
        );
    }

    fn stage_gap_unit_holding_another_albums_file(dir: &TempDir) -> ScanUnit {
        let unit = stage_unit_tagged_for(
            dir,
            GAP_MUSIC_ALBUM,
            2019,
            OTHER_MUSIC_ALBUM,
            OTHER_RELEASE_GROUP_MB,
        );
        // A title no album's tracklist lists, so the file lands on no track; its album tag
        // names another album and no release group holds the confident pick back.
        write_flac_by(
            Path::new(&unit.files[0]),
            "Elsewhere",
            MUSIC_ARTIST,
            OTHER_MUSIC_ALBUM,
        );
        unit
    }

    // A confident unit none of whose files matches a track of its album adopts
    // nothing: it goes to review carrying its match first and then the other
    // candidates the search offered (here the album its file is tagged for),
    // never counted confident and searched again on every rescan.
    #[tokio::test]
    async fn a_confident_unit_that_records_no_file_goes_to_review_with_its_match() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_gap_unit_holding_another_albums_file(&dir);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "a confident unit that records no file is not counted confident",
        );
        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        let candidates: serde_json::Value =
            serde_json::from_str(&row.candidates).expect("candidates json");
        assert_eq!(
            serde_json::json!([
                {
                    "id": format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
                    "title": GAP_MUSIC_ALBUM,
                    "artist": MUSIC_ARTIST,
                    "year": 2019,
                    "poster_url": cover_art(GAP_RELEASE_GROUP_MB),
                    "score": 1.0,
                    "release_type": "Album",
                    "why": { "artist": "matches", "title": "matches", "year": "matches" },
                },
                {
                    "id": format!("mbid:{ARTIST_MB}:{OTHER_RELEASE_GROUP_MB}"),
                    "title": OTHER_MUSIC_ALBUM,
                    "artist": MUSIC_ARTIST,
                    "year": 2021,
                    "poster_url": cover_art(OTHER_RELEASE_GROUP_MB),
                    "score": 1.0,
                    "release_type": "Album",
                    "why": { "artist": "matches", "title": "matches", "year": "differs" },
                },
            ]),
            candidates,
            "the review row carries the confident match with its score, then the album the \
             unit's file's album tag names, scored by that name",
        );
    }

    #[tokio::test]
    async fn a_confident_unit_whose_files_are_tagged_for_another_album_keeps_why_on_its_row() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_gap_unit_holding_another_albums_file(&dir);

        pipeline.process(&unit, 1_000).await.expect("music pass");

        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        let refusal = row.last_refusal.map(|refusal| {
            (
                refusal.message,
                refusal.refused_at,
                refusal.candidate_id,
                serde_json::from_str::<serde_json::Value>(&refusal.files).expect("files json"),
            )
        });
        assert_eq!(
            Some((
                "no file in the folder was recorded on the chosen album: its tags name another \
                 album (1 file): \"01 - Track.flac\""
                    .to_owned(),
                1_000,
                format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
                serde_json::json!([{
                    "file": "01 - Track.flac",
                    "reason": "its tags name another album",
                    "cause": "tagged_for_another_album",
                }]),
            )),
            refusal,
            "the row keeps the refusal of its confident match, naming the file and its cause",
        );
    }

    #[tokio::test]
    async fn a_confident_unit_recorded_in_part_on_a_rescan_keeps_no_earlier_refusal() {
        let (pipeline, storage, dir) = music_harness().await;
        let mut unit = stage_gap_unit_holding_another_albums_file(&dir);
        pipeline
            .process(&unit, 1_000)
            .await
            .expect("first music pass");
        let key = unit.key.clone();
        let first = storage
            .scan_review_items()
            .by_path(&key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        assert!(
            first.last_refusal.is_some(),
            "the first pass keeps its refusal"
        );

        // The operator fixes the file's tags; the folder also holds one file no
        // track of the album lists, so the rescan records the unit in part.
        write_flac_track(
            Path::new(&unit.files[0]),
            GAP_MUSIC_ALBUM,
            GAP_RELEASE_GROUP_MB,
        );
        let other = unit.key_path().join("02 - Other.flac");
        write_flac_numbered(&other, 2, "Other", GAP_MUSIC_ALBUM, GAP_RELEASE_GROUP_MB);
        unit.files.push(utf8(&other));
        let verdict = pipeline
            .process(&unit, 2_000)
            .await
            .expect("second music pass");

        let row = storage
            .scan_review_items()
            .by_path(&key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        assert_eq!(
            (UnitVerdict::NeedsReview, None),
            (verdict, row.last_refusal.map(|refusal| refusal.message)),
            "a unit the rescan recorded in part keeps no refusal, so Adopt stays on for its pick",
        );
    }

    // Every outcome that leaves a file unrecorded names the file and why; the
    // outcomes that record the file name nothing.
    #[test]
    fn an_unrecorded_file_is_named_with_why() {
        use cider_import::music::{LandedTrack, MusicImportOutcome};

        use cider_api::UnrecordedCause;

        use super::Unrecorded;

        let landed = LandedTrack {
            track_id: 1,
            disc: 1,
            track: 1,
            title: "Track".to_owned(),
            artist: None,
            path: "/i.flac".to_owned(),
            source: "/i.flac".to_owned(),
            size_bytes: 1,
            quality: None,
        };
        let outcomes = [
            MusicImportOutcome::Imported {
                album_id: 1,
                landed: landed.clone(),
            },
            MusicImportOutcome::SkippedIdentical {
                album_id: 1,
                landed,
            },
            MusicImportOutcome::Conflict {
                album_id: 1,
                source: "/c.flac".to_owned(),
                destination: "/d.flac".to_owned(),
            },
            MusicImportOutcome::NoTrackMatch {
                source: "/n.flac".to_owned(),
            },
            MusicImportOutcome::ContestedSlot {
                album_id: 1,
                track_id: 1,
                source: "/h.flac".to_owned(),
                duration_ms: None,
                held: true,
            },
            MusicImportOutcome::ContestedSlot {
                album_id: 1,
                track_id: 1,
                source: "/y.flac".to_owned(),
                duration_ms: None,
                held: false,
            },
            MusicImportOutcome::RecordedOnAnotherAlbum {
                album_id: 1,
                source: "/o.flac".to_owned(),
            },
            MusicImportOutcome::TaggedForAnotherAlbum {
                album_id: 1,
                source: "/t.flac".to_owned(),
            },
            MusicImportOutcome::SkippedNonUtf8Path {
                path: "/u.flac".to_owned(),
            },
        ];
        assert_eq!(
            vec![
                None,
                None,
                Some(Unrecorded {
                    file: "/c.flac",
                    cause: UnrecordedCause::Conflict,
                }),
                Some(Unrecorded {
                    file: "/n.flac",
                    cause: UnrecordedCause::NoTrack,
                }),
                Some(Unrecorded {
                    file: "/h.flac",
                    cause: UnrecordedCause::HeldTrack,
                }),
                Some(Unrecorded {
                    file: "/y.flac",
                    cause: UnrecordedCause::CompetingClaim,
                }),
                Some(Unrecorded {
                    file: "/o.flac",
                    cause: UnrecordedCause::OnAnotherAlbum,
                }),
                Some(Unrecorded {
                    file: "/t.flac",
                    cause: UnrecordedCause::TaggedForAnotherAlbum,
                }),
                Some(Unrecorded {
                    file: "/u.flac",
                    cause: UnrecordedCause::NonUtf8Path,
                }),
            ],
            outcomes
                .iter()
                .map(super::unrecorded_file)
                .collect::<Vec<_>>(),
        );
    }

    // A confident unit one of whose files matches no track of its album goes to
    // review with its match, never counted confident, and its album stays
    // unmonitored.
    #[tokio::test]
    async fn a_confident_unit_leaving_a_file_unrecorded_goes_to_review_unmonitored() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_unit_with_an_unmatched_file(&dir);
        let flac = unit
            .files
            .first()
            .cloned()
            .expect("the matching track file");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "a unit the adoption could not record whole is not counted confident",
        );
        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        let candidates: serde_json::Value =
            serde_json::from_str(&row.candidates).expect("candidates json");
        assert_eq!(
            (
                ReviewStatus::Pending,
                serde_json::json!([{
                    "id": format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"),
                    "title": MUSIC_ALBUM,
                    "artist": MUSIC_ARTIST,
                    "year": 2020,
                    "poster_url": cover_art(RELEASE_GROUP_MB),
                    "score": 1.0,
                    "release_type": "Album",
                    "why": { "artist": "matches", "title": "matches", "year": "matches" },
                }]),
            ),
            (row.state, candidates),
            "the review row is pending with the confident match, so no rescan searches the unit again",
        );
        assert!(
            storage
                .track_files()
                .by_path(&flac)
                .await
                .expect("by_path")
                .is_some(),
            "the matching file was recorded",
        );
        let album = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the adoption added the album");
        assert_eq!(
            flag_map(&[(MUSIC_ALBUM, false)]),
            monitored_albums(&storage, album.artist_id).await,
            "the album stays unmonitored",
        );
    }

    #[tokio::test]
    async fn a_confident_adopt_leaving_its_album_incomplete_keeps_the_album_unmonitored() {
        let (pipeline, storage, dir) = music_harness().await;
        let album = seed_album_with_tracks(&storage, &["Track", "Second"]).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (
                UnitVerdict::Confident,
                true,
                flag_map(&[(MUSIC_ALBUM, false)])
            ),
            (
                verdict,
                records_every_file(&storage, &unit).await,
                monitored_albums(&storage, album.artist_id).await,
            ),
            "the folder's one file is recorded, and the second track, still without a file, \
             keeps the album unmonitored",
        );
    }

    #[tokio::test]
    async fn a_confident_adopt_missing_only_an_optional_track_monitors_the_album() {
        let (pipeline, storage, dir) = music_harness().await;
        let album = seed_album_with_tracks(&storage, &["Track", "Bonus"]).await;
        let bonus = storage
            .tracks()
            .by_album(album.id)
            .await
            .expect("tracks")
            .into_iter()
            .find(|track| track.title == "Bonus")
            .expect("the bonus track");
        storage
            .tracks()
            .mark_edition_extras(album.id, &[bonus.id], Timestamp::now())
            .await
            .expect("mark the bonus track optional");
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::Confident, flag_map(&[(MUSIC_ALBUM, true)])),
            (verdict, monitored_albums(&storage, album.artist_id).await),
            "an optional track without a file never withholds the album's monitoring",
        );
    }

    #[tokio::test]
    async fn a_confident_adopt_recording_every_track_monitors_the_album() {
        let (pipeline, storage, dir) = music_harness().await;
        let album = seed_album_with_tracks(&storage, &["Track", "Second"]).await;
        let mut unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let second = unit.key_path().join("02 - Second.flac");
        write_flac_numbered(&second, 2, "Second", MUSIC_ALBUM, RELEASE_GROUP_MB);
        unit.files.push(utf8(&second));

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (
                UnitVerdict::Confident,
                true,
                flag_map(&[(MUSIC_ALBUM, true)])
            ),
            (
                verdict,
                records_every_file(&storage, &unit).await,
                monitored_albums(&storage, album.artist_id).await,
            ),
            "both tracks hold a file from the folder, so the album turns monitored",
        );
    }

    // A review Adopt of a unit whose every file another album records is refused
    // with the 422 saying no file matched the chosen album, and leaves no album
    // behind.
    #[tokio::test]
    async fn review_adopt_whose_files_are_recorded_on_another_album_answers_422() {
        use axum::response::IntoResponse as _;
        use cider_api::ScanReviewExecutor as _;
        use cider_common::error::CiderError;
        use cider_storage::NewTrackFile;
        use serde_json::Value;

        let (pipeline, storage, dir) = music_harness().await;
        let other_unit = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
        pipeline
            .process(&other_unit, 1_000)
            .await
            .expect("the other album's scan");
        let other = storage
            .albums()
            .by_mb_id(&mbid(OTHER_RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the scan added the other album");
        let other_track = storage
            .tracks()
            .by_album(other.id)
            .await
            .expect("tracks")
            .remove(0);
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let flac = unit.files.first().cloned().expect("the staged track file");
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: other_track.id,
                path: flac.clone(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: Timestamp::now(),
                grab_id: None,
            })
            .await
            .expect("the other album records the unit's file");
        let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            2_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("an adopt that records nothing on the chosen album is refused");
        let response = CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({
                    "code": "unprocessable",
                    "message": "no file in the folder was recorded on the chosen album: \
                                another album records it (1 file): \"01 - Track.flac\"",
                }),
                None,
            ),
            (
                status,
                body,
                storage
                    .albums()
                    .by_mb_id(&mbid(RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "the refused adopt says why and leaves no album behind",
        );
    }

    // A second copy of an adopted album, in a folder of its own, is deleted
    // with that folder: the unit counts confident, its track keeps its one
    // file, and the album keeps the flag the operator gave it.
    #[tokio::test]
    async fn a_second_copy_of_an_adopted_album_is_removed_with_its_folder_and_keeps_its_flag() {
        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        write_flac_lasting(Path::new(&first_scan.files[0]), 200_000, 1, "Track");
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let album = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the first scan added the album");
        storage
            .albums()
            .set_monitored(album.id, false)
            .await
            .expect("the operator unmonitors the album");
        let copy_dir = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join(MUSIC_ALBUM);
        fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
        let copy = copy_dir.join("01 Track.flac");
        write_flac_lasting(&copy, 200_000, 1, "Track");
        let unit = ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&copy_dir),
            files: vec![utf8(&copy)],
        };

        let verdict = pipeline.process(&unit, 2_000).await.expect("rescan");

        let track = storage
            .tracks()
            .by_album(album.id)
            .await
            .expect("tracks")
            .remove(0);
        assert_eq!(
            (UnitVerdict::Confident, false, 1, Some(false), false),
            (
                verdict,
                copy_dir.exists(),
                storage
                    .track_files()
                    .by_track(track.id)
                    .await
                    .expect("files")
                    .len(),
                storage
                    .albums()
                    .by_id(album.id)
                    .await
                    .expect("by_id")
                    .map(|album| album.monitored),
                storage
                    .scan_review_items()
                    .by_path(&unit.key)
                    .await
                    .expect("by_path")
                    .is_some(),
            ),
            "the copy and its folder go, no review row is written; its track keeps one file \
             and the album its flag",
        );
    }

    // The artist and the album an adoption added for a unit it then records no
    // file of are removed again: the scan leaves no row without files behind.
    #[tokio::test]
    async fn an_artist_and_album_added_for_an_adoption_that_records_no_file_are_removed_again() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_gap_unit_holding_another_albums_file(&dir);

        pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (0, None),
            (
                storage.artists().list().await.expect("artists").len(),
                storage
                    .albums()
                    .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "the artist and the album added for the adoption are both gone again",
        );
    }

    #[tokio::test]
    async fn an_album_added_under_a_stored_artist_and_removed_again_records_no_release_group() {
        let (pipeline, storage, dir) = music_harness().await;
        let artist = seed_artist(&storage, ARTIST_MB, MUSIC_ARTIST).await;

        pipeline
            .process(&stage_gap_unit_holding_another_albums_file(&dir), 1_000)
            .await
            .expect("music pass");

        assert_eq!(
            (vec![artist.id], None, Vec::<MbId>::new()),
            (
                storage
                    .artists()
                    .list()
                    .await
                    .expect("artists")
                    .into_iter()
                    .map(|stored| stored.id)
                    .collect::<Vec<_>>(),
                storage
                    .albums()
                    .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
                storage
                    .albums()
                    .deleted_release_groups(artist.id)
                    .await
                    .expect("the artist's deleted groups"),
            ),
            "the stored artist stays, the album the adoption added is gone again, and no \
             release group is recorded as deleted",
        );
    }

    fn added(media: MediaType, id: i64) -> LibraryChange {
        LibraryChange::new(media, LibraryChangeAction::Added, id)
    }

    #[tokio::test]
    async fn a_movie_the_scan_adds_is_told_to_open_lists() {
        let server = MockServer::start().await;
        let library = Arc::new(RecordingLibrary::default());
        let (pipeline, storage, dir) = movie_harness_telling(&server, library.clone()).await;

        pipeline
            .process(&stage_movie_unit(&dir), 1_000)
            .await
            .expect("process movie unit");

        let movie = storage
            .movies()
            .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb id"))
            .await
            .expect("by_tmdb_id")
            .expect("the scan added the movie");
        assert_eq!(
            vec![added(MediaType::Movies, movie.id)],
            library.told(),
            "the movie the scan added is told to open lists once",
        );
    }

    #[tokio::test]
    async fn a_file_the_scan_adopts_onto_a_held_movie_is_told_to_its_open_page() {
        let server = MockServer::start().await;
        let library = Arc::new(RecordingLibrary::default());
        let (pipeline, storage, dir) = movie_harness_telling(&server, library.clone()).await;
        add_movie_manually(&storage).await;

        pipeline
            .process(&stage_movie_unit(&dir), 1_000)
            .await
            .expect("process movie unit");

        assert_eq!(
            vec![LibraryChange::new(
                MediaType::Movies,
                LibraryChangeAction::Changed,
                1,
            )],
            library.told(),
        );
    }

    #[tokio::test]
    async fn a_series_the_scan_adds_is_told_to_open_lists() {
        let library = Arc::new(RecordingLibrary::default());
        let (pipeline, storage, dir) =
            tv_harness_telling(Box::new(confident(vec![episode(1, 1)])), library.clone()).await;
        let series_dir = dir.path().join("tv").join("Show (2019)");
        let season_dir = series_dir.join("Season 01");
        fs::create_dir_all(&season_dir).expect("mkdir season");
        let mkv = season_dir.join("S01E01 - Title.mkv");
        fs::write(&mkv, b"x").expect("write episode file");

        pipeline
            .process(
                &ScanUnit {
                    media_type: MediaType::Tv,
                    key: utf8(&series_dir),
                    files: vec![utf8(&mkv)],
                },
                1_000,
            )
            .await
            .expect("process tv unit");

        let series = storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .expect("the scan added the series");
        assert_eq!(
            vec![added(MediaType::Tv, series.id)],
            library.told(),
            "the series the scan added is told to open lists once",
        );
    }

    #[tokio::test]
    async fn an_artist_the_scan_adds_for_an_adopted_album_is_told_to_open_lists() {
        let library = Arc::new(RecordingLibrary::default());
        let (pipeline, storage, dir) =
            music_harness_telling(Box::new(fake_music()), library.clone()).await;

        pipeline
            .process(
                &stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
                1_000,
            )
            .await
            .expect("music pass");

        let artist = storage
            .artists()
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .expect("the scan added the artist");
        assert_eq!(
            vec![added(MediaType::Music, artist.id)],
            library.told(),
            "the artist the scan added is told to open lists once",
        );
    }

    #[tokio::test]
    async fn an_artist_the_scan_adds_takes_the_default_profile_not_the_first_listed() {
        let (pipeline, storage, dir) = music_harness().await;

        pipeline
            .process(
                &stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
                1_000,
            )
            .await
            .expect("music pass");

        let artist = storage
            .artists()
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .expect("the scan added the artist");
        let profiles = storage.metadata_profiles();
        let default = profiles.default_profile().await.expect("the default");
        let first = profiles.list().await.expect("profiles")[0].id;
        assert_eq!(
            (default.id, false),
            (artist.metadata_profile_id, default.id == first),
            "the scan adds the artist on the default profile, which is not the first listed",
        );
    }

    #[tokio::test]
    async fn an_album_the_scan_adds_under_a_stored_artist_names_that_artist_to_open_lists() {
        let library = Arc::new(RecordingLibrary::default());
        let (pipeline, storage, dir) =
            music_harness_telling(Box::new(fake_music()), library.clone()).await;
        let artist = seed_artist(&storage, ARTIST_MB, MUSIC_ARTIST).await;

        pipeline
            .process(
                &stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
                1_000,
            )
            .await
            .expect("music pass");

        assert_eq!(
            (vec![added(MediaType::Music, artist.id)], 1),
            (
                library.told(),
                storage.artists().list().await.expect("artists").len(),
            ),
            "the album added under the stored artist names it once, and no artist is added",
        );
    }

    #[tokio::test]
    async fn rows_an_adoption_added_and_removed_again_are_told_to_no_one() {
        let library = Arc::new(RecordingLibrary::default());
        let (pipeline, _storage, dir) =
            music_harness_telling(Box::new(fake_music()), library.clone()).await;

        pipeline
            .process(&stage_gap_unit_holding_another_albums_file(&dir), 1_000)
            .await
            .expect("music pass");

        assert_eq!(
            Vec::<LibraryChange>::new(),
            library.told(),
            "rows the adoption removed again are told to no one",
        );
    }

    const FIRST_RELEASE_GROUP_MB: &str = "f1a2b3c4-d5e6-4f70-8192-a3b4c5d6e7f8";
    const SECOND_RELEASE_GROUP_MB: &str = "f2a3b4c5-d6e7-4081-92a3-b4c5d6e7f809";

    struct Listed {
        album: &'static str,
        track: &'static str,
    }

    fn listing(title: &str) -> Vec<TrackMetadata> {
        vec![TrackMetadata {
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: title.to_owned(),
            artist_credit: MUSIC_ARTIST.to_owned(),
            duration_ms: None,
        }]
    }

    fn two_release_groups(first: &Listed, second: &Listed) -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new()
            .with_artist(music_artist())
            .with_release_group_hits(vec![
                release_group_hit(FIRST_RELEASE_GROUP_MB, first.album, 2020),
                release_group_hit(SECOND_RELEASE_GROUP_MB, second.album, 2020),
            ])
            .with_release_groups(
                &mbid(ARTIST_MB),
                vec![
                    album_record(FIRST_RELEASE_GROUP_MB, first.album, 2020),
                    album_record(SECOND_RELEASE_GROUP_MB, second.album, 2020),
                ],
            )
            .with_tracks(&mbid(FIRST_RELEASE_GROUP_MB), listing(first.track))
            .with_tracks(&mbid(SECOND_RELEASE_GROUP_MB), listing(second.track))
    }

    // MusicBrainz often lists one album twice under one title, so neither is a
    // confident match.
    fn twin_release_groups(
        first_track: &'static str,
        second_track: &'static str,
    ) -> FakeMusicMetadataProvider {
        two_release_groups(
            &Listed {
                album: MUSIC_ALBUM,
                track: first_track,
            },
            &Listed {
                album: MUSIC_ALBUM,
                track: second_track,
            },
        )
    }

    fn stage_unit_titled(dir: &TempDir, title: &str) -> ScanUnit {
        stage_folder_titled(dir, &format!("{MUSIC_ALBUM} (2020)"), title)
    }

    // A file carrying no release-group tag, so neither candidate is the tagged one.
    fn stage_folder_titled(dir: &TempDir, folder: &str, title: &str) -> ScanUnit {
        let album_dir = dir.path().join("music").join(MUSIC_ARTIST).join(folder);
        fs::create_dir_all(&album_dir).expect("mkdir album");
        let flac = album_dir.join(format!("01 - {title}.flac"));
        media_files::write_tagged_flac(
            &flac,
            None,
            &AudioTags {
                track: Some(1),
                title: Some(title),
                artist: Some(MUSIC_ARTIST),
                album: Some(MUSIC_ALBUM),
                ..AudioTags::default()
            },
        );
        ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&album_dir),
            files: vec![utf8(&flac)],
        }
    }

    async fn files_per_release_group(storage: &Storage) -> [Option<usize>; 2] {
        let mut counted = [None, None];
        for (slot, release_group) in counted
            .iter_mut()
            .zip([FIRST_RELEASE_GROUP_MB, SECOND_RELEASE_GROUP_MB])
        {
            if let Some(album) = storage
                .albums()
                .by_mb_id(&mbid(release_group))
                .await
                .expect("by_mb_id")
            {
                let mut files = 0;
                for track in storage.tracks().by_album(album.id).await.expect("tracks") {
                    files += storage
                        .track_files()
                        .by_track(track.id)
                        .await
                        .expect("files")
                        .len();
                }
                *slot = Some(files);
            }
        }
        counted
    }

    async fn review_candidate_ids(storage: &Storage, unit: &ScanUnit) -> Option<Vec<String>> {
        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")?;
        let candidates: Vec<serde_json::Value> =
            serde_json::from_str(&row.candidates).expect("candidates json");
        Some(
            candidates
                .iter()
                .map(|candidate| candidate["id"].as_str().expect("an id").to_owned())
                .collect(),
        )
    }

    fn music_candidate(release_group: &str) -> String {
        format!("mbid:{ARTIST_MB}:{release_group}")
    }

    // A pending row listing the two release groups, as an earlier scan left it.
    async fn twin_review_row(storage: &Storage, unit: &ScanUnit) -> i64 {
        let candidates: Vec<serde_json::Value> = [FIRST_RELEASE_GROUP_MB, SECOND_RELEASE_GROUP_MB]
            .into_iter()
            .map(|release_group| {
                serde_json::json!({
                    "id": music_candidate(release_group),
                    "title": MUSIC_ALBUM,
                    "artist": MUSIC_ARTIST,
                    "score": 1.0,
                })
            })
            .collect();
        review_row(
            storage,
            ReviewMedia::Music,
            &unit.key,
            serde_json::Value::from(candidates).to_string(),
            1_000,
        )
        .await
        .id
    }

    async fn rejudge(pipeline: CiderScanPipeline) -> Rejudged {
        Arc::new(pipeline)
            .rejudge_pending_reviews()
            .await
            .expect("the pass runs")
    }

    // The pending music rows a pass starting now would judge.
    async fn due_rows(storage: &Storage) -> Vec<i64> {
        storage
            .scan_review_items()
            .due_pending(
                ReviewMedia::Music,
                (Timestamp::now() - super::REJUDGE_AFTER).as_second(),
            )
            .await
            .expect("the due rows")
    }

    async fn review_state_of(storage: &Storage, id: i64) -> ReviewStatus {
        storage
            .scan_review_items()
            .get(id)
            .await
            .expect("get")
            .expect("the row")
            .state
    }

    #[tokio::test]
    async fn the_rejudge_pass_settles_a_pending_duplicate_row() {
        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        write_flac_lasting(Path::new(&first_scan.files[0]), 200_000, 1, "Track");
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let copy_dir = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join(MUSIC_ALBUM);
        fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
        write_flac_lasting(&copy_dir.join("01 Track.flac"), 200_000, 1, "Track");
        let candidate = serde_json::json!([{
            "id": format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"),
            "title": MUSIC_ALBUM,
            "artist": MUSIC_ARTIST,
            "score": 1.0,
        }]);
        let row = review_row(
            &storage,
            ReviewMedia::Music,
            copy_dir.to_string_lossy(),
            candidate.to_string(),
            2_000,
        )
        .await
        .id;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;
        let album = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the first scan added the album");
        let track = storage
            .tracks()
            .by_album(album.id)
            .await
            .expect("tracks")
            .remove(0);

        assert_eq!(
            (
                1,
                ReviewStatus::Adopted,
                false,
                vec![first_scan.files[0].clone()]
            ),
            (
                tally.adopted,
                review_state_of(&storage, row).await,
                copy_dir.exists(),
                storage
                    .track_files()
                    .by_track(track.id)
                    .await
                    .expect("files")
                    .into_iter()
                    .map(|file| file.path)
                    .collect::<Vec<_>>(),
            ),
            "the pending copy is proven by its held track, adopted, deleted with its folder, \
             and its row resolved",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_adopts_a_proven_row_keeps_an_unproven_one_and_never_touches_a_resolved_one()
     {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let proven = twin_review_row(
            &storage,
            &stage_folder_titled(&dir, "Album (2020)", "Track"),
        )
        .await;
        let unproven = twin_review_row(
            &storage,
            &stage_folder_titled(&dir, "Album (2021)", "Elsewhere"),
        )
        .await;
        let resolved_unit = stage_folder_titled(&dir, "Album (2019)", "Track");
        let resolved = twin_review_row(&storage, &resolved_unit).await;
        storage
            .scan_review_items()
            .resolve(resolved, ReviewStatus::Skipped, 1_500)
            .await
            .expect("skip the row");
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 1,
                    kept: 1,
                    unjudged: 0,
                },
                [
                    ReviewStatus::Adopted,
                    ReviewStatus::Pending,
                    ReviewStatus::Skipped,
                ],
                Vec::<i64>::new(),
                [None, Some(1)],
                false,
            ),
            (
                tally,
                [
                    review_state_of(&storage, proven).await,
                    review_state_of(&storage, unproven).await,
                    review_state_of(&storage, resolved).await,
                ],
                due_rows(&storage).await,
                files_per_release_group(&storage).await,
                storage
                    .track_files()
                    .by_path(&resolved_unit.files[0])
                    .await
                    .expect("by_path")
                    .is_some(),
            ),
            "the proven row is adopted onto its second candidate and resolved, the unproven one \
             stays pending and stamped, and the skipped row's file stays unrecorded",
        );
    }

    #[tokio::test]
    async fn a_reopened_skipped_row_is_judged_by_the_next_pass_and_one_whose_folder_is_gone_settles_back()
     {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let proven = twin_review_row(
            &storage,
            &stage_folder_titled(&dir, "Album (2020)", "Track"),
        )
        .await;
        let gone_unit = stage_folder_titled(&dir, "Album (2021)", "Track");
        let gone = twin_review_row(&storage, &gone_unit).await;
        for row in [proven, gone] {
            storage
                .scan_review_items()
                .resolve(row, ReviewStatus::Skipped, 1_500)
                .await
                .expect("skip the row");
        }
        fs::remove_dir_all(&gone_unit.key).expect("the skipped folder goes");
        cider_storage::test_util::reopen_skipped_music_reviews(&storage).await;

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 1,
                    adopted: 1,
                    kept: 0,
                    unjudged: 0,
                },
                [ReviewStatus::Adopted, ReviewStatus::Skipped],
            ),
            (
                tally,
                [
                    review_state_of(&storage, proven).await,
                    review_state_of(&storage, gone).await,
                ],
            ),
            "the upgrade's re-opened rows are judged by the next pass: the proven one is \
             adopted, and the one whose folder is gone settles back to skipped",
        );
    }

    #[tokio::test]
    async fn a_row_the_provider_does_not_answer_for_stays_unjudged_for_the_next_pass() {
        let (pipeline, storage, dir) = music_harness_with(Box::new(
            twin_release_groups("Intro", "Track")
                .failing(MusicCall::Editions, FakeFailure::RateLimited),
        ))
        .await;
        let row = twin_review_row(
            &storage,
            &stage_folder_titled(&dir, "Album (2020)", "Track"),
        )
        .await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 0,
                    unjudged: 1,
                },
                ReviewStatus::Pending,
                vec![row],
            ),
            (
                tally,
                review_state_of(&storage, row).await,
                due_rows(&storage).await,
            ),
            "a rate-limited proof leaves the row pending and unjudged for the next pass",
        );
    }

    // The proof reads only editions, so a failing artist lookup fails the Adopt
    // alone.
    async fn rejudge_with_adopt_failing(
        failure: FakeFailure,
    ) -> (Rejudged, ReviewStatus, Vec<i64>, Option<bool>) {
        let (pipeline, storage, dir) = music_harness_with(Box::new(
            twin_release_groups("Intro", "Track").failing(MusicCall::Artist, failure),
        ))
        .await;
        let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;

        (
            tally,
            review_state_of(&storage, row).await,
            due_rows(&storage).await,
            storage
                .scan_review_items()
                .get(row)
                .await
                .expect("get")
                .expect("the row")
                .last_refusal
                .map(|refusal| refusal.retryable),
        )
    }

    #[tokio::test]
    async fn a_proven_row_whose_adopt_the_provider_does_not_answer_stays_unjudged() {
        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 0,
                    unjudged: 1,
                },
                ReviewStatus::Pending,
                vec![1],
                Some(true),
            ),
            rejudge_with_adopt_failing(FakeFailure::RateLimited).await,
            "a 5xx Adopt after a passed proof leaves the row pending and unstamped, its \
             refusal kept as retryable",
        );
    }

    #[tokio::test]
    async fn a_proven_row_whose_adopt_is_refused_is_kept_with_its_refusal() {
        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 1,
                    unjudged: 0,
                },
                ReviewStatus::Pending,
                Vec::<i64>::new(),
                Some(false),
            ),
            rejudge_with_adopt_failing(FakeFailure::NotFound).await,
            "a 4xx Adopt after a passed proof keeps the row pending and stamped, its refusal \
             kept as not retryable",
        );
    }

    #[tokio::test]
    async fn a_row_the_operator_skips_while_the_pass_proves_it_keeps_the_skip() {
        let decided: Arc<OnceLock<(Storage, i64)>> = Arc::new(OnceLock::new());
        let hook = Arc::clone(&decided);
        let provider =
            twin_release_groups("Intro", "Track").before_each_call(Arc::new(move |call| {
                let decided = Arc::clone(&hook);
                Box::pin(async move {
                    if let (MusicCall::Editions, Some((storage, row))) = (call, decided.get()) {
                        storage
                            .scan_review_items()
                            .resolve(*row, ReviewStatus::Skipped, 1_500)
                            .await
                            .expect("the operator skips the row");
                    }
                })
            }));
        let (pipeline, storage, dir) = music_harness_with(Box::new(provider)).await;
        let unit = stage_folder_titled(&dir, "Album (2020)", "Track");
        let row = twin_review_row(&storage, &unit).await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;
        assert!(
            decided.set((storage.clone(), row)).is_ok(),
            "the double is handed the row once",
        );

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 1,
                    unjudged: 0,
                },
                ReviewStatus::Skipped,
                false,
            ),
            (
                tally,
                review_state_of(&storage, row).await,
                storage
                    .track_files()
                    .by_path(&unit.files[0])
                    .await
                    .expect("by_path")
                    .is_some(),
            ),
            "a Skip made while the pass proves the row stands, and the pass records nothing",
        );
    }

    async fn store_first_release_group(storage: &Storage, title: &str) -> Track {
        use cider_storage::NewTrack;

        let album =
            seed_artist_with_album(storage, ARTIST_MB, FIRST_RELEASE_GROUP_MB, MUSIC_ALBUM).await;
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: title.to_owned(),
                duration_ms: None,
            })
            .await
            .expect("store the track")
    }

    async fn record_on(storage: &Storage, track: &Track, path: &Path) {
        use cider_storage::NewTrackFile;

        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: path.to_string_lossy().into_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: Timestamp::now(),
                grab_id: None,
            })
            .await
            .expect("the track holds a file");
    }

    #[tokio::test]
    async fn a_stored_album_whose_empty_tracks_take_every_file_is_adopted() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
        store_first_release_group(&storage, "Track").await;
        let unit = stage_unit_titled(&dir, "Track");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::Confident, [Some(1), None]),
            (verdict, files_per_release_group(&storage).await),
            "the stored album's empty track takes the file, so the unit is adopted onto it",
        );
    }

    #[tokio::test]
    async fn a_stored_album_whose_only_fitting_track_holds_a_file_proves_nothing() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
        let track = store_first_release_group(&storage, "Track").await;
        record_on(
            &storage,
            &track,
            &dir.path().join("elsewhere/01 - Track.flac"),
        )
        .await;
        let unit = stage_unit_titled(&dir, "Track");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::NeedsReview, [Some(1), None]),
            (verdict, files_per_release_group(&storage).await),
            "the file fits only a track already holding a file, so the unit goes to review and \
             the album keeps its one file",
        );
    }

    #[tokio::test]
    async fn a_unit_whose_every_file_the_album_records_proves_its_candidate() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Track", "Track"))).await;
        let track = store_first_release_group(&storage, "Track").await;
        let unit = stage_unit_titled(&dir, "Track");
        record_on(&storage, &track, Path::new(&unit.files[0])).await;

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::Confident, [Some(1), None]),
            (verdict, files_per_release_group(&storage).await),
            "the album already records the folder's one file, so its candidate is proven and \
             nothing lands on the other",
        );
    }

    #[tokio::test]
    async fn a_unit_file_another_album_records_proves_no_candidate() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Track", "Track"))).await;
        let artist = seed_artist(&storage, ARTIST_MB, MUSIC_ARTIST).await;
        let other = seed_album(
            &storage,
            artist.id,
            OTHER_RELEASE_GROUP_MB,
            OTHER_MUSIC_ALBUM,
        )
        .await;
        let held = storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id: other.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Track".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("store the track");
        let unit = stage_unit_titled(&dir, "Track");
        record_on(&storage, &held, Path::new(&unit.files[0])).await;

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::NeedsReview, [None, None]),
            (verdict, files_per_release_group(&storage).await),
            "another album records the folder's file, so neither candidate is proven",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_waits_while_a_scan_runs() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;
        assert!(
            storage.scan_run().try_start(1_000).await.expect("start"),
            "a scan starts",
        );
        let pipeline = Arc::new(pipeline);

        let while_scanning = tokio::time::timeout(
            Duration::from_millis(300),
            pipeline.rejudge_pending_reviews(),
        )
        .await;
        let held_back = (
            while_scanning.is_err(),
            review_state_of(&storage, row).await,
            files_per_release_group(&storage).await,
        );
        storage
            .scan_run()
            .finish(ScanEnd::Completed, 2_000, None)
            .await
            .expect("finish");
        let after = pipeline
            .rejudge_pending_reviews()
            .await
            .expect("the pass runs");

        assert_eq!(
            (
                (true, ReviewStatus::Pending, [None, None]),
                Rejudged {
                    settled: 0,
                    adopted: 1,
                    kept: 0,
                    unjudged: 0,
                },
            ),
            (held_back, after),
            "while a scan runs the pass judges nothing; once it ends the pass adopts the row",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_judges_no_row_while_music_is_unconfigured() {
        let (pipeline, storage, dir) = bare_pipeline().await;
        let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 0,
                    unjudged: 1,
                },
                vec![row],
            ),
            (tally, due_rows(&storage).await,),
            "with no music provider the pass judges nothing and stamps nothing",
        );
    }

    fn music_folder(dir: &TempDir, folder: &str) -> PathBuf {
        dir.path().join("music").join(MUSIC_ARTIST).join(folder)
    }

    async fn row_at(storage: &Storage, media: MediaType, key: PathBuf) -> i64 {
        let unit = ScanUnit {
            media_type: media,
            key: utf8(&key),
            files: Vec::new(),
        };
        pending_row(storage, &unit, media.into(), None).await.id
    }

    #[tokio::test]
    async fn the_rejudge_pass_settles_a_row_whose_folder_is_gone() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        stage_unit_titled(&dir, "Track");
        let gone = ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&music_folder(&dir, "Gone (2020)")),
            files: Vec::new(),
        };
        let row = twin_review_row(&storage, &gone).await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 1,
                    ..Rejudged::default()
                },
                ReviewStatus::Skipped,
                Vec::<i64>::new(),
            ),
            (
                tally,
                review_state_of(&storage, row).await,
                due_rows(&storage).await,
            ),
            "a row whose folder is gone under a mounted root leaves the queue",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_settles_a_row_whose_folder_holds_no_media() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let emptied = music_folder(&dir, "Emptied (2020)");
        fs::create_dir_all(&emptied).expect("mkdir album");
        fs::write(emptied.join("notes.txt"), b"x").expect("write a non-media file");
        let row = row_at(&storage, MediaType::Music, emptied).await;

        rejudge(pipeline).await;

        assert_eq!(
            ReviewStatus::Skipped,
            review_state_of(&storage, row).await,
            "a folder left with no importable file leaves the queue",
        );
    }

    async fn gone_row_state_under(root: impl FnOnce(&Path)) -> ReviewStatus {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let row = row_at(
            &storage,
            MediaType::Music,
            music_folder(&dir, "Gone (2020)"),
        )
        .await;
        root(&dir.path().join("music"));

        rejudge(pipeline).await;

        review_state_of(&storage, row).await
    }

    #[tokio::test]
    async fn the_rejudge_pass_settles_nothing_under_a_root_that_looks_unmounted() {
        assert_eq!(
            [ReviewStatus::Pending, ReviewStatus::Pending],
            [
                gone_row_state_under(|_empty| {}).await,
                gone_row_state_under(|root| fs::remove_dir(root).expect("remove the root")).await,
            ],
            "an empty or absent root folder exempts every row under it",
        );
    }

    #[tokio::test]
    async fn a_row_whose_folder_cannot_be_read_is_left_pending() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let unit = stage_unit_titled(&dir, "Track");
        let through_a_file = Path::new(&unit.files[0]).join("Inner");
        let row = row_at(&storage, MediaType::Music, through_a_file).await;

        rejudge(pipeline).await;

        assert_eq!(
            ReviewStatus::Pending,
            review_state_of(&storage, row).await,
            "a stat error other than not-found settles nothing",
        );
    }

    #[tokio::test]
    async fn a_music_row_beside_a_file_whose_name_is_not_utf8_stays_pending_and_lists_its_track() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
        let unit = stage_unit_titled(&dir, "Track");
        fs::write(
            Path::new(&unit.key).join(OsStr::from_bytes(b"02 - \xff\xfe.flac")),
            media_files::bare_flac(),
        )
        .expect("write a file whose name is not UTF-8");
        let artist = seed_artist(&storage, ARTIST_MB, MUSIC_ARTIST).await;
        let other = seed_album(
            &storage,
            artist.id,
            OTHER_RELEASE_GROUP_MB,
            OTHER_MUSIC_ALBUM,
        )
        .await;
        let held = storage
            .tracks()
            .create(&NewTrack {
                album_id: other.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Track".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("store the track");
        record_on(&storage, &held, Path::new(&unit.files[0])).await;
        let item = pending_row(&storage, &unit, ReviewMedia::Music, None).await;

        let listed = pipeline
            .files(&item)
            .await
            .map(|view| serde_json::to_value(view).expect("a files view serializes"))
            .map(|view| {
                view["files"]
                    .as_array()
                    .map(|files| {
                        files
                            .iter()
                            .map(|file| file["name"].as_str().unwrap_or_default().to_owned())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            });
        rejudge(pipeline).await;

        assert_eq!(
            (
                Ok(vec!["01 - Track.flac".to_owned()]),
                ReviewStatus::Pending
            ),
            (
                listed.map_err(|err| format!("{err:?}")),
                review_state_of(&storage, item.id).await,
            ),
            "the folder is read only in part, so its one readable file, recorded elsewhere, \
             does not settle the row, while its listing names that file",
        );
    }

    #[tokio::test]
    async fn a_music_row_whose_folder_is_a_link_to_a_folder_of_audio_is_left_pending() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
        let unit = stage_unit_titled(&dir, "Track");
        let link = music_folder(&dir, "Linked (2020)");
        std::os::unix::fs::symlink(&unit.key, &link).expect("link to the album folder");
        let row = row_at(&storage, MediaType::Music, link).await;

        rejudge(pipeline).await;

        assert_eq!(
            ReviewStatus::Pending,
            review_state_of(&storage, row).await,
            "the key is read through its link, so the folder's audio keeps the row pending",
        );
    }

    async fn gone_rows_settled(gone: usize, present: usize) -> usize {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        for at in 0..present {
            let unit = stage_folder_titled(&dir, &format!("Album {at:02}"), "Track");
            row_at(&storage, MediaType::Music, PathBuf::from(unit.key)).await;
        }
        let mut rows = Vec::new();
        for at in 0..gone {
            let key = music_folder(&dir, &format!("Gone {at:02}"));
            rows.push(row_at(&storage, MediaType::Music, key).await);
        }

        rejudge(pipeline).await;

        let mut settled = 0;
        for row in rows {
            if review_state_of(&storage, row).await == ReviewStatus::Skipped {
                settled += 1;
            }
        }
        settled
    }

    #[tokio::test]
    async fn the_rejudge_pass_settles_no_gone_row_under_a_root_that_lost_half_its_rows() {
        assert_eq!(
            (0, 9),
            (
                gone_rows_settled(10, 10).await,
                gone_rows_settled(9, 11).await
            ),
            "half of 20 pending rows gone holds the root back; fewer settle",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_settles_a_row_whose_files_are_all_recorded() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let unit = stage_unit_titled(&dir, "Track");
        let track = store_first_release_group(&storage, "Track").await;
        record_on(&storage, &track, Path::new(&unit.files[0])).await;
        let row = twin_review_row(&storage, &unit).await;

        rejudge(pipeline).await;

        assert_eq!(
            ReviewStatus::Skipped,
            review_state_of(&storage, row).await,
            "a folder every file of which the library records leaves the queue",
        );
    }

    #[tokio::test]
    async fn the_scan_walk_settles_a_pending_row_whose_files_are_all_recorded() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let unit = stage_unit_titled(&dir, "Track");
        let track = store_first_release_group(&storage, "Track").await;
        record_on(&storage, &track, Path::new(&unit.files[0])).await;
        let row = twin_review_row(&storage, &unit).await;
        let engine = LibraryScanEngine::new(storage.clone(), EventHub::new(), Arc::new(pipeline));
        assert!(
            storage.scan_run().try_start(1_000).await.expect("start"),
            "a scan starts",
        );

        engine.scan_tick(1_100).await.expect("tick");

        assert_eq!(
            ReviewStatus::Skipped,
            review_state_of(&storage, row).await,
            "the walk meets a pending folder the library records whole and settles its row",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_leaves_a_resolved_row_whose_folder_is_gone_as_it_stands() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        stage_unit_titled(&dir, "Track");
        let row = row_at(
            &storage,
            MediaType::Music,
            music_folder(&dir, "Gone (2020)"),
        )
        .await;
        storage
            .scan_review_items()
            .resolve(row, ReviewStatus::Adopted, 1_500)
            .await
            .expect("adopt the row");

        rejudge(pipeline).await;

        let after = storage
            .scan_review_items()
            .get(row)
            .await
            .expect("get")
            .expect("the row");
        assert_eq!(
            (ReviewStatus::Adopted, Some(1_500)),
            (after.state, after.resolved_at),
            "a row already decided keeps its decision and its time",
        );
    }

    #[tokio::test]
    async fn a_movie_row_whose_file_is_gone_is_settled() {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        stage_movie_unit(&dir);
        let gone = dir
            .path()
            .join("movies")
            .join("Gone (2020)")
            .join("Gone (2020) Bluray-1080p.mkv");
        let row = row_at(&storage, MediaType::Movies, gone).await;

        rejudge(pipeline).await;

        assert_eq!(
            ReviewStatus::Skipped,
            review_state_of(&storage, row).await,
            "a movie row whose file is gone leaves the queue as a music row does",
        );
    }

    #[tokio::test]
    async fn a_series_row_whose_folder_is_gone_is_settled() {
        let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
        stage_show_unit(&dir);
        let row = row_at(
            &storage,
            MediaType::Tv,
            dir.path().join("tv").join("Gone Show"),
        )
        .await;

        rejudge(pipeline).await;

        assert_eq!(
            ReviewStatus::Skipped,
            review_state_of(&storage, row).await,
            "a series row whose folder is gone leaves the queue as a music row does",
        );
    }

    // Called only while the loop waits for its next tick: the clock is paused,
    // moved on one repeat and resumed with no pass in flight, so no pool
    // deadline passes under a database call, and the next pass runs on the
    // real clock.
    async fn repeat_once() {
        tokio::time::pause();
        tokio::time::advance(super::REJUDGE_REPEAT).await;
        tokio::time::resume();
    }

    #[tokio::test]
    async fn the_repeat_pass_judges_a_row_the_provider_left_unanswered_once_it_answers() {
        let provider = twin_release_groups("Intro", "Track").failing_first(
            MusicCall::Editions,
            FakeFailure::RateLimited,
            1,
        );
        let calls = provider.clone();
        let (pipeline, storage, dir) = music_harness_with(Box::new(provider)).await;
        let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let repeating = tokio::spawn(super::run_review_rejudge(Arc::new(pipeline), None));
        // The boot pass ends with the unanswered proof, so the loop already
        // waits for its next tick when the call is seen.
        let booted = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
            while calls.calls(MusicCall::Editions) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let after_boot = review_state_of(&storage, row).await;
        let asked_at_boot = calls.calls(MusicCall::Editions);
        repeat_once().await;
        let judged = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
            while review_state_of(&storage, row).await == ReviewStatus::Pending {
                tokio::task::yield_now().await;
            }
        })
        .await;
        repeating.abort();

        assert_eq!(
            (
                true,
                ReviewStatus::Pending,
                1,
                true,
                ReviewStatus::Adopted,
                Vec::<i64>::new()
            ),
            (
                booted.is_ok(),
                after_boot,
                asked_at_boot,
                judged.is_ok(),
                review_state_of(&storage, row).await,
                due_rows(&storage).await,
            ),
            "the boot pass leaves the unanswered row pending, and the pass that repeats it \
             adopts the row and stamps it once the provider answers",
        );
    }

    #[tokio::test]
    async fn the_repeat_pass_settles_a_row_whose_folder_went_away_after_boot() {
        let provider = twin_release_groups("Intro", "Outro");
        let calls = provider.clone();
        let (pipeline, storage, dir) = music_harness_with(Box::new(provider)).await;
        let marker = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
        cider_storage::test_util::forget_scan_judgements(&storage).await;
        let moved = stage_folder_titled(&dir, "Moved (2020)", "Track");
        let row = row_at(&storage, MediaType::Music, PathBuf::from(&moved.key)).await;

        let repeating = tokio::spawn(super::run_review_rejudge(Arc::new(pipeline), None));
        // The boot pass ends by stamping the marker row it judged.
        let booted = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
            while calls.calls(MusicCall::Editions) < 2 || !due_rows(&storage).await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let after_boot = review_state_of(&storage, row).await;
        fs::remove_dir_all(&moved.key).expect("the folder goes away");
        repeat_once().await;
        let settled = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
            while review_state_of(&storage, row).await == ReviewStatus::Pending {
                tokio::task::yield_now().await;
            }
        })
        .await;
        repeating.abort();

        assert_eq!(
            (
                true,
                ReviewStatus::Pending,
                true,
                ReviewStatus::Skipped,
                ReviewStatus::Pending,
                Vec::<i64>::new()
            ),
            (
                booted.is_ok(),
                after_boot,
                settled.is_ok(),
                review_state_of(&storage, row).await,
                review_state_of(&storage, marker).await,
                due_rows(&storage).await,
            ),
            "with no row owed a judgement, the pass 15 minutes after boot settles a row \
             whose folder went away after the boot pass",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_leaves_a_row_it_cannot_read_unjudged() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let unit = stage_unit_titled(&dir, "Track");
        let row = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            "not json".to_owned(),
            1_000,
        )
        .await
        .id;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 0,
                    unjudged: 1,
                },
                vec![row],
            ),
            (tally, due_rows(&storage).await,),
            "a row whose candidates cannot be read waits unstamped for the next pass",
        );
    }

    #[tokio::test]
    async fn the_rejudge_pass_leaves_a_row_listing_an_unreadable_candidate_unjudged() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let unit = stage_unit_titled(&dir, "Track");
        let candidates = serde_json::json!([
            { "id": "mbid:not-an-id", "title": MUSIC_ALBUM, "score": 1.0 },
            { "id": music_candidate(SECOND_RELEASE_GROUP_MB), "title": MUSIC_ALBUM, "score": 1.0 },
        ]);
        let row = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            candidates.to_string(),
            1_000,
        )
        .await
        .id;
        cider_storage::test_util::forget_scan_judgements(&storage).await;

        let tally = rejudge(pipeline).await;

        assert_eq!(
            (
                Rejudged {
                    settled: 0,
                    adopted: 0,
                    kept: 0,
                    unjudged: 1,
                },
                (ReviewStatus::Pending, vec![row]),
            ),
            (
                tally,
                (
                    review_state_of(&storage, row).await,
                    due_rows(&storage).await
                ),
            ),
            "a stored candidate id that does not parse fails the row's candidates, which wait \
             unstamped, the next one untried",
        );
    }

    #[tokio::test]
    async fn a_needs_review_unit_whose_files_land_on_its_second_candidate_is_adopted_onto_it() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
        let unit = stage_unit_titled(&dir, "Track");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::Confident, [None, Some(1)], None),
            (
                verdict,
                files_per_release_group(&storage).await,
                review_candidate_ids(&storage, &unit).await,
            ),
            "the second candidate's tracklist takes the folder's file, so the unit is adopted \
             onto it and writes no review row",
        );
    }

    #[tokio::test]
    async fn a_needs_review_unit_whose_files_fit_no_candidate_goes_to_review() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Intro", "Outro"))).await;
        let unit = stage_unit_titled(&dir, "Track");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (
                UnitVerdict::NeedsReview,
                [None, None],
                Some(vec![
                    music_candidate(FIRST_RELEASE_GROUP_MB),
                    music_candidate(SECOND_RELEASE_GROUP_MB),
                ]),
            ),
            (
                verdict,
                files_per_release_group(&storage).await,
                review_candidate_ids(&storage, &unit).await,
            ),
            "no candidate's tracklist takes the file, so nothing is added and the unit waits \
             on review with both candidates",
        );
    }

    #[tokio::test]
    async fn with_two_proven_candidates_the_first_in_review_order_is_adopted() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(twin_release_groups("Track", "Track"))).await;
        let unit = stage_unit_titled(&dir, "Track");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::Confident, [Some(1), None]),
            (verdict, files_per_release_group(&storage).await),
            "both tracklists take the file, so the first candidate in review order is adopted",
        );
    }

    #[tokio::test]
    async fn a_confident_unit_whose_adoption_records_nothing_is_adopted_onto_a_proven_runner_up() {
        let (pipeline, storage, dir) = music_harness_with(Box::new(two_release_groups(
            &Listed {
                album: MUSIC_ALBUM,
                track: "Intro",
            },
            &Listed {
                album: "Albumen",
                track: "Track",
            },
        )))
        .await;
        let unit = stage_unit_titled(&dir, "Track");

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::Confident, [None, Some(1)]),
            (verdict, files_per_release_group(&storage).await),
            "the confident pick records nothing and is removed again; the runner-up whose \
             tracklist takes the file is adopted",
        );
    }

    #[tokio::test]
    async fn a_refused_adopt_names_a_file_tagged_for_another_album() {
        use axum::response::IntoResponse as _;

        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_gap_unit_holding_another_albums_file(&dir);
        let err = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
            .await
            .expect_err("an adopt that records no file is refused");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({
                    "code": "unprocessable",
                    "message": "no file in the folder was recorded on the chosen album: \
                                its tags name another album (1 file): \"01 - Track.flac\"",
                }),
            ),
            (status, body),
            "the refused adopt answers 422 with the sentence saying why",
        );
        assert!(
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id")
                .is_none(),
            "the refused adopt leaves no album behind",
        );
    }

    #[tokio::test]
    async fn a_review_adopt_reports_the_files_it_left_out() {
        use cider_api::{AdoptionOutcome, AlbumAdoption, UnrecordedCause, UnrecordedFile};

        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_unit_with_an_unmatched_file(&dir);
        let flac = unit
            .files
            .first()
            .cloned()
            .expect("the matching track file");
        let outcome = adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
            .await
            .expect("review adopt");

        assert!(
            storage
                .track_files()
                .by_path(&flac)
                .await
                .expect("by_path")
                .is_some(),
            "the matching file was recorded",
        );
        let album = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the adopt added the album");
        assert_eq!(
            flag_map(&[(MUSIC_ALBUM, false)]),
            monitored_albums(&storage, album.artist_id).await,
            "a file of the unit left unrecorded withholds the album's monitoring",
        );
        let left_out = UnrecordedFile::new(
            unit.key_path(),
            &unit.key_path().join("02 - Other.flac"),
            UnrecordedCause::NoSlot,
            None,
        )
        .expect("the left-out file lies in the unit folder");
        assert_eq!(
            AdoptionOutcome::Album(AlbumAdoption {
                album_id: album.id,
                artist: MUSIC_ARTIST.to_owned(),
                title: MUSIC_ALBUM.to_owned(),
                recorded: 1,
                already_recorded: 0,
                removed: 0,
                unrecorded: vec![left_out],
                monitored: false,
            }),
            outcome,
            "the Adopt answers the album, the file it recorded and the one it left out with why",
        );
    }

    #[tokio::test]
    async fn a_review_adopt_counts_the_files_the_album_already_records() {
        use cider_api::{
            AdoptionOutcome, AlbumAdoption, ScanReviewExecutor as _, UnrecordedCause,
            UnrecordedFile,
        };

        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_unit_with_an_unmatched_file(&dir);
        let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;
        pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect("the first adopt records the matching file");

        let outcome = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect("a second adopt of the same unit");

        let album = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the first adopt added the album");
        let left_out = UnrecordedFile::new(
            unit.key_path(),
            &unit.key_path().join("02 - Other.flac"),
            UnrecordedCause::NoSlot,
            None,
        )
        .expect("the left-out file lies in the unit folder");
        assert_eq!(
            AdoptionOutcome::Album(AlbumAdoption {
                album_id: album.id,
                artist: MUSIC_ARTIST.to_owned(),
                title: MUSIC_ALBUM.to_owned(),
                recorded: 0,
                already_recorded: 1,
                removed: 0,
                unrecorded: vec![left_out],
                monitored: false,
            }),
            outcome,
            "the second Adopt counts the file the first one recorded as already recorded",
        );
    }

    #[tokio::test]
    async fn a_duplicate_refusal_names_the_held_track_and_both_lengths() {
        use cider_api::ScanReviewExecutor as _;
        use cider_storage::{NewTrack, NewTrackFile};

        let (pipeline, storage, dir) = music_harness().await;
        let album =
            seed_artist_with_album(&storage, ARTIST_MB, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 7,
                title: "Lay It Down Re-Smoked".to_owned(),
                duration_ms: Some(407_000),
            })
            .await
            .expect("store the track");
        let artist_dir = dir.path().join("music").join(MUSIC_ARTIST);
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: artist_dir
                    .join("Album (2020)")
                    .join("07 - Lay It Down Re-Smoked.flac")
                    .to_string_lossy()
                    .into_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: Timestamp::now(),
                grab_id: None,
            })
            .await
            .expect("the track holds a file");
        let copy_dir = artist_dir.join("Urban Animal");
        fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
        let copy = copy_dir.join("10 - Lay It Down Re-Smoked.flac");
        write_flac_lasting(&copy, 311_500, 7, "Lay It Down Re-Smoked");
        let unit = ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&copy_dir),
            files: vec![utf8(&copy)],
        };
        let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("an adopt of a duplicate is refused");

        assert_eq!(
            unprocessable(
                "every file in the folder duplicates a track that already holds a file: its \
                 track already holds a file (1 file): \"10 - Lay It Down Re-Smoked.flac\" (this \
                 file is 5:11; track 7 \"Lay It Down Re-Smoked\" is 6:47 and held by \"07 - Lay \
                 It Down Re-Smoked.flac\")"
            ),
            review_error_response(err).await,
            "the refusal names the held track, both lengths and the file holding it",
        );
    }

    #[tokio::test]
    async fn a_refused_adopt_names_at_most_three_files_per_cause() {
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = music_harness().await;
        let mut unit = stage_gap_unit_holding_another_albums_file(&dir);
        for number in 2..=4 {
            let file = unit.key_path().join(format!("{number:02} - Track.flac"));
            write_flac_numbered(
                &file,
                number,
                "Elsewhere",
                OTHER_MUSIC_ALBUM,
                OTHER_RELEASE_GROUP_MB,
            );
            unit.files.push(utf8(&file));
        }
        let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("an adopt that records no file is refused");

        assert_eq!(
            unprocessable(
                "no file in the folder was recorded on the chosen album: its tags name another \
                 album (4 files): \"01 - Track.flac\", \"02 - Track.flac\", \"03 - Track.flac\" \
                 and 1 more"
            ),
            review_error_response(err).await,
            "the refusal names three of the four files and counts the fourth",
        );
    }

    #[tokio::test]
    async fn a_refused_adopt_carries_every_left_out_files_cause() {
        use cider_api::{ScanReviewExecutor as _, UnrecordedCause, UnrecordedFile};

        let (pipeline, storage, dir) = music_harness().await;
        let mut unit = stage_gap_unit_holding_another_albums_file(&dir);
        for number in 2..=4 {
            let file = unit.key_path().join(format!("{number:02} - Track.flac"));
            write_flac_numbered(
                &file,
                number,
                "Elsewhere",
                OTHER_MUSIC_ALBUM,
                OTHER_RELEASE_GROUP_MB,
            );
            unit.files.push(utf8(&file));
        }
        let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("an adopt that records no file is refused");
        let ScanReviewError::NoFileMatched { files, .. } = err else {
            panic!("an adopt that records no file is refused as matching none: {err:?}");
        };

        let expected: Vec<UnrecordedFile> = unit
            .files
            .iter()
            .filter_map(|path| {
                UnrecordedFile::new(
                    unit.key_path(),
                    Path::new(path),
                    UnrecordedCause::TaggedForAnotherAlbum,
                    None,
                )
            })
            .collect();
        assert_eq!(
            expected, files,
            "the refusal carries all four left-out files, each with its cause, past the three \
             its sentence names",
        );
    }

    #[tokio::test]
    async fn a_refused_adopt_keeps_a_no_slot_files_cause_code() {
        let (pipeline, storage, dir) = music_harness().await;
        let mut unit = stage_unit_with_an_unmatched_file(&dir);
        let matching = unit.files.remove(0);
        fs::remove_file(&matching).expect("the matching track file is removed");
        let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("an adopt that records no file is refused");
        let ScanReviewError::NoFileMatched { files, .. } = err else {
            panic!("an adopt that records no file is refused as matching none: {err:?}");
        };

        assert_eq!(
            serde_json::json!([{
                "file": "02 - Other.flac",
                "reason": "the album has no track at this disc and number, and none to relocate \
                           it to",
                "cause": "no_slot",
            }]),
            serde_json::to_value(&files).expect("the left-out files serialise"),
            "the files the row keeps from the refusal carry the no-slot cause beside its sentence",
        );
    }

    #[tokio::test]
    async fn review_adopt_leaving_its_album_incomplete_records_the_file_and_keeps_the_album_unmonitored()
     {
        let (pipeline, storage, dir) = music_harness().await;
        let album = seed_album_with_tracks(&storage, &["Track", "Second"]).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
            .await
            .expect("review adopt");

        assert_eq!(
            (true, flag_map(&[(MUSIC_ALBUM, false)])),
            (
                records_every_file(&storage, &unit).await,
                monitored_albums(&storage, album.artist_id).await,
            ),
            "the folder's one file is recorded, and the second track, still without a file, \
             keeps the album unmonitored",
        );
    }

    // A review Adopt of a folder every file of which claims a track of the
    // picked album that already holds a file, and of unknown length, so never
    // the same content, is refused with a 422 saying so, and records nothing.
    #[tokio::test]
    async fn review_adopt_of_a_folder_of_unknown_length_copies_answers_422_naming_why() {
        use axum::response::IntoResponse as _;
        use cider_api::ScanReviewExecutor as _;
        use cider_common::error::CiderError;
        use serde_json::Value;

        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let copy_dir = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join(MUSIC_ALBUM);
        fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
        write_flac_track(
            &copy_dir.join("01 Track.flac"),
            MUSIC_ALBUM,
            RELEASE_GROUP_MB,
        );
        let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            copy_dir.to_string_lossy(),
            stored_listing(&[&candidate]),
            2_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("an adopt of a duplicate copy is refused");
        let response = CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: Value = serde_json::from_slice(&bytes).expect("an error envelope");
        let album = storage
            .albums()
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the first scan added the album");
        let track = storage
            .tracks()
            .by_album(album.id)
            .await
            .expect("tracks")
            .remove(0);
        assert_eq!(
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({
                    "code": "unprocessable",
                    "message": "every file in the folder duplicates a track that already holds a \
                                file: its track already holds a file (1 file): \"01 Track.flac\" \
                                (this file is of unknown length; track 1 \"Track\" is of unknown \
                                length and held by \"01 - Track.flac\")",
                }),
                1,
            ),
            (
                status,
                body,
                storage
                    .track_files()
                    .by_track(track.id)
                    .await
                    .expect("files")
                    .len(),
            ),
            "the refused adopt answers 422 with the sentence saying why and records nothing",
        );
    }

    // A review Adopt of a folder holding a copy of an adopted album settles it:
    // the copy is deleted with its folder and the Adopt answers 200 saying so.
    #[tokio::test]
    async fn review_adopt_of_a_duplicate_folder_answers_200() {
        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        write_flac_lasting(Path::new(&first_scan.files[0]), 200_000, 1, "Track");
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let copy_dir = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join(MUSIC_ALBUM);
        fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
        write_flac_lasting(&copy_dir.join("01 Track.flac"), 200_000, 1, "Track");
        let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            copy_dir.to_string_lossy(),
            stored_listing(&[&candidate]),
            2_000,
        )
        .await;

        let adopted = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect("an adopt of a duplicate copy settles it");

        assert!(
            matches!(
                &adopted,
                AdoptionOutcome::Album(album)
                    if album.recorded == 0 && album.removed == 1 && album.unrecorded.is_empty()
            ),
            "the adopt records the copy as removed: {adopted:?}",
        );
        assert!(!copy_dir.exists(), "the copy's folder is gone");
    }

    #[derive(Debug, Clone, Copy)]
    enum ProviderAnswer {
        Outage,
        Empty,
        Gone,
        Refused,
    }

    fn provider_failure(answer: ProviderAnswer) -> Option<FakeFailure> {
        match answer {
            ProviderAnswer::Outage => Some(FakeFailure::RateLimited),
            ProviderAnswer::Empty => None,
            ProviderAnswer::Gone => Some(FakeFailure::NotFound),
            ProviderAnswer::Refused => Some(FakeFailure::Malformed(
                "release detail: missing field `media`".to_owned(),
            )),
        }
    }

    // What a music unit defers with while the provider answers `ProviderAnswer::Outage`.
    fn deferred_on_an_outage() -> UnitVerdict {
        UnitVerdict::Deferred(Deferral::Unanswered(
            Unanswered::of(MediaType::Music, MetadataError::RateLimited)
                .expect("a rate limit goes unanswered"),
        ))
    }

    fn faulty_music(answer: ProviderAnswer, calls: &[MusicCall]) -> FakeMusicMetadataProvider {
        let reads_tracklists = calls.contains(&MusicCall::AlbumTracks);
        let records = music_records(!(reads_tracklists && provider_failure(answer).is_none()))
            .before_each_call(Arc::new(|call| {
                Box::pin(async move { assert_never_searched_or_browsed(call) })
            }));
        match provider_failure(answer) {
            Some(failure) => calls.iter().fold(records, |records, &call| {
                records.failing(call, failure.clone())
            }),
            None => records,
        }
    }

    fn tracklist_music(answer: ProviderAnswer) -> FakeMusicMetadataProvider {
        faulty_music(
            answer,
            &[
                MusicCall::AlbumTracks,
                MusicCall::Editions,
                MusicCall::EditionTracks,
            ],
        )
    }

    fn lookup_music(answer: ProviderAnswer) -> FakeMusicMetadataProvider {
        faulty_music(answer, &[MusicCall::ReleaseGroup])
    }

    // A review Adopt whose tracklist fetch fails must not tell the operator that
    // no file in the folder matched a track: the files were never compared. It
    // answers as the provider failure it is.
    #[tokio::test]
    async fn review_adopt_with_a_failed_tracklist_fetch_is_not_reported_as_no_file_matched() {
        use axum::response::IntoResponse as _;

        let (pipeline, storage, dir) =
            music_harness_with(Box::new(tracklist_music(ProviderAnswer::Outage))).await;
        // The file's tags name exactly the picked album.
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let result = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB).await;

        assert!(
            !matches!(
                result,
                Err(cider_api::ScanReviewError::NoFileMatched { .. })
            ),
            "a provider outage while fetching the tracklist was reported to the operator as \
             'no file in the folder was recorded on the chosen album': {result:?}",
        );
        let response = cider_common::error::CiderError::from(
            result.expect_err("a failed tracklist fetch refuses the adopt"),
        )
        .into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::BAD_GATEWAY,
                serde_json::json!({
                    "code": "upstream",
                    "message": "an upstream service failed",
                }),
            ),
            (status, body),
            "a failed tracklist fetch answers as a provider failure, its detail kept off the wire",
        );
    }

    // A confident unit whose tracklist fetch fails is retried like any provider
    // failure: no review row, and the artist and album the adoption added are
    // gone again.
    #[tokio::test]
    async fn a_confident_unit_whose_tracklist_fetch_fails_is_retried_not_reviewed() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(tracklist_music(ProviderAnswer::Outage))).await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            deferred_on_an_outage(),
            verdict,
            "a failed tracklist fetch defers the unit for a retry, naming the provider's error",
        );
        assert!(
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .is_none(),
            "a failed tracklist fetch writes no review row",
        );
        assert_eq!(
            (0, None),
            (
                storage.artists().list().await.expect("artists").len(),
                storage
                    .albums()
                    .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "the artist and the album the adoption added are removed again",
        );
    }

    // A confident unit whose album lists no tracks, no release, or a tracklist the
    // provider refuses goes to review with its match: a retry would get the same
    // answer. The artist and album the adoption added are gone again.
    #[tokio::test]
    async fn a_confident_unit_whose_album_lists_no_tracks_goes_to_review() {
        for answer in [
            ProviderAnswer::Empty,
            ProviderAnswer::Gone,
            ProviderAnswer::Refused,
        ] {
            let (pipeline, storage, dir) =
                music_harness_with(Box::new(tracklist_music(answer))).await;
            let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

            let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

            assert_eq!(
                UnitVerdict::NeedsReview,
                verdict,
                "an album listing no tracks ({answer:?}) sends its unit to review",
            );
            assert!(
                storage
                    .scan_review_items()
                    .by_path(&unit.key)
                    .await
                    .expect("by_path")
                    .is_some(),
                "the unit has a review row ({answer:?})",
            );
            assert_eq!(
                (0, None),
                (
                    storage.artists().list().await.expect("artists").len(),
                    storage
                        .albums()
                        .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                        .await
                        .expect("by_mb_id"),
                ),
                "the artist and the album the adoption added are removed again ({answer:?})",
            );
        }
    }

    // A review Adopt of an album that lists no tracks is refused with a 422
    // saying so, and leaves no album behind.
    #[tokio::test]
    async fn review_adopt_of_an_album_that_lists_no_tracks_is_422_naming_why() {
        use axum::response::IntoResponse as _;

        for answer in [
            ProviderAnswer::Empty,
            ProviderAnswer::Gone,
            ProviderAnswer::Refused,
        ] {
            let (pipeline, storage, dir) =
                music_harness_with(Box::new(tracklist_music(answer))).await;
            let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
            let err = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
                .await
                .expect_err("an album that lists no tracks cannot be adopted");
            let response = cider_common::error::CiderError::from(err).into_response();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).expect("an error envelope");
            assert_eq!(
                (
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    serde_json::json!({
                        "code": "unprocessable",
                        "message": "the chosen album lists no tracks",
                    }),
                ),
                (status, body),
                "the refused adopt answers 422 with the sentence saying why ({answer:?})",
            );
            assert!(
                storage
                    .albums()
                    .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id")
                    .is_none(),
                "the refused adopt leaves no album behind ({answer:?})",
            );
        }
    }

    // A confident unit whose album's tracks cannot be written fails the tick as
    // the storage failure it is, and the album the adoption added is gone again.
    #[tokio::test]
    async fn a_confident_unit_whose_tracks_cannot_be_written_fails_the_tick() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        cider_test_support::fault::fail_inserts(&storage, "tracks").await;

        let err = pipeline
            .process(&unit, 1_000)
            .await
            .expect_err("a failed track write fails the tick");

        assert!(
            matches!(err, ScanError::Storage(_)),
            "a failed track write is a storage error, got {err}",
        );
        assert!(
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id")
                .is_none(),
            "the album the adoption added is removed again",
        );
    }

    // A confident unit whose album's tracks cannot be read fails the tick as the
    // storage failure it is.
    #[tokio::test]
    async fn a_confident_unit_whose_tracks_cannot_be_read_fails_the_tick() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        cider_test_support::fault::rename_column(&storage, "tracks", "title", "title_gone").await;

        let err = pipeline
            .process(&unit, 1_000)
            .await
            .expect_err("a failed track read fails the tick");

        assert!(
            matches!(err, ScanError::Storage(_)),
            "a failed track read is a storage error, got {err}",
        );
    }

    // A review Adopt whose album's tracks cannot be written answers 500: cider's
    // own failure, never reported as the provider's.
    #[tokio::test]
    async fn review_adopt_whose_tracks_cannot_be_written_is_500() {
        use axum::response::IntoResponse as _;
        use cider_api::ScanReviewExecutor as _;

        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;
        cider_test_support::fault::fail_inserts(&storage, "tracks").await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("a failed track write refuses the adopt");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({
                    "code": "internal",
                    "message": "internal server error",
                }),
            ),
            (status, body),
            "a failed track write answers as cider's own failure",
        );
    }

    // A confident unit whose release-group lookup goes unanswered is retried
    // like any provider failure: no review row, and no artist or album left.
    #[tokio::test]
    async fn a_confident_unit_whose_release_group_lookup_goes_unanswered_is_retried() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(lookup_music(ProviderAnswer::Outage))).await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            deferred_on_an_outage(),
            verdict,
            "an unanswered lookup defers the unit for a retry, naming the provider's error",
        );
        assert!(
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .is_none(),
            "an unanswered lookup writes no review row",
        );
        assert_eq!(
            (0, None),
            (
                storage.artists().list().await.expect("artists").len(),
                storage
                    .albums()
                    .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "an unanswered lookup leaves no artist and no album",
        );
    }

    // A review Adopt whose release-group lookup goes unanswered answers 502 with
    // the generic text: the provider's detail stays off the wire.
    #[tokio::test]
    async fn review_adopt_whose_release_group_lookup_goes_unanswered_is_502() {
        use axum::response::IntoResponse as _;

        let (pipeline, storage, dir) =
            music_harness_with(Box::new(lookup_music(ProviderAnswer::Outage))).await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let err = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
            .await
            .expect_err("an unanswered lookup refuses the adopt");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::BAD_GATEWAY,
                serde_json::json!({
                    "code": "upstream",
                    "message": "an upstream service failed",
                }),
            ),
            (status, body),
            "an unanswered lookup answers as a provider failure",
        );
    }

    // A confident unit whose release-group lookup the provider refuses the same
    // way on every retry goes to review with its match.
    #[tokio::test]
    async fn a_confident_unit_whose_release_group_lookup_is_refused_goes_to_review() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(lookup_music(ProviderAnswer::Refused))).await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "a refused lookup sends the unit to review",
        );
        assert!(
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .is_some(),
            "the unit has a review row",
        );
    }

    // A release group merged into an album another artist holds resolves to no
    // album of the picked artist: the review Adopt is refused with a 400 and the
    // other artist's album takes no file.
    #[tokio::test]
    async fn review_adopt_of_a_release_group_merged_into_another_artists_album_is_400() {
        use axum::response::IntoResponse as _;
        use cider_api::ScanReviewExecutor as _;
        use cider_storage::NewArtist;

        let (pipeline, storage, dir) = music_harness().await;
        let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        pipeline
            .process(&first_scan, 1_000)
            .await
            .expect("first scan");
        let owner = storage
            .artists()
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .expect("the first scan added the artist");
        storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mbid(OTHER_ARTIST_MB)),
                name: "Other".to_owned(),
                sort_name: "Other".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id: owner.metadata_profile_id,
                quality_profile_id: owner.quality_profile_id,
                root_folder_id: owner.root_folder_id,
                path: None,
                added_at: Timestamp::now(),
            })
            .await
            .expect("another artist");
        let unit =
            stage_unit_tagged_for(&dir, "Merged", 2020, MUSIC_ALBUM, MERGED_RELEASE_GROUP_MB);
        let flac = unit.files.first().cloned().expect("the staged track file");
        let candidate = format!("mbid:{OTHER_ARTIST_MB}:{MERGED_RELEASE_GROUP_MB}");
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[&candidate]),
            2_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("another artist's album is not this candidate's");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "code": "bad_request",
                    "message": "the picked release group could not be resolved to an album of this artist",
                }),
            ),
            (status, body),
            "the refused adopt answers 400 with the sentence saying why",
        );
        assert!(
            storage
                .track_files()
                .by_path(&flac)
                .await
                .expect("by_path")
                .is_none(),
            "the other artist's album takes no file",
        );
    }

    // A release group MusicBrainz merged into another answers its lookup with the
    // surviving id; the adopt lands in the album already stored under that id.
    #[tokio::test]
    async fn review_adopt_of_a_merged_release_group_adopts_into_the_surviving_album() {
        let (pipeline, storage, dir) = music_harness().await;
        let surviving =
            seed_artist_with_album(&storage, ARTIST_MB, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
        let unit = stage_unit_tagged_for(
            &dir,
            MUSIC_ALBUM,
            2020,
            MUSIC_ALBUM,
            MERGED_RELEASE_GROUP_MB,
        );
        let flac = unit.files.first().cloned().expect("the staged track file");
        adopt_listed(&pipeline, &storage, &unit, MERGED_RELEASE_GROUP_MB)
            .await
            .expect("review adopt");

        assert!(
            storage
                .track_files()
                .by_path(&flac)
                .await
                .expect("by_path")
                .is_some(),
            "the unit's track file was recorded",
        );
        assert_eq!(
            flag_map(&[(MUSIC_ALBUM, true)]),
            monitored_albums(&storage, surviving.artist_id).await,
            "the file landed in the surviving album; no second album was added",
        );
    }

    // A confident release group the provider no longer knows by id has no album
    // to adopt into: the unit goes to review with its match.
    #[tokio::test]
    async fn a_confident_release_group_the_provider_no_longer_knows_goes_to_review() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, VANISHED_MUSIC_ALBUM, 2018, VANISHED_RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "a release group the provider no longer knows goes to review",
        );
        let row = storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .expect("the unit has a review row");
        let candidates: serde_json::Value =
            serde_json::from_str(&row.candidates).expect("candidates json");
        assert_eq!(
            serde_json::json!([{
                "id": format!("mbid:{ARTIST_MB}:{VANISHED_RELEASE_GROUP_MB}"),
                "title": VANISHED_MUSIC_ALBUM,
                "artist": MUSIC_ARTIST,
                "year": 2018,
                "poster_url": cover_art(VANISHED_RELEASE_GROUP_MB),
                "score": 1.0,
                "release_type": "Album",
                "why": { "artist": "matches", "title": "matches", "year": "matches" },
            }]),
            candidates,
            "the review row carries the confident match with its score",
        );
    }

    // A review Adopt of a release group the provider no longer knows by id is
    // refused with a 400 saying so.
    #[tokio::test]
    async fn review_adopt_of_a_release_group_the_provider_no_longer_knows_is_400_naming_why() {
        use axum::response::IntoResponse as _;

        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, VANISHED_MUSIC_ALBUM, 2018, VANISHED_RELEASE_GROUP_MB);
        let err = adopt_listed(&pipeline, &storage, &unit, VANISHED_RELEASE_GROUP_MB)
            .await
            .expect_err("an unknown release group cannot be adopted");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "code": "bad_request",
                    "message": "the picked release group could not be resolved to an album of this artist",
                }),
            ),
            (status, body),
            "the refused adopt answers 400 with the sentence saying why",
        );
        assert!(
            storage.artists().list().await.expect("artists").is_empty(),
            "the refused adopt leaves no artist it added behind",
        );
    }

    async fn seed_artist(storage: &Storage, artist_mb: &str, name: &str) -> Artist {
        use cider_storage::NewArtist;

        let quality_profile_id = storage
            .quality_profiles()
            .list()
            .await
            .expect("quality profiles")
            .into_iter()
            .find(|record| record.profile.media_type == MediaType::Music)
            .expect("the seeded music quality profile")
            .id;
        let metadata_profile_id = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("the seeded metadata profile")
            .id;
        let root_folder_id = storage
            .root_folders()
            .list()
            .await
            .expect("root folders")
            .first()
            .expect("the music root folder")
            .id;
        storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mbid(artist_mb)),
                name: name.to_owned(),
                sort_name: name.to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id,
                quality_profile_id,
                root_folder_id,
                path: None,
                added_at: Timestamp::now(),
            })
            .await
            .expect("store the artist")
    }

    async fn seed_artist_with_album(
        storage: &Storage,
        artist_mb: &str,
        release_group: &str,
        title: &str,
    ) -> Album {
        let artist = seed_artist(storage, artist_mb, MUSIC_ARTIST).await;
        seed_album(storage, artist.id, release_group, title).await
    }

    async fn seed_album(
        storage: &Storage,
        artist_id: i64,
        release_group: &str,
        title: &str,
    ) -> Album {
        use cider_storage::NewAlbum;

        storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: Some(mbid(release_group)),
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("store the album")
    }

    async fn seed_album_with_tracks(storage: &Storage, titles: &[&str]) -> Album {
        use cider_storage::NewTrack;

        let album = seed_artist_with_album(storage, ARTIST_MB, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
        for (track_number, title) in (1_u16..).zip(titles) {
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number,
                    title: (*title).to_owned(),
                    duration_ms: None,
                })
                .await
                .expect("store the track");
        }
        album
    }

    async fn records_every_file(storage: &Storage, unit: &ScanUnit) -> bool {
        let mut recorded = true;
        for file in &unit.files {
            recorded &= storage
                .track_files()
                .by_path(file)
                .await
                .expect("by_path")
                .is_some();
        }
        recorded
    }

    // A candidate whose release group is already an album of another artist is
    // adopted into that album, and the candidate's own artist is never added.
    #[tokio::test]
    async fn a_candidate_whose_release_group_another_artist_holds_is_adopted_without_its_artist() {
        let (pipeline, storage, dir) = music_harness().await;
        let held = seed_artist_with_album(
            &storage,
            OTHER_ARTIST_MB,
            GAP_RELEASE_GROUP_MB,
            GAP_MUSIC_ALBUM,
        )
        .await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
            .await
            .expect("review adopt");

        assert_eq!(
            (vec![held.artist_id], true),
            (
                storage
                    .artists()
                    .list()
                    .await
                    .expect("artists")
                    .into_iter()
                    .map(|artist| artist.id)
                    .collect::<Vec<i64>>(),
                records_its_file(&storage, &unit).await,
            ),
            "the file landed in the other artist's album and no artist was added",
        );
    }

    fn artist_music(answer: ProviderAnswer) -> FakeMusicMetadataProvider {
        faulty_music(answer, &[MusicCall::Artist])
    }

    // A confident unit whose artist lookup the provider does not answer (a rate
    // limit or an outage) is retried on a later tick: it is deferred, adds
    // nothing and writes no review row.
    #[tokio::test]
    async fn a_confident_unit_whose_artist_lookup_goes_unanswered_is_retried() {
        let (pipeline, storage, dir) =
            music_harness_with(Box::new(artist_music(ProviderAnswer::Outage))).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (deferred_on_an_outage(), 0, None),
            (
                verdict,
                storage.artists().list().await.expect("artists").len(),
                storage
                    .scan_review_items()
                    .by_path(&unit.key)
                    .await
                    .expect("by_path"),
            ),
            "an unanswered artist lookup defers the unit, adds no artist and writes no review row",
        );
    }

    // A review Adopt whose artist lookup goes unanswered answers 502 with the
    // generic text and adds nothing.
    #[tokio::test]
    async fn review_adopt_whose_artist_lookup_goes_unanswered_is_502() {
        use axum::response::IntoResponse as _;

        let (pipeline, storage, dir) =
            music_harness_with(Box::new(artist_music(ProviderAnswer::Outage))).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let err = adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
            .await
            .expect_err("an unanswered artist lookup refuses the adopt");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::BAD_GATEWAY,
                serde_json::json!({
                    "code": "upstream",
                    "message": "an upstream service failed",
                }),
                0,
            ),
            (
                status,
                body,
                storage.artists().list().await.expect("artists").len(),
            ),
            "an unanswered artist lookup answers as a provider failure and adds no artist",
        );
    }

    // A confident unit whose artist the provider does not know, or refuses the
    // same way on every retry, goes to review with its match, adding nothing.
    #[tokio::test]
    async fn a_confident_unit_whose_artist_the_provider_does_not_know_goes_to_review() {
        for answer in [ProviderAnswer::Gone, ProviderAnswer::Refused] {
            let (pipeline, storage, dir) = music_harness_with(Box::new(artist_music(answer))).await;
            let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

            let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

            assert_eq!(
                (UnitVerdict::NeedsReview, 0, true),
                (
                    verdict,
                    storage.artists().list().await.expect("artists").len(),
                    storage
                        .scan_review_items()
                        .by_path(&unit.key)
                        .await
                        .expect("by_path")
                        .is_some(),
                ),
                "an artist the provider refuses ({answer:?}) goes to review and adds no artist",
            );
        }
    }

    // A review Adopt naming an artist the provider does not know is refused with a
    // 400 saying so, and adds nothing.
    #[tokio::test]
    async fn review_adopt_of_an_artist_the_provider_does_not_know_is_400_naming_why() {
        use axum::response::IntoResponse as _;

        let (pipeline, storage, dir) =
            music_harness_with(Box::new(artist_music(ProviderAnswer::Gone))).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let err = adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
            .await
            .expect_err("an unknown artist refuses the adopt");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "code": "bad_request",
                    "message": "the picked artist could not be resolved at the metadata provider",
                }),
                0,
            ),
            (
                status,
                body,
                storage.artists().list().await.expect("artists").len(),
            ),
            "an unknown artist answers 400 with the sentence saying why and adds no artist",
        );
    }

    #[derive(Debug, Clone, Copy)]
    enum ManualAdd {
        Artist,
        Album,
    }

    fn manual_add_music(
        storage: Arc<OnceLock<Storage>>,
        adds: ManualAdd,
    ) -> FakeMusicMetadataProvider {
        music_records(true).before_each_call(Arc::new(move |call| {
            let storage = Arc::clone(&storage);
            Box::pin(async move {
                assert_never_searched_or_browsed(call);
                let storage = storage
                    .get()
                    .expect("the test hands the double its storage");
                match (adds, call) {
                    (ManualAdd::Artist, MusicCall::Artist) => {
                        seed_artist(storage, ARTIST_MB, "Stored").await;
                    }
                    (ManualAdd::Album, MusicCall::ReleaseGroup) => {
                        let artist = storage
                            .artists()
                            .by_mb_id(&mbid(ARTIST_MB))
                            .await
                            .expect("by_mb_id")
                            .expect("the adoption added the artist");
                        seed_album(storage, artist.id, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
                    }
                    _ => {}
                }
            })
        }))
    }

    // An adoption whose artist a manual add stores while the adoption looks it
    // up takes that artist and adopts into it: the collision is not a failure,
    // and the manual add's artist is not removed.
    #[tokio::test]
    async fn an_adoption_takes_the_artist_a_manual_add_stored_meanwhile() {
        let handed = Arc::new(OnceLock::new());
        let (pipeline, storage, dir) = music_harness_with(Box::new(manual_add_music(
            Arc::clone(&handed),
            ManualAdd::Artist,
        )))
        .await;
        assert!(
            handed.set(storage.clone()).is_ok(),
            "the double's storage is handed once",
        );
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
            .await
            .expect("an adoption racing a manual add of its artist succeeds");

        let artists = storage.artists().list().await.expect("artists");
        assert_eq!(
            (vec!["Stored".to_owned()], true),
            (
                artists
                    .iter()
                    .map(|artist| artist.name.clone())
                    .collect::<Vec<String>>(),
                records_its_file(&storage, &unit).await,
            ),
            "the adoption took the artist the manual add stored and recorded the unit's file",
        );
    }

    // An adoption that records nothing keeps the artist it added once a manual
    // add has put an album under it meanwhile: the artist and that album stay,
    // and only the album the adoption added is removed.
    #[tokio::test]
    async fn an_artist_a_manual_add_used_during_the_adoption_stays() {
        let handed = Arc::new(OnceLock::new());
        let (pipeline, storage, dir) = music_harness_with(Box::new(manual_add_music(
            Arc::clone(&handed),
            ManualAdd::Album,
        )))
        .await;
        assert!(
            handed.set(storage.clone()).is_ok(),
            "the double's storage is handed once",
        );
        let unit = stage_gap_unit_holding_another_albums_file(&dir);

        pipeline.process(&unit, 1_000).await.expect("music pass");

        let artist = storage
            .artists()
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .expect("the artist a manual add used stays");
        assert_eq!(
            flag_map(&[(MUSIC_ALBUM, false)]),
            monitored_albums(&storage, artist.id).await,
            "the manual add's album stays; the album the adoption added is removed",
        );
    }

    // An artist the adoption cannot store fails the adoption with that storage
    // error, and no row is left behind.
    #[tokio::test]
    async fn an_adoption_whose_artist_cannot_be_stored_fails_and_adds_nothing() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        cider_test_support::fault::fail_inserts(&storage, "artists").await;

        let err = pipeline
            .process(&unit, 1_000)
            .await
            .expect_err("an artist that cannot be stored fails the adoption");

        assert_eq!(
            (true, 0, None),
            (
                err.to_string().contains("injected fault"),
                storage.artists().list().await.expect("artists").len(),
                storage
                    .albums()
                    .by_mb_id(&mbid(RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "the adoption fails with the storage error and adds no artist or album: {err}",
        );
    }

    // An adopt that fails part-way, before any file lands, still removes the album
    // and the artist the adoption added, and its own error is the one returned.
    #[tokio::test]
    async fn an_artist_and_album_added_for_an_adoption_that_fails_part_way_are_removed_again() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        cider_test_support::fault::fail_inserts(&storage, "track_files").await;

        let err = pipeline
            .process(&unit, 1_000)
            .await
            .expect_err("a failed file record fails the adopt");

        assert!(
            err.to_string().contains("injected fault"),
            "the adopt's own error is returned, got {err}",
        );
        assert_eq!(
            (0, None),
            (
                storage.artists().list().await.expect("artists").len(),
                storage
                    .albums()
                    .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "the artist and the album the adoption added are removed again",
        );
    }

    // With Plex and Jellyfin both live and all three legs wired, the scan's
    // post-run refresh asks each server once per media type: one Plex section
    // per leg and one Jellyfin library per leg, never a leg twice.
    #[tokio::test]
    async fn a_scan_refreshes_plex_and_jellyfin_once_per_wired_media_type() {
        let plex = cider_test_support::mocks::plex_mock().await;
        let jellyfin = cider_test_support::mocks::jellyfin_mock().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let events = Arc::new(bus);
        let mut config = boot_config(&plex);
        config.jellyfin = crate::config::JellyfinBlock {
            url: Some(jellyfin.uri()),
            api_key: Some(cider_common::config::SecretString::new(
                cider_test_support::mocks::JELLYFIN_API_KEY.to_owned(),
            )),
        };
        let egress = cider_common::settings_validation::EgressPolicy::new(true);
        let live_plex = crate::movies::build_plex(&config.plex, egress.clone())
            .expect("the boot Plex block builds")
            .map(Arc::new);
        let live_jellyfin = crate::movies::build_jellyfin(&config.jellyfin, egress)
            .expect("the boot Jellyfin block builds")
            .map(Arc::new);
        let cache = cider_search::AdapterCache::default();
        let movie = Some(Arc::new(MovieCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(Arc::new)
                .expect("a TMDB key builds the provider"),
            events.clone(),
            cache.clone(),
            live_plex.clone(),
            live_jellyfin.clone(),
            AdoptionLock::default(),
        )));
        let tv = Some(Arc::new(TvCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(
                    |tmdb| -> Arc<dyn cider_metadata::SeriesMetadataProviderCore> {
                        Arc::new(tmdb)
                    },
                )
                .expect("a TMDB key builds the provider"),
            events.clone(),
            cache.clone(),
            live_plex.clone(),
            live_jellyfin.clone(),
            AdoptionLock::default(),
        )));
        let music = crate::music::build_collaborators(
            storage.clone(),
            &config,
            events.clone(),
            cache,
            live_plex,
            live_jellyfin,
        )
        .expect("build the music bundle")
        .map(Arc::new);

        CiderScanPipeline::new(
            storage.clone(),
            events,
            Arc::new(NoopLibraryPublisher),
            scan_collaborators(movie, tv, music),
            AdoptionLock::default(),
            ReviewDecisionLock::default(),
        )
        .finalize()
        .await;

        let mut plex_paths = cider_test_support::mocks::plex_refreshed_section_paths(&plex).await;
        plex_paths.sort();
        assert_eq!(
            vec![
                "/library/sections/1/refresh".to_owned(),
                "/library/sections/2/refresh".to_owned(),
                "/library/sections/3/refresh".to_owned(),
            ],
            plex_paths,
            "Plex refreshes each wired leg's section once",
        );
        let mut jellyfin_paths =
            cider_test_support::mocks::jellyfin_refreshed_item_paths(&jellyfin).await;
        jellyfin_paths.sort();
        let mut expected: Vec<String> = [
            cider_test_support::mocks::JELLYFIN_MOVIES_ITEM_ID,
            cider_test_support::mocks::JELLYFIN_TV_ITEM_ID,
            cider_test_support::mocks::JELLYFIN_MUSIC_ITEM_ID,
        ]
        .iter()
        .map(|item_id| format!("/Items/{item_id}/Refresh"))
        .collect();
        expected.sort();
        assert_eq!(
            expected, jellyfin_paths,
            "Jellyfin refreshes each wired leg's library once",
        );
        storage.close().await;
    }

    // A TMDB key and a MusicBrainz User-Agent, so every leg's bundle builds
    // (neither provider is called by a refresh), plus a Plex block pointing at
    // `server` with sections 1, 2 and 3 for movies, series and music.
    fn boot_config(server: &MockServer) -> crate::config::CiderdConfig {
        let mut config = crate::config::CiderdConfig::default();
        config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
            "test-key".to_owned(),
        ));
        config.metadata.music.user_agent = Some("cider/0.1.0 (you@example.com)".to_owned());
        config.plex = crate::config::PlexBlock {
            url: Some(server.uri()),
            token: Some(cider_common::config::SecretString::new(
                "boot-token".to_owned(),
            )),
            movies_section: Some("1".to_owned()),
            series_section: Some("2".to_owned()),
            music_section: Some("3".to_owned()),
        };
        config
    }

    async fn remix_single_musicbrainz() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/artist/{REMIXER_MB}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": REMIXER_MB,
                "name": "Alligatorz",
                "sort-name": "Alligatorz",
                "type": "Group",
                "genres": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/ws/2/release-group/{REMIX_RELEASE_GROUP_MB}"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": REMIX_RELEASE_GROUP_MB,
                "title": REMIX_SINGLE,
                "primary-type": "Single",
                "first-release-date": "2023-01-01",
                "releases": [{ "id": REMIX_RELEASE_MB, "status": "Official" }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("release-group", REMIX_RELEASE_GROUP_MB))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "release-count": 1,
                "release-offset": 0,
                "releases": [{
                    "id": REMIX_RELEASE_MB,
                    "title": REMIX_SINGLE,
                    "status": "Official",
                    "date": "2023-01-01",
                    "media": [{ "position": 1, "format": "Digital Media", "track-count": 1 }],
                    "release-group": { "id": REMIX_RELEASE_GROUP_MB, "title": REMIX_SINGLE }
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release/{REMIX_RELEASE_MB}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": REMIX_RELEASE_MB,
                "title": REMIX_SINGLE,
                "media": [{
                    "position": 1,
                    "tracks": [{
                        "number": "1",
                        "position": 1,
                        "title": "Choo Choo - Alligatorz Remix",
                        "length": 180_000,
                        "artist-credit": [{ "name": "Alligatorz", "joinphrase": "" }]
                    }]
                }]
            })))
            .mount(&server)
            .await;
        server
    }

    fn musicbrainz_at(server: &MockServer) -> Box<dyn MusicMetadataProviderCore> {
        let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("the base url parses");
        let config = MusicBrainzConfig::new(MUSICBRAINZ_USER_AGENT.to_owned())
            .expect("the user agent is accepted")
            .with_base_url(base);
        Box::new(MusicBrainzProvider::create(config).expect("the provider builds"))
    }

    struct EditionAlbum {
        artist: &'static str,
        artist_name: &'static str,
        release_group: &'static str,
        title: &'static str,
        first_release: &'static str,
        fixture: &'static str,
    }

    #[derive(Clone, Copy)]
    struct EditionFile {
        name: &'static str,
        disc: u32,
        track: u32,
        title: &'static str,
        length_ms: u64,
        album: &'static str,
        album_artist: &'static str,
        release: Option<&'static str>,
        release_group: Option<&'static str>,
        recording: Option<&'static str>,
    }

    const HOME: EditionAlbum = EditionAlbum {
        artist: "1b6e8f0c-3f1a-4a52-9d1e-6c0a5b7d2e41",
        artist_name: "Electro Deluxe",
        release_group: "44935620-1ebc-4988-8825-158f7cacb73e",
        title: "Home",
        first_release: "2013-09-30",
        fixture: "home",
    };
    const HOME_STANDARD: &str = "0f34c5c5-d445-4988-9ac6-5c4d9a3ca807";
    const HOME_COLLECTOR: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
    const HOME_VINYL: &str = "35b74978-7991-45f4-945f-8c94c2114f05";
    const HOME_REMIX_FILE: EditionFile = EditionFile {
        name: "Electro Deluxe - Devil (20Syl Remix) [Bonus Track].flac",
        disc: 2,
        track: 2,
        title: "Devil (20Syl Remix) [Bonus Track]",
        length_ms: 236_669,
        album: "Home",
        album_artist: "20syl",
        release: Some(HOME_COLLECTOR),
        release_group: None,
        recording: None,
    };

    const MUSHROOM_JAZZ: EditionAlbum = EditionAlbum {
        artist: "723644fe-d2b7-4b9c-a8e8-9ed7d5cdb476",
        artist_name: "Mark Farina",
        release_group: "9fd99ada-766e-3b8d-8b39-68748ed5acd6",
        title: "Mushroom Jazz",
        first_release: "1996-10-22",
        fixture: "mushroom_jazz",
    };
    const MUSHROOM_JAZZ_STANDARD: &str = "2e6203fe-3143-43a8-bd82-a48c235092ca";
    const MUSHROOM_JAZZ_REISSUE: &str = "fa87e3c9-fb29-4eeb-a0e9-e680ce9e176f";
    const MUSHROOM_JAZZ_FILES: [EditionFile; 12] = [
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 01 - Bosha Nova.flac",
            1,
            "Bosha Nova",
            309_373,
            "110320bf-2590-467a-9f2b-7c069079df3b",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 02 - Remember Me.flac",
            2,
            "Remember Me",
            253_827,
            "f2602347-7986-4251-9c9d-378e63c4ad1a",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 03 - Get This.flac",
            3,
            "Get This",
            351_733,
            "629eb46f-082e-4778-bfcb-514d72e5f325",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 04 - Pick Me Up.flac",
            4,
            "Pick Me Up",
            271_787,
            "46280d8f-236d-4741-ae3e-41a2be985d22",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 05 - Gibby Music.flac",
            5,
            "Gibby Music",
            486_253,
            "a905fb80-d052-4df5-a467-2918c7eb4f1b",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 06 - Midnight Calling.flac",
            6,
            "Midnight Calling",
            315_800,
            "1d4c6025-a75e-43ba-82bc-630724e49d9a",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 07 - Midnight Calling (Fly Amanita mix).flac",
            7,
            "Midnight Calling (Fly Amanita mix)",
            210_147,
            "37386c8e-5af5-4acb-a738-61e474274dd4",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 08 - If We Lose Our Way.flac",
            8,
            "If We Lose Our Way",
            451_480,
            "344885dc-a58f-449a-9a3d-f184b29ac347",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 09 - In Hale.flac",
            9,
            "In Hale",
            577_720,
            "a23cbbe8-1cff-456c-a605-935f3bc98a5b",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 10 - Warm Chill.flac",
            10,
            "Warm Chill",
            393_827,
            "21f2fc5b-9b99-4c8b-b23d-e1e7e2b69253",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 11 - Music Use It.flac",
            11,
            "Music Use It",
            346_387,
            "b038fd31-c4f1-4ed2-bcad-57f44e34652c",
        ),
        mushroom_jazz_file(
            "Mark Farina - Mushroom Jazz - 12 - Longevity.flac",
            12,
            "Longevity",
            310_253,
            "f0c01d59-4ee6-4dbb-8b47-654eb15b13b1",
        ),
    ];

    const LIQUID_SPIRIT: EditionAlbum = EditionAlbum {
        artist: "7ac1e33f-0cdf-4e81-b914-41830700d746",
        artist_name: "Gregory Porter",
        release_group: "eb676be9-13af-42b0-9ad2-b066d3313462",
        title: "Liquid Spirit",
        first_release: "2013-03-28",
        fixture: "liquid_spirit",
    };
    const LIQUID_SPIRIT_STANDARD: &str = "5517ec30-b391-4141-bf6c-f8365f8934a7";
    const LIQUID_SPIRIT_DELUXE: &str = "34a597d4-2708-4e57-acb5-b3b0d0d880fa";
    const LIQUID_SPIRIT_DIGITAL: &str = "e32c3790-bed4-4222-833c-1692cdee8e96";
    const LIQUID_SPIRIT_REMIX_FILE: EditionFile = EditionFile {
        name: "Gregory Porter - Liquid Spirit (20syl Remix).flac",
        disc: 1,
        track: 18,
        title: "Liquid Spirit (20syl Remix)",
        length_ms: 207_830,
        album: "Liquid Spirit",
        album_artist: "Gregory Porter",
        release: Some(LIQUID_SPIRIT_DELUXE),
        release_group: None,
        recording: None,
    };
    const LIQUID_SPIRIT_STANDARD_TRACKS: [(&str, u64, &str); 14] = [
        ("01 - No Love Dying.flac", 236_320, "No Love Dying"),
        ("02 - Liquid Spirit.flac", 216_186, "Liquid Spirit"),
        ("03 - Lonesome Lover.flac", 191_133, "Lonesome Lover"),
        (
            "04 - Water Under Bridges.flac",
            212_560,
            "Water Under Bridges",
        ),
        ("05 - Hey Laura.flac", 199_426, "Hey Laura"),
        ("06 - Musical Genocide.flac", 225_280, "Musical Genocide"),
        ("07 - Wolfcry.flac", 250_066, "Wolfcry"),
        ("08 - Free.flac", 301_346, "Free"),
        ("09 - Brown Grass.flac", 257_493, "Brown Grass"),
        ("10 - Wind Song.flac", 203_840, "Wind Song"),
        ("11 - The In Crowd.flac", 217_133, "The In Crowd"),
        ("12 - Movin.flac", 289_733, "Movin’"),
        (
            "13 - When Love Was King.flac",
            412_906,
            "When Love Was King",
        ),
        (
            "14 - I Fall in Love Too Easily.flac",
            469_000,
            "I Fall in Love Too Easily",
        ),
    ];

    const OLDER: EditionAlbum = EditionAlbum {
        artist: "def226b0-7990-4b38-ab1a-7740461844dc",
        artist_name: "Yael Naïm",
        release_group: "a970c07b-3b11-4162-980e-96017f5063be",
        title: "Older",
        first_release: "2015-03-16",
        fixture: "older",
    };
    const OLDER_STANDARD: &str = "2132c646-cdb9-4860-bf3e-631b9f01599f";
    const OLDER_DELUXE: &str = "9fac9bdc-c2c6-4b69-8268-f3dd3af51408";
    const OLDER_REMIX_FILE: EditionFile = EditionFile {
        name: "Yael Naim - Walk Walk (20syl Remix).flac",
        disc: 2,
        track: 3,
        title: "Walk Walk (20syl Remix)",
        length_ms: 176_901,
        album: "Older",
        album_artist: "Yael Naim",
        release: Some(OLDER_DELUXE),
        release_group: None,
        recording: None,
    };

    const CREME: EditionAlbum = EditionAlbum {
        artist: "4bbdf42c-4fb0-45a4-a9c6-fa11f168fa98",
        artist_name: "Grödash",
        release_group: "3a8586b8-ec39-4af1-b8bc-43ecac208bb6",
        title: "Crème 2 la crème (Summertape)",
        first_release: "2013-08-26",
        fixture: "creme",
    };
    const CREME_STANDARD: &str = "4a54119d-5a8d-450c-a2ca-81a81067ef0a";
    const CREME_REMIX_FILE: EditionFile = EditionFile {
        name: "Grödash - Sucre pimenté (feat. Oxmo Puccino, Orelsan, Greg Frite, Busta Flex, \
               Youssoupha, Dabaaz, 3010, 20Syl) (Remix).flac",
        disc: 1,
        track: 23,
        title: "Sucre pimenté (feat. Oxmo Puccino, Orelsan, Greg Frite, Busta Flex, Youssoupha, \
                Dabaaz, 3010, 20Syl) (Remix)",
        length_ms: 241_110,
        album: "Crème 2 la crème",
        album_artist: "Grödash",
        release: None,
        release_group: None,
        recording: None,
    };

    const fn mushroom_jazz_file(
        name: &'static str,
        track: u32,
        title: &'static str,
        length_ms: u64,
        recording: &'static str,
    ) -> EditionFile {
        EditionFile {
            name,
            disc: 1,
            track,
            title,
            length_ms,
            album: "Mushroom Jazz",
            album_artist: "Mark Farina",
            release: Some(MUSHROOM_JAZZ_REISSUE),
            release_group: Some(MUSHROOM_JAZZ.release_group),
            recording: Some(recording),
        }
    }

    fn liquid_spirit_deluxe_files() -> Vec<EditionFile> {
        (1..)
            .zip(LIQUID_SPIRIT_STANDARD_TRACKS)
            .map(|(track, (name, length_ms, title))| EditionFile {
                name,
                track,
                title,
                length_ms,
                ..LIQUID_SPIRIT_REMIX_FILE
            })
            .chain([LIQUID_SPIRIT_REMIX_FILE])
            .collect()
    }

    fn musicbrainz_fixture(name: &str) -> serde_json::Value {
        let path = format!(
            "{}/../../crates/cider-metadata/tests/fixtures/musicbrainz/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = fs::read_to_string(&path).expect("the MusicBrainz fixture reads");
        serde_json::from_str(&text).expect("the MusicBrainz fixture parses")
    }

    // A release-group search, the review pass's search of a row its candidates
    // did not prove included, finds nothing.
    async fn search_finds_nothing(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0,
                "offset": 0,
                "release-groups": []
            })))
            .mount(server)
            .await;
    }

    // Serves `album`'s artist, its release group, its release browse, and each
    // `(release, times)` lookup exactly `times` times.
    async fn edition_musicbrainz(album: &EditionAlbum, lookups: &[(&str, u64)]) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/artist/{}", album.artist)))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": album.artist,
                "name": album.artist_name,
                "sort-name": album.artist_name,
                "type": "Person",
                "genres": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{}", album.release_group)))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": album.release_group,
                "title": album.title,
                "primary-type": "Album",
                "first-release-date": album.first_release,
                "releases": [{ "status": "Official" }]
            })))
            .mount(&server)
            .await;
        search_finds_nothing(&server).await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("release-group", album.release_group))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                    "release_browse_{}",
                    album.fixture
                ))),
            )
            .mount(&server)
            .await;
        for (release, times) in lookups {
            let fixture = format!("release_{}_{}", album.fixture, &release[..8]);
            Mock::given(method("GET"))
                .and(path(format!("/ws/2/release/{release}")))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&fixture)),
                )
                .expect(*times)
                .mount(&server)
                .await;
        }
        server
    }

    fn stage_edition_unit(
        dir: &TempDir,
        album: &EditionAlbum,
        files: &[EditionFile],
    ) -> Vec<PathBuf> {
        stage_edition_folder(dir, album, album.title, files)
    }

    fn stage_edition_folder(
        dir: &TempDir,
        album: &EditionAlbum,
        folder: &str,
        files: &[EditionFile],
    ) -> Vec<PathBuf> {
        let unit = dir
            .path()
            .join("music")
            .join(album.artist_name)
            .join(folder);
        fs::create_dir_all(&unit).expect("the album folder is created");
        files
            .iter()
            .map(|file| {
                let path = unit.join(file.name);
                media_files::write_tagged_flac(
                    &path,
                    Some(Duration::from_millis(file.length_ms)),
                    &AudioTags {
                        disc: Some(file.disc),
                        track: Some(file.track),
                        title: Some(file.title),
                        artist: Some(file.album_artist),
                        album: Some(file.album),
                        album_artist: Some(file.album_artist),
                        release: file.release,
                        release_group: file.release_group,
                        recording: file.recording,
                    },
                );
                path
            })
            .collect()
    }

    fn edition_candidate(album: &EditionAlbum) -> CandidateRef {
        candidate_ref(&format!("mbid:{}:{}", album.artist, album.release_group))
    }

    async fn enqueue_edition_review(
        storage: &Storage,
        album: &EditionAlbum,
        unit: &[PathBuf],
    ) -> ScanReviewItem {
        let folder = unit
            .first()
            .and_then(|file| file.parent())
            .expect("the unit has a folder");
        review_row(
            storage,
            ReviewMedia::Music,
            folder.to_string_lossy(),
            stored_listing(&[edition_candidate(album).to_string()]),
            1_000,
        )
        .await
    }

    async fn review_adopt_edition(
        pipeline: &CiderScanPipeline,
        storage: &Storage,
        album: &EditionAlbum,
        unit: &[PathBuf],
    ) -> AdoptionOutcome {
        let item = enqueue_edition_review(storage, album, unit).await;
        pipeline
            .adopt(&item, &edition_candidate(album), Timestamp::now())
            .await
            .expect("the review Adopt records the unit")
    }

    fn adoption_summary(outcome: &AdoptionOutcome) -> (usize, bool, bool) {
        match outcome {
            AdoptionOutcome::Album(album) => {
                (album.recorded, album.unrecorded.is_empty(), album.monitored)
            }
            AdoptionOutcome::Recorded => panic!("a music Adopt answers its album"),
        }
    }

    async fn edition_album(storage: &Storage, album: &EditionAlbum) -> Album {
        storage
            .albums()
            .by_mb_id(&mbid(album.release_group))
            .await
            .expect("the album lookup succeeds")
            .expect("the Adopt added the album")
    }

    async fn album_release(storage: &Storage, album_id: i64) -> Option<String> {
        match storage
            .albums()
            .edition(album_id)
            .await
            .expect("the album's edition reads")
            .expect("the album exists")
        {
            AlbumEdition::Standard => None,
            AlbumEdition::Release(release) => Some(release.as_str().to_owned()),
        }
    }

    async fn recorded_slot(storage: &Storage, file: &Path) -> Option<(u16, u16)> {
        let recorded = storage
            .track_files()
            .by_path(file.to_str().expect("the staged path is UTF-8"))
            .await
            .expect("the track file lookup succeeds")?;
        storage
            .tracks()
            .by_id(recorded.track_id)
            .await
            .expect("the track lookup succeeds")
            .map(|track| (track.disc_number, track.track_number))
    }

    async fn recorded_track(storage: &Storage, file: &Path) -> Option<i64> {
        storage
            .track_files()
            .by_path(file.to_str().expect("the staged path is UTF-8"))
            .await
            .expect("the track file lookup succeeds")
            .map(|recorded| recorded.track_id)
    }

    // Serves HOME's artist, release group and release browse, its standard and
    // Edition Collector tracklists, and `vinyl` as the vinyl edition's, the one
    // other edition whose discs can hold a disc-2 file.
    async fn home_editions_served(vinyl: serde_json::Value) -> MockServer {
        let server = edition_musicbrainz(&HOME, &[]).await;
        for release in [HOME_STANDARD, HOME_COLLECTOR] {
            Mock::given(method("GET"))
                .and(path(format!("/ws/2/release/{release}")))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                        "release_{}_{}",
                        HOME.fixture,
                        &release[..8]
                    ))),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release/{HOME_VINYL}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(vinyl))
            .mount(&server)
            .await;
        server
    }

    // The vinyl edition listed as the Edition Collector's tracks, plus `extra`
    // titles after disc 1's last track.
    fn home_vinyl_listing(extra: &[&str]) -> serde_json::Value {
        let mut vinyl = musicbrainz_fixture(&format!(
            "release_{}_{}",
            HOME.fixture,
            &HOME_COLLECTOR[..8]
        ));
        vinyl["id"] = serde_json::json!(HOME_VINYL);
        let first = vinyl["media"][0]["tracks"]
            .as_array_mut()
            .expect("the first disc lists its tracks");
        for title in extra {
            let position = first.len() + 1;
            first.push(serde_json::json!({
                "number": position.to_string(),
                "position": position,
                "title": title,
                "length": 180_000,
                "recording": { "id": "6f0b8e4c-2b44-4f4e-9f36-3f4d6a1f3b13" },
                "artist-credit": []
            }));
        }
        vinyl
    }

    async fn store_home_standard(storage: &Storage, album_id: i64) -> Vec<cider_core::Track> {
        let standard =
            musicbrainz_fixture(&format!("release_{}_{}", HOME.fixture, &HOME_STANDARD[..8]));
        let mut stored = Vec::new();
        for listed in standard["media"][0]["tracks"]
            .as_array()
            .expect("the standard edition lists its tracks")
        {
            stored.push(
                storage
                    .tracks()
                    .create(&cider_storage::NewTrack {
                        album_id,
                        mb_id: Some(mbid(
                            listed["recording"]["id"].as_str().expect("a recording id"),
                        )),
                        disc_number: 1,
                        track_number: listed["position"]
                            .as_u64()
                            .and_then(|position| u16::try_from(position).ok())
                            .expect("a position"),
                        title: listed["title"].as_str().expect("a title").to_owned(),
                        duration_ms: listed["length"].as_i64(),
                    })
                    .await
                    .expect("the standard edition's track is stored"),
            );
        }
        stored
    }

    async fn record_home_file(
        storage: &Storage,
        dir: &TempDir,
        track: &cider_core::Track,
        name: &str,
    ) -> PathBuf {
        let recorded = dir
            .path()
            .join("music")
            .join(HOME.artist_name)
            .join("Home (2013)")
            .join(name);
        fs::create_dir_all(recorded.parent().expect("a folder")).expect("the folder is created");
        let stream =
            media_files::flac(Duration::from_millis(202_853), 16, 44_100).expect("a FLAC stream");
        fs::write(&recorded, stream).expect("the file is written");
        storage
            .track_files()
            .insert(&cider_storage::NewTrackFile {
                track_id: track.id,
                path: recorded.to_string_lossy().into_owned(),
                size_bytes: 42,
                quality: None,
                parsed: None,
                imported_at: Timestamp::now(),
                grab_id: None,
            })
            .await
            .expect("the file is recorded");
        recorded
    }

    async fn wanted_slots(storage: &Storage, album_id: i64) -> Vec<(u16, u16)> {
        let mut slots: Vec<(u16, u16)> = storage
            .tracks()
            .wanted_by_album(album_id)
            .await
            .expect("the wanted tracks read")
            .iter()
            .map(|track| (track.disc_number, track.track_number))
            .collect();
        slots.sort_unstable();
        slots
    }

    async fn optional_numbers(storage: &Storage, album_id: i64) -> Vec<u16> {
        let marked = storage
            .tracks()
            .edition_extras(album_id)
            .await
            .expect("the edition marks read");
        let mut numbers: Vec<u16> = storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("the album's tracks read")
            .iter()
            .filter(|track| marked.contains_key(&track.id))
            .map(|track| track.track_number)
            .collect();
        numbers.sort_unstable();
        numbers
    }

    fn write_flac_by(path: &Path, title: &str, artist: &str, album: &str) {
        media_files::write_tagged_flac(
            path,
            None,
            &AudioTags {
                track: Some(1),
                title: Some(title),
                artist: Some(artist),
                album: Some(album),
                ..AudioTags::default()
            },
        );
    }

    // A review search never fetches a series or its episodes.
    fn searched_series(rows: Option<Vec<SeriesCandidate>>) -> FakeSeriesMetadataProvider {
        let fake = FakeSeriesMetadataProvider::new()
            .with_tvdb_id(
                TmdbId::try_from(SHOW_TMDB).expect("tmdb"),
                TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
            )
            .before_each_call(Arc::new(|call| {
                Box::pin(async move {
                    assert!(
                        !matches!(call, SeriesCall::Series | SeriesCall::Episodes),
                        "a review search never fetches a series or its episodes",
                    );
                })
            }));
        match rows {
            Some(rows) => fake.with_candidates(rows),
            None => fake.failing(SeriesCall::Search, FakeFailure::RateLimited),
        }
    }

    fn keyed_show() -> Vec<SeriesCandidate> {
        vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)]
    }

    async fn pending_row(
        storage: &Storage,
        unit: &ScanUnit,
        media_type: ReviewMedia,
        parsed_guess: Option<ParsedGuess>,
    ) -> ScanReviewItem {
        storage
            .scan_review_items()
            .upsert(&NewScanReviewItem {
                media_type,
                path: unit.key.clone(),
                parsed_guess,
                candidates: "[]".to_owned(),
                created_at: 1_000,
            })
            .await
            .expect("enqueue review item")
    }

    fn candidate_ref(spelled: &str) -> CandidateRef {
        spelled
            .parse()
            .expect("a candidate id in its wire spelling")
    }

    fn show_candidate() -> CandidateRef {
        candidate_ref(&format!("tvdb:{SHOW_TVDB}"))
    }

    fn stored_listing<S: AsRef<str>>(ids: &[S]) -> String {
        ids.iter()
            .map(|id| serde_json::json!({ "id": id.as_ref(), "title": "", "score": 1.0 }))
            .collect::<serde_json::Value>()
            .to_string()
    }

    fn query(title: &str) -> ReviewQuery {
        ReviewQuery::parse(title).expect("a valid search title")
    }

    #[tokio::test]
    async fn a_music_review_search_asks_for_the_title_under_the_folder_artist_and_tagged_group() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param(
                "query",
                format!(
                    "rgid:{RELEASE_GROUP_MB} OR (releasegroup:(Otherness) AND \
                     artistname:({MUSIC_ARTIST}))^4 OR releasegroup:(Otherness)"
                ),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "offset": 0,
                "release-groups": [{
                    "id": RELEASE_GROUP_MB,
                    "title": "Otherness",
                    "primary-type": "Album",
                    "first-release-date": "2020-01-01",
                    "artist-credit": [{
                        "name": MUSIC_ARTIST,
                        "joinphrase": "",
                        "artist": { "id": ARTIST_MB, "name": MUSIC_ARTIST }
                    }],
                    "score": 100
                }]
            })))
            .expect(1)
            .named("the operator's title under the folder artist, with the files' release group")
            .mount(&server)
            .await;
        let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let guess = ParsedGuess::Track {
            artist: MUSIC_ARTIST.to_owned(),
            album: MUSIC_ALBUM.to_owned(),
            album_year: Some(2020),
            track_number: Some(1),
        };
        let item = pending_row(&storage, &unit, ReviewMedia::Music, Some(guess)).await;

        let found = pipeline
            .search(&item, &query("Otherness"))
            .await
            .expect("music search");

        assert_eq!(
            vec![ReviewCandidate {
                id: candidate_ref(&format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}")),
                title: "Otherness".to_owned(),
                artist: Some(MUSIC_ARTIST.to_owned()),
                year: Some(2020),
                poster_url: Some(cover_art(RELEASE_GROUP_MB)),
                release_type: Some("Album".to_owned()),
                score: 1.0,
                why: Some(MatchWhy {
                    artist: Some(Agreement::Matches),
                    title: Agreement::Matches,
                    year: YearAgreement::Unknown,
                }),
            }],
            found.candidates,
            "the search scores the release group against the folder artist and the operator's title",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_music_review_search_of_a_folder_naming_no_artist_is_unsearchable() {
        let (pipeline, storage, dir) = music_harness().await;
        let key = dir
            .path()
            .join("music")
            .join(MUSIC_ARTIST)
            .join("(2014) [FLAC]");
        fs::create_dir_all(&key).expect("mkdir album");
        let flac = key.join("01.flac");
        fs::write(&flac, media_files::bare_flac()).expect("write an untagged flac");
        let unit = ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&key),
            files: vec![utf8(&flac)],
        };
        let unparsed = pending_row(&storage, &unit, ReviewMedia::Music, None).await;

        let answer = pipeline.search(&unparsed, &query("Otherness")).await;

        assert!(
            matches!(
                answer,
                Err(ScanReviewError::Unsearchable(
                    super::REVIEW_SEARCH_NO_ARTIST
                ))
            ),
            "a folder that reads as nothing, whose files name no artist, has none to search \
             under: {answer:?}",
        );
    }

    #[tokio::test]
    async fn a_music_review_search_reads_the_folder_again_whatever_the_row_stored() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let stale = ParsedGuess::Track {
            artist: "TIMELESS (2024)".to_owned(),
            album: "Digital Media 01".to_owned(),
            album_year: None,
            track_number: None,
        };
        let mut answers = Vec::new();
        for stored in [None, Some(stale)] {
            let row = pending_row(&storage, &unit, ReviewMedia::Music, stored).await;
            let found = pipeline
                .search(&row, &query(MUSIC_ALBUM))
                .await
                .expect("music search");
            answers.push((
                found.parsed_guess,
                found
                    .candidates
                    .first()
                    .map(|candidate| candidate.id.clone()),
            ));
        }

        let read = (
            Some(ParsedGuess::Track {
                artist: MUSIC_ARTIST.to_owned(),
                album: MUSIC_ALBUM.to_owned(),
                album_year: Some(2020),
                track_number: Some(1),
            }),
            Some(candidate_ref(&format!(
                "mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"
            ))),
        );
        assert_eq!(
            vec![read.clone(), read],
            answers,
            "a missing or stale stored reading searches under the folder read again",
        );
    }

    #[tokio::test]
    async fn a_review_row_whose_folder_is_gone_reads_empty_without_a_warning() {
        const MARKER: &str = "MARK_review_folder_gone";
        let capture = crate::acquire::shared::test::capture();
        let (pipeline, storage, dir) = music_harness().await;
        let unit = ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&dir.path().join("music").join("Artist").join(MARKER)),
            files: Vec::new(),
        };
        let item = pending_row(&storage, &unit, ReviewMedia::Music, None).await;

        let folders = pipeline.folders(std::slice::from_ref(&item)).await;
        let files = pipeline
            .files(&item)
            .await
            .map(|view| serde_json::to_value(view).expect("a files view serializes"));

        assert_eq!(
            (
                Ok(vec![FolderView::default()]),
                Ok(serde_json::json!({ "files": [], "more": 0 })),
                false,
            ),
            (
                folders.map_err(|err| format!("{err:?}")),
                files.map_err(|err| format!("{err:?}")),
                capture.has_line_with(&[MARKER]),
            ),
            "a gone folder reads as no files on both reads, and neither logs a line naming it",
        );
    }

    #[tokio::test]
    async fn a_movie_review_search_after_its_file_is_gone_answers_the_guess_its_name_reads() {
        let server = MockServer::start().await;
        let (pipeline, storage, dir) = movie_harness(&server).await;
        let unit = stage_movie_unit(&dir);
        let item = pending_row(&storage, &unit, ReviewMedia::Movie, None).await;
        fs::remove_file(&unit.key).expect("the movie file goes");

        let found = pipeline
            .search(&item, &query("Film"))
            .await
            .expect("movie search");

        assert_eq!(
            Some(ParsedGuess::Movie {
                title: "Film".to_owned(),
                year: Some(2020),
            }),
            found.parsed_guess,
            "the row's key still names the movie, so its guess is read from the name",
        );
    }

    #[tokio::test]
    async fn a_series_review_search_asks_for_the_operators_title() {
        let searched = searched_series(Some(keyed_show()));
        let (pipeline, storage, dir) = tv_harness_over(Box::new(searched.clone())).await;
        let unit = stage_show_unit(&dir);
        let item = pending_row(&storage, &unit, ReviewMedia::Series, None).await;

        let found = pipeline
            .search(&item, &query(SHOW_TITLE))
            .await
            .expect("series search");

        assert_eq!(
            (
                vec![SHOW_TITLE.to_owned()],
                vec![ReviewCandidate {
                    id: show_candidate(),
                    title: SHOW_TITLE.to_owned(),
                    artist: None,
                    year: Some(2019),
                    poster_url: None,
                    release_type: None,
                    score: 1.0,
                    why: Some(MatchWhy {
                        artist: None,
                        title: Agreement::Matches,
                        year: YearAgreement::Unknown,
                    }),
                }],
            ),
            (searched.queries(), found.candidates),
            "the series provider is searched for the operator's title and the keyed series scored",
        );
    }

    #[tokio::test]
    async fn a_review_search_the_provider_does_not_answer_is_provider_failed() {
        let (pipeline, storage, dir) = tv_harness_over(Box::new(searched_series(None))).await;
        let unit = stage_show_unit(&dir);
        let item = pending_row(&storage, &unit, ReviewMedia::Series, None).await;

        let answer = pipeline.search(&item, &query(SHOW_TITLE)).await;

        assert!(
            matches!(answer, Err(ScanReviewError::ProviderFailed(_))),
            "an unanswered provider search is a provider failure (502): {answer:?}",
        );
    }

    #[tokio::test]
    async fn a_review_search_of_a_disabled_library_is_unconfigured() {
        let (pipeline, storage, dir) = music_harness().await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        let item = pending_row(&storage, &unit, ReviewMedia::Movie, None).await;

        let answer = pipeline.search(&item, &query("Fight Club")).await;

        assert!(
            matches!(answer, Err(ScanReviewError::Unconfigured(reason)) if reason == cider_api::movie_routes::handlers::MOVIES_DISABLED),
            "a search of a row whose library is off answers its setting (503): {answer:?}",
        );
    }

    #[tokio::test]
    async fn a_review_search_of_each_disabled_library_is_unconfigured() {
        let (pipeline, storage, dir) = bare_pipeline().await;
        let rows = [
            (
                ReviewMedia::Series,
                stage_show_unit(&dir),
                cider_api::series_routes::handlers::SERIES_DISABLED,
            ),
            (
                ReviewMedia::Music,
                stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
                cider_api::music_routes::handlers::MUSIC_DISABLED,
            ),
        ];

        let mut expected = Vec::new();
        let mut answers = Vec::new();
        for (media, unit, disabled) in rows {
            let item = pending_row(&storage, &unit, media, None).await;
            let answer = pipeline.search(&item, &query("Title")).await;
            expected.push((
                media,
                Some(refused(StatusCode::SERVICE_UNAVAILABLE, disabled)),
            ));
            answers.push((media, answer.err().map(refusal_of)));
        }

        assert_eq!(
            expected, answers,
            "a search of a row whose library is off answers its setting (503)",
        );
    }

    #[tokio::test]
    async fn a_review_adopt_of_a_disabled_library_is_unconfigured() {
        let rows = [
            (
                MediaType::Movies,
                format!("tmdb:{MOVIE_TMDB}"),
                cider_api::movie_routes::handlers::MOVIES_DISABLED,
            ),
            (
                MediaType::Tv,
                format!("tvdb:{SHOW_TVDB}"),
                cider_api::series_routes::handlers::SERIES_DISABLED,
            ),
            (
                MediaType::Music,
                music_candidate(RELEASE_GROUP_MB),
                cider_api::music_routes::handlers::MUSIC_DISABLED,
            ),
        ];

        let mut expected: Vec<(MediaType, Result<AdoptionOutcome, Refusal>)> = Vec::new();
        let mut answers = Vec::new();
        for (media, candidate, disabled) in rows {
            let (pipeline, storage, dir) =
                scan_harness(Some(media), Arc::new(NoopLibraryPublisher), |_, _| {
                    scan_collaborators(None, None, None)
                })
                .await;
            let unit = match media {
                MediaType::Movies => stage_movie_unit(&dir),
                MediaType::Tv => stage_show_unit(&dir),
                MediaType::Music => stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
            };
            let item = review_row(
                &storage,
                media.into(),
                &unit.key,
                stored_listing(&[&candidate]),
                1_000,
            )
            .await;
            let answer = pipeline
                .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
                .await;
            expected.push((
                media,
                Err(refused(StatusCode::SERVICE_UNAVAILABLE, disabled)),
            ));
            answers.push((media, answer.map_err(refusal_of)));
        }

        assert_eq!(
            expected, answers,
            "an Adopt of a row whose library is off answers its setting (503) before it adds \
             anything",
        );
    }

    #[tokio::test]
    async fn a_missing_default_profile_is_a_configuration_error() {
        let (pipeline, storage, _dir) = music_harness().await;
        let music = storage
            .quality_profiles()
            .list()
            .await
            .expect("the quality profiles read from storage")
            .into_iter()
            .find(|record| record.profile.media_type == MediaType::Music)
            .expect("a seeded music profile");
        storage
            .quality_profiles()
            .delete(music.id)
            .await
            .expect("the unreferenced music profile deletes");

        let answer = pipeline.default_quality_profile(MediaType::Music).await;

        assert!(
            matches!(answer, Err(ScanError::Config(ref reason)) if reason == "no music quality profile configured"),
            "a media type with no quality profile is a configuration error: {answer:?}",
        );
    }

    #[tokio::test]
    async fn a_music_scan_with_no_music_profile_fails_as_a_configuration_error() {
        let (pipeline, storage, dir) = music_harness().await;
        let music = storage
            .quality_profiles()
            .default_for(MediaType::Music)
            .await
            .expect("the default lookup reads storage")
            .expect("a seeded music profile");
        storage
            .quality_profiles()
            .delete(music)
            .await
            .expect("the unreferenced music profile deletes");
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

        let answer = pipeline.process(&unit, 1_000).await;

        assert!(
            matches!(answer, Err(ScanError::Config(ref reason)) if reason == "no music quality profile configured"),
            "a confident unit whose artist add needs the missing profile fails the scan as a configuration error: {answer:?}",
        );
    }

    mod editions;
    mod fingerprints;
    mod library_copies;
    mod partials;
    mod placement;
    mod rejudge;
}
