//! Error types for the movies orchestrator — the import pipeline and
//! [`MovieService`](crate::MovieService).

use cider_core::{LengthRefusal, QualityTier};
use cider_download::{CopyFault, DownloadError};
use cider_metadata::MetadataError;
use cider_storage::StorageError;

use crate::fs::FileOpError;
use crate::length::Unmeasured;

/// Failure modes of the import pipeline and the movie service.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// A filesystem operation failed (link/copy/commit/sanitise).
    #[error("file operation: {0}")]
    File(#[from] FileOpError),

    /// A persistence operation failed.
    #[error("storage: {0}")]
    Storage(#[from] StorageError),

    /// A metadata-provider lookup failed.
    #[error("metadata: {0}")]
    Metadata(#[from] MetadataError),

    /// A download-client operation failed.
    #[error("download client: {0}")]
    Download(#[source] DownloadError),

    /// Fetching the release's `.torrent` or `.nzb` file before its grab failed
    /// for a reason that says nothing against the copy: the indexer or the
    /// network failed (a server error, a rate limit, an error reply, a page
    /// that is not the file). `detail` names what was fetched, never a
    /// credential.
    #[error("release fetch failed: {detail}")]
    ReleaseFetch {
        /// What was fetched and why it failed.
        detail: String,
    },

    /// The indexer answered the release's `.torrent` or `.nzb` link with 404
    /// Not Found or 410 Gone, so this copy cannot be fetched again. `detail`
    /// names what was fetched, never a credential.
    #[error("release fetch failed: {detail}")]
    ReleaseGone {
        /// What was fetched and how the indexer answered.
        detail: String,
    },

    /// A stored download-client URL is not a permitted egress target under the
    /// operator's policy — or its hostname resolved to, or a redirect named, a
    /// blocked address — so the client was never dialled. `detail` is the
    /// egress guard's own rejection wording — the same text the API write
    /// boundary and the `/test` probe return.
    #[error("{detail}")]
    EgressBlocked {
        /// The guard's rejection message, naming the offending field and the
        /// operator's two remedies.
        detail: String,
    },

    /// No enabled download client's kind accepts the release, so nothing was
    /// pushed anywhere. `detail` names the client the release needs.
    #[error("{detail}")]
    NoCapableClient {
        /// Which client kind would accept the release.
        detail: String,
    },

    /// No download client is enabled, so nothing was asked of one.
    #[error("no enabled download client configured")]
    NoDownloadClient,

    /// A download was not removed: an open grab still waits on it.
    #[error("an open grab still waits on this download; its files were kept")]
    StillGrabbed,

    /// The download item named by the pipeline trigger is not in the client's
    /// queue (already removed, or an unknown id).
    #[error("download item not found: {external_id}")]
    DownloadItemNotFound {
        /// The client-side handle id that could not be located.
        external_id: String,
    },

    /// The completed download held no importable media file (empty directory,
    /// or only sample / non-video files).
    #[error("no importable media file in {save_path}")]
    NoMediaFile {
        /// The save path that was scanned.
        save_path: String,
    },

    /// The release could not be matched to a tracked movie (no id link and no
    /// title+year hit in the library).
    #[error("no library movie matches release {release}")]
    NoMovieMatch {
        /// The release name that failed to match.
        release: String,
    },

    /// The candidate release is not an upgrade over the existing file and the
    /// profile does not allow a same-or-lower re-import.
    #[error("release {release} ({candidate:?}) is not an upgrade over the existing {existing:?}")]
    NotAnUpgrade {
        /// The release name considered.
        release: String,
        /// The candidate release's quality tier.
        candidate: QualityTier,
        /// The existing file's quality tier.
        existing: QualityTier,
    },

    /// The best existing file already meets the profile's quality cutoff, so no
    /// further upgrade is imported even though the candidate may rank higher.
    #[error(
        "release {release} ({candidate:?}) not imported: the existing {existing:?} already meets the quality cutoff {cutoff:?}"
    )]
    CutoffSatisfied {
        /// The release name considered.
        release: String,
        /// The candidate release's quality tier.
        candidate: QualityTier,
        /// The best existing file's quality tier.
        existing: QualityTier,
        /// The profile's cutoff tier.
        cutoff: QualityTier,
    },

    /// The candidate file is too small to hold the movie's known runtime at any
    /// plausible bitrate for the resolution it advertises, so it is companion
    /// content or a mislabelled release rather than the feature.
    #[error(
        "file {path} is {actual_bytes_per_minute} bytes/minute against the {runtime_minutes}-minute runtime of {release}, below the {minimum_bytes_per_minute} floor for its advertised resolution"
    )]
    ImplausibleForRuntime {
        /// The source path that was rejected.
        path: String,
        /// The movie title the file was matched to.
        release: String,
        /// The movie's known runtime in whole minutes.
        runtime_minutes: u16,
        /// The candidate's size divided by that runtime.
        actual_bytes_per_minute: u64,
        /// The floor its advertised resolution must clear.
        minimum_bytes_per_minute: u64,
    },

    /// A movie or episode file was refused for how long it is, before anything
    /// was placed.
    #[error("file {path} was not imported: {refusal}")]
    LengthRefused {
        /// The source path that was refused.
        path: String,
        refusal: LengthRefusal,
    },

    /// cider could not ask a file for the length an import is judged by, through
    /// no fault of the file: nothing was decided or placed.
    #[error("could not ask {path} for its length: {source}")]
    MeasureLength {
        /// The download's file, or a held file it would replace.
        path: String,
        #[source]
        source: Unmeasured,
    },

    /// A movie operation referenced a movie that does not exist. Names only a
    /// missing movie row: a missing quality profile or root folder is an
    /// [`Self::InvalidReference`].
    #[error("movie {id} not found")]
    MovieNotFound {
        /// The movie id that was missing.
        id: i64,
    },

    /// A request named something that does not exist, belongs to another title
    /// or media type, or cannot be used: a root folder, a profile, an episode,
    /// a release link, say. An import answers it too for a library title whose
    /// root folder or quality profile is gone, which the operator has to fix.
    #[error("invalid {kind} reference: {detail}")]
    InvalidReference {
        /// What was named, as the message says it (`quality_profile`, say).
        kind: &'static str,
        detail: String,
    },

    /// A movie operation referenced metadata that does not exist (no candidate
    /// for an add request, etc.).
    #[error("metadata lookup returned no movie for {query}")]
    MetadataNotFound {
        /// The query / id that returned nothing.
        query: String,
    },

    /// A release matched a series but named a season + episode the series has no
    /// episode row for (the season is absent, or the episode number is out of
    /// range for the season).
    #[error("series {series_id} has no episode for {tag}")]
    NoEpisodeMatch {
        /// The matched series id.
        series_id: i64,
        /// The `S{NN}E{MM}` tag that did not resolve.
        tag: String,
    },

    /// A TV operation referenced a series row that does not exist.
    #[error("series {id} not found")]
    SeriesNotFound {
        /// The series id that was missing.
        id: i64,
    },

    /// A TV operation named a season its series does not list.
    #[error("series {series_id} lists no season {number}")]
    SeasonNotFound { series_id: i64, number: u16 },

    /// A music album operation referenced an album / artist row that does not
    /// exist (an FK target vanished between match and load).
    #[error("album {id} not found")]
    AlbumNotFound {
        /// The album id that was missing.
        id: i64,
    },

    /// A music operation referenced an artist row that does not exist.
    #[error("artist {id} not found")]
    ArtistNotFound {
        /// The artist id that was missing.
        id: i64,
    },

    /// No on-disk folder of the album is readable — a rescan refuses to prune in
    /// this state (a mount blip would look like every file vanished).
    #[error("album {album_id} folder not found or unreadable: {path}")]
    AlbumFolderMissing {
        /// The album whose folder is missing.
        album_id: i64,
        /// The folder path that could not be read.
        path: String,
    },

    /// A manual import refused a download it cannot read safely: its content
    /// path is a symbolic link, lies outside the download client's own
    /// directory, or that directory cannot be read.
    #[error("cider will not import from this download: {detail}")]
    DownloadRefused {
        /// Why, in words that name no path.
        detail: String,
    },

    /// A file a manual import names is no longer the one it was listed as: the
    /// download's files were replaced, renamed or resized since the listing.
    #[error("the files of download {external_id} changed since they were listed")]
    DownloadFilesChanged {
        /// The download's client-side handle.
        external_id: String,
    },

    /// A metadata provider rejected the request for exceeding its rate limit.
    /// Distinct from the opaque [`Self::Metadata`] bucket so the API can map it
    /// to a `429 Too Many Requests` rather than a generic `502`.
    #[error("metadata provider rate limited")]
    ProviderRateLimited,

    /// The metadata provider lists more release groups for the artist than an
    /// artist add takes, so nothing was added.
    #[error(
        "the artist lists {listed} release groups, more than the {limit} cider adds; the artist was not added"
    )]
    TooManyReleaseGroups {
        /// Release groups the provider lists for the artist.
        listed: usize,
        /// The most release groups an artist add takes.
        limit: usize,
    },

    /// An add named a release group MusicBrainz does not credit the artist
    /// with, or does not know, so nothing was added.
    #[error(
        "MusicBrainz does not credit the artist with release group {release_group}, or does not know it; nothing was added"
    )]
    ReleaseGroupNotListed {
        /// The release group the add named.
        release_group: String,
    },

    /// An add named a release group another artist's album holds, so nothing was
    /// added.
    #[error(
        "release group {release_group} is another artist's album in the library; nothing was added"
    )]
    ReleaseGroupHeldByAnotherArtist {
        /// The release group the add named.
        release_group: String,
    },

    /// A request to get an artist's studio albums named another number of them
    /// than the artist lacks, so nothing was monitored.
    #[error(
        "the number of studio albums to get is now {lacking}, not {named}, so nothing was changed"
    )]
    StudioAlbumsChanged { named: u64, lacking: u64 },

    /// Monitoring was asked for an artist holding albums none of which both its
    /// metadata profile allows and its discography lists, so nothing was
    /// monitored.
    #[error(
        "the metadata profile {profile:?} allows none of the albums this artist's discography lists, so none was monitored; give the artist a profile that allows them, or monitor an album on its own"
    )]
    ProfileAllowsNoRelease {
        /// The artist's metadata profile.
        profile: String,
    },

    /// The grab a download was claimed for ended while its import waited, so
    /// nothing of it was filed.
    #[error("grab {id} ended while its import waited")]
    GrabEnded { id: i64 },

    /// A grab named a release that already has an open grab for the same
    /// title, so nothing was pushed.
    #[error(
        "this copy is already downloading for this title; search again once it has finished or failed"
    )]
    AlreadyDownloading,
}

/// One copy of a release refused at its grab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyRefusal<'a> {
    /// Why the copy was refused.
    pub reason: &'a str,
    /// Whose fault the refusal is.
    pub fault: CopyFault,
}

/// A download client the connect-time egress guard refused is the operator's
/// configuration, exactly as a pre-dial refusal of its stored URL is, so it
/// becomes [`ImportError::EgressBlocked`] on every path that reaches the client
/// rather than a download failure.
impl From<DownloadError> for ImportError {
    fn from(err: DownloadError) -> Self {
        let refusal = err.egress_refusal().map(str::to_owned);
        refusal.map_or_else(
            || Self::Download(err),
            |detail| Self::EgressBlocked { detail },
        )
    }
}

impl ImportError {
    /// The caller-facing sentence when the download client refused the request
    /// (a bad category, a duplicate, an invalid file) or the copy was refused,
    /// a caller error distinct from failing to reach the client; `None`
    /// otherwise.
    #[must_use]
    pub fn download_rejection(&self) -> Option<String> {
        match self {
            Self::Download(err) => err.refusal_message(),
            _ => None,
        }
    }

    /// The caller-facing sentence when the download client gave the request no
    /// answer; `None` otherwise.
    #[must_use]
    pub fn download_silence(&self) -> Option<String> {
        match self {
            Self::Download(err @ DownloadError::NoAnswer { .. }) => Some(err.to_string()),
            _ => None,
        }
    }

    /// The refusal of one copy of a release this failure is: a download client,
    /// or the push before it, refusing the copy for its own fault, or the
    /// indexer saying the copy's file is gone. `None` for every failure of the
    /// setup, the indexer or the network, which says nothing against the copy.
    #[must_use]
    pub fn copy_refusal(&self) -> Option<CopyRefusal<'_>> {
        match self {
            Self::Download(DownloadError::CopyRefused { reason, fault }) => Some(CopyRefusal {
                reason,
                fault: *fault,
            }),
            Self::ReleaseGone { detail } => Some(CopyRefusal {
                reason: detail,
                fault: CopyFault::Release,
            }),
            _ => None,
        }
    }

    /// Whether this failure is the "download source is gone" class: an ENOENT
    /// (`NotFound`) filesystem error, raised when a completed download's content
    /// path was deleted outside cider before the import ran. The release itself
    /// was fine — only the local copy vanished — so a caller retiring the dead
    /// grab must NOT blocklist it.
    ///
    /// Breadth (accepted residual): this matches **any** `NotFound` file
    /// operation anywhere in the import call graph, not only the content-path
    /// locate step.
    #[must_use]
    pub fn is_source_missing(&self) -> bool {
        matches!(
            self,
            Self::File(FileOpError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound
        )
    }
}

#[cfg(test)]
mod test {
    use std::io;

    use cider_download::{CopyFault, DownloadError};

    use crate::error::{CopyRefusal, ImportError};
    use crate::fs::FileOpError;

    #[test]
    fn only_a_refused_copy_or_a_gone_file_is_a_copy_refusal() {
        let errors = [
            ImportError::from(DownloadError::CopyRefused {
                reason: "the soulseek peer did not answer the folder listing".to_owned(),
                fault: CopyFault::Peer,
            }),
            ImportError::ReleaseGone {
                detail: "torrent fetch returned status 410 Gone".to_owned(),
            },
            ImportError::from(DownloadError::Rejected {
                reason: "SABnzbd needs its API key".to_owned(),
            }),
            ImportError::ReleaseFetch {
                detail: "torrent fetch returned status 503 Service Unavailable".to_owned(),
            },
        ];

        assert_eq!(
            vec![
                Some(CopyRefusal {
                    reason: "the soulseek peer did not answer the folder listing",
                    fault: CopyFault::Peer,
                }),
                Some(CopyRefusal {
                    reason: "torrent fetch returned status 410 Gone",
                    fault: CopyFault::Release,
                }),
                None,
                None,
            ],
            errors
                .iter()
                .map(ImportError::copy_refusal)
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn a_download_client_the_egress_guard_refused_is_egress_blocked() {
        let refused = ImportError::from(DownloadError::Unreachable {
            source: cider_http::Error::EgressRefused(cider_http::test_util::egress_refused(
                "download-client url: private",
            )),
        });
        assert!(
            matches!(&refused, ImportError::EgressBlocked { detail }
                if detail == "download-client url: private"),
            "a guard refusal carries the guard's wording as an egress block, got {refused:?}",
        );

        let unreachable = ImportError::from(DownloadError::Unreachable {
            source: cider_http::Error::Timeout,
        });
        assert!(
            matches!(
                unreachable,
                ImportError::Download(DownloadError::Unreachable { .. })
            ),
            "any other unreachable client stays a download failure, got {unreachable:?}",
        );
    }

    #[test]
    fn is_source_missing_matches_only_a_notfound_file_op() {
        // ENOENT file op → the source-gone class.
        let not_found = ImportError::File(FileOpError::Io {
            path: "/dl/x".to_owned(),
            source: io::Error::from(io::ErrorKind::NotFound),
        });
        assert!(
            not_found.is_source_missing(),
            "a NotFound file op is source-gone"
        );

        // A non-NotFound file op (e.g. a mid-import permission error) is NOT
        // source-gone — it must not trigger the no-blocklist retirement.
        let other_io = ImportError::File(FileOpError::Io {
            path: "/dl/x".to_owned(),
            source: io::Error::from(io::ErrorKind::PermissionDenied),
        });
        assert!(
            !other_io.is_source_missing(),
            "a non-NotFound io error is not source-gone",
        );

        // A non-File error class never matches, whatever its cause.
        let non_file = ImportError::NoMediaFile {
            save_path: "/dl/x".to_owned(),
        };
        assert!(
            !non_file.is_source_missing(),
            "a non-File error is not source-gone",
        );
    }
}
