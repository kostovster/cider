//! Wire-format DTOs of the scan and review routes.

use std::future::Future;
use std::path::{Component, Path};

use cider_common::error::CiderError;
use cider_core::CandidateRef;
use cider_import::RefusalReason;
use cider_storage::{ParsedGuess, ReviewMedia, ReviewRefusal, ReviewStatus, ScanReviewItem};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};

use crate::scan_live::{NamingView, ScanRootView};

/// The most files [`ReviewFilesView`] lists.
pub const REVIEW_FILES_LISTED: usize = 100;

/// The scan-job status the UI polls — the singleton `scan_run` row without its
/// opaque durable cursor.
///
/// This is also the shape the `scan.progress` websocket frame mirrors, so the
/// review screen can drive one progress bar from either transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScanStatusView {
    /// Lifecycle state (`idle` / `running` / `completed` / `cancelled` /
    /// `failed`).
    pub state: String,
    /// When the current/last run started, Unix seconds, or `None`.
    pub started_at: Option<i64>,
    /// When the current/last run finished, Unix seconds, or `None`.
    pub finished_at: Option<i64>,
    /// Match units enumerated so far this run.
    pub total_seen: i64,
    /// Units auto-adopted this run.
    pub confident: i64,
    /// Units this run could not match confidently (`NeedsReview` verdicts);
    /// no-match units are counted in `no_match`.
    pub needs_review: i64,
    /// Units that matched nothing this run.
    pub no_match: i64,
    /// Albums whose songs this run brought into the folder and under the names
    /// of a new download.
    pub tidied_albums: i64,
    /// Songs this run wrote cider's own names into.
    pub named_songs: i64,
    /// A terminal error message when `state = 'failed'`, else `None`.
    pub error: Option<String>,
    /// Last write time, Unix seconds, or `None`.
    pub updated_at: Option<i64>,
    /// Consecutive scan ticks the run has spent waiting — on a configured
    /// metadata provider that stopped answering, or on a setting the operator
    /// has not supplied; `0` when it is not waiting. Live engine state
    /// (in-memory, per process — no stored column), so an operator can tell a
    /// provider outage (counters frozen, this rising) from a hung scan.
    pub deferred: i64,
    /// What the run is waiting on: the provider that went silent, or every
    /// missing setting plus whether the other root folders are still being
    /// scanned, have nothing left to scan, or are waiting too. `None` when it is
    /// not waiting.
    pub waiting_on: Option<String>,
    /// Each root folder's progress this run, in root-folder order, without those
    /// removed since; empty until the run's first tick.
    pub roots: Vec<ScanRootView>,
    /// How far the writing of names into the songs has got; `null` while that
    /// step is not running.
    #[schema(required = true)]
    pub naming: Option<NamingView>,
}

/// One candidate of a review row, as the scan or a search scored it; also the
/// shape of each entry of the row's stored `candidates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviewCandidate {
    /// The provider handle a decision names as its `candidate_id`
    /// (`tmdb:<n>`, `tvdb:<n>` or `mbid:<artist>:<release group>`).
    #[schema(value_type = String)]
    pub id: CandidateRef,
    /// The movie's, the series' or the album's title.
    pub title: String,
    /// The album's artist credit; `null` for a movie or a series.
    #[serde(default)]
    #[schema(required = true)]
    pub artist: Option<String>,
    /// The release or first-aired year, when the provider knows one.
    #[schema(required = true)]
    pub year: Option<u16>,
    /// The candidate's artwork: a movie's or a series' poster, an album's
    /// Cover Art Archive front cover; `null` when none is known.
    #[schema(required = true)]
    pub poster_url: Option<String>,
    /// The album's release kind (`Album`, `Ep`, `Single`, …); `null` for a
    /// movie or a series.
    #[serde(default)]
    #[schema(required = true)]
    pub release_type: Option<String>,
    /// How closely the candidate matches the folder, from 0 to 1.
    #[serde(rename = "score", alias = "title_score")]
    pub score: f64,
    /// What the score rests on.
    #[serde(default)]
    #[schema(required = true)]
    pub why: Option<MatchWhy>,
}

impl ReviewCandidate {
    /// The candidates a review row's stored `candidates` lists.
    ///
    /// # Errors
    /// The decode error of a stored list that is not one.
    pub fn decode_list(stored: &str) -> Result<Vec<Self>, serde_json::Error> {
        serde_json::from_str(stored)
    }

    /// `candidates` as a review row stores them.
    #[must_use]
    pub fn encode_list(candidates: &[Self]) -> String {
        let Ok(stored) = serde_json::to_string(candidates) else {
            unreachable!(
                "invariant: a list of candidates of string, number and enum fields always serialises"
            );
        };
        stored
    }
}

/// What a candidate's score rests on: whether its artist, title and year agree
/// with the folder's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MatchWhy {
    /// The credited artist against the folder artist; `null` for a movie or a
    /// series.
    #[schema(required = true)]
    pub artist: Option<Agreement>,
    /// The title against the folder's title.
    pub title: Agreement,
    /// The year rule's verdict against the folder's year.
    pub year: YearAgreement,
}

/// Whether one part of a candidate agrees with the folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Agreement {
    Matches,
    Differs,
}

impl Agreement {
    #[must_use]
    pub const fn of(agrees: bool) -> Self {
        if agrees { Self::Matches } else { Self::Differs }
    }
}

/// The year rule's verdict on a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum YearAgreement {
    /// Its year is within one of the folder's.
    Matches,
    /// Its year is further off, or it has none while the folder has one.
    Differs,
    /// The folder carries no year, so the rule does not apply.
    Unknown,
}

/// The library a review row's unit belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMediaView {
    /// A movie file.
    Movie,
    /// A series directory.
    Series,
    /// An artist and album directory.
    Music,
}

impl From<ReviewMedia> for ReviewMediaView {
    fn from(media: ReviewMedia) -> Self {
        match media {
            ReviewMedia::Movie => Self::Movie,
            ReviewMedia::Series => Self::Series,
            ReviewMedia::Music => Self::Music,
        }
    }
}

/// One review-queue row as the review screen reads it.
///
/// `parsed_guess` is the name the scan parsed from the unit, tagged by its
/// `type` (`movie`, `episode` or `track`); `candidates` is empty for a no-match
/// unit.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReviewItemView {
    /// Surrogate row id — the handle a decision names.
    pub id: i64,
    /// `movie` / `series` / `music`.
    pub media_type: ReviewMediaView,
    /// The match-unit key (movie file / series directory / album directory).
    pub path: String,
    /// Decoded parse output, or `None`.
    pub parsed_guess: Option<Value>,
    /// The ranked candidates; empty for a no-match unit.
    pub candidates: Vec<ReviewCandidate>,
    /// Enqueue time, Unix seconds.
    pub created_at: i64,
    /// The row's last refused Apply, or `None` when none was refused.
    pub last_refusal: Option<ReviewRefusalView>,
    /// What the unit's folder holds now.
    pub folder: FolderView,
}

/// What a review row's folder holds when the row is read: its importable
/// files, their total size and their formats.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct FolderView {
    /// The folder's importable files; 0 when the folder is gone.
    pub file_count: usize,
    /// Their total size in bytes.
    pub size_bytes: u64,
    /// Their formats (`FLAC`, `MP3`, `MKV`, …), the most common first.
    pub formats: Vec<String>,
}

/// The files of a review row's folder, by name, at most
/// [`REVIEW_FILES_LISTED`] of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReviewFilesView {
    files: Vec<ReviewFileView>,
    /// The folder's files left out of `files`.
    more: usize,
}

impl ReviewFilesView {
    /// The first [`REVIEW_FILES_LISTED`] of the folder's `files`, in order, each
    /// made a view by `view`, the rest counted in `more`.
    ///
    /// # Errors
    /// The first error `view` answers.
    pub async fn listing<T, E, F, V>(files: Vec<T>, mut view: F) -> Result<Self, E>
    where
        F: FnMut(T) -> V,
        V: Future<Output = Result<ReviewFileView, E>>,
    {
        let more = files.len().saturating_sub(REVIEW_FILES_LISTED);
        let mut listed = Vec::with_capacity(files.len().min(REVIEW_FILES_LISTED));
        for file in files.into_iter().take(REVIEW_FILES_LISTED) {
            listed.push(view(file).await?);
        }
        Ok(Self {
            files: listed,
            more,
        })
    }

    pub(super) fn naming_causes(mut self, mut refused: Vec<UnrecordedFile>) -> Self {
        for file in &mut self.files {
            file.refusal = refused
                .iter()
                .position(|left_out| left_out.file == file.name)
                .map(|at| refused.swap_remove(at).cause);
        }
        self
    }
}

/// One file of a review row's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReviewFileView {
    /// The file's path relative to the unit folder.
    pub name: String,
    /// Its size in bytes.
    pub size_bytes: u64,
    /// Its format, from its extension (`FLAC`, `M4A`, `MKV`, …).
    pub format: String,
    /// The music tags read from it; `null` outside music.
    #[schema(required = true)]
    pub tags: Option<FileTagsView>,
    /// Why the row's kept refusal left it out; `null` when it did not.
    #[schema(required = true)]
    pub refusal: Option<UnrecordedCause>,
}

/// The tags read from a music file, each `null` when the file carries none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FileTagsView {
    /// The album tag.
    #[schema(required = true)]
    pub album: Option<String>,
    /// The artist tag.
    #[schema(required = true)]
    pub artist: Option<String>,
    /// The disc number.
    #[schema(required = true)]
    pub disc: Option<u16>,
    /// The track number.
    #[schema(required = true)]
    pub track: Option<u16>,
    /// The stream's length in milliseconds.
    #[schema(required = true)]
    pub length_ms: Option<i64>,
}

/// A refused Apply of a review row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReviewRefusalView {
    /// The refusal's message, as the refused Apply answered it.
    pub message: String,
    /// When the Apply was refused, Unix seconds.
    pub refused_at: i64,
    /// The candidate id the refused Apply named.
    pub candidate_id: String,
    /// The files the Apply left out, each with its cause; empty when the
    /// refusal names no file.
    pub files: Vec<UnrecordedFile>,
    /// Whether a retry can clear the refusal: true for one that answered a
    /// `5xx`, which refuses nothing about its candidate.
    pub retryable: bool,
}

impl TryFrom<ReviewRefusal> for ReviewRefusalView {
    type Error = CiderError;

    fn try_from(refusal: ReviewRefusal) -> Result<Self, CiderError> {
        let files = refused_files(&refusal)?;
        Ok(Self {
            message: refusal.message,
            refused_at: refusal.refused_at,
            candidate_id: refusal.candidate_id,
            files,
            retryable: refusal.retryable,
        })
    }
}

#[derive(Deserialize)]
struct StoredRefusedFile {
    file: String,
    reason: String,
    cause: UnrecordedCause,
}

pub(super) fn refused_files(refusal: &ReviewRefusal) -> Result<Vec<UnrecordedFile>, CiderError> {
    let stored: Vec<StoredRefusedFile> =
        serde_json::from_str(&refusal.files).map_err(|source| CiderError::StoredData {
            what: "stored refused files are not valid JSON",
            source,
        })?;
    stored
        .into_iter()
        .map(|entry| {
            UnrecordedFile::checked(entry.file, entry.reason, entry.cause).ok_or_else(|| {
                CiderError::Internal(
                    "a stored refused file is not a path inside its unit folder".to_owned(),
                )
            })
        })
        .collect()
}

/// A bounded page of the pending review queue, in enqueue order.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReviewPage {
    /// This page's rows.
    pub items: Vec<ReviewItemView>,
    /// Pending review rows across all pages.
    pub total: u64,
    /// The applied page size.
    pub limit: i64,
    /// The applied row offset.
    pub offset: i64,
}

/// The `?limit=&offset=` query on the review-list endpoint.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReviewPageParams {
    /// Page size (defaults to `DEFAULT_REVIEW_LIMIT`, capped at
    /// `MAX_REVIEW_LIMIT`).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Row offset (defaults to 0).
    #[serde(default)]
    pub offset: Option<i64>,
}

/// The `POST /api/library/scan/review` body.
///
/// `deny_unknown_fields` so a stray key is a 400. There is intentionally **no
/// path field** — a decision names a review row by its `item_id`, never a
/// filesystem path.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewDecisionRequest {
    /// The review row this decision resolves.
    pub item_id: i64,
    /// `adopt` (pick a candidate → adopt in place) or `skip` (ignore the unit).
    pub action: String,
    /// The picked candidate's provider id (`tmdb` / `tvdb` / `mbid`, stringified
    /// uniformly). Required for `adopt`, ignored for `skip`.
    #[serde(default)]
    pub candidate_id: Option<String>,
}

/// The `POST /api/library/scan/review/{id}/search` body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewSearchRequest {
    /// The title to search for: 1 to 200 characters once trimmed.
    pub query: String,
}

/// The album a music review Adopt recorded the unit's files on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AlbumAdoption {
    /// The album's library id.
    pub album_id: i64,
    /// The artist the album is filed under.
    pub artist: String,
    /// The album's title.
    pub title: String,
    /// Files of the unit this Adopt recorded on the album.
    pub recorded: usize,
    /// Files of the unit the album already recorded.
    pub already_recorded: usize,
    /// Files deleted from disk: files of the unit that copied a file the album
    /// keeps, and recorded files a better copy from the unit replaced.
    pub removed: usize,
    /// Files of the unit left unrecorded, each with why.
    pub unrecorded: Vec<UnrecordedFile>,
    /// Whether the album is monitored after the Adopt.
    pub monitored: bool,
}

/// A file of the unit an album adoption left unrecorded, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct UnrecordedFile {
    /// The file's path relative to the unit folder.
    file: String,
    /// Why the file stays unrecorded, as an operator sentence.
    reason: String,
    /// Why the file stays unrecorded.
    cause: UnrecordedCause,
}

impl UnrecordedFile {
    /// The file at `path` in the unit folder `unit`, left unrecorded for
    /// `cause`, its sentence followed by `detail` when given; `None` when
    /// `path` is not inside `unit` or is not UTF-8.
    pub fn new(
        unit: &Path,
        path: &Path,
        cause: UnrecordedCause,
        detail: Option<&str>,
    ) -> Option<Self> {
        Self::relative_path(unit, path)
            .and_then(|file| Self::checked(file.to_owned(), cause.told_with(detail), cause))
    }

    fn checked(file: String, reason: String, cause: UnrecordedCause) -> Option<Self> {
        Path::new(&file)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
            .then_some(Self {
                file,
                reason,
                cause,
            })
    }

    /// `path` as an answer names it, relative to the unit folder `unit`;
    /// `None` when `path` is not inside `unit` or is not UTF-8.
    pub fn relative_path<'p>(unit: &Path, path: &'p Path) -> Option<&'p str> {
        path.strip_prefix(unit).ok().and_then(Path::to_str)
    }
}

/// Why an album adoption left a file of its unit unrecorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnrecordedCause {
    /// The album is no longer in the library.
    NoAlbum,
    /// No track number came from the file's tags or name, and its title agrees
    /// with no single track.
    NoTrackNumber,
    /// The album has no track at the file's disc and number.
    NoSlot,
    /// The file's title disagrees with the track at its disc and number.
    TitleDisagrees,
    /// The file carries no title tag to compare with the track at its disc and
    /// number.
    Untitled,
    /// The file matches no track of the album, for a reason that could not be
    /// told.
    NoTrack,
    /// The file's track already holds a file.
    HeldTrack,
    /// Another file of the folder claims the file's track.
    CompetingClaim,
    /// Another file holds the file's destination.
    Conflict,
    /// The library records the file on another album, and that record stays.
    OnAnotherAlbum,
    /// The file's album or release-group tags name an album other than the
    /// adopted one.
    TaggedForAnotherAlbum,
    /// The file's path is not UTF-8; such a file is never recorded.
    NonUtf8Path,
}

impl UnrecordedCause {
    /// The cause as an operator sentence, lower-case and without a full stop.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::NoAlbum => RefusalReason::NoAlbum.label(),
            Self::NoTrackNumber => RefusalReason::NoTrackNumber.label(),
            Self::NoSlot => RefusalReason::NoSlot.label(),
            Self::TitleDisagrees => RefusalReason::TitleDisagrees.label(),
            Self::Untitled => RefusalReason::Untitled.label(),
            Self::NoTrack => "it matches no track of the album",
            Self::HeldTrack => "its track already holds a file",
            Self::CompetingClaim => "another file of the folder claims its track",
            Self::Conflict => "another file holds its destination",
            Self::OnAnotherAlbum => "another album records it",
            Self::TaggedForAnotherAlbum => "its tags name another album",
            Self::NonUtf8Path => "its path is not UTF-8",
        }
    }

    /// The cause's sentence, followed by `detail` when given.
    #[must_use]
    pub fn told_with(self, detail: Option<&str>) -> String {
        detail.map_or_else(
            || self.sentence().to_owned(),
            |detail| format!("{}: {detail}", self.sentence()),
        )
    }
}

impl From<RefusalReason> for UnrecordedCause {
    fn from(reason: RefusalReason) -> Self {
        match reason {
            RefusalReason::NoAlbum => Self::NoAlbum,
            RefusalReason::NoTrackNumber => Self::NoTrackNumber,
            RefusalReason::NoSlot => Self::NoSlot,
            RefusalReason::TitleDisagrees => Self::TitleDisagrees,
            RefusalReason::Untitled => Self::Untitled,
        }
    }
}

/// What a review decision did, tagged by `state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReviewDecisionView {
    /// The unit was skipped.
    Skipped,
    /// The series or movie unit was adopted.
    Adopted,
    /// The music unit was adopted onto an album.
    AlbumAdopted(AlbumAdoption),
}

impl ReviewDecisionView {
    pub(super) const fn resolution(&self) -> ReviewStatus {
        match self {
            Self::Skipped => ReviewStatus::Skipped,
            Self::Adopted | Self::AlbumAdopted(_) => ReviewStatus::Adopted,
        }
    }
}

fn guess_value(guess: &ParsedGuess) -> Value {
    let Ok(guess_value) = serde_json::to_value(guess) else {
        unreachable!("invariant: a guess of string and number fields always serialises");
    };
    guess_value
}

pub(super) fn to_review_item_view(
    row: ScanReviewItem,
    folder: FolderView,
) -> Result<ReviewItemView, CiderError> {
    let candidates =
        ReviewCandidate::decode_list(&row.candidates).map_err(|source| CiderError::StoredData {
            what: "stored candidates is not valid JSON",
            source,
        })?;
    Ok(ReviewItemView {
        id: row.id,
        media_type: row.media_type.into(),
        path: row.path,
        parsed_guess: row.parsed_guess.as_ref().map(guess_value),
        candidates,
        created_at: row.created_at,
        last_refusal: row
            .last_refusal
            .map(ReviewRefusalView::try_from)
            .transpose()?,
        folder,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    use cider_storage::{ReviewMedia, ReviewStatus, ScanReviewItem};

    use super::{
        FolderView, REVIEW_FILES_LISTED, ReviewFileView, ReviewFilesView, ReviewMediaView,
        UnrecordedCause, UnrecordedFile, to_review_item_view,
    };

    #[test]
    fn each_review_library_is_served_as_storage_spells_it() {
        let libraries = [ReviewMedia::Movie, ReviewMedia::Series, ReviewMedia::Music];

        assert_eq!(
            libraries
                .iter()
                .map(|media| serde_json::json!(media.as_str()))
                .collect::<Vec<_>>(),
            libraries
                .iter()
                .map(|&media| serde_json::to_value(ReviewMediaView::from(media)))
                .collect::<Result<Vec<_>, _>>()
                .expect("a library serialises"),
            "the wire spells each review library as its stored column does",
        );
    }

    #[tokio::test]
    async fn a_listing_views_the_first_files_and_counts_the_rest() {
        let mut viewed = 0;
        let names: Vec<String> = (0..=REVIEW_FILES_LISTED)
            .map(|n| format!("{n:03}.flac"))
            .collect();
        let listing = ReviewFilesView::listing(names, |name| {
            viewed += 1;
            async move {
                Ok::<_, ()>(ReviewFileView {
                    name,
                    size_bytes: 1,
                    format: "FLAC".to_owned(),
                    tags: None,
                    refusal: None,
                })
            }
        })
        .await
        .expect("listing");
        let last_listed = format!("{:03}.flac", REVIEW_FILES_LISTED - 1);
        // Each listed view is the fixed one above; its name alone tells which file it is.
        assert_eq!(
            (
                REVIEW_FILES_LISTED,
                REVIEW_FILES_LISTED,
                Some(last_listed.as_str()),
                1
            ),
            (
                viewed,
                listing.files.len(),
                listing.files.last().map(|file| file.name.as_str()),
                listing.more,
            ),
            "only the first files are read into views, the rest only counted",
        );
    }

    #[test]
    fn a_corrupt_stored_candidates_value_keeps_its_decode_error_as_the_source() {
        let row = ScanReviewItem {
            id: 1,
            media_type: ReviewMedia::Movie,
            path: "/movies/Film (2020)/Film.mkv".to_owned(),
            parsed_guess: None,
            candidates: "not json".to_owned(),
            state: ReviewStatus::Pending,
            created_at: 1,
            resolved_at: None,
            last_refusal: None,
        };
        let folder = FolderView {
            file_count: 0,
            size_bytes: 0,
            formats: Vec::new(),
        };

        let err = to_review_item_view(row, folder).expect_err("corrupt candidates do not decode");

        assert_eq!(
            (500, "internal", "internal server error".to_owned(), true),
            (
                err.status().as_u16(),
                err.code(),
                err.public_message(),
                std::error::Error::source(&err)
                    .is_some_and(<dyn std::error::Error>::is::<serde_json::Error>),
            ),
            "a stored value that does not decode is cider's 500 and keeps the decode error: {err:?}",
        );
    }

    #[test]
    fn a_file_outside_its_unit_is_not_named() {
        assert_eq!(
            None,
            UnrecordedFile::new(
                Path::new("/music/Artist/Album"),
                Path::new("/music/Other Artist/Album/01 - Intro.flac"),
                UnrecordedCause::NoTrack,
                None,
            ),
            "a file outside the unit folder has no path relative to it",
        );
    }

    #[test]
    fn a_file_whose_name_is_not_utf8_is_not_named() {
        let unit = Path::new("/music/Artist/Album");
        let file = unit.join(OsStr::from_bytes(b"01 - \xff.flac"));
        assert_eq!(
            None,
            UnrecordedFile::new(unit, &file, UnrecordedCause::NonUtf8Path, None),
            "a file name that is not UTF-8 is never coerced into one",
        );
    }
}
