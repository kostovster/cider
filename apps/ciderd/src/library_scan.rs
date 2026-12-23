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
use cider_api::folder::FolderAccess;
use cider_api::{EventHub, ScanDeferral, ScanProgressPayload, ScanRootView};
use cider_core::{MediaType, RootFolder};
use cider_import::fs::FileOpError;
use cider_metadata::MetadataError;
use cider_storage::repo::{ReviewStatus, ScanEnd, ScanPhase, ScanProgress, ScanReviewItem};
use cider_storage::{RootFolderStats, Storage, StorageError};
use jiff::Timestamp;

use self::position::{ClosedFolder, RootPosition, ScanPosition};

mod position;

/// Match units one scan tick gets a verdict for before yielding; a deferred
/// unit is not counted. Bounds the per-tick provider load so a long scan drains
/// fairly, shares the MusicBrainz 1 req/s bucket with interactive search, and
/// survives a restart mid-run.
pub const SCAN_MAX_UNITS_PER_TICK: usize = 10;

// Units one tick passes over as already decided. They ask no provider; the bound is for the tick's length and for what a restart looks at again.
const SCAN_MAX_UNITS_PASSED_PER_TICK: usize = 200;

// Consecutive deferrals of one unit before the run fails. Each retry re-runs the unit's
// provider calls, so a timing-out provider stretches the ceiling to minutes; a wedged
// provider still ends as a FAILED run, never a `running` scan that never moves.
const MAX_CONSECUTIVE_DEFERRALS: usize = 30;

// Log one deferral line on entry and every Nth retry after it, instead of one per 2s tick.
const DEFERRAL_LOG_EVERY: usize = 10;

// How often a root that waits for a setting, or that was passed over as gone or closed, is looked at again. A look re-walks the root's whole directory tree, so one per drain tick is ~40x the I/O.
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
    /// `true` when the unit holds a file and the library records every file of
    /// it by path.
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

    /// Refresh every media server once per wired media type, best-effort.
    /// Called once per run, when its walk completes.
    async fn finalize(&self);
}

// An adopted or skipped row is the operator's decision and stays terminal.
fn is_reclassifiable(row: &ScanReviewItem) -> bool {
    row.state == ReviewStatus::Pending
}

enum RootRead {
    Walked(WalkedRoot),
    Closed(ClosedFolder),
}

struct WalkedRoot {
    // The keys after the resume point, in the walk's order.
    left: Vec<String>,
    total: usize,
    non_utf8: Vec<PathBuf>,
}

fn warn_non_utf8(leaves: &[PathBuf]) {
    for leaf in leaves {
        tracing::warn!(
            file = %crate::acquire::shared::sanitize_release_title(&leaf.to_string_lossy()),
            "[scan] skipped a file whose path is not UTF-8; it is never adopted",
        );
    }
}

#[must_use]
fn walk_root(root: &RootFolder, roots: &[RootFolder], after: &Path) -> WalkedRoot {
    // Walked again on every tick, never cached: it lists and stats every file of the root, but a tick then sees what was added or removed since the last one, after a restart too.
    let UnitKeys { mut keys, non_utf8 } =
        collect_unit_keys(Path::new(&root.path), root.media_type, roots);
    let total = keys.len();
    let start = keys.partition_point(|key| Path::new(key) <= after);
    WalkedRoot {
        left: keys.split_off(start),
        total,
        non_utf8,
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

// Only for a key this tick's walk listed: unlike `read_unit`, it never says that the key is gone or cannot be read. A folder that is gone then lists no file; a movie unit always lists its key, there or not.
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

async fn build_units_on_pool(
    root: &RootFolder,
    keys: Vec<String>,
    roots: &[RootFolder],
) -> Result<Vec<ScanUnit>, FileOpError> {
    let media = root.media_type;
    let roots = roots.to_vec();
    cider_import::fs::blocking(Path::new(&root.path), move || {
        Ok(keys
            .into_iter()
            .map(|key| build_unit(key, media, &roots))
            .collect())
    })
    .await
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

fn rest_of_scan(position: &ScanPosition) -> RestOfScan {
    if position.can_go_on() {
        RestOfScan::Scanning
    } else if position.only_waits() {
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

    /// Process one tick: from the durable cursor on, pass over the units already
    /// decided, a bounded number of them, and parse → match → adopt-or-enqueue
    /// at most [`SCAN_MAX_UNITS_PER_TICK`] others, fold the counters into
    /// `scan_run`, and advance the cursor.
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
        let mut position = ScanPosition::of(&run, &roots);
        let probe_waiting = self.waiting_probe_due(now);
        let mut confident = 0usize;
        let mut needs_review = 0usize;
        let mut no_match = 0usize;
        let mut deferred = 0usize;
        let mut unanswered = 0usize;
        let mut exhausted: Option<ScanError> = None;
        let mut processed = 0usize;
        let mut passed = 0usize;
        let mut current_root: Option<String> = None;
        let mut current_unit: Option<String> = None;

        'roots: for (root, at) in roots.iter().zip(position.iter_mut()) {
            if at.is_uncounted()
                && let RootRead::Walked(walked) =
                    self.read_root(root, held(root), &roots, at).await?
            {
                at.count_finished(walked.total);
            }
            if !at.is_due(probe_waiting) {
                continue;
            }
            current_root = Some(root.path.clone());
            let WalkedRoot {
                left,
                total,
                non_utf8,
            } = match self.read_root(root, held(root), &roots, at).await? {
                RootRead::Walked(walked) => walked,
                RootRead::Closed(closed) => {
                    if at.close(closed) {
                        tracing::warn!(
                            root = root.path.as_str(),
                            reason = ?closed,
                            "[scan] a library root is closed to cider; the scan goes on without it",
                        );
                    }
                    continue;
                }
            };
            at.open(left.len(), total);
            let mut left = left.into_iter();
            loop {
                // No more units than both limits still allow, so no folder is read that the tick has no room for.
                let room = (SCAN_MAX_UNITS_PER_TICK - processed)
                    .min(SCAN_MAX_UNITS_PASSED_PER_TICK - passed);
                let chunk: Vec<String> = left.by_ref().take(room).collect();
                if chunk.is_empty() {
                    break;
                }
                for unit in build_units_on_pool(root, chunk, &roots)
                    .await
                    .map_err(ScanError::Walk)?
                {
                    // A folder emptied since the walk, or on a disk that went away: the next tick's walk tells which, and resumes here.
                    if unit.files.is_empty() {
                        break 'roots;
                    }
                    let key = unit.key.as_str();
                    let review_row = self.storage.scan_review_items().by_path(key).await?;
                    let terminal_row = review_row
                        .as_ref()
                        .is_some_and(|row| !is_reclassifiable(row));
                    if terminal_row || self.pipeline.is_adopted(&unit).await? {
                        if let Some(row) = review_row.as_ref().filter(|row| is_reclassifiable(row))
                        {
                            self.pipeline.settle_review(row.id).await?;
                        }
                        passed += 1;
                        at.pass(unit.key_path());
                        continue;
                    }
                    match self.pipeline.process(&unit, now).await? {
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
                        // retried, and counts it toward neither limit — the unit
                        // was looked at, not seen through.
                        UnitVerdict::Deferred(Deferral::Unanswered(reason)) => {
                            // Held, not propagated: the units decided earlier this
                            // tick already wrote their rows, so their counters and
                            // the cursor must commit before the run fails.
                            exhausted = self.note_unanswered(key, reason.as_str()).err();
                            deferred += 1;
                            unanswered += 1;
                            at.unanswered();
                            break 'roots;
                        }
                        // Nothing about this root can change until an operator
                        // supplies the missing setting, so the walk steps over it and
                        // keeps draining the roots whose providers ARE wired.
                        // One probe per waiting leg per idle interval is all it takes
                        // to notice the setting arriving mid-run.
                        UnitVerdict::Deferred(Deferral::Unconfigured(reason)) => {
                            at.wait_for(reason);
                            deferred += 1;
                            continue 'roots;
                        }
                    }
                    processed += 1;
                    current_unit = Some(key.to_owned());
                    at.pass(unit.key_path());
                }
            }
            // A limit ended the tick short of this root's end: units remain.
            if !left.as_slice().is_empty() {
                break 'roots;
            }
            at.finish();
            warn_non_utf8(&non_utf8);
        }

        self.hub
            .set_scan_roots(run.started_at, position.progress(&roots));
        let more_remaining = position.owes_units();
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
            self.note_unconfigured(waiting_message(&waiting_on, rest_of_scan(&position)))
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
                    total_seen: i64::try_from(processed + passed).unwrap_or(i64::MAX),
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
        let shown = position
            .progress(&roots)
            .into_iter()
            .map(|root| root.view)
            .collect();
        self.publish_tick_frame(shown, current_root, current_unit)
            .await;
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

    // What a look at a waiting or passed-over root finds changes only once an operator supplies the setting or the folder is back, and a look re-walks the whole tree of a root that is there.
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

    // The hub forgets with the process; a run that ended is never ticked again, so its result is read back once. A running one's next tick publishes its own.
    async fn recall(&self) -> Result<(), ScanError> {
        let run = self.storage.scan_run().get().await?;
        if run.state != ScanPhase::Running {
            let roots = self.storage.root_folders().list().await?;
            self.hub
                .set_scan_roots(run.started_at, ScanPosition::result(&run, &roots));
        }
        Ok(())
    }

    // On the blocking pool: the walk is `std::fs`, which must never run on the async runtime (blocking discipline).
    async fn read_root(
        &self,
        root: &RootFolder,
        held: RootFolderStats,
        roots: &[RootFolder],
        at: &RootPosition,
    ) -> Result<RootRead, ScanError> {
        let judge = self.hub.folders().clone();
        // A root the run saw units in is gone once it is empty, though none of them was recorded.
        let holds_files = 0 < held.file_bytes || at.held_units();
        let after = at.after().to_path_buf();
        let walked = root.clone();
        let roots = roots.to_vec();
        cider_import::fs::blocking(Path::new(&root.path), move || {
            Ok(match judge.judge(Path::new(&walked.path), holds_files) {
                FolderAccess::Missing => RootRead::Closed(ClosedFolder::NotFound),
                FolderAccess::Closed => RootRead::Closed(ClosedFolder::NoAccess),
                FolderAccess::Ready | FolderAccess::ReadOnly => {
                    RootRead::Walked(walk_root(&walked, &roots, &after))
                }
            })
        })
        .await
        .map_err(ScanError::Walk)
    }

    // Not cached in the hub — a late joiner reads scan status over REST — so a send with no subscribers is a harmless no-op, and a failed status read simply skips this frame (the next tick re-emits).
    async fn publish_tick_frame(
        &self,
        roots: Vec<ScanRootView>,
        current_root: Option<String>,
        current_unit: Option<String>,
    ) {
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
                roots,
            });
        }
    }
}

/// Drive the scan to completion, one [`LibraryScanEngine::scan_tick`] at a time.
/// It idles until a scan is started.
pub async fn run_library_scan_loop(engine: Arc<LibraryScanEngine>) {
    if let Err(err) = engine.recall().await {
        tracing::warn!(error = %err, "[scan] cannot read how the last run ended in each root folder");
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
mod tests;
