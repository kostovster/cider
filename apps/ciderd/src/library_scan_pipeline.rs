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

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt as _, TryStreamExt as _};
use jiff::Timestamp;

use cider_api::config_routes::library_scan::{ReviewDecisionLock, ReviewQuery};
use cider_api::movie_routes::handlers::MOVIES_DISABLED;
use cider_api::music_routes::handlers::MUSIC_DISABLED;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_api::{
    AdoptionOutcome, Agreement, FileTagsView, FolderView, MatchWhy, ReviewCandidate,
    ReviewFileView, ReviewFilesView, ReviewSearch, ScanReviewError, ScanReviewExecutor,
    UnrecordedFile, YearAgreement,
};
use cider_core::{Album, CandidateRef, MediaType, MusicRef, RootFolder};
use cider_events::{EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher};
use cider_import::fs::FileOpError;
use cider_import::music::{Listening, parse};
use cider_import::place;
use cider_import::settle::fingerprint::Program;
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::DEFAULT_REFRESH_TIMEOUT;
use cider_metadata::MetadataError;
use cider_metadata::matcher::{self, Candidate, MatchVerdict};
use cider_parser::LibraryName;
use cider_storage::repo::{NewScanReviewItem, ParsedGuess, ReviewStatus, ScanReviewItem};
use cider_storage::{Storage, StorageError};

use crate::library_scan::{
    Deferral, ScanError, ScanPipeline, ScanUnit, Unanswered, UnitOnDisk, UnitVerdict,
};
use crate::movies::MovieCollaborators;
use crate::music::MusicCollaborators;
use crate::tv::TvCollaborators;

use self::answers::music_review_answer;
use self::video::{SeriesKeying, keyed_series_candidates};

mod answers;
mod music_adopt;
mod music_judge;
mod plex_merge;
mod reading;
pub mod rejudge;
mod video;

const REFRESH_SITE: &str = "scan";

const REVIEW_FOLDER_EMPTY: &str = "the folder holds no file to adopt now: it was moved, emptied \
    or deleted; skip the row, or scan again";

const REVIEW_ROOT_UNMOUNTED: &str =
    "the root folder is empty or cannot be read, as when its disk is not mounted";

const REVIEW_FOLDER_READ_IN_PART: &str = "no file to adopt was read, and a folder or a file in it \
    cannot be read or has a name that is not UTF-8";

const REVIEW_FOLDER_OUTSIDE_ROOTS: &str = "the folder is no longer under a library root folder; \
    skip the row, or add its root folder and scan again";

const ADOPT_UNANSWERED: &str =
    "the metadata provider did not answer a lookup the adoption needs; try again";

const REVIEW_SEARCH_UNANSWERED: &str = "the metadata provider did not answer the search; try again";

const REVIEW_SEARCH_NO_ARTIST: &str =
    "this folder names no artist to search under; rename it as Artist/Album and scan again";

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

    async fn parsed_again(&self, unit: &ScanUnit) -> Result<Option<LibraryName>, ScanReviewError> {
        Ok(reading::parsed(unit, &self.review_roots().await?))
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
