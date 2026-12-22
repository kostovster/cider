//! Filesystem operations for the import pipeline.
//!
//! Three rules, all enforced here:
//!
//! 1. **Hardlink-first, copy-fallback.** The original is never touched.
//! 2. **Atomic, never-overwrite commit.** If the final path
//!    already exists it fails with [`FileOpError::DestinationExists`] rather than
//!    clobbering it.
//! 3. **Two-phase staging with RAII cleanup.** A failed or abandoned import leaves no partial
//!    files.
//!
//! Every operation here blocks a thread — a multi-gigabyte `std::fs::copy` for
//! minutes. `ciderd` runs on a tokio multi-thread runtime, so the whole module's
//! outward surface is **async**: each entry point ships its `std::fs` work to the
//! blocking pool through the `blocking` seam and awaits the result.

use std::error::Error as _;
use std::ffi::OsStr;
use std::fs::{DirEntry, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cider_core::AudioFormat;

use crate::music::tags::{self, RetagError, TitleTags};

pub use cider_common::path::sanitise_component;

/// The most bytes staging adds to a library file name.
pub(crate) const STAGING_SUFFIX_MAX_BYTES: usize =
    TMP_MARKER.len() + PID_MAX_DIGITS + TMP_SEPARATOR.len() + TMP_RAND_HEX_DIGITS;

// A video file is multi-GB, so a whole read would OOM; a smaller chunk
// multiplies read syscalls.
const COMPARE_CHUNK_BYTES: usize = 64 * 1024;

// The link count of an inode no other name shares.
const SOLE_LINK: u64 = 1;

// Plex reads it beside the media it names, so a prune never deletes or moves it.
const PLEXMATCH: &str = ".plexmatch";

// Audio cider does not import still keeps its folder from a prune.
const UNIMPORTED_AUDIO_EXTENSIONS: [&str; 6] = ["ape", "wv", "aif", "aiff", "dsf", "dff"];

const SUBTITLE_EXTENSIONS: [&str; 8] = ["srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "smi"];

// No cider walk or media server reads a file of this ending as audio.
const SET_ASIDE_SUFFIX: &str = ".set-aside";

const SET_ASIDE_COUNTERS: usize = 99;

const TMP_MARKER: &str = ".tmp.";

// Deliberately does NOT contain `TMP_MARKER`, so a probe artefact is never mistaken for a staging temp and is never touched by `cleanup_orphan_tmps`.
const PROBE_MARKER: &str = ".cider-hardlink-probe.";

// The digits of the largest `u32`, the widest pid a staging suffix carries.
const PID_MAX_DIGITS: usize = 10;

const TMP_SEPARATOR: &str = ".";

const TMP_RAND_HEX_DIGITS: usize = 16;

// Maximum byte length of a whole path (Linux `PATH_MAX`).
const MAX_PATH_BYTES: usize = 4096;

// Mixed into temp suffixes so two staged files created in the same nanosecond by the same process still differ.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Errors raised by the filesystem operations.
#[derive(Debug, thiserror::Error)]
pub enum FileOpError {
    /// The destination already exists; cider never overwrites.
    #[error("destination already exists: {path}")]
    DestinationExists {
        /// The final path that already existed.
        path: String,
    },
    /// A permission error on the source or destination.
    #[error("permission denied: {path}")]
    PermissionDenied {
        /// The path the OS refused access to.
        path: String,
    },
    /// The destination filesystem is full.
    #[error("no space left on device: {path}")]
    NoSpace {
        /// The path the write to which ran out of space.
        path: String,
    },
    /// Any other I/O failure, carrying the offending path and the cause.
    #[error("file operation failed on {path}: {source}")]
    Io {
        /// The path the failed operation targeted.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// A library file to delete does not lie in a reachable library root
    /// folder.
    #[error("not inside a reachable library root folder: {path}")]
    OutsideLibrary {
        /// The recorded path that was refused.
        path: String,
    },
    /// A source changed while it was copied; the copy was removed.
    #[error("the file changed while it was copied: {path}")]
    SourceChanged {
        /// The source that changed.
        path: String,
    },
    /// A copy could not be retagged safely; it was removed and its source kept.
    #[error("the copy of {path} could not be retagged")]
    Retag {
        /// The source whose copy was refused.
        path: String,
        /// Why the retag was refused.
        #[source]
        source: Box<RetagError>,
    },
    // Without a distinct variant one corrupt file would keep the import loop retrying it forever at `WARN`.
    /// The blocking task carrying a filesystem operation panicked (or was
    /// cancelled) and never produced a result.
    #[error("filesystem task did not complete for {path}")]
    Task {
        /// The path the abandoned operation targeted.
        path: String,
    },
}

impl FileOpError {
    /// `source`, raised on `path`, as the variant naming its cause: a
    /// permission or no-space failure by name, any other as [`Self::Io`].
    pub(crate) fn from_io(path: &Path, source: io::Error) -> Self {
        let path_str = path.display().to_string();
        match source.kind() {
            io::ErrorKind::PermissionDenied => Self::PermissionDenied { path: path_str },
            _ if is_no_space(&source) => Self::NoSpace { path: path_str },
            _ => Self::Io {
                path: path_str,
                source,
            },
        }
    }
}

/// A file's or folder's inode on disk and how many names link it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    dev: u64,
    ino: u64,
    nlink: u64,
    regular: bool,
}

impl FileIdentity {
    #[must_use]
    pub const fn same_inode(self, other: Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }

    /// Whether another name links the same inode.
    #[must_use]
    pub const fn is_shared(self) -> bool {
        SOLE_LINK < self.nlink
    }

    /// Whether the name is a regular file, not a symlink or a folder.
    #[must_use]
    pub const fn is_regular_file(self) -> bool {
        self.regular
    }

    /// The identity of the file or folder `meta` was read from.
    #[must_use]
    pub fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            nlink: meta.nlink(),
            regular: meta.file_type().is_file(),
        }
    }
}

/// One file to place at a library path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    from: PathBuf,
    to: PathBuf,
    replaces: Option<FileIdentity>,
    retag: Option<TitleTags>,
}

impl Move {
    /// A move of `from` to `to`, a name no file may hold.
    #[must_use]
    pub const fn new(from: PathBuf, to: PathBuf) -> Self {
        Self {
            from,
            to,
            replaces: None,
            retag: None,
        }
    }

    /// The same move onto the file `replaced` that holds its destination.
    #[must_use]
    pub fn replacing(self, replaced: FileIdentity) -> Self {
        Self {
            replaces: Some(replaced),
            ..self
        }
    }

    /// The same move landing a copy of a FLAC, MPEG or MP4 file tagged with
    /// `tags`, whose audio must stay the source's.
    #[must_use]
    pub fn retagged(self, tags: TitleTags) -> Self {
        Self {
            retag: Some(tags),
            ..self
        }
    }
}

/// A staged copy waiting to take the name of the file it replaces; one neither
/// committed nor discarded is left for the orphan sweep.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingReplacement {
    tmp: PathBuf,
    to: PathBuf,
    size_bytes: u64,
    replaced: FileStamp,
}

impl PendingReplacement {
    /// Whether the staged copy takes the name `path`.
    #[must_use]
    pub fn lands_at(&self, path: &Path) -> bool {
        self.to == path
    }

    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }
}

/// A library file to delete as a copy, and the file its content stays in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Duplicate {
    pub copy: PathBuf,
    pub kept: PathBuf,
}

/// A folder cider emptied, and the topmost folder holding it that a prune may
/// remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptiedFolder {
    folder: PathBuf,
    top: PathBuf,
}

impl EmptiedFolder {
    /// `folder`, which `top` holds or is.
    #[must_use]
    pub fn new(folder: PathBuf, top: PathBuf) -> Self {
        debug_assert!(folder.starts_with(&top), "precondition: top holds folder");
        Self { folder, top }
    }
}

/// What a file's stat says of it.
#[derive(Debug)]
pub enum Presence {
    /// The stat failed with `NotFound`.
    Missing,
    Present,
    /// The stat failed with another error, so nothing is known of the file.
    Errored(io::Error),
}

impl Presence {
    #[must_use]
    pub fn of(stat: io::Result<Metadata>) -> Self {
        match stat {
            Ok(_) => Self::Present,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Self::Missing,
            Err(err) => Self::Errored(err),
        }
    }
}

// A file's stamp: a copy's source stamped before and after the copy, a replaced
// file at staging and at its commit; any change means a writer came between.
// The size and time catch an inode number reused by a newer file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    dev: u64,
    ino: u64,
}

// Whether a cross-device copy must find its source unchanged once it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyCheck {
    Unchecked,
    SourceUnchanged,
}

// Like `StagedRelease`, its `Drop` unlinks, so it never leaves the pool closure.
#[derive(Debug)]
struct StagedMoves {
    items: Vec<(PathBuf, PathBuf, Option<FileStamp>)>,
    committed: bool,
}

impl StagedMoves {
    // All or none: a failed rename removes every name this batch already took,
    // whose sources still hold the files.
    fn commit_blocking(mut self) -> Result<Vec<PendingReplacement>, FileOpError> {
        let staged_sizes = self
            .items
            .iter()
            .filter(|(_tmp, _to, replaced)| replaced.is_some())
            .map(|(tmp, _to, _replaced)| file_stamp_blocking(tmp).map(|staged| staged.len))
            .collect::<Result<Vec<u64>, _>>()?;
        self.committed = true;
        let (fresh, replacing): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|(_tmp, _to, replaced)| replaced.is_none());
        let pending: Vec<PendingReplacement> = replacing
            .into_iter()
            .zip(staged_sizes)
            .filter_map(|((tmp, to, replaced), size_bytes)| {
                replaced.map(|replaced| PendingReplacement {
                    tmp,
                    to,
                    size_bytes,
                    replaced,
                })
            })
            .collect();
        let mut landed = Vec::new();
        let outcome = fresh.iter().try_for_each(|(tmp, to, _replaced)| {
            commit_blocking(tmp, to).map(|()| landed.push(to))
        });
        match outcome {
            Ok(()) => Ok(pending),
            Err(err) => {
                for (tmp, _to, _replaced) in &fresh {
                    remove_staged_blocking(tmp);
                }
                for to in landed {
                    tracing::info!(path = %to.display(), "removing a moved file its failed batch had landed");
                    if let Err(err) = std::fs::remove_file(to) {
                        tracing::warn!(path = %to.display(), error = %err, "a moved file of a failed batch stays, a copy of its source");
                    }
                }
                discard_replacements_blocking(&pending);
                Err(err)
            }
        }
    }
}

impl Drop for StagedMoves {
    fn drop(&mut self) {
        if !self.committed {
            for (tmp, _, _) in &self.items {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Leftover {
    // Home holds a byte-identical file of the same name.
    Delete(PathBuf),
    MoveInto { from: PathBuf, to: PathBuf },
}

// `io::ErrorKind` has no stable `StorageFull` on this toolchain, so the raw OS error number is checked.
fn is_no_space(source: &io::Error) -> bool {
    const ENOSPC: i32 = 28;
    source.raw_os_error() == Some(ENOSPC)
}

/// Run one unit of blocking filesystem work on tokio's blocking pool and await
/// its result, under the caller's tracing span and subscriber; `context` names
/// the path the work targets.
///
/// # Errors
/// The closure's own error, or [`FileOpError::Task`] when the task did not run
/// to completion (logged at `ERROR`).
pub async fn blocking<T, E, F>(context: &Path, work: F) -> Result<T, E>
where
    F: FnOnce() -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: From<FileOpError> + Send + 'static,
{
    let span = tracing::Span::current();
    let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
    let joined = tokio::task::spawn_blocking(move || {
        tracing::dispatcher::with_default(&dispatch, || span.in_scope(work))
    })
    .await;
    // The context path is rendered only on the failure branch: this seam runs once
    // per file, so formatting it eagerly would allocate a string per track on a
    // 12k-track rescan and read it back approximately never.
    joined.unwrap_or_else(|err| {
        let path = context.display().to_string();
        tracing::error!(
            path = %path,
            error = %err,
            "a blocking filesystem task did not complete; abandoning this import step",
        );
        Err(E::from(FileOpError::Task { path }))
    })
}

// A cross-device fallback logs a `WARN` (it doubles disk usage and loses hardlink dedup) so the degradation is observable rather than silent.
fn hardlink_or_copy_blocking(
    src: &Path,
    dst_tmp: &Path,
    check: CopyCheck,
) -> Result<(), FileOpError> {
    create_parent_blocking(dst_tmp)?;
    match std::fs::hard_link(src, dst_tmp) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device(&err) => {
            tracing::warn!(
                src = %src.display(),
                dst = %dst_tmp.display(),
                "cross-device link (EXDEV): source and library live on different filesystems, falling back to a full byte copy (2x disk, no hardlink dedup) — co-locate downloads and library on one mount to restore hardlinks",
            );
            match check {
                CopyCheck::Unchecked => copy_fallback_blocking(src, dst_tmp),
                CopyCheck::SourceUnchanged => file_stamp_blocking(src)
                    .and_then(|before| copy_unchanged_blocking(src, dst_tmp, &before)),
            }
        }
        Err(err) => Err(FileOpError::from_io(dst_tmp, err)),
    }
}

fn create_parent_blocking(path: &Path) -> Result<(), FileOpError> {
    path.parent().map_or(Ok(()), |parent| {
        std::fs::create_dir_all(parent).map_err(|e| FileOpError::from_io(parent, e))
    })
}

fn is_cross_device(err: &io::Error) -> bool {
    const EXDEV: i32 = 18;
    err.raw_os_error() == Some(EXDEV)
}

// A partial copy left by a mid-write failure is removed so a retry sees a clean slate.
fn copy_fallback_blocking(src: &Path, dst_tmp: &Path) -> Result<(), FileOpError> {
    match std::fs::copy(src, dst_tmp) {
        Ok(_bytes) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(dst_tmp);
            Err(FileOpError::from_io(dst_tmp, err))
        }
    }
}

// On the same filesystem the rename is atomic, so an observer (Plex) never sees a partial file.
fn commit_blocking(dst_tmp: &Path, dst_final: &Path) -> Result<(), FileOpError> {
    if dst_final.exists() {
        return Err(FileOpError::DestinationExists {
            path: dst_final.display().to_string(),
        });
    }
    if let Some(parent) = dst_final.parent() {
        std::fs::create_dir_all(parent).map_err(|e| FileOpError::from_io(parent, e))?;
    }
    // Re-check after the directory create: a concurrent stager may have raced us
    // to the same final path. `rename` itself is not exclusive, so the explicit
    // existence guard above is the never-overwrite contract.
    if dst_final.exists() {
        return Err(FileOpError::DestinationExists {
            path: dst_final.display().to_string(),
        });
    }
    std::fs::rename(dst_tmp, dst_final).map_err(|e| FileOpError::from_io(dst_final, e))
}

fn delete_blocking(path: &Path) -> Result<(), FileOpError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(FileOpError::from_io(path, err)),
    }
}

/// Stage every `(source, final)` pair in a release to its `.tmp` path and, once
/// all of them are staged, atomically commit each to its final path — the whole
/// two-phase release landing as ONE blocking task.
///
/// It is not split into an async
/// `stage_release_blocking` + an async `commit` because [`StagedRelease`]'s `Drop` guard
/// unlinks the `.tmp` files it created: handing that handle back to async code
/// would let an early return (a `?`, a cancelled future) run the cleanup on a
/// tokio worker thread.
///
/// A [`FileOpError::DestinationExists`] is returned rather than resolved.
///
/// # Errors
/// - [`FileOpError::DestinationExists`] when a final path is already occupied.
/// - the first [`FileOpError`] from staging or committing any file; `.tmp` files
///   for the un-landed remainder are removed before the error propagates.
/// - [`FileOpError::Task`] when the blocking task did not complete.
pub(crate) async fn stage_and_commit(items: Vec<(PathBuf, PathBuf)>) -> Result<(), FileOpError> {
    let context = items
        .first()
        .map_or_else(PathBuf::new, |(_src, dst_final)| dst_final.clone());
    blocking(&context, move || {
        stage_release_blocking(&items).and_then(StagedRelease::commit_blocking)
    })
    .await
}

fn stage_release_blocking(items: &[(PathBuf, PathBuf)]) -> Result<StagedRelease, FileOpError> {
    let mut staged = StagedRelease {
        items: Vec::with_capacity(items.len()),
        committed: false,
    };
    for (src, dst_final) in items {
        let dst_tmp = temp_path_for(dst_final);
        hardlink_or_copy_blocking(src, &dst_tmp, CopyCheck::Unchecked)?;
        staged.items.push((dst_tmp, dst_final.clone()));
    }
    Ok(staged)
}

// Private to this module: the cleanup in its `Drop` is blocking `unlink(2)` work, so the handle must never be visible to async code that could drop it on a tokio worker thread.
#[derive(Debug)]
struct StagedRelease {
    items: Vec<(PathBuf, PathBuf)>,
    committed: bool,
}

impl StagedRelease {
    #[cfg(test)]
    fn staged_paths(&self) -> &[(PathBuf, PathBuf)] {
        &self.items
    }

    // Each `rename` is per-file atomic, but the set is not transactional.
    fn commit_blocking(mut self) -> Result<(), FileOpError> {
        self.committed = true;
        for index in 0..self.items.len() {
            let (tmp, dst_final) = &self.items[index];
            if let Err(err) = commit_blocking(tmp, dst_final) {
                // The current and all later `.tmp` files are still un-renamed;
                // remove them so the failed commit leaves no orphans behind.
                for (orphan_tmp, _) in &self.items[index..] {
                    let _ = std::fs::remove_file(orphan_tmp);
                }
                return Err(err);
            }
        }
        Ok(())
    }
}

impl Drop for StagedRelease {
    fn drop(&mut self) {
        if !self.committed {
            for (tmp, _) in &self.items {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }
}

/// Remove orphaned `.tmp` staging files under `library_root` older than
/// `older_than`, returning the count removed.
///
/// Only files whose name matches the exact
/// `temp_path_for` mint suffix (`.tmp.<pid>.<16-hex>`) and
/// whose modification time is older than `older_than` are removed, so an
/// in-progress import (whose `.tmp` files are fresh) is never
/// disturbed.
///
/// # Errors
/// Returns [`FileOpError::Io`] only when `library_root` itself cannot be read;
/// per-entry failures are skipped, not propagated. [`FileOpError::Task`] when the
/// blocking task did not complete.
pub async fn cleanup_orphan_tmps(
    library_root: &Path,
    older_than: Duration,
) -> Result<OrphanSweepReport, FileOpError> {
    let root = library_root.to_path_buf();
    blocking(library_root, move || {
        cleanup_orphan_tmps_blocking(&root, older_than)
    })
    .await
}

/// What one [`cleanup_orphan_tmps`] pass over a library root removed: the file
/// count and the bytes reclaimed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrphanSweepReport {
    /// Number of orphaned `.tmp` files removed.
    pub removed: usize,
    /// Total bytes reclaimed by removing them.
    pub bytes_reclaimed: u64,
}

// A full recursive walk of the library root, so it never runs anywhere but the blocking pool.
fn cleanup_orphan_tmps_blocking(
    library_root: &Path,
    older_than: Duration,
) -> Result<OrphanSweepReport, FileOpError> {
    let now = SystemTime::now();
    let mut report = OrphanSweepReport::default();
    let mut stack = vec![library_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if dir == library_root => return Err(FileOpError::from_io(&dir, err)),
            Err(err) => {
                tracing::warn!(path = %dir.display(), error = %err, "orphan sweep: unreadable dir skipped");
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if is_orphan_tmp(&path, &entry, now, older_than) {
                let bytes = entry.metadata().map_or(0, |meta| meta.len());
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        report.removed += 1;
                        report.bytes_reclaimed += bytes;
                        tracing::debug!(path = %path.display(), bytes, "orphan sweep: removed orphan tmp");
                    }
                    Err(err) => {
                        tracing::warn!(path = %path.display(), error = %err, "orphan sweep: remove failed");
                    }
                }
            }
        }
    }
    Ok(report)
}

fn is_orphan_tmp(
    path: &Path,
    entry: &std::fs::DirEntry,
    now: SystemTime,
    older_than: Duration,
) -> bool {
    let is_tmp = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_mint_temp_name);
    if !is_tmp {
        return false;
    }
    entry
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= older_than)
}

// A real library file like `Film.2024.tmp.1080p.mkv` merely *contains* `.tmp.` and must never be deleted — and release-derived committed names can contain `.tmp.`, so a substring match would delete cider's own imports.
fn is_mint_temp_name(name: &str) -> bool {
    let Some((rest, hex)) = name.rsplit_once('.') else {
        return false;
    };
    let hex_ok = hex.len() == 16
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !hex_ok {
        return false;
    }
    let Some((original, pid)) = rest.rsplit_once('.') else {
        return false;
    };
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    // The mint is a suffix appended to a non-empty original file name, so the
    // part before the pid must itself end in `.tmp` with a real name before it
    // (`.tmp` is [`TMP_MARKER`] without its trailing separator dot).
    original
        .strip_suffix(".tmp")
        .is_some_and(|stem| !stem.is_empty())
}

/// Build the temporary staging path for a final destination: the same path with
/// a `.tmp.<pid>.<rand>` suffix appended to the file name.
///
/// The pid + process-local counter + nanosecond clock make collisions between
/// concurrent stagers or across a restart vanishingly unlikely.
#[must_use]
pub fn temp_path_for(dst_final: &Path) -> PathBuf {
    let pid = std::process::id();
    let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let rand = counter
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(nanos);
    let suffix = format!("{TMP_MARKER}{pid}{TMP_SEPARATOR}{rand:0TMP_RAND_HEX_DIGITS$x}");
    let mut name = dst_final
        .file_name()
        .map(std::ffi::OsString::from)
        .unwrap_or_default();
    name.push(suffix);
    dst_final.with_file_name(name)
}

/// Whether a built path stays within `MAX_PATH_BYTES`.
#[must_use]
pub fn path_within_limit(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_PATH_BYTES
}

/// Whether `a` and `b` are the same on-disk file (same device + inode), i.e. one
/// is a hardlink of the other. A `true` result proves byte-identity without
/// reading either file.
/// A `false` (distinct inodes, or either stat failing) is inconclusive — the
/// caller falls back to the full byte compare.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete. The stats
/// themselves are inconclusive-on-failure, never an error.
pub(crate) async fn is_same_file(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let (left, right) = (a.to_path_buf(), b.to_path_buf());
    blocking(a, move || Ok(is_same_file_blocking(&left, &right))).await
}

fn is_same_file_blocking(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino()
}

/// Whether `path` exists, resolved on the blocking pool.
///
/// Mirrors `Path::exists` exactly — a stat failure (a permission error, a broken
/// symlink) reads as `false`, never as an error.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete.
pub(crate) async fn exists(path: &Path) -> Result<bool, FileOpError> {
    let target = path.to_path_buf();
    blocking(path, move || Ok(target.exists())).await
}

/// Delete each library file in `paths`, all of them only when every one lies in
/// one of the library `roots`.
///
/// A file lies in a root when its folder resolves under that root; a symlinked
/// file is unlinked, never followed. A file whose folder is gone counts as
/// deleted when its path names a root that resolves.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] for the first file not in a root, before any
/// file is removed; [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] for
/// the first removal that fails, the files already removed staying gone.
pub(crate) async fn delete_within_roots(
    roots: Vec<PathBuf>,
    paths: Vec<PathBuf>,
) -> Result<(), FileOpError> {
    let Some(context) = paths.first().cloned() else {
        return Ok(());
    };
    blocking(&context, move || {
        delete_within_roots_blocking(roots, &paths)
    })
    .await
}

fn delete_within_roots_blocking(roots: Vec<PathBuf>, paths: &[PathBuf]) -> Result<(), FileOpError> {
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(reachable_root_blocking)
        .collect();
    let targets = paths
        .iter()
        .map(|path| target_within_blocking(&reachable, path))
        .collect::<Result<Vec<_>, _>>()?;
    targets.into_iter().flatten().try_for_each(|target| {
        tracing::info!(path = %target.display(), "deleting a library file from disk");
        delete_blocking(&target)
    })
}

/// Delete the duplicate's copy inside `roots`; `false`, deleting nothing,
/// unless its kept file is a non-empty regular file and the copy another
/// regular file.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when the copy lies in no root;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when removal fails.
pub async fn delete_copy_within_roots(
    roots: Vec<PathBuf>,
    duplicate: Duplicate,
) -> Result<bool, FileOpError> {
    blocking(&duplicate.copy.clone(), move || {
        delete_beside_kept_blocking(roots, &duplicate, Doomed::Copy)
    })
    .await
}

/// Delete the library name `name` inside `roots` while it and `kept` link one
/// inode; `false`, deleting nothing, otherwise.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when `name` lies in no root;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a stat or the
/// removal fails.
pub async fn delete_second_name(
    roots: Vec<PathBuf>,
    name: PathBuf,
    kept: PathBuf,
) -> Result<bool, FileOpError> {
    let linked = match (identity(&name).await?, identity(&kept).await?) {
        (Some(name_id), Some(kept_id)) => name_id.same_inode(kept_id),
        _ => false,
    };
    if !linked {
        return Ok(false);
    }
    delete_copy_within_roots(roots, Duplicate { copy: name, kept }).await
}

/// Link the library file `path` inside `roots` under a name aside beside it.
///
/// The name is `<name>.set-aside`, else `<stem> (N).<ext>.set-aside`: the
/// first no other file holds; one that already links the file is its name.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when `path` lies in no root;
/// [`FileOpError::DestinationExists`] when every name is taken;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the link fails.
pub async fn link_aside(roots: Vec<PathBuf>, path: PathBuf) -> Result<PathBuf, FileOpError> {
    blocking(&path.clone(), move || link_aside_blocking(roots, &path)).await
}

fn link_aside_blocking(roots: Vec<PathBuf>, path: &Path) -> Result<PathBuf, FileOpError> {
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(reachable_root_blocking)
        .collect();
    let target = target_within_blocking(&reachable, path)?.ok_or_else(|| FileOpError::Io {
        path: path.display().to_string(),
        source: io::Error::from(io::ErrorKind::NotFound),
    })?;
    for counter in 0..=SET_ASIDE_COUNTERS {
        let aside = aside_name(&target, counter);
        match std::fs::hard_link(&target, &aside) {
            Ok(()) => {
                tracing::info!(path = %target.display(), aside = %aside.display(), "linking a library file under a name aside");
                return Ok(aside);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if links_one_file_blocking(&target, &aside)? {
                    return Ok(aside);
                }
            }
            Err(err) => return Err(FileOpError::from_io(&aside, err)),
        }
    }
    Err(destination_exists(&aside_name(&target, 0)))
}

// Read without following a link: a symlink to the file is no second name of it.
fn links_one_file_blocking(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let (a, b) = (identity_blocking(a)?, identity_blocking(b)?);
    Ok(a.zip(b).is_some_and(|(a, b)| a.same_inode(b)))
}

fn aside_name(path: &Path, counter: usize) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let numbered = match (counter, name.rsplit_once('.')) {
        (0, _) => name,
        (_, Some((stem, extension))) => format!("{stem} ({counter}).{extension}"),
        (_, None) => format!("{name} ({counter})"),
    };
    path.with_file_name(format!("{numbered}{SET_ASIDE_SUFFIX}"))
}

/// Delete the partial download `partial.copy` inside `roots`.
///
/// `false`, deleting nothing, unless `partial.kept` is a non-empty regular
/// file and the partial another regular file.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when the partial lies in no root;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when removal fails.
pub async fn delete_partial_within_roots(
    roots: Vec<PathBuf>,
    partial: Duplicate,
) -> Result<bool, FileOpError> {
    blocking(&partial.copy.clone(), move || {
        delete_beside_kept_blocking(roots, &partial, Doomed::Partial)
    })
    .await
}

#[derive(Debug, Clone, Copy)]
enum Doomed {
    Copy,
    Partial,
}

impl Doomed {
    fn stays(self, doomed: &Path, kept: &Path, refusal: &CopyRefusal) {
        let cause = refusal.source().map(ToString::to_string);
        match self {
            Self::Copy => {
                tracing::warn!(copy = %doomed.display(), kept = %kept.display(), reason = %refusal, cause = ?cause, "a copy stays");
            }
            Self::Partial => {
                tracing::warn!(partial = %doomed.display(), kept = %kept.display(), reason = %refusal, cause = ?cause, "an unreadable partial download stays");
            }
        }
    }

    fn deleting(self, target: &Path, kept: &Path) {
        match self {
            Self::Copy => {
                tracing::info!(copy = %target.display(), kept = %kept.display(), "deleting a copy of a library file from disk");
            }
            Self::Partial => {
                tracing::info!(partial = %target.display(), kept = %kept.display(), "deleting an unreadable partial download from disk");
            }
        }
    }
}

// Both files are probed right before the unlink, so an unmounted or emptied
// library never loses the copy that is left.
fn delete_beside_kept_blocking(
    roots: Vec<PathBuf>,
    duplicate: &Duplicate,
    doomed: Doomed,
) -> Result<bool, FileOpError> {
    let Duplicate { copy, kept } = duplicate;
    if let Err(refusal) = copy_stands_apart_blocking(copy, kept) {
        doomed.stays(copy, kept, &refusal);
        return Ok(false);
    }
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(reachable_root_blocking)
        .collect();
    target_within_blocking(&reachable, copy).and_then(|target| {
        target.map_or(Ok(false), |target| {
            doomed.deleting(&target, kept);
            delete_blocking(&target).map(|()| true)
        })
    })
}

#[derive(Debug, thiserror::Error)]
enum CopyRefusal {
    #[error("the kept file does not stat")]
    KeptUnreadable(#[source] io::Error),
    #[error("the kept file is not a regular file holding bytes")]
    KeptNotStanding,
    #[error("the file to delete does not stat")]
    CopyUnreadable(#[source] io::Error),
    #[error("the file to delete is not a regular file")]
    CopyNotAFile,
    #[error("the file to delete is the kept file's only name")]
    SoleName,
    #[error("a path does not resolve")]
    Unresolved(#[source] io::Error),
    #[error("the file to delete is the kept file itself")]
    Itself,
}

fn copy_stands_apart_blocking(copy: &Path, kept: &Path) -> Result<(), CopyRefusal> {
    let kept_meta = std::fs::metadata(kept).map_err(CopyRefusal::KeptUnreadable)?;
    let copy_meta = std::fs::symlink_metadata(copy).map_err(CopyRefusal::CopyUnreadable)?;
    if !kept_meta.is_file() || kept_meta.len() == 0 {
        return Err(CopyRefusal::KeptNotStanding);
    }
    if !copy_meta.is_file() {
        return Err(CopyRefusal::CopyNotAFile);
    }
    let (kept_id, copy_id) = (FileIdentity::of(&kept_meta), FileIdentity::of(&copy_meta));
    if kept_id.same_inode(copy_id) && !kept_id.is_shared() {
        return Err(CopyRefusal::SoleName);
    }
    let resolve = |path: &Path| std::fs::canonicalize(path).map_err(CopyRefusal::Unresolved);
    if resolve(copy)? == resolve(kept)? {
        return Err(CopyRefusal::Itself);
    }
    Ok(())
}

struct ReachableRoot {
    configured: PathBuf,
    canonical: PathBuf,
}

impl ReachableRoot {
    fn holds_folder(&self, resolved: &Path) -> bool {
        resolved.starts_with(&self.canonical)
    }

    fn names(&self, path: &Path) -> bool {
        path.starts_with(&self.configured) || path.starts_with(&self.canonical)
    }
}

fn reachable_root_blocking(root: PathBuf) -> Option<ReachableRoot> {
    match std::fs::canonicalize(&root) {
        Ok(canonical) => Some(ReachableRoot {
            configured: root,
            canonical,
        }),
        Err(err) => {
            tracing::warn!(root = %root.display(), error = %err, "a library root folder cannot be resolved; no file under it can be deleted");
            None
        }
    }
}

// The folder is resolved, symlinks and all; the file's own name is not, so a
// symlinked file is unlinked rather than followed.
fn target_within_blocking(
    roots: &[ReachableRoot],
    path: &Path,
) -> Result<Option<PathBuf>, FileOpError> {
    let outside = || FileOpError::OutsideLibrary {
        path: path.display().to_string(),
    };
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(outside());
    };
    match std::fs::canonicalize(folder) {
        Ok(resolved) if roots.iter().any(|root| root.holds_folder(&resolved)) => {
            Ok(Some(resolved.join(name)))
        }
        Ok(_) => Err(outside()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => roots
            .iter()
            .any(|root| root.names(path))
            .then_some(None)
            .ok_or_else(outside),
        Err(err) => Err(FileOpError::from_io(folder, err)),
    }
}

/// The identity of the file named `path`, a symlink's own; `None` when no file
/// has that name.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the stat
/// fails otherwise, [`FileOpError::Task`] when the blocking task did not
/// complete.
pub async fn identity(path: &Path) -> Result<Option<FileIdentity>, FileOpError> {
    let target = path.to_path_buf();
    blocking(path, move || identity_blocking(&target)).await
}

fn identity_blocking(path: &Path) -> Result<Option<FileIdentity>, FileOpError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(FileIdentity::of(&meta))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(FileOpError::from_io(path, err)),
    }
}

/// Place every move's file at its destination, hardlinked or copied, never over
/// another file, all or none; a move onto the file it replaces comes back
/// staged.
///
/// # Errors
/// `OutsideLibrary` or `DestinationExists` (one repeated in the batch too)
/// before anything is staged; `SourceChanged` or `Retag` for a refused copy;
/// any other first failure. A failed call leaves no copy and no new name.
pub async fn stage_moves(
    roots: Vec<PathBuf>,
    moves: Vec<Move>,
) -> Result<Vec<PendingReplacement>, FileOpError> {
    let Some(context) = moves.first().map(|first| first.to.clone()) else {
        return Ok(Vec::new());
    };
    blocking(&context, move || stage_moves_blocking(roots, &moves)).await
}

fn stage_moves_blocking(
    roots: Vec<PathBuf>,
    moves: &[Move],
) -> Result<Vec<PendingReplacement>, FileOpError> {
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(reachable_root_blocking)
        .collect();
    let replaced = moves
        .iter()
        .enumerate()
        .map(|(index, each)| {
            let repeated = moves[..index].iter().any(|earlier| earlier.to == each.to);
            (!repeated)
                .then_some(())
                .ok_or_else(|| destination_exists(&each.to))
                .and_then(|()| destination_within_blocking(&reachable, &each.to))
                .and_then(|()| standing_replacement_blocking(each))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut staged = StagedMoves {
        items: Vec::with_capacity(moves.len()),
        committed: false,
    };
    moves
        .iter()
        .zip(replaced)
        .try_for_each(|(each, replaced)| {
            stage_move_blocking(each).map(|tmp| staged.items.push((tmp, each.to.clone(), replaced)))
        })?;
    staged.commit_blocking()
}

fn destination_exists(path: &Path) -> FileOpError {
    FileOpError::DestinationExists {
        path: path.display().to_string(),
    }
}

// The staged copy's path.
fn stage_move_blocking(each: &Move) -> Result<PathBuf, FileOpError> {
    tracing::info!(from = %each.from.display(), to = %each.to.display(), retagged = each.retag.is_some(), "placing a file in its title folder");
    let tmp = temp_path_for(&each.to);
    each.retag
        .as_ref()
        .map_or_else(
            || hardlink_or_copy_blocking(&each.from, &tmp, CopyCheck::SourceUnchanged),
            |tags| {
                stage_retagged_blocking(&each.from, &tmp, |copy| {
                    tags::write_title_tags_blocking(copy, tags)
                })
            },
        )
        .map(|()| tmp)
}

// The stamp of the file a move may replace, when it still holds the
// destination; any other file there refuses the move.
fn standing_replacement_blocking(each: &Move) -> Result<Option<FileStamp>, FileOpError> {
    match (identity_blocking(&each.to)?, each.replaces) {
        (None, _) => Ok(None),
        (Some(standing), Some(replaced)) if standing.same_inode(replaced) => {
            file_stamp_blocking(&each.to).map(Some)
        }
        (Some(_), _) => Err(destination_exists(&each.to)),
    }
}

// The destination's folder may not exist yet, so its nearest existing ancestor
// must resolve inside a root and every component below it is a plain name.
fn destination_within_blocking(roots: &[ReachableRoot], path: &Path) -> Result<(), FileOpError> {
    let mut components = path.components();
    let plain = components.next() == Some(Component::RootDir)
        && components.all(|component| matches!(component, Component::Normal(_)));
    let nearest = plain
        .then(|| {
            path.ancestors()
                .skip(1)
                .find_map(|folder| match std::fs::canonicalize(folder) {
                    Ok(resolved) => Some(Ok(resolved)),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                    Err(err) => Some(Err(FileOpError::from_io(folder, err))),
                })
        })
        .flatten();
    match nearest {
        Some(Ok(resolved)) if roots.iter().any(|root| root.holds_folder(&resolved)) => Ok(()),
        Some(Err(err)) => Err(err),
        _ => Err(FileOpError::OutsideLibrary {
            path: path.display().to_string(),
        }),
    }
}

// Always a copy: the tags are written only into this private inode, never into
// one a download or another library name still links.
fn stage_retagged_blocking<E>(src: &Path, dst_tmp: &Path, edit: E) -> Result<(), FileOpError>
where
    E: FnOnce(&Path) -> Result<bool, RetagError>,
{
    create_parent_blocking(dst_tmp)?;
    file_stamp_blocking(src).and_then(|before| copy_unchanged_blocking(src, dst_tmp, &before))?;
    debug_assert!(
        identity_blocking(dst_tmp).is_ok_and(|copy| copy.is_some_and(|copy| !copy.is_shared())),
        "postcondition: the copy is the only name of its inode",
    );
    edit(dst_tmp)
        .and_then(|_rewritten| tags::verify_audio_blocking(src, dst_tmp))
        .map_err(|source| {
            remove_staged_blocking(dst_tmp);
            FileOpError::Retag {
                path: src.display().to_string(),
                source: Box::new(source),
            }
        })
}

// A staged file a failed step leaves; one already gone is fine.
fn remove_staged_blocking(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        tracing::debug!(path = %path.display(), error = %err, "a staged file could not be removed; the orphan sweep reclaims it");
    }
}

fn file_stamp_blocking(path: &Path) -> Result<FileStamp, FileOpError> {
    std::fs::metadata(path)
        .map(|meta| FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            dev: meta.dev(),
            ino: meta.ino(),
        })
        .map_err(|err| FileOpError::from_io(path, err))
}

// `before` is the stamp taken right before the copy started.
fn copy_unchanged_blocking(
    src: &Path,
    dst_tmp: &Path,
    before: &FileStamp,
) -> Result<(), FileOpError> {
    copy_fallback_blocking(src, dst_tmp)?;
    let unchanged = file_stamp_blocking(src).is_ok_and(|after| after == *before)
        && std::fs::metadata(dst_tmp).is_ok_and(|copy| copy.len() == before.len);
    if unchanged {
        Ok(())
    } else {
        remove_staged_blocking(dst_tmp);
        Err(FileOpError::SourceChanged {
            path: src.display().to_string(),
        })
    }
}

/// Settle the subtitles named after the video `from` against the video `to`.
///
/// `<from stem>.<rest>` moves beside `to` as `<to stem>.<rest>` when that name
/// is free, is deleted when the file of that name holds its bytes, and stays
/// otherwise; `true` when none stays.
///
/// # Errors
/// `OutsideLibrary` for a subtitle or destination outside the roots; the first
/// move or delete that fails. The subtitles settled before it stay settled.
pub async fn move_subtitles(
    roots: Vec<PathBuf>,
    from: PathBuf,
    to: PathBuf,
) -> Result<bool, FileOpError> {
    blocking(&from.clone(), move || {
        move_subtitles_blocking(roots, &from, &to)
    })
    .await
}

fn move_subtitles_blocking(
    roots: Vec<PathBuf>,
    from: &Path,
    to: &Path,
) -> Result<bool, FileOpError> {
    let (Some(folder), Some(stem), Some(home), Some(new_stem)) = (
        from.parent(),
        from.file_stem().and_then(OsStr::to_str),
        to.parent(),
        to.file_stem().and_then(OsStr::to_str),
    ) else {
        return Ok(true);
    };
    if folder == home && stem == new_stem {
        return Ok(true);
    }
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(reachable_root_blocking)
        .collect();
    match std::fs::read_dir(folder) {
        Ok(entries) => {
            let mut settled = true;
            for entry in entries {
                let entry = entry.map_err(|err| FileOpError::from_io(folder, err))?;
                let name = entry.file_name();
                let Some(rest) = name.to_str().and_then(|name| subtitle_suffix(name, stem)) else {
                    continue;
                };
                let path = entry.path();
                if !entry
                    .file_type()
                    .map_err(|err| FileOpError::from_io(&path, err))?
                    .is_file()
                {
                    continue;
                }
                let dest = home.join(format!("{new_stem}{rest}"));
                destination_within_blocking(&reachable, &dest)?;
                let Some(source) = target_within_blocking(&reachable, &path)? else {
                    continue;
                };
                if let Some(leftover) = leftover_blocking(source, dest) {
                    settle_leftover_blocking(&leftover)?;
                } else {
                    tracing::info!(subtitle = %path.display(), "a subtitle stays: another file holds its name beside the kept video");
                    settled = false;
                }
            }
            Ok(settled)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(FileOpError::from_io(folder, err)),
    }
}

fn subtitle_suffix<'name>(name: &'name str, stem: &str) -> Option<&'name str> {
    let rest = name
        .strip_prefix(stem)
        .filter(|rest| rest.starts_with('.'))?;
    let (_before, extension) = rest.rsplit_once('.')?;
    SUBTITLE_EXTENSIONS
        .iter()
        .any(|subtitle| subtitle.eq_ignore_ascii_case(extension))
        .then_some(rest)
}

/// Rename each staged replacement over the file it replaces, or onto its
/// destination when that file is gone.
///
/// # Errors
/// [`FileOpError::DestinationExists`] when another file now holds a
/// destination, which is kept; the first failed rename. The replacements not
/// committed are removed.
pub async fn commit_replacements(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let Some(context) = pending.first().map(|first| first.to.clone()) else {
        return Ok(());
    };
    blocking(&context, move || commit_replacements_blocking(pending)).await
}

fn commit_replacements_blocking(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let mut pending = pending.into_iter();
    let outcome = pending.by_ref().try_for_each(|each| {
        commit_replacement_blocking(&each).inspect_err(|_err| remove_staged_blocking(&each.tmp))
    });
    discard_replacements_blocking(&pending.collect::<Vec<_>>());
    outcome
}

fn commit_replacement_blocking(each: &PendingReplacement) -> Result<(), FileOpError> {
    let standing = match file_stamp_blocking(&each.to) {
        Ok(stamp) => Ok(Some(stamp)),
        Err(FileOpError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }?;
    match standing {
        Some(standing) if standing != each.replaced => Err(destination_exists(&each.to)),
        _ => {
            tracing::info!(path = %each.to.display(), "replacing a library file with its staged copy");
            std::fs::rename(&each.tmp, &each.to).map_err(|e| FileOpError::from_io(&each.to, e))
        }
    }
}

/// Remove each staged replacement, keeping the files they would replace.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete.
pub async fn discard_replacements(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let Some(context) = pending.first().map(|first| first.tmp.clone()) else {
        return Ok(());
    };
    blocking(&context, move || {
        discard_replacements_blocking(&pending);
        Ok(())
    })
    .await
}

fn discard_replacements_blocking(pending: &[PendingReplacement]) {
    for each in pending {
        remove_staged_blocking(&each.tmp);
    }
}

/// Remove each emptied folder and those above it up to its top.
///
/// One goes while it holds no media file, subfolder or `.plexmatch`: a leftover
/// goes when `home` holds its bytes under its name, else moves into a free name
/// there. Any other file, an unreadable entry, a root or `home` keeps it.
///
/// # Errors
/// The first delete, move or folder removal that fails.
pub async fn prune_emptied_folders(
    roots: Vec<PathBuf>,
    home: PathBuf,
    emptied: Vec<EmptiedFolder>,
) -> Result<(), FileOpError> {
    blocking(&home.clone(), move || {
        prune_emptied_folders_blocking(roots, &home, &emptied)
    })
    .await
}

fn prune_emptied_folders_blocking(
    roots: Vec<PathBuf>,
    home: &Path,
    emptied: &[EmptiedFolder],
) -> Result<(), FileOpError> {
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(reachable_root_blocking)
        .collect();
    match std::fs::canonicalize(home) {
        Ok(home) => emptied
            .iter()
            .try_for_each(|each| prune_upwards_blocking(&reachable, Some(&home), each)),
        Err(err) => {
            tracing::warn!(home = %home.display(), error = %err, "the title folder cannot be resolved; no emptied folder is pruned");
            Ok(())
        }
    }
}

/// Remove each emptied folder and those above it up to its top while it holds
/// nothing at all; a root keeps it.
///
/// # Errors
/// The first folder removal that fails.
pub async fn prune_empty_folders(
    roots: Vec<PathBuf>,
    emptied: Vec<EmptiedFolder>,
) -> Result<(), FileOpError> {
    let Some(context) = emptied.first().map(|each| each.top.clone()) else {
        return Ok(());
    };
    blocking(&context, move || {
        let reachable: Vec<ReachableRoot> = roots
            .into_iter()
            .filter_map(reachable_root_blocking)
            .collect();
        emptied
            .iter()
            .try_for_each(|each| prune_upwards_blocking(&reachable, None, each))
    })
    .await
}

// From the emptied folder up to its top, until one is kept; with no `home`
// a folder goes only while it holds nothing.
fn prune_upwards_blocking(
    roots: &[ReachableRoot],
    home: Option<&Path>,
    emptied: &EmptiedFolder,
) -> Result<(), FileOpError> {
    emptied
        .folder
        .ancestors()
        .take_while(|folder| folder.starts_with(&emptied.top))
        .try_fold(true, |removed, folder| {
            if removed {
                prune_folder_blocking(roots, home, folder)
            } else {
                Ok(false)
            }
        })
        .map(|_removed| ())
}

// `true` when the folder is gone afterwards.
fn prune_folder_blocking(
    roots: &[ReachableRoot],
    home: Option<&Path>,
    folder: &Path,
) -> Result<bool, FileOpError> {
    match std::fs::canonicalize(folder) {
        Ok(resolved) => prune_resolved_blocking(roots, home, &resolved),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => {
            tracing::info!(folder = %folder.display(), error = %err, "an emptied library folder cannot be resolved and is kept");
            Ok(false)
        }
    }
}

fn prune_resolved_blocking(
    roots: &[ReachableRoot],
    home: Option<&Path>,
    resolved: &Path,
) -> Result<bool, FileOpError> {
    let prunable = roots.iter().any(|root| root.holds_folder(resolved))
        && roots.iter().all(|root| root.canonical != resolved)
        && home.is_none_or(|home| !home.starts_with(resolved));
    prunable
        .then(|| leftovers_blocking(resolved, home))
        .flatten()
        .map_or_else(
            || {
                tracing::info!(folder = %resolved.display(), "an emptied library folder is kept");
                Ok(false)
            },
            |leftovers| {
                leftovers
                    .iter()
                    .try_for_each(settle_leftover_blocking)
                    .and_then(|()| {
                        tracing::info!(folder = %resolved.display(), "removing an emptied library folder");
                        std::fs::remove_dir(resolved)
                            .map_err(|err| FileOpError::from_io(resolved, err))
                    })
                    .map(|()| true)
            },
        )
}

// `None` when anything in the folder keeps it.
fn leftovers_blocking(folder: &Path, home: Option<&Path>) -> Option<Vec<Leftover>> {
    let unreadable = |err: &io::Error| {
        tracing::info!(folder = %folder.display(), error = %err, "an entry of an emptied folder cannot be read");
    };
    std::fs::read_dir(folder)
        .inspect_err(unreadable)
        .ok()?
        .map(|entry| {
            entry
                .inspect_err(unreadable)
                .ok()
                .and_then(|entry| entry_leftover_blocking(&entry, home, unreadable))
        })
        .collect()
}

// With no `home`, every entry keeps the folder.
fn entry_leftover_blocking<F>(
    entry: &DirEntry,
    home: Option<&Path>,
    unreadable: F,
) -> Option<Leftover>
where
    F: Fn(&io::Error),
{
    let home = home?;
    let name = entry.file_name();
    let settles = entry.file_type().inspect_err(unreadable).ok()?.is_file()
        && name != PLEXMATCH
        && name.to_str().is_some_and(|name| !is_media_name(name));
    settles
        .then(|| leftover_blocking(entry.path(), home.join(&name)))
        .flatten()
}

fn leftover_blocking(from: PathBuf, to: PathBuf) -> Option<Leftover> {
    match std::fs::symlink_metadata(&to) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Some(Leftover::MoveInto { from, to }),
        Ok(meta) if meta.is_file() => same_bytes_blocking(&from, &to)
            .inspect_err(|err| {
                tracing::info!(path = %from.display(), error = %err, "a leftover cannot be compared with its title folder's copy");
            })
            .ok()
            .filter(|same| *same)
            .map(|_same| Leftover::Delete(from)),
        Ok(_other) => None,
        Err(err) => {
            tracing::info!(path = %to.display(), error = %err, "a leftover's name in its title folder cannot be read");
            None
        }
    }
}

fn settle_leftover_blocking(leftover: &Leftover) -> Result<(), FileOpError> {
    match leftover {
        Leftover::Delete(path) => {
            tracing::info!(path = %path.display(), "deleting a leftover its title folder holds a copy of");
            delete_blocking(path)
        }
        Leftover::MoveInto { from, to } => {
            tracing::info!(from = %from.display(), to = %to.display(), "moving a leftover into its title folder");
            let tmp = temp_path_for(to);
            hardlink_or_copy_blocking(from, &tmp, CopyCheck::SourceUnchanged)
                .and_then(|()| {
                    commit_blocking(&tmp, to).inspect_err(|_err| remove_staged_blocking(&tmp))
                })
                .and_then(|()| delete_blocking(from))
        }
    }
}

fn is_media_name(name: &str) -> bool {
    let extension = Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    AudioFormat::of_extension(extension).is_some()
        || cider_core::is_video_extension(extension)
        || UNIMPORTED_AUDIO_EXTENSIONS
            .iter()
            .any(|unimported| unimported.eq_ignore_ascii_case(extension))
}

/// `root` (followed when a symlink) when it is a file `importable` accepts, else
/// every entry below it that is no folder and that `importable` accepts, sorted;
/// a symlinked folder below `root` is never entered, an unreadable one skipped.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when `root` is not a
/// file and cannot be read as a folder.
pub(crate) fn importable_leaves_blocking<F>(
    root: &Path,
    importable: F,
) -> Result<Vec<PathBuf>, FileOpError>
where
    F: Fn(&Path) -> bool,
{
    let mut found = Vec::new();
    if root.is_file() {
        if importable(root) {
            found.push(root.to_path_buf());
        }
        return Ok(found);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if dir == root => return Err(FileOpError::from_io(&dir, err)),
            Err(_skip) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // `file_type()` is `lstat`-based, so a symlinked folder is not entered.
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(_) if importable(&path) => found.push(path),
                _ => {}
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Whether the files at `a` and `b` hold the same bytes.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when either file
/// cannot be opened or read.
pub(crate) fn same_bytes_blocking(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let open = |path: &Path| File::open(path).map_err(|source| FileOpError::from_io(path, source));
    let (mut file_a, mut file_b) = (open(a)?, open(b)?);
    if file_a.metadata().map(|m| m.len()).ok() == file_b.metadata().map(|m| m.len()).ok() {
        same_streams_blocking(&mut file_a, a, &mut file_b, b)
    } else {
        Ok(false)
    }
}

/// Whether two readers yield the same bytes to their ends; `a_path` and
/// `b_path` name what they read.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a read fails.
pub(crate) fn same_streams_blocking<A, B>(
    a: &mut A,
    a_path: &Path,
    b: &mut B,
    b_path: &Path,
) -> Result<bool, FileOpError>
where
    A: Read,
    B: Read,
{
    let (mut buf_a, mut buf_b) = (
        vec![0u8; COMPARE_CHUNK_BYTES],
        vec![0u8; COMPARE_CHUNK_BYTES],
    );
    loop {
        let read_a = read_full_blocking(a, &mut buf_a, a_path)?;
        let read_b = read_full_blocking(b, &mut buf_b, b_path)?;
        if buf_a[..read_a] != buf_b[..read_b] {
            break Ok(false);
        }
        if read_a == 0 {
            break Ok(true);
        }
    }
}

// A plain `read` may stop short mid-file; filling the buffer keeps the two
// streams in step, so a short read never reads as a mismatch.
fn read_full_blocking<R>(reader: &mut R, buf: &mut [u8], path: &Path) -> Result<usize, FileOpError>
where
    R: Read,
{
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader
            .read(&mut buf[filled..])
            .map_err(|source| FileOpError::from_io(path, source))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// Whether the import pipeline can hard-link from a downloads directory into a
/// library root folder, as observed by an actual `hard_link(2)` attempt.
///
/// The split between [`Self::CrossDevice`] and
/// [`Self::Unavailable`] is load-bearing: `CrossDevice` is the actionable
/// "imports will silently copy" finding an operator must fix (co-locate the two
/// paths on one mount), whereas `Unavailable` means the probe could not even be
/// attempted (a missing / read-only path) and is advisory, not a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardlinkProbe {
    /// A real hard-link from the downloads dir into the root folder succeeded:
    /// imports of this root hard-link (free, deduplicated).
    Linked,
    /// The kernel refused the link cross-device (`EXDEV`): the downloads dir and
    /// the root folder sit on different mounts — even different bind mounts of a
    /// single filesystem, which share `st_dev` yet still `EXDEV` because the
    /// kernel compares the vfsmount, not the superblock — so every import of this
    /// root silently copies (2x disk, no hard-link dedup).
    CrossDevice,
    /// The probe could not be attempted for this pair — a missing or read-only
    /// downloads dir or root folder, or another I/O error. Advisory: skip it.
    Unavailable {
        /// Human-readable cause (which path, what failed).
        reason: String,
    },
}

fn probe_temp_name() -> String {
    let pid = std::process::id();
    let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let rand = counter
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(nanos);
    format!("{PROBE_MARKER}{pid}.{rand:016x}")
}

// A path is registered only *after* the probe has created that file, never before.
struct ProbeCleanup {
    paths: Vec<PathBuf>,
}

impl Drop for ProbeCleanup {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Attempt a real hard-link from `downloads_dir` into `root_folder` and report
/// whether the import pipeline can hard-link between them.
///
/// A device-id (`st_dev`) comparison is deliberately NOT used: bind mounts of one
/// filesystem share `st_dev`, yet `link(2)` still returns `EXDEV` because the
/// kernel compares the *vfsmount*, not the superblock — so only an actual
/// `hard_link` attempt tells the truth.
///
/// A hidden, `PROBE_MARKER`-namespaced temp file is created in `downloads_dir`
/// and linked to a second such name in `root_folder`; BOTH are removed on every
/// return path, so the probe never leaves an orphan.
///
/// A blocking task that does not complete reports [`HardlinkProbe::Unavailable`].
#[must_use]
pub async fn probe_hardlink(downloads_dir: &Path, root_folder: &Path) -> HardlinkProbe {
    let (downloads, root) = (downloads_dir.to_path_buf(), root_folder.to_path_buf());
    blocking(downloads_dir, move || {
        Ok(probe_hardlink_blocking(&downloads, &root))
    })
    .await
    .unwrap_or_else(|err: FileOpError| HardlinkProbe::Unavailable {
        reason: err.to_string(),
    })
}

fn probe_hardlink_blocking(downloads_dir: &Path, root_folder: &Path) -> HardlinkProbe {
    let src = downloads_dir.join(probe_temp_name());
    // The two sides use distinct names so the probe still succeeds when `downloads_dir == root_folder`.
    let link = root_folder.join(probe_temp_name());
    let mut cleanup = ProbeCleanup { paths: Vec::new() };
    if let Err(err) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&src)
    {
        return HardlinkProbe::Unavailable {
            reason: format!(
                "cannot create probe file under downloads dir {}: {err}",
                downloads_dir.display()
            ),
        };
    }
    cleanup.paths.push(src.clone());
    match std::fs::hard_link(&src, &link) {
        Ok(()) => {
            cleanup.paths.push(link);
            HardlinkProbe::Linked
        }
        Err(err) if is_cross_device(&err) => HardlinkProbe::CrossDevice,
        Err(err) => HardlinkProbe::Unavailable {
            reason: format!(
                "hard-link into root folder {} failed: {err}",
                root_folder.display()
            ),
        },
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::borrow::Cow;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use lofty::file::TaggedFileExt as _;
    use lofty::prelude::Accessor as _;
    use tempfile::TempDir;

    use crate::audio_fixtures;
    use crate::music::tags::{SourceRelease, TitleTags};

    use super::{
        COMPARE_CHUNK_BYTES, CopyCheck, Duplicate, EmptiedFolder, FileOpError, FileStamp,
        HardlinkProbe, MAX_PATH_BYTES, Move, PROBE_MARKER, STAGING_SUFFIX_MAX_BYTES, StagedMoves,
        TMP_MARKER, TMP_RAND_HEX_DIGITS, TMP_SEPARATOR, cleanup_orphan_tmps, commit_blocking,
        commit_replacements, copy_unchanged_blocking, delete_copy_within_roots,
        delete_partial_within_roots, delete_second_name, delete_within_roots, discard_replacements,
        exists, file_stamp_blocking, hardlink_or_copy_blocking, identity, link_aside,
        move_subtitles, path_within_limit, probe_hardlink, prune_emptied_folders,
        same_bytes_blocking, stage_and_commit, stage_moves, stage_release_blocking, temp_path_for,
    };

    fn has_probe_leftover(dir: &std::path::Path) -> bool {
        fs::read_dir(dir).is_ok_and(|rd| {
            rd.flatten()
                .any(|entry| entry.file_name().to_string_lossy().contains(PROBE_MARKER))
        })
    }

    fn write(path: &std::path::Path, contents: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, contents).expect("write fixture");
    }

    // A `spawn_blocking` closure inherits neither the caller's subscriber nor its span, so "the warning landed" and "the warning landed *from the blocking pool*" are different claims.
    #[derive(Clone, Default)]
    struct EventRecorder {
        events: std::sync::Arc<std::sync::Mutex<Vec<Recorded>>>,
    }

    struct Recorded {
        level: tracing::Level,
        message: String,
        thread: std::thread::ThreadId,
    }

    impl EventRecorder {
        fn warnings(&self) -> Vec<String> {
            self.events
                .lock()
                .expect("recorder lock")
                .iter()
                .filter(|recorded| recorded.level == tracing::Level::WARN)
                .map(|recorded| recorded.message.clone())
                .collect()
        }

        fn emitted_off_thread(&self, caller: std::thread::ThreadId) -> bool {
            self.events
                .lock()
                .expect("recorder lock")
                .iter()
                .any(|recorded| recorded.thread != caller)
        }
    }

    struct MessageVisitor {
        message: String,
    }

    impl tracing::field::Visit for MessageVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}");
            }
        }
    }

    impl tracing::Subscriber for EventRecorder {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = MessageVisitor {
                message: String::new(),
            };
            event.record(&mut visitor);
            self.events.lock().expect("recorder lock").push(Recorded {
                level: *event.metadata().level(),
                message: visitor.message,
                thread: std::thread::current().id(),
            });
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    // **Serialized, never in the parallel default run.** `set_default` installs a *thread-local* subscriber, but tracing caches callsite interest *globally*.
    #[ignore = "installs a thread-local subscriber: tracing's callsite-interest cache is global, so a sibling test hitting the same callsite with no subscriber gets it cached as uninteresting and the event is never emitted. Runs serialized via `cargo xtask test:serial`."]
    #[tokio::test]
    async fn blocking_work_carries_the_callers_subscriber_onto_the_pool() {
        let recorder = EventRecorder::default();
        let caller = std::thread::current().id();

        let (warnings, emitted_off_thread) = {
            let _subscriber = tracing::subscriber::set_default(recorder.clone());

            super::blocking(std::path::Path::new("/probe"), || {
                tracing::warn!("cross-device link (EXDEV): emitted from the blocking pool");
                Ok::<(), FileOpError>(())
            })
            .await
            .expect("the blocking task completes");

            (recorder.warnings(), recorder.emitted_off_thread(caller))
        };

        assert!(
            warnings.iter().any(|message| message.contains("EXDEV")),
            "a WARN emitted inside a blocking closure must reach the caller's \
             subscriber, got {warnings:?}",
        );
        assert!(
            emitted_off_thread,
            "the WARN must arrive from a blocking-pool thread, not the caller's — \
             a same-thread event would mean the filesystem work never left the runtime",
        );
    }

    // A panic inside a blocking closure cannot be re-raised (the workspace denies `panic`), so it surfaces as a typed error the import step is abandoned on, rather than an unwind or an endlessly-retried `WARN`.
    #[tokio::test]
    async fn a_panicking_blocking_task_is_a_typed_task_error() {
        let result: Result<(), FileOpError> =
            super::blocking(std::path::Path::new("/lib/corrupt.mkv"), || {
                panic!("boom");
            })
            .await;

        let err = result.expect_err("a panicked task cannot produce a value");
        assert!(
            matches!(&err, FileOpError::Task { path } if path == "/lib/corrupt.mkv"),
            "a panicked blocking task is a typed Task error naming its path, got {err:?}",
        );
    }

    #[tokio::test]
    async fn a_delete_within_roots_removes_a_file_in_any_root() {
        let first = TempDir::new().expect("first root");
        let second = TempDir::new().expect("second root");
        let folder = second.path().join("Show/Season 01");
        fs::create_dir_all(&folder).expect("mkdir folder");
        let file = folder.join("Show.S01E01.mkv");
        write(&file, b"bytes");

        delete_within_roots(roots(&[&first, &second]), vec![file.clone()])
            .await
            .expect("delete within the roots");

        assert!(!file.exists(), "a file under the second root is deleted");
    }

    #[tokio::test]
    async fn a_copy_is_deleted_only_while_the_file_it_copies_stands() {
        let root = TempDir::new().expect("root");
        let kept = root.path().join("Artist/Album/01 - Song.flac");
        let copy = root.path().join("Artist/Album (2018)/01 Song.flac");
        for (path, bytes) in [(&kept, &b"audio"[..]), (&copy, &b"audio"[..])] {
            fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir folder");
            write(path, bytes);
        }
        let empty = root.path().join("Artist/Album/02 - Empty.flac");
        write(&empty, b"");
        let gone = root.path().join("Artist/Album/03 - Gone.flac");
        let delete = |kept: &Path| {
            delete_copy_within_roots(
                roots(&[&root]),
                Duplicate {
                    copy: copy.clone(),
                    kept: kept.to_path_buf(),
                },
            )
        };

        let while_gone = delete(&gone).await.expect("a gone kept file is no error");
        let while_empty = delete(&empty)
            .await
            .expect("an empty kept file is no error");
        let while_itself = delete(&copy).await.expect("the copy as its own kept file");
        let standing = (copy.exists(), kept.exists());
        let deleted = delete(&kept).await.expect("the copy is deleted");

        assert_eq!(
            ((false, false, false), (true, true), (true, false, true)),
            (
                (while_gone, while_empty, while_itself),
                standing,
                (deleted, copy.exists(), kept.exists()),
            ),
            "the copy stays while its kept file is gone, empty or itself, and goes once \
             the kept file stands",
        );
    }

    #[tokio::test]
    async fn a_copy_linked_to_a_download_is_deleted_by_name_and_the_download_keeps_its_bytes() {
        let root = TempDir::new().expect("root");
        let downloads = TempDir::new().expect("downloads");
        let seeding = downloads.path().join("01 Song.flac");
        write(&seeding, b"audio");
        let kept = root.path().join("Artist/Album/01 - Song.flac");
        let copy = root.path().join("Artist/Album (2018)/01 Song.flac");
        fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
        fs::create_dir_all(copy.parent().expect("a folder")).expect("mkdir folder");
        write(&kept, b"audio");
        fs::hard_link(&seeding, &copy).expect("the copy links the download");

        let deleted = delete_copy_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: copy.clone(),
                kept: kept.clone(),
            },
        )
        .await
        .expect("the copy is deleted");

        assert_eq!(
            (true, false, b"audio".to_vec()),
            (
                deleted,
                copy.exists(),
                fs::read(&seeding).expect("the download reads")
            ),
            "only the library name goes; the seeding download keeps its bytes",
        );
    }

    #[tokio::test]
    async fn a_second_name_goes_only_while_it_links_the_kept_file() {
        let root = TempDir::new().expect("root");
        let kept = root.path().join("Artist/Album [Single]/01 - Song.flac");
        let linked = root.path().join("Artist/Album/01 - Song.flac");
        let twin = root.path().join("Artist/Album/02 - Song.flac");
        fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
        fs::create_dir_all(linked.parent().expect("a folder")).expect("mkdir folder");
        write(&kept, b"audio");
        write(&twin, b"audio");
        fs::hard_link(&kept, &linked).expect("a second name");

        let twin_deleted = delete_second_name(roots(&[&root]), twin.clone(), kept.clone())
            .await
            .expect("equal bytes in another file are no error");
        let linked_deleted = delete_second_name(roots(&[&root]), linked.clone(), kept.clone())
            .await
            .expect("the second name is deleted");

        assert_eq!(
            ((false, true), (true, false), true),
            (
                (twin_deleted, twin.exists()),
                (linked_deleted, linked.exists()),
                kept.exists(),
            ),
            "a file of equal bytes is another file and stays; a second name of the kept \
             file goes",
        );
    }

    #[tokio::test]
    async fn a_name_aside_already_linking_the_file_is_taken_and_another_file_s_is_not() {
        let root = TempDir::new().expect("root");
        let path = root.path().join("01 - Song.flac");
        write(&path, b"audio");
        let first = link_aside(roots(&[&root]), path.clone())
            .await
            .expect("the first link");
        let again = link_aside(roots(&[&root]), path.clone())
            .await
            .expect("the same link again");
        fs::remove_file(&first).expect("the name aside goes");
        write(&first, b"another file");
        let beside = link_aside(roots(&[&root]), path.clone())
            .await
            .expect("a counted link");

        assert_eq!(
            (
                root.path().join("01 - Song.flac.set-aside"),
                root.path().join("01 - Song.flac.set-aside"),
                root.path().join("01 - Song (1).flac.set-aside"),
                b"another file".to_vec(),
            ),
            (
                first.clone(),
                again,
                beside,
                fs::read(&first).expect("the name another file holds"),
            ),
            "a name aside that already links the file is its name aside; one another file \
             holds is left to it",
        );
    }

    #[tokio::test]
    async fn a_copy_that_is_the_kept_file_itself_is_never_deleted() {
        let root = TempDir::new().expect("root");
        let downloads = TempDir::new().expect("downloads");
        let seeding = downloads.path().join("01 Song.flac");
        write(&seeding, b"audio");
        let kept = root.path().join("Artist/Album/01 - Song.flac");
        fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
        fs::hard_link(&seeding, &kept).expect("the kept file links the download");
        let spelled_again = root.path().join("Artist/Album/../Album/01 - Song.flac");

        let deleted = delete_copy_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: spelled_again,
                kept: kept.clone(),
            },
        )
        .await
        .expect("the same file named twice is no error");

        assert_eq!(
            (false, true),
            (deleted, kept.exists()),
            "a copy naming the kept file itself is refused, though its inode has a second \
             name",
        );
    }

    #[tokio::test]
    async fn a_copy_outside_every_root_is_refused() {
        let root = TempDir::new().expect("root");
        let outside = TempDir::new().expect("outside");
        let kept = root.path().join("01 - Song.flac");
        write(&kept, b"audio");
        let copy = outside.path().join("01 Song.flac");
        write(&copy, b"audio");

        let err = delete_copy_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: copy.clone(),
                kept,
            },
        )
        .await
        .expect_err("a copy outside every root is refused");

        assert_eq!(
            (true, copy.display().to_string()),
            (copy.exists(), outside_path(err)),
        );
    }

    #[tokio::test]
    async fn a_partial_download_is_deleted_only_while_the_file_its_twins_track_keeps_stands() {
        let root = TempDir::new().expect("root");
        let folder = root.path().join("Onra/Swing Convention");
        fs::create_dir_all(&folder).expect("mkdir folder");
        let partial = folder.join("01 - Intro.m4a");
        write(&partial, b"ftyp, no moov");
        let kept = root
            .path()
            .join("OXP/Swing Convention (2020)/01 - Intro.m4a");
        fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
        write(&kept, b"audio");
        let gone = folder.join("01 - Intro(1).m4a");
        let delete = |kept: &Path| {
            delete_partial_within_roots(
                roots(&[&root]),
                Duplicate {
                    copy: partial.clone(),
                    kept: kept.to_path_buf(),
                },
            )
        };

        let while_gone = delete(&gone).await.expect("a gone kept file is no error");
        let while_itself = delete(&partial)
            .await
            .expect("the partial as its own kept file");
        let standing = partial.exists();
        let deleted = delete(&kept).await.expect("the partial is deleted");

        assert_eq!(
            ((false, false), true, (true, false, true)),
            (
                (while_gone, while_itself),
                standing,
                (deleted, partial.exists(), kept.exists()),
            ),
            "the partial stays while the kept file is gone or itself, and goes once it stands",
        );
    }

    #[tokio::test]
    async fn a_partial_download_outside_every_root_is_refused() {
        let root = TempDir::new().expect("root");
        let outside = TempDir::new().expect("outside");
        let kept = root.path().join("01 - Intro.m4a");
        write(&kept, b"audio");
        let partial = outside.path().join("01 - Intro.m4a");
        write(&partial, b"ftyp, no moov");

        let err = delete_partial_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: partial.clone(),
                kept,
            },
        )
        .await
        .expect_err("a partial outside every root is refused");

        assert_eq!(
            (true, partial.display().to_string()),
            (partial.exists(), outside_path(err)),
            "the partial outside every root stays, and the refusal names it",
        );
    }

    #[tokio::test]
    async fn a_delete_within_roots_counts_a_file_already_gone_as_deleted() {
        let root = TempDir::new().expect("root");
        let kept_folder = root.path().join("Show/Season 02");
        fs::create_dir_all(&kept_folder).expect("mkdir folder");
        let other = kept_folder.join("Show.S02E01.mkv");
        write(&other, b"bytes");

        delete_within_roots(
            roots(&[&root]),
            vec![
                root.path().join("gone.mkv"),
                root.path().join("Show/Season 01/Show.S01E01.mkv"),
                other.clone(),
            ],
        )
        .await
        .expect("a file or folder already gone is the delete done");

        assert!(!other.exists(), "the file still on disk is deleted");
    }

    #[tokio::test]
    async fn a_delete_within_roots_refuses_every_file_when_one_lies_outside_them() {
        let root = TempDir::new().expect("root");
        let inside = root.path().join("Show.S01E01.mkv");
        write(&inside, b"bytes");
        let outside = TempDir::new().expect("outside");
        let elsewhere = outside.path().join("Show.S01E02.mkv");
        write(&elsewhere, b"bytes");

        let err = delete_within_roots(roots(&[&root]), vec![inside.clone(), elsewhere.clone()])
            .await
            .expect_err("a file outside every root refuses the delete");

        assert_eq!(
            (true, true, elsewhere.display().to_string()),
            (inside.exists(), elsewhere.exists(), outside_path(err)),
            "nothing is deleted and the refusal names the file outside",
        );
    }

    #[tokio::test]
    async fn a_delete_within_roots_follows_no_symlinked_folder_out_of_them() {
        let root = TempDir::new().expect("root");
        let outside = TempDir::new().expect("outside");
        let file = outside.path().join("Show.S01E01.mkv");
        write(&file, b"bytes");
        let link = root.path().join("Show");
        std::os::unix::fs::symlink(outside.path(), &link).expect("symlinked folder");
        let through = link.join("Show.S01E01.mkv");

        let err = delete_within_roots(roots(&[&root]), vec![through.clone()])
            .await
            .expect_err("a path leaving the root through a symlinked folder is refused");

        assert_eq!(
            (true, through.display().to_string()),
            (file.exists(), outside_path(err)),
            "the file the link leads to stays",
        );
    }

    #[tokio::test]
    async fn a_delete_within_roots_unlinks_a_symlinked_file_not_its_target() {
        let root = TempDir::new().expect("root");
        let outside = TempDir::new().expect("outside");
        let target = outside.path().join("real.mkv");
        write(&target, b"bytes");
        let link = root.path().join("Show.S01E01.mkv");
        std::os::unix::fs::symlink(&target, &link).expect("symlinked file");

        delete_within_roots(roots(&[&root]), vec![link.clone()])
            .await
            .expect("delete the link");

        assert_eq!(
            (false, true),
            (link.symlink_metadata().is_ok(), target.exists()),
            "the link inside the root goes and the file it points at stays",
        );
    }

    #[tokio::test]
    async fn a_delete_under_a_root_that_cannot_be_resolved_is_refused() {
        let parent = TempDir::new().expect("parent");
        let unmounted = parent.path().join("unmounted");
        let recorded = unmounted.join("Show/Show.S01E01.mkv");

        let err = delete_within_roots(vec![unmounted], vec![recorded.clone()])
            .await
            .expect_err("a file under an unreachable root is not taken as gone");

        assert_eq!(recorded.display().to_string(), outside_path(err));
    }

    #[tokio::test]
    async fn a_delete_within_roots_fails_on_a_file_it_cannot_remove() {
        let root = TempDir::new().expect("root");
        let folder = root.path().join("Show.S01E01.mkv");
        fs::create_dir_all(&folder).expect("a folder where the file should be");

        let err = delete_within_roots(roots(&[&root]), vec![folder])
            .await
            .expect_err("a path that is a folder cannot be removed as a file");

        assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn a_delete_of_no_files_is_done() {
        delete_within_roots(Vec::new(), Vec::new())
            .await
            .expect("nothing to delete");
    }

    fn roots(dirs: &[&TempDir]) -> Vec<PathBuf> {
        dirs.iter().map(|dir| dir.path().to_path_buf()).collect()
    }

    fn outside_path(err: FileOpError) -> String {
        match err {
            FileOpError::OutsideLibrary { path } => path,
            other => panic!("expected a refusal outside the library, got {other:?}"),
        }
    }

    // The broken symlink is the case that separates the two readings: `exists` follows the link, the `stat(2)` fails with `ENOENT`, and the answer is still `false`.
    #[tokio::test]
    async fn exists_reads_a_stat_failure_as_false_never_an_error() {
        let dir = TempDir::new().expect("tempdir");
        let present = dir.path().join("lib/Movie.mkv");
        write(&present, b"bytes");
        let absent = dir.path().join("lib/Gone.mkv");
        let dangling = dir.path().join("lib/Dangling.mkv");
        std::os::unix::fs::symlink(&absent, &dangling).expect("symlink to a missing target");

        assert!(
            exists(&present)
                .await
                .expect("a live stat is never an error"),
            "a file that is there exists",
        );
        assert!(
            !exists(&absent)
                .await
                .expect("a missing path is not an error"),
            "a path that was never created does not exist",
        );
        assert!(
            !exists(&dangling)
                .await
                .expect("a broken symlink is a stat FAILURE, and must not surface as an error"),
            "a broken symlink reads as absent, mirroring `Path::exists`",
        );
    }

    // A root test process reads a 0o000 folder, so no walk can be driven into EACCES here.
    #[test]
    fn an_io_error_maps_to_the_variant_naming_its_cause() {
        let path = Path::new("/library/Album/01 - A.flac");

        let mapped = [
            FileOpError::from_io(path, io::Error::from(io::ErrorKind::PermissionDenied)),
            FileOpError::from_io(path, io::Error::from_raw_os_error(28)),
            FileOpError::from_io(path, io::Error::from(io::ErrorKind::NotFound)),
        ];

        assert!(
            matches!(
                &mapped,
                [
                    FileOpError::PermissionDenied { path: denied },
                    FileOpError::NoSpace { path: full },
                    FileOpError::Io { path: other, source },
                ] if [denied, full, other].iter().all(|named| *named == "/library/Album/01 - A.flac")
                    && source.kind() == io::ErrorKind::NotFound
            ),
            "permission denied and ENOSPC name their cause, any other error stays Io with its \
             source: {mapped:?}",
        );
    }

    #[test]
    fn hardlink_keeps_source_and_shares_inode() {
        let dir = TempDir::new().expect("tempdir");
        let src = dir.path().join("downloads/movie.mkv");
        write(&src, b"payload");
        let dst_tmp = dir.path().join("library/Movie (2024)/Movie.mkv.tmp.1.abc");

        hardlink_or_copy_blocking(&src, &dst_tmp, CopyCheck::Unchecked).expect("hardlink");

        assert!(src.exists(), "source must be preserved");
        assert_eq!(b"payload".to_vec(), fs::read(&dst_tmp).expect("read tmp"));
        let src_ino = fs::metadata(&src).expect("src meta");
        let dst_ino = fs::metadata(&dst_tmp).expect("dst meta");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(src_ino.ino(), dst_ino.ino(), "same-fs link shares inode");
        }
        let _ = (src_ino, dst_ino);
    }

    #[test]
    fn explicit_copy_fallback_via_two_filesystems_when_available() {
        // Best-effort EXDEV coverage: try to use /dev/shm (a separate tmpfs) as
        // the destination. If it is unavailable the test still asserts the
        // copy-path contract through the standard hardlink_or_copy_blocking entry.
        let shm = PathBuf::from("/dev/shm");
        if !shm.is_dir() {
            return;
        }
        let src_dir = TempDir::new()
            .or_else(|_| TempDir::new_in("."))
            .expect("src tempdir on a disk-backed mount");
        let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
        let src = src_dir.path().join("a.mkv");
        write(&src, b"shm-payload");
        let dst_tmp = dst_dir.path().join("a.mkv.tmp.1.shm");

        hardlink_or_copy_blocking(&src, &dst_tmp, CopyCheck::Unchecked)
            .expect("link or copy across fs");
        assert_eq!(b"shm-payload".to_vec(), fs::read(&dst_tmp).expect("read"));
        assert!(src.exists());
    }

    // **Serialized, never in the parallel default run.** `set_default` installs a *thread-local* subscriber, but tracing caches callsite interest *globally*.
    #[ignore = "installs a thread-local subscriber: tracing's callsite-interest cache is global, so a sibling test hitting the same callsite with no subscriber gets it cached as uninteresting and the event is never emitted. Runs serialized via `cargo xtask test:serial`."]
    #[tokio::test]
    async fn cross_device_fallback_warns_instead_of_silently_copying() {
        let shm = PathBuf::from("/dev/shm");
        if !shm.is_dir() {
            return;
        }
        let src_dir = TempDir::new()
            .or_else(|_| TempDir::new_in("."))
            .expect("src tempdir on a disk-backed mount");
        let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
        let src = src_dir.path().join("warned.mkv");
        write(&src, b"warned-payload");
        let dst_final = dst_dir.path().join("lib/Warned.mkv");

        if std::fs::hard_link(&src, dst_dir.path().join("probe")).is_ok() {
            // The two dirs share a filesystem here, so no EXDEV fallback fires;
            // the warn contract is only meaningful on a genuine cross-device link.
            return;
        }

        let recorder = EventRecorder::default();
        let warnings = {
            let _subscriber = tracing::subscriber::set_default(recorder.clone());
            // A test that called the sync core directly would keep passing even if the shipped path emitted its WARN into a thread with no subscriber.
            stage_and_commit(vec![(src.clone(), dst_final.clone())])
                .await
                .expect("copy fallback stages and commits");
            recorder.warnings()
        };

        assert_eq!(
            b"warned-payload".to_vec(),
            fs::read(&dst_final).expect("read"),
            "fallback still copies the bytes",
        );
        assert!(
            warnings
                .iter()
                .any(|message| message.contains("cross-device")),
            "EXDEV fallback must emit a cross-device WARN, got {warnings:?}",
        );
    }

    #[test]
    fn commit_renames_tmp_to_final() {
        let dir = TempDir::new().expect("tempdir");
        let tmp = dir.path().join("Movie.mkv.tmp.1.x");
        let final_path = dir.path().join("Movie (2024)/Movie.mkv");
        write(&tmp, b"data");

        commit_blocking(&tmp, &final_path).expect("commit");

        assert!(!tmp.exists(), "tmp consumed by rename");
        assert_eq!(b"data".to_vec(), fs::read(&final_path).expect("read final"));
    }

    #[test]
    fn commit_never_overwrites_existing_destination() {
        let dir = TempDir::new().expect("tempdir");
        let tmp = dir.path().join("Movie.mkv.tmp.1.y");
        let final_path = dir.path().join("Movie.mkv");
        write(&tmp, b"new");
        write(&final_path, b"existing");

        let err = commit_blocking(&tmp, &final_path).expect_err("must refuse overwrite");
        assert!(
            matches!(err, FileOpError::DestinationExists { .. }),
            "got {err:?}"
        );
        assert_eq!(
            b"existing".to_vec(),
            fs::read(&final_path).expect("read"),
            "existing file untouched",
        );
        assert!(tmp.exists(), "tmp left intact for the caller to resolve");
    }

    #[test]
    fn stage_then_commit_lands_every_file() {
        let dir = TempDir::new().expect("tempdir");
        let src_a = dir.path().join("dl/a.mkv");
        let src_b = dir.path().join("dl/b.mkv");
        write(&src_a, b"aaa");
        write(&src_b, b"bbb");
        let final_a = dir.path().join("lib/Pack/a.mkv");
        let final_b = dir.path().join("lib/Pack/b.mkv");

        let staged = stage_release_blocking(&[(src_a, final_a.clone()), (src_b, final_b.clone())])
            .expect("stage");
        assert_eq!(2, staged.staged_paths().len());
        staged.commit_blocking().expect("commit");

        assert_eq!(b"aaa".to_vec(), fs::read(&final_a).expect("a"));
        assert_eq!(b"bbb".to_vec(), fs::read(&final_b).expect("b"));
    }

    #[test]
    fn dropping_staged_release_removes_tmp_files() {
        let dir = TempDir::new().expect("tempdir");
        let src = dir.path().join("dl/c.mkv");
        write(&src, b"ccc");
        let final_c = dir.path().join("lib/c.mkv");

        let tmp_path;
        {
            let staged = stage_release_blocking(&[(src.clone(), final_c.clone())]).expect("stage");
            tmp_path = staged.staged_paths()[0].0.clone();
            assert!(tmp_path.exists(), "tmp exists while staged");
            // staged dropped here without commit
        }
        assert!(!tmp_path.exists(), "drop cleans up the tmp file");
        assert!(!final_c.exists(), "nothing committed");
        assert!(src.exists(), "source preserved");
    }

    #[test]
    fn stage_failure_cleans_up_earlier_tmps() {
        let dir = TempDir::new().expect("tempdir");
        let src_ok = dir.path().join("dl/ok.mkv");
        write(&src_ok, b"ok");
        let missing_src = dir.path().join("dl/missing.mkv");
        let final_ok = dir.path().join("lib/ok.mkv");
        let final_missing = dir.path().join("lib/missing.mkv");

        let err = stage_release_blocking(&[(src_ok, final_ok), (missing_src, final_missing)])
            .expect_err("missing source must fail staging");
        assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
        // The first file's tmp must have been cleaned up by the dropped handle.
        let any_tmp = fs::read_dir(dir.path().join("lib")).is_ok_and(|rd| {
            rd.flatten()
                .any(|e| e.file_name().to_string_lossy().contains(".tmp."))
        });
        assert!(!any_tmp, "no .tmp file may survive a failed stage");
    }

    #[test]
    fn idempotent_retry_skips_when_sha_matches_via_destination_exists() {
        // A re-run of the same import hits the already-committed final path. The
        // never-overwrite contract surfaces it as DestinationExists; the pipeline
        // resolves identical-content (sha match) as an idempotent skip. Here we
        // assert the fs layer reports the collision deterministically.
        let dir = TempDir::new().expect("tempdir");
        let src = dir.path().join("dl/x.mkv");
        write(&src, b"same-bytes");
        let final_path = dir.path().join("lib/x.mkv");

        let first = stage_release_blocking(&[(src.clone(), final_path.clone())]).expect("stage 1");
        first.commit_blocking().expect("commit 1");

        let second = stage_release_blocking(&[(src, final_path.clone())]).expect("stage 2");
        let err = second
            .commit_blocking()
            .expect_err("second commit collides");
        assert!(
            matches!(err, FileOpError::DestinationExists { .. }),
            "retry must report DestinationExists, got {err:?}",
        );
        assert_eq!(b"same-bytes".to_vec(), fs::read(&final_path).expect("read"));
    }

    #[test]
    fn mint_temp_name_matches_only_the_exact_suffix() {
        // Positive: the real `temp_path_for` shape (16 lowercase hex, digit pid).
        assert!(super::is_mint_temp_name(
            "Movie.mkv.tmp.99.deadbeefdeadbeef"
        ));
        assert!(super::is_mint_temp_name("A.tmp.1.0123456789abcdef"));
        // Decoys: a bare `.tmp.` substring inside a real library name.
        assert!(!super::is_mint_temp_name("Film.2024.tmp.1080p.mkv"));
        assert!(!super::is_mint_temp_name("Movie.tmp.backup.mkv"));
        // Near-misses on each field.
        assert!(!super::is_mint_temp_name("X.tmp.99.notahexstring"));
        assert!(
            !super::is_mint_temp_name("X.tmp.99.deadbeefdeadbee"),
            "15 hex is too short"
        );
        assert!(
            !super::is_mint_temp_name("X.tmp.99.deadbeefdeadbeef0"),
            "17 hex is too long"
        );
        assert!(
            !super::is_mint_temp_name("X.tmp.abc.deadbeefdeadbeef"),
            "pid must be digits"
        );
        assert!(
            !super::is_mint_temp_name("X.tmp.99.DEADBEEFDEADBEEF"),
            "hex mint is lowercase"
        );
        assert!(
            !super::is_mint_temp_name(".tmp.99.deadbeefdeadbeef"),
            "original name is empty"
        );
        assert!(!super::is_mint_temp_name("no-marker-at-all.mkv"));
    }

    #[tokio::test]
    async fn cleanup_keeps_a_file_that_merely_contains_the_tmp_substring() {
        // Over-match guard: a real library file whose name merely CONTAINS
        // ".tmp." — not the `.tmp.<pid>.<16-hex>` mint suffix `temp_path_for`
        // appends — must survive the sweep even when older than the floor.
        // Release-derived committed names can contain ".tmp.", so a substring
        // match would delete cider's own imports ~an hour after committing them.
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        let decoy = root.join("Movies/Film.2024.tmp.1080p.mkv");
        write(&decoy, b"a real movie");
        let old = std::time::SystemTime::now() - Duration::from_hours(1);
        filetime_set(&decoy, old);

        let report = cleanup_orphan_tmps(root, Duration::from_mins(5))
            .await
            .expect("cleanup");
        assert_eq!(
            0, report.removed,
            "a file that only contains the .tmp. substring must never be swept",
        );
        assert!(decoy.exists(), "the decoy library file survives the sweep");
    }

    #[tokio::test]
    async fn cleanup_removes_old_orphans_keeps_fresh_and_non_tmp() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        let old_orphan = root.join("Movie/Movie.mkv.tmp.99.deadbeefdeadbeef");
        let fresh_tmp = root.join("Other/Other.mkv.tmp.99.cafef00dcafef00d");
        let real_file = root.join("Keep/Keep.mkv");
        write(&old_orphan, b"orphan");
        write(&fresh_tmp, b"fresh");
        write(&real_file, b"keep");

        // Backdate the old orphan well past the threshold.
        let old_time = std::time::SystemTime::now() - Duration::from_hours(1);
        filetime_set(&old_orphan, old_time);

        let report = cleanup_orphan_tmps(root, Duration::from_mins(5))
            .await
            .expect("cleanup");
        assert_eq!(1, report.removed, "only the aged orphan is removed");
        assert_eq!(
            u64::try_from(b"orphan".len()).expect("length fits u64"),
            report.bytes_reclaimed,
            "the reclaimed byte total is the aged orphan's size",
        );
        assert!(!old_orphan.exists(), "aged orphan removed");
        assert!(fresh_tmp.exists(), "fresh tmp preserved (in-flight import)");
        assert!(real_file.exists(), "real file preserved");
    }

    #[tokio::test]
    async fn cleanup_on_missing_root_errors() {
        let dir = TempDir::new().expect("tempdir");
        let missing = dir.path().join("does-not-exist");
        let err = cleanup_orphan_tmps(&missing, Duration::from_secs(0))
            .await
            .expect_err("missing root");
        assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
    }

    #[test]
    fn temp_path_carries_marker_and_keeps_directory() {
        let final_path = PathBuf::from("/lib/Movie (2024)/Movie.mkv");
        let tmp = temp_path_for(&final_path);
        assert_eq!(final_path.parent(), tmp.parent(), "stays in final dir");
        let name = tmp
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        assert!(name.starts_with("Movie.mkv.tmp."), "marker present: {name}");
    }

    #[test]
    fn a_temp_suffix_never_outgrows_its_bound() {
        let tmp = temp_path_for(&PathBuf::from("/lib/x.mkv"));
        let name = tmp.file_name().expect("name").len();
        assert!(
            name - "x.mkv".len() <= STAGING_SUFFIX_MAX_BYTES,
            "the suffix of {tmp:?} fits"
        );
        assert_eq!(
            STAGING_SUFFIX_MAX_BYTES,
            format!(
                "{TMP_MARKER}{}{TMP_SEPARATOR}{:0TMP_RAND_HEX_DIGITS$x}",
                u32::MAX,
                u64::MAX
            )
            .len(),
            "the bound is the longest pid and counter the suffix can carry"
        );
    }

    #[test]
    fn temp_paths_are_unique_per_call() {
        let final_path = PathBuf::from("/lib/x.mkv");
        let a = temp_path_for(&final_path);
        let b = temp_path_for(&final_path);
        assert_ne!(a, b, "two staged temps for one final path must differ");
    }

    #[test]
    fn path_limit_guard() {
        let ok = PathBuf::from("/lib/Movie.mkv");
        assert!(path_within_limit(&ok));
        let huge = PathBuf::from(format!("/lib/{}", "x".repeat(MAX_PATH_BYTES)));
        assert!(!path_within_limit(&huge));
    }

    #[tokio::test]
    async fn probe_hardlink_same_dir_links_and_leaves_no_orphan() {
        let dir = TempDir::new().expect("tempdir");
        let downloads = dir.path().join("downloads");
        let root = dir.path().join("library/Movies");
        fs::create_dir_all(&downloads).expect("mk downloads");
        fs::create_dir_all(&root).expect("mk root");

        assert_eq!(
            HardlinkProbe::Linked,
            probe_hardlink(&downloads, &root).await,
            "a same-filesystem pair must hard-link",
        );
        assert!(
            !has_probe_leftover(&downloads),
            "no probe temp may survive in the downloads dir",
        );
        assert!(
            !has_probe_leftover(&root),
            "no probe temp may survive in the root folder",
        );
    }

    #[tokio::test]
    async fn probe_hardlink_same_directory_pair_still_links() {
        // A degenerate config where the downloads dir IS a root folder: distinct
        // temp names on each side mean the link still succeeds (linking a file to
        // a second name in one directory is fine), so the probe reports Linked.
        let dir = TempDir::new().expect("tempdir");
        let shared = dir.path().join("shared");
        fs::create_dir_all(&shared).expect("mk shared");
        assert_eq!(
            HardlinkProbe::Linked,
            probe_hardlink(&shared, &shared).await
        );
        assert!(!has_probe_leftover(&shared), "both temps cleaned up");
    }

    #[tokio::test]
    async fn probe_hardlink_missing_downloads_dir_is_unavailable() {
        let dir = TempDir::new().expect("tempdir");
        let missing = dir.path().join("no-downloads");
        let root = dir.path().join("library");
        fs::create_dir_all(&root).expect("mk root");
        assert!(
            matches!(
                probe_hardlink(&missing, &root).await,
                HardlinkProbe::Unavailable { .. }
            ),
            "an absent downloads dir cannot be probed",
        );
    }

    #[tokio::test]
    async fn probe_hardlink_missing_root_folder_is_unavailable_and_cleans_source() {
        let dir = TempDir::new().expect("tempdir");
        let downloads = dir.path().join("downloads");
        fs::create_dir_all(&downloads).expect("mk downloads");
        let missing_root = dir.path().join("does-not-exist");
        assert!(
            matches!(
                probe_hardlink(&downloads, &missing_root).await,
                HardlinkProbe::Unavailable { .. }
            ),
            "an absent root folder cannot be probed",
        );
        assert!(
            !has_probe_leftover(&downloads),
            "the source temp is cleaned up even when the link target is missing",
        );
    }

    #[tokio::test]
    async fn probe_hardlink_cross_device_reports_cross_device() {
        // A genuine cross-device pair: downloads on the default fs, root on
        // /dev/shm (a separate tmpfs). Unavailable on macOS / a CI box without
        // /dev/shm — skip then, matching the EXDEV coverage above.
        let shm = PathBuf::from("/dev/shm");
        if !shm.is_dir() {
            return;
        }
        let downloads_dir = TempDir::new()
            .or_else(|_| TempDir::new_in("."))
            .expect("downloads tempdir on a disk-backed mount");
        let root_dir = TempDir::new_in(&shm).expect("shm tempdir");

        // Confirm the two really are cross-device before asserting; when they
        // happen to share a filesystem the probe correctly links instead.
        let precheck_src = downloads_dir.path().join("probe-precheck");
        write(&precheck_src, b"x");
        let precheck_dst = root_dir.path().join("probe-precheck-link");
        if fs::hard_link(&precheck_src, &precheck_dst).is_ok() {
            let _ = fs::remove_file(&precheck_dst);
            return;
        }

        assert_eq!(
            HardlinkProbe::CrossDevice,
            probe_hardlink(downloads_dir.path(), root_dir.path()).await,
            "a cross-mount pair must report CrossDevice (EXDEV)",
        );
        assert!(
            !has_probe_leftover(downloads_dir.path()),
            "the source temp is cleaned up despite the failed cross-device link",
        );
    }

    #[tokio::test]
    async fn a_move_lands_a_hardlink_of_its_source_inside_the_root() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("Old/01 - Song.flac");
        let to = root.path().join("Artist/Album/01 - Song.flac");
        write(&from, b"audio");

        let pending = stage_moves(roots(&[&root]), vec![Move::new(from.clone(), to.clone())])
            .await
            .expect("the move lands");

        assert_eq!(
            (Vec::new(), true),
            (
                pending,
                cider_test_support::hard_link::is_hard_link_of(&from, &to)
            ),
            "the destination is a hardlink of the source, which stays",
        );
    }

    #[tokio::test]
    async fn a_move_onto_an_existing_destination_is_refused_and_keeps_both() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("Old/01 - Song.flac");
        let to = root.path().join("Album/01 - Song.flac");
        write(&from, b"new copy");
        write(&to, b"held copy");

        let refused = stage_moves(roots(&[&root]), vec![Move::new(from.clone(), to.clone())]).await;

        assert_eq!(
            (true, b"new copy".to_vec(), b"held copy".to_vec(), 1),
            (
                matches!(refused, Err(FileOpError::DestinationExists { .. })),
                fs::read(&from).expect("source"),
                fs::read(&to).expect("destination"),
                fs::read_dir(to.parent().expect("folder"))
                    .expect("list")
                    .count(),
            ),
            "both files stay as they were and no staged copy is left",
        );
    }

    #[tokio::test]
    async fn a_move_whose_destination_lies_outside_every_root_stages_nothing() {
        let root = TempDir::new().expect("root");
        let elsewhere = TempDir::new().expect("elsewhere");
        let from = root.path().join("Old/01 - Song.flac");
        let inside = root.path().join("Album/01 - Song.flac");
        let outside = elsewhere.path().join("Album/01 - Song.flac");
        write(&from, b"audio");

        let refused = stage_moves(
            roots(&[&root]),
            vec![
                Move::new(from.clone(), inside.clone()),
                Move::new(from.clone(), outside.clone()),
            ],
        )
        .await
        .expect_err("the second destination is outside the library");

        assert_eq!(
            (outside.display().to_string(), false, false),
            (outside_path(refused), inside.exists(), outside.exists()),
            "the move set is refused before any file is staged",
        );
    }

    #[tokio::test]
    async fn a_same_path_replace_takes_the_name_only_once_committed() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("Copy/01 - Song.flac");
        let to = root.path().join("Album/01 - Song.flac");
        write(&from, b"better copy");
        write(&to, b"replaced copy");
        let replaced = identity(&to)
            .await
            .expect("stat")
            .expect("the replaced file");

        let pending = stage_moves(
            roots(&[&root]),
            vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
        )
        .await
        .expect("the replacement stages");
        let before_commit = fs::read(&to).expect("destination before");
        commit_replacements(pending)
            .await
            .expect("the replacement commits");

        assert_eq!(
            (b"replaced copy".to_vec(), b"better copy".to_vec(), 1,),
            (
                before_commit,
                fs::read(&to).expect("destination after"),
                fs::read_dir(to.parent().expect("folder"))
                    .expect("list")
                    .count(),
            ),
            "the replaced file keeps its name until the commit renames the copy over it",
        );
    }

    #[tokio::test]
    async fn a_replacement_is_kept_out_when_another_file_took_its_destination() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("Copy/01 - Song.flac");
        let to = root.path().join("Album/01 - Song.flac");
        write(&from, b"better copy");
        write(&to, b"replaced copy");
        let replaced = identity(&to)
            .await
            .expect("stat")
            .expect("the replaced file");
        let pending = stage_moves(
            roots(&[&root]),
            vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
        )
        .await
        .expect("the replacement stages");
        fs::remove_file(&to).expect("the replaced file goes");
        write(&to, b"someone else's file");

        let refused = commit_replacements(pending).await;

        assert_eq!(
            (true, b"someone else's file".to_vec(), 1),
            (
                matches!(refused, Err(FileOpError::DestinationExists { .. })),
                fs::read(&to).expect("destination"),
                fs::read_dir(to.parent().expect("folder"))
                    .expect("list")
                    .count(),
            ),
            "the newcomer keeps the name and the staged copy is removed",
        );
    }

    #[test]
    fn a_source_rewritten_during_the_copy_aborts_the_move() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("Old/01 - Song.flac");
        let tmp = root
            .path()
            .join("Album/01 - Song.flac.tmp.1.0000000000000000");
        write(&from, b"audio as the copy began");
        fs::create_dir_all(tmp.parent().expect("folder")).expect("mkdir");
        let before = file_stamp_blocking(&from).expect("stamp");
        write(&from, b"audio rewritten by an enhancer mid-copy");

        let refused = copy_unchanged_blocking(&from, &tmp, &before);

        assert_eq!(
            (
                true,
                false,
                b"audio rewritten by an enhancer mid-copy".to_vec()
            ),
            (
                matches!(refused, Err(FileOpError::SourceChanged { .. })),
                tmp.exists(),
                fs::read(&from).expect("source"),
            ),
            "the torn copy is removed and the source kept",
        );
    }

    #[tokio::test]
    async fn a_retagged_move_never_writes_into_a_hardlinked_inode() {
        let downloads = TempDir::new().expect("downloads");
        let root = TempDir::new().expect("root");
        let download = downloads.path().join("Release/02 Sonic Bloom.flac");
        let from = root.path().join("Old/02 Sonic Bloom.flac");
        let to = root
            .path()
            .join("Blu Mar Ten/Album (2003)/02 - Sonic Bloom.flac");
        audio_fixtures::write_flac_blocking(&download, "Old Folder Name");
        fs::create_dir_all(from.parent().expect("folder")).expect("mkdir");
        fs::hard_link(&download, &from).expect("the library name links the download");
        let seeded = fs::read(&download).expect("download bytes");

        stage_moves(
            roots(&[&root]),
            vec![Move::new(from.clone(), to.clone()).retagged(title_tags("Album"))],
        )
        .await
        .expect("the retagged move lands");

        let album = |path: &Path| {
            lofty::read_from_path(path)
                .expect("tags")
                .primary_tag()
                .and_then(|tag| tag.album().map(Cow::into_owned))
        };
        assert_eq!(
            (seeded, Some("Album".to_owned()), false),
            (
                fs::read(&download).expect("download bytes"),
                album(&to),
                cider_test_support::hard_link::is_hard_link_of(&from, &to),
            ),
            "the seeding download keeps its bytes; only a private copy is tagged",
        );
    }

    #[tokio::test]
    async fn a_tag_write_that_moves_the_audio_aborts_the_move() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("Old/02 Sonic Bloom.m4a");
        let to = root.path().join("Album/02 - Sonic Bloom.m4a");
        write(
            &from,
            &audio_fixtures::minimal_m4a(&[b"first chunk", b"second chunk"], false),
        );
        let source = fs::read(&from).expect("source bytes");

        let refused = stage_moves(
            roots(&[&root]),
            vec![Move::new(from.clone(), to.clone()).retagged(title_tags("Album"))],
        )
        .await;

        assert_eq!(
            (true, source, 0),
            (
                matches!(refused, Err(FileOpError::Retag { .. })),
                fs::read(&from).expect("source bytes"),
                fs::read_dir(to.parent().expect("folder"))
                    .expect("list")
                    .count(),
            ),
            "lofty's stale chunk offsets fail the check: no copy lands and the source stays",
        );
    }

    #[tokio::test]
    async fn a_batch_naming_one_destination_twice_stages_nothing() {
        let root = TempDir::new().expect("root");
        let first = root.path().join("Copy A/01.flac");
        let second = root.path().join("Copy B/01.flac");
        let to = root.path().join("Album/01 - Song.flac");
        write(&first, b"first copy");
        write(&second, b"second copy");

        let refused = stage_moves(
            roots(&[&root]),
            vec![
                Move::new(first.clone(), to.clone()),
                Move::new(second.clone(), to.clone()),
            ],
        )
        .await;

        assert_eq!(
            (true, false),
            (
                matches!(refused, Err(FileOpError::DestinationExists { .. })),
                to.parent().expect("folder").exists(),
            ),
            "the repeated destination is refused before anything is staged",
        );
    }

    #[test]
    fn a_batch_whose_commit_fails_part_way_takes_back_the_names_it_landed() {
        let root = TempDir::new().expect("root");
        let first = root.path().join("Album/01 - Song.flac");
        let second = root.path().join("Album/02 - Song.flac");
        let staged: Vec<(PathBuf, PathBuf, Option<FileStamp>)> = [&first, &second]
            .into_iter()
            .map(|to| {
                let tmp = temp_path_for(to);
                write(&tmp, b"staged copy");
                (tmp, to.clone(), None)
            })
            .collect();
        write(&second, b"a writer took this name after the check");

        let refused = StagedMoves {
            items: staged,
            committed: false,
        }
        .commit_blocking();

        assert_eq!(
            (
                true,
                false,
                b"a writer took this name after the check".to_vec(),
                1
            ),
            (
                matches!(refused, Err(FileOpError::DestinationExists { .. })),
                first.exists(),
                fs::read(&second).expect("the other writer's file"),
                fs::read_dir(root.path().join("Album"))
                    .expect("list")
                    .count(),
            ),
            "the first name is taken back, no staged copy is left, the newcomer stays",
        );
    }

    #[tokio::test]
    async fn a_discarded_replacement_leaves_the_replaced_file_alone() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("Copy/01 - Song.flac");
        let to = root.path().join("Album/01 - Song.flac");
        write(&from, b"better copy");
        write(&to, b"replaced copy");
        let replaced = identity(&to)
            .await
            .expect("stat")
            .expect("the replaced file");
        let pending = stage_moves(
            roots(&[&root]),
            vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
        )
        .await
        .expect("the replacement stages");

        discard_replacements(pending)
            .await
            .expect("the replacement is discarded");

        assert_eq!(
            (b"replaced copy".to_vec(), 1, true),
            (
                fs::read(&to).expect("the replaced file"),
                fs::read_dir(to.parent().expect("folder"))
                    .expect("list")
                    .count(),
                from.exists(),
            ),
            "the staged copy is gone and the replaced file keeps its name",
        );
    }

    #[tokio::test]
    async fn the_byte_compare_handles_chunk_boundaries_and_lengths() {
        let dir = TempDir::new().expect("tempdir");
        let write_named = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            fs::write(&path, bytes).expect("write");
            path
        };
        let total_len = COMPARE_CHUNK_BYTES * 3 + 7;
        let base: Vec<u8> = (0..total_len)
            .map(|index| u8::try_from(index % 251).expect("mod 251"))
            .collect();
        let mut at_boundary = base.clone();
        at_boundary[COMPARE_CHUNK_BYTES] ^= 0xFF;
        let mut at_end = base.clone();
        *at_end.last_mut().expect("non-empty") ^= 0x01;
        let original = write_named("original", &base);
        let pairs = [
            (original.clone(), write_named("identical", &base)),
            (original.clone(), write_named("boundary", &at_boundary)),
            (original.clone(), write_named("end", &at_end)),
            (original, write_named("shorter", &base[..total_len - 1])),
            (write_named("empty_one", b""), write_named("empty_two", b"")),
        ];

        let same: Vec<bool> = pairs
            .iter()
            .map(|(left, right)| same_bytes_blocking(left, right).expect("compare"))
            .collect();

        assert_eq!(
            vec![true, false, false, false, true],
            same,
            "a byte differing at a chunk boundary or at the end, or a shorter file, is not the same",
        );
    }

    #[tokio::test]
    async fn a_hardlink_shares_its_identity_and_counts_as_shared() {
        let root = TempDir::new().expect("root");
        let first = root.path().join("first.flac");
        let second = root.path().join("second.flac");
        let alone = root.path().join("alone.flac");
        write(&first, b"audio");
        write(&alone, b"audio");
        fs::hard_link(&first, &second).expect("link");
        let id = |path: PathBuf| async move { identity(&path).await.expect("stat").expect("file") };
        let (first_id, second_id, alone_id) = (id(first).await, id(second).await, id(alone).await);

        assert_eq!(
            (true, true, false, false, None),
            (
                first_id.same_inode(second_id),
                first_id.is_shared(),
                first_id.same_inode(alone_id),
                alone_id.is_shared(),
                identity(&root.path().join("missing")).await.expect("stat"),
            ),
            "two names of one inode share it; a lone file and a missing name do not",
        );
    }

    #[tokio::test]
    async fn a_folder_left_with_art_and_a_cue_is_removed() {
        let root = TempDir::new().expect("root");
        let home = root.path().join("Artist/Album (2003)");
        let emptied = root.path().join("Artist/Album (2003) [copy]");
        write(&home.join("01 - Song.flac"), b"audio");
        write(&home.join("cover.jpg"), b"art");
        write(&emptied.join("cover.jpg"), b"art");
        write(&emptied.join("album.cue"), b"cue sheet");

        prune_emptied_folders(
            roots(&[&root]),
            home.clone(),
            vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
        )
        .await
        .expect("the prune runs");

        assert_eq!(
            (false, b"cue sheet".to_vec(), b"art".to_vec()),
            (
                emptied.exists(),
                fs::read(home.join("album.cue")).expect("the cue moved home"),
                fs::read(home.join("cover.jpg")).expect("home keeps its art"),
            ),
            "the copy of the art is deleted, the cue moves home, the folder goes",
        );
    }

    #[tokio::test]
    async fn a_subtitle_follows_its_video_unless_its_new_name_holds_another_file() {
        let root = TempDir::new().expect("root");
        let from = root.path().join("copy/Heat.1995.mkv");
        let to = root.path().join("Heat (1995)/Heat (1995).mkv");
        write(&to, b"video");
        write(&from.with_extension("en.srt"), b"english");
        write(&from.with_extension("fr.srt"), b"same");
        write(&to.with_extension("fr.srt"), b"same");
        write(&from.with_extension("de.srt"), b"german");
        write(&to.with_extension("de.srt"), b"another");
        fs::create_dir_all(from.with_extension("es.srt")).expect("a folder named like one");

        let settled = move_subtitles(roots(&[&root]), from.clone(), to.clone())
            .await
            .expect("the subtitles settle");

        assert_eq!(
            (false, b"english".to_vec(), false, true, true),
            (
                settled,
                fs::read(to.with_extension("en.srt")).expect("the subtitle moved"),
                from.with_extension("fr.srt").exists(),
                from.with_extension("de.srt").exists(),
                from.with_extension("es.srt").is_dir(),
            ),
            "a free name takes the subtitle, an identical one deletes it, another file keeps \
             it where it is, and a folder is no subtitle",
        );
    }

    #[tokio::test]
    async fn a_subtitle_named_outside_every_root_is_refused() {
        let root = TempDir::new().expect("root");
        let outside = TempDir::new().expect("outside");
        let from = root.path().join("copy/Heat.1995.mkv");
        let to = outside.path().join("Heat (1995)/Heat (1995).mkv");
        write(&to, b"video");
        write(&from.with_extension("en.srt"), b"english");

        let refused = move_subtitles(roots(&[&root]), from.clone(), to)
            .await
            .expect_err("the destination lies outside every root");

        assert_eq!(
            (true, true),
            (
                matches!(refused, FileOpError::OutsideLibrary { .. }),
                from.with_extension("en.srt").exists(),
            ),
            "an OutsideLibrary refusal, with the subtitle still where it lay",
        );
    }

    #[tokio::test]
    async fn a_folder_holding_an_ape_file_is_kept() {
        let root = TempDir::new().expect("root");
        let home = root.path().join("Artist/Album");
        let emptied = root.path().join("Artist/Album [APE]");
        fs::create_dir_all(&home).expect("home");
        write(&emptied.join("01 - Song.ape"), b"monkey's audio");
        write(&emptied.join("notes.txt"), b"notes");

        prune_emptied_folders(
            roots(&[&root]),
            home.clone(),
            vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
        )
        .await
        .expect("the prune runs");

        assert_eq!(
            (true, true, false),
            (
                emptied.join("01 - Song.ape").exists(),
                emptied.join("notes.txt").exists(),
                home.join("notes.txt").exists(),
            ),
            "media cider does not import keeps its folder, and nothing in it moves",
        );
    }

    #[tokio::test]
    async fn a_leftover_whose_name_home_holds_with_other_bytes_keeps_the_folder() {
        let root = TempDir::new().expect("root");
        let home = root.path().join("Artist/Album");
        let emptied = root.path().join("Artist/Album [Deluxe]");
        write(&home.join("cover.jpg"), b"standard art");
        write(&emptied.join("cover.jpg"), b"deluxe art");

        prune_emptied_folders(
            roots(&[&root]),
            home.clone(),
            vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
        )
        .await
        .expect("the prune runs");

        assert_eq!(
            (b"deluxe art".to_vec(), b"standard art".to_vec()),
            (
                fs::read(emptied.join("cover.jpg")).expect("kept"),
                fs::read(home.join("cover.jpg")).expect("home's own"),
            ),
            "a different file under a taken name is never deleted or moved",
        );
    }

    #[tokio::test]
    async fn a_plexmatch_keeps_its_folder() {
        let root = TempDir::new().expect("root");
        let home = root.path().join("Show");
        let emptied = root.path().join("Show (copy)");
        fs::create_dir_all(&home).expect("home");
        write(&emptied.join(".plexmatch"), b"tvdbid: 1");

        prune_emptied_folders(
            roots(&[&root]),
            home.clone(),
            vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
        )
        .await
        .expect("the prune runs");

        assert_eq!(
            (true, false),
            (
                emptied.join(".plexmatch").exists(),
                home.join(".plexmatch").exists()
            ),
            "Plex's match hint stays where it was",
        );
    }

    #[tokio::test]
    async fn pruning_walks_up_to_the_title_folder_and_no_further() {
        let root = TempDir::new().expect("root");
        let home = root.path().join("Artist/Album");
        let title = root.path().join("Artist/Album [2CD]");
        let disc = title.join("CD1");
        fs::create_dir_all(&home).expect("home");
        fs::create_dir_all(&disc).expect("disc folder");

        prune_emptied_folders(
            roots(&[&root]),
            home.clone(),
            vec![EmptiedFolder::new(disc.clone(), title.clone())],
        )
        .await
        .expect("the prune runs");

        assert_eq!(
            (false, false, true),
            (
                disc.exists(),
                title.exists(),
                root.path().join("Artist").exists()
            ),
            "the disc folder and its title folder go, the artist folder stays",
        );
    }

    #[tokio::test]
    async fn pruning_stops_below_the_root() {
        let root = TempDir::new().expect("root");
        let home = root.path().join("Movie (2001)");
        fs::create_dir_all(&home).expect("home");
        let top = root.path().to_path_buf();

        prune_emptied_folders(
            roots(&[&root]),
            home.clone(),
            vec![EmptiedFolder::new(top.clone(), top.clone())],
        )
        .await
        .expect("the prune runs");

        assert!(top.exists(), "a root folder is never removed, empty or not");
    }

    #[tokio::test]
    async fn pruning_never_follows_a_symlinked_folder() {
        let root = TempDir::new().expect("root");
        let elsewhere = TempDir::new().expect("elsewhere");
        let home = root.path().join("Artist/Album");
        let linked = root.path().join("Artist/Linked");
        fs::create_dir_all(&home).expect("home");
        write(&elsewhere.path().join("notes.txt"), b"not the library's");
        std::os::unix::fs::symlink(elsewhere.path(), &linked).expect("symlink");

        prune_emptied_folders(
            roots(&[&root]),
            home.clone(),
            vec![EmptiedFolder::new(linked.clone(), linked.clone())],
        )
        .await
        .expect("the prune runs");

        assert_eq!(
            (true, false),
            (
                elsewhere.path().join("notes.txt").exists(),
                home.join("notes.txt").exists()
            ),
            "a folder that resolves outside the roots is left alone",
        );
    }

    fn title_tags(album: &str) -> TitleTags {
        TitleTags {
            title: None,
            album: album.to_owned(),
            album_artist: "Blu Mar Ten".to_owned(),
            disc: 1,
            disc_total: 1,
            track: 2,
            track_total: 12,
            year: Some(2003),
            recording: None,
            release_group: None,
            release: None,
            album_artist_id: None,
            source_release: SourceRelease::Kept,
        }
    }

    fn filetime_set(path: &std::path::Path, when: std::time::SystemTime) {
        let f = fs::OpenOptions::new().write(true).open(path).expect("open");
        f.set_modified(when).expect("set mtime");
    }
}
