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

use std::collections::HashSet;
use std::future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt as _, TryStreamExt as _};
use jiff::Timestamp;

use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_api::folder::FolderJudge;
use cider_api::{Agreement, MatchWhy, ReviewCandidate, ScanLive, ScanReviewError, YearAgreement};
use cider_core::{Album, CandidateRef, MediaType, RootFolder};
use cider_events::{EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher};
use cider_import::fs::FileOpError;
use cider_import::music::Listening;
use cider_import::place;
use cider_import::settle::fingerprint::Program;
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::DEFAULT_REFRESH_TIMEOUT;
use cider_metadata::MetadataError;
use cider_metadata::matcher::{self, Candidate, MatchVerdict};
use cider_parser::LibraryName;
use cider_storage::{
    NewScanReviewItem, ParsedGuess, ReviewStatus, ScanReviewItem, Storage, StorageError,
};

use crate::library_scan::walk::{self, ScanUnit, UnitOnDisk};
use crate::library_scan::{Deferral, RunEnd, ScanError, ScanPipeline, Unanswered, UnitVerdict};
use crate::movies::MovieCollaborators;
use crate::music::MusicCollaborators;
use crate::shared_parts::SharedParts;
use crate::stopping::StopSignal;
use crate::tv::TvCollaborators;

use self::song_names::Naming;

mod answers;
mod music_adopt;
mod music_judge;
pub mod plex_looks;
mod plex_merge;
mod reading;
pub mod rejudge;
mod review;
mod song_names;
mod tidy_up;
mod video;

const REFRESH_SITE: &str = "scan";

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
    folder_judge: FolderJudge,
    decisions: ReviewDecisionLock,
    stop: StopSignal,
}

impl CiderScanPipeline {
    #[must_use]
    pub fn new(
        shared: &SharedParts,
        library: Arc<dyn LibraryPublisher>,
        collaborators: ScanCollaborators,
        decisions: ReviewDecisionLock,
    ) -> Self {
        Self {
            storage: shared.storage.clone(),
            events: Arc::clone(&shared.events),
            library,
            movie: collaborators.movie,
            tv: collaborators.tv,
            music: collaborators.music,
            fingerprints: collaborators.fingerprints,
            adoptions: shared.adoptions.clone(),
            folder_judge: shared.folder_judge.clone(),
            decisions,
            stop: shared.stop.clone(),
        }
    }

    async fn default_quality_profile(&self, media: MediaType) -> Result<i64, ScanError> {
        self.storage
            .quality_profiles()
            .default_for(media)
            .await?
            .ok_or_else(|| ScanError::Config(format!("no {media} quality profile configured")))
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

    async fn leave_to_operator<Id>(
        &self,
        unit: &ScanUnit,
        parsed: Option<LibraryName>,
        searched: MatchVerdict<Id>,
        now: Timestamp,
    ) -> Result<UnitVerdict, ScanError>
    where
        Id: Clone + Into<CandidateRef> + Send + Sync,
    {
        let candidates = review_order(searched);
        self.enqueue_review(unit, parsed, &candidates, now).await?;
        Ok(if candidates.is_empty() {
            UnitVerdict::NoMatch
        } else {
            UnitVerdict::NeedsReview
        })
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

    fn listening<'unit>(&'unit self, artists: &'unit [i64]) -> Option<Listening<'unit>> {
        self.fingerprints
            .as_ref()
            .map(|program| Listening { program, artists })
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
        self.search_and_place(unit, PlacedBy::Scan, now).await
    }

    async fn list_for_operator(&self, unit: &ScanUnit, now: i64) -> Result<UnitVerdict, ScanError> {
        self.search_and_place(unit, PlacedBy::Operator, now).await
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

    async fn finalize(&self, live: &ScanLive) -> Result<RunEnd, ScanError> {
        let tidied = if self.stop.is_given() {
            RunEnd::Stopped
        } else {
            self.tidy_music_folders().await?
        };
        match tidied {
            RunEnd::Finished => {
                let Naming { end, wrote } = self.name_songs(live).await;
                let asks = match &end {
                    Ok(RunEnd::Finished) => true,
                    Ok(RunEnd::Stopped) => false,
                    // The next scan may fail at the same place, and finds in place what this run moved.
                    Err(_reason) => {
                        !self.stop.is_given() && (wrote || self.run_changed_songs().await)
                    }
                };
                if asks {
                    self.refresh_media_servers().await;
                }
                end
            }
            RunEnd::Stopped => Ok(RunEnd::Stopped),
        }
    }
}

impl CiderScanPipeline {
    async fn search_and_place(
        &self,
        unit: &ScanUnit,
        placed_by: PlacedBy,
        now: i64,
    ) -> Result<UnitVerdict, ScanError> {
        let now = Timestamp::from_second(now)
            .ok()
            .unwrap_or_else(Timestamp::now);
        let judged = match unit.media_type {
            MediaType::Movies => self.process_movie(unit, placed_by, now).await,
            MediaType::Tv => self.process_tv(unit, placed_by, now).await,
            MediaType::Music => self.process_music(unit, placed_by, now).await,
        };
        match judged {
            Ok(verdict) => Ok(verdict),
            Err(Halt::Unanswered(unanswered)) => {
                Ok(UnitVerdict::Deferred(Deferral::Unanswered(unanswered)))
            }
            Err(Halt::Failed(err)) => Err(err),
        }
    }

    // Before a restart too; a run that does not read may have.
    async fn run_changed_songs(&self) -> bool {
        self.storage
            .scan_run()
            .get()
            .await
            .map_or(true, |run| 0 < run.tidied_albums || 0 < run.named_songs)
    }

    // One scan-grain refresh per wired media type (never per file), asking every media server at once, non-fatal and time-boxed.
    async fn refresh_media_servers(&self) {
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

// Who may adopt a searched unit: the scan, as far as its files and its score allow, or the operator alone.
#[derive(Debug, Clone, Copy)]
enum PlacedBy {
    Scan,
    Operator,
}

// What an adoption did to its title: whether it added a row it kept, and whether
// a file of the unit is recorded there now.
#[derive(Debug, Clone, Copy)]
struct Adoption {
    is_new: bool,
    landed: bool,
}

// A candidate title is community-editable at TMDB and a parsed series title comes off a release-shaped directory name, so both are untrusted the same way an indexer release title is.
fn sanitized(text: &str) -> std::borrow::Cow<'_, str> {
    crate::acquire::shared::sanitize_release_title(text)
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
            .then(|| walk::read_unit(key, media, &roots)))
    })
    .await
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
