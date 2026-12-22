//! The `DownloadClient` trait and its supporting value types.
//!
//! Orchestrators (`cider-search`, `cider-import`) depend on `dyn DownloadClient`,
//! never on a concrete adapter — adding a new client is a new module behind
//! this trait, not a refactor.

use std::collections::HashSet;
use std::fmt::{self, Display, Formatter};
use std::future::Future;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use cider_core::{ReleaseUrlKind, SoulseekMatch};
use reqwest::StatusCode;
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use url::Url;

use crate::endpoint::ClientEndpoint;
use crate::finished_output::{FinishedOutput, KeptFiles};

// Well inside the 30 s an API request has, and past what a busy client takes.
const PROMPT_ANSWER: Duration = Duration::from_secs(5);

const JOB_NAME_FALLBACK_PREFIX: &str = "cider-release-";
const JOB_NAME_PUNCTUATION: [char; 8] = ['.', '-', '_', '(', ')', '[', ']', '+'];
const JOB_NAME_SPACE: char = ' ';
const JOB_NAME_REPLACEMENT: char = '_';
const JOB_NAME_EDGE_DOT: char = '.';
// A file name holds 255 bytes, and the daemons append suffixes such as `.1`
// and `.#123` to a job's folder.
const JOB_NAME_MAX_BYTES: usize = 200;
// Eight hex digits tell apart the uploads of one release's different files.
const SELECTION_DIGEST_HEX_DIGITS: usize = 8;
const SELECTION_MARK_OPEN: &str = " [";
const SELECTION_MARK_CLOSE: &str = "]";
// The title is cut first, so the mark always fits.
const SELECTION_TITLE_MAX_BYTES: usize = JOB_NAME_MAX_BYTES
    - SELECTION_MARK_OPEN.len()
    - SELECTION_DIGEST_HEX_DIGITS
    - SELECTION_MARK_CLOSE.len();
const SELECTION_NAME_SEPARATOR: u8 = 0;
const PERMILLE: u16 = 1_000;

/// The category cider files every qBittorrent, SABnzbd and NZBGet download
/// under, and the one whose downloads it reads back.
pub const CIDER_CATEGORY: &str = "cider";

/// Stable identifier for a configured download client, as persisted in
/// `cider-storage`. Wraps the persisted row id so handles can be
/// correlated back to their originating client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DownloadClientId(i64);

impl DownloadClientId {
    /// The id of the stored download-client row `row`.
    #[must_use]
    pub const fn new(row: i64) -> Self {
        Self(row)
    }

    /// The stored download-client row this id names.
    #[must_use]
    pub const fn row(self) -> i64 {
        self.0
    }
}

/// The releasable artefact handed to a download client.
///
/// A magnet URI, a `.torrent`/`.nzb` file, or a peer-addressed folder
/// (Soulseek via slskd). The optional inline `content` supports private
/// trackers where the indexer adapter must fetch the file with its own
/// credentials and pass the bytes through directly.
#[derive(Debug, Clone)]
pub enum ReleaseUrl {
    /// A `magnet:` URI.
    Magnet(String),
    /// A `.torrent` file referenced by URL, with optional pre-fetched bytes.
    TorrentFile {
        /// Location of the `.torrent` file.
        url: Url,
        /// Pre-fetched file bytes (private trackers). Never logged.
        content: Option<Bytes>,
    },
    /// A `.nzb` file referenced by URL, with optional pre-fetched bytes.
    NzbFile {
        /// Location of the `.nzb` file.
        url: Url,
        /// Pre-fetched file bytes. Never logged.
        content: Option<Bytes>,
    },
    /// A peer-addressed folder on a peer-to-peer network (Soulseek via slskd),
    /// carried as an `slsk://<peer>/<remote_dir>` URI. The
    /// fields are the percent-decoded peer username and the peer's own share
    /// directory path, verbatim (backslashes and all). Folder grain: the file
    /// set is resolved fresh at enqueue.
    PeerFolder {
        /// The peer (Soulseek username) hosting the folder.
        peer: String,
        /// The peer's own share directory path, verbatim.
        remote_dir: String,
    },
}

impl From<&ReleaseUrl> for ReleaseUrlKind {
    fn from(url: &ReleaseUrl) -> Self {
        match url {
            ReleaseUrl::Magnet(_) => Self::Magnet,
            ReleaseUrl::TorrentFile { .. } => Self::TorrentFile,
            ReleaseUrl::NzbFile { .. } => Self::NzbFile,
            ReleaseUrl::PeerFolder { .. } => Self::PeerFolder,
        }
    }
}

/// A request to send one release to a download client.
#[derive(Debug, Clone)]
pub struct EnqueueRequest {
    pub release_url: ReleaseUrl,
    /// The release's title as the indexer reported it, unsanitised. A client
    /// that names its job after the release derives the name from it; a client
    /// whose item name comes from the release itself ignores it.
    pub title: String,
    /// Save path override; `None` uses the category default.
    pub save_path: Option<PathBuf>,
    /// Which of the release's files to download.
    pub files: FileSelection,
    /// What the search matched of a Soulseek peer copy: the folders a
    /// peer-folder grab lists and the audio-file count it must find there.
    /// `None` for a torrent or NZB release.
    pub soulseek_match: Option<SoulseekMatch>,
}

/// Which of a release's files a download client downloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileSelection {
    /// Every file of the release.
    Whole,
    /// Only these files.
    Only(WantedFiles),
}

/// One or more paths relative to a release's root: a torrent's path below
/// its root folder, a Soulseek folder's or an NZB's bare file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantedFiles(Vec<String>);

impl WantedFiles {
    /// The files, or `None` when there are none.
    #[must_use]
    pub fn new(files: Vec<String>) -> Option<Self> {
        (!files.is_empty()).then_some(Self(files))
    }

    #[must_use]
    pub fn one(file: String) -> Self {
        Self(vec![file])
    }

    /// The files, in the order given.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }
}

/// An opaque tracking handle for an enqueued item.
///
/// Returned by [`DownloadClient::enqueue`] and persisted alongside the
/// originating release. The `external_id` is client-specific (a qBittorrent
/// info-hash, a SABnzbd `nzo_id`, an NZBGet `<NZBID>:<digest>`, a Soulseek
/// `slsk://` batch id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadHandle {
    /// The client that owns this item.
    pub client_id: DownloadClientId,
    /// Client-specific identifier for the item.
    pub external_id: String,
}

/// Normalised lifecycle state of a queue item, mapped from the client's
/// native state vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueState {
    /// Waiting in the client's queue, not yet active.
    Queued,
    /// Actively transferring.
    Downloading,
    /// Paused by user or client.
    Paused,
    /// Transfer finished.
    Completed,
    /// Every transfer of a peer-folder batch ended and only some succeeded;
    /// the files that succeeded are on disk.
    PartiallyCompleted {
        /// The files that did not transfer, counted by why.
        failures: TransferFailures,
    },
    /// The transfer ended and the client is finishing the files (moving,
    /// verifying, repairing, unpacking). Always byte-complete; distinct from
    /// [`Self::Completed`] so the import loops wait for the files to settle, and
    /// distinct from [`Self::Errored`] so a finishing item is never retired by
    /// the failed-download reconciler.
    Relocating,
    /// The client reported an error for this item.
    Errored {
        /// Client-supplied failure reason.
        reason: String,
    },
    /// The client gave a Usenet job up because its provider no longer holds
    /// enough of the post to complete it.
    DeadPost {
        /// Client-supplied failure reason.
        reason: String,
    },
    /// Every transfer of a peer-folder batch ended and none succeeded.
    Undelivered {
        /// The files that did not transfer, counted by why.
        failures: TransferFailures,
    },
    /// Dropped by the client. No adapter emits it and nothing in cider
    /// produces it; a consumer that reads it leaves the item alone.
    Removed,
}

/// How one file of a peer-folder batch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferOutcome {
    Transferred,
    Rejected,
    TimedOut,
    Cancelled,
    Failed,
    Aborted,
    /// It was still waiting in the peer's queue when cider stopped waiting.
    LeftWaiting,
}

/// The files of a peer-folder batch that did not transfer, counted by why.
/// Always counts at least one.
///
/// Displays as one sentence in a fixed vocabulary, never peer-authored text:
/// `2 of 12 files did not transfer: 1 rejected by the peer, 1 timed out`, or
/// `no file transferred: …` when none did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferFailures {
    files: usize,
    rejected: usize,
    timed_out: usize,
    cancelled: usize,
    failed: usize,
    aborted: usize,
    left_waiting: usize,
}

impl TransferFailures {
    // Each kind's wording, in the order the sentence lists them.
    const KINDS: [&'static str; 6] = [
        "rejected by the peer",
        "timed out",
        "cancelled",
        "failed",
        "aborted",
        "still waiting in the peer's queue",
    ];

    /// The failures among one batch's `outcomes`, or `None` when every file
    /// transferred (or there is none).
    #[must_use]
    pub fn of<I>(outcomes: I) -> Option<Self>
    where
        I: IntoIterator<Item = TransferOutcome>,
    {
        let outcomes: Vec<TransferOutcome> = outcomes.into_iter().collect();
        let count = |outcome: TransferOutcome| {
            outcomes
                .iter()
                .filter(|candidate| **candidate == outcome)
                .count()
        };
        let failures = Self {
            files: outcomes.len(),
            rejected: count(TransferOutcome::Rejected),
            timed_out: count(TransferOutcome::TimedOut),
            cancelled: count(TransferOutcome::Cancelled),
            failed: count(TransferOutcome::Failed),
            aborted: count(TransferOutcome::Aborted),
            left_waiting: count(TransferOutcome::LeftWaiting),
        };
        (0 < failures.missed()).then_some(failures)
    }

    #[must_use]
    pub const fn timed_out(&self) -> usize {
        self.timed_out
    }

    /// Whether the batch ended because its peer left files waiting in its
    /// queue for a day.
    #[must_use]
    pub const fn waited_out(&self) -> bool {
        0 < self.left_waiting
    }

    #[must_use]
    pub fn any_transferred(&self) -> bool {
        self.missed() < self.files
    }

    fn missed(&self) -> usize {
        self.counts().iter().sum()
    }

    const fn counts(&self) -> [usize; 6] {
        [
            self.rejected,
            self.timed_out,
            self.cancelled,
            self.failed,
            self.aborted,
            self.left_waiting,
        ]
    }
}

impl Display for TransferFailures {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        const NONE_TRANSFERRED: &str = "no file transferred: ";
        const OF: &str = " of ";
        const SOME_MISSED: &str = " files did not transfer: ";
        const KIND_SEPARATOR: &str = ", ";
        const COUNT_GAP: &str = " ";
        let lead = if self.any_transferred() {
            self.missed()
                .fmt(f)
                .and_then(|()| f.write_str(OF))
                .and_then(|()| self.files.fmt(f))
                .and_then(|()| f.write_str(SOME_MISSED))
        } else {
            f.write_str(NONE_TRANSFERRED)
        };
        lead.and_then(|()| {
            self.counts()
                .into_iter()
                .zip(Self::KINDS)
                .filter(|(count, _)| 0 < *count)
                .enumerate()
                .try_for_each(|(index, (count, kind))| {
                    (if index == 0 {
                        Ok(())
                    } else {
                        f.write_str(KIND_SEPARATOR)
                    })
                    .and_then(|()| count.fmt(f))
                    .and_then(|()| f.write_str(COUNT_GAP))
                    .and_then(|()| f.write_str(kind))
                })
        })
    }
}

/// A single item in a download client's queue snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct QueueItem {
    /// Tracking handle for the item.
    pub handle: DownloadHandle,
    /// The client's display name for the item.
    pub name: String,
    /// Operator-facing display name of the download client this item belongs to.
    pub client: String,
    /// Client-side category.
    pub category: String,
    /// Completion fraction in `0.0..=1.0`.
    pub progress: f32,
    /// Normalised lifecycle state.
    pub state: QueueState,
    /// Total size in bytes.
    pub size_bytes: u64,
    /// Bytes transferred so far.
    pub downloaded_bytes: u64,
    /// Current download rate in bytes per second, as reported by the client.
    pub speed_bytes_per_sec: u64,
    /// Estimated time to completion, when the client reports one.
    pub eta: Option<Duration>,
    /// The client's shared base save directory — the parent under which this and
    /// every other item from this client are written. NOT safe to import from:
    /// it holds the files of unrelated torrents. Use [`Self::content_path`] for
    /// the import scan.
    pub save_path: PathBuf,
    /// This item's own path: the single file for a single-file torrent, or the
    /// torrent's own root subdirectory for a multi-file torrent. This is the only
    /// path the import pipeline may scan — it isolates this item from siblings
    /// that share [`Self::save_path`].
    pub content_path: PathBuf,
}

/// The name a Usenet daemon files a job under, built from the release title.
///
/// Only Unicode letters and digits, the space, `.`, `-`, `_`, `(`, `)`, `[`,
/// `]` and `+` survive; every other character becomes `_`. Leading and
/// trailing dots and spaces are dropped and the name is cut to at most 200
/// bytes on a character boundary: it is never `.` or `..` and never starts
/// with a dot. A title that leaves no letter or digit gets a fixed name derived
/// from the release's address, the same for every enqueue of that release, that
/// never shows the address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobName(String);

impl JobName {
    /// The job name for the release at `release` titled `title`.
    #[must_use]
    pub fn for_release(title: &str, release: &Url) -> Self {
        let job = Self::within(title, release, JOB_NAME_MAX_BYTES);
        debug_assert!(
            job.invariant_held(),
            "invariant: a job name is a trimmed, bounded run of safe characters"
        );
        job
    }

    /// The job name for an upload of `files` of the release at `release`
    /// titled `title`: the release's own name for the whole release, else the
    /// title, cut to fit, then ` [`, eight hex digits distinct for each
    /// selection of the release, and `]`.
    #[must_use]
    pub fn for_upload(title: &str, release: &Url, files: &FileSelection) -> Self {
        match files {
            FileSelection::Whole => Self::for_release(title, release),
            FileSelection::Only(wanted) => {
                let Self(head) = Self::within(title, release, SELECTION_TITLE_MAX_BYTES);
                let job = Self(format!(
                    "{head}{SELECTION_MARK_OPEN}{}{SELECTION_MARK_CLOSE}",
                    selection_digest(release, wanted)
                ));
                debug_assert!(
                    job.invariant_held(),
                    "invariant: a job name is a trimmed, bounded run of safe characters"
                );
                job
            }
        }
    }

    fn within(title: &str, release: &Url, max_bytes: usize) -> Self {
        let safe: String = title
            .chars()
            .map(|character| {
                if is_job_name_character(character) {
                    character
                } else {
                    JOB_NAME_REPLACEMENT
                }
            })
            .collect();
        let trimmed = trim_job_name(&safe);
        let name = trim_job_name(&trimmed[..trimmed.floor_char_boundary(max_bytes)]);
        if name.chars().any(char::is_alphanumeric) {
            Self(name.to_owned())
        } else {
            let mut hasher = DefaultHasher::new();
            release.as_str().hash(&mut hasher);
            Self(format!(
                "{JOB_NAME_FALLBACK_PREFIX}{:016x}",
                hasher.finish()
            ))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn invariant_held(&self) -> bool {
        self.0.len() <= JOB_NAME_MAX_BYTES
            && trim_job_name(&self.0) == self.0
            && self.0.chars().any(char::is_alphanumeric)
            && self.0.chars().all(is_job_name_character)
    }
}

/// `done` of `total` bytes as a [`QueueItem::progress`] fraction in
/// `0.0..=1.0`, cut down to a thousandth: `0.0` for an empty total, `1.0` for
/// more done than the total.
pub fn transfer_progress(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        // Integer thousandths widened to u128, so the largest byte counts
        // cannot overflow, then a lossless u16 -> f32 with no `as` cast.
        let permille = u128::from(done.min(total)) * u128::from(PERMILLE) / u128::from(total);
        f32::from(u16::try_from(permille).unwrap_or(PERMILLE)) / f32::from(PERMILLE)
    }
}

/// `finished`, then each of `waiting` whose handle no finished item holds.
pub fn finished_first<I>(finished: Vec<QueueItem>, waiting: I) -> Vec<QueueItem>
where
    I: IntoIterator<Item = QueueItem>,
{
    let finished_ids: HashSet<String> = finished
        .iter()
        .map(|item| item.handle.external_id.clone())
        .collect();
    finished
        .into_iter()
        .chain(
            waiting
                .into_iter()
                .filter(|item| !finished_ids.contains(&item.handle.external_id)),
        )
        .collect()
}

/// `items`, each with the `save_path` that `save_path` answers, which is
/// awaited only when there is an item.
///
/// # Errors
/// What `save_path` fails with.
pub async fn stamped<F>(
    items: Vec<QueueItem>,
    save_path: F,
) -> Result<Vec<QueueItem>, DownloadError>
where
    F: Future<Output = Result<PathBuf, DownloadError>> + Send,
{
    if items.is_empty() {
        Ok(items)
    } else {
        let save_path = save_path.await?;
        Ok(items
            .into_iter()
            .map(|item| QueueItem {
                save_path: save_path.clone(),
                ..item
            })
            .collect())
    }
}

/// Failure modes common to every download client.
#[derive(Debug, Error)]
pub enum DownloadError {
    /// Authentication against the client failed.
    #[error("download client authentication failed: {reason}")]
    AuthFailed {
        /// Human-readable cause.
        reason: String,
    },
    /// The client could not be reached (transport or HTTP-level failure).
    #[error("download client unreachable: {source}")]
    Unreachable {
        /// Underlying HTTP-layer error.
        #[source]
        source: cider_http::Error,
    },
    /// The client gave a prompt read no answer: no connection, or its few
    /// seconds passed. Its text is the operator's sentence.
    #[error("{}", .endpoint.no_answer())]
    NoAnswer {
        endpoint: ClientEndpoint,
        /// The transport's failure; `None` when the few seconds passed first.
        #[source]
        source: Option<Box<Self>>,
    },
    /// The client refused the request (duplicate, invalid file, …).
    #[error("download client rejected request: {reason}")]
    Rejected {
        /// Human-readable cause.
        reason: String,
    },
    /// This one copy of the release was refused for a fault of the copy, not
    /// of the client's setup, by the client or by the push before it asked
    /// one: another copy may still be grabbed.
    #[error("the release's copy was refused: {reason}")]
    CopyRefused {
        /// Human-readable cause.
        reason: String,
        /// Whose fault the refusal is.
        fault: CopyFault,
    },
    /// The client answered but is off the network it downloads from; it still
    /// serves its queue.
    #[error("download client error: {reason}")]
    Offline {
        /// Human-readable cause.
        reason: String,
    },
    /// cider cannot list the folder the client's finished downloads land in.
    /// Its text is the operator's sentence.
    #[error("{}", unread_folder(.path, .source))]
    FolderUnread {
        /// The folder, as cider sees it.
        path: PathBuf,
        /// Why it cannot be listed.
        #[source]
        source: io::Error,
    },
    /// cider refused or failed to delete a finished download's files and kept
    /// them; the client still holds the download.
    #[error("the finished download's files were kept: {source}")]
    FilesKept {
        /// Why the files were kept.
        #[source]
        source: KeptFiles,
    },
    /// The client added the download but could not apply its
    /// [`FileSelection`]; the caller removes `handle` with its files.
    #[error("the added download could not take its file selection: {source}")]
    SelectionRefused {
        /// The download the client added.
        handle: DownloadHandle,
        /// Why the selection failed.
        #[source]
        source: Box<Self>,
    },
    /// Any other failure that does not fit the categories above.
    #[error("download client error: {source}")]
    Other {
        /// Underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

fn unread_folder(path: &Path, source: &io::Error) -> String {
    let path = path.display();
    match source.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            format!("cider can't find the folder {path}.")
        }
        _ => format!("cider can't read {path}. Run cider as the user who owns that folder."),
    }
}

/// Another program answers at the client's address: it does not know a page
/// every client of the kind has. Held in a [`DownloadError::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("another program answers at this address")]
pub struct WrongService;

impl From<WrongService> for DownloadError {
    fn from(other: WrongService) -> Self {
        Self::Other {
            source: Box::new(other),
        }
    }
}

/// Whose fault a [`DownloadError::CopyRefused`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFault {
    /// The Soulseek peer sharing the copy: silent, its folder missing or
    /// changed since it was matched, or holding nothing it can send.
    Peer,
    /// The copy's own content: an NZB that does not read, that the client
    /// finds empty or a duplicate or that lacks a file the grab chose, a pack
    /// whose files the album's selection does not name, a series torrent whose
    /// files name none of the covered episodes, or a magnet wanted for only
    /// some of its files.
    Release,
}

impl DownloadError {
    /// The sentence a caller is answered with when the client refused the
    /// request, the copy was refused or a finished download's files were kept;
    /// `None` for every other failure.
    #[must_use]
    pub fn refusal_message(&self) -> Option<String> {
        match self {
            Self::Rejected { reason } => {
                Some(format!("download client rejected the request: {reason}"))
            }
            Self::CopyRefused { .. } | Self::FilesKept { .. } => Some(self.to_string()),
            Self::SelectionRefused { source, .. } => source.refusal_message(),
            Self::AuthFailed { .. }
            | Self::Unreachable { .. }
            | Self::NoAnswer { .. }
            | Self::Offline { .. }
            | Self::FolderUnread { .. }
            | Self::Other { .. } => None,
        }
    }

    /// The egress guard's wording when the client was never dialled because
    /// the guard refused the address its hostname resolved to, or a redirect
    /// hop — the operator's configuration, not an unreachable client.
    #[must_use]
    pub fn egress_refusal(&self) -> Option<&str> {
        match self {
            Self::Unreachable {
                source: cider_http::Error::EgressRefused(refused),
            } => Some(refused.reason()),
            _ => None,
        }
    }

    pub(crate) const fn is_silence(&self) -> bool {
        matches!(
            self,
            Self::NoAnswer { .. }
                | Self::Unreachable {
                    source: cider_http::Error::Timeout | cider_http::Error::Connect(_),
                }
        )
    }

    /// `err` as a client failure: a 401 or 403 is [`Self::AuthFailed`], any
    /// other 4xx [`Self::Rejected`], each with `err`'s text, and anything else
    /// [`Self::Unreachable`].
    pub(crate) fn of_http(err: cider_http::Error) -> Self {
        match err.status() {
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Self::AuthFailed {
                reason: err.to_string(),
            },
            Some(status) if status.is_client_error() => Self::Rejected {
                reason: err.to_string(),
            },
            _ => Self::Unreachable { source: err },
        }
    }
}

/// A download client behind a uniform interface;
/// [`DownloadClientKind`](crate::DownloadClientKind) names the kinds cider
/// builds.
#[async_trait]
pub trait DownloadClient: Send + Sync {
    /// Stable identifier for this configured client.
    fn id(&self) -> DownloadClientId;

    /// Operator-facing display name.
    fn name(&self) -> &str;

    fn endpoint(&self) -> ClientEndpoint;

    /// Send a release to the client, returning a tracking handle.
    ///
    /// # Errors
    /// Returns [`DownloadError`] on auth failure, transport failure, or
    /// client rejection.
    async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError>;

    /// Snapshot the client's current queue.
    ///
    /// # Errors
    /// Returns [`DownloadError`] on auth or transport failure.
    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError>;

    /// Pause a tracked item.
    ///
    /// # Errors
    /// Returns [`DownloadError`] on auth or transport failure.
    async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError>;

    /// Resume a paused item; for a Soulseek batch, ask its peer again for every
    /// file whose transfer timed out.
    ///
    /// # Errors
    /// Returns [`DownloadError`] on auth or transport failure.
    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError>;

    /// Cancel a tracked item, optionally deleting its files.
    ///
    /// # Errors
    /// Returns [`DownloadError`] on auth or transport failure.
    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError>;

    /// The completed output the client lists for a finished job; `None` for a
    /// client that deletes what it downloaded itself, a job it lists no
    /// completed output for, or one none of its path mappings translates.
    ///
    /// # Errors
    /// Returns [`DownloadError`] on auth or transport failure.
    async fn finished_output(
        &self,
        handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError>;

    /// Probe client reachability and authentication.
    ///
    /// # Errors
    /// Returns [`DownloadError::AuthFailed`] only when the client refuses the
    /// sign-in its queue needs too, any other [`DownloadError`] when it is
    /// unreachable or fails otherwise.
    async fn health(&self) -> Result<(), DownloadError>;

    /// The client's default save directory, as a **host** path.
    ///
    /// This is the directory completed downloads land in — the exact directory
    /// the import pipeline reads from — and it resolves even when the queue is
    /// empty. The returned path is already translated from the client's container
    /// view through its remote→local
    /// [`PathMappings`](crate::PathMappings), so a caller on the host receives a
    /// path it can stat and hard-link against without re-applying the mapping.
    ///
    /// # Errors
    /// Returns [`DownloadError`] when the client is unreachable or rejects
    /// authentication.
    async fn default_save_path(&self) -> Result<PathBuf, DownloadError>;

    /// The session the client keeps with the network it downloads from, or
    /// `None` for a client that keeps none.
    fn network_session(&self) -> Option<&dyn NetworkSession>;
}

/// What every [`DownloadClient`] answers alike.
#[async_trait]
pub trait DownloadClientExt: DownloadClient {
    /// The client's current queue, for a caller that somebody waits on.
    ///
    /// # Errors
    /// [`DownloadError::NoAnswer`] when the client takes no connection or more
    /// than a few seconds, any other [`DownloadError`] when it answers with a
    /// failure.
    async fn prompt_queue(&self) -> Result<Vec<QueueItem>, DownloadError>;
}

#[async_trait]
impl<T> DownloadClientExt for T
where
    T: DownloadClient + ?Sized,
{
    async fn prompt_queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        let no_answer = |source| DownloadError::NoAnswer {
            endpoint: self.endpoint(),
            source,
        };
        tokio::time::timeout(PROMPT_ANSWER, self.queue())
            .await
            .map_err(|_elapsed| no_answer(None))?
            .map_err(|err| {
                if err.is_silence() {
                    no_answer(Some(Box::new(err)))
                } else {
                    err
                }
            })
    }
}

/// A download client's session with the network it downloads from.
#[async_trait]
pub trait NetworkSession: Send + Sync {
    /// Read the session's state.
    ///
    /// # Errors
    /// Returns [`DownloadError`] when the client is unreachable, rejects
    /// authentication or answers what does not read.
    async fn connection(&self) -> Result<Connection, DownloadError>;

    /// Ask the client to connect the session again; queued downloads stay.
    ///
    /// # Errors
    /// Returns [`DownloadError::AuthFailed`] when the client refuses the
    /// credential, any other [`DownloadError`] when it fails otherwise.
    async fn reconnect(&self) -> Result<(), DownloadError>;
}

/// The state of a [`NetworkSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    /// Connected and logged in.
    LoggedIn,
    /// Part way through a disconnect when read.
    Disconnecting,
    /// Any other state: disconnected, connecting or logging in.
    NotLoggedIn,
}

fn is_job_name_character(character: char) -> bool {
    character.is_alphanumeric()
        || character == JOB_NAME_SPACE
        || JOB_NAME_PUNCTUATION.contains(&character)
}

fn trim_job_name(name: &str) -> &str {
    name.trim_matches(|character: char| character == JOB_NAME_EDGE_DOT || character.is_whitespace())
}

// A stable hash, so a job's name is the same in every build of cider.
fn selection_digest(release: &Url, wanted: &WantedFiles) -> String {
    let mut names: Vec<&str> = wanted.as_slice().iter().map(String::as_str).collect();
    names.sort_unstable();
    let digest = names
        .iter()
        .fold(
            Sha256::new().chain_update(release.as_str()),
            |hasher, name| {
                hasher
                    .chain_update([SELECTION_NAME_SEPARATOR])
                    .chain_update(name)
            },
        )
        .finalize();
    cider_common::hex::lower(&digest)
        .chars()
        .take(SELECTION_DIGEST_HEX_DIGITS)
        .collect()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::io;

    use cider_core::{DownloadClientAuthKind, DownloadClientKind, ReleaseUrlKind};
    use proptest::prelude::*;
    use url::Url;

    use super::{
        CopyFault, DownloadClientExt as _, DownloadClientId, DownloadError, DownloadHandle,
        FileSelection, JobName, ReleaseUrl, WantedFiles, transfer_progress,
    };
    use crate::factory::{DownloadClientConfig, build};

    #[tokio::test]
    async fn a_prompt_read_without_a_connection_keeps_why_none_was_made() {
        let nowhere = Url::parse("http://127.0.0.1:1").expect("url");
        let client = build(
            DownloadClientKind::Qbittorrent,
            DownloadClientConfig::for_test("off", nowhere, DownloadClientAuthKind::Subnet),
        )
        .expect("the client builds");

        let err = client.prompt_queue().await.expect_err("nothing listens");

        assert!(
            matches!(
                &err,
                DownloadError::NoAnswer {
                    source: Some(cause),
                    ..
                } if matches!(
                    **cause,
                    DownloadError::Unreachable {
                        source: cider_http::Error::Connect(_)
                    }
                )
            ),
            "the refused connection is the source of the silence: {err:?}"
        );
    }

    #[test]
    fn each_release_reads_as_its_kind() {
        let url = Url::parse("http://t.local/a").expect("url");
        let releases = [
            ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned()),
            ReleaseUrl::TorrentFile {
                url: url.clone(),
                content: None,
            },
            ReleaseUrl::NzbFile { url, content: None },
            ReleaseUrl::PeerFolder {
                peer: "peer".to_owned(),
                remote_dir: "Album".to_owned(),
            },
        ];

        assert_eq!(
            vec![
                ReleaseUrlKind::Magnet,
                ReleaseUrlKind::TorrentFile,
                ReleaseUrlKind::NzbFile,
                ReleaseUrlKind::PeerFolder,
            ],
            releases
                .iter()
                .map(ReleaseUrlKind::from)
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn a_folder_that_cannot_be_listed_is_told_in_a_sentence() {
        let told = [
            io::ErrorKind::NotFound,
            io::ErrorKind::NotADirectory,
            io::ErrorKind::PermissionDenied,
        ]
        .map(|kind| {
            DownloadError::FolderUnread {
                path: "/downloads".into(),
                source: kind.into(),
            }
            .to_string()
        });

        assert_eq!(
            [
                "cider can't find the folder /downloads.",
                "cider can't find the folder /downloads.",
                "cider can't read /downloads. Run cider as the user who owns that folder.",
            ],
            told.each_ref().map(String::as_str),
        );
    }

    #[test]
    fn wanted_files_are_never_empty() {
        assert_eq!(None, WantedFiles::new(Vec::new()));
    }

    #[test]
    fn wanted_files_hold_the_files_they_are_given() {
        assert_eq!(
            (vec!["a.flac".to_owned()], vec!["b.flac".to_owned()]),
            (
                WantedFiles::new(vec!["a.flac".to_owned()])
                    .expect("one file is not empty")
                    .as_slice()
                    .to_vec(),
                WantedFiles::one("b.flac".to_owned()).as_slice().to_vec(),
            ),
        );
    }

    #[test]
    fn a_refused_selection_answers_its_cause_s_refusal() {
        let refused = DownloadError::SelectionRefused {
            handle: DownloadHandle {
                client_id: DownloadClientId::new(1),
                external_id: "a".repeat(40),
            },
            source: Box::new(DownloadError::CopyRefused {
                reason: "pack file selection matched none of the torrent's files".to_owned(),
                fault: CopyFault::Release,
            }),
        };

        assert_eq!(
            Some(
                "the release's copy was refused: pack file selection matched none of the torrent's files"
                    .to_owned()
            ),
            refused.refusal_message(),
        );
    }

    #[test]
    fn the_job_name_keeps_only_safe_characters() {
        let name = JobName::for_release(
            "  Film/2024 {{pw}} password=x \\ Ünïcödé 第一 [x264]+(GRP)-v2_final.mkv\t ",
            &release(),
        );

        assert_eq!(
            "Film_2024 __pw__ password_x _ Ünïcödé 第一 [x264]+(GRP)-v2_final.mkv_",
            name.as_str(),
            "every unsafe character is replaced and the edges trimmed"
        );
    }

    #[test]
    fn a_title_without_a_letter_or_digit_falls_back_to_the_release_id() {
        let fallback = JobName::for_release("", &release());

        for title in ["..", ".", "...", " . . ", "._-()[]+", "/\\{}"] {
            assert_eq!(
                fallback,
                JobName::for_release(title, &release()),
                "{title:?} names no job of its own"
            );
        }
    }

    #[test]
    fn the_job_name_drops_leading_and_trailing_dots() {
        for (title, expected) in [
            ("...hidden", "hidden"),
            ("name.", "name"),
            (" ..Film 2024.. ", "Film 2024"),
        ] {
            assert_eq!(
                expected,
                JobName::for_release(title, &release()).as_str(),
                "{title:?} keeps no dot at either edge"
            );
        }
    }

    #[test]
    fn a_long_job_name_is_cut_to_200_bytes_on_a_character_boundary() {
        let title = format!("{}é{}", "a".repeat(199), "b".repeat(100));

        let name = JobName::for_release(&title, &release());

        assert_eq!("a".repeat(199), name.as_str(), "the cut never splits `é`");
    }

    #[test]
    fn a_cut_job_name_drops_the_dots_the_cut_leaves_at_its_end() {
        let title = format!("{}.{}", "a".repeat(199), "b".repeat(100));

        let name = JobName::for_release(&title, &release());

        assert_eq!(
            "a".repeat(199),
            name.as_str(),
            "the dot the cut leaves at the end is dropped"
        );
    }

    #[test]
    fn an_empty_job_name_falls_back_to_the_release_id() {
        let blank = JobName::for_release("   ", &release());
        let empty = JobName::for_release("", &release());
        let other =
            JobName::for_release("", &Url::parse("https://indexer.test/1.nzb").expect("url"));

        assert!(
            blank.as_str().starts_with("cider-release-"),
            "a title with nothing left names the job after the release: {blank:?}"
        );
        assert_eq!(
            blank, empty,
            "one release always gets the same fallback name"
        );
        assert_ne!(empty, other, "two releases get two fallback names");
        assert!(
            !blank.as_str().contains("secret"),
            "the fallback never carries the release address: {blank:?}"
        );
    }

    #[test]
    fn a_whole_upload_keeps_the_release_title_as_its_job_name() {
        let title = "Show.S03.1080p.WEB-DL.H264-GRP";

        assert_eq!(
            JobName::for_release(title, &release()),
            JobName::for_upload(title, &release(), &FileSelection::Whole),
        );
    }

    #[test]
    fn a_one_file_upload_is_named_by_its_title_and_selection() {
        let title = "Show.S03.1080p.WEB-DL.H264-GRP";
        let name = JobName::for_upload(title, &release(), &only(&["Show.S03E04.mkv"]));

        assert!(
            name.as_str()
                .starts_with("Show.S03.1080p.WEB-DL.H264-GRP [")
                && name.as_str().ends_with(']')
                && name.as_str().len() == title.len() + " [01234567]".len(),
            "the title, then eight hex digits in brackets: {name:?}",
        );
    }

    #[test]
    fn uploads_of_different_files_of_one_post_get_different_job_names() {
        let title = "Show.S03.1080p.WEB-DL.H264-GRP";
        let one = JobName::for_upload(title, &release(), &only(&["Show.S03E04.mkv"]));
        let other = JobName::for_upload(title, &release(), &only(&["Show.S03E05.mkv"]));
        let both = JobName::for_upload(
            title,
            &release(),
            &only(&["Show.S03E05.mkv", "Show.S03E04.mkv"]),
        );
        let both_reordered = JobName::for_upload(
            title,
            &release(),
            &only(&["Show.S03E04.mkv", "Show.S03E05.mkv"]),
        );

        assert_eq!(
            (true, true, true, both.clone()),
            (one != other, one != both, other != both, both_reordered),
            "each selection names its own job, whatever order its files come in",
        );
    }

    #[test]
    fn one_file_uploads_of_two_posts_naming_the_same_file_get_different_job_names() {
        let title = "Show.S03.1080p.WEB-DL.H264-GRP";
        let file = only(&["Show.S03E04.mkv"]);
        let other_post =
            Url::parse("https://indexer.test/getnzb/456.nzb?apikey=secret").expect("url");

        assert_ne!(
            JobName::for_upload(title, &release(), &file),
            JobName::for_upload(title, &other_post, &file),
            "two posts of one title keep apart in a daemon's name-based duplicate check",
        );
    }

    #[test]
    fn a_named_upload_stays_within_two_hundred_bytes() {
        let title = format!("{}é{}", "a".repeat(185), "b".repeat(100));
        let name = JobName::for_upload(&title, &release(), &only(&["a.flac"]));
        let blank = JobName::for_upload("...", &release(), &only(&["a.flac"]));

        assert_eq!(
            (true, true, true, true),
            (
                name.as_str().len() <= 200,
                name.as_str().starts_with(&"a".repeat(185)),
                name.as_str().ends_with(']'),
                blank.as_str().starts_with("cider-release-") && blank.as_str().ends_with(']'),
            ),
            "the title is cut first, on a character boundary, so the mark always fits: \
             {name:?}, {blank:?}",
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn every_upload_of_chosen_files_is_named_safely_and_alike_in_any_order(
            title in "\\PC{0,260}",
            names in prop::collection::vec("\\PC{1,40}", 1..8),
            turn in 0_usize..8,
        ) {
            let mut permuted = names.clone();
            permuted.reverse();
            let turn = turn % permuted.len();
            permuted.rotate_left(turn);
            let name = JobName::for_upload(&title, &release(), &only_owned(names));
            let reordered = JobName::for_upload(&title, &release(), &only_owned(permuted));

            prop_assert!(name.invariant_held(), "{name:?} is a trimmed run of safe characters");
            prop_assert!(name.as_str().len() <= 200, "{name:?} fits 200 bytes");
            prop_assert!(name.as_str().ends_with(']'), "{name:?} ends with its selection mark");
            prop_assert_eq!(name, reordered, "the order of the chosen files never changes the name");
        }
    }

    #[test]
    fn a_one_file_trim_name_reads_the_release_tier() {
        let title = "Show.S03E04.Episode.Title.1080p.WEB-DL.H264-GRP";
        let name = JobName::for_upload(
            title,
            &release(),
            &only(&["Show.S03E04.Episode.Title.1080p.WEB-DL.H264-GRP.mkv"]),
        );

        assert_eq!(
            (
                cider_parser::parse(title).quality_tier(),
                cider_parser::episode_name_of(title),
            ),
            (
                cider_parser::parse(name.as_str()).quality_tier(),
                cider_parser::episode_name_of(name.as_str()),
            ),
            "the TV import reads the same quality and episode from the job's name: {name:?}",
        );
    }

    #[test]
    fn a_multi_file_job_name_reads_as_the_pack_title() {
        let title = "Show.S03.1080p.WEB-DL";
        let name = JobName::for_upload(
            title,
            &release(),
            &only(&[
                "Show.S03E04.1080p.WEB-DL.mkv",
                "Show.S03E05.1080p.WEB-DL.mkv",
            ]),
        );

        assert_eq!(
            (
                cider_parser::parse(title).quality_tier(),
                cider_parser::episode_name_of(title),
            ),
            (
                cider_parser::parse(name.as_str()).quality_tier(),
                cider_parser::episode_name_of(name.as_str()),
            ),
            "the pack's quality and season read alike from the job's name: {name:?}",
        );
    }

    fn only(files: &[&str]) -> FileSelection {
        only_owned(files.iter().map(|file| (*file).to_owned()).collect())
    }

    fn only_owned(files: Vec<String>) -> FileSelection {
        FileSelection::Only(WantedFiles::new(files).expect("at least one file"))
    }

    fn release() -> Url {
        Url::parse("https://indexer.test/getnzb/123.nzb?apikey=secret").expect("url")
    }

    #[test]
    fn transfer_progress_is_the_share_done_cut_to_thousandths() {
        let cases = [
            (0, 0),
            (5, 0),
            (20_972, 31_457),
            (4_294_984_896, 8_590_110_592),
            (10, 10),
            (11, 10),
            (u64::MAX, u64::MAX),
        ];

        assert_eq!(
            vec![0.0, 0.0, 0.666, 0.499, 1.0, 1.0, 1.0],
            cases
                .iter()
                .map(|(done, total)| transfer_progress(*done, *total))
                .collect::<Vec<f32>>(),
            "nothing of an empty total, cut down to a thousandth, never past all of it"
        );
    }
}
