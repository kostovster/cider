//! `/api/albums/{id}/manual-import` — import the files of a completed
//! download by hand, onto the tracks of one album.
//!
//! No request carries a filesystem path: a download is named by its grab, a
//! file by its listed position and the token the listing gave it.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_core::MediaType;
use cider_import::RefusalReason;
use cider_import::music::{
    DownloadFile, FileMapping, FoundBy, MappedFile, MappedOutcome, Placement,
};
use cider_storage::Storage;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::time;
use crate::movie_routes::error::map_import_error;
use crate::music_routes::handlers::require;
use crate::music_routes::port::{ArtistLibrary, ManualImportDownload};
use crate::ws::{EventHub, LibraryAction, LibraryChange};

const MAX_MAPPED_FILES: usize = 500;

// The listing's are 64 characters.
const MAX_TOKEN_LEN: usize = 128;

/// A completed download of the album that a manual import can read.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ManualImportDownloadView {
    /// The grab that brought the download; it names the download in the
    /// file listing and the import.
    pub grab_id: i64,
    /// The release title the grab recorded.
    pub release_title: String,
    /// The download client's display name.
    pub client: String,
    /// When the release was grabbed, Unix seconds.
    pub grabbed_at: i64,
    /// The download's audio files, as its file listing shows them.
    pub file_count: usize,
    /// Their total size in bytes.
    pub size_bytes: u64,
}

impl From<ManualImportDownload> for ManualImportDownloadView {
    fn from(download: ManualImportDownload) -> Self {
        Self {
            grab_id: download.grab_id,
            release_title: download.release_title,
            client: download.client,
            grabbed_at: download.grabbed_at,
            file_count: download.file_count,
            size_bytes: download.size_bytes,
        }
    }
}

/// Why the matcher took no track for a file.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReasonView {
    /// The album is no longer in the library.
    NoAlbum,
    /// No track number came from the file's tags or name, and its title
    /// agrees with no single track.
    NoTrackNumber,
    /// The album has no track at the file's disc and number.
    NoSlot,
    /// The file's title disagrees with the track at its disc and number.
    TitleDisagrees,
    /// The file carries no title tag to compare with the track at its disc and
    /// number.
    Untitled,
}

impl From<RefusalReason> for RefusalReasonView {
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

/// What placed a file on the track proposed for it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposedByView {
    /// Its track number.
    Number,
    /// Its title.
    Title,
    /// Its MusicBrainz recording id, its title not agreeing as written.
    Recording,
}

impl From<FoundBy> for ProposedByView {
    fn from(found_by: FoundBy) -> Self {
        match found_by {
            FoundBy::Number => Self::Number,
            FoundBy::Title => Self::Title,
            FoundBy::Recording => Self::Recording,
        }
    }
}

/// Where the matcher places a file on the album.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlacementView {
    /// It fills an empty track and is proposed for it.
    Fills {
        /// The track.
        track_id: i64,
        /// What placed it there.
        by: ProposedByView,
    },
    /// It fits an empty track another file is proposed for.
    AlsoFits {
        /// The track.
        track_id: i64,
    },
    /// Its track already holds a file, which it keeps.
    Keeps {
        /// The track.
        track_id: i64,
    },
    /// It fits no track.
    Unplaced {
        /// Why.
        reason: RefusalReasonView,
    },
}

impl From<Placement> for PlacementView {
    fn from(placement: Placement) -> Self {
        match placement {
            Placement::Fills { track_id, by } => Self::Fills {
                track_id,
                by: by.into(),
            },
            Placement::AlsoFits { track_id } => Self::AlsoFits { track_id },
            Placement::Keeps { track_id } => Self::Keeps { track_id },
            Placement::Unplaced(reason) => Self::Unplaced {
                reason: reason.into(),
            },
        }
    }
}

/// One audio file of the download.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ManualImportFileView {
    /// The file's position in this listing; an import names the file by it.
    pub index: u32,
    /// Binds this listing to the file's name and size; an import carries it
    /// back, and a file changed since is refused.
    pub token: String,
    /// The file's path inside the download, for display.
    pub name: String,
    /// The file's size in bytes.
    pub size_bytes: u64,
    /// The file's title tag; `null` when untagged.
    #[schema(required = true)]
    pub title: Option<String>,
    /// The disc the file's tags and name place it on.
    pub disc: u16,
    /// The track number its tags or name give; `null` when none does.
    #[schema(required = true)]
    pub track: Option<u16>,
    /// Where the matcher places the file; only a `fills` file is proposed.
    pub placement: PlacementView,
}

impl ManualImportFileView {
    fn from_file(file: DownloadFile) -> Result<Self, CiderError> {
        Ok(Self {
            index: u32::try_from(file.index).map_err(|_overflow| {
                CiderError::Internal("download lists too many files".to_owned())
            })?,
            token: file.token,
            name: file.name,
            size_bytes: file.size_bytes,
            title: file.title,
            disc: file.disc,
            track: file.track,
            placement: file.placement.into(),
        })
    }
}

/// One file of the download mapped to a track of the album.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManualImportFileRequest {
    /// The file's `index` in the listing.
    pub index: u32,
    /// The file's `token` in the listing.
    pub token: String,
    /// The album track the file is for.
    pub track_id: i64,
}

/// `POST /api/albums/{id}/manual-import/{grab_id}` body: the files to import.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManualImportRequest {
    /// Each file to import and its track; at least one, at most 500.
    pub files: Vec<ManualImportFileRequest>,
}

impl ManualImportRequest {
    fn into_mappings(self) -> Result<Vec<FileMapping>, CiderError> {
        if self.files.is_empty() || MAX_MAPPED_FILES < self.files.len() {
            return Err(CiderError::BadRequest(format!(
                "map between 1 and {MAX_MAPPED_FILES} files"
            )));
        }
        self.files
            .into_iter()
            .map(|file| {
                if file.token.is_empty() || MAX_TOKEN_LEN < file.token.len() {
                    return Err(CiderError::BadRequest(
                        "a file token is missing or too long".to_owned(),
                    ));
                }
                Ok(FileMapping {
                    index: usize::try_from(file.index).map_err(|_overflow| {
                        CiderError::BadRequest("a file index is out of range".to_owned())
                    })?,
                    token: file.token,
                    track_id: file.track_id,
                })
            })
            .collect()
    }
}

/// What became of one mapped file.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ManualImportOutcomeView {
    /// The file landed as the track's file.
    Imported,
    /// The track's file was already these exact bytes.
    AlreadyLanded,
    /// The track already has a file; it was kept.
    Occupied,
    /// A different file is where the track's file goes; it was kept.
    Conflict,
}

impl From<MappedOutcome> for ManualImportOutcomeView {
    fn from(outcome: MappedOutcome) -> Self {
        match outcome {
            MappedOutcome::Imported => Self::Imported,
            MappedOutcome::AlreadyLanded => Self::AlreadyLanded,
            MappedOutcome::Occupied => Self::Occupied,
            MappedOutcome::Conflict => Self::Conflict,
        }
    }
}

/// The outcome of one mapped file.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ManualImportResultView {
    /// The file's `index` in the listing.
    pub index: u32,
    /// The track it was mapped to.
    pub track_id: i64,
    /// What became of it.
    pub outcome: ManualImportOutcomeView,
}

impl ManualImportResultView {
    fn from_mapped(mapped: &MappedFile) -> Result<Self, CiderError> {
        Ok(Self {
            index: u32::try_from(mapped.index).map_err(|_overflow| {
                CiderError::Internal("mapped file index overflow".to_owned())
            })?,
            track_id: mapped.track_id,
            outcome: mapped.outcome.into(),
        })
    }
}

/// `GET /api/albums/{id}/manual-import` — the album's completed downloads a
/// manual import can read, newest grab first.
#[utoipa::path(get, path = "/api/albums/{id}/manual-import", tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Downloads", body = [ManualImportDownloadView]),
        (status = 404, description = "No such album"),
        (status = 503, description = "Music library disabled")),
    security(("api_key" = [])))]
pub async fn list_manual_import_downloads(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<ManualImportDownloadView>>, CiderError> {
    let downloads = require(library)?
        .manual_import_downloads(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(downloads.into_iter().map(Into::into).collect()))
}

/// `GET /api/albums/{id}/manual-import/{grab_id}` — the audio files of the
/// download grab `grab_id` brought, with the matcher's proposal for each.
#[utoipa::path(get, path = "/api/albums/{id}/manual-import/{grab_id}", tag = "albums",
    params(
        ("id" = i64, Path, description = "Album id"),
        ("grab_id" = i64, Path, description = "The grab that brought the download")),
    responses(
        (status = 200, description = "Audio files", body = [ManualImportFileView]),
        (status = 404, description = "No such album, or the download is gone from its client"),
        (status = 422, description = "The download has not finished, or is not inside its client's directory"),
        (status = 503, description = "Music library disabled"),
        (status = 504, description = "The download client took no connection or did not answer within a few seconds")),
    security(("api_key" = [])))]
pub async fn list_manual_import_files(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, grab_id)): Path<(i64, i64)>,
) -> Result<Json<Vec<ManualImportFileView>>, CiderError> {
    let files = require(library)?
        .manual_import_files(id, grab_id)
        .await
        .map_err(map_import_error)?;
    files
        .into_iter()
        .map(ManualImportFileView::from_file)
        .collect::<Result<_, _>>()
        .map(Json)
}

/// `POST /api/albums/{id}/manual-import/{grab_id}` — import the mapped files of
/// the download onto the album's tracks.
///
/// A track that already has a file keeps it; each file's outcome is reported.
/// When a file landed or was recorded in place, open views hear that the
/// album's artist changed.
#[utoipa::path(post, path = "/api/albums/{id}/manual-import/{grab_id}", tag = "albums",
    params(
        ("id" = i64, Path, description = "Album id"),
        ("grab_id" = i64, Path, description = "The grab that brought the download")),
    request_body = ManualImportRequest,
    responses(
        (status = 200, description = "Per-file outcomes", body = [ManualImportResultView]),
        (status = 400, description = "No file, too many, a track not on the album, or a file or track named twice"),
        (status = 404, description = "No such album, or the download is gone from its client"),
        (status = 409, description = "The download's files changed since they were listed"),
        (status = 422, description = "The download has not finished, or is not inside its client's directory"),
        (status = 503, description = "Music library disabled"),
        (status = 504, description = "The download client took no connection or did not answer within a few seconds")),
    security(("api_key" = [])))]
pub async fn manual_import(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path((id, grab_id)): Path<(i64, i64)>,
    body: AppJson<ManualImportRequest>,
) -> Result<Json<Vec<ManualImportResultView>>, CiderError> {
    let library = require(library)?;
    let mappings = body.into_inner().into_mappings()?;
    let mapped = library
        .manual_import(id, grab_id, &mappings, time::now_whole_second())
        .await
        .map_err(map_import_error)?;
    if mapped.iter().any(|file| {
        matches!(
            file.outcome,
            MappedOutcome::Imported | MappedOutcome::AlreadyLanded
        )
    }) {
        publish_artist_changed(&storage, &hub, id).await;
    }
    mapped
        .into_iter()
        .map(|file| ManualImportResultView::from_mapped(&file))
        .collect::<Result<_, _>>()
        .map(Json)
}

// Tell open views the artist of `album_id` changed. The import has already
// committed, so an album that cannot be read is logged, never an error.
async fn publish_artist_changed(storage: &Storage, hub: &EventHub, album_id: i64) {
    match storage.albums().by_id(album_id).await {
        Ok(Some(album)) => hub.publish_library(LibraryChange::new(
            MediaType::Music,
            LibraryAction::Changed,
            album.artist_id,
        )),
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(album_id, error = %err, "manual import: could not read the album's artist");
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{MAX_MAPPED_FILES, ManualImportFileRequest, ManualImportRequest};

    fn request(count: usize, token: &str) -> ManualImportRequest {
        ManualImportRequest {
            files: (0..count)
                .map(|index| ManualImportFileRequest {
                    index: u32::try_from(index).expect("index"),
                    token: token.to_owned(),
                    track_id: 1,
                })
                .collect(),
        }
    }

    #[test]
    fn an_empty_oversized_or_badly_tokened_request_is_refused() {
        let refused = [
            request(0, "t"),
            request(MAX_MAPPED_FILES + 1, "t"),
            request(1, ""),
            request(1, &"t".repeat(129)),
        ]
        .into_iter()
        .map(|request| request.into_mappings().is_err())
        .collect::<Vec<_>>();
        assert_eq!(
            (vec![true; 4], 1),
            (
                refused,
                request(1, "t").into_mappings().expect("valid").len()
            ),
            "only a request of 1 to 500 files with bounded tokens maps",
        );
    }
}
