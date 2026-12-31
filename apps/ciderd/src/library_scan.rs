//! First-run library-scan background engine.
//!
//! Runs as a single-flight, resumable, rate-limit-aware background job driven by the singleton `scan_run`
//! row.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{self, AtomicI64};
use std::time::Duration;

use async_trait::async_trait;
use cider_api::folder::{FolderAccess, FolderJudge};
use cider_api::{EventHub, ScanDeferral, ScanLive, ScanProgressPayload, ScanRootView};
use cider_core::{MediaType, RootFolder};
use cider_import::ImportError;
use cider_import::fs::FileOpError;
use cider_metadata::MetadataError;
use cider_storage::{
    ReviewStatus, RootFolderStats, ScanEnd, ScanPhase, ScanProgress, ScanReviewItem, Storage,
    StorageError,
};
use jiff::Timestamp;
use tokio::time::{Instant, MissedTickBehavior};

use crate::stopping::StopSignal;

use self::position::{ClosedFolder, RootPosition, ScanPosition};
use self::waits::Waits;
use self::walk::{ScanUnit, WalkedRoot};

mod position;
mod waits;
pub mod walk;

/// Match units one scan tick gets a verdict for before yielding; a deferred
/// unit is not counted. Bounds the per-tick provider load so a long scan drains
/// fairly, shares the MusicBrainz 1 req/s bucket with interactive search, and
/// survives a restart mid-run.
pub const SCAN_MAX_UNITS_PER_TICK: usize = 10;

// Units one tick passes over as already decided. They ask no provider; the bound is for the tick's length and for what a restart looks at again.
const SCAN_MAX_UNITS_PASSED_PER_TICK: usize = 200;

// How often a root that waits for a setting, or that was passed over as gone or closed, is looked at again. A look re-walks the root's whole directory tree, so one per drain tick is ~40x the I/O.
const POLL: Duration = Duration::from_secs(2);

// Yield between ticks that still have units to drain — short enough that the walk is not the bottleneck, long enough to leave the runtime to others.
const DRAIN_YIELD: Duration = Duration::from_millis(50);

// How often open pages hear how far the writing of names into songs has got.
const NAMING_FRAME_EVERY: Duration = Duration::from_secs(3);

// Long enough for any provider error worth reading, short enough that the value is safe everywhere it lands: a status-view field the UI renders inline, a log field, and the persisted `scan_run.error`.
const DEFERRAL_REASON_MAX_CHARS: usize = 200;

const MOVIE_PROVIDER: &str = "movie";

const SERIES_PROVIDER: &str = "series";

const MUSIC_PROVIDER: &str = "music";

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
    /// unit is retried — but bounded: [`waits::MAX_CONSECUTIVE_DEFERRALS`]
    /// consecutive retries of the same unit fail the run rather than leaving a
    /// `running` scan whose counters never move. The tick stops at it, because the very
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

    /// Search one unit and list what is found on its review row, for the
    /// operator to adopt: never [`UnitVerdict::Confident`], and nothing is added
    /// to the library.
    ///
    /// # Errors
    /// [`ScanError::Storage`] on a persistence failure.
    async fn list_for_operator(&self, unit: &ScanUnit, now: i64) -> Result<UnitVerdict, ScanError>;

    /// Resolve pending review row `id` as skipped when its folder is gone or
    /// holds no importable file under a mounted root folder, or the library
    /// records every file of it; `true` when this call resolved it.
    ///
    /// # Errors
    /// [`ScanError`] on a persistence or blocking-pool failure.
    async fn settle_review(&self, id: i64) -> Result<bool, ScanError>;

    /// The run's last step: tidy up the music folders and write cider's names
    /// into the songs, each while its switch is on, then refresh the media
    /// servers. `live` hears how far the names have got; the caller clears it.
    /// Once cider stops, a later call does the rest.
    ///
    /// # Errors
    /// [`ScanError`] when storage fails, a music folder does not read or the disk
    /// is full.
    async fn finalize(&self, live: &ScanLive) -> Result<RunEnd, ScanError>;
}

/// How a run's last step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    /// Nothing is left to do.
    Finished,
    /// cider stops, and the next start finishes the run.
    Stopped,
}

// An adopted or skipped row is terminal, whether the operator or the system resolved it, until an adoption is undone.
fn is_reclassifiable(row: &ScanReviewItem) -> bool {
    row.state == ReviewStatus::Pending
}

enum RootRead {
    Walked(WalkedRoot),
    Closed(ClosedFolder),
}

fn warn_non_utf8(leaves: &[PathBuf]) {
    for leaf in leaves {
        tracing::warn!(
            file = %crate::acquire::shared::sanitize_release_title(&leaf.to_string_lossy()),
            "[scan] skipped a file whose path is not UTF-8; it is never adopted",
        );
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
    /// A music folder found fit for the tidy-up could not be read a moment
    /// later.
    #[error("the music folders could not be tidied up: {0}")]
    TidyUp(#[source] ImportError),
    /// The music folders could not be read before names were written into their
    /// songs.
    #[error("the names could not be written into the songs: {0}")]
    NameSongs(#[source] ImportError),
    /// The disk with the music has no space left; the run wrote names into
    /// `named` songs before.
    #[error(
        "the disk with your music is full: this scan wrote names into {}, and the next scan goes on",
        song_count(*.named)
    )]
    MusicDiskFull { named: i64 },
    /// One match unit was deferred [`waits::MAX_CONSECUTIVE_DEFERRALS`] times in
    /// a row because its metadata provider never answered. The run fails rather than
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

fn song_count(songs: i64) -> String {
    let digits = songs.to_string();
    let grouped: String = digits
        .char_indices()
        .flat_map(|(at, digit)| {
            let opens_a_group = 0 < at && (digits.len() - at).is_multiple_of(3);
            opens_a_group.then_some(',').into_iter().chain([digit])
        })
        .collect();
    let noun = if songs == 1 { "song" } else { "songs" };
    format!("{grouped} {noun}")
}

/// The library-scan engine — holds the long-lived handles the walk → parse →
/// match → adopt pipeline needs and drives the singleton `scan_run` row.
#[derive(Clone)]
pub struct LibraryScanEngine {
    storage: Storage,
    hub: EventHub,
    live: ScanLive,
    judge: FolderJudge,
    pipeline: Arc<dyn ScanPipeline>,
    waits: Arc<Waits>,
    waiting_probe_at: Arc<AtomicI64>,
    stop: StopSignal,
}

impl LibraryScanEngine {
    /// Bind the engine to its storage, the event hub its progress frames go to,
    /// the live state the API serves, the judge of the library folders, the
    /// per-unit pipeline the composition root wires (real collaborators) or a
    /// test substitutes, and the word that cider stops.
    #[must_use]
    pub fn new(
        storage: Storage,
        hub: EventHub,
        live: ScanLive,
        judge: FolderJudge,
        pipeline: Arc<dyn ScanPipeline>,
        stop: StopSignal,
    ) -> Self {
        Self {
            storage,
            hub,
            waits: Arc::new(Waits::new(live.clone())),
            live,
            judge,
            pipeline,
            waiting_probe_at: Arc::new(AtomicI64::new(i64::MIN)),
            stop,
        }
    }

    /// Process one tick: from the durable cursor on, pass over the units already
    /// decided, a bounded number of them, hand at most
    /// [`SCAN_MAX_UNITS_PER_TICK`] others to the pipeline, and save the counters
    /// and the cursor. Once cider stops no further unit starts. The run does not
    /// reach `completed` while units are left, any root is still waiting or its
    /// last step is stopped.
    ///
    /// # Errors
    /// [`ScanError`] when the run cannot go on.
    // allow-reason: scan_tick is the cohesive per-tick orchestration (resume-cursor resolution, the bounded walk, and the counter/cursor/completion commit) whose phases share the same accumulators; extracting a phase threads more state across the boundary than it removes.
    #[allow(clippy::too_many_lines)]
    pub async fn scan_tick(&self, now: i64) -> Result<TickOutcome, ScanError> {
        let started = Instant::now();
        let run = self.storage.scan_run().get().await?;
        if run.state != ScanPhase::Running {
            // Idle / terminal: nothing is waiting on a provider, so the live
            // deferral state must not keep reporting a wait that ended.
            self.waits.clear_deferral();
            return Ok(TickOutcome::default());
        }

        let roots = self.storage.root_folders().list().await?;
        let stats = self.storage.root_folders().stats().await?;
        let held = |root: &RootFolder| stats.get(&root.id).copied().unwrap_or_default();
        let mut position = ScanPosition::of(&run, &roots);
        let probe_waiting = self.waiting_probe_due(now);
        let mut outcome = TickOutcome::default();
        let mut passed = 0usize;
        let mut unanswered = false;
        let mut exhausted: Option<ScanError> = None;
        let mut current_root: Option<String> = None;
        let mut current_unit: Option<String> = None;

        'roots: for (root, at) in roots.iter().zip(position.iter_mut()) {
            // Before a walk, which can take long on a large root.
            if self.stop.is_given() {
                break;
            }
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
                let room = (SCAN_MAX_UNITS_PER_TICK - outcome.units_processed)
                    .min(SCAN_MAX_UNITS_PASSED_PER_TICK - passed);
                let chunk: Vec<String> = left.by_ref().take(room).collect();
                if chunk.is_empty() {
                    break;
                }
                let units = walk::build_units_on_pool(root, chunk, &roots)
                    .await
                    .map_err(ScanError::Walk)?;
                self.reopen_undone(&units).await?;
                for unit in units {
                    // A folder emptied since the walk, or on a disk that went away: the next tick's walk tells which, and resumes here.
                    if unit.files.is_empty() || self.stop.is_given() {
                        break 'roots;
                    }
                    let key = unit.key.as_str();
                    match self.step(&unit, now).await? {
                        None => {
                            passed += 1;
                            at.pass(unit.key_path());
                            continue;
                        }
                        Some(UnitVerdict::Confident) => outcome.confident += 1,
                        Some(UnitVerdict::NeedsReview) => outcome.needs_review += 1,
                        Some(UnitVerdict::NoMatch) => outcome.no_match += 1,
                        // Every deferral leaves `position` at the unit so it is
                        // retried, and counts it toward neither limit — the unit
                        // was looked at, not seen through.
                        Some(UnitVerdict::Deferred(Deferral::Unanswered(reason))) => {
                            // Held, not propagated: the units decided earlier this
                            // tick already wrote their rows, so their counters and
                            // the cursor must commit before the run fails.
                            exhausted = self.waits.note_unanswered(key, &reason).err();
                            outcome.deferred += 1;
                            unanswered = true;
                            at.unanswered();
                            break 'roots;
                        }
                        // Nothing about this root can change until an operator
                        // supplies the missing setting, so the walk steps over it and
                        // keeps draining the roots whose providers ARE wired.
                        // One probe per waiting leg per idle interval is all it takes
                        // to notice the setting arriving mid-run.
                        Some(UnitVerdict::Deferred(Deferral::Unconfigured(reason))) => {
                            at.wait_for(reason);
                            outcome.deferred += 1;
                            continue 'roots;
                        }
                    }
                    self.waits.note_verdict(key);
                    outcome.units_processed += 1;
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

        self.live
            .set_roots(run.started_at, position.progress(&roots));
        outcome.more_remaining = position.owes_units();
        if probe_waiting {
            self.mark_waiting_probe(now);
        }
        if !unanswered {
            // The watched unit did not defer this tick: it vanished from the
            // walk, was resume-guard-skipped, or the run moved past it. A wedged
            // unit always ends its tick WITH a deferral, so this cannot reset the
            // cap out from under one.
            self.waits.clear_unanswered();
        }
        let waiting_on = position.waiting_on();
        // A tick that is failing the run ends the wait with it — there is
        // nothing left to resume from. Any other tick reports every root the
        // walk has stepped over, whether or not this one probed them.
        let waiting = if exhausted.is_some() || waiting_on.is_empty() {
            self.waits.clear_unconfigured();
            ScanDeferral::default()
        } else {
            self.waits.note_unconfigured(waits::waiting_message(
                &waiting_on,
                waits::rest_of_scan(&position),
            ))
        };
        if !unanswered {
            // A wired provider that went silent takes the status slot when both
            // waits are live: it is the one that can still fail the run, and
            // `note_unanswered` has already published it.
            self.live.set_deferral(waiting);
        }
        self.storage
            .scan_run()
            .add_progress(
                ScanProgress {
                    total_seen: i64::try_from(outcome.units_processed + passed).unwrap_or(i64::MAX),
                    confident: i64::try_from(outcome.confident).unwrap_or(i64::MAX),
                    needs_review: i64::try_from(outcome.needs_review).unwrap_or(i64::MAX),
                    no_match: i64::try_from(outcome.no_match).unwrap_or(i64::MAX),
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

        let shown: Vec<ScanRootView> = position
            .progress(&roots)
            .into_iter()
            .map(|root| root.view)
            .collect();
        if !outcome.more_remaining {
            self.waits.clear_deferral();
            match self.finalize(&shown).await? {
                RunEnd::Finished => {
                    // Over a large library the tick and its last step take their time, which is the run's too.
                    let took = i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX);
                    self.storage
                        .scan_run()
                        .finish(ScanEnd::Completed, now.saturating_add(took), None)
                        .await?;
                }
                // The row stays `running` with every folder done, so the next start's first tick comes straight back here.
                RunEnd::Stopped => {}
            }
        }

        // Push a live progress frame at the tick boundary, reading the
        // just-updated row so the frame mirrors the REST status exactly.
        self.publish_tick_frame(shown, current_root, current_unit)
            .await;
        Ok(outcome)
    }

    async fn finalize(&self, roots: &[ScanRootView]) -> Result<RunEnd, ScanError> {
        let end = tokio::select! {
            end = self.pipeline.finalize(&self.live) => end,
            never = self.publish_naming(roots) => match never {},
        };
        self.live.set_naming(None);
        end
    }

    // The tick's own frame comes only once its last step ended, up to an hour later.
    async fn publish_naming(&self, roots: &[ScanRootView]) -> Infallible {
        let mut pace = tokio::time::interval(NAMING_FRAME_EVERY);
        pace.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut published = None;
        loop {
            pace.tick().await;
            let naming = self.live.naming();
            if naming.is_some() && naming != published {
                self.publish_tick_frame(roots.to_vec(), None, None).await;
                published = naming;
            }
        }
    }

    // One read for all the units, so that a folder whose adoption stands costs none of its own.
    async fn reopen_undone(&self, units: &[ScanUnit]) -> Result<(), ScanError> {
        let holding_files: Vec<&str> = units
            .iter()
            .filter(|unit| !unit.files.is_empty())
            .map(|unit| unit.key.as_str())
            .collect();
        for folder in self
            .storage
            .scan_review_items()
            .reopen_undone(&holding_files)
            .await?
        {
            tracing::info!(
                folder = %crate::acquire::shared::sanitize_release_title(&folder),
                "[scan] the library records no file of a folder that was adopted; it waits on \
                 Scan review again, and only an Adopt brings it back",
            );
        }
        Ok(())
    }

    // What the scan does for one unit; `None` for one it passes over: the library holds it, or its review row is no longer pending, whoever resolved it, the operator or the system.
    async fn step(&self, unit: &ScanUnit, now: i64) -> Result<Option<UnitVerdict>, ScanError> {
        let review_row = self.storage.scan_review_items().by_path(&unit.key).await?;
        let terminal_row = review_row
            .as_ref()
            .is_some_and(|row| !is_reclassifiable(row));
        if terminal_row || self.pipeline.is_adopted(unit).await? {
            if let Some(row) = review_row.as_ref().filter(|row| is_reclassifiable(row)) {
                self.pipeline.settle_review(row.id).await?;
            }
            return Ok(None);
        }
        // The operator took what was adopted here out of the library, or it was lost, so only the operator brings it back.
        let undone = review_row
            .as_ref()
            .is_some_and(ScanReviewItem::is_adoption_undone);
        let verdict = if undone {
            self.pipeline.list_for_operator(unit, now).await?
        } else {
            self.pipeline.process(unit, now).await?
        };
        // A re-searched row whose unit is now in the library must leave the review queue with it, or the operator is left looking at a pending decision for media cider already adopted.
        if matches!(verdict, UnitVerdict::Confident)
            && let Some(row) = review_row
        {
            let resolved = self
                .storage
                .scan_review_items()
                .resolve(row.id, ReviewStatus::Adopted, now)
                .await?;
            if !resolved {
                tracing::info!(
                    review_item = row.id,
                    unit = %crate::acquire::shared::sanitize_release_title(&unit.key),
                    "[scan] the operator decided this review row while the scan adopted its unit; the decision stands and the adopted files stay recorded",
                );
            }
        }
        Ok(Some(verdict))
    }

    // What a look at a waiting or passed-over root finds changes only once an operator supplies the setting or the folder is back, and a look re-walks the whole tree of a root that is there.
    fn waiting_probe_due(&self, now: i64) -> bool {
        let elapsed = now.saturating_sub(self.waiting_probe_at.load(atomic::Ordering::Acquire));
        i64::try_from(POLL.as_secs()).unwrap_or(i64::MAX) <= elapsed
    }

    fn mark_waiting_probe(&self, now: i64) {
        self.waiting_probe_at.store(now, atomic::Ordering::Release);
    }

    // A tick while a run is running; answers how long to wait before the next.
    async fn advance(&self) -> Duration {
        match self.storage.scan_run().get().await {
            Ok(run) if run.state == ScanPhase::Running => {}
            Ok(_) => return POLL,
            Err(err) => {
                tracing::warn!(error = %err, "[scan] status read failed; retrying");
                return POLL;
            }
        }
        match self.scan_tick(Timestamp::now().as_second()).await {
            // A tick that deferred and decided nothing is waiting on a provider:
            // back off at the idle cadence instead of the drain cadence so the
            // retry does not hammer a provider that is already failing. A tick
            // that decided units keeps the drain cadence even with a root waiting
            // — the roots that ARE configured must drain at full speed.
            Ok(outcome) if 0 < outcome.deferred && outcome.units_processed == 0 => POLL,
            Ok(outcome) if outcome.more_remaining => DRAIN_YIELD,
            Ok(_) => POLL,
            Err(err) => {
                // Any tick failure ends the run, including one raised while a
                // deferral streak was live — the wait is over either way.
                self.waits.clear_deferral();
                tracing::error!(error = %err, "[scan] tick failed; marking the run failed");
                let _ = self
                    .storage
                    .scan_run()
                    .finish(
                        ScanEnd::Failed,
                        Timestamp::now().as_second(),
                        Some(&err.to_string()),
                    )
                    .await;
                POLL
            }
        }
    }

    // The live state goes with the process; a run that ended is never ticked again, so its result is read back once. A running one's next tick publishes its own.
    async fn recall(&self) -> Result<(), ScanError> {
        let run = self.storage.scan_run().get().await?;
        if run.state != ScanPhase::Running {
            let roots = self.storage.root_folders().list().await?;
            self.live
                .set_roots(run.started_at, ScanPosition::result(&run, &roots));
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
        let judge = self.judge.clone();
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
                    RootRead::Walked(walk::walk_root(&walked, &roots, &after))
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
            let deferral = self.live.deferral();
            self.hub.publish_scan_progress(ScanProgressPayload {
                state: run.state.as_str().to_owned(),
                total_seen: run.total_seen,
                confident: run.confident,
                needs_review: run.needs_review,
                no_match: run.no_match,
                tidied_albums: run.tidied_albums,
                named_songs: run.named_songs,
                current_root,
                current_unit,
                deferred: deferral.deferred,
                waiting_on: deferral.waiting_on,
                roots,
                naming: self.live.naming(),
            });
        }
    }
}

/// Drive the scan to completion, one [`LibraryScanEngine::scan_tick`] at a time.
/// It idles until a scan is started, and ends once cider stops: after the unit
/// at hand, or at once while it waits.
pub async fn run_library_scan_loop(engine: Arc<LibraryScanEngine>) {
    if let Err(err) = engine.recall().await {
        tracing::warn!(error = %err, "[scan] cannot read how the last run ended in each root folder");
    }
    while !engine.stop.is_given() {
        let wait = engine.advance().await;
        tokio::time::timeout(wait, engine.stop.given()).await.ok();
    }
}

#[cfg(test)]
mod tests;
