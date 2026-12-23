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

use crate::music::payload;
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
        .and_then(|_rewritten| payload::verify_audio_blocking(src, dst_tmp))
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
mod test;
