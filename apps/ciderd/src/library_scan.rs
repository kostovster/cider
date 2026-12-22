//! First-run library-scan background engine.
//!
//! Runs as a single-flight, resumable, rate-limit-aware background job driven by the singleton `scan_run`
//! row.

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{self, AtomicI64};
use std::time::Duration;

use async_trait::async_trait;
use cider_api::folder::{FolderAccess, FolderJudge};
use cider_api::{
    EventHub, MissingSetting, RootWalk, ScanDeferral, ScanProgressPayload, ScanRootView,
};
use cider_core::{MediaType, RootFolder};
use cider_import::fs::FileOpError;
use cider_metadata::MetadataError;
use cider_storage::repo::{
    ReviewStatus, ScanEnd, ScanPhase, ScanProgress, ScanReviewItem, ScanRun,
};
use cider_storage::{RootFolderStats, Storage, StorageError};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Match units one scan tick processes before yielding. Bounds the per-tick
/// provider load so a long scan drains fairly, shares the MusicBrainz 1 req/s
/// bucket with interactive search, and survives a restart mid-run.
pub const SCAN_MAX_UNITS_PER_TICK: usize = 10;

// Consecutive deferrals of one unit before the run fails. Each retry re-runs the unit's
// provider calls, so a timing-out provider stretches the ceiling to minutes; a wedged
// provider still ends as a FAILED run, never a `running` scan that never moves.
const MAX_CONSECUTIVE_DEFERRALS: usize = 30;

// Log one deferral line on entry and every Nth retry after it, instead of one per 2s tick.
const DEFERRAL_LOG_EVERY: usize = 10;

// A probe re-walks the root's whole directory tree, so probing one per drain tick is ~40x the I/O for a wait that only an operator supplying the setting can end.
const POLL: Duration = Duration::from_secs(2);

// Yield between ticks that still have units to drain — short enough that the walk is not the bottleneck, long enough to leave the runtime to others.
const DRAIN_YIELD: Duration = Duration::from_millis(50);

// Long enough for any provider error worth reading, short enough that the value is safe everywhere it lands: a status-view field the UI renders inline, a log field, and the persisted `scan_run.error`.
const DEFERRAL_REASON_MAX_CHARS: usize = 200;

const MOVIE_PROVIDER: &str = "movie";

const SERIES_PROVIDER: &str = "series";

const MUSIC_PROVIDER: &str = "music";

/// One match unit the walk enumerated: the unit `key` (movie file
/// / series directory / album directory) plus the leaf files to be adopted
/// under it, every path UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanUnit {
    /// The media type of the root folder this unit came from.
    pub media_type: MediaType,
    /// The match-unit key — also the `scan_review_item.path` if unmatched.
    pub key: String,
    /// The importable leaf files under the unit, in path order.
    pub files: Vec<String>,
}

impl ScanUnit {
    /// The unit as its key names it, read from no disk: a movie unit's one
    /// file is its key, a folder unit holds no file.
    pub fn named(key: String, media: MediaType) -> Self {
        let files = match media {
            MediaType::Movies => vec![key.clone()],
            MediaType::Tv | MediaType::Music => Vec::new(),
        };
        Self {
            media_type: media,
            key,
            files,
        }
    }

    pub fn key_path(&self) -> &Path {
        Path::new(&self.key)
    }

    pub fn file_paths(&self) -> Vec<PathBuf> {
        self.files.iter().map(PathBuf::from).collect()
    }
}

/// Which bucket a processed match unit fell into — the run-counter split the
/// engine folds into `scan_run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitVerdict {
    /// Confident match, adopted in place.
    Confident,
    /// Ambiguous / below-threshold — enqueued on the review queue.
    NeedsReview,
    /// No candidate cleared the review floor — enqueued as a no-match row.
    NoMatch,
    /// Not a verdict: the metadata provider did not answer for this unit, so it
    /// was left untouched — no review row, no counter, cursor not advanced past
    /// it, and a later tick retries it. Systemic failures (storage) still fail
    /// the whole run, and so does a provider error that retrying cannot clear (a
    /// revoked key). How much of the tick the deferral stops depends on the
    /// [`Deferral`].
    Deferred(Deferral),
}

/// Why a match unit was left undecided — and therefore whether the wait can time
/// out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deferral {
    /// A **configured** provider failed to answer. Transient and per-unit, so the
    /// unit is retried — but bounded: [`MAX_CONSECUTIVE_DEFERRALS`] consecutive
    /// retries of the same unit fail the run rather than leaving a `running`
    /// scan whose counters never move. The tick stops at it, because the very
    /// next unit is likely to hit the same failing provider.
    Unanswered(Unanswered),
    /// No metadata provider is configured for this media type at all. The
    /// unit is retried and the wait is **unbounded**: nothing is going to time
    /// out, so failing the run after a fixed number of retries would only punish
    /// an operator who has not finished the setup wizard.
    ///
    /// Because the condition is per **media type**, not per unit, the whole root
    /// is blocked and the walk steps over it to the next root instead of stopping
    /// the tick.
    Unconfigured(String),
}

/// A configured metadata provider that did not answer: its reason names the
/// provider and its error, at most [`DEFERRAL_REASON_MAX_CHARS`] characters
/// and a truncation mark, with no control character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered(String);

impl Unanswered {
    /// The `media` provider's `err` when a retry could clear it, else `err`
    /// back.
    pub fn of(media: MediaType, err: MetadataError) -> Result<Self, MetadataError> {
        if !err.is_retryable() {
            return Err(err);
        }
        let provider = match media {
            MediaType::Movies => MOVIE_PROVIDER,
            MediaType::Tv => SERIES_PROVIDER,
            MediaType::Music => MUSIC_PROVIDER,
        };
        // Neutralized and bounded once, here, because the same text feeds the live status, the engine's WARN and the persisted run error.
        let clean = crate::acquire::shared::sanitize_release_title(&format!(
            "{provider} metadata provider: {err}"
        ))
        .into_owned();
        let mut bounded: String = clean.chars().take(DEFERRAL_REASON_MAX_CHARS).collect();
        if bounded.len() < clean.len() {
            bounded.push('…');
        }
        Ok(Self(bounded))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The per-unit pipeline the engine drives: everything that touches the metadata
/// providers and the adoption entry points lives behind this seam.
#[async_trait]
pub trait ScanPipeline: Send + Sync {
    /// `true` when the unit's entity
    /// already resolves by provider id AND its leaf files are present by
    /// `*_files.by_path` — an already-adopted unit the tick skips without a
    /// provider search.
    ///
    /// # Errors
    /// [`ScanError::Storage`] on a persistence failure.
    async fn is_adopted(&self, unit: &ScanUnit) -> Result<bool, ScanError>;

    /// Process one not-yet-completed unit. A mid-flight failure leaves every recorded file seeded:
    /// a scan never makes media already on disk wanted and never monitors an
    /// aired, fileless item.
    ///
    /// # Errors
    /// [`ScanError::Storage`] on a persistence failure.
    async fn process(&self, unit: &ScanUnit, now: i64) -> Result<UnitVerdict, ScanError>;

    /// Resolve pending review row `id` as skipped when its folder is gone or
    /// holds no importable file under a mounted root folder, or the library
    /// records every file of it; `true` when this call resolved it.
    ///
    /// # Errors
    /// [`ScanError`] on a persistence or blocking-pool failure.
    async fn settle_review(&self, id: i64) -> Result<bool, ScanError>;

    /// Scan-grain side effects, run ONCE when the
    /// walk completes: one Plex refresh per media type and the post-loop music
    /// album events — never per file.
    async fn finalize(&self);
}

// An adopted or skipped row is the operator's decision and stays terminal.
fn is_reclassifiable(row: &ScanReviewItem) -> bool {
    row.state == ReviewStatus::Pending
}

// A resume key compares in the walk's own order, [`PathBuf`]'s by path component, and the empty path, which sorts before every key, resumes a root at its first unit.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanCursor {
    root_folder_id: Option<i64>,
    after: PathBuf,
    // Roots the walk went past before it had seen every unit: each is owed its units, or passed over while its folder is closed.
    pending: Vec<PendingRoot>,
    finished: Vec<i64>,
}

// Without it the walk could only express a single frontier, so continuing past an unconfigured root would either strand it (anchor advances over it) or re-walk everything behind the anchor every tick (anchor pinned to it).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingRoot {
    root_folder_id: i64,
    after: PathBuf,
    // Held here rather than derived from the probes a tick happened to make, so the status is the same on a tick that skipped the probe (they run at the idle cadence) or ended early on its unit budget, and survives a restart.
    #[serde(default)]
    hold: Option<Hold>,
}

// What stops the walk of a root it has not seen through; the root is probed again at the idle cadence.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Hold {
    Setting(String),
    Folder(ClosedFolder),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClosedFolder {
    NotFound,
    NoAccess,
}

impl ClosedFolder {
    fn progress(self, root: &RootFolder) -> ScanRootView {
        ScanRootView {
            path: root.path.clone(),
            media_type: root.media_type.into(),
            walk: match self {
                Self::NotFound => RootWalk::NotFound,
                Self::NoAccess => RootWalk::NoAccess,
            },
            done: 0,
            total: Some(0),
        }
    }
}

#[derive(Debug, Clone)]
struct WalkAnchor {
    idx: usize,
    after: PathBuf,
}

#[derive(Debug, Clone, Copy)]
struct WalkStep {
    root_folder_id: i64,
    // Whether this root sits at or after the anchor's, so moving the anchor onto it carries the walk forward instead of dragging it back over roots that are already drained.
    ahead_of_anchor: bool,
}

impl ScanCursor {
    fn of_run(run: &ScanRun) -> Self {
        run.cursor.as_deref().map_or_else(Self::default, |raw| {
            serde_json::from_str(raw).unwrap_or_else(|err| {
                tracing::warn!(
                    error = %err,
                    "[scan] unreadable resume cursor; restarting the walk (the resume guard keeps it idempotent)"
                );
                Self::default()
            })
        })
    }

    // The anchor follows any root at or after it, so draining a stepped-over root never leaves the anchor pointing back at units the next tick would re-walk for nothing.
    fn advance(&mut self, step: WalkStep, key: &Path) {
        if let Some(entry) = self.pending_mut(step.root_folder_id) {
            key.clone_into(&mut entry.after);
            entry.hold = None;
        }
        if step.ahead_of_anchor {
            self.root_folder_id = Some(step.root_folder_id);
            key.clone_into(&mut self.after);
        }
    }

    // Step over `step`'s root, resuming it after `after`, so later roots keep draining while this one is retried in place.
    fn step_over(&mut self, step: WalkStep, after: &Path, hold: Hold) {
        match self.pending_mut(step.root_folder_id) {
            Some(entry) => entry.hold = Some(hold),
            None => self.pending.push(PendingRoot {
                root_folder_id: step.root_folder_id,
                after: after.to_path_buf(),
                hold: Some(hold),
            }),
        }
    }

    // The units of a root that is there again are owed like any other's.
    fn folder_opened(&mut self, root_id: i64) {
        if let Some(entry) = self.pending_mut(root_id)
            && matches!(entry.hold, Some(Hold::Folder(_)))
        {
            entry.hold = None;
        }
    }

    fn pending(&self, root_id: i64) -> Option<&PendingRoot> {
        self.pending
            .iter()
            .find(|entry| entry.root_folder_id == root_id)
    }

    fn pending_mut(&mut self, root_id: i64) -> Option<&mut PendingRoot> {
        self.pending
            .iter_mut()
            .find(|entry| entry.root_folder_id == root_id)
    }

    fn passed_over(&self, root_id: i64) -> Option<ClosedFolder> {
        match self.pending(root_id)?.hold {
            Some(Hold::Folder(closed)) => Some(closed),
            Some(Hold::Setting(_)) | None => None,
        }
    }

    // A root passed over owes the run nothing while its folder is closed.
    fn owes_units(&self) -> bool {
        self.pending
            .iter()
            .any(|entry| !matches!(entry.hold, Some(Hold::Folder(_))))
    }

    fn first_finish(&mut self, root_id: i64) -> bool {
        let first = !self.finished.contains(&root_id);
        if first {
            self.finished.push(root_id);
        }
        first
    }

    fn drained(&mut self, root_id: i64) {
        self.pending.retain(|entry| entry.root_folder_id != root_id);
    }

    fn start_after(
        &self,
        root_id: i64,
        idx: usize,
        anchor: &WalkAnchor,
        probe_waiting: bool,
    ) -> Option<PathBuf> {
        match self.pending(root_id) {
            Some(entry) if entry.hold.is_some() && !probe_waiting => None,
            Some(entry) => Some(entry.after.clone()),
            None if idx < anchor.idx => None,
            None if idx == anchor.idx => Some(anchor.after.clone()),
            None => Some(PathBuf::new()),
        }
    }

    fn settings_awaited(&self) -> impl Iterator<Item = &str> {
        self.pending.iter().filter_map(|entry| match &entry.hold {
            Some(Hold::Setting(reason)) => Some(reason.as_str()),
            Some(Hold::Folder(_)) | None => None,
        })
    }

    fn waiting_on(&self) -> Vec<&str> {
        self.settings_awaited()
            .fold(Vec::new(), |mut reasons, reason| {
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
                reasons
            })
    }

    fn waiting_roots(&self) -> usize {
        self.settings_awaited().count()
    }
}

enum RootRead {
    Page(RootPage),
    Closed(ClosedFolder),
}

struct RootPage {
    units: Vec<ScanUnit>,
    left: usize,
    total: usize,
    non_utf8: Vec<PathBuf>,
}

impl RootPage {
    fn warn_non_utf8(&self) {
        for leaf in &self.non_utf8 {
            tracing::warn!(
                file = %crate::acquire::shared::sanitize_release_title(&leaf.to_string_lossy()),
                "[scan] skipped a file whose path is not UTF-8; it is never adopted",
            );
        }
    }
}

#[must_use]
fn walk_root_page(root: &RootFolder, roots: &[RootFolder], after: &Path, cap: usize) -> RootPage {
    let media = root.media_type;
    // Re-walked every tick, never cached: the walk is
    // restart-safe and the MusicBrainz 1 req/s cap dominates its cost. Only the
    // page's units read their leaf files, so memory stays O(cap).
    let walked = collect_unit_keys(Path::new(&root.path), media, roots);
    let start = walked.keys.partition_point(|key| Path::new(key) <= after);
    let total = walked.keys.len();
    let left = total - start;
    let units = walked
        .keys
        .into_iter()
        .skip(start)
        .take(cap)
        .map(|key| build_unit(key, media, roots))
        .collect();
    RootPage {
        units,
        left,
        total,
        non_utf8: walked.non_utf8,
    }
}

struct UnitKeys {
    keys: Vec<String>,
    non_utf8: Vec<PathBuf>,
}

fn collect_unit_keys(root: &Path, media: MediaType, roots: &[RootFolder]) -> UnitKeys {
    let mut skipped = Vec::new();
    let mut keys = Vec::new();
    match media {
        MediaType::Movies => {
            collect_leaves(root, media, roots, &mut keys, &mut skipped);
        }
        MediaType::Tv | MediaType::Music => {
            let depth = if matches!(media, MediaType::Tv) { 1 } else { 2 };
            let mut dirs = Vec::new();
            collect_dirs_at_depth(root, depth, media, roots, &mut dirs);
            for dir in dirs {
                let mut files = Vec::new();
                collect_leaves(&dir, media, roots, &mut files, &mut skipped);
                if !files.is_empty()
                    && let Ok(dir) = dir.into_os_string().into_string()
                {
                    keys.push(dir);
                }
            }
        }
    }
    keys.sort_by(|left, right| path_order(left, right));
    UnitKeys {
        keys,
        non_utf8: skipped,
    }
}

// The walk's order: by path component, so `Artist/Album` sorts before `Artist A/Album`, which a string comparison reverses.
fn path_order(left: &str, right: &str) -> Ordering {
    Path::new(left).cmp(Path::new(right))
}

// A root nested in another root of its media is read only as itself, so no walk of a root or of a unit enters one.
fn is_root(roots: &[RootFolder], media: MediaType, dir: &Path) -> bool {
    roots
        .iter()
        .any(|root| root.media_type == media && Path::new(&root.path) == dir)
}

// Only for a key the walk has just listed: unlike `read_unit`, it never says that the key is gone or cannot be read.
fn build_unit(key: String, media: MediaType, roots: &[RootFolder]) -> ScanUnit {
    match media {
        MediaType::Movies => ScanUnit::named(key, media),
        MediaType::Tv | MediaType::Music => {
            let files = sorted_leaves(&key, media, roots).files;
            ScanUnit {
                media_type: media,
                key,
                files,
            }
        }
    }
}

/// What a review row's unit key holds on disk.
pub enum UnitOnDisk {
    /// Nothing is at the key.
    Gone,
    /// The key cannot be stat'd, or the folder at it cannot be listed.
    Unreadable(io::Error),
    /// The files read where a folder or an entry under the key could not be
    /// read, or a file under it has a name that is not UTF-8.
    Partial(ScanUnit),
    /// The unit read whole; its files are empty when it holds no importable
    /// file.
    Present(ScanUnit),
}

/// The `media` unit at `key` as it is on disk, the key stat'd through a
/// symbolic link, less the files of a `media` root of `roots` nested in it.
pub fn read_unit(key: String, media: MediaType, roots: &[RootFolder]) -> UnitOnDisk {
    let found = match std::fs::metadata(&key) {
        Ok(found) => found,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return UnitOnDisk::Gone,
        Err(err) => return UnitOnDisk::Unreadable(err),
    };
    let mut files = Vec::new();
    let listing = match media {
        MediaType::Movies => {
            if found.is_file() {
                match importable_leaf(Path::new(&key), media) {
                    Ok(true) => {
                        files.push(key.clone());
                        Listing::Whole
                    }
                    Ok(false) => Listing::Whole,
                    Err(err) => Listing::Unlisted(err),
                }
            } else {
                Listing::Whole
            }
        }
        MediaType::Tv | MediaType::Music => {
            if found.is_dir() {
                let leaves = sorted_leaves(&key, media, roots);
                files = leaves.files;
                leaves.listing
            } else {
                Listing::Whole
            }
        }
    };
    let unit = ScanUnit {
        media_type: media,
        key,
        files,
    };
    match listing {
        Listing::Unlisted(err) => UnitOnDisk::Unreadable(err),
        Listing::Partial => UnitOnDisk::Partial(unit),
        Listing::Whole => UnitOnDisk::Present(unit),
    }
}

/// The `media` unit at `path` as it is on disk, the path stat'd through a
/// symbolic link, less the files of a `media` root of `roots` nested in it.
///
/// # Errors
/// [`FileOpError::Task`] when the read did not run to completion.
pub async fn read_unit_on_pool(
    path: &str,
    media: MediaType,
    roots: Vec<RootFolder>,
) -> Result<UnitOnDisk, FileOpError> {
    let key = path.to_owned();
    cider_import::fs::blocking(Path::new(path), move || Ok(read_unit(key, media, &roots))).await
}

// The importable check reads a file it cannot stat as not importable, so a failed stat is asked for again to tell the two apart.
fn importable_leaf(path: &Path, media: MediaType) -> io::Result<bool> {
    if cider_import::is_importable_leaf_blocking(path, media) {
        Ok(true)
    } else {
        std::fs::symlink_metadata(path).map(|_| false)
    }
}

enum Listing {
    Whole,
    Partial,
    Unlisted(io::Error),
}

struct Leaves {
    files: Vec<String>,
    listing: Listing,
}

fn sorted_leaves(key: &str, media: MediaType, roots: &[RootFolder]) -> Leaves {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let listing = collect_leaves(Path::new(key), media, roots, &mut files, &mut skipped);
    files.sort_by(|left, right| path_order(left, right));
    Leaves {
        files,
        listing: match listing {
            Listing::Whole if !skipped.is_empty() => Listing::Partial,
            listing => listing,
        },
    }
}

// Explicit stack — a pathologically deep directory chain must never overflow the thread stack; recursion here is a stack-exhaustion DoS that would crash-loop the daemon on restart.
fn collect_leaves(
    dir: &Path,
    media: MediaType,
    roots: &[RootFolder],
    out: &mut Vec<String>,
    skipped: &mut Vec<PathBuf>,
) -> Listing {
    let mut stack = vec![dir.to_path_buf()];
    let mut at_root = true;
    let mut listing = Listing::Whole;
    while let Some(current) = stack.pop() {
        match std::fs::read_dir(&current) {
            Ok(entries) => {
                for entry in entries {
                    let Ok(entry) = entry else {
                        listing = Listing::Partial;
                        continue;
                    };
                    let path = entry.path();
                    match entry.file_type() {
                        Ok(ft) if ft.is_dir() => {
                            if !is_root(roots, media, &path) {
                                stack.push(path);
                            }
                        }
                        Ok(ft) if ft.is_file() => match importable_leaf(&path, media) {
                            // An importable leaf whose path is not valid UTF-8 is collected into `skipped`, never into `out` — the `TEXT` path columns cannot store it losslessly.
                            Ok(true) => match path.into_os_string().into_string() {
                                Ok(path) => out.push(path),
                                Err(path) => skipped.push(PathBuf::from(path)),
                            },
                            Ok(false) => {}
                            Err(_) => listing = Listing::Partial,
                        },
                        Ok(_) => {}
                        Err(_) => listing = Listing::Partial,
                    }
                }
            }
            // The root is the stack's only entry, so the loop ends right after it.
            Err(err) if at_root => {
                tracing::warn!(dir = %current.display(), error = %err, "[scan] cannot read library directory; skipping");
                listing = Listing::Unlisted(err);
            }
            Err(_) => listing = Listing::Partial,
        }
        at_root = false;
    }
    listing
}

// Explicit stack — no recursion.
fn collect_dirs_at_depth(
    root: &Path,
    depth: usize,
    media: MediaType,
    roots: &[RootFolder],
    out: &mut Vec<PathBuf>,
) {
    let mut stack = vec![(root.to_path_buf(), depth)];
    let mut at_root = true;
    while let Some((current, remaining)) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(err) => {
                if at_root {
                    tracing::warn!(dir = %current.display(), error = %err, "[scan] cannot read library root; skipping");
                }
                at_root = false;
                continue;
            }
        };
        at_root = false;
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) && !is_root(roots, media, &path) {
                if remaining <= 1 {
                    out.push(path);
                } else {
                    stack.push((path, remaining - 1));
                }
            }
        }
    }
}

/// One scan tick's metrics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickOutcome {
    /// Match units processed this tick (≤ [`SCAN_MAX_UNITS_PER_TICK`]).
    pub units_processed: usize,
    /// Units auto-adopted this tick.
    pub confident: usize,
    /// Units this tick could not match confidently (`NeedsReview` verdicts);
    /// no-match units are counted in `no_match`.
    pub needs_review: usize,
    /// Units that matched nothing this tick.
    pub no_match: usize,
    /// Units this tick left unprocessed because a metadata provider failed to
    /// answer ([`UnitVerdict::Deferred`]): at most one per root folder waiting on
    /// a provider it has no configuration for, plus at most one for a configured
    /// provider that went silent (which stops the tick).
    pub deferred: usize,
    /// Whether more units remain (the loop should tick again).
    pub more_remaining: bool,
}

/// Failure modes of the scan engine.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// A persistence failure while driving the scan.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The blocking filesystem-walk task failed to join (panic or runtime
    /// shutdown) — the walk runs on the blocking pool, off the async runtime.
    #[error("scan walk task failed: {0}")]
    Walk(#[source] FileOpError),
    /// A stored configuration value the scan depends on is missing or not
    /// usable — a media type with no quality profile, or an egress refusal a
    /// library port the scan calls answers. Distinct from
    /// [`Self::Storage`] so operator misconfiguration never reads as corrupt
    /// data.
    #[error("{0}")]
    Config(String),
    /// One match unit was deferred [`MAX_CONSECUTIVE_DEFERRALS`] times in a row
    /// because its metadata provider never answered. The run fails rather than
    /// staying `running` with frozen counters forever.
    #[error(
        "scan unit {unit} deferred {attempts} times waiting on the metadata provider: {reason}"
    )]
    DeferralExhausted {
        /// The match-unit key that never got a verdict.
        unit: String,
        /// How many consecutive ticks it was deferred.
        attempts: usize,
        /// What it was waiting on, from the last deferral.
        reason: String,
    },
}

/// The library-scan engine — holds the long-lived handles the walk → parse →
/// match → adopt pipeline needs and drives the singleton `scan_run` row.
#[derive(Clone)]
pub struct LibraryScanEngine {
    storage: Storage,
    hub: EventHub,
    pipeline: Arc<dyn ScanPipeline>,
    deferrals: Arc<std::sync::Mutex<DeferralWatch>>,
    waiting_probe_at: Arc<AtomicI64>,
}

// Lives in the engine (not the DB): it describes this process's retry loop, and a restart legitimately starts the counts over.
#[derive(Debug, Default)]
struct DeferralWatch {
    unit: Option<String>,
    attempts: usize,
    // Held so the wait can be logged on transition rather than on a repeating sample.
    waiting: Option<String>,
    waiting_ticks: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestOfScan {
    Scanning,
    Finished,
    Waiting,
}

const fn rest_of_scan(rest_remaining: bool, waiting_roots: usize, roots: usize) -> RestOfScan {
    if rest_remaining {
        RestOfScan::Scanning
    } else if roots <= waiting_roots {
        RestOfScan::Waiting
    } else {
        RestOfScan::Finished
    }
}

// Reuses the existing `waiting_on` field rather than adding one — the operator's question is "is my whole scan stuck, or only this leg?", which is one sentence, not a new wire contract.
fn waiting_message(reasons: &[&str], rest: RestOfScan) -> String {
    let rest = match rest {
        RestOfScan::Scanning => "The other root folders are still being scanned.",
        RestOfScan::Finished => "No other root folder is left to scan.",
        RestOfScan::Waiting => "Every root folder is waiting on a missing setting.",
    };
    format!("{}. {rest}", reasons.join("; "))
}

impl LibraryScanEngine {
    /// Bind the engine to its storage, its event hub and the per-unit pipeline
    /// the composition root wires (real collaborators) or a test substitutes.
    #[must_use]
    pub fn new(storage: Storage, hub: EventHub, pipeline: Arc<dyn ScanPipeline>) -> Self {
        Self {
            storage,
            hub,
            pipeline,
            deferrals: Arc::new(std::sync::Mutex::new(DeferralWatch::default())),
            waiting_probe_at: Arc::new(AtomicI64::new(i64::MIN)),
        }
    }

    /// Process one tick: walk at most [`SCAN_MAX_UNITS_PER_TICK`] not-yet-completed
    /// match units from the durable cursor, parse → match → adopt-or-enqueue
    /// each, fold the counters into `scan_run`, and advance the cursor.
    ///
    /// The run does not reach `completed` while any root is still waiting.
    ///
    /// # Errors
    /// [`ScanError::Storage`] on a persistence failure.
    // allow-reason: scan_tick is the cohesive per-tick orchestration (resume-cursor resolution, the bounded walk -> resume-guard -> process loop, and the counter/cursor/completion commit) whose phases share the same accumulators; extracting a phase threads more state across the boundary than it removes.
    #[allow(clippy::too_many_lines)]
    pub async fn scan_tick(&self, now: i64) -> Result<TickOutcome, ScanError> {
        let run = self.storage.scan_run().get().await?;
        let mut outcome = TickOutcome::default();
        if run.state != ScanPhase::Running {
            // Idle / terminal: nothing is waiting on a provider, so the live
            // deferral state must not keep reporting a wait that ended.
            self.clear_deferral();
            return Ok(outcome);
        }

        let roots = self.storage.root_folders().list().await?;
        let stats = self.storage.root_folders().stats().await?;
        let held = |root: &RootFolder| stats.get(&root.id).copied().unwrap_or_default();
        let cursor = ScanCursor::of_run(&run);
        // Apply the saved resume key ONLY to the root the cursor actually names.
        // If that root no longer resolves (deleted between ticks), fall back to a
        // full walk from the first root's first unit rather than carrying the
        // key onto an unrelated root — otherwise that root's units sorting
        // before it would be silently skipped, never scanned or reviewed. The
        // re-walk is safe: the resume guard skips already-completed units without
        // a provider search.
        let resume_idx = cursor
            .root_folder_id
            .and_then(|id| roots.iter().position(|root| root.id == id));
        let anchor = WalkAnchor {
            idx: resume_idx.unwrap_or(0),
            after: resume_idx.map_or_else(PathBuf::new, |_root_idx| cursor.after.clone()),
        };

        let mut position = cursor;
        // A root deleted between ticks takes its stepped-over resume point and its
        // finished mark with it; nothing would ever visit it again to drop them,
        // and a root added later may be given its id.
        position
            .pending
            .retain(|entry| roots.iter().any(|root| root.id == entry.root_folder_id));
        position
            .finished
            .retain(|finished| roots.iter().any(|root| root.id == *finished));
        let probe_waiting = self.waiting_probe_due(now);
        let mut confident = 0usize;
        let mut needs_review = 0usize;
        let mut no_match = 0usize;
        let mut deferred = 0usize;
        let mut unanswered = 0usize;
        let mut exhausted: Option<ScanError> = None;
        let mut processed = 0usize;
        let mut examined = 0usize;
        let mut more_remaining = false;
        let mut rest_remaining = false;
        let mut current_root: Option<String> = None;
        let mut current_unit: Option<String> = None;
        let mut progress = self.previous_roots(run.started_at, &roots);

        'roots: for (idx, root) in roots.iter().enumerate() {
            let Some(after) = position.start_after(root.id, idx, &anchor, probe_waiting) else {
                // A restart forgets the progress of the roots this tick skips, so
                // it is read again from the cursor once.
                if progress[idx].total.is_none() {
                    progress[idx] = skipped_root_progress(
                        self.hub.folders(),
                        &position,
                        root,
                        held(root),
                        &roots,
                    )
                    .await?;
                }
                continue;
            };
            let step = WalkStep {
                root_folder_id: root.id,
                ahead_of_anchor: anchor.idx <= idx,
            };
            current_root = Some(root.path.clone());
            let budget = SCAN_MAX_UNITS_PER_TICK - examined;
            let page = match read_root(
                self.hub.folders(),
                root,
                held(root),
                &roots,
                after.clone(),
                budget,
            )
            .await?
            {
                RootRead::Page(page) => {
                    position.folder_opened(root.id);
                    page
                }
                // The run saw every unit of the root before its folder closed.
                RootRead::Closed(_) if position.finished.contains(&root.id) => {
                    progress[idx].walk = RootWalk::Finished;
                    progress[idx].total.get_or_insert(0);
                    continue;
                }
                RootRead::Closed(closed) => {
                    if position.passed_over(root.id) != Some(closed) {
                        tracing::warn!(
                            root = root.path.as_str(),
                            reason = ?closed,
                            "[scan] a library root is closed to cider; the scan goes on without it",
                        );
                    }
                    progress[idx] = closed.progress(root);
                    position.step_over(step, &after, Hold::Folder(closed));
                    continue;
                }
            };
            let walked_before = page.total - page.left;
            let mut advanced = 0usize;
            let shown = &mut progress[idx];
            shown.total = Some(page.total);
            shown.done = walked_before;
            shown.walk = RootWalk::Scanning;
            // Each unit paired with the key its root resumes after while the unit
            // is still owed: the walk's start, then the unit before it.
            let resume_points =
                std::iter::once(after.as_path()).chain(page.units.iter().map(ScanUnit::key_path));
            for (before, unit) in resume_points.zip(&page.units) {
                examined += 1;
                let key = unit.key.as_str();
                let review_row = self.storage.scan_review_items().by_path(key).await?;
                let terminal_row = review_row
                    .as_ref()
                    .is_some_and(|row| !is_reclassifiable(row));
                if terminal_row || self.pipeline.is_adopted(unit).await? {
                    if let Some(row) = review_row.as_ref().filter(|row| is_reclassifiable(row)) {
                        self.pipeline.settle_review(row.id).await?;
                    }
                    position.advance(step, unit.key_path());
                    advanced += 1;
                    continue;
                }
                match self.pipeline.process(unit, now).await? {
                    UnitVerdict::Confident => {
                        // A re-searched row whose unit is now in the library must
                        // leave the review queue with it, or the operator is left
                        // looking at a pending decision for media cider already
                        // adopted.
                        if let Some(row) = review_row {
                            let resolved = self
                                .storage
                                .scan_review_items()
                                .resolve(row.id, ReviewStatus::Adopted, now)
                                .await?;
                            if !resolved {
                                tracing::info!(
                                    review_item = row.id,
                                    unit = %crate::acquire::shared::sanitize_release_title(key),
                                    "[scan] the operator decided this review row while the scan adopted its unit; the decision stands and the adopted files stay recorded",
                                );
                            }
                        }
                        confident += 1;
                        self.note_verdict(key);
                    }
                    UnitVerdict::NeedsReview => {
                        needs_review += 1;
                        self.note_verdict(key);
                    }
                    UnitVerdict::NoMatch => {
                        no_match += 1;
                        self.note_verdict(key);
                    }
                    // Every deferral leaves `position` at the unit so it is
                    // retried, and un-counts the `examined` bump above — the unit
                    // was looked at, not seen through. `more_remaining` keeps the
                    // run out of the completed arm even when this is the last
                    // unit of the last root.
                    UnitVerdict::Deferred(Deferral::Unanswered(reason)) => {
                        examined -= 1;
                        // Held, not propagated: the units decided earlier this
                        // tick already wrote their rows, so their counters and
                        // the cursor must commit before the run fails.
                        exhausted = self.note_unanswered(key, reason.as_str()).err();
                        deferred += 1;
                        unanswered += 1;
                        more_remaining = true;
                        rest_remaining = true;
                        progress[idx].done = walked_before + advanced;
                        progress[idx].walk = RootWalk::Waiting { waiting_for: None };
                        break 'roots;
                    }
                    // Nothing about this root can change until an operator
                    // supplies the missing setting, so the walk steps over it and
                    // keeps draining the roots whose providers ARE wired.
                    // One probe per waiting leg per idle interval is all it takes
                    // to notice the setting arriving mid-run.
                    UnitVerdict::Deferred(Deferral::Unconfigured(reason)) => {
                        examined -= 1;
                        position.step_over(step, before, Hold::Setting(reason));
                        deferred += 1;
                        progress[idx].done = walked_before + advanced;
                        progress[idx].walk = RootWalk::Waiting {
                            waiting_for: Some(MissingSetting::for_media(root.media_type)),
                        };
                        continue 'roots;
                    }
                }
                processed += 1;
                current_unit = Some(key.to_owned());
                position.advance(step, unit.key_path());
                advanced += 1;
            }
            progress[idx].done = walked_before + advanced;
            // The cap bounded this root's page short of its end — units remain.
            if page.units.len() < page.left {
                more_remaining = true;
                rest_remaining = true;
                break 'roots;
            }
            progress[idx].walk = RootWalk::Finished;
            if position.first_finish(root.id) {
                page.warn_non_utf8();
            }
            position.drained(root.id);
        }

        self.hub.set_scan_roots(run.started_at, progress);
        // A stepped-over root still owes units whether or not this tick probed
        // it, so the run cannot reach the completed arm while one is recorded.
        if position.owes_units() {
            more_remaining = true;
        }
        if probe_waiting {
            self.mark_waiting_probe(now);
        }
        if unanswered == 0 {
            // The watched unit did not defer this tick: it vanished from the
            // walk, was resume-guard-skipped, or the run moved past it. A wedged
            // unit always ends its tick WITH a deferral, so this cannot reset the
            // cap out from under one.
            self.clear_unanswered();
        }
        let waiting_on = position.waiting_on();
        // A tick that is failing the run ends the wait with it — there is
        // nothing left to resume from. Any other tick reports every root the
        // walk has stepped over, whether or not this one probed them.
        let waiting = if exhausted.is_some() || waiting_on.is_empty() {
            self.clear_unconfigured();
            ScanDeferral::default()
        } else {
            self.note_unconfigured(waiting_message(
                &waiting_on,
                rest_of_scan(rest_remaining, position.waiting_roots(), roots.len()),
            ))
        };
        if unanswered == 0 {
            // A wired provider that went silent takes the status slot when both
            // waits are live: it is the one that can still fail the run, and
            // `note_unanswered` has already published it.
            self.hub.set_scan_deferral(waiting);
        }
        self.storage
            .scan_run()
            .add_progress(
                ScanProgress {
                    total_seen: i64::try_from(examined).unwrap_or(i64::MAX),
                    confident: i64::try_from(confident).unwrap_or(i64::MAX),
                    needs_review: i64::try_from(needs_review).unwrap_or(i64::MAX),
                    no_match: i64::try_from(no_match).unwrap_or(i64::MAX),
                },
                now,
            )
            .await?;
        let cursor_json = serde_json::to_string(&position).map_err(StorageError::from)?;
        self.storage
            .scan_run()
            .save_cursor(&cursor_json, now)
            .await?;
        if let Some(err) = exhausted {
            return Err(err);
        }

        outcome.units_processed = processed;
        outcome.confident = confident;
        outcome.needs_review = needs_review;
        outcome.no_match = no_match;
        outcome.deferred = deferred;
        outcome.more_remaining = more_remaining;

        if !more_remaining {
            self.clear_deferral();
            self.pipeline.finalize().await;
            self.storage
                .scan_run()
                .finish(ScanEnd::Completed, now, None)
                .await?;
        }

        // Push a live progress frame at the tick boundary, reading the
        // just-updated row so the frame mirrors the REST status exactly.
        self.publish_tick_frame(current_root, current_unit).await;
        Ok(outcome)
    }

    // Resets when a different unit defers (the previous one got past whatever stalled it).
    fn note_unanswered(&self, unit: &str, reason: &str) -> Result<(), ScanError> {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if watch.unit.as_deref() != Some(unit) {
            watch.unit = Some(unit.to_owned());
            watch.attempts = 0;
        }
        watch.attempts += 1;
        let attempts = watch.attempts;
        drop(watch);

        self.hub.set_scan_deferral(ScanDeferral {
            deferred: i64::try_from(attempts).unwrap_or(i64::MAX),
            waiting_on: Some(reason.to_owned()),
        });
        if attempts == 1 || attempts.is_multiple_of(DEFERRAL_LOG_EVERY) {
            tracing::warn!(
                unit = %crate::acquire::shared::sanitize_release_title(unit),
                attempts,
                reason,
                "[scan] unit deferred; the metadata provider did not answer",
            );
        }
        if MAX_CONSECUTIVE_DEFERRALS <= attempts {
            self.clear_unanswered_wait();
            return Err(ScanError::DeferralExhausted {
                unit: crate::acquire::shared::sanitize_release_title(unit).into_owned(),
                attempts,
                reason: reason.to_owned(),
            });
        }
        Ok(())
    }

    // Logged on **transition** only, never once per Nth tick: an unconfigured wait does not clear on its own, so a sampled line would repeat until the operator acted.
    fn note_unconfigured(&self, message: String) -> ScanDeferral {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entered = watch.waiting.as_deref() != Some(message.as_str());
        if entered {
            watch.waiting = Some(message.clone());
            watch.waiting_ticks = 0;
        }
        watch.waiting_ticks += 1;
        let ticks = watch.waiting_ticks;
        drop(watch);

        if entered {
            tracing::warn!(
                waiting_on = %message,
                "[scan] waiting on metadata settings that are not configured",
            );
        }
        ScanDeferral {
            deferred: i64::try_from(ticks).unwrap_or(i64::MAX),
            waiting_on: Some(message),
        }
    }

    // One probe re-walks the root's whole tree, and nothing it can find changes until an operator supplies the setting.
    fn waiting_probe_due(&self, now: i64) -> bool {
        let elapsed = now.saturating_sub(self.waiting_probe_at.load(atomic::Ordering::Acquire));
        i64::try_from(POLL.as_secs()).unwrap_or(i64::MAX) <= elapsed
    }

    fn mark_waiting_probe(&self, now: i64) {
        self.waiting_probe_at.store(now, atomic::Ordering::Release);
    }

    // Another unit's verdict says nothing about the one still owed an answer, and clearing on it would reset the cap every time unrelated work landed — a wedged unit could then defer forever in bounded-looking bursts.
    fn note_verdict(&self, unit: &str) {
        let watched = match self.deferrals.lock() {
            Ok(guard) => guard.unit.as_deref() == Some(unit),
            Err(poisoned) => poisoned.into_inner().unit.as_deref() == Some(unit),
        };
        if watched {
            self.clear_unanswered_wait();
        }
    }

    fn clear_deferral(&self) {
        self.clear_unconfigured();
        self.clear_unanswered();
        self.hub.set_scan_deferral(ScanDeferral::default());
    }

    // Deliberately not [`Self::clear_deferral`]: the wait on a missing setting belongs to another root and is not this unit's to end, and tearing it down here would make the status leave and re-enter it every tick.
    fn clear_unanswered_wait(&self) {
        self.clear_unanswered();
        self.hub.set_scan_deferral(ScanDeferral::default());
    }

    fn clear_unanswered(&self) {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        watch.unit = None;
        watch.attempts = 0;
    }

    fn clear_unconfigured(&self) {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let was_waiting = watch.waiting.take().is_some();
        watch.waiting_ticks = 0;
        drop(watch);

        if was_waiting {
            tracing::info!("[scan] no longer waiting on unconfigured metadata settings");
        }
    }

    fn previous_roots(&self, started_at: Option<i64>, roots: &[RootFolder]) -> Vec<ScanRootView> {
        let kept = self.hub.scan_roots(started_at);
        roots
            .iter()
            .map(|root| {
                kept.iter()
                    .find(|shown| shown.path == root.path)
                    .cloned()
                    .unwrap_or_else(|| ScanRootView {
                        path: root.path.clone(),
                        media_type: root.media_type.into(),
                        walk: RootWalk::Queued,
                        done: 0,
                        total: None,
                    })
            })
            .collect()
    }

    // The roots' progress lives in the process; the ones a finished run passed over are read back from its cursor, so its result names them after a restart too.
    async fn recall_passed_over(&self) -> Result<(), ScanError> {
        let run = self.storage.scan_run().get().await?;
        if run.state == ScanPhase::Running {
            return Ok(());
        }
        let position = ScanCursor::of_run(&run);
        let passed_over = self
            .storage
            .root_folders()
            .list()
            .await?
            .iter()
            .filter_map(|root| Some(position.passed_over(root.id)?.progress(root)))
            .collect();
        self.hub.set_scan_roots(run.started_at, passed_over);
        Ok(())
    }

    // Not cached in the hub — a late joiner reads scan status over REST — so a send with no subscribers is a harmless no-op, and a failed status read simply skips this frame (the next tick re-emits).
    async fn publish_tick_frame(&self, current_root: Option<String>, current_unit: Option<String>) {
        if let Ok(run) = self.storage.scan_run().get().await {
            let deferral = self.hub.scan_deferral();
            self.hub.publish_scan_progress(ScanProgressPayload {
                state: run.state.as_str().to_owned(),
                total_seen: run.total_seen,
                confident: run.confident,
                needs_review: run.needs_review,
                no_match: run.no_match,
                current_root,
                current_unit,
                deferred: deferral.deferred,
                waiting_on: deferral.waiting_on,
                roots: self.hub.scan_roots(run.started_at),
            });
        }
    }
}

// The progress of a root this tick skips. The cursor alone says what the run did with it: held at its resume key, or behind the anchor and so finished. The disk only gives the counts.
async fn skipped_root_progress(
    judge: &FolderJudge,
    cursor: &ScanCursor,
    root: &RootFolder,
    held: RootFolderStats,
    roots: &[RootFolder],
) -> Result<ScanRootView, ScanError> {
    if let Some(closed) = cursor.passed_over(root.id) {
        return Ok(closed.progress(root));
    }
    let waiting = cursor.pending(root.id);
    let resume = waiting.map(|entry| entry.after.clone()).unwrap_or_default();
    let (left, total) = match read_root(judge, root, held, roots, resume, 0).await? {
        RootRead::Page(page) => (page.left, page.total),
        RootRead::Closed(_) => (0, 0),
    };
    let (walk, done) = if waiting.is_some() {
        (
            RootWalk::Waiting {
                waiting_for: Some(MissingSetting::for_media(root.media_type)),
            },
            total - left,
        )
    } else {
        (RootWalk::Finished, total)
    };
    Ok(ScanRootView {
        path: root.path.clone(),
        media_type: root.media_type.into(),
        walk,
        done,
        total: Some(total),
    })
}

// Page one root's match units on the blocking pool: the walk is `std::fs`, which must never run on the async runtime (blocking discipline).
// A root cider may only read is walked.
async fn read_root(
    judge: &FolderJudge,
    root: &RootFolder,
    held: RootFolderStats,
    roots: &[RootFolder],
    after: PathBuf,
    cap: usize,
) -> Result<RootRead, ScanError> {
    let judge = judge.clone();
    let walked = root.clone();
    let roots = roots.to_vec();
    cider_import::fs::blocking(Path::new(&root.path), move || {
        Ok(
            match judge.judge(Path::new(&walked.path), 0 < held.file_bytes) {
                FolderAccess::Missing => RootRead::Closed(ClosedFolder::NotFound),
                FolderAccess::Closed => RootRead::Closed(ClosedFolder::NoAccess),
                FolderAccess::Ready | FolderAccess::ReadOnly => {
                    RootRead::Page(walk_root_page(&walked, &roots, &after, cap))
                }
            },
        )
    })
    .await
    .map_err(ScanError::Walk)
}

/// Drive the scan to completion, one [`LibraryScanEngine::scan_tick`] at a time.
/// It idles until a scan is started.
pub async fn run_library_scan_loop(engine: Arc<LibraryScanEngine>) {
    if let Err(err) = engine.recall_passed_over().await {
        tracing::warn!(error = %err, "[scan] cannot read which root folders the last run passed over");
    }
    loop {
        let run_state = match engine.storage.scan_run().get().await {
            Ok(run) => run.state,
            Err(err) => {
                tracing::warn!(error = %err, "[scan] status read failed; retrying");
                tokio::time::sleep(POLL).await;
                continue;
            }
        };
        if run_state != ScanPhase::Running {
            tokio::time::sleep(POLL).await;
            continue;
        }
        match engine.scan_tick(Timestamp::now().as_second()).await {
            // A tick that deferred and decided nothing is waiting on a provider:
            // back off at the idle cadence instead of the drain cadence so the
            // retry does not hammer a provider that is already failing. A tick
            // that decided units keeps the drain cadence even with a root waiting
            // — the roots that ARE configured must drain at full speed.
            Ok(outcome) if 0 < outcome.deferred && outcome.units_processed == 0 => {
                tokio::time::sleep(POLL).await;
            }
            Ok(outcome) if outcome.more_remaining => tokio::time::sleep(DRAIN_YIELD).await,
            Ok(_) => tokio::time::sleep(POLL).await,
            Err(err) => {
                // Any tick failure ends the run, including one raised while a
                // deferral streak was live — the wait is over either way.
                engine.clear_deferral();
                tracing::error!(error = %err, "[scan] tick failed; marking the run failed");
                let _ = engine
                    .storage
                    .scan_run()
                    .finish(
                        ScanEnd::Failed,
                        Timestamp::now().as_second(),
                        Some(&err.to_string()),
                    )
                    .await;
                tokio::time::sleep(POLL).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use jiff::Timestamp;
    use std::collections::HashSet;
    use std::fs;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::slice;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use cider_core::{MediaType, QualityTier, RootFolder};
    use cider_metadata::MetadataError;
    use cider_storage::repo::{NewScanReviewItem, ReviewMedia, ReviewStatus, ScanEnd, ScanPhase};
    use cider_storage::test_util::{Placement, TestStorage, new_movie, storage};
    use cider_storage::{NewMovieFile, NewRootFolder, Storage};
    use cider_test_support::{FakeFailure, as_plain_user};
    use tempfile::TempDir;

    use cider_api::{EventHub, LibraryMediaView, MissingSetting, RootWalk, ScanRootView};

    use super::{
        DEFERRAL_REASON_MAX_CHARS, Deferral, LibraryScanEngine, MAX_CONSECUTIVE_DEFERRALS, POLL,
        RootPage, SCAN_MAX_UNITS_PER_TICK, ScanError, ScanPipeline, ScanUnit, TickOutcome,
        Unanswered, UnitVerdict, build_unit, walk_root_page,
    };

    const RUN_START: i64 = 1_000;
    const DEFERRAL_REASON: &str = "series metadata provider: metadata provider rate limited";
    const UNCONFIGURED_REASON: &str = "the movie library is unconfigured: no TMDB API key is set";

    #[derive(Default)]
    struct FakePipeline {
        processed: AtomicUsize,
        finalized: AtomicUsize,
        verdict_needs_review: bool,
        defer_first: AtomicUsize,
        // When non-zero, the fake defers only the third staged movie unit (`Film 02`) and decides the ones before it.
        defer_last: AtomicUsize,
        defer_unconfigured: bool,
        unconfigured_media: Mutex<HashSet<MediaType>>,
        processed_keys: Mutex<Vec<String>>,
        processed_files: Mutex<Vec<String>>,
        adopted_keys: Mutex<HashSet<String>>,
    }

    impl FakePipeline {
        fn unconfigured(media: &[MediaType]) -> Self {
            Self {
                unconfigured_media: Mutex::new(media.iter().copied().collect()),
                ..Self::default()
            }
        }

        fn configure(&self, media: MediaType) {
            self.unconfigured_media.lock().expect("lock").remove(&media);
        }

        fn deferral_kind(&self) -> Deferral {
            if self.defer_unconfigured {
                Deferral::Unconfigured(UNCONFIGURED_REASON.to_owned())
            } else {
                Deferral::Unanswered(
                    Unanswered::of(MediaType::Tv, MetadataError::RateLimited)
                        .expect("a rate limit goes unanswered"),
                )
            }
        }
    }

    fn unconfigured_reason(media: MediaType) -> String {
        format!("the {media} library is unconfigured: no key is set")
    }

    #[async_trait]
    impl ScanPipeline for FakePipeline {
        async fn is_adopted(&self, unit: &ScanUnit) -> Result<bool, ScanError> {
            Ok(self.adopted_keys.lock().expect("lock").contains(&unit.key))
        }

        async fn process(&self, unit: &ScanUnit, _now: i64) -> Result<UnitVerdict, ScanError> {
            self.processed.fetch_add(1, Ordering::SeqCst);
            self.processed_keys
                .lock()
                .expect("lock")
                .push(unit.key.clone());
            self.processed_files
                .lock()
                .expect("lock")
                .extend(unit.files.iter().cloned());
            if self
                .unconfigured_media
                .lock()
                .expect("lock")
                .contains(&unit.media_type)
            {
                return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                    unconfigured_reason(unit.media_type),
                )));
            }
            if 0 < self.defer_first.load(Ordering::SeqCst) {
                self.defer_first.fetch_sub(1, Ordering::SeqCst);
                return Ok(UnitVerdict::Deferred(self.deferral_kind()));
            }
            if 0 < self.defer_last.load(Ordering::SeqCst) && unit.key.contains("Film 02") {
                return Ok(UnitVerdict::Deferred(self.deferral_kind()));
            }
            if self.verdict_needs_review {
                Ok(UnitVerdict::NeedsReview)
            } else {
                Ok(UnitVerdict::NoMatch)
            }
        }

        async fn settle_review(&self, _id: i64) -> Result<bool, ScanError> {
            Ok(false)
        }

        async fn finalize(&self) {
            self.finalized.fetch_add(1, Ordering::SeqCst);
        }
    }

    async fn engine() -> (LibraryScanEngine, TempDir) {
        let (engine, dir, _pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        (engine, dir)
    }

    async fn engine_with(
        pipeline: Arc<FakePipeline>,
    ) -> (LibraryScanEngine, TempDir, Arc<FakePipeline>) {
        let (engine, dir, pipeline, _hub) = engine_and_hub(pipeline).await;
        (engine, dir, pipeline)
    }

    async fn engine_and_hub(
        pipeline: Arc<FakePipeline>,
    ) -> (LibraryScanEngine, TempDir, Arc<FakePipeline>, EventHub) {
        let TestStorage { storage, dir } = storage().await;
        let seam: Arc<dyn ScanPipeline> = pipeline.clone();
        let hub = EventHub::new();
        (
            LibraryScanEngine::new(storage, hub.clone(), seam),
            dir,
            pipeline,
            hub,
        )
    }

    async fn add_root(storage: &Storage, path: &Path, media: MediaType) {
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: path.to_string_lossy().into_owned(),
                media_type: media,
                created_at: Timestamp::now(),
            })
            .await
            .expect("root folder");
    }

    async fn start_scan(storage: &Storage) {
        assert!(
            storage
                .scan_run()
                .try_start(RUN_START)
                .await
                .expect("start"),
            "a scan starts",
        );
    }

    async fn end_scan(storage: &Storage) {
        storage
            .scan_run()
            .finish(ScanEnd::Completed, 1_500, None)
            .await
            .expect("end the scan");
    }

    // Every unit under `root`, in one page.
    fn walk(root: &Path, media: MediaType) -> RootPage {
        let root = RootFolder {
            id: 1,
            path: root.to_string_lossy().into_owned(),
            media_type: media,
            created_at: Timestamp::now(),
            copies_accepted_at: None,
        };
        walk_root_page(&root, slice::from_ref(&root), Path::new(""), usize::MAX)
    }

    #[test]
    fn walk_enumerates_a_movie_file_as_its_own_unit() {
        // Movie grain: the match unit key IS the movie file.
        let root = TempDir::new().expect("tempdir");
        let film = root.path().join("Film (2020)");
        fs::create_dir_all(&film).expect("mkdir");
        fs::write(film.join("Film (2020) Bluray-1080p.mkv"), b"x").expect("write");

        let result = walk(root.path(), MediaType::Movies);
        assert_eq!(1, result.units.len(), "one movie file is one match unit");
    }

    #[test]
    fn walk_groups_a_series_directory_as_one_unit() {
        // TV grain: the series directory is one unit regardless of episode count
        // (a 24-episode series is searched once, not 24 times).
        let root = TempDir::new().expect("tempdir");
        let season = root.path().join("Show (2019)").join("Season 01");
        fs::create_dir_all(&season).expect("mkdir");
        for ep in 1..=3 {
            fs::write(season.join(format!("S01E0{ep} - Title.mkv")), b"x").expect("write");
        }

        let result = walk(root.path(), MediaType::Tv);
        assert_eq!(
            1,
            result.units.len(),
            "a multi-episode series directory is one match unit"
        );
    }

    #[test]
    fn walk_collects_every_episode_file_under_the_series_unit() {
        let root = TempDir::new().expect("tempdir");
        let season = root.path().join("Show (2019)").join("Season 01");
        fs::create_dir_all(&season).expect("mkdir");
        for ep in 1..=3 {
            fs::write(season.join(format!("S01E0{ep} - Title.mkv")), b"x").expect("write");
        }

        let result = walk(root.path(), MediaType::Tv);
        let unit = result.units.first().expect("one unit");
        assert_eq!(
            3,
            unit.files.len(),
            "every leaf episode file is adopted under the series unit"
        );
    }

    #[test]
    fn walk_excludes_non_media_files_from_a_unit() {
        // The walk pre-filters leaf files the same way the import
        // path does — a companion .nfo / .txt is not an importable leaf.
        let root = TempDir::new().expect("tempdir");
        let film = root.path().join("Film (2020)");
        fs::create_dir_all(&film).expect("mkdir");
        fs::write(film.join("Film (2020) Bluray-1080p.mkv"), b"x").expect("write");
        fs::write(film.join("Film (2020).nfo"), b"x").expect("write");

        let result = walk(root.path(), MediaType::Movies);
        let files: Vec<String> = result.units.into_iter().flat_map(|u| u.files).collect();
        assert!(
            !files
                .iter()
                .any(|p| Path::new(p).extension().is_some_and(|e| e == "nfo")),
            "the walk pre-filter drops non-media companion files",
        );
    }

    #[test]
    fn walk_skips_and_counts_non_utf8_paths() {
        // A non-UTF-8 leaf name cannot be stored in the
        // TEXT path columns without a lossy-coercion UNIQUE hazard, so it is
        // skipped and counted at the walk, never adopted.
        let root = TempDir::new().expect("tempdir");
        let film = root.path().join("Film (2020)");
        fs::create_dir_all(&film).expect("mkdir");
        let mut bad = film.into_os_string();
        bad.push(std::ffi::OsStr::from_bytes(b"/\xff\xfe.mkv"));
        fs::write(PathBuf::from(&bad), b"x").expect("write non-utf8");

        let result = walk(root.path(), MediaType::Movies);
        assert_eq!(
            1,
            result.non_utf8.len(),
            "a non-UTF-8 leaf is skipped and counted, never adopted"
        );
    }

    #[tokio::test]
    async fn a_music_root_walks_and_resumes_in_path_order() {
        // By component `Artist/Album` comes before `Artist A/Album`; as strings
        // the space sorts first.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let root = TempDir::new().expect("tempdir");
        for artist in ["Artist A", "Artist"] {
            let album = root.path().join(artist).join("Album");
            fs::create_dir_all(&album).expect("mkdir");
            fs::write(album.join("01 - Track.flac"), b"x").expect("write");
        }
        let first = root.path().join("Artist").join("Album");
        let second = root.path().join("Artist A").join("Album");
        add_root(&engine.storage, root.path(), MediaType::Music).await;
        start_scan(&engine.storage).await;
        let cursor = serde_json::json!({
            "root_folder_id": root_id(&engine, MediaType::Music).await,
            "after": first,
            "pending": [],
            "finished": [],
        });
        engine
            .storage
            .scan_run()
            .save_cursor(&cursor.to_string(), 1_050)
            .await
            .expect("seed a cursor past `Artist/Album`");

        engine.scan_tick(1_100).await.expect("tick");

        let walked: Vec<PathBuf> = walk(root.path(), MediaType::Music)
            .units
            .into_iter()
            .map(|unit| PathBuf::from(unit.key))
            .collect();
        let resumed: Vec<PathBuf> = pipeline
            .processed_keys
            .lock()
            .expect("lock")
            .iter()
            .map(PathBuf::from)
            .collect();

        assert_eq!(
            (vec![first, second.clone()], vec![second]),
            (walked, resumed),
            "the walk lists `Artist/Album` first and resumes after it at `Artist A/Album`",
        );
    }

    // Paths are relative to the outer root.
    #[derive(Debug, PartialEq)]
    struct NestedScan {
        units: Vec<PathBuf>,
        files: Vec<PathBuf>,
        // The units under each root, the outer one first.
        totals: Vec<Option<usize>>,
    }

    impl NestedScan {
        fn of(units: &[&str], files: &[&str], totals: [usize; 2]) -> Self {
            Self {
                units: units.iter().map(PathBuf::from).collect(),
                files: files.iter().map(PathBuf::from).collect(),
                totals: totals.into_iter().map(Some).collect(),
            }
        }
    }

    async fn scan_nested(outer: MediaType, inner: (MediaType, &str), files: &[&str]) -> NestedScan {
        let (engine, _db, pipeline, hub) = engine_and_hub(Arc::new(FakePipeline::default())).await;
        let root = TempDir::new().expect("tempdir");
        for file in files {
            let file = root.path().join(file);
            fs::create_dir_all(file.parent().expect("the file's folder")).expect("mkdir");
            fs::write(file, b"x").expect("write");
        }
        let (inner_media, inner_path) = inner;
        add_root(&engine.storage, root.path(), outer).await;
        add_root(&engine.storage, &root.path().join(inner_path), inner_media).await;
        start_scan(&engine.storage).await;

        engine.scan_tick(1_100).await.expect("tick");

        let relative = |paths: &Mutex<Vec<String>>| {
            paths
                .lock()
                .expect("lock")
                .iter()
                .map(|path| {
                    Path::new(path)
                        .strip_prefix(root.path())
                        .expect("a path under the outer root")
                        .to_path_buf()
                })
                .collect()
        };
        NestedScan {
            units: relative(&pipeline.processed_keys),
            files: relative(&pipeline.processed_files),
            totals: hub
                .scan_roots(Some(RUN_START))
                .iter()
                .map(|root| root.total)
                .collect(),
        }
    }

    #[tokio::test]
    async fn a_root_nested_in_a_root_of_its_media_is_walked_only_as_itself() {
        let tv = [
            "Show/Season 01/S01E01.mkv",
            "anime/Naruto/Season 01/S01E01.mkv",
        ];
        let music = [
            "Artist/Album/01.flac",
            "classical/Bach/Mass in B minor/01.flac",
        ];
        let movies = ["Film (2020)/Film.mkv", "kids/Toy (1995)/Toy.mkv"];

        assert_eq!(
            [
                NestedScan::of(&["Show", "anime/Naruto"], &tv, [1, 1]),
                NestedScan::of(
                    &["Artist/Album", "classical/Bach/Mass in B minor"],
                    &music,
                    [1, 1]
                ),
                NestedScan::of(&movies, &movies, [1, 1]),
            ],
            [
                scan_nested(MediaType::Tv, (MediaType::Tv, "anime"), &tv).await,
                scan_nested(MediaType::Music, (MediaType::Music, "classical"), &music).await,
                scan_nested(MediaType::Movies, (MediaType::Movies, "kids"), &movies).await,
            ],
            "the outer root's walk steps over the inner root, whose own walk reads it",
        );
    }

    #[tokio::test]
    async fn a_unit_leaves_out_the_files_of_a_root_nested_in_its_folder() {
        let files = [
            "Kids/Season 01/S01E01.mkv",
            "Kids/Cartoons/Bluey/Season 01/S01E01.mkv",
        ];

        let scan = scan_nested(MediaType::Tv, (MediaType::Tv, "Kids/Cartoons"), &files).await;

        assert_eq!(
            NestedScan::of(&["Kids", "Kids/Cartoons/Bluey"], &files, [1, 1]),
            scan,
            "each file is handed over once, with the unit of its own root",
        );
    }

    #[tokio::test]
    async fn a_root_nested_in_a_root_of_another_media_is_walked_by_both() {
        let files = ["Films/Film (2020)/Film.mkv"];

        let scan = scan_nested(MediaType::Tv, (MediaType::Movies, "Films"), &files).await;

        assert_eq!(
            NestedScan::of(
                &["Films", "Films/Film (2020)/Film.mkv"],
                &[files[0], files[0]],
                [1, 1],
            ),
            scan,
            "only a root of the same media is stepped over",
        );
    }

    #[test]
    fn an_unanswered_reason_is_bounded() {
        let err = FakeFailure::Unreachable("A".repeat(9_000)).error();

        let unanswered =
            Unanswered::of(MediaType::Tv, err).expect("an unreachable provider goes unanswered");

        let reason = unanswered.as_str();
        assert!(
            reason.chars().count() <= DEFERRAL_REASON_MAX_CHARS + 1,
            "the reason is bounded (+1 for the truncation mark), got {} chars",
            reason.chars().count(),
        );
    }

    #[test]
    fn a_unit_lists_its_files_in_path_order() {
        let root = TempDir::new().expect("tempdir");
        let album = root.path().join("Artist").join("Album");
        for disc in ["CD1 Bonus", "CD1"] {
            fs::create_dir_all(album.join(disc)).expect("mkdir");
            fs::write(album.join(disc).join("01.flac"), b"x").expect("write");
        }

        let unit = build_unit(album.to_string_lossy().into_owned(), MediaType::Music, &[]);

        assert_eq!(
            vec![
                album.join("CD1").join("01.flac"),
                album.join("CD1 Bonus").join("01.flac")
            ],
            unit.file_paths(),
            "`CD1/01.flac` comes before `CD1 Bonus/01.flac`, by path component",
        );
    }

    #[test]
    fn walk_survives_a_deep_directory_chain() {
        // The walk is iterative (explicit stack), so
        // a pathologically deep directory chain is traversed without one stack
        // frame per level — a recursive walk risks a stack-overflow abort that
        // would leave the run 'running' and crash-loop the daemon on restart.
        // Build as deep a chain as the platform's path limit allows and assert
        // the walk returns rather than aborting the thread.
        let root = TempDir::new().expect("tempdir");
        let mut deep = root.path().to_path_buf();
        let mut depth = 0;
        while depth < 3_000 {
            let next = deep.join("a");
            if fs::create_dir(&next).is_err() {
                break;
            }
            deep = next;
            depth += 1;
        }
        assert!(
            depth > 100,
            "expected a genuinely deep chain, built {depth}"
        );
        // May fail if the leaf path exceeds the path limit; the walk-returns
        // assertion below is the point, not that this specific leaf is found.
        let _ = fs::write(deep.join("Film (2020) Bluray-1080p.mkv"), b"x");

        let result = walk(root.path(), MediaType::Movies);
        assert!(
            result.units.len() <= 1,
            "the iterative walk completes over a deep chain without overflowing"
        );
    }

    #[test]
    fn per_tick_cap_matches_the_episode_sync_idiom() {
        assert_eq!(10, SCAN_MAX_UNITS_PER_TICK);
    }

    #[tokio::test]
    async fn start_refuses_a_second_concurrent_scan() {
        let (engine, _dir) = engine().await;
        start_scan(&engine.storage).await;
        let second = engine.storage.scan_run().try_start(2_000).await;
        assert!(
            !second.expect("second start"),
            "a second start while running is refused",
        );
    }

    #[tokio::test]
    async fn a_tick_leaves_an_ended_scan_alone_and_a_fresh_one_may_start() {
        let (engine, _dir) = engine().await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 1);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        end_scan(&engine.storage).await;

        let tick = engine.scan_tick(1_600).await.expect("tick");

        assert_eq!(
            TickOutcome::default(),
            tick,
            "a tick after the end walks no unit"
        );
        let restarted = engine.storage.scan_run().try_start(2_000).await;
        assert!(
            restarted.expect("fresh start"),
            "an ended scan releases the single-flight guard",
        );
    }

    fn write_movie_files(root: &Path, count: usize) {
        for n in 0..count {
            let film = root.join(format!("Film {n:02}"));
            fs::create_dir_all(&film).expect("mkdir");
            fs::write(
                film.join(format!("Film {n:02} (2020) Bluray-1080p.mkv")),
                b"x",
            )
            .expect("write");
        }
    }

    #[tokio::test]
    async fn scan_tick_honors_the_per_tick_cap_at_runtime() {
        // A tick drains at most SCAN_MAX_UNITS_PER_TICK units, and
        // the durable cursor lets the next tick pick up the remainder.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), SCAN_MAX_UNITS_PER_TICK + 3);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        let first = engine.scan_tick(1_100).await.expect("first tick");
        assert_eq!(
            SCAN_MAX_UNITS_PER_TICK, first.units_processed,
            "a tick processes at most the per-tick cap"
        );
        assert!(first.more_remaining, "units remain after a capped tick");
        assert_eq!(
            SCAN_MAX_UNITS_PER_TICK,
            pipeline.processed.load(Ordering::SeqCst)
        );

        let second = engine.scan_tick(1_200).await.expect("second tick");
        assert_eq!(
            3, second.units_processed,
            "the next tick drains the remainder"
        );
        assert!(!second.more_remaining, "the walk is exhausted");
        assert_eq!(
            SCAN_MAX_UNITS_PER_TICK + 3,
            pipeline.processed.load(Ordering::SeqCst),
            "every unit is processed exactly once across ticks"
        );
    }

    #[tokio::test]
    async fn finalize_fires_once_per_scan_not_per_unit() {
        // The scan-grain side effects (Plex refresh, music events)
        // run once at completion, never per file — asserted via the fake's
        // finalize counter against a multi-unit scan that completes in one tick.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 3);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        let tick = engine.scan_tick(1_100).await.expect("tick");
        assert!(!tick.more_remaining, "three units complete in one tick");
        assert_eq!(
            3,
            pipeline.processed.load(Ordering::SeqCst),
            "one process per unit"
        );
        assert_eq!(
            1,
            pipeline.finalized.load(Ordering::SeqCst),
            "finalize runs exactly once, at scan completion"
        );
        let run = engine.storage.scan_run().get().await.expect("run");
        assert_eq!(
            ScanPhase::Completed,
            run.state,
            "an exhausted walk completes the run"
        );
    }

    #[tokio::test]
    async fn a_deferred_unit_is_left_unprocessed_and_retried_on_the_next_tick() {
        // A provider that did not answer defers its
        // unit. The tick must not count it, must not advance past it, and must
        // not let the run reach `completed` — the next tick re-processes the very
        // same unit, which then decides normally.
        let pipeline = Arc::new(FakePipeline {
            defer_first: AtomicUsize::new(1),
            ..FakePipeline::default()
        });
        let (engine, _dir, pipeline) = engine_with(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        let first = engine.scan_tick(1_100).await.expect("first tick");
        assert_eq!(
            1, first.deferred,
            "the unit whose provider went silent is deferred, not decided",
        );
        assert_eq!(
            0, first.units_processed,
            "a deferred unit is not a processed unit",
        );
        assert_eq!(
            (0, 0, 0),
            (first.confident, first.needs_review, first.no_match),
            "a deferral lands in no verdict bucket",
        );
        assert!(
            first.more_remaining,
            "the run must not reach the completed arm with a unit still owed a verdict",
        );
        let run = engine.storage.scan_run().get().await.expect("run row");
        assert_eq!(
            ScanPhase::Running,
            run.state,
            "a provider outage does not fail the whole run",
        );
        assert_eq!(0, run.total_seen, "a deferred unit is not counted as seen");

        let second = engine.scan_tick(1_200).await.expect("second tick");
        assert_eq!(0, second.deferred, "the retry answered this time");
        let keys = pipeline.processed_keys.lock().expect("lock").clone();
        assert_eq!(
            keys.first(),
            keys.get(1),
            "the next tick resumed AT the deferred unit, not past it: {keys:?}",
        );
        assert_eq!(
            2, second.units_processed,
            "both units are decided once the provider answers",
        );
    }

    #[tokio::test]
    async fn the_tick_after_an_unanswered_deferral_processes_no_units() {
        // The loop's back-off keys on this pair: a tick that deferred AND
        // decided nothing waits the idle interval instead of the drain one.
        // The retry resumes AT the wedged unit, so it cannot decide anything first.
        let pipeline = Arc::new(FakePipeline {
            defer_last: AtomicUsize::new(1),
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline) = engine_with(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 3);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        let first = engine.scan_tick(1_100).await.expect("first tick");
        assert_eq!(
            2, first.units_processed,
            "the units ahead of the wedged one are decided",
        );
        let retry = engine.scan_tick(1_200).await.expect("retry tick");

        assert_eq!(
            0, retry.units_processed,
            "the retry resumes at the wedged unit, so it decides nothing",
        );
        assert_eq!(1, retry.deferred, "and defers that unit again");
    }

    #[tokio::test]
    async fn a_deferring_unit_is_reported_on_the_live_status_surface() {
        // A scan whose provider went silent must look different from a hung
        // one. The engine mirrors the streak + what it is waiting on onto the hub
        // the status route and the `scan.progress` frame both read.
        let pipeline = Arc::new(FakePipeline {
            defer_first: AtomicUsize::new(1),
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline, hub) = engine_and_hub(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        engine.scan_tick(1_100).await.expect("deferring tick");
        let waiting = hub.scan_deferral();
        assert_eq!(1, waiting.deferred, "the first deferral is visible as one");
        assert_eq!(
            Some(DEFERRAL_REASON.to_owned()),
            waiting.waiting_on,
            "the status surface names what the unit is waiting on",
        );

        engine.scan_tick(1_200).await.expect("answering tick");
        assert_eq!(
            cider_api::ScanDeferral::default(),
            hub.scan_deferral(),
            "the wait is cleared once the unit reaches a verdict",
        );
    }

    #[tokio::test]
    async fn the_scan_progress_frame_carries_the_deferral() {
        // The ws frame is the push half of the same projection the status
        // route pulls — a panel that never polls must still see the wait.
        let pipeline = Arc::new(FakePipeline {
            defer_first: AtomicUsize::new(1),
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline, hub) = engine_and_hub(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        let mut frames = hub.subscribe();

        engine.scan_tick(1_100).await.expect("deferring tick");

        let progress = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match frames.recv().await.expect("a frame is published per tick") {
                    cider_api::ServerEvent::ScanProgress(progress) => break progress,
                    _other => {}
                }
            }
        })
        .await
        .expect("a scan.progress frame arrives within 5s");
        assert_eq!(
            1, progress.deferred,
            "the frame carries the deferral streak"
        );
        assert_eq!(
            Some(DEFERRAL_REASON.to_owned()),
            progress.waiting_on,
            "the frame names what the unit is waiting on",
        );
    }

    #[tokio::test]
    async fn the_scan_progress_frame_carries_each_root_s_progress() {
        let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 3).await;
        let roots = staged
            .engine
            .storage
            .root_folders()
            .list()
            .await
            .expect("roots");
        let mut frames = staged.hub.subscribe();

        staged.engine.scan_tick(1_100).await.expect("tick");

        let progress = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match frames.recv().await.expect("a frame is published per tick") {
                    cider_api::ServerEvent::ScanProgress(progress) => break progress,
                    _other => {}
                }
            }
        })
        .await
        .expect("a scan.progress frame arrives within 5s");
        assert_eq!(
            vec![
                ScanRootView {
                    path: roots[0].path.clone(),
                    media_type: LibraryMediaView::Movies,
                    walk: RootWalk::Waiting {
                        waiting_for: Some(MissingSetting::TmdbApiKey),
                    },
                    done: 0,
                    total: Some(2),
                },
                ScanRootView {
                    path: roots[1].path.clone(),
                    media_type: LibraryMediaView::Tv,
                    walk: RootWalk::Finished,
                    done: 3,
                    total: Some(3),
                },
            ],
            progress.roots,
            "the frame names each root's walk: the keyless movie root waiting on the TMDB \
             key, the tv root walked through",
        );
    }

    #[tokio::test]
    async fn a_root_that_is_gone_or_unmounted_is_named_and_the_others_are_scanned() {
        let (engine, _dir, pipeline, hub) = engine_and_hub(Arc::new(FakePipeline::default())).await;
        let library = TempDir::new().expect("tempdir");
        let [gone, unmounted, movies] =
            ["gone", "unmounted", "movies"].map(|name| library.path().join(name));
        fs::create_dir(&unmounted).expect("a mount point");
        write_movie_files(&movies, SCAN_MAX_UNITS_PER_TICK + 1);
        add_root(&engine.storage, &gone, MediaType::Tv).await;
        add_root(&engine.storage, &unmounted, MediaType::Movies).await;
        record_movie_file(&engine, &unmounted.join("Heat (1995).mkv")).await;
        add_root(&engine.storage, &movies, MediaType::Movies).await;
        start_scan(&engine.storage).await;

        engine.scan_tick(1_100).await.expect("first tick");
        engine.scan_tick(1_200).await.expect("second tick");

        let units = SCAN_MAX_UNITS_PER_TICK + 1;
        assert_eq!(
            (
                ScanPhase::Completed,
                units,
                vec![
                    (gone, RootWalk::NotFound, 0),
                    (unmounted, RootWalk::NotFound, 0),
                    (movies, RootWalk::Finished, units),
                ],
            ),
            (
                run_state(&engine).await,
                pipeline.processed.load(Ordering::SeqCst),
                hub.scan_roots(Some(RUN_START))
                    .into_iter()
                    .map(|root| (PathBuf::from(root.path), root.walk, root.done))
                    .collect::<Vec<_>>(),
            ),
            "a root with no folder, or an empty one the library records files in, holds up \
             no other root and is not counted as scanned",
        );
    }

    fn walks(hub: &EventHub) -> Vec<RootWalk> {
        hub.scan_roots(Some(RUN_START))
            .into_iter()
            .map(|root| root.walk)
            .collect()
    }

    // A series root that is not there, then a movies root of `movie_units`.
    async fn gone_then_movies(pipeline: FakePipeline, movie_units: usize) -> StagedScan {
        let staged = two_root_scan(pipeline, movie_units, 0).await;
        end_scan(&staged.engine.storage).await;
        let tv = root_id(&staged.engine, MediaType::Tv).await;
        let movies = root_id(&staged.engine, MediaType::Movies).await;
        for id in [tv, movies] {
            staged
                .engine
                .storage
                .root_folders()
                .delete_unused(id)
                .await
                .expect("a root no title uses");
        }
        add_root(&staged.engine.storage, staged.tv.path(), MediaType::Tv).await;
        add_root(
            &staged.engine.storage,
            staged.movies.path(),
            MediaType::Movies,
        )
        .await;
        fs::remove_dir(staged.tv.path()).expect("the series disk goes away");
        start_scan(&staged.engine.storage).await;
        staged
    }

    #[tokio::test]
    async fn a_root_passed_over_is_scanned_once_it_comes_back_while_the_run_lasts() {
        for restart in [false, true] {
            let staged =
                gone_then_movies(FakePipeline::default(), 2 * SCAN_MAX_UNITS_PER_TICK + 1).await;
            staged.engine.scan_tick(1_100).await.expect("first tick");
            let passed = walks(&staged.hub);
            write_series_dirs(staged.tv.path(), 2);
            let (engine, hub) = if restart {
                restarted(&staged.engine, Arc::clone(&staged.pipeline))
            } else {
                (staged.engine.clone(), staged.hub.clone())
            };

            for tick in 1..=3 {
                engine
                    .scan_tick(1_100 + tick * probe_interval())
                    .await
                    .expect("a later tick");
            }

            assert_eq!(
                (
                    vec![RootWalk::NotFound, RootWalk::Scanning],
                    2,
                    vec![RootWalk::Finished, RootWalk::Finished],
                    ScanPhase::Completed,
                ),
                (
                    passed,
                    probes_under(&staged.pipeline, &staged.tv),
                    walks(&hub),
                    run_state(&engine).await,
                ),
                "a disk mounted during the run is scanned by it, restart: {restart}",
            );
        }
    }

    #[tokio::test]
    async fn a_root_that_came_back_owes_its_units_while_its_provider_is_silent() {
        let staged = gone_then_movies(FakePipeline::default(), SCAN_MAX_UNITS_PER_TICK + 1).await;
        staged.engine.scan_tick(1_100).await.expect("first tick");
        write_series_dirs(staged.tv.path(), 1);
        staged.pipeline.defer_first.store(1, Ordering::SeqCst);

        let back = 1_100 + probe_interval();
        for now in back..back + 3 {
            staged.engine.scan_tick(now).await.expect("a later tick");
        }

        assert_eq!(
            (
                vec![RootWalk::Finished, RootWalk::Finished],
                2,
                ScanPhase::Completed,
            ),
            (
                walks(&staged.hub),
                probes_under(&staged.pipeline, &staged.tv),
                run_state(&staged.engine).await,
            ),
            "the one episode is asked for again, not left behind",
        );
    }

    #[tokio::test]
    async fn a_restart_reads_a_root_the_run_passed_over_as_not_found_whatever_is_there_now() {
        let staged = gone_then_movies(FakePipeline::default(), SCAN_MAX_UNITS_PER_TICK + 1).await;
        staged.engine.scan_tick(1_100).await.expect("first tick");
        let (resumed, hub) = restarted(&staged.engine, Arc::new(FakePipeline::default()));
        resumed.mark_waiting_probe(1_200);
        write_series_dirs(staged.tv.path(), 2);

        resumed.scan_tick(1_200).await.expect("post-restart tick");

        assert_eq!(vec![RootWalk::NotFound, RootWalk::Finished], walks(&hub));
    }

    #[tokio::test]
    async fn a_root_the_run_scanned_stays_finished_once_it_disappears() {
        let staged = two_root_scan(
            FakePipeline::unconfigured(&[MediaType::Tv]),
            SCAN_MAX_UNITS_PER_TICK - 1,
            1,
        )
        .await;
        staged.engine.scan_tick(1_100).await.expect("first tick");
        fs::remove_dir_all(staged.movies.path()).expect("the movies disk goes away");
        let waiting = RootWalk::Waiting {
            waiting_for: Some(MissingSetting::TmdbApiKey),
        };

        staged.engine.scan_tick(1_200).await.expect("second tick");
        let (resumed, hub) = restarted(
            &staged.engine,
            Arc::new(FakePipeline::unconfigured(&[MediaType::Tv])),
        );
        resumed.scan_tick(1_300).await.expect("post-restart tick");

        assert_eq!(
            [
                vec![RootWalk::Finished, waiting],
                vec![RootWalk::Finished, waiting],
            ],
            [walks(&staged.hub), walks(&hub)],
            "every unit of the root was seen before it went",
        );
    }

    #[tokio::test]
    async fn a_restart_after_the_run_still_names_the_roots_it_passed_over() {
        let staged = gone_then_movies(FakePipeline::default(), 1).await;
        staged.engine.scan_tick(1_100).await.expect("the one tick");
        write_series_dirs(staged.tv.path(), 1);
        let (resumed, hub) = restarted(&staged.engine, Arc::new(FakePipeline::default()));

        resumed.recall_passed_over().await.expect("the last run");

        assert_eq!(
            (
                ScanPhase::Completed,
                vec![ScanRootView {
                    path: staged.tv.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Tv,
                    walk: RootWalk::NotFound,
                    done: 0,
                    total: Some(0),
                }],
            ),
            (run_state(&resumed).await, hub.scan_roots(Some(RUN_START))),
        );
    }

    #[test]
    fn a_root_is_scanned_only_while_cider_may_list_and_enter_it() {
        let walk_of = |mode: u32| {
            as_plain_user(move || async move {
                let (engine, _dir, _pipeline, hub) =
                    engine_and_hub(Arc::new(FakePipeline::default())).await;
                let library = TempDir::new().expect("tempdir");
                write_movie_files(library.path(), 3);
                add_root(&engine.storage, library.path(), MediaType::Movies).await;
                fs::set_permissions(library.path(), fs::Permissions::from_mode(mode))
                    .expect("set the mode");
                start_scan(&engine.storage).await;
                engine.scan_tick(1_100).await.expect("tick");
                fs::set_permissions(library.path(), fs::Permissions::from_mode(0o755))
                    .expect("unlock it");
                walks(&hub)
            })
        };

        assert_eq!(
            [
                vec![RootWalk::Finished],
                vec![RootWalk::NoAccess],
                vec![RootWalk::NoAccess],
                vec![RootWalk::NoAccess],
            ],
            [0o555, 0o444, 0o311, 0o000].map(walk_of),
            "read-only, listed but not entered, entered but not listed, closed",
        );
    }

    #[test]
    fn an_unmounted_root_is_not_found_whoever_owns_its_mount_point() {
        let seen = as_plain_user(|| async {
            let (engine, _dir, _pipeline, hub) =
                engine_and_hub(Arc::new(FakePipeline::default())).await;
            let mount_point = TempDir::new().expect("a mount point");
            add_root(&engine.storage, mount_point.path(), MediaType::Movies).await;
            record_movie_file(&engine, &mount_point.path().join("Heat (1995).mkv")).await;
            fs::set_permissions(mount_point.path(), fs::Permissions::from_mode(0o555))
                .expect("another user's folder");
            start_scan(&engine.storage).await;
            engine.scan_tick(1_100).await.expect("tick");
            (run_state(&engine).await, walks(&hub))
        });

        assert_eq!((ScanPhase::Completed, vec![RootWalk::NotFound]), seen);
    }

    #[tokio::test]
    async fn a_root_waiting_for_a_setting_that_disappears_lets_the_run_end() {
        let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 1, 1).await;
        staged.engine.scan_tick(1_100).await.expect("first tick");
        fs::remove_dir_all(staged.movies.path()).expect("the movies disk goes away");

        staged
            .engine
            .scan_tick(1_100 + probe_interval())
            .await
            .expect("second tick");

        assert_eq!(
            (
                ScanPhase::Completed,
                vec![RootWalk::NotFound, RootWalk::Finished],
            ),
            (run_state(&staged.engine).await, walks(&staged.hub)),
        );
    }

    #[tokio::test]
    async fn a_vanished_unit_stops_being_reported_as_waiting() {
        // The watched unit can leave the walk without ever reaching a
        // verdict — deleted off disk between ticks. A tick that finishes with no
        // deferral at all is proof nothing is waiting, so the status clears.
        let pipeline = Arc::new(FakePipeline {
            defer_last: AtomicUsize::new(1),
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline, hub) = engine_and_hub(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        // More units than one tick's cap, so the next tick ends mid-walk: the
        // clear has to come from "this tick deferred nothing", not from the
        // run-completed path.
        write_movie_files(lib.path(), SCAN_MAX_UNITS_PER_TICK + 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        engine.scan_tick(1_100).await.expect("deferring tick");
        assert_eq!(1, hub.scan_deferral().deferred, "the wait is live");

        fs::remove_dir_all(lib.path().join("Film 02")).expect("remove wedged unit");
        engine
            .storage
            .scan_run()
            .save_cursor(
                r#"{"root_folder_id":null,"after":"","pending":[],"finished":[]}"#,
                1_150,
            )
            .await
            .expect("rewind cursor");

        let outcome = engine.scan_tick(1_200).await.expect("clean tick");

        assert!(
            outcome.more_remaining,
            "the tick must end mid-walk, or the completed path would do the clearing",
        );
        assert_eq!(
            cider_api::ScanDeferral::default(),
            hub.scan_deferral(),
            "a tick that deferred nothing reports no wait",
        );
    }

    #[tokio::test]
    async fn an_ended_scan_stops_reporting_a_deferral() {
        // The live wait ends with the run, or the status surface reports a
        // provider wait for a scan that is over. A second walk would defer again.
        let pipeline = Arc::new(FakePipeline {
            defer_first: AtomicUsize::new(2),
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline, hub) = engine_and_hub(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        engine.scan_tick(1_100).await.expect("deferring tick");
        assert_eq!(1, hub.scan_deferral().deferred, "the wait is live");

        end_scan(&engine.storage).await;
        engine.scan_tick(1_600).await.expect("tick after the end");

        assert_eq!(
            cider_api::ScanDeferral::default(),
            hub.scan_deferral(),
            "an ended scan is not waiting on anything",
        );
    }

    #[tokio::test]
    async fn a_tick_that_exhausts_its_deferrals_still_commits_what_it_decided() {
        // The units decided earlier in the tick already wrote their rows.
        // Failing the run must not throw away their counters or leave the cursor
        // pointing back at them — a resumed run would re-search settled units.
        let pipeline = Arc::new(FakePipeline {
            defer_last: AtomicUsize::new(1),
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline) = engine_with(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 3);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        // First tick decides two units and defers the third; the ticks after it
        // resume AT the deferred unit, so they only feed the streak.
        for tick in 1..MAX_CONSECUTIVE_DEFERRALS {
            engine
                .scan_tick(1_100 + i64::try_from(tick).expect("small tick"))
                .await
                .expect("a tick under the cap keeps retrying");
        }
        let decided_before = engine
            .storage
            .scan_run()
            .get()
            .await
            .expect("run row")
            .no_match;
        // Rewind the cursor so the exhausting tick walks the two settled units
        // again before reaching the wedged one — it now has progress of its own
        // to commit.
        engine
            .storage
            .scan_run()
            .save_cursor(
                r#"{"root_folder_id":null,"after":"","pending":[],"finished":[]}"#,
                1_900,
            )
            .await
            .expect("rewind cursor");

        let err = engine
            .scan_tick(2_000)
            .await
            .expect_err("the cap ends the run");

        assert!(
            matches!(err, ScanError::DeferralExhausted { .. }),
            "the cap is what ended it, got {err:?}",
        );
        let run = engine.storage.scan_run().get().await.expect("run row");
        assert_eq!(
            decided_before + 2,
            run.no_match,
            "the two units the failing tick decided kept their counters",
        );
        let cursor = run.cursor.as_deref().expect("a cursor was saved");
        assert!(
            cursor.contains("Film 01 (2020) Bluray-1080p.mkv\""),
            "the cursor advanced past the decided units: {cursor}",
        );
    }

    #[tokio::test]
    async fn a_unit_deferred_past_the_cap_fails_the_run_naming_the_unit() {
        // An outage that never clears must not leave a `running` scan with
        // frozen counters forever — past the cap the run fails, naming the unit
        // and the provider error so the failure is actionable.
        let pipeline = Arc::new(FakePipeline {
            defer_first: AtomicUsize::new(usize::MAX),
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline) = engine_with(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 1);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        let mut units = walk(lib.path(), MediaType::Movies).units;
        units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
        let stuck = units[0].key.clone();

        for tick in 1..MAX_CONSECUTIVE_DEFERRALS {
            let outcome = engine
                .scan_tick(1_100 + i64::try_from(tick).expect("small tick"))
                .await
                .expect("a tick under the cap keeps retrying");
            assert_eq!(1, outcome.deferred, "each tick defers the same unit again");
        }
        let err = engine
            .scan_tick(2_000)
            .await
            .expect_err("past the cap the run fails instead of retrying forever");

        let message = err.to_string();
        assert!(
            message.contains(&stuck) && message.contains("rate limited"),
            "the failure names the stuck unit and what it waited on: {message}",
        );
        assert!(
            matches!(err, ScanError::DeferralExhausted { attempts, .. }
                if attempts == MAX_CONSECUTIVE_DEFERRALS),
            "the cap is what ended it, got {err:?}",
        );
    }

    #[tokio::test]
    async fn an_unconfigured_provider_defers_past_the_cap_without_failing_the_run() {
        // The cap exists to end a wedged CONFIGURED provider. An operator
        // who has not supplied a key yet has nothing that could time out, so the
        // scan idles naming the missing provider instead of failing the run —
        // and the units stay decision-free, so finishing the wizard and
        // rescanning still adopts them.
        let pipeline = Arc::new(FakePipeline {
            defer_first: AtomicUsize::new(usize::MAX),
            defer_unconfigured: true,
            ..FakePipeline::default()
        });
        let (engine, _dir, _pipeline) = engine_with(pipeline).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 1);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        // The clock steps by the probe cadence: a root already stepped
        // over is re-probed at the idle interval, so a tick a fraction of a
        // second after the last one deliberately leaves it alone.
        for tick in 1..=(MAX_CONSECUTIVE_DEFERRALS + 5) {
            let outcome = engine
                .scan_tick(1_100 + probe_interval() * i64::try_from(tick).expect("small tick"))
                .await
                .expect("an unconfigured wait never exhausts the cap");
            assert_eq!(1, outcome.deferred, "each probe defers the same unit again");
        }

        let run = engine.storage.scan_run().get().await.expect("run");
        assert_eq!(
            ScanPhase::Running,
            run.state,
            "the run is still waiting, not failed",
        );
        assert_eq!(
            0,
            engine
                .storage
                .scan_review_items()
                .count_pending()
                .await
                .expect("review count"),
            "no unit was decided on a provider that was never configured",
        );
    }

    #[tokio::test]
    async fn a_root_with_no_provider_does_not_starve_a_configured_one() {
        // The movie leg has no key; the tv leg is fully wired. The tick
        // probes the unconfigured root once and carries on to the configured
        // one, whose units are decided in THIS run.
        let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;

        let tick = staged.engine.scan_tick(1_100).await.expect("tick");

        assert_eq!(
            2, tick.no_match,
            "the configured tv root's units are decided in the same run",
        );
        assert_eq!(
            1, tick.deferred,
            "the unconfigured root is probed once, not once per unit",
        );
        let run = staged
            .engine
            .storage
            .scan_run()
            .get()
            .await
            .expect("run row");
        assert_eq!(
            ScanPhase::Running,
            run.state,
            "a missing key leaves the run waiting, never failed",
        );
        assert_eq!(
            2, run.total_seen,
            "only the decided units count as seen; the waiting ones stay undecided",
        );
    }

    #[tokio::test]
    async fn a_root_waiting_on_a_missing_key_is_scanned_by_the_same_run_once_it_arrives() {
        // The run that idled on the missing key
        // is the run that scans those units once it lands, not merely the next
        // one. So a waiting root must keep the run out of the completed arm.
        let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;

        let waiting = staged.engine.scan_tick(1_100).await.expect("first tick");
        assert!(
            waiting.more_remaining,
            "a root still waiting on its provider keeps the run running",
        );
        assert_eq!(
            ScanPhase::Running,
            run_state(&staged.engine).await,
            "the run does not complete while a root has never been searched",
        );

        staged.pipeline.configure(MediaType::Movies);
        let healed = staged.engine.scan_tick(1_200).await.expect("second tick");

        assert_eq!(
            2, healed.no_match,
            "the same run picks the movie units up the moment the key lands",
        );
        assert!(!healed.more_remaining, "the walk is exhausted");
        assert_eq!(
            ScanPhase::Completed,
            run_state(&staged.engine).await,
            "the run completes only once every root has been searched",
        );
    }

    #[tokio::test]
    async fn a_restart_resumes_the_waiting_root_without_re_scanning_the_finished_one() {
        // The durable cursor carries both frontiers: the anchor the
        // configured root reached AND the resume key the waiting root stopped at.
        // Nothing in the DB records a decided unit here, so a frontier lost
        // across the restart shows up as a re-scan of the finished root.
        let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;
        staged.engine.scan_tick(1_100).await.expect("first tick");

        let resumed_pipeline = Arc::new(FakePipeline::default());
        let (resumed, _hub) = restarted(&staged.engine, Arc::clone(&resumed_pipeline));
        resumed.scan_tick(1_200).await.expect("post-restart tick");

        let keys = resumed_pipeline
            .processed_keys
            .lock()
            .expect("lock")
            .clone();
        let movies_root = staged.movies.path().to_string_lossy().into_owned();
        assert_eq!(
            2,
            keys.len(),
            "only the root that was waiting is searched again: {keys:?}",
        );
        assert!(
            keys.iter().all(|key| key.starts_with(&movies_root)),
            "the finished root resumes past its units instead of re-scanning them: {keys:?}",
        );
    }

    #[tokio::test]
    async fn the_waiting_status_reports_whether_the_rest_of_the_scan_is_moving() {
        // `waiting_on` answers the operator's actual question — is the
        // whole scan stuck on the missing key, or is the rest still working?
        // Carried on the field the status payload already has, not a new one.
        let staged = two_root_scan(
            FakePipeline::unconfigured(&[MediaType::Movies]),
            2,
            SCAN_MAX_UNITS_PER_TICK + 2,
        )
        .await;

        staged.engine.scan_tick(1_100).await.expect("first tick");
        let mid_walk = staged
            .hub
            .scan_deferral()
            .waiting_on
            .expect("a wait is reported");
        assert!(
            mid_walk.contains(&unconfigured_reason(MediaType::Movies))
                && mid_walk.contains("still being scanned"),
            "the wait names the missing provider and that the rest is moving: {mid_walk}",
        );

        staged.engine.scan_tick(1_200).await.expect("draining tick");
        let drained = staged
            .hub
            .scan_deferral()
            .waiting_on
            .expect("the wait is still on");
        assert!(
            drained.contains("No other root folder is left to scan"),
            "once the rest is done the wait says so, so the key is the only thing left: {drained}",
        );
    }

    #[tokio::test]
    async fn a_wired_provider_answering_does_not_reset_the_wait_on_a_missing_setting() {
        // The movie root waits on a missing key while the tv root's wired
        // provider goes silent for a tick and answers on the next. The unit that
        // answers ends ITS OWN streak; ending the missing-setting wait with it
        // would restart that wait's count — and re-log its transition — every
        // time an unrelated provider recovered.
        let staged = two_root_scan(
            FakePipeline {
                defer_first: AtomicUsize::new(1),
                ..FakePipeline::unconfigured(&[MediaType::Movies])
            },
            2,
            SCAN_MAX_UNITS_PER_TICK * 2,
        )
        .await;

        staged
            .engine
            .scan_tick(1_100)
            .await
            .expect("silent-provider tick");
        staged
            .engine
            .scan_tick(1_100 + probe_interval())
            .await
            .expect("answering tick");

        let waiting = staged.hub.scan_deferral();
        assert_eq!(
            2, waiting.deferred,
            "the wait on the missing key kept its count across the answered deferral",
        );
        assert!(
            waiting
                .waiting_on
                .is_some_and(|reason| reason.contains(&unconfigured_reason(MediaType::Movies))),
            "and the missing key is still what the run reports waiting on",
        );
    }

    #[tokio::test]
    async fn a_waiting_root_is_not_re_probed_on_every_drain_tick() {
        // A probe re-walks the waiting root's whole tree, and nothing it
        // can find changes until the operator supplies the setting — so it is
        // probed at the idle cadence while the configured roots keep draining at
        // the fast one. Probing per drain tick is ~40x the I/O for no news.
        let staged = two_root_scan(
            FakePipeline::unconfigured(&[MediaType::Movies]),
            2,
            SCAN_MAX_UNITS_PER_TICK * 3,
        )
        .await;

        staged.engine.scan_tick(1_100).await.expect("first tick");
        let drain = staged.engine.scan_tick(1_101).await.expect("drain tick");

        assert_eq!(
            1,
            probes_under(&staged.pipeline, &staged.movies),
            "a tick a fraction of the interval later leaves the waiting root alone",
        );
        assert_eq!(
            SCAN_MAX_UNITS_PER_TICK, drain.units_processed,
            "while the configured root drains a full page at the fast cadence",
        );
        assert!(
            staged.hub.scan_deferral().waiting_on.is_some(),
            "and the status still names the wait, which a skipped probe does not end",
        );

        staged
            .engine
            .scan_tick(1_100 + probe_interval())
            .await
            .expect("probe tick");
        assert_eq!(
            2,
            probes_under(&staged.pipeline, &staged.movies),
            "once the idle interval has passed the waiting root is probed again",
        );
    }

    #[tokio::test]
    async fn draining_a_stepped_over_root_carries_the_anchor_past_it() {
        // The anchor follows a stepped-over root that drains. Left where the
        // walk started, it would send the next tick back over units this one
        // already decided, re-examining them against the per-tick cap. Staged so
        // nothing else can move the anchor: the second root holds no units.
        let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 0).await;
        staged.engine.scan_tick(1_100).await.expect("waiting tick");

        staged.pipeline.configure(MediaType::Movies);
        staged
            .engine
            .scan_tick(1_100 + probe_interval())
            .await
            .expect("draining tick");

        let movies_root = root_id(&staged.engine, MediaType::Movies).await;
        let run = staged.engine.storage.scan_run().get().await.expect("run");
        let cursor = run.cursor.as_deref().expect("a cursor was saved");
        assert!(
            cursor.contains(&format!("\"root_folder_id\":{movies_root}"))
                && cursor.contains("Film 01 (2020) Bluray-1080p.mkv\""),
            "the anchor moved onto the drained root instead of staying before it: {cursor}",
        );
    }

    #[tokio::test]
    async fn a_root_deleted_while_waiting_drops_its_resume_point() {
        // A stepped-over resume point names a root folder the operator can
        // remove between ticks. Nothing would ever visit it again to drop the
        // entry, so a run that kept it could never reach the completed arm.
        let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;
        staged.engine.scan_tick(1_100).await.expect("waiting tick");
        let movies_root = root_id(&staged.engine, MediaType::Movies).await;

        staged
            .engine
            .storage
            .root_folders()
            .delete_unused(movies_root)
            .await
            .expect("the operator removes the waiting root");
        let outcome = staged
            .engine
            .scan_tick(1_100 + probe_interval())
            .await
            .expect("tick after the delete");

        assert!(
            !outcome.more_remaining,
            "nothing is left waiting once the root itself is gone",
        );
        assert_eq!(
            ScanPhase::Completed,
            run_state(&staged.engine).await,
            "so the run completes instead of idling on a root that no longer exists",
        );
        let run = staged.engine.storage.scan_run().get().await.expect("run");
        let cursor = run.cursor.as_deref().expect("a cursor was saved");
        assert!(
            cursor.contains("\"pending\":[]"),
            "and the resume point went with it: {cursor}",
        );
    }

    #[tokio::test]
    async fn the_waiting_status_reports_every_root_waiting_when_none_can_be_scanned() {
        // The first-run shape: no key at all, so every root waits.
        // The status must not claim the others finished — nothing was scanned.
        let staged = two_root_scan(
            FakePipeline::unconfigured(&[MediaType::Movies, MediaType::Tv]),
            2,
            2,
        )
        .await;

        let tick = staged.engine.scan_tick(1_100).await.expect("tick");

        assert_eq!(
            2, tick.deferred,
            "each waiting root is probed once per tick, and only once",
        );
        let waiting = staged
            .hub
            .scan_deferral()
            .waiting_on
            .expect("a wait is reported");
        assert!(
            waiting.contains(&unconfigured_reason(MediaType::Movies))
                && waiting.contains(&unconfigured_reason(MediaType::Tv))
                && waiting.contains("Every root folder is waiting"),
            "the wait names every missing provider and claims no progress: {waiting}",
        );
    }

    // The tempdirs are held because the run must outlive them.
    struct StagedScan {
        engine: LibraryScanEngine,
        hub: EventHub,
        pipeline: Arc<FakePipeline>,
        movies: TempDir,
        tv: TempDir,
        _db: TempDir,
    }

    async fn two_root_scan(
        pipeline: FakePipeline,
        movie_units: usize,
        series_units: usize,
    ) -> StagedScan {
        let (engine, db, pipeline, hub) = engine_and_hub(Arc::new(pipeline)).await;
        let movies = TempDir::new().expect("tempdir");
        let tv = TempDir::new().expect("tempdir");
        write_movie_files(movies.path(), movie_units);
        write_series_dirs(tv.path(), series_units);
        add_root(&engine.storage, movies.path(), MediaType::Movies).await;
        add_root(&engine.storage, tv.path(), MediaType::Tv).await;
        start_scan(&engine.storage).await;
        StagedScan {
            engine,
            hub,
            pipeline,
            movies,
            tv,
            _db: db,
        }
    }

    // A second engine over the same database with a fresh watch and hub: what a
    // restart mid-run leaves behind, the durable cursor being all that survives.
    fn restarted(
        engine: &LibraryScanEngine,
        pipeline: Arc<FakePipeline>,
    ) -> (LibraryScanEngine, EventHub) {
        let hub = EventHub::new();
        let engine = LibraryScanEngine::new(engine.storage.clone(), hub.clone(), pipeline);
        (engine, hub)
    }

    // The engine's idle cadence, in whole seconds.
    fn probe_interval() -> i64 {
        i64::try_from(POLL.as_secs()).expect("the idle interval fits an i64")
    }

    fn probes_under(pipeline: &FakePipeline, root: &TempDir) -> usize {
        let prefix = root.path().to_string_lossy().into_owned();
        pipeline
            .processed_keys
            .lock()
            .expect("lock")
            .iter()
            .filter(|key| key.starts_with(&prefix))
            .count()
    }

    async fn root_id(engine: &LibraryScanEngine, media: MediaType) -> i64 {
        engine
            .storage
            .root_folders()
            .list()
            .await
            .expect("root folders")
            .into_iter()
            .find(|root| root.media_type == media)
            .expect("a root folder of that media type")
            .id
    }

    // A movie of the movies root, holding the file at `path`.
    async fn record_movie_file(engine: &LibraryScanEngine, path: &Path) {
        let storage = &engine.storage;
        let placement = Placement {
            root_folder_id: root_id(engine, MediaType::Movies).await,
            quality_profile_id: storage
                .quality_profiles()
                .default_for(MediaType::Movies)
                .await
                .expect("profiles")
                .expect("a seeded movies profile"),
        };
        let movie = storage
            .movies()
            .create(&new_movie(949, "Heat", placement))
            .await
            .expect("movie");
        storage
            .movie_files()
            .insert(&NewMovieFile {
                movie_id: movie.id,
                path: path.to_string_lossy().into_owned(),
                size_bytes: 1,
                quality: QualityTier::Unknown,
                added_at: Timestamp::now(),
                grab_id: None,
            })
            .await
            .expect("movie file");
    }

    async fn run_state(engine: &LibraryScanEngine) -> ScanPhase {
        engine
            .storage
            .scan_run()
            .get()
            .await
            .expect("run row")
            .state
    }

    fn write_series_dirs(root: &Path, count: usize) {
        for n in 0..count {
            let season = root.join(format!("Show {n:02} (2019)")).join("Season 01");
            fs::create_dir_all(&season).expect("mkdir");
            fs::write(season.join(format!("S01E{n:02} - Title.mkv")), b"x").expect("write");
        }
    }

    #[tokio::test]
    async fn resume_guard_re_searches_a_pending_row_with_candidates() {
        // A pending row's candidates are the search's answer when the row was
        // written; every scan asks again, so a better search replaces them.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        seed_review_row(&engine, lib.path(), r#"[{"id":"tmdb:1"}]"#).await;
        start_scan(&engine.storage).await;

        engine.scan_tick(1_100).await.expect("tick");
        assert_eq!(
            2,
            pipeline.processed.load(Ordering::SeqCst),
            "the pending unit with candidates is searched again alongside the fresh one"
        );
    }

    #[tokio::test]
    async fn resume_guard_re_searches_a_pending_no_match_row() {
        // A pending row with no candidates records that nothing
        // answered — which is exactly what a scan wrote for a media type whose
        // provider was never wired. Re-searching it is what lets an install
        // already carrying such rows heal itself once the keys are in place,
        // without a migration.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        seed_review_row(&engine, lib.path(), "[]").await;
        start_scan(&engine.storage).await;

        engine.scan_tick(1_100).await.expect("tick");
        assert_eq!(
            2,
            pipeline.processed.load(Ordering::SeqCst),
            "the stranded no-match unit is searched again alongside the fresh one"
        );
    }

    #[tokio::test]
    async fn resume_guard_keeps_skipping_a_row_the_operator_resolved() {
        // The other half of the reclassify predicate: an adopted or skipped row
        // is a decision, not an absence of evidence, so a rescan must not
        // re-open it however empty its candidate list is.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        let row = seed_review_row(&engine, lib.path(), "[]").await;
        engine
            .storage
            .scan_review_items()
            .resolve(row, ReviewStatus::Skipped, 950)
            .await
            .expect("operator skips the unit");
        start_scan(&engine.storage).await;

        engine.scan_tick(1_100).await.expect("tick");
        assert_eq!(
            1,
            pipeline.processed.load(Ordering::SeqCst),
            "the skipped unit stays terminal; only the undecided one is searched"
        );
    }

    async fn seed_review_row(engine: &LibraryScanEngine, lib: &Path, candidates: &str) -> i64 {
        let mut units = walk(lib, MediaType::Movies).units;
        units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
        engine
            .storage
            .scan_review_items()
            .upsert(&NewScanReviewItem {
                media_type: ReviewMedia::Movie,
                path: units[0].key.clone(),
                parsed_guess: None,
                candidates: candidates.to_owned(),
                created_at: 900,
            })
            .await
            .expect("seed review row")
            .id
    }

    #[tokio::test]
    async fn resume_guard_skips_an_already_adopted_unit() {
        // A unit whose entity
        // already resolves and whose files are present is skipped without a
        // provider search, so a second run does zero searches for adopted units.
        let adopted = Arc::new(FakePipeline::default());
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 2);
        let mut units = walk(lib.path(), MediaType::Movies).units;
        units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
        adopted
            .adopted_keys
            .lock()
            .expect("lock")
            .insert(units[0].key.clone());

        let (engine, _dir, pipeline) = engine_with(adopted).await;
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;

        engine.scan_tick(1_100).await.expect("tick");
        assert_eq!(
            1,
            pipeline.processed.load(Ordering::SeqCst),
            "the adopted unit is skipped by the provider-id resume arm"
        );
    }

    #[tokio::test]
    async fn stale_cursor_naming_a_deleted_root_restarts_the_walk_not_skips_units() {
        // A persisted cursor whose root_folder_id
        // no longer resolves must NOT carry its resume key onto an unrelated
        // root — that silently skips the surviving root's units sorting before
        // it, which are then never scanned or reviewed. The walk restarts at the
        // first unit and the resume guard keeps the re-walk idempotent.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 3);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        // Simulate a restart whose durable cursor names a since-deleted root with
        // a resume key past the surviving root's first two units.
        let stale = serde_json::json!({
            "root_folder_id": 9999,
            "after": lib.path().join("Film 01").join("Film 01 (2020) Bluray-1080p.mkv"),
            "pending": [],
            "finished": [],
        });
        engine
            .storage
            .scan_run()
            .save_cursor(&stale.to_string(), 1_050)
            .await
            .expect("seed stale cursor");

        let tick = engine.scan_tick(1_100).await.expect("tick");
        assert_eq!(
            3, tick.units_processed,
            "a stale cursor root restarts the walk at the first unit; no surviving-root units are skipped",
        );
        assert_eq!(3, pipeline.processed.load(Ordering::SeqCst));
    }

    fn write_named_movies(root: &Path, names: &[&str]) {
        for name in names {
            let film = root.join(name);
            fs::create_dir_all(&film).expect("mkdir");
            fs::write(film.join(format!("{name} (2020) Bluray-1080p.mkv")), b"x").expect("write");
        }
    }

    fn processed_movie_folders(pipeline: &FakePipeline, skip: usize) -> Vec<String> {
        pipeline
            .processed_keys
            .lock()
            .expect("lock")
            .iter()
            .skip(skip)
            .map(|key| {
                Path::new(key)
                    .parent()
                    .and_then(Path::file_name)
                    .expect("a movie file sits in its folder")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_unit_removed_behind_the_cursor_never_makes_the_run_skip_one() {
        // Every tick re-walks the root, so a folder removed before the resume
        // point must not move it past a unit the run has not reached yet.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), SCAN_MAX_UNITS_PER_TICK + 2);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        engine.scan_tick(1_100).await.expect("first tick");
        fs::remove_dir_all(lib.path().join("Film 03")).expect("remove a unit the run passed");

        engine.scan_tick(1_200).await.expect("second tick");

        assert_eq!(
            vec!["Film 10".to_owned(), "Film 11".to_owned()],
            processed_movie_folders(&pipeline, SCAN_MAX_UNITS_PER_TICK),
            "the second tick resumes after the last unit the first one passed",
        );
    }

    #[tokio::test]
    async fn a_positional_cursor_from_before_the_upgrade_restarts_the_walk() {
        // A run in flight across the upgrade carries the cursor the previous
        // release wrote, a unit position: it is unreadable, so the walk starts
        // over and the resume guard keeps the re-walk idempotent.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_movie_files(lib.path(), 3);
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        let root = root_id(&engine, MediaType::Movies).await;
        engine
            .storage
            .scan_run()
            .save_cursor(
                &format!(r#"{{"root_folder_id":{root},"unit_offset":2,"pending":[]}}"#),
                1_050,
            )
            .await
            .expect("seed a positional cursor");

        engine.scan_tick(1_100).await.expect("tick");

        assert_eq!(
            vec![
                "Film 00".to_owned(),
                "Film 01".to_owned(),
                "Film 02".to_owned()
            ],
            processed_movie_folders(&pipeline, 0),
            "the walk starts over from the first unit",
        );
    }

    #[tokio::test]
    async fn the_cursor_resumes_in_the_walks_order_where_a_space_sorts_before_a_slash() {
        // The walk orders paths by component, so `Film/` comes before `Film 2/`;
        // compared as strings the space sorts first. A resume point compared in
        // any order but the walk's own would skip `Film 2` for the run.
        let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
        let lib = TempDir::new().expect("tempdir");
        write_named_movies(
            lib.path(),
            &[
                "A00", "A01", "A02", "A03", "A04", "A05", "A06", "A07", "A08", "Film", "Film 2",
            ],
        );
        add_root(&engine.storage, lib.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        engine.scan_tick(1_100).await.expect("first tick");

        engine.scan_tick(1_200).await.expect("second tick");

        assert_eq!(
            vec!["Film".to_owned(), "Film 2".to_owned()],
            processed_movie_folders(&pipeline, SCAN_MAX_UNITS_PER_TICK - 1),
            "the first tick ends on `Film` and the second resumes at `Film 2`",
        );
    }

    // Installed with `set_default`, not through `LogCapture` in a test binary of
    // its own: only the tests using it reach that warning, so no thread without
    // it caches the callsite as uninteresting.
    struct NonUtf8WarnCounter(Arc<AtomicUsize>);

    impl tracing::Subscriber for NonUtf8WarnCounter {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Message(String);
            impl tracing::field::Visit for Message {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            if *event.metadata().level() == tracing::Level::WARN {
                let mut message = Message(String::new());
                event.record(&mut message);
                if message.0.contains("not UTF-8") {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[tokio::test]
    async fn a_skipped_non_utf8_file_is_warned_once_while_a_later_root_waits() {
        // Each non-UTF-8 file is named in one WARN the first time a run's walk
        // finishes its root. A drained anchor root is re-walked
        // on every 50 ms drain tick while a later root waits on a missing setting.
        let warns = Arc::new(AtomicUsize::new(0));
        let _guard = tracing::subscriber::set_default(NonUtf8WarnCounter(warns.clone()));
        let (engine, _db, _pipeline, _hub) =
            engine_and_hub(Arc::new(FakePipeline::unconfigured(&[MediaType::Tv]))).await;
        let movies = TempDir::new().expect("tempdir");
        let tv = TempDir::new().expect("tempdir");
        write_movie_files(movies.path(), 1);
        let mut bad = movies.path().join("Film 00").into_os_string();
        bad.push(std::ffi::OsStr::from_bytes(b"/\xff\xfe.mkv"));
        fs::write(PathBuf::from(&bad), b"x").expect("write non-utf8");
        write_series_dirs(tv.path(), 1);
        add_root(&engine.storage, movies.path(), MediaType::Movies).await;
        add_root(&engine.storage, tv.path(), MediaType::Tv).await;
        start_scan(&engine.storage).await;

        for _ in 0..5 {
            let tick = engine.scan_tick(1_100).await.expect("tick");
            assert!(tick.more_remaining, "the TV root still waits on its key");
        }

        assert_eq!(
            1,
            warns.load(Ordering::SeqCst),
            "one WARN per skipped non-UTF-8 file, not one per tick",
        );
    }

    #[tokio::test]
    async fn a_root_holding_only_non_utf8_files_names_each_once() {
        // A root whose only files are non-UTF-8 holds no unit, so the walk finishes
        // it on every tick while a later root waits; it names the file once.
        let warns = Arc::new(AtomicUsize::new(0));
        let _guard = tracing::subscriber::set_default(NonUtf8WarnCounter(warns.clone()));
        let (engine, _db, _pipeline, _hub) =
            engine_and_hub(Arc::new(FakePipeline::unconfigured(&[MediaType::Tv]))).await;
        let movies = TempDir::new().expect("tempdir");
        let tv = TempDir::new().expect("tempdir");
        write_non_utf8_movie(movies.path());
        write_series_dirs(tv.path(), 1);
        add_root(&engine.storage, movies.path(), MediaType::Movies).await;
        add_root(&engine.storage, tv.path(), MediaType::Tv).await;
        start_scan(&engine.storage).await;

        for _ in 0..5 {
            let tick = engine.scan_tick(1_100).await.expect("tick");
            assert!(tick.more_remaining, "the TV root still waits on its key");
        }

        assert_eq!(
            1,
            warns.load(Ordering::SeqCst),
            "one WARN per skipped non-UTF-8 file of a root that holds no unit",
        );
    }

    fn write_non_utf8_movie(root: &Path) {
        let film = root.join("Film 00");
        fs::create_dir_all(&film).expect("mkdir");
        let mut bad = film.into_os_string();
        bad.push(std::ffi::OsStr::from_bytes(b"/\xff\xfe.mkv"));
        fs::write(PathBuf::from(&bad), b"x").expect("write non-utf8");
    }

    #[tokio::test]
    async fn a_root_given_a_deleted_roots_id_names_its_own_non_utf8_files() {
        // SQLite hands the id of a deleted last root to the next one added, so a
        // finished mark left behind would silence the new root for the run.
        let warns = Arc::new(AtomicUsize::new(0));
        let _guard = tracing::subscriber::set_default(NonUtf8WarnCounter(warns.clone()));
        let (engine, _db, _pipeline, _hub) =
            engine_and_hub(Arc::new(FakePipeline::unconfigured(&[MediaType::Tv]))).await;
        let tv = TempDir::new().expect("tempdir");
        let deleted = TempDir::new().expect("tempdir");
        let added = TempDir::new().expect("tempdir");
        write_series_dirs(tv.path(), 1);
        write_non_utf8_movie(deleted.path());
        write_non_utf8_movie(added.path());
        add_root(&engine.storage, tv.path(), MediaType::Tv).await;
        add_root(&engine.storage, deleted.path(), MediaType::Movies).await;
        let deleted_id = root_id(&engine, MediaType::Movies).await;
        start_scan(&engine.storage).await;
        engine
            .scan_tick(1_100)
            .await
            .expect("tick finishing the first root");
        engine
            .storage
            .root_folders()
            .delete_unused(deleted_id)
            .await
            .expect("the operator removes the root");
        engine
            .scan_tick(1_100)
            .await
            .expect("tick after the delete");
        add_root(&engine.storage, added.path(), MediaType::Movies).await;

        engine
            .scan_tick(1_100)
            .await
            .expect("tick over the new root");

        assert_eq!(
            (deleted_id, 2),
            (
                root_id(&engine, MediaType::Movies).await,
                warns.load(Ordering::SeqCst),
            ),
            "the new root takes the deleted root's id and names its own file",
        );
    }

    #[tokio::test]
    async fn a_restart_keeps_a_root_the_run_already_finished_finished() {
        let staged = two_root_scan(FakePipeline::default(), 3, SCAN_MAX_UNITS_PER_TICK + 2).await;
        staged.engine.scan_tick(1_100).await.expect("first tick");
        let before: Vec<RootWalk> = staged
            .hub
            .scan_roots(Some(RUN_START))
            .iter()
            .map(|root| root.walk)
            .collect();

        let (resumed, hub) = restarted(&staged.engine, Arc::new(FakePipeline::default()));
        resumed.scan_tick(1_200).await.expect("post-restart tick");

        let tv_units = SCAN_MAX_UNITS_PER_TICK + 2;
        assert_eq!(
            (
                vec![RootWalk::Finished, RootWalk::Scanning],
                vec![
                    ScanRootView {
                        path: staged.movies.path().to_string_lossy().into_owned(),
                        media_type: LibraryMediaView::Movies,
                        walk: RootWalk::Finished,
                        done: 3,
                        total: Some(3),
                    },
                    ScanRootView {
                        path: staged.tv.path().to_string_lossy().into_owned(),
                        media_type: LibraryMediaView::Tv,
                        walk: RootWalk::Finished,
                        done: tv_units,
                        total: Some(tv_units),
                    },
                ],
            ),
            (before, hub.scan_roots(Some(RUN_START))),
            "the movies root finished before the restart and still reads finished after it",
        );
    }

    #[tokio::test]
    async fn a_restart_reads_a_root_stepped_over_for_a_setting_as_waiting_past_its_resume_key() {
        // After a restart, a tick that defers before it reaches a root stepped
        // over for a missing setting probes nothing more; the next tick, the
        // probe not yet due, skips that root with no progress kept for it.
        let (engine, _db, pipeline, _hub) =
            engine_and_hub(Arc::new(FakePipeline::unconfigured(&[
                MediaType::Tv,
                MediaType::Movies,
            ])))
            .await;
        let tv = TempDir::new().expect("tempdir");
        let movies = TempDir::new().expect("tempdir");
        write_series_dirs(tv.path(), 2);
        write_movie_files(movies.path(), 3);
        let mut movie_units = walk(movies.path(), MediaType::Movies).units;
        movie_units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
        pipeline
            .adopted_keys
            .lock()
            .expect("lock")
            .insert(movie_units[0].key.clone());
        add_root(&engine.storage, tv.path(), MediaType::Tv).await;
        add_root(&engine.storage, movies.path(), MediaType::Movies).await;
        start_scan(&engine.storage).await;
        engine
            .scan_tick(1_100)
            .await
            .expect("tick stepping over both roots");

        let answering_late = FakePipeline::default();
        answering_late.defer_first.store(1, Ordering::SeqCst);
        let (resumed, hub) = restarted(&engine, Arc::new(answering_late));
        resumed
            .scan_tick(1_200)
            .await
            .expect("tick deferring on the tv root");
        resumed
            .scan_tick(1_201)
            .await
            .expect("tick skipping both roots");

        assert_eq!(
            vec![
                ScanRootView {
                    path: tv.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Tv,
                    walk: RootWalk::Waiting { waiting_for: None },
                    done: 0,
                    total: Some(2),
                },
                ScanRootView {
                    path: movies.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Movies,
                    walk: RootWalk::Waiting {
                        waiting_for: Some(MissingSetting::TmdbApiKey),
                    },
                    done: 1,
                    total: Some(3),
                },
            ],
            hub.scan_roots(Some(RUN_START)),
            "the stepped-over movies root reads waiting on its key, its adopted first unit done",
        );
    }
}
