//! Map the orchestrator's [`ImportError`] onto the wire [`CiderError`].

use cider_common::error::CiderError;
use cider_import::{FileOpError, ImportError};

// Both error types are foreign to this crate, so the orphan rule forbids a
// `From` impl.
#[must_use]
pub fn map_import_error(err: ImportError) -> CiderError {
    // A download-client REJECTION is a caller error with an actionable reason
    // (bad category, duplicate, invalid file) — a 422 carrying the reason,
    // never an opaque 502. Checked via the accessor because this crate
    // may not depend on the download adapter crate, so it cannot name its
    // error type.
    if let Some(message) = err.download_rejection() {
        return CiderError::Unprocessable(message);
    }
    if let Some(message) = err.download_silence() {
        return CiderError::NoAnswer(message);
    }
    match err {
        ImportError::MovieNotFound { .. }
        | ImportError::MetadataNotFound { .. }
        | ImportError::DownloadItemNotFound { .. }
        | ImportError::SeriesNotFound { .. }
        | ImportError::SeasonNotFound { .. }
        | ImportError::AlbumNotFound { .. }
        | ImportError::ArtistNotFound { .. } => CiderError::NotFound,
        // A file the pipeline judged not to be the feature is the same class as
        // a file that matched nothing: the request named real rows, the content
        // is what cider declined. The message carries the numbers so a manual
        // importer can see which way the judgement went. A manual import's
        // download cider will not read from is declined content too, and an
        // artist listing more release groups than an add takes is refused
        // whole, never added in part.
        ImportError::NoMovieMatch { .. }
        | ImportError::NoMediaFile { .. }
        | ImportError::ImplausibleForRuntime { .. }
        | ImportError::LengthRefused { .. }
        | ImportError::NoEpisodeMatch { .. }
        | ImportError::DownloadRefused { .. }
        | ImportError::NoDownloadClient
        | ImportError::StillGrabbed
        | ImportError::TooManyReleaseGroups { .. }
        | ImportError::ReleaseGroupNotListed { .. } => CiderError::Unprocessable(err.to_string()),
        ImportError::ProviderRateLimited => CiderError::RateLimited,
        ImportError::AlbumFolderMissing { album_id, path } => {
            tracing::warn!(album_id, path = %path, "album folder not found or unreadable");
            CiderError::Conflict(format!("album {album_id} folder is not available on disk"))
        }
        // A listing the files no longer agree with is stale, so the operator
        // lists them again.
        ImportError::DownloadFilesChanged { .. } => CiderError::Conflict(
            "the download's files changed since they were listed; list them again".to_owned(),
        ),
        // Same 400 the write boundary and `/test` return for the same stored
        // URL, so the operator reads one verdict wherever the dial is attempted;
        // and the 400 every other grab route answers when no enabled client
        // accepts the release.
        ImportError::InvalidReference { .. }
        | ImportError::EgressBlocked { .. }
        | ImportError::NoCapableClient { .. } => CiderError::BadRequest(err.to_string()),
        ImportError::ProfileAllowsNoRelease { .. }
        | ImportError::ReleaseGroupHeldByAnotherArtist { .. }
        | ImportError::StudioAlbumsChanged { .. }
        | ImportError::NotAnUpgrade { .. }
        | ImportError::CutoffSatisfied { .. }
        | ImportError::GrabEnded { .. }
        | ImportError::AlreadyDownloading => CiderError::Conflict(err.to_string()),
        // This crate may not name the provider's error type, so every provider
        // failure, an unknown TMDB id included, is one upstream 502.
        ImportError::Metadata(_)
        | ImportError::Download(_)
        | ImportError::ReleaseFetch { .. }
        | ImportError::ReleaseGone { .. } => CiderError::Upstream(err.to_string()),
        ImportError::Storage(storage) => CiderError::from(storage),
        ImportError::File(FileOpError::OutsideLibrary { path }) => CiderError::Conflict(format!(
            "nothing was deleted: {path} is outside every reachable root folder; mount its disk \
             or move the file into a root folder, then delete again"
        )),
        ImportError::File(_) | ImportError::MeasureLength { .. } => {
            CiderError::Internal(err.to_string())
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_common::error::CiderError;
    use cider_import::{FileOpError, ImportError};

    use super::map_import_error;

    #[test]
    fn a_title_delete_refused_outside_the_library_names_the_file_to_the_caller() {
        let path = "/elsewhere/Movie (2024)/movie.mkv";
        let mapped = map_import_error(ImportError::File(FileOpError::OutsideLibrary {
            path: path.to_owned(),
        }));
        assert_eq!(
            (
                409,
                format!(
                    "nothing was deleted: {path} is outside every reachable root folder; mount its \
                     disk or move the file into a root folder, then delete again"
                )
            ),
            (mapped.status().as_u16(), mapped.public_message()),
            "a delete refused outside every root answers 409 naming the file and what to do",
        );
    }

    #[test]
    fn a_blocked_egress_target_is_a_bad_request_carrying_the_guards_wording() {
        // The runtime dial guard must render as the same 400 the write
        // boundary and `POST /api/download-clients/{id}/test` already return for
        // the same stored url, so the operator reads one verdict wherever the
        // dial is attempted — never a 502 that blames an upstream service for
        // what is local misconfiguration.
        const REASON: &str = "download-client url host must not be a loopback or private address \
                              unless Allow local-network addresses is turned on in \
                              Settings → Network";

        let mapped = map_import_error(ImportError::EgressBlocked {
            detail: REASON.to_owned(),
        });

        assert!(
            matches!(&mapped, CiderError::BadRequest(message) if message == REASON),
            "a blocked egress target maps to a 400 carrying the guard's wording, got {mapped:?}",
        );
    }

    #[test]
    fn a_copy_already_downloading_answers_409() {
        let mapped = map_import_error(ImportError::AlreadyDownloading);

        assert_eq!(
            (
                409,
                "this copy is already downloading for this title; search again once it has \
                 finished or failed"
                    .to_owned()
            ),
            (mapped.status().as_u16(), mapped.public_message()),
            "a copy already downloading for its title answers 409 with the error's sentence",
        );
    }

    #[test]
    fn no_accepting_client_is_a_bad_request_carrying_its_detail() {
        const DETAIL: &str = "no enabled download client can service this release: a magnet / \
                              .torrent release needs an enabled qBittorrent download client";

        let mapped = map_import_error(ImportError::NoCapableClient {
            detail: DETAIL.to_owned(),
        });

        assert!(
            matches!(&mapped, CiderError::BadRequest(message) if message == DETAIL),
            "no accepting client maps to a 400 carrying its detail, got {mapped:?}",
        );
    }
}
