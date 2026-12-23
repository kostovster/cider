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
mod tests;
