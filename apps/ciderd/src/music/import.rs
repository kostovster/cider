use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{FailureReason, GrabStatus, GrabTargetKind, MediaType};
use cider_download::{
    DownloadClient, DownloadClientId, DownloadHandle, QueueItem, QueueState, TransferFailures,
};
use cider_import::ImportError;
use cider_import::music::{Listings, MusicImportOutcome};
use cider_metadata::{MetadataError, TrackListings};
use cider_storage::{
    AlbumEntry, AlbumTracks, BlocklistKind, EntryGrab, GrabRecord, MatcherVersion, Storage,
    StorageError,
};

use crate::acquire::{
    self, ClaimedGrab, EnabledClient, LoopClaim, enabled_download_clients, import_loop, loop_claim,
};

use super::{DownloadKey, MusicCollaborators};

use self::item::CompletedDownload;

mod item;

// A few minutes of grace at the import poll cadence, enough to ride out a
// transient before concluding the download can never satisfy its album.
const ZERO_PROGRESS_RETIRE_TICKS: u32 = 3;

// Wall clock, not ticks: how long a download whose files need the lengths
// MusicBrainz lists waits for it to answer before its stored lengths alone judge.
const LISTINGS_WAIT_SECS: i64 = 24 * 60 * 60;

// Wall clock, not ticks: a raw grab made before its album is in the library
// imports once the album is added.
const UNTARGETED_IMPORT_GRACE_SECS: i64 = 24 * 60 * 60;

const LOOP_KIND: &str = "music";

#[async_trait]
impl import_loop::ImportLeg for Arc<MusicCollaborators> {
    const MEDIA: MediaType = MediaType::Music;
    const LABEL: &'static str = LOOP_KIND;
    type Carry = ZeroProgressTracker;

    fn storage(&self) -> &Storage {
        MusicCollaborators::storage(self)
    }

    async fn clients(&self) -> Result<Vec<EnabledClient>, ImportError> {
        enabled_download_clients(MusicCollaborators::storage(self), &self.adapter_cache).await
    }

    async fn import_client(
        &self,
        // The client carries its own row id, and its handles carry it too.
        _client_id: i64,
        client: &dyn DownloadClient,
        zero_progress: &mut ZeroProgressTracker,
    ) -> Result<BTreeSet<i64>, ImportError> {
        import_completed_with_client(self, client, zero_progress).await
    }
}

// The client is a parameter so the loop-level tests can inject a fake (the binary
// has no lib target); `acquire::settled_queue` decides when the tick defers. A
// failed hold read fails the whole tick: one that cannot tell a held download from
// another could delete it.
async fn import_completed_with_client(
    collaborators: &Arc<MusicCollaborators>,
    download_client: &dyn DownloadClient,
    zero_progress: &mut ZeroProgressTracker,
) -> Result<BTreeSet<i64>, ImportError> {
    let mut changed = BTreeSet::new();
    let Some(items) =
        acquire::settled_queue("music", collaborators.storage(), download_client).await?
    else {
        return Ok(changed);
    };
    let now = Timestamp::now();
    let client = download_client.id();
    let holds = collaborators
        .storage()
        .download_holds()
        .for_client(client.row())
        .await?;
    release_vanished_holds(collaborators.storage(), client.row(), &holds, &items).await;
    let held = current_holds(collaborators.storage(), client.row(), &holds).await;
    let mut completed = Vec::new();
    for item in items {
        if held.contains(item.handle.external_id.as_str()) {
            sweep_unlocked_held_download(collaborators, download_client, &item).await;
            continue;
        }
        if matches!(
            item.state,
            QueueState::Completed | QueueState::PartiallyCompleted { .. }
        ) {
            completed.push(item);
        }
    }
    let live: HashSet<DownloadKey> = completed.iter().map(DownloadKey::of_item).collect();
    zero_progress.retain_client(client, &live);
    if completed.is_empty() {
        return Ok(changed);
    }
    let pipeline = collaborators.import_pipeline();
    for item in &completed {
        let lock = collaborators
            .download_locks
            .lock_for(DownloadKey::of_item(item));
        let Ok(_guard) = lock.try_lock() else {
            tracing::debug!(
                external_id = %item.handle.external_id,
                "music import loop left a download a manual import is reading for the next tick",
            );
            continue;
        };
        let more = process_one_download(
            collaborators,
            download_client,
            &pipeline,
            item,
            zero_progress,
            now,
        )
        .await;
        changed.extend(more);
    }
    Ok(changed)
}

async fn process_one_download(
    collaborators: &Arc<MusicCollaborators>,
    download_client: &dyn DownloadClient,
    pipeline: &cider_import::music::MusicImportPipeline<'_>,
    item: &QueueItem,
    zero_progress: &mut ZeroProgressTracker,
    now: Timestamp,
) -> BTreeSet<i64> {
    let external_id = item.handle.external_id.as_str();
    // A typed album grab pins the import to its album by id, so a divergent album
    // tag or a duplicate album row cannot defeat it; an untargeted download falls
    // back to the tag-driven album match.
    let claim = loop_claim(
        collaborators.storage(),
        item.handle.client_id.row(),
        external_id,
        MediaType::Music,
    )
    .await;
    // A movie or series grab is its own loop's; a failed grab read waits for the
    // next tick.
    let Some(hint) = album_hint(&claim) else {
        return BTreeSet::new();
    };
    let grab = claim.record();
    let download = CompletedDownload {
        collaborators,
        download_client,
        item,
        now,
    };
    if retried_timed_out_files(&download).await {
        return BTreeSet::new();
    }
    if let Some(changed) = download.walk_item(pipeline, &claim, zero_progress).await {
        return changed;
    }
    // Past the item walk the claim's grab covers no single track: an album
    // grab, an untargeted one, or none.
    let metadata = collaborators.metadata();
    let listings = zero_progress.listings(&download.key(), &*metadata, now);
    match pipeline
        .on_download_complete(download_client, external_id, &hint, listings, now)
        .await
    {
        Ok(outcomes) => {
            zero_progress.listings_answered(&download.key(), external_id, listings);
            let changed = changed_artists(collaborators.storage(), &outcomes).await;
            settle_import_pass(
                &download,
                ImportTick {
                    pipeline,
                    hint: &hint,
                    outcomes: &outcomes,
                    claim: &claim,
                },
                zero_progress,
            )
            .await;
            changed
        }
        // Never blocklisted: the release was fine, only the local copy vanished.
        Err(err) if err.is_source_missing() => {
            retire_drained_download(&download, grab, DrainReason::SourceGone, None).await;
            zero_progress.clear(&download.key());
            BTreeSet::new()
        }
        // MusicBrainz was busy or unreachable while a file's length was judged:
        // nothing landed, and the download waits with its count as it was.
        Err(ImportError::Metadata(err)) => {
            zero_progress.listings_unanswered(download.key(), external_id, &err, now);
            BTreeSet::new()
        }
        // Behind an open album grab, a download holding no file cider imports
        // (APE, WavPack, AIFF, DSD) never will: it counts toward the
        // zero-progress ceiling, then retires, so the album searches again.
        Err(ImportError::NoMediaFile { save_path }) if open_album_grab(&claim).is_some() => {
            tracing::debug!(
                external_id = %external_id,
                save_path = %save_path,
                "music import loop found no importable audio file in a claimed download",
            );
            let key = download.key();
            if ZERO_PROGRESS_RETIRE_TICKS <= zero_progress.note(key.clone()) {
                retire_drained_download(&download, grab, DrainReason::NoImportableAudio, None)
                    .await;
                zero_progress.clear(&key);
            }
            BTreeSet::new()
        }
        // An untargeted non-audio download (e.g. a movie mkv) holds no audio file:
        // an expected cross-type skip the movie loop handles, logged at debug. Any
        // other failure stays a warn.
        Err(ImportError::NoMediaFile { save_path }) => {
            zero_progress.clear(&download.key());
            tracing::debug!(
                external_id = %external_id,
                save_path = %save_path,
                "music import loop skipped a download with no audio file",
            );
            BTreeSet::new()
        }
        Err(err) => {
            zero_progress.clear(&download.key());
            tracing::warn!(
                external_id = %external_id,
                error = %err,
                "music import loop could not import a completed download",
            );
            BTreeSet::new()
        }
    }
}

// The retry goes before the import, so the files the peer sends again land in
// one pass with the rest.
async fn retried_timed_out_files(download: &CompletedDownload<'_>) -> bool {
    match &download.item.state {
        QueueState::PartiallyCompleted { failures } => {
            crate::reconcile::retry_timed_out_files(
                download.collaborators.storage(),
                download.item.handle.client_id.row(),
                download.item.handle.external_id.as_str(),
                *failures,
                download.now.as_second(),
                || download.download_client.resume(&download.item.handle),
            )
            .await
        }
        _ => false,
    }
}

async fn settle_import_pass(
    download: &CompletedDownload<'_>,
    tick: ImportTick<'_>,
    zero_progress: &mut ZeroProgressTracker,
) {
    let storage = download.collaborators.storage();
    let key = download.key();
    let external_id = download.item.handle.external_id.as_str();
    if let Some(album_id) = tick.hint.album_id {
        start_empty_searches_again(storage, album_id, tick.outcomes).await;
    }
    let facts = pass_facts(download, &tick, zero_progress).await;
    match decide(&facts) {
        Settle::Finalize => {
            zero_progress.clear(&key);
            finalize_pass(download, &tick).await;
        }
        Settle::SkipGoneAlbum => {
            zero_progress.clear(&key);
            // The album's delete retired this grab in its own transaction.
            tracing::debug!(
                external_id = %external_id,
                grab_id = ?tick.claim.record().map(|grab| grab.id),
                album_id = ?tick.hint.album_id,
                "music import loop skipped a completed download whose album was deleted",
            );
        }
        Settle::RetireTransferFailed(transfer) => {
            zero_progress.clear(&key);
            // No matcher verdict: the peer failed, not the files, so the copy's
            // temporary blocklist entry is its only memory and it comes back once
            // that entry expires.
            retire_drained_download(
                download,
                tick.claim.record(),
                DrainReason::TransferFailed {
                    failures: transfer.failures,
                    remove_failed: transfer.remove_failed,
                },
                None,
            )
            .await;
        }
        Settle::LeaveOnClient => zero_progress.clear(&key),
        Settle::RemoveRetiredBatch => {
            zero_progress.clear(&key);
            remove_retired_partial_batch(storage, download.download_client, &download.item.handle)
                .await;
        }
        Settle::ZeroImport(zero_import) => {
            settle_zero_import(download, &tick, zero_import, zero_progress).await;
        }
        Settle::Defer => tracing::debug!(
            external_id = %external_id,
            "music import loop left a completed download for the next tick: its settle needs a read that failed",
        ),
    }
}

async fn settle_zero_import(
    download: &CompletedDownload<'_>,
    tick: &ImportTick<'_>,
    zero_import: ZeroImport,
    zero_progress: &mut ZeroProgressTracker,
) {
    let key = download.key();
    log_zero_import(download, tick, zero_progress).await;
    match zero_import {
        ZeroImport::Count => {
            zero_progress.note(key);
        }
        ZeroImport::RetireStuck { reason, album_id } => {
            log_refused_files(download, tick, album_id).await;
            retire_drained_download(
                download,
                tick.claim.record(),
                reason,
                Some(MatcherVerdict { album_id }),
            )
            .await;
            zero_progress.clear(&key);
        }
        ZeroImport::Reset => zero_progress.clear(&key),
        ZeroImport::UntargetedBatch => {
            zero_progress.clear(&key);
            retire_stale_untargeted_batch(download, tick.claim.record()).await;
        }
    }
}

// Each read at most once.
async fn pass_facts(
    download: &CompletedDownload<'_>,
    tick: &ImportTick<'_>,
    zero_progress: &ZeroProgressTracker,
) -> PassFacts {
    let storage = download.collaborators.storage();
    let target = match (open_album_grab(tick.claim), tick.hint.album_id) {
        (Some(claimed), _) => PassTarget::OpenAlbum(album_facts(storage, claimed.target_id).await),
        (None, Some(album_id)) => PassTarget::TerminalAlbum(album_facts(storage, album_id).await),
        (None, None) => PassTarget::Untargeted,
    };
    let transfer = match &download.item.state {
        QueueState::PartiallyCompleted { failures } => Some(TransferFacts {
            failures: *failures,
            newest_grab: tick.claim.record().map(|grab| grab.status),
            remove_failed: remove_failed_enabled(storage).await,
        }),
        _ => None,
    };
    PassFacts {
        imported: tick
            .outcomes
            .iter()
            .filter(|outcome| outcome.landed_album_id().is_some())
            .count(),
        already_held: already_held(tick.outcomes),
        stuck_reason: DrainReason::for_stuck_download(tick.outcomes),
        target,
        transfer,
        zero_progress_ticks: zero_progress.next(&download.key()),
    }
}

// The settle table: one row per way a pass can settle, in the order the rows
// are tried. A row that needs a fact storage could not read answers `Defer`.
fn decide(facts: &PassFacts) -> Settle {
    match facts.transfer_failure() {
        Fact::Unknown => Settle::Defer,
        Fact::Known(retired) => facts
            .landed_or_gone(retired)
            .or_else(|| retired.map(Settle::RetireTransferFailed))
            .or_else(|| facts.already_held_settle())
            .or_else(|| facts.partial_settle())
            .unwrap_or_else(|| facts.zero_import_settle()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fact<T> {
    Known(T),
    Unknown,
}

impl<T> Fact<T> {
    fn map<U, F>(self, f: F) -> Fact<U>
    where
        F: FnOnce(T) -> U,
    {
        match self {
            Self::Known(value) => Fact::Known(f(value)),
            Self::Unknown => Fact::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AlbumFacts {
    id: i64,
    gone: Fact<bool>,
    wants_tracks: Fact<bool>,
}

// The three downloads a pass can settle: one an open album grab claims, one
// whose album grab already ended (walked again to drain it), and one no album
// grab names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PassTarget {
    OpenAlbum(AlbumFacts),
    TerminalAlbum(AlbumFacts),
    Untargeted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransferFacts {
    failures: TransferFailures,
    newest_grab: Option<GrabStatus>,
    remove_failed: Fact<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PassFacts {
    imported: usize,
    already_held: bool,
    stuck_reason: DrainReason,
    target: PassTarget,
    transfer: Option<TransferFacts>,
    zero_progress_ticks: u32,
}

impl PassFacts {
    // A partly transferred batch behind an open album grab retires now unless
    // its files are in the library (landed now, or on a pass that deferred)
    // and its album wants no more; one behind no open album grab retires only
    // when it landed nothing and its grab is still open.
    fn transfer_failure(&self) -> Fact<Option<TransferFacts>> {
        let Some(transfer) = self.transfer else {
            return Fact::Known(None);
        };
        match self.target {
            PassTarget::OpenAlbum(_) if self.imported == 0 && !self.already_held => {
                Fact::Known(Some(transfer))
            }
            PassTarget::OpenAlbum(album) => {
                album.wants_tracks.map(|wants| wants.then_some(transfer))
            }
            PassTarget::TerminalAlbum(_) | PassTarget::Untargeted if self.imported == 0 => {
                Fact::Known((transfer.newest_grab == Some(GrabStatus::Grabbed)).then_some(transfer))
            }
            PassTarget::TerminalAlbum(_) | PassTarget::Untargeted => Fact::Known(None),
        }
    }

    fn landed_or_gone(&self, retired: Option<TransferFacts>) -> Option<Settle> {
        match self.target {
            _ if 0 < self.imported && retired.is_none() => Some(Settle::Finalize),
            PassTarget::OpenAlbum(album) if self.imported == 0 => match album.gone {
                Fact::Known(false) => None,
                Fact::Known(true) => Some(Settle::SkipGoneAlbum),
                Fact::Unknown => Some(Settle::Defer),
            },
            PassTarget::OpenAlbum(_) | PassTarget::TerminalAlbum(_) | PassTarget::Untargeted => {
                None
            }
        }
    }

    // An open grab whose files the library already holds finalizes once its
    // album wants no more tracks.
    fn already_held_settle(&self) -> Option<Settle> {
        match self.target {
            PassTarget::OpenAlbum(album) if self.already_held => match album.wants_tracks {
                Fact::Known(true) => None,
                Fact::Known(false) => Some(Settle::Finalize),
                Fact::Unknown => Some(Settle::Defer),
            },
            PassTarget::OpenAlbum(_) | PassTarget::TerminalAlbum(_) | PassTarget::Untargeted => {
                None
            }
        }
    }

    fn partial_settle(&self) -> Option<Settle> {
        self.transfer.and_then(
            |transfer| match (transfer.remove_failed, transfer.newest_grab) {
                (Fact::Known(false), _) => Some(Settle::LeaveOnClient),
                (Fact::Known(true), Some(GrabStatus::Failed)) => Some(Settle::RemoveRetiredBatch),
                (Fact::Known(true), _) => None,
                (Fact::Unknown, _) => Some(Settle::Defer),
            },
        )
    }

    // Only an album that still wants tracks can hold a download stuck.
    fn zero_import_settle(&self) -> Settle {
        let album = match self.target {
            PassTarget::OpenAlbum(album) | PassTarget::TerminalAlbum(album) => album,
            PassTarget::Untargeted => return Settle::ZeroImport(ZeroImport::UntargetedBatch),
        };
        match album.wants_tracks {
            Fact::Known(true) if ZERO_PROGRESS_RETIRE_TICKS <= self.zero_progress_ticks => {
                Settle::ZeroImport(ZeroImport::RetireStuck {
                    reason: self.stuck_reason,
                    album_id: album.id,
                })
            }
            Fact::Known(true) => Settle::ZeroImport(ZeroImport::Count),
            Fact::Known(false) => Settle::ZeroImport(ZeroImport::Reset),
            Fact::Unknown => Settle::Defer,
        }
    }
}

// How a pass settles. `Defer` writes nothing, removes nothing and leaves the
// zero-progress count as it was, so the next tick judges the download again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settle {
    Finalize,
    SkipGoneAlbum,
    RetireTransferFailed(TransferFacts),
    LeaveOnClient,
    RemoveRetiredBatch,
    ZeroImport(ZeroImport),
    Defer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZeroImport {
    Count,
    RetireStuck { reason: DrainReason, album_id: i64 },
    Reset,
    UntargetedBatch,
}

// Unmonitoring at the cutoff waits until the whole download has landed, so no
// file of it is refused for the album going unmonitored.
async fn finalize_pass(download: &CompletedDownload<'_>, tick: &ImportTick<'_>) {
    let CompletedDownload {
        collaborators,
        download_client,
        item,
        now,
    } = *download;
    tracing::debug!(
        external_id = %item.handle.external_id,
        files = tick.outcomes.len(),
        "music import loop processed completed download",
    );
    let handle = &item.handle;
    let grab = tick.claim.record();
    let fully_landed = record_album_gap_failures(collaborators.storage(), grab, now);
    let flipped = crate::acquire::shared::finalize_imported(
        collaborators.storage(),
        LOOP_KIND,
        download_client,
        &handle.external_id,
        grab.and_then(|grab| grab.media_target),
        now,
        fully_landed,
    )
    .await;
    if flipped && let Some(album_id) = tick.hint.album_id {
        stamp_matcher_verdict(collaborators.storage(), handle, album_id).await;
    }
    if open_album_grab(tick.claim).is_some() {
        for album_id in landed_album_ids(tick.outcomes) {
            crate::acquire::auto_unmonitor::after_album_import(
                collaborators.storage(),
                album_id,
                now,
            )
            .await;
        }
    }
}

fn already_held(outcomes: &[cider_import::music::MusicImportOutcome]) -> bool {
    outcomes.iter().any(|outcome| {
        matches!(
            outcome,
            cider_import::music::MusicImportOutcome::SkippedIdentical { .. }
        )
    }) && !outcomes.iter().any(|outcome| {
        matches!(
            outcome,
            cider_import::music::MusicImportOutcome::Conflict { .. }
        )
    })
}

async fn current_holds<'h>(
    storage: &Storage,
    download_client_id: i64,
    holds: &'h [cider_storage::HeldDownload],
) -> HashSet<&'h str> {
    let mut current = HashSet::new();
    for hold in holds {
        let superseded = match storage
            .grab_history()
            .by_client_handle(download_client_id, &hold.external_id)
            .await
        {
            Ok(newest) => newest.is_some_and(|grab| grab.id != hold.grab_id),
            Err(err) => {
                tracing::warn!(external_id = %hold.external_id, error = %err, "music import loop could not read the grab of a held download; keeping it until a later tick");
                continue;
            }
        };
        // A newer grab on the handle ends the hold and keeps the download, which
        // is judged for that grab instead.
        if !superseded {
            current.insert(hold.external_id.as_str());
            continue;
        }
        match storage
            .download_holds()
            .release(download_client_id, &hold.external_id)
            .await
        {
            Ok(()) => tracing::info!(
                external_id = %hold.external_id,
                "music import loop ended the hold of a download a newer grab claims",
            ),
            Err(err) => {
                tracing::warn!(external_id = %hold.external_id, error = %err, "music import loop could not end the hold of a download a newer grab claims; trying again next tick");
            }
        }
    }
    current
}

async fn sweep_unlocked_held_download(
    collaborators: &Arc<MusicCollaborators>,
    download_client: &dyn DownloadClient,
    item: &QueueItem,
) {
    let lock = collaborators
        .download_locks
        .lock_for(DownloadKey::of_item(item));
    let Ok(_guard) = lock.try_lock() else {
        tracing::debug!(
            external_id = %item.handle.external_id,
            "music import loop left a held download a manual import is reading for the next tick",
        );
        return;
    };
    sweep_held_download(collaborators.storage(), download_client, &item.handle).await;
}

async fn sweep_held_download(
    storage: &Storage,
    download_client: &dyn DownloadClient,
    handle: &DownloadHandle,
) {
    let external_id = handle.external_id.as_str();
    if let Err(err) = cider_search::remove_from_client(storage, download_client, handle, true).await
    {
        tracing::warn!(external_id = %external_id, error = %err, "music import loop could not remove a held download; retrying next tick");
        return;
    }
    if let Err(err) = storage
        .download_holds()
        .release(handle.client_id.row(), external_id)
        .await
    {
        // Only logged: the removed download no longer reaches the loop.
        tracing::warn!(external_id = %external_id, error = %err, "music import loop removed a held download but could not end its hold");
    }
    tracing::info!(
        external_id = %external_id,
        "music import loop removed a held refused download with its files",
    );
}

async fn release_vanished_holds(
    storage: &Storage,
    download_client_id: i64,
    holds: &[cider_storage::HeldDownload],
    items: &[QueueItem],
) {
    let listed: HashSet<&str> = items
        .iter()
        .map(|item| item.handle.external_id.as_str())
        .collect();
    for hold in holds
        .iter()
        .filter(|hold| !listed.contains(hold.external_id.as_str()))
    {
        if let Err(err) = storage
            .download_holds()
            .release(download_client_id, &hold.external_id)
            .await
        {
            tracing::warn!(external_id = %hold.external_id, error = %err, "music import loop could not end the hold of a download no longer on its client");
        }
    }
}

// It reads as completed, so the reconciler's sweep of errored batches whose
// grab retired never sees it.
async fn remove_retired_partial_batch(
    storage: &Storage,
    download_client: &dyn DownloadClient,
    handle: &DownloadHandle,
) {
    match cider_search::remove_from_client(storage, download_client, handle, true).await {
        Ok(()) => tracing::info!(
            external_id = %handle.external_id,
            "music import loop removed a partly refused batch whose grab had already retired",
        ),
        Err(err) => tracing::warn!(
            external_id = %handle.external_id,
            error = %err,
            "music import loop could not remove a partly refused batch whose grab had already retired; retrying next tick",
        ),
    }
}

fn album_hint(claim: &LoopClaim) -> Option<cider_import::music::AlbumMatchHint> {
    match claim {
        LoopClaim::Claim(claimed) => Some(cider_import::music::AlbumMatchHint {
            album_id: Some(claimed.target_id),
            grab_id: Some(claimed.record.id),
        }),
        LoopClaim::Untargeted(_) => Some(cider_import::music::AlbumMatchHint {
            album_id: None,
            grab_id: None,
        }),
        // Still this loop's to drain: nothing else drops a dead transfer off the
        // client once its grab is no longer open. The retirement needs an open
        // grab and the conflict write is idempotent, so a re-walk writes no
        // history; a file it re-adopts is stored unlinked, with no grab row.
        LoopClaim::Terminal(ended) => Some(cider_import::music::AlbumMatchHint {
            album_id: Some(ended.target_id),
            grab_id: None,
        }),
        LoopClaim::Skip => None,
    }
}

fn open_album_grab(claim: &LoopClaim) -> Option<&ClaimedGrab> {
    match claim {
        LoopClaim::Claim(claimed) => Some(claimed),
        LoopClaim::Untargeted(_) | LoopClaim::Terminal(_) | LoopClaim::Skip => None,
    }
}

// Nothing else would ever close this grab: the reconciler leaves a completed
// batch, and the zero-progress retirement needs an album.
async fn retire_stale_untargeted_batch(
    download: &CompletedDownload<'_>,
    grab: Option<&GrabRecord>,
) {
    let external_id = download.item.handle.external_id.as_str();
    if download.item.state != QueueState::Completed
        || !cider_download::is_soulseek_handle(external_id)
    {
        return;
    }
    let stale = grab.is_some_and(|grab| {
        matches!(grab.status, GrabStatus::Grabbed)
            && UNTARGETED_IMPORT_GRACE_SECS <= download.now.as_second() - grab.grabbed_at
    });
    if stale {
        retire_drained_download(
            download,
            grab,
            DrainReason::UntargetedUnimported {
                remove_failed: remove_failed_enabled(download.collaborators.storage()).await,
            },
            None,
        )
        .await;
    }
}

// The artists of the albums `outcomes` landed files on; an artist that cannot be
// read is logged and left out.
async fn changed_artists(
    storage: &Storage,
    outcomes: &[cider_import::music::MusicImportOutcome],
) -> BTreeSet<i64> {
    let albums: Vec<i64> = landed_album_ids(outcomes).into_iter().collect();
    if albums.is_empty() {
        return BTreeSet::new();
    }
    match storage.albums().artists_for(&albums).await {
        Ok(artists) => albums
            .iter()
            .filter_map(|album| artists.get(album).copied())
            .collect(),
        Err(err) => {
            tracing::warn!(error = %err, "resolve the artists of an imported album");
            BTreeSet::new()
        }
    }
}

// An album grab that gave a track its file brought what the album's searches
// look for; a replacement of a held file did not, and an item grab never
// touches the album's count.
async fn start_empty_searches_again(
    storage: &Storage,
    album_id: i64,
    outcomes: &[MusicImportOutcome],
) {
    let filled = outcomes.iter().any(|outcome| {
        matches!(outcome, MusicImportOutcome::Imported { album_id: landed, .. } if *landed == album_id)
    });
    if filled && let Err(err) = storage.albums().reset_empty_search_cycles(album_id).await {
        tracing::warn!(album_id, error = %err, "music import loop could not start an album's count of empty searches again");
    }
}

fn landed_album_ids(
    outcomes: &[cider_import::music::MusicImportOutcome],
) -> std::collections::BTreeSet<i64> {
    outcomes
        .iter()
        .filter_map(MusicImportOutcome::landed_album_id)
        .collect()
}

// The grab is flipped to `imported`, so the reconciler never retires it: a wanted
// track still without a file gets its `Failed` row here, or the backoff never
// counts the miss. Whether the album fully landed, the removal gate, comes from
// the same write, so the two never disagree; any failure reads as not landed.
pub async fn record_album_gap_failures(
    storage: &Storage,
    grab: Option<&GrabRecord>,
    now: Timestamp,
) -> bool {
    let Some((grab, target)) = grab.and_then(|grab| {
        grab.media_target
            .filter(|target| target.kind == GrabTargetKind::Album)
            .map(|target| (grab, target))
    }) else {
        return false;
    };
    let has_wanted_tracks = match storage.tracks().wanted_by_album(target.id).await {
        Ok(tracks) => !tracks.is_empty(),
        Err(err) => {
            tracing::warn!(grab_id = grab.id, error = %err, "music import loop could not read album tracks for gap failures");
            return false;
        }
    };
    match record_open_track_failures(storage, target.id, grab, now).await {
        Ok(written) => has_wanted_tracks && written == 0,
        Err(err) => {
            tracing::warn!(grab_id = grab.id, error = %err, "music import loop could not record the album-gap failures");
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainReason {
    // Its content path was deleted outside cider (ENOENT) before the import ran.
    SourceGone,
    // No new file for `ZERO_PROGRESS_RETIRE_TICKS` ticks while its album wanted
    // tracks, its last pass refusing a file for a reason other than track matching.
    ZeroProgress,
    // As `ZeroProgress`, but the last pass refused every file by track matching:
    // the release does not match the album (a wrong edition, say).
    Unmatched,
    // As `Unmatched`, with at least one file refused for lying far from every
    // length MusicBrainz lists for the track at its own number.
    LengthRefused,
    // Its files will never import, so the release is blocklisted for good.
    NoImportableAudio,
    // A Soulseek batch ended with files its peer did not deliver; the files
    // that arrived had their import pass. The peer and folder are blocklisted.
    TransferFailed {
        failures: TransferFailures,
        remove_failed: Fact<bool>,
    },
    // A batch with no library target that landed nothing within the grace; most
    // likely its album is not in the library, and one added later may want it.
    UntargetedUnimported {
        remove_failed: Fact<bool>,
    },
}

impl DrainReason {
    fn for_stuck_download(outcomes: &[MusicImportOutcome]) -> Self {
        let refused_by_track_matching = !outcomes.is_empty()
            && outcomes.iter().all(|outcome| {
                matches!(
                    outcome,
                    MusicImportOutcome::NoTrackMatch { .. }
                        | MusicImportOutcome::LengthRefused { .. }
                )
            });
        let refused_on_length = outcomes
            .iter()
            .any(|outcome| matches!(outcome, MusicImportOutcome::LengthRefused { .. }));
        match (refused_by_track_matching, refused_on_length) {
            (true, true) => Self::LengthRefused,
            (true, false) => Self::Unmatched,
            (false, _) => Self::ZeroProgress,
        }
    }

    // The leg's only durable record of why a download retired: `track_history`
    // has no reason column.
    fn stored(self) -> FailureReason {
        match self {
            Self::SourceGone => FailureReason::SourceGone,
            Self::ZeroProgress => FailureReason::NothingNew,
            Self::Unmatched => FailureReason::NoTrackMatch,
            Self::LengthRefused => FailureReason::LengthRefused,
            Self::NoImportableAudio => FailureReason::NoAudioFile,
            Self::TransferFailed { failures, .. } => {
                FailureReason::TransferFailed(failures.to_string())
            }
            Self::UntargetedUnimported { .. } => FailureReason::NoLibraryTitle,
        }
    }

    // A release that brought its album nothing new is the matcher's verdict; one
    // holding no importable file never will hold one; a peer that would not
    // deliver all of it may deliver another time.
    const fn blocklist_kind(self) -> Option<BlocklistKind> {
        match self {
            Self::Unmatched | Self::LengthRefused | Self::ZeroProgress => {
                Some(BlocklistKind::Matcher {
                    version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                })
            }
            Self::NoImportableAudio => Some(BlocklistKind::Permanent),
            Self::TransferFailed { .. } => Some(BlocklistKind::Temporary),
            Self::SourceGone | Self::UntargetedUnimported { .. } => None,
        }
    }

    // A copy that matched nothing or brought nothing new is one more search that
    // found the album nothing.
    const fn found_the_album_nothing(self) -> bool {
        matches!(
            self,
            Self::ZeroProgress | Self::Unmatched | Self::LengthRefused
        )
    }

    // A peer that did not deliver is no reason to hold the album back from its
    // next search, so its still file-less tracks get no `Failed` rows.
    const fn delays_the_album(self) -> bool {
        !matches!(self, Self::TransferFailed { .. })
    }

    // A transfer-failed or untargeted retirement leaves its client only while
    // `remove_failed_from_client` reads on.
    fn removes_from_client(self) -> bool {
        match self {
            Self::TransferFailed { remove_failed, .. }
            | Self::UntargetedUnimported { remove_failed } => remove_failed == Fact::Known(true),
            Self::SourceGone
            | Self::ZeroProgress
            | Self::Unmatched
            | Self::LengthRefused
            | Self::NoImportableAudio => true,
        }
    }
}

struct MatcherVerdict {
    album_id: i64,
}

struct ImportTick<'tick> {
    pipeline: &'tick cider_import::music::MusicImportPipeline<'tick>,
    hint: &'tick cider_import::music::AlbumMatchHint,
    outcomes: &'tick [cider_import::music::MusicImportOutcome],
    // Its row is what every step of the pass acts on, whatever other grab lies
    // on the handle.
    claim: &'tick LoopClaim,
}

// no_track_match counts the files that resolved no album or no track slot.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ZeroImportReasons {
    no_track_match: usize,
    length_refused: usize,
    held_track: usize,
    competing_claim: usize,
    conflict: usize,
    skipped_identical: usize,
    imported: usize,
}

impl ZeroImportReasons {
    fn tally(outcomes: &[cider_import::music::MusicImportOutcome]) -> Self {
        use cider_import::music::MusicImportOutcome as Outcome;
        let mut reasons = Self::default();
        for outcome in outcomes {
            match outcome {
                Outcome::Imported { .. } | Outcome::Replaced { .. } => reasons.imported += 1,
                Outcome::SkippedIdentical { .. } => reasons.skipped_identical += 1,
                Outcome::Conflict { .. } => reasons.conflict += 1,
                Outcome::NoTrackMatch { .. } => reasons.no_track_match += 1,
                Outcome::LengthRefused { .. } => reasons.length_refused += 1,
                Outcome::ContestedSlot { held: true, .. } => reasons.held_track += 1,
                Outcome::ContestedSlot { held: false, .. } => reasons.competing_claim += 1,
                Outcome::SkippedNonUtf8Path { .. }
                | Outcome::RemovedAsCopy { .. }
                | Outcome::RecordedOnAnotherAlbum { .. }
                | Outcome::TaggedForAnotherAlbum { .. } => {}
            }
        }
        reasons
    }
}

impl std::fmt::Display for ZeroImportReasons {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no_track_match={} length_refused={} held_track={} competing_claim={} conflict={} \
             skipped_identical={} imported={}",
            self.no_track_match,
            self.length_refused,
            self.held_track,
            self.competing_claim,
            self.conflict,
            self.skipped_identical,
            self.imported,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ZeroImportResult {
    files: usize,
    reasons: ZeroImportReasons,
}

/// How many ticks in a row each completed download, keyed by its client and
/// handle, imported nothing, the zero-import result last logged for it and
/// since when MusicBrainz has not answered for its tracks' lengths; held in
/// memory, so a restart starts every count and wait over and logs each result
/// again.
#[derive(Debug, Default)]
pub struct ZeroProgressTracker {
    counts: HashMap<DownloadKey, u32>,
    logged: HashMap<DownloadKey, ZeroImportResult>,
    unanswered_since: HashMap<DownloadKey, Unanswered>,
}

impl ZeroProgressTracker {
    // Records `result` as the download's last logged one, answering whether it
    // differs from the one logged before.
    fn zero_import_changed(&mut self, download: DownloadKey, result: ZeroImportResult) -> bool {
        self.logged
            .insert(download, result)
            .is_none_or(|logged| logged != result)
    }

    fn note(&mut self, download: DownloadKey) -> u32 {
        let counter = self.counts.entry(download).or_default();
        *counter += 1;
        *counter
    }

    fn next(&self, download: &DownloadKey) -> u32 {
        self.counts.get(download).map_or(1, |count| count + 1)
    }

    fn clear(&mut self, download: &DownloadKey) {
        self.counts.remove(download);
    }

    // Past the wait since MusicBrainz first failed to answer for the download,
    // its files are judged on their tracks' stored lengths alone from then on.
    fn listings<'source>(
        &self,
        download: &DownloadKey,
        source: &'source dyn TrackListings,
        now: Timestamp,
    ) -> Listings<'source> {
        match self.unanswered_since.get(download) {
            Some(unanswered)
                if LISTINGS_WAIT_SECS <= now.as_second() - unanswered.since.as_second() =>
            {
                Listings::StoredOnly
            }
            Some(_) | None => Listings::Ask(source),
        }
    }

    // Records that MusicBrainz did not answer for the download, warning once
    // per run of such ticks.
    fn listings_unanswered(
        &mut self,
        download: DownloadKey,
        external_id: &str,
        err: &MetadataError,
        now: Timestamp,
    ) {
        match self.unanswered_since.entry(download) {
            Entry::Occupied(_) => tracing::debug!(
                external_id = %external_id,
                error = %err,
                "music import loop still waits for MusicBrainz to answer for a download's tracks' lengths",
            ),
            Entry::Vacant(entry) => {
                entry.insert(Unanswered {
                    since: now,
                    judged_alone: false,
                });
                tracing::warn!(
                    external_id = %external_id,
                    error = %err,
                    "music import loop left a download for a later tick: MusicBrainz did not answer for its tracks' lengths",
                );
            }
        }
    }

    // Notes a judged pass: one MusicBrainz answered ends the run of unanswered
    // ticks, one the stored lengths alone judged keeps it; either says so once.
    fn listings_answered(
        &mut self,
        download: &DownloadKey,
        external_id: &str,
        listings: Listings<'_>,
    ) {
        let first = match listings {
            Listings::Ask(_) => self.unanswered_since.remove(download).is_some(),
            Listings::StoredOnly => self
                .unanswered_since
                .get_mut(download)
                .is_some_and(|unanswered| !std::mem::replace(&mut unanswered.judged_alone, true)),
        };
        if first {
            tracing::info!(
                external_id = %external_id,
                stored_lengths_alone = matches!(listings, Listings::StoredOnly),
                "music import loop judged a download MusicBrainz had not answered for",
            );
        }
    }

    // Keeps the maps bounded across ticks.
    fn retain_client(&mut self, client: DownloadClientId, live: &HashSet<DownloadKey>) {
        let listed = |download: &DownloadKey| !download.is_on(client) || live.contains(download);
        self.counts.retain(|download, _| listed(download));
        self.logged.retain(|download, _| listed(download));
        self.unanswered_since.retain(|download, _| listed(download));
    }
}

#[derive(Debug, Clone, Copy)]
struct Unanswered {
    since: Timestamp,
    judged_alone: bool,
}

// An album wants tracks while it is monitored and a wanted track has no file;
// an optional track (not on the standard edition) does not count.
async fn album_facts(storage: &Storage, album_id: i64) -> AlbumFacts {
    let (gone, wants_tracks) = match storage.albums().by_id(album_id).await {
        Ok(Some(album)) if album.monitored => {
            match storage.tracks().wanted_without_file(album_id).await {
                Ok(without_file) => (Fact::Known(false), Fact::Known(!without_file.is_empty())),
                Err(err) => {
                    tracing::warn!(album_id, error = %err, "music import loop could not read the album's tracks without a file; a settle that needs them waits for the next tick");
                    (Fact::Known(false), Fact::Unknown)
                }
            }
        }
        Ok(Some(_)) => (Fact::Known(false), Fact::Known(false)),
        Ok(None) => (Fact::Known(true), Fact::Known(false)),
        Err(err) => {
            tracing::warn!(album_id, error = %err, "music import loop could not read the album; a settle that needs it waits for the next tick");
            (Fact::Unknown, Fact::Unknown)
        }
    };
    AlbumFacts {
        id: album_id,
        gone,
        wants_tracks,
    }
}

async fn log_refused_files(download: &CompletedDownload<'_>, tick: &ImportTick<'_>, album_id: i64) {
    let external_id = download.item.handle.external_id.as_str();
    let refused: Vec<&Path> = tick
        .outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            cider_import::music::MusicImportOutcome::NoTrackMatch { source } => {
                Some(Path::new(source.as_str()))
            }
            _ => None,
        })
        .collect();
    // Every title comes from outside cider (a peer, a tracker, MusicBrainz), so
    // each goes through `log_excerpt`.
    let file_name_of = |source: &Path| {
        cider_common::redact::log_excerpt(
            &source
                .file_stem()
                .map(|stem| stem.to_string_lossy())
                .unwrap_or_default(),
        )
    };
    for source in &refused {
        let file_name = file_name_of(source);
        match tick.pipeline.explain_refusal(source, album_id).await {
            Ok(refusal) => {
                let excerpt = |title: Option<&str>| {
                    title.map_or_else(String::new, cider_common::redact::log_excerpt)
                };
                tracing::info!(
                    external_id = %external_id,
                    album_id,
                    disc = refusal.disc,
                    track = refusal.track,
                    tag_title = %excerpt(refusal.tag_title.as_deref()),
                    filename_title = %file_name,
                    slot_title = %excerpt(refusal.slot_title.as_deref()),
                    reason = %refusal.reason.label(),
                    "music import loop refused a file of a retiring download",
                );
            }
            Err(err) => {
                tracing::info!(
                    external_id = %external_id,
                    album_id,
                    filename_title = %file_name,
                    error = %cider_common::redact::log_excerpt(&err.to_string()),
                    "music import loop refused a file of a retiring download and could not say why",
                );
            }
        }
    }
    for outcome in tick.outcomes {
        if let MusicImportOutcome::LengthRefused {
            track_id,
            source,
            file_ms,
            track_ms,
            ..
        } = outcome
        {
            tracing::info!(
                external_id = %external_id,
                album_id,
                track_id,
                filename_title = %file_name_of(Path::new(source)),
                file_length_ms = file_ms,
                track_length_ms = track_ms,
                reason = "the file lies at its own track number more than 10 s from every length MusicBrainz lists for the track",
                "music import loop refused a file of a retiring download",
            );
        }
    }
}

// Best-effort: a failed write only leaves the release grabbable again.
async fn stamp_matcher_verdict(storage: &Storage, handle: &DownloadHandle, album_id: i64) {
    if let Err(err) = storage
        .grab_history()
        .stamp_matcher_version(
            handle.client_id.row(),
            &handle.external_id,
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
    {
        tracing::warn!(external_id = %handle.external_id, error = %err, "music import loop could not record the matcher's verdict on a download; the search may grab the same release again");
    }
}

// `info`, not `warn`: a zero-import tick is not yet an error; the loop may
// retire the download later. Logged only when the result differs from the one
// last logged for the download, since an untargeted download repeats it every
// tick for as long as its client lists it.
async fn log_zero_import(
    download: &CompletedDownload<'_>,
    tick: &ImportTick<'_>,
    zero_progress: &mut ZeroProgressTracker,
) {
    let external_id = download.item.handle.external_id.as_str();
    let album_id = tick.hint.album_id;
    let result = ZeroImportResult {
        files: tick.outcomes.len(),
        reasons: ZeroImportReasons::tally(tick.outcomes),
    };
    if !zero_progress.zero_import_changed(download.key(), result) {
        return;
    }
    let album_title = match album_id {
        Some(id) => download
            .collaborators
            .storage()
            .albums()
            .by_id(id)
            .await
            .ok()
            .flatten()
            .map(|album| album.title),
        None => None,
    };
    tracing::info!(
        external_id = %external_id,
        album_id = ?album_id,
        album = ?album_title,
        files = result.files,
        reasons = %result.reasons,
        "music import loop imported no new files from a completed download",
    );
}

// The client record is dropped only once the storage side has committed: an
// open grab whose transfer is gone would block its album's search for good.
async fn retire_drained_download(
    download: &CompletedDownload<'_>,
    grab: Option<&GrabRecord>,
    reason: DrainReason,
    verdict: Option<MatcherVerdict>,
) {
    let CompletedDownload {
        collaborators,
        download_client,
        item,
        now,
    } = *download;
    let storage = collaborators.storage();
    let external_id = item.handle.external_id.as_str();
    let mut blocklisted = false;
    if let Some(grab) = grab.filter(|grab| matches!(grab.status, GrabStatus::Grabbed)) {
        if let Some(kind) = reason.blocklist_kind() {
            match storage
                .blocklist()
                .insert_for_grab(grab, reason.stored(), now.as_second(), kind)
                .await
            {
                Ok(written) => blocklisted = written,
                Err(err) => {
                    tracing::warn!(external_id = %external_id, reason = %reason.stored(), error = %err, "music import loop could not blocklist a retired release; leaving the client record for a retry");
                    return;
                }
            }
        }
        if let Some(target) = grab
            .media_target
            .as_ref()
            .filter(|target| reason.delays_the_album() && target.kind == GrabTargetKind::Album)
            && let Err(err) = record_open_track_failures(storage, target.id, grab, now).await
        {
            tracing::warn!(album_id = target.id, error = %err, "music import loop could not record a drained grab's child failures");
        }
        if let Err(err) = storage
            .grab_history()
            .fail_by_client_handle(
                item.handle.client_id.row(),
                external_id,
                reason.stored(),
                now.as_second(),
            )
            .await
        {
            tracing::warn!(external_id = %external_id, error = %err, "music import loop could not flip a drained grab to failed; leaving the client record for a retry");
            return;
        }
        if let Some(target) = grab.media_target.as_ref().filter(|target| {
            reason.found_the_album_nothing() && target.kind == GrabTargetKind::Album
        }) && let Err(err) = storage.albums().count_empty_search_cycle(target.id).await
        {
            tracing::warn!(album_id = target.id, error = %err, "music import loop could not count a retired grab as an empty search");
        }
    }
    if let Some(verdict) = &verdict {
        stamp_matcher_verdict(storage, &item.handle, verdict.album_id).await;
    }
    let disposal = if reason.removes_from_client() {
        if let Err(err) =
            cider_search::remove_from_client(storage, download_client, &item.handle, true).await
        {
            tracing::warn!(external_id = %external_id, error = %err, "music import loop could not remove a drained download from the client");
        }
        "removed with its files"
    } else {
        "left on the client"
    };
    tracing::warn!(
        external_id = %external_id,
        reason = %reason.stored(),
        blocklisted,
        download = disposal,
        "music import loop retired an undrainable completed download",
    );
}

// Read from the reconcile settings row on every call, never cached.
async fn remove_failed_enabled(storage: &Storage) -> Fact<bool> {
    match storage.reconcile_settings().get().await {
        Ok(settings) => Fact::Known(settings.remove_failed_from_client),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "music import loop could not read reconcile_settings; leaving the failed download on the client this tick",
            );
            Fact::Unknown
        }
    }
}

// Written only while the grab, read earlier, still names the album: a delete
// since may have handed the album's id to another one.
async fn record_open_track_failures(
    storage: &Storage,
    album_id: i64,
    grab: &GrabRecord,
    now: Timestamp,
) -> Result<u64, StorageError> {
    storage
        .track_history()
        .record_album(
            album_id,
            AlbumTracks::WantedWithoutFile,
            &AlbumEntry {
                release_title: &grab.title,
                grab: EntryGrab::Linked(grab.id),
                created_at: now,
            },
        )
        .await
}

#[cfg(test)]
mod test;
