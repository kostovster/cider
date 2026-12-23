//! Wire-format DTOs of the scan and review routes.

use std::future::Future;
use std::path::{Component, Path};

use cider_common::error::CiderError;
use cider_import::RefusalReason;
use cider_storage::repo::ReviewRefusal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The most files [`ReviewFilesView`] lists.
pub const REVIEW_FILES_LISTED: usize = 100;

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

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    use super::{
        REVIEW_FILES_LISTED, ReviewFileView, ReviewFilesView, UnrecordedCause, UnrecordedFile,
    };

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
