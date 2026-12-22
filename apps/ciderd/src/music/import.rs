use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{GrabStatus, GrabTargetKind, MediaType};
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
    fn label(self) -> String {
        match self {
            Self::SourceGone => {
                "completed download's source files were deleted outside cider".to_owned()
            }
            Self::ZeroProgress => {
                "completed download imported no new files across repeated ticks while its album still wanted tracks"
                    .to_owned()
            }
            Self::Unmatched => "completed download matched no track of its album".to_owned(),
            Self::LengthRefused => {
                "completed download landed no file: each matched no track of its album or lay more than 10 s from every length MusicBrainz lists for its track"
                    .to_owned()
            }
            Self::NoImportableAudio => {
                "completed download holds no audio file in a format cider imports".to_owned()
            }
            Self::TransferFailed { failures, .. } => failures.to_string(),
            Self::UntargetedUnimported { .. } => {
                "completed download with no library target imported nothing within a day of its grab"
                    .to_owned()
            }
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
    // Its row is what the settle facts, the untargeted grace and the
    // retirements act on; a finalizing pass's gap rows and removal gate still
    // read the newest grab on the handle.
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
                .insert_for_grab(grab, &reason.label(), now.as_second(), kind)
                .await
            {
                Ok(written) => blocklisted = written,
                Err(err) => {
                    tracing::warn!(external_id = %external_id, reason = %reason.label(), error = %err, "music import loop could not blocklist a retired release; leaving the client record for a retry");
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
                &reason.label(),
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
        reason = %reason.label(),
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};
    use tempfile::TempDir;

    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        GrabStatus, GrabTargetKind, MbId, MediaType, MetadataProfileKind, QualityTier, ReleaseType,
        Track,
    };
    use cider_events::NoopLibraryPublisher;
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage, track_file};
    use cider_storage::{
        ActivitySubject, BlocklistKind, GrabTarget, MatcherVersion, NewAlbum, NewArtist,
        NewDownloadClient, NewGrab, NewTrack, Storage,
    };
    use cider_test_support::FakeDownloadClient;
    use cider_test_support::activity_events::{StoredActivityEvent, activity_events};
    use cider_test_support::file_grab_link::{
        FileGrabLink, FileTable, file_grab_links, forget_file_row,
    };
    use cider_test_support::media_files;

    use cider_search::AdapterCache;

    use super::{DownloadKey, MusicCollaborators};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use cider_download::{
        DownloadClient, DownloadClientAuthKind, DownloadClientKind, DownloadHandle, QueueItem,
        QueueState, ReleaseUrl, TransferFailures, TransferOutcome,
    };
    use serde_json::{Value, json};
    use wiremock::matchers;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use crate::acquire::import_loop::ImportLeg as _;
    use crate::acquire::{ClientRouter as _, StoredClients};
    use crate::music::test::{
        ALBUM_RG, ARTIST_MBID, album_grab_id, collaborators, collaborators_with, custom_profile,
        event_capture, fake_provider, grab_of, grab_status, held_download, hold, insert_album_grab,
        instrumental_edition, mapped, provider_with_tracks, quiet_bus, refused_download,
        seed_artist_and_album, seed_populated_album, seeded_storage, track_meta, write_flac,
        write_plain_flac,
    };
    use crate::music::{manual_import, refresh::refresh_once};

    const SLSKD_FOLDER: &str = "Animals";

    const HIRES: &str = "hash-hires";

    const SLSKD_BATCH: &str = "slsk://peer/Animals";

    struct SoulseekAlbumGrab {
        storage: Storage,
        album_id: i64,
        folder: PathBuf,
        client: Arc<dyn DownloadClient>,
        collaborators: Arc<MusicCollaborators>,
        _slskd: MockServer,
        _dirs: (TempDir, TempDir, TempDir),
    }

    // Seed an artist with no album under its own root at `root_path`, so the
    // next artist row takes the next id.
    async fn seed_artist_without_albums(storage: &Storage, root_path: &Path) {
        let root_folder_id =
            test_util::seed_root_folder(storage, &root_path.to_string_lossy(), MediaType::Music)
                .await;
        let quality = storage
            .quality_profiles()
            .list()
            .await
            .expect("quality profiles")
            .first()
            .expect("a seeded quality profile")
            .id;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        storage
            .artists()
            .create(&test_util::new_artist(
                "Decoy",
                Placement {
                    root_folder_id,
                    quality_profile_id: quality,
                },
                metadata,
            ))
            .await
            .expect("decoy artist");
    }

    // Polls: the dispatcher delivers asynchronously.
    async fn imported_event_count(server: &wiremock::MockServer) -> usize {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let received = server
                    .received_requests()
                    .await
                    .expect("received requests recorded");
                if !received.is_empty() {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        server
            .received_requests()
            .await
            .expect("received requests recorded")
            .iter()
            .filter_map(|req| serde_json::from_slice::<serde_json::Value>(&req.body).ok())
            .filter(|e| e["type"].as_str() == Some("cider.media.imported.v1"))
            .count()
    }

    // The music twin of `tests/e2e_tv_import.rs`'s wired-import test, kept in the
    // crate because a binary crate has no `lib` target.
    #[tokio::test]
    async fn refresh_then_import_lands_files_and_emits_one_album_event() {
        let lib = TempDir::new().expect("library dir");
        let root = lib.path().to_string_lossy().into_owned();
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;

        let album_id = seed_artist_and_album(&storage, &root).await;
        assert!(
            storage
                .tracks()
                .by_album(album_id)
                .await
                .expect("tracks")
                .is_empty(),
            "the album starts track-less (the gap this wiring closes)",
        );

        let provider = provider_with_tracks(vec![
            track_meta(1, 1, "Pigs on the Wing 1"),
            track_meta(1, 2, "Dogs"),
            track_meta(1, 3, "Pigs (Three Different Ones)"),
        ]);
        let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let tracks = storage.tracks().by_album(album_id).await.expect("tracks");
        assert_eq!(3, tracks.len(), "the refresh trigger populated 3 tracks");

        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        for (n, title) in [
            (1u32, "Pigs on the Wing 1"),
            (2, "Dogs"),
            (3, "Pigs (Three Different Ones)"),
        ] {
            write_flac(
                &release.join(format!("{n:02} {title}.flac")),
                n,
                title,
                ALBUM_RG,
            );
        }

        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-animals", "Animals", release);
        let (server, bus, _disp) = event_capture().await;
        let collaborators = Arc::new(collaborators_with(
            &storage,
            provider,
            bus,
            cider_search::AdapterCache::default(),
        ));

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        for track in &tracks {
            let files = storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("files");
            assert_eq!(
                1,
                files.len(),
                "track {} got a file via the wired import",
                track.track_number,
            );
            assert!(
                std::path::Path::new(&files[0].path).exists(),
                "the file landed on disk",
            );
        }

        assert_eq!(
            1,
            imported_event_count(&server).await,
            "exactly one cider.media.imported.v1 for the album",
        );

        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_pass_reports_its_artist_changed_once() {
        let lib = TempDir::new().expect("library dir");
        let root = lib.path().to_string_lossy().into_owned();
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let decoy_root = TempDir::new().expect("decoy root");
        seed_artist_without_albums(&storage, decoy_root.path()).await;
        let album_id = seed_artist_and_album(&storage, &root).await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album read")
            .expect("the seeded album")
            .artist_id;
        assert_ne!(
            album_id, artist_id,
            "precondition: the album and its artist have different ids",
        );
        let provider = provider_with_tracks(vec![
            track_meta(1, 1, "Pigs on the Wing 1"),
            track_meta(1, 2, "Dogs"),
        ]);
        let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        for (n, title) in [(1u32, "Pigs on the Wing 1"), (2, "Dogs")] {
            write_flac(
                &release.join(format!("{n:02} {title}.flac")),
                n,
                title,
                ALBUM_RG,
            );
        }
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-animals", "Animals", release);
        let (_server, bus, _disp) = event_capture().await;
        let collaborators = Arc::new(collaborators_with(
            &storage,
            provider,
            bus,
            cider_search::AdapterCache::default(),
        ));

        let changed = super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            BTreeSet::from([artist_id]),
            changed,
            "a pass landing two tracks of one album reports the album's artist once",
        );
        storage.close().await;
    }

    // The music section the test Plex client carries.
    const MUSIC_SECTION: &str = "7";

    // The bundle refreshes the music section of the Plex client it was built
    // with, the one boot builds from the settings row.
    #[tokio::test]
    async fn an_import_refreshes_the_music_section_its_plex_client_carries() {
        let server = cider_test_support::mocks::plex_mock().await;
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        seed_artist_and_album(&storage, &lib.path().to_string_lossy()).await;
        let provider = provider_with_tracks(vec![track_meta(1, 1, "Dogs")]);
        let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let boot_plex = crate::movies::build_plex(
            &crate::config::PlexBlock {
                url: Some(server.uri()),
                token: Some(cider_common::config::SecretString::new(
                    "boot-token".to_owned(),
                )),
                movies_section: None,
                series_section: None,
                music_section: Some(MUSIC_SECTION.to_owned()),
            },
            cider_common::settings_validation::EgressPolicy::new(true),
        )
        .expect("the boot Plex block builds a client")
        .map(Arc::new);
        let (bus, _disp) = quiet_bus();
        let collaborators = Arc::new(MusicCollaborators::new(
            storage.clone(),
            Box::new(provider),
            bus,
            boot_plex,
            None,
            cider_search::AdapterCache::default(),
        ));

        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        write_flac(&release.join("01 Dogs.flac"), 1, "Dogs", ALBUM_RG);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-saved", "Animals", release);
        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            vec![format!("/library/sections/{MUSIC_SECTION}/refresh")],
            cider_test_support::mocks::plex_refreshed_section_paths(&server).await,
            "the import refreshes the music section of the bundle's Plex client",
        );
        storage.close().await;
    }

    // The bundle's Jellyfin client reaches the album import, so a landed album
    // asks Jellyfin to rescan its music library and nothing else.
    #[tokio::test]
    async fn an_import_with_a_live_jellyfin_client_refreshes_its_music_library() {
        let server = cider_test_support::mocks::jellyfin_mock().await;
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        seed_artist_and_album(&storage, &lib.path().to_string_lossy()).await;
        let provider = provider_with_tracks(vec![track_meta(1, 1, "Dogs")]);
        let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let live_jellyfin = crate::movies::build_jellyfin(
            &crate::config::JellyfinBlock {
                url: Some(server.uri()),
                api_key: Some(cider_common::config::SecretString::new(
                    cider_test_support::mocks::JELLYFIN_API_KEY.to_owned(),
                )),
            },
            cider_common::settings_validation::EgressPolicy::new(true),
        )
        .expect("the Jellyfin block builds")
        .map(Arc::new);
        let (bus, _disp) = quiet_bus();
        let collaborators = Arc::new(MusicCollaborators::new(
            storage.clone(),
            Box::new(provider),
            bus,
            None,
            live_jellyfin,
            cider_search::AdapterCache::default(),
        ));

        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        write_flac(&release.join("01 Dogs.flac"), 1, "Dogs", ALBUM_RG);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-jellyfin", "Animals", release);
        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            vec![format!(
                "/Items/{}/Refresh",
                cider_test_support::mocks::JELLYFIN_MUSIC_ITEM_ID
            )],
            cider_test_support::mocks::jellyfin_refreshed_item_paths(&server).await,
            "the import refreshes the Jellyfin music library once",
        );
        storage.close().await;
    }

    async fn seed_album_grab(
        storage: &Storage,
        root_id: i64,
        quality_id: i64,
        metadata_id: i64,
    ) -> (i64, i64, i64) {
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(MbId::try_from(ARTIST_MBID).expect("mbid")),
                ..test_util::new_artist(
                    "Artist",
                    Placement {
                        root_folder_id: root_id,
                        quality_profile_id: quality_id,
                    },
                    metadata_id,
                )
            })
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "Album".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("album");
        let make_track = |number: u16| NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: number,
            title: format!("Track {number}"),
            duration_ms: Some(200_000),
        };
        let track_a = storage
            .tracks()
            .create(&make_track(1))
            .await
            .expect("track a")
            .id;
        let track_b = storage
            .tracks()
            .create(&make_track(2))
            .await
            .expect("track b")
            .id;
        storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some("hash-album".to_owned()),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album.id,
                }),
                ..test_util::new_grab("rid-album", "Artist - Album", 100)
            })
            .await
            .expect("grab");
        (album.id, track_a, track_b)
    }

    #[tokio::test]
    async fn album_gap_failure_is_written_for_a_covered_but_unlanded_track() {
        // The grab flips to `imported`, so the reconciler never retires it: the
        // still-missing track's `Failed` row comes from the gap pass.
        use cider_core::TrackHistoryKind;

        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let metadata_id = custom_profile(
            &storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album],
        )
        .await;
        let (_album_id, track_a, track_b) =
            seed_album_grab(&storage, root_id, quality_id, metadata_id).await;
        // The import records the landed track's file before the gap pass.
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_a,
                "/music/a.flac".to_owned(),
                1,
                None,
                None,
                at(350),
            ))
            .await
            .expect("track a's file");
        record_gaps_of(&storage, "hash-album", at(400)).await;

        let failed_count = |track_id: i64| {
            let storage = &storage;
            async move {
                storage
                    .track_history()
                    .by_track(track_id)
                    .await
                    .expect("history")
                    .into_iter()
                    .filter(|row| row.kind == TrackHistoryKind::Failed)
                    .count()
            }
        };
        assert_eq!(
            0,
            failed_count(track_a).await,
            "the landed track gets no failure"
        );
        assert_eq!(
            1,
            failed_count(track_b).await,
            "the unlanded covered track gets a terminal failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn album_gap_failure_skips_a_track_that_already_has_a_file() {
        // A covered track that has its file (a byte-identical re-import, or a
        // conflict against its own earlier file) gets no `Failed` row: the trail
        // would lie and the backoff would earn a spurious credit.
        use cider_core::TrackHistoryKind;

        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let metadata_id = custom_profile(
            &storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album],
        )
        .await;
        let (_album_id, track_a, track_b) =
            seed_album_grab(&storage, root_id, quality_id, metadata_id).await;
        // Track A already has its file; the import landed nothing new (every
        // outcome was a skip/conflict carrying no track id).
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_a,
                "/music/Artist/Album/01 Track 1.flac".to_owned(),
                1,
                None,
                None,
                at(50),
            ))
            .await
            .expect("track file");

        record_gaps_of(&storage, "hash-album", at(400)).await;

        let failed_count = |track_id: i64| {
            let storage = &storage;
            async move {
                storage
                    .track_history()
                    .by_track(track_id)
                    .await
                    .expect("history")
                    .into_iter()
                    .filter(|row| row.kind == TrackHistoryKind::Failed)
                    .count()
            }
        };
        assert_eq!(
            0,
            failed_count(track_a).await,
            "a track with an existing file gets no failure",
        );
        assert_eq!(
            1,
            failed_count(track_b).await,
            "the genuinely file-less covered track still gets its failure",
        );
        storage.close().await;
    }

    async fn record_gaps_of(storage: &Storage, handle: &str, now: Timestamp) -> bool {
        let grab = storage
            .grab_history()
            .by_client_handle(1, handle)
            .await
            .expect("the grab reads");
        super::record_album_gap_failures(storage, grab.as_ref(), now).await
    }

    async fn failed_rows(storage: &Storage, track_id: i64) -> usize {
        storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("the track's history is readable")
            .into_iter()
            .filter(|row| row.kind == cider_core::TrackHistoryKind::Failed)
            .count()
    }

    #[tokio::test]
    async fn album_gap_failure_skips_an_optional_track_and_the_album_fully_lands() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let metadata_id = custom_profile(
            &storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album],
        )
        .await;
        let (album_id, track_a, track_b) =
            seed_album_grab(&storage, root_id, quality_id, metadata_id).await;
        storage
            .tracks()
            .mark_edition_extras(album_id, &[track_b], at(300))
            .await
            .expect("track b is marked optional");
        // The import records the landed track's file before the gap pass.
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_a,
                "/music/a.flac".to_owned(),
                1,
                None,
                None,
                at(350),
            ))
            .await
            .expect("track a's file");

        let fully_landed = record_gaps_of(&storage, "hash-album", at(400)).await;

        assert_eq!(
            (true, 0),
            (fully_landed, failed_rows(&storage, track_b).await),
            "an album whose only unlanded track is optional fully lands, and the optional \
             track earns no gap failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_missing_only_an_optional_track_does_not_qualify_a_zero_progress_retirement() {
        use super::{Fact, album_facts};

        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let metadata_id = custom_profile(
            &storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album],
        )
        .await;
        let (album_id, track_a, track_b) =
            seed_album_grab(&storage, root_id, quality_id, metadata_id).await;
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_a,
                "/music/Artist/Album/01 Track 1.flac".to_owned(),
                1,
                None,
                None,
                at(50),
            ))
            .await
            .expect("track a has its file");
        let open_before = album_facts(&storage, album_id).await.wants_tracks;
        storage
            .tracks()
            .mark_edition_extras(album_id, &[track_b], at(300))
            .await
            .expect("track b is marked optional");

        assert_eq!(
            (Fact::Known(true), Fact::Known(false)),
            (
                open_before,
                album_facts(&storage, album_id).await.wants_tracks,
            ),
            "the album is open for its file-less track, and not once that track is optional",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_retired_album_grab_writes_no_failure_for_an_optional_track() {
        use super::record_open_track_failures;

        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let metadata_id = custom_profile(
            &storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album],
        )
        .await;
        let (album_id, track_a, track_b) =
            seed_album_grab(&storage, root_id, quality_id, metadata_id).await;
        storage
            .tracks()
            .mark_edition_extras(album_id, &[track_b], at(300))
            .await
            .expect("track b is marked optional");
        let grab = storage
            .grab_history()
            .by_client_handle(1, "hash-album")
            .await
            .expect("the grab is readable")
            .expect("the seeded album grab exists");

        record_open_track_failures(&storage, album_id, &grab, at(400))
            .await
            .expect("the open tracks' failures write");

        assert_eq!(
            (1, 0),
            (
                failed_rows(&storage, track_a).await,
                failed_rows(&storage, track_b).await,
            ),
            "the retired grab fails the album's open wanted track, never its optional one",
        );
        storage.close().await;
    }

    async fn import_album_grab(
        land_all: bool,
    ) -> (
        FakeDownloadClient,
        Storage,
        i64,
        (TempDir, TempDir, TempDir),
    ) {
        let grab = stage_album_grab(land_all).await;
        tick_album_grab(&grab).await;
        (grab.client, grab.storage, grab.album_id, grab.dirs)
    }

    struct AlbumGrab {
        client: FakeDownloadClient,
        storage: Storage,
        album_id: i64,
        collaborators: Arc<MusicCollaborators>,
        // Held so the temp dirs live as long as the grab.
        dirs: (TempDir, TempDir, TempDir),
    }

    async fn tick_album_grab(grab: &AlbumGrab) {
        super::import_completed_with_client(
            &grab.collaborators,
            &grab.client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");
    }

    async fn stage_album_grab(land_all: bool) -> AlbumGrab {
        let lib = TempDir::new().expect("library dir");
        let root = lib.path().to_string_lossy().into_owned();
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let album_id = seed_artist_and_album(&storage, &root).await;
        let provider = provider_with_tracks(vec![
            track_meta(1, 1, "Pigs on the Wing 1"),
            track_meta(1, 2, "Dogs"),
            track_meta(1, 3, "Pigs (Three Different Ones)"),
        ]);
        let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        let fixtures = [
            (1u32, "Pigs on the Wing 1"),
            (2, "Dogs"),
            (3, "Pigs (Three Different Ones)"),
        ];
        let write_count = if land_all {
            fixtures.len()
        } else {
            fixtures.len() - 1
        };
        for (n, title) in &fixtures[..write_count] {
            write_flac(
                &release.join(format!("{n:02} {title}.flac")),
                *n,
                title,
                ALBUM_RG,
            );
        }

        // The grab links the completed handle to the album, so the loop resolves
        // its coverage and the removal targets the right torrent.
        storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some("hash-animals".to_owned()),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                ..test_util::new_grab("rid-animals", "Pink Floyd - Animals", 100)
            })
            .await
            .expect("grab");

        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-animals", "Animals", release);
        let (bus, _disp) = quiet_bus();
        let collaborators = Arc::new(collaborators_with(
            &storage,
            provider,
            bus,
            cider_search::AdapterCache::default(),
        ));
        AlbumGrab {
            client,
            storage,
            album_id,
            collaborators,
            dirs: (lib, db_dir, dl),
        }
    }

    #[tokio::test]
    async fn a_fully_landed_album_is_removed_from_its_client_with_its_files() {
        let (client, storage, _album_id, _dirs) = import_album_grab(true).await;
        let removed = client.removed();
        assert_eq!(1, removed.len(), "exactly one removal for the full album");
        assert_eq!("hash-animals", removed[0].0.external_id);
        assert!(
            removed[0].1,
            "removal must delete the files (delete_files=true)"
        );
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-animals").await,
            "the grab still flips to imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_download_goes_to_its_open_grab_once_a_newer_one_ended() {
        let grab = stage_album_grab(true).await;
        let older = album_grab_id(&grab.storage, "hash-animals").await;
        let other = another_wanted_album(&grab.storage, grab.album_id).await;
        insert_album_grab(&grab.storage, other, "hash-animals", GrabStatus::Failed).await;

        tick_album_grab(&grab).await;

        assert_eq!(
            (GrabStatus::Imported, 1),
            (
                status_of(&grab.storage, older).await,
                grab.client.removed().len()
            ),
        );
        grab.storage.close().await;
    }

    #[tokio::test]
    async fn an_import_ends_another_albums_grab_on_its_folder_as_failed_and_leaves_it_wanted() {
        let grab = stage_album_grab(true).await;
        let animals = album_grab_id(&grab.storage, "hash-animals").await;
        let meddle = another_wanted_album(&grab.storage, grab.album_id).await;
        let older = grab
            .storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some("hash-animals".to_owned()),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: meddle,
                }),
                ..test_util::new_grab("rid-meddle", "Pink Floyd - Two albums", 50)
            })
            .await
            .expect("the older grab")
            .id;

        tick_album_grab(&grab).await;

        let ended = grab
            .storage
            .grab_history()
            .by_id(older)
            .await
            .expect("the grab reads")
            .expect("the older grab");
        assert_eq!(
            (
                GrabStatus::Imported,
                (
                    GrabStatus::Failed,
                    Some("its download was imported for another title".to_owned())
                ),
                (0, 0),
                1,
            ),
            (
                status_of(&grab.storage, animals).await,
                (ended.status, ended.failure_reason),
                (
                    album_failed_rows(&grab.storage, meddle).await,
                    grab.storage
                        .blocklist()
                        .list()
                        .await
                        .expect("blocklist")
                        .len(),
                ),
                grab.client.removed().len(),
            ),
            "the older grab's album keeps no trace that would delay or bar its next search",
        );
        assert!(
            !grab
                .storage
                .grab_history()
                .has_open_grab(cider_core::GrabTargetKind::Album, meddle)
                .await
                .expect("the gate reads"),
        );
        grab.storage.close().await;
    }

    async fn status_of(storage: &Storage, grab_id: i64) -> GrabStatus {
        storage
            .grab_history()
            .by_id(grab_id)
            .await
            .expect("the grab reads")
            .expect("the grab exists")
            .status
    }

    #[tokio::test]
    async fn a_fully_landed_album_whose_flip_fails_stays_on_its_client() {
        let grab = stage_album_grab(true).await;
        cider_test_support::fault::fail_updates(&grab.storage, "grab_history").await;

        tick_album_grab(&grab).await;

        assert_eq!(
            (Vec::new(), GrabStatus::Grabbed),
            (
                grab.client.removed(),
                grab_status(&grab.storage, "hash-animals").await
            ),
            "a flip that did not commit removes nothing, so the reconciler never reads a \
             grabbed row whose download is gone",
        );
        grab.storage.close().await;
    }

    // As slskd does, the listing drops a transfer once a `remove=true` delete
    // names it.
    async fn slskd_listing_one_batch(files: &[(String, u64)]) -> MockServer {
        let server = MockServer::builder().start().await;
        let dropped = Arc::new(Mutex::new(BTreeSet::<String>::new()));
        let records: Vec<(String, String, u64)> = files
            .iter()
            .enumerate()
            .map(|(n, (name, size))| (format!("t{n}"), name.clone(), *size))
            .collect();
        let completions: Vec<Value> = records
            .iter()
            .map(|(id, name, _size)| {
                json!({
                    "timestamp": "2026-11-21T10:42:00",
                    "type": "DownloadFileComplete",
                    "data": json!({
                        "localFilename": format!("/downloads/{SLSKD_FOLDER}/{name}"),
                        "transfer": {"id": id},
                    })
                    .to_string(),
                })
            })
            .collect();
        let listed = Arc::clone(&dropped);
        Mock::given(matchers::method("GET"))
            .and(matchers::path("/api/v0/transfers/downloads"))
            .respond_with(move |_request: &Request| {
                let dropped = listed.lock().expect("the dropped records lock");
                let files: Vec<Value> = records
                    .iter()
                    .filter(|(id, _, _)| !dropped.contains(id))
                    .map(|(id, name, size)| {
                        json!({
                            "id": id,
                            "filename": format!("{SLSKD_FOLDER}\\{name}"),
                            "state": "Completed, Succeeded",
                            "size": size,
                            "bytesTransferred": size,
                        })
                    })
                    .collect();
                let listing = if files.is_empty() {
                    json!([])
                } else {
                    json!([{"username": "peer", "directories": [
                        {"directory": SLSKD_FOLDER, "files": files}
                    ]}])
                };
                ResponseTemplate::new(200).set_body_json(listing)
            })
            .mount(&server)
            .await;
        Mock::given(matchers::method("GET"))
            .and(matchers::path("/api/v0/events"))
            .respond_with(ResponseTemplate::new(200).set_body_json(completions))
            .mount(&server)
            .await;
        Mock::given(matchers::method("DELETE"))
            .and(matchers::path_regex(
                r"^/api/v0/transfers/downloads/peer/[^/]+$",
            ))
            .respond_with(move |request: &Request| {
                let removes = request
                    .url
                    .query_pairs()
                    .any(|(name, value)| name == "remove" && value == "true");
                if removes {
                    let id = request
                        .url
                        .path_segments()
                        .and_then(Iterator::last)
                        .unwrap_or_default()
                        .to_owned();
                    dropped.lock().expect("the dropped records lock").insert(id);
                }
                ResponseTemplate::new(204)
            })
            .mount(&server)
            .await;
        server
    }

    async fn stage_soulseek_album_grab() -> SoulseekAlbumGrab {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let album_id = seed_artist_and_album(&storage, &lib.path().to_string_lossy()).await;
        let tracklist = [
            (1_u16, "Pigs on the Wing 1"),
            (2, "Dogs"),
            (3, "Pigs (Three Different Ones)"),
        ];
        let provider = provider_with_tracks(
            tracklist
                .iter()
                .map(|(n, title)| track_meta(1, *n, title))
                .collect(),
        );
        let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let downloads = TempDir::new().expect("slskd downloads dir");
        let folder = downloads.path().join(SLSKD_FOLDER);
        let files: Vec<(String, u64)> = tracklist
            .iter()
            .map(|(n, title)| {
                let name = format!("{n:02} {title}.flac");
                write_flac(&folder.join(&name), u32::from(*n), title, ALBUM_RG);
                let size = std::fs::metadata(folder.join(&name))
                    .expect("the staged file")
                    .len();
                (name, size)
            })
            .collect();
        let slskd = slskd_listing_one_batch(&files).await;
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("k".to_owned()),
                downloads_dir: Some(downloads.path().to_string_lossy().into_owned()),
                ..test_util::new_download_client(
                    "slskd",
                    DownloadClientKind::Soulseek,
                    &slskd.uri(),
                )
            })
            .await
            .expect("store the slskd client");
        let routed = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        )
        .route(&ReleaseUrl::PeerFolder {
            peer: "peer".to_owned(),
            remote_dir: SLSKD_FOLDER.to_owned(),
        })
        .await
        .expect("a peer folder routes to the stored slskd client");
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client: routed.id,
                external_id: Some(SLSKD_BATCH.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                }),
                ..test_util::new_grab("rid-animals", "Pink Floyd - Animals", 100)
            })
            .await
            .expect("grab");
        let (bus, _disp) = quiet_bus();
        let collaborators = Arc::new(collaborators_with(
            &storage,
            provider,
            bus,
            AdapterCache::default(),
        ));
        SoulseekAlbumGrab {
            storage,
            album_id,
            folder,
            client: routed.client,
            collaborators,
            _slskd: slskd,
            _dirs: (lib, db_dir, downloads),
        }
    }

    #[tokio::test]
    async fn an_imported_soulseek_batch_leaves_slskd_with_its_files() {
        let grab = stage_soulseek_album_grab().await;

        super::import_completed_with_client(
            &grab.collaborators,
            grab.client.as_ref(),
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        let landed = grab
            .storage
            .track_files()
            .own_file_paths(grab.album_id)
            .await
            .expect("the album's files");
        assert_eq!(
            (
                Vec::<String>::new(),
                false,
                GrabStatus::Imported,
                vec![true; 3],
            ),
            (
                grab.client
                    .queue()
                    .await
                    .expect("slskd's listing reads")
                    .into_iter()
                    .map(|item| item.handle.external_id)
                    .collect::<Vec<_>>(),
                grab.folder.exists(),
                grab_status(&grab.storage, SLSKD_BATCH).await,
                landed
                    .iter()
                    .map(|path| Path::new(path).exists())
                    .collect::<Vec<_>>(),
            ),
            "the imported batch's files and folder are deleted and every transfer record of \
             it is dropped, so slskd lists it no more; the grab is imported and every track \
             keeps its library file",
        );
        grab.storage.close().await;
    }

    #[tokio::test]
    async fn remove_on_import_keeps_a_partial_album_torrent() {
        // The missing track still needs the torrent's bytes.
        let (client, storage, album_id, _dirs) = import_album_grab(false).await;
        assert!(
            client.removed().is_empty(),
            "a partial album must NOT be removed from the client",
        );
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-animals").await,
            "a partial import still flips the grab to imported",
        );
        let failed_tracks = {
            let tracks = storage.tracks().by_album(album_id).await.expect("tracks");
            let mut count = 0_usize;
            for track in tracks {
                let has_failed = storage
                    .track_history()
                    .by_track(track.id)
                    .await
                    .expect("history")
                    .into_iter()
                    .any(|row| row.kind == cider_core::TrackHistoryKind::Failed);
                if has_failed {
                    count += 1;
                }
            }
            count
        };
        assert_eq!(
            1, failed_tracks,
            "the one still-missing track gets its terminal Failed row",
        );
        storage.close().await;
    }

    async fn album_monitored(storage: &Storage, album_id: i64) -> bool {
        storage
            .albums()
            .by_id(album_id)
            .await
            .expect("read album")
            .expect("album row")
            .monitored
    }

    #[tokio::test]
    async fn a_fully_landed_flac_album_grab_unmonitors_its_album_and_a_re_walk_retires_nothing() {
        // Every track lands as FLAC, the profile's cutoff, so the import
        // unmonitors the album. Later ticks re-walk the completed download under
        // its now-imported grab (its client still lists it, as when its removal
        // failed), as many as zero-progress retirement needs: the unmonitored
        // album refuses nothing, so the grab stays imported and no release is
        // blocklisted.
        let (client, storage, album_id, (_lib, _db, dl)) = import_album_grab(true).await;
        let after_import = album_monitored(&storage, album_id).await;
        client.add_completed(
            "hash-animals",
            "Animals",
            dl.path().join("Animals (1977) [FLAC]"),
        );
        let collaborators = collaborators(&storage, provider_with_tracks(Vec::new()));
        let mut zero_progress = super::ZeroProgressTracker::default();

        for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
            super::import_completed_with_client(&collaborators, &client, &mut zero_progress)
                .await
                .expect("import tick");
        }

        assert_eq!(
            (false, GrabStatus::Imported, 0),
            (
                after_import,
                grab_status(&storage, "hash-animals").await,
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "the album is unmonitored and its download's re-walk neither retires nor \
             blocklists",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_grab_filling_one_missing_track_keeps_held_files_and_the_album_monitored() {
        // Track 2 already holds a lossy file; the grab brings all three tracks in
        // FLAC, the profile's cutoff.
        let grab = stage_album_grab(true).await;
        let tracks = grab
            .storage
            .tracks()
            .by_album(grab.album_id)
            .await
            .expect("tracks");
        let held = grab
            .dirs
            .0
            .path()
            .join("Pink Floyd/Animals/Pink Floyd - Animals - 02 - Dogs.mp3");
        grab.storage
            .track_files()
            .insert(&track_file(
                tracks[1].id,
                held.display().to_string(),
                1,
                Some(QualityTier::Mp3_320),
                None,
                at(50),
            ))
            .await
            .expect("record the held file");

        tick_album_grab(&grab).await;

        let mut qualities = Vec::with_capacity(tracks.len());
        for track in &tracks {
            let files = grab
                .storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("files");
            qualities.push(
                files
                    .into_iter()
                    .map(|file| file.quality)
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(
            (
                vec![
                    vec![Some(QualityTier::Flac)],
                    vec![Some(QualityTier::Mp3_320)],
                    vec![Some(QualityTier::Flac)],
                ],
                true,
                Vec::<StoredActivityEvent>::new(),
            ),
            (
                qualities,
                album_monitored(&grab.storage, grab.album_id).await,
                activity_events(&grab.storage, ActivitySubject::Album(grab.album_id)).await,
            ),
            "the two missing tracks land, track 2 keeps only its MP3, and the album below its \
             cutoff stays monitored",
        );
        grab.storage.close().await;
    }

    #[tokio::test]
    async fn an_album_grab_that_landed_a_track_resets_its_empty_cycles() {
        let grab = stage_album_grab(false).await;
        for _ in 0..2 {
            grab.storage
                .albums()
                .count_empty_search_cycle(grab.album_id)
                .await
                .expect("an empty search is counted");
        }

        tick_album_grab(&grab).await;

        assert_eq!(
            0,
            grab.storage
                .albums()
                .empty_search_cycles(grab.album_id)
                .await
                .expect("the count reads")
                .expect("the album exists"),
            "an album grab whose import gave a track its file starts the count again, \
             though the album still misses a track",
        );
        grab.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_grab_registered_mid_pass_leaves_the_claimed_album_s_empty_searches_reset() {
        let grab = stage_album_grab(false).await;
        for _ in 0..2 {
            grab.storage
                .albums()
                .count_empty_search_cycle(grab.album_id)
                .await
                .expect("an empty search is counted");
        }
        let missing = grab
            .storage
            .tracks()
            .by_album(grab.album_id)
            .await
            .expect("the tracks read")
            .into_iter()
            .find(|track| track.track_number == 3)
            .expect("track 3")
            .id;

        walk_with_a_grab_registered_mid_pass(&grab.collaborators, &grab.client, "hash-animals", {
            let storage = grab.storage.clone();
            let album_id = grab.album_id;
            move || async move {
                insert_album_grab(&storage, album_id, "hash-animals", GrabStatus::Grabbed).await;
                cover_track(&storage, "hash-animals", missing).await;
            }
        })
        .await;

        assert_eq!(
            0,
            grab.storage
                .albums()
                .empty_search_cycles(grab.album_id)
                .await
                .expect("the count reads")
                .expect("the album exists"),
            "the claimed album grab gave a track its file, so its album's count starts again, \
             whatever grab registered on the download mid-pass",
        );
        grab.storage.close().await;
    }

    #[tokio::test]
    async fn a_partial_album_grab_keeps_its_album_monitored() {
        let (_client, storage, album_id, _dirs) = import_album_grab(false).await;
        assert!(
            album_monitored(&storage, album_id).await,
            "an album still missing a wanted track is not at its cutoff",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_download_links_every_track_file_to_the_landing_grab() {
        let from = Timestamp::now().as_second();
        let (_client, storage, _album_id, _dirs) = import_album_grab(true).await;
        let to = Timestamp::now().as_second();
        let grab = album_grab_id(&storage, "hash-animals").await;

        assert_eq!(
            vec![(Some(grab), true); 3],
            track_file_links(&storage, from, to).await,
            "every track file the album download lands records its grab, stamped at the tick",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_download_adopting_an_orphaned_file_links_it_to_that_grab() {
        // Track 1's file is still in the library but its row is gone; a second
        // grab of the same release finds it byte-identical and adopts it.
        let (_client, storage, album_id, (_lib, _db, dl)) = import_album_grab(true).await;
        forget_first_track_file(&storage).await;
        let kept = file_grab_links(&storage, FileTable::Track).await;
        storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some("hash-again".to_owned()),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                ..test_util::new_grab("rid-animals-again", "Pink Floyd - Animals", 200)
            })
            .await
            .expect("second grab");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(
            "hash-again",
            "Animals",
            dl.path().join("Animals (1977) [FLAC]"),
        );

        let from = Timestamp::now().as_second();
        tick_music_client(&storage, &client).await;
        let to = Timestamp::now().as_second();
        let adopting = album_grab_id(&storage, "hash-again").await;

        assert_eq!(
            (kept.clone(), vec![(Some(adopting), true)]),
            split_new_links(
                &kept,
                file_grab_links(&storage, FileTable::Track).await,
                from,
                to
            ),
            "the kept rows are untouched; the adopted orphan's new row records the grab \
             whose download adopted it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_terminal_re_walk_completing_the_album_removes_its_download_with_the_file_unlinked() {
        // The music loop re-walks a download whose grab already went terminal
        // and that its client still lists (as when its removal failed). That
        // re-walk carries no grab link, so a file it re-adopts
        // lands unlinked while the rows it left alone keep theirs.
        let (client, storage, _album_id, (_lib, _db, dl)) = import_album_grab(true).await;
        client.add_completed(
            "hash-animals",
            "Animals",
            dl.path().join("Animals (1977) [FLAC]"),
        );
        forget_first_track_file(&storage).await;
        let kept = file_grab_links(&storage, FileTable::Track).await;

        let from = Timestamp::now().as_second();
        tick_music_client(&storage, &client).await;
        let to = Timestamp::now().as_second();

        let removal = (
            DownloadHandle {
                client_id: client.id(),
                external_id: "hash-animals".to_owned(),
            },
            true,
        );
        assert_eq!(
            (
                (kept.clone(), vec![(None, true)]),
                vec![removal.clone(), removal]
            ),
            (
                split_new_links(
                    &kept,
                    file_grab_links(&storage, FileTable::Track).await,
                    from,
                    to
                ),
                client.removed(),
            ),
            "the kept rows are untouched, the re-walk re-adopts the orphaned file with no \
             grab link, and the album it completes takes its download off the client with \
             its files, after the import's own removal",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_terminal_re_walk_leaving_a_wanted_track_without_a_file_keeps_the_download() {
        let (client, storage, _album_id, _dirs) = import_album_grab(false).await;
        forget_first_track_file(&storage).await;
        let kept = file_grab_links(&storage, FileTable::Track).await;

        let from = Timestamp::now().as_second();
        tick_music_client(&storage, &client).await;
        let to = Timestamp::now().as_second();

        assert_eq!(
            ((kept.clone(), vec![(None, true)]), Vec::new()),
            (
                split_new_links(
                    &kept,
                    file_grab_links(&storage, FileTable::Track).await,
                    from,
                    to
                ),
                client.removed(),
            ),
            "the re-walk re-adopts the orphaned file, but a wanted track still has none, so \
             the download stays on its client",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_terminal_re_walk_that_lands_nothing_leaves_the_download_on_its_client() {
        let (client, storage, _album_id, (_lib, _db, dl)) = import_album_grab(true).await;
        let after_import = client.removed();
        client.add_completed(
            "hash-animals",
            "Animals",
            dl.path().join("Animals (1977) [FLAC]"),
        );
        let collaborators = collaborators(&storage, provider_with_tracks(Vec::new()));
        let mut zero_progress = super::ZeroProgressTracker::default();

        for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
            super::import_completed_with_client(&collaborators, &client, &mut zero_progress)
                .await
                .expect("import tick");
        }

        assert_eq!(
            (after_import, GrabStatus::Imported, Vec::<String>::new()),
            (
                client.removed(),
                grab_status(&storage, "hash-animals").await,
                held_handles(&storage).await,
            ),
            "re-walks of a fully imported album's download land nothing, so nothing removes, \
             retires or holds it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_grab_over_held_files_stays_grabbed_while_the_album_wants_a_track() {
        // A second typed grab of the same release completes after its tracks
        // landed, but the album has gained a track no file of it holds: the pass
        // lands nothing new and the album still wants a track, so the loop does
        // not finalize it.
        let (_first, storage, album_id, (_lib, _db, dl)) = import_album_grab(true).await;
        storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 99,
                title: "Pigs on the Wing (Part 3)".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("a track the download does not hold");
        storage
            .albums()
            .set_monitored(album_id, true)
            .await
            .expect("the album is watched for its new track");
        storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some("hash-again".to_owned()),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                ..test_util::new_grab("rid-animals-again", "Pink Floyd - Animals", 200)
            })
            .await
            .expect("second grab");
        let client = FakeDownloadClient::new();
        client.add_completed(
            "hash-again",
            "Animals",
            dl.path().join("Animals (1977) [FLAC]"),
        );

        tick_music_client(&storage, &client).await;

        assert_eq!(
            (Vec::new(), GrabStatus::Grabbed),
            (client.removed(), grab_status(&storage, "hash-again").await),
            "a pass that lands nothing new while the album wants a track is not finalized: \
             the download stays on its client and its grab stays open",
        );
        storage.close().await;
    }

    async fn forget_first_track_file(storage: &Storage) {
        let first = file_grab_links(storage, FileTable::Track)
            .await
            .first()
            .expect("a landed track file")
            .file_id;
        forget_file_row(storage, FileTable::Track, first).await;
    }

    async fn tick_music_client(storage: &Storage, client: &cider_test_support::FakeDownloadClient) {
        let (bus, _disp) = quiet_bus();
        let collaborators = Arc::new(collaborators_with(
            storage,
            provider_with_tracks(Vec::new()),
            bus,
            cider_search::AdapterCache::default(),
        ));
        super::import_completed_with_client(
            &collaborators,
            client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");
    }

    fn split_new_links(
        before: &[FileGrabLink],
        after: Vec<FileGrabLink>,
        from: i64,
        to: i64,
    ) -> (Vec<FileGrabLink>, Vec<(Option<i64>, bool)>) {
        let (kept, new): (Vec<FileGrabLink>, Vec<FileGrabLink>) =
            after.into_iter().partition(|link| before.contains(link));
        (
            kept,
            new.into_iter()
                .map(|link| (link.grab_id, (from..=to).contains(&link.stamped_at)))
                .collect(),
        )
    }

    async fn track_file_links(storage: &Storage, from: i64, to: i64) -> Vec<(Option<i64>, bool)> {
        file_grab_links(storage, FileTable::Track)
            .await
            .into_iter()
            .map(|link| (link.grab_id, (from..=to).contains(&link.stamped_at)))
            .collect()
    }

    #[tokio::test]
    async fn import_loop_polls_every_enabled_client_not_just_the_first() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // A completed Soulseek batch behind an enabled qBittorrent of lower id
        // imports only if every enabled client is polled: both queue endpoints
        // must be hit.
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;

        let qbit = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .expect(1..)
            .mount(&qbit)
            .await;
        storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                &qbit.uri(),
            ))
            .await
            .expect("create qbit");

        let slskd = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .expect(1..)
            .mount(&slskd)
            .await;
        storage
            .download_clients()
            .create(&cider_storage::NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("k".to_owned()),
                created_at: 2,
                ..test_util::new_download_client(
                    "slskd",
                    DownloadClientKind::Soulseek,
                    &slskd.uri(),
                )
            })
            .await
            .expect("create slskd");

        let (bus, _disp) = quiet_bus();
        // Both fixture clients are wiremock servers on 127.0.0.1, which the
        // runtime dial guard's fail-closed default refuses; this tick dials
        // them, so the cache carries the operator's opt-in explicitly.
        let collaborators = Arc::new(collaborators_with(
            &storage,
            fake_provider(),
            bus,
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        ));

        let mut carry = super::ZeroProgressTracker::default();
        for client in collaborators.clients().await.expect("the enabled clients") {
            collaborators
                .import_client(client.id, client.client.as_ref(), &mut carry)
                .await
                .expect("import tick");
        }

        // wiremock verifies each `.expect(1..)` on server drop; the slskd server
        // asserts it was polled at least once.
        drop(qbit);
        drop(slskd);
        storage.close().await;
    }

    // Insert a grab with no library target on handle `external_id` of client
    // 1 — a raw `/api/grab` — with status `grabbed`.
    async fn insert_untargeted_grab(storage: &Storage, external_id: &str) {
        insert_untargeted_grab_at(storage, external_id, 100).await;
    }

    async fn insert_untargeted_grab_at(storage: &Storage, external_id: &str, grabbed_at: i64) {
        storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some(external_id.to_owned()),
                ..test_util::new_grab(
                    &format!("rid-{external_id}"),
                    "Pink Floyd - Animals",
                    grabbed_at,
                )
            })
            .await
            .expect("grab");
    }

    // Oldest hold first.
    async fn held_handles(storage: &Storage) -> Vec<String> {
        storage
            .download_holds()
            .for_client(1)
            .await
            .expect("holds")
            .into_iter()
            .map(|hold| hold.external_id)
            .collect()
    }

    // Never blocklisted: the release was fine, only the local copy vanished.
    #[tokio::test]
    async fn source_gone_download_retires_the_grab_without_blocklisting() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-gone", GrabStatus::Grabbed).await;
        // A completed download pointing at a folder that does not exist.
        let dl = TempDir::new().expect("download dir");
        let missing = dl.path().join("Animals (1977) [FLAC]");
        assert!(!missing.exists(), "the source folder was never created");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-gone", "Animals", missing);
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-gone").await,
            "the source-gone grab flips to failed",
        );
        let removed = client.removed();
        assert!(
            removed.iter().any(|r| r.0.external_id == "hash-gone"),
            "the client transfer record is dropped: {removed:?}",
        );
        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty(),
            "source-gone never blocklists — the release was fine",
        );
        assert!(
            storage
                .grab_history()
                .judged_releases(album_id, MatcherVersion::new(cider_import::MATCHER_VERSION))
                .await
                .expect("judged releases")
                .is_empty(),
            "a vanished source is no verdict of the matcher, so the release stays grabbable",
        );
        for track in &tracks {
            let failed = storage
                .track_history()
                .by_track(track.id)
                .await
                .expect("history")
                .into_iter()
                .any(|history| history.kind == cider_core::TrackHistoryKind::Failed);
            assert!(
                failed,
                "still-open track {} earns a Failed row",
                track.track_number
            );
        }
        // The removed transfer no longer surfaces, so the next tick is a clean
        // no-op — not a repeating ENOENT warn/retire cycle.
        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("second tick drains cleanly");
        assert_eq!(
            1,
            client.removed().len(),
            "the drained download is not re-removed on the next tick",
        );
        storage.close().await;
    }

    async fn another_wanted_album(storage: &Storage, album_id: i64) -> i64 {
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("the album reads")
            .expect("the album exists")
            .artist_id;
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: "Meddle".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("the album writes");
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Echoes".to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("the track writes");
        album.id
    }

    // `register` runs inside the pipeline's own queue read, after the claim, so
    // what it registers lands mid-pass.
    async fn walk_with_a_grab_registered_mid_pass<F, Fut>(
        collaborators: &Arc<MusicCollaborators>,
        client: &FakeDownloadClient,
        external_id: &str,
        register: F,
    ) where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let item = DownloadClient::queue(client)
            .await
            .expect("queue")
            .into_iter()
            .find(|item| item.handle.external_id == external_id)
            .expect("the download is listed");
        client.during_queue(register);
        let pipeline = collaborators.import_pipeline();
        super::process_one_download(
            collaborators,
            client,
            &pipeline,
            &item,
            &mut super::ZeroProgressTracker::default(),
            at(20_000),
        )
        .await;
    }

    #[tokio::test]
    async fn a_grab_registered_mid_pass_leaves_the_retirement_on_the_claimed_album() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-gone", GrabStatus::Grabbed).await;
        let other_album = another_wanted_album(&storage, album_id).await;
        let dl = TempDir::new().expect("download dir");
        let client = FakeDownloadClient::new();
        client.add_completed(
            "hash-gone",
            "Animals",
            dl.path().join("Animals (1977) [FLAC]"),
        );
        let collaborators = collaborators(&storage, provider);

        walk_with_a_grab_registered_mid_pass(&collaborators, &client, "hash-gone", {
            let storage = storage.clone();
            move || async move {
                insert_album_grab(&storage, other_album, "hash-gone", GrabStatus::Grabbed).await;
            }
        })
        .await;

        assert_eq!(
            (tracks.len(), 0),
            (
                album_failed_rows(&storage, album_id).await,
                album_failed_rows(&storage, other_album).await,
            ),
            "the source-gone retirement writes the claimed album's open tracks' Failed rows \
             and none on the album of a grab registered on the download mid-pass",
        );
        storage.close().await;
    }

    // Its grabs were failed by hand, so no grab is open; the loop must still drop
    // the client record and not warn again on the next tick.
    #[tokio::test]
    async fn orphaned_source_gone_download_is_cleaned_up_with_no_open_grab() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-orphan", GrabStatus::Failed).await;
        let dl = TempDir::new().expect("download dir");
        let missing = dl.path().join("Peggy Gou - I Hear You");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-orphan", "I Hear You", missing);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("first tick cleans the orphan");
        assert!(
            client
                .removed()
                .iter()
                .any(|r| r.0.external_id == "hash-orphan"),
            "the orphan's client record is removed even with no open grab",
        );
        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty(),
            "an orphan cleanup never blocklists",
        );
        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-orphan").await,
            "the already-failed grab is untouched (no open grab to retire)",
        );
        // The already-failed grab is left alone — no fabricated child failures.
        let failures = album_failed_rows(&storage, album_id).await;
        assert_eq!(
            0, failures,
            "no child Failed rows are fabricated for the orphan"
        );

        // Next tick stays clean — the removed transfer no longer surfaces, so
        // there is no second removal or retire cycle.
        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("second tick stays clean");
        assert_eq!(
            1,
            client.removed().len(),
            "the orphan is dropped once and does not re-surface",
        );
        storage.close().await;
    }

    // An open `grabbed` row whose transfer is gone would wedge the album's
    // no-double-grab gate forever.
    #[tokio::test]
    async fn retirement_keeps_the_client_record_on_a_storage_failure() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-dberr", GrabStatus::Grabbed).await;
        let grab = grab_of(&storage, "hash-dberr").await;
        let dl = TempDir::new().expect("download dir");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-dberr", "Animals", dl.path().join("Animals"));
        let item = DownloadClient::queue(&client)
            .await
            .expect("queue")
            .remove(0);
        let collaborators = collaborators(&storage, provider);
        // SQLite offers no flip-only fault, so the closed pool fails the
        // retirement's writes, the flip among them, which keeps the client record.
        storage.close().await;

        super::retire_drained_download(
            &completed_download(&collaborators, &client, &item, at(5_000)),
            Some(&grab),
            super::DrainReason::SourceGone,
            None,
        )
        .await;

        assert!(
            client.removed().is_empty(),
            "a storage failure must not remove the client record (would orphan the grab)",
        );
    }

    // Its file is refused as a conflict, not by track matching: the download
    // brought nothing new, so the running matcher's entry bars the copy.
    #[tokio::test]
    async fn a_nothing_new_retirement_blocklists_its_release_and_removes_the_download_at_once() {
        let (storage, album_id, tracks, provider, dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-stuck", GrabStatus::Grabbed).await;
        // Track 1's library destination already holds a different, unrecorded
        // file, so every tick the download's track-1 file is a conflict and the
        // import lands zero new files forever.
        let destination = cider_import::album_destination_dir(
            dirs.0.path(),
            "Pink Floyd",
            "Animals",
            Some(1977),
            false,
            None,
        )
        .join("01 - Pigs on the Wing 1.flac");
        write_flac(&destination, 1, "An unrelated recording", ALBUM_RG);
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        write_flac(
            &release.join("01 Pigs on the Wing 1.flac"),
            1,
            "Pigs on the Wing 1",
            ALBUM_RG,
        );
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-stuck", "Animals", release);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        // Ticks 1 and 2: counting, not yet retired.
        for _ in 0..2 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("counting tick");
            assert_eq!(
                GrabStatus::Grabbed,
                grab_status(&storage, "hash-stuck").await,
                "the grab stays open before the retirement ceiling",
            );
            assert!(client.removed().is_empty(), "no removal before the ceiling");
        }

        // Tick 3: the ceiling is reached — retire.
        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("retiring tick");
        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-stuck").await,
            "the third zero-import tick retires the grab",
        );
        assert_eq!(
            (
                vec![("hash-stuck".to_owned(), true)],
                Vec::<String>::new(),
                vec![(
                    "rid-hash-stuck".to_owned(),
                    super::DrainReason::ZeroProgress.label(),
                    BlocklistKind::Matcher {
                        version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                    },
                )],
            ),
            (
                removed_handles(&client),
                held_handles(&storage).await,
                storage
                    .blocklist()
                    .list()
                    .await
                    .expect("blocklist")
                    .into_iter()
                    .map(|entry| (entry.release_id, entry.reason, entry.kind))
                    .collect::<Vec<_>>(),
            ),
            "the retired download is removed with its files at once, no hold is written, \
             and the release is blocklisted under the running matcher",
        );
        for track in &tracks {
            let failed = storage
                .track_history()
                .by_track(track.id)
                .await
                .expect("history")
                .into_iter()
                .any(|history| history.kind == cider_core::TrackHistoryKind::Failed);
            assert!(
                failed,
                "still-open track {} earns a Failed row",
                track.track_number
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_grab_that_brought_no_new_file_counts_an_empty_cycle() {
        let (storage, album_id, _tracks, provider, dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-stuck", GrabStatus::Grabbed).await;
        // Track 1's destination holds another recording, so every tick the
        // download's one file is a conflict and lands nothing.
        let destination = cider_import::album_destination_dir(
            dirs.0.path(),
            "Pink Floyd",
            "Animals",
            Some(1977),
            false,
            None,
        )
        .join("01 - Pigs on the Wing 1.flac");
        write_flac(&destination, 1, "An unrelated recording", ALBUM_RG);
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        write_flac(
            &release.join("01 Pigs on the Wing 1.flac"),
            1,
            "Pigs on the Wing 1",
            ALBUM_RG,
        );
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-stuck", "Animals", release);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();
        let mut counts = Vec::new();

        for _ in 0..3 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("an import tick");
            counts.push(
                storage
                    .albums()
                    .empty_search_cycles(album_id)
                    .await
                    .expect("the count reads")
                    .expect("the album exists"),
            );
        }

        assert_eq!(
            (vec![0, 0, 1], GrabStatus::Failed),
            (counts, grab_status(&storage, "hash-stuck").await),
            "the album grab the third zero-import tick retires counts one empty cycle, and the \
             ticks before it count none",
        );
        storage.close().await;
    }

    // Makes the grab on `external_id` an item grab of `track_id`.
    async fn cover_track(storage: &Storage, external_id: &str, track_id: i64) {
        cover_track_with(storage, external_id, track_id, "01 Pigs on the Wing 1.flac").await;
    }

    async fn cover_track_with(storage: &Storage, external_id: &str, track_id: i64, file: &str) {
        let grab = storage
            .grab_history()
            .by_client_handle(1, external_id)
            .await
            .expect("the grab reads")
            .expect("the grab exists");
        let coverage = storage
            .grab_tracks()
            .insert(&cider_storage::NewGrabTrack {
                grab_id: grab.id,
                track_id,
                file,
            })
            .await
            .expect("the coverage writes");
        assert_eq!(cider_storage::Coverage::Recorded, coverage);
    }

    const ITEM: &str = "slsk://peer/Late Night Tales";

    const ITEM_FILE: &str = "05 Pigs on the Wing 1.flac";

    struct ItemGrabbed {
        storage: Storage,
        album_id: i64,
        tracks: Vec<Track>,
        grab_id: i64,
        folder: PathBuf,
        client: FakeDownloadClient,
        collaborators: Arc<MusicCollaborators>,
        library: TempDir,
        _db: TempDir,
        download: TempDir,
    }

    async fn item_grabbed(status: GrabStatus) -> ItemGrabbed {
        item_grabbed_selecting(status, ITEM_FILE).await
    }

    async fn item_grabbed_selecting(status: GrabStatus, file: &str) -> ItemGrabbed {
        let (storage, album_id, tracks, provider, dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, ITEM, status).await;
        cover_track_with(&storage, ITEM, tracks[0].id, file).await;
        let dl = TempDir::new().expect("download dir");
        let folder = dl.path().join("Late Night Tales");
        std::fs::create_dir_all(&folder).expect("mkdir the folder");
        let client = FakeDownloadClient::new();
        client.add_completed(ITEM, "Late Night Tales", folder.clone());
        ItemGrabbed {
            grab_id: album_grab_id(&storage, ITEM).await,
            collaborators: collaborators(&storage, provider),
            storage,
            album_id,
            tracks,
            folder,
            client,
            library: dirs.0,
            _db: dirs.1,
            download: dl,
        }
    }

    fn write_item_flac(path: &Path, title: &str) {
        write_item_flac_lasting(path, title, Duration::from_secs(200));
    }

    fn write_item_flac_lasting(path: &Path, title: &str, length: Duration) {
        use lofty::config::WriteOptions;
        use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
        use lofty::tag::{Tag, TagType};
        let stream = media_files::flac(length, 16, 44_100).expect("a FLAC stream");
        std::fs::write(path, stream).expect("write the stream");
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_track(5);
        tag.set_title(title.to_owned());
        tag.set_album("Late Night Tales".to_owned());
        tag.insert_text(ItemKey::AlbumArtist, "Various Artists".to_owned());
        tag.save_to_path(path, WriteOptions::default())
            .expect("save the tags");
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ItemCells {
        status: GrabStatus,
        failure_reason: Option<String>,
        blocklist_entries: usize,
        failed_track_rows: usize,
        matcher_version: Option<i64>,
        removed: Vec<(String, bool)>,
    }

    impl ItemCells {
        fn removed_with(status: GrabStatus, failure_reason: Option<String>) -> Self {
            Self {
                status,
                failure_reason,
                blocklist_entries: 0,
                failed_track_rows: 0,
                matcher_version: None,
                removed: vec![(ITEM.to_owned(), true)],
            }
        }

        fn judged(self) -> Self {
            Self {
                matcher_version: Some(cider_import::MATCHER_VERSION),
                ..self
            }
        }
    }

    async fn item_cells(grabbed: &ItemGrabbed) -> ItemCells {
        let grab = grabbed
            .storage
            .grab_history()
            .by_id(grabbed.grab_id)
            .await
            .expect("the grab reads")
            .expect("the grab exists");
        ItemCells {
            status: grab.status,
            failure_reason: grab.failure_reason,
            blocklist_entries: grabbed
                .storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .len(),
            failed_track_rows: album_failed_rows(&grabbed.storage, grabbed.album_id).await,
            matcher_version: cider_test_support::grab_verdict::matcher_version(
                &grabbed.storage,
                grabbed.grab_id,
            )
            .await,
            removed: removed_handles(&grabbed.client),
        }
    }

    async fn holds_file(storage: &Storage, track_id: i64) -> bool {
        !storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files")
            .is_empty()
    }

    #[tokio::test]
    async fn a_landed_item_download_leaves_its_client_while_the_album_misses_other_tracks() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            (
                ItemCells::removed_with(GrabStatus::Imported, None),
                (true, false),
            ),
            (
                item_cells(&grabbed).await,
                (
                    holds_file(&grabbed.storage, grabbed.tracks[0].id).await,
                    holds_file(&grabbed.storage, grabbed.tracks[1].id).await,
                ),
            ),
            "the item lands, its grab imports, and its download leaves the client although the \
             album still misses Dogs",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_download_goes_to_its_open_grab_once_a_newer_one_failed() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
        insert_album_grab(
            &grabbed.storage,
            grabbed.album_id,
            ITEM,
            GrabStatus::Grabbed,
        )
        .await;
        // The folder holds no such file, so the newer grab fails.
        cover_track_with(&grabbed.storage, ITEM, grabbed.tracks[1].id, "06 Dogs.flac").await;

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;
        let after_the_newer = (
            grab_status(&grabbed.storage, ITEM).await,
            removed_handles(&grabbed.client),
        );
        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            (
                (GrabStatus::Failed, Vec::new()),
                ItemCells::removed_with(GrabStatus::Imported, None),
            ),
            (after_the_newer, item_cells(&grabbed).await),
            "the download the older grab waits on is kept, then serves it and leaves",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_import_writes_no_failed_row_on_the_album_s_other_tracks() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 2).await;

        assert_eq!(
            (0, vec![cider_core::TrackHistoryKind::Imported]),
            (
                album_failed_rows(&grabbed.storage, grabbed.album_id).await,
                album_history_rows(&grabbed.storage, grabbed.album_id)
                    .await
                    .into_iter()
                    .map(|row| row.kind)
                    .collect::<Vec<_>>(),
            ),
            "the item's track gets its Imported row, and the file-less Dogs no gap failure",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn a_terminal_item_download_is_never_rewalked_by_the_album_matcher() {
        let grabbed = item_grabbed(GrabStatus::Failed).await;
        for (n, title) in [(1u32, "Pigs on the Wing 1"), (2, "Dogs")] {
            write_flac(
                &grabbed.folder.join(format!("{n:02} {title}.flac")),
                n,
                title,
                ALBUM_RG,
            );
        }

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            (
                ItemCells::removed_with(GrabStatus::Failed, None),
                (false, false),
            ),
            (
                item_cells(&grabbed).await,
                (
                    holds_file(&grabbed.storage, grabbed.tracks[0].id).await,
                    holds_file(&grabbed.storage, grabbed.tracks[1].id).await,
                ),
            ),
            "an ended item grab's download is removed, its folder never matched to the album",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_grab_that_holds_no_wanted_track_fails_for_that_track_only() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Echoes");

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            (
                ItemCells::removed_with(
                    GrabStatus::Failed,
                    Some("the download holds no copy of the wanted track".to_owned()),
                )
                .judged(),
                0,
            ),
            (
                item_cells(&grabbed).await,
                grabbed
                    .storage
                    .grab_history()
                    .judged_releases(
                        grabbed.album_id,
                        MatcherVersion::new(cider_import::MATCHER_VERSION),
                    )
                    .await
                    .expect("judged releases")
                    .len(),
            ),
            "the grab fails at once, judged on its own row, its download removed, with no \
             blocklist entry, no Failed row and nothing judged for the album",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_download_waits_while_musicbrainz_does_not_answer() {
        const HANDLE: &str = "slsk://peer/Late Night Tales (unanswered)";
        const WAITING: &str = "MusicBrainz did not answer for its tracks' lengths";
        const PIGS: &str = "5b2f6c4e-7d8a-4e1b-9c3d-2a1f0e9d8c7b";
        let capture = crate::acquire::shared::test::capture();
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let album_id = seed_artist_and_album(&storage, &lib.path().to_string_lossy()).await;
        let provider = provider_with_tracks(vec![
            cider_core::TrackMetadata {
                mb_id: Some(cider_core::MbId::try_from(PIGS).expect("mbid")),
                ..track_meta(1, 1, "Pigs on the Wing 1")
            },
            track_meta(1, 2, "Dogs"),
        ]);
        let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let tracks = storage.tracks().by_album(album_id).await.expect("tracks");
        insert_album_grab(&storage, album_id, HANDLE, GrabStatus::Grabbed).await;
        cover_track_with(&storage, HANDLE, tracks[0].id, ITEM_FILE).await;
        let dl = TempDir::new().expect("download dir");
        let folder = dl.path().join("Late Night Tales");
        std::fs::create_dir_all(&folder).expect("mkdir the folder");
        write_item_flac_lasting(
            &folder.join(ITEM_FILE),
            "Pigs on the Wing 1",
            Duration::from_millis(202_414),
        );
        let client = FakeDownloadClient::new();
        client.add_completed(HANDLE, "Late Night Tales", folder);
        let collaborators = collaborators(
            &storage,
            provider.failing(
                cider_test_support::fake_music_metadata::MusicCall::RecordingListedLengths,
                cider_test_support::FakeFailure::RateLimited,
            ),
        );
        let mut tracker = super::ZeroProgressTracker::default();
        let waiting = || {
            capture
                .text()
                .lines()
                .filter(|line| line.contains(HANDLE) && line.contains(WAITING))
                .count()
        };

        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("the unanswered tick");
        let waited = (
            grab_status(&storage, HANDLE).await,
            removed_handles(&client),
            waiting(),
        );
        for unanswered in tracker.unanswered_since.values_mut() {
            unanswered.since =
                Timestamp::from_second(unanswered.since.as_second() - super::LISTINGS_WAIT_SECS)
                    .expect("a day earlier");
        }
        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("the tick past the wait");

        assert_eq!(
            (
                (GrabStatus::Grabbed, Vec::new(), 1),
                (GrabStatus::Failed, vec![(HANDLE.to_owned(), true)]),
            ),
            (
                waited,
                (
                    grab_status(&storage, HANDLE).await,
                    removed_handles(&client)
                ),
            ),
            "a copy 2.4 s off waits while MusicBrainz does not answer for its recording, with \
             one WARN, and past the wait the stored length alone refuses it and retires the grab",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_item_download_whose_files_vanished_retires_without_a_blocklist_entry() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            ItemCells::removed_with(
                GrabStatus::Failed,
                Some(super::DrainReason::SourceGone.label())
            ),
            item_cells(&grabbed).await,
            "a selected file gone from the download retires the grab with no blocklist entry \
             and no Failed row, and the download is removed",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_download_with_no_importable_audio_writes_no_blocklist_row() {
        const AIFF: &str = "05 Pigs on the Wing 1.aiff";
        let grabbed = item_grabbed_selecting(GrabStatus::Grabbed, AIFF).await;
        std::fs::write(grabbed.folder.join(AIFF), b"FORM").expect("aiff");
        let mut zero_progress = super::ZeroProgressTracker::default();
        let mut open = Vec::new();
        for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
            open.push(grab_status(&grabbed.storage, ITEM).await);
            super::import_completed_with_client(
                &grabbed.collaborators,
                &grabbed.client,
                &mut zero_progress,
            )
            .await
            .expect("import tick");
        }

        assert_eq!(
            (
                vec![GrabStatus::Grabbed; 3],
                ItemCells::removed_with(
                    GrabStatus::Failed,
                    Some(super::DrainReason::NoImportableAudio.label()),
                ),
            ),
            (open, item_cells(&grabbed).await),
            "a download whose selected files cider never imports retires at the zero-progress \
             ceiling with no blocklist entry and no Failed row",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_whose_name_another_file_holds_fails_without_a_verdict() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
        let taken = cider_import::album_destination_dir(
            grabbed.library.path(),
            "Pink Floyd",
            "Animals",
            Some(1977),
            false,
            None,
        )
        .join("01 - Pigs on the Wing 1.flac");
        write_flac(&taken, 1, "An unrecorded file the operator kept", ALBUM_RG);

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            (
                ItemCells::removed_with(
                    GrabStatus::Failed,
                    Some(super::item::ItemEnd::NotLanded { name_taken: true }.label()),
                ),
                false,
                true,
            ),
            (
                item_cells(&grabbed).await,
                holds_file(&grabbed.storage, grabbed.tracks[0].id).await,
                taken.exists(),
            ),
            "the grab fails with no verdict, no blocklist entry and no Failed row, its download \
             is removed, and the file holding the name stays",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_takes_its_name_from_an_unreadable_file_once_it_is_recorded() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
        let name = cider_import::album_destination_dir(
            grabbed.library.path(),
            "Pink Floyd",
            "Animals",
            Some(1977),
            false,
            None,
        )
        .join("01 - Pigs on the Wing 1.flac");
        std::fs::create_dir_all(name.parent().expect("the album folder")).expect("mkdir");
        std::fs::write(&name, b"a FLAC download stopped before its stream").expect("write");

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        let recorded: Vec<String> = grabbed
            .storage
            .track_files()
            .by_track(grabbed.tracks[0].id)
            .await
            .expect("files")
            .into_iter()
            .map(|file| file.path)
            .collect();
        let settled: Vec<String> =
            activity_events(&grabbed.storage, ActivitySubject::Album(grabbed.album_id))
                .await
                .into_iter()
                .filter(|event| event.kind == "copy_settled")
                .map(|event| event.reason)
                .collect();
        assert_eq!(
            (
                ItemCells::removed_with(GrabStatus::Imported, None),
                vec![name.display().to_string()],
                true,
                vec!["removed_partial".to_owned()],
                false,
            ),
            (
                item_cells(&grabbed).await,
                recorded,
                cider_import::music::parse::read_tags(&name)
                    .await
                    .expect("tags")
                    .quality
                    .is_some(),
                settled,
                name.with_file_name("01 - Pigs on the Wing 1 (1).flac")
                    .exists(),
            ),
            "the download lands and is recorded beside the unreadable file, which then goes as \
             its partial, and the track's file takes the name",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn a_track_delete_retired_item_grab_s_download_leaves_its_client() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
        grabbed
            .storage
            .tracks()
            .delete(grabbed.tracks[0].id, Timestamp::now())
            .await
            .expect("the track is deleted");

        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            ItemCells::removed_with(
                GrabStatus::Failed,
                Some(cider_storage::TRACK_DELETED_REASON.to_owned()),
            ),
            item_cells(&grabbed).await,
            "the track delete retires the item grab with no blocklist entry or Failed row, and \
             the music loop's next tick removes its download",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn a_manual_import_of_an_item_grab_s_download_writes_no_failed_row() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
        grabbed
            .client
            .set_default_save_path(grabbed.download.path().to_path_buf());
        let grab = grab_of(&grabbed.storage, ITEM).await;
        let files = manual_import::files_with_client(
            &grabbed.collaborators,
            &grabbed.client,
            grabbed.album_id,
            ITEM,
        )
        .await
        .expect("listing");

        manual_import::import_with_client(
            &grabbed.collaborators,
            &grabbed.client,
            grabbed.album_id,
            &grab,
            &DownloadKey::of_grab(&grab).expect("the grab names its download"),
            &[mapped(&files, 0, grabbed.tracks[0].id)],
            Timestamp::now(),
        )
        .await
        .expect("manual import");
        run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

        assert_eq!(
            ItemCells::removed_with(GrabStatus::Imported, None),
            item_cells(&grabbed).await,
            "the hand import settles the item grab with no Failed row on the album's other \
             track, and the next tick removes its download",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_pass_reports_its_artist_changed_once() {
        let grabbed = item_grabbed(GrabStatus::Grabbed).await;
        write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
        let artist_id = grabbed
            .storage
            .albums()
            .by_id(grabbed.album_id)
            .await
            .expect("album read")
            .expect("the album")
            .artist_id;

        let changed = super::import_completed_with_client(
            &grabbed.collaborators,
            &grabbed.client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            BTreeSet::from([artist_id]),
            changed,
            "an item pass that landed a file names its album's artist once",
        );
        grabbed.storage.close().await;
    }

    #[tokio::test]
    async fn an_item_grab_s_import_and_retirement_leave_the_album_counter_alone() {
        // An import that gives tracks their files.
        let landing = stage_album_grab(false).await;
        let tracks = landing
            .storage
            .tracks()
            .by_album(landing.album_id)
            .await
            .expect("the tracks read");
        cover_track(&landing.storage, "hash-animals", tracks[0].id).await;
        for _ in 0..2 {
            landing
                .storage
                .albums()
                .count_empty_search_cycle(landing.album_id)
                .await
                .expect("an empty search is counted");
        }
        tick_album_grab(&landing).await;
        let after_landing = landing
            .storage
            .albums()
            .empty_search_cycles(landing.album_id)
            .await
            .expect("the count reads")
            .expect("the album exists");

        // A download that lands nothing until its grab retires.
        let (storage, album_id, tracks, provider, dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-stuck", GrabStatus::Grabbed).await;
        cover_track(&storage, "hash-stuck", tracks[0].id).await;
        let destination = cider_import::album_destination_dir(
            dirs.0.path(),
            "Pink Floyd",
            "Animals",
            Some(1977),
            false,
            None,
        )
        .join("01 - Pigs on the Wing 1.flac");
        write_flac(&destination, 1, "An unrelated recording", ALBUM_RG);
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        write_flac(
            &release.join("01 Pigs on the Wing 1.flac"),
            1,
            "Pigs on the Wing 1",
            ALBUM_RG,
        );
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-stuck", "Animals", release);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();
        for _ in 0..3 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("an import tick");
        }

        assert_eq!(
            (2, GrabStatus::Failed, 0),
            (
                after_landing,
                grab_status(&storage, "hash-stuck").await,
                storage
                    .albums()
                    .empty_search_cycles(album_id)
                    .await
                    .expect("the count reads")
                    .expect("the album exists"),
            ),
            "an item grab's import that lands tracks resets nothing, and its zero-progress \
             retirement counts nothing",
        );
        landing.storage.close().await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_claimed_download_holding_only_formats_the_import_refuses_does_not_stay_open() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-aiff", GrabStatus::Grabbed).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [AIFF]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        std::fs::write(release.join("01 Pigs on the Wing 1.aiff"), b"FORM").expect("aiff");
        std::fs::write(release.join("02 Dogs.wv"), b"wvpk").expect("wv");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-aiff", "Animals", release);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-aiff").await,
            "a download the import can land nothing from retires, so the album is searched again",
        );
        let blocklist = storage.blocklist().list().await.expect("blocklist");
        assert_eq!(
            (
                vec![(
                    "completed download holds no audio file in a format cider imports",
                    cider_storage::BlocklistKind::Permanent,
                )],
                vec![("hash-aiff".to_owned(), true)],
                Vec::<String>::new(),
            ),
            (
                blocklist
                    .iter()
                    .map(|entry| (entry.reason.as_str(), entry.kind))
                    .collect::<Vec<_>>(),
                removed_handles(&client),
                held_handles(&storage).await,
            ),
            "the release is blocklisted and the download removed with its files at once",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_fully_refused_wrong_edition_download_is_blocklisted() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-edition", GrabStatus::Grabbed).await;
        let release = instrumental_edition(&[
            (1, "Pigs on the Wing 1 (Instrumental)"),
            (2, "Dogs (Instrumental)"),
        ]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-edition", "Animals (Instrumentals)", release.1);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        for _ in 0..2 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("counting tick");
            assert!(
                storage
                    .blocklist()
                    .list()
                    .await
                    .expect("blocklist")
                    .is_empty(),
                "nothing is blocklisted before the retirement ceiling",
            );
        }
        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("retiring tick");

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-edition").await,
            "the third zero-import tick retires the grab",
        );
        // Every field but the surrogate `id` and `blocklisted_at`, the retiring
        // tick's wall clock.
        let blocklisted: Vec<_> = storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| {
                (
                    entry.release_id,
                    entry.title,
                    entry.target,
                    entry.indexer,
                    entry.reason,
                )
            })
            .collect();
        assert_eq!(
            vec![(
                "rid-hash-edition".to_owned(),
                Some("Pink Floyd - Animals".to_owned()),
                Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                None,
                super::DrainReason::Unmatched.label(),
            )],
            blocklisted,
            "the wrong edition's release is blocklisted with the seeded grab's \
             title, target and indexer and the unmatched reason",
        );
        assert_eq!(
            (
                vec![("hash-edition".to_owned(), true)],
                Vec::<String>::new()
            ),
            (removed_handles(&client), held_handles(&storage).await),
            "the retired download is removed with its files at once, not held",
        );
        for track in &tracks {
            let failed = storage
                .track_history()
                .by_track(track.id)
                .await
                .expect("history")
                .into_iter()
                .any(|history| history.kind == cider_core::TrackHistoryKind::Failed);
            assert!(
                failed,
                "still-open track {} earns a Failed row",
                track.track_number
            );
        }
        storage.close().await;
    }

    const LENGTH_REFUSED: &str = "completed download landed no file: each matched no track of its album or lay more than 10 s from every length MusicBrainz lists for its track";

    // The album's two tracks at their own numbers and titles, each 100 s from
    // its stored 200 s.
    fn far_edition() -> (TempDir, PathBuf) {
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (Hi-Res) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        for (track, title) in [(1, "Pigs on the Wing 1"), (2, "Dogs")] {
            media_files::write_tagged_flac(
                &release.join(format!("{track:02} {title}.flac")),
                Some(Duration::from_secs(100)),
                &media_files::AudioTags {
                    track: Some(track),
                    title: Some(title),
                    ..media_files::AudioTags::default()
                },
            );
        }
        (dl, release)
    }

    fn busy(
        provider: &cider_test_support::FakeMusicMetadataProvider,
    ) -> cider_test_support::FakeMusicMetadataProvider {
        provider.clone().failing(
            cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings,
            cider_test_support::FakeFailure::RateLimited,
        )
    }

    #[tokio::test]
    async fn a_download_refused_on_its_lengths_retires_with_a_reason_true_of_it() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-far", GrabStatus::Grabbed).await;
        let (_dl, release) = far_edition();
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-far", "Animals (Hi-Res)", release);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        let entries: Vec<_> = storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| (entry.reason, entry.kind))
            .collect();
        assert_eq!(
            (
                GrabStatus::Failed,
                Some(LENGTH_REFUSED.to_owned()),
                vec![(
                    LENGTH_REFUSED.to_owned(),
                    BlocklistKind::Matcher {
                        version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                    },
                )],
                vec![("hash-far".to_owned(), true)],
            ),
            (
                grab_status(&storage, "hash-far").await,
                grab_of(&storage, "hash-far").await.failure_reason,
                entries,
                removed_handles(&client),
            ),
            "the third tick retires the grab and blocklists the release as the matcher's, \
             naming the length refusal, and removes the download with its files",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_musicbrainz_failure_between_refusals_leaves_the_retirement_at_the_third_count() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-far", GrabStatus::Grabbed).await;
        let (_dl, release) = far_edition();
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-far", "Animals (Hi-Res)", release);
        let answering = collaborators(&storage, provider.clone());
        let failing = collaborators(&storage, busy(&provider));
        let mut tracker = super::ZeroProgressTracker::default();

        let mut statuses = Vec::new();
        for collaborators in [&answering, &failing, &answering, &answering] {
            super::import_completed_with_client(collaborators, &client, &mut tracker)
                .await
                .expect("tick");
            statuses.push(grab_status(&storage, "hash-far").await);
        }

        assert_eq!(
            vec![
                GrabStatus::Grabbed,
                GrabStatus::Grabbed,
                GrabStatus::Grabbed,
                GrabStatus::Failed
            ],
            statuses,
            "refused, unanswered, refused, refused: the unanswered tick neither counts nor \
             clears the count, so the fourth tick is the third count and retires",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_malformed_musicbrainz_answer_still_lets_the_download_retire() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-far", GrabStatus::Grabbed).await;
        let (_dl, release) = far_edition();
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-far", "Animals (Hi-Res)", release);
        let collaborators = collaborators(
            &storage,
            provider.failing(
                cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings,
                cider_test_support::FakeFailure::Malformed("not a browse".to_owned()),
            ),
        );
        let mut tracker = super::ZeroProgressTracker::default();

        for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-far").await,
            "an answer that will never read is no listing, so the stored lengths refuse the \
             files and the download retires on its third tick",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn past_the_wait_the_stored_lengths_alone_judge_the_download() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-far", GrabStatus::Grabbed).await;
        let (_dl, release) = far_edition();
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-far", "Animals (Hi-Res)", release);
        let busy = busy(&provider);
        let calls = busy.clone();
        let collaborators = collaborators(&storage, busy);
        let mut tracker = super::ZeroProgressTracker::default();

        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("unanswered tick");
        let asked =
            calls.calls(cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings);
        for unanswered in tracker.unanswered_since.values_mut() {
            unanswered.since =
                Timestamp::from_second(unanswered.since.as_second() - super::LISTINGS_WAIT_SECS)
                    .expect("a day earlier");
        }
        for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        assert_eq!(
            (1, 1, GrabStatus::Failed),
            (
                asked,
                calls.calls(
                    cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings
                ),
                grab_status(&storage, "hash-far").await,
            ),
            "once a day passed since MusicBrainz stopped answering, the stored lengths alone \
             refuse the files without asking again, and the download retires",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_musicbrainz_failure_warns_once_and_says_when_the_download_is_judged() {
        const MARKER: &str = "hash-listings-warn-once";
        const WAITING: &str = "MusicBrainz did not answer for its tracks' lengths";
        const JUDGED: &str = "judged a download MusicBrainz had not answered for";
        let capture = crate::acquire::shared::test::capture();
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, MARKER, GrabStatus::Grabbed).await;
        let (_dl, release) = far_edition();
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(MARKER, "Animals (Hi-Res)", release);
        let collaborators = collaborators(
            &storage,
            provider.failing_first(
                cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings,
                cider_test_support::FakeFailure::RateLimited,
                2,
            ),
        );
        let mut tracker = super::ZeroProgressTracker::default();
        let lines = |needle: &str| {
            capture
                .text()
                .lines()
                .filter(|line| line.contains(MARKER) && line.contains(needle))
                .count()
        };

        let mut seen = Vec::new();
        for _ in 0..3 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
            seen.push((lines(WAITING), lines(JUDGED)));
        }

        assert_eq!(
            vec![(1, 0), (1, 0), (1, 1)],
            seen,
            "one warning for the run of unanswered ticks, then one line once the download \
             is judged",
        );
        storage.close().await;
    }

    // The retirement is the running matcher's verdict, so its blocklist entry
    // expires under a newer matcher.
    #[tokio::test]
    async fn a_retired_download_with_refused_files_is_removed_and_logs_each_once() {
        const MARKER: &str = "MARK_refused_file_logged_once";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-refused", GrabStatus::Grabbed).await;
        let refused_title = format!("{MARKER} (Instrumental)");
        let release = instrumental_edition(&[(1, &refused_title), (2, "Dogs (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-refused", "Animals (Instrumentals)", release.1.clone());
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();
        let capture = crate::acquire::shared::test::capture();

        for _ in 0..4 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        let captured = capture.text();
        let refused_lines: Vec<&str> = captured
            .lines()
            .filter(|line| line.contains(MARKER))
            .collect();
        let judged: Vec<String> = storage
            .grab_history()
            .judged_releases(album_id, MatcherVersion::new(cider_import::MATCHER_VERSION))
            .await
            .expect("judged releases")
            .into_iter()
            .map(|judged| judged.release_id)
            .collect();
        let expired: Vec<String> = storage
            .blocklist()
            .expire(0, MatcherVersion::new(cider_import::MATCHER_VERSION + 1))
            .await
            .expect("expire")
            .into_iter()
            .map(|entry| entry.release_id)
            .collect();
        assert_eq!(
            (
                (
                    vec![("hash-refused".to_owned(), true)],
                    Vec::<String>::new()
                ),
                1,
                vec!["rid-hash-refused".to_owned()],
                vec!["rid-hash-refused".to_owned()],
            ),
            (
                (removed_handles(&client), held_handles(&storage).await),
                refused_lines.len(),
                judged,
                expired,
            ),
            "the download is removed, not held; the refused file is logged once; \
             the grab and the blocklist entry carry the running matcher; \
             captured:\n{captured}",
        );
        assert!(
            refused_lines.iter().all(|line| [
                "music import loop refused a file of a retiring download",
                "hash-refused",
                "disc=1",
                "track=1",
                "slot_title=Pigs on the Wing 1",
                "reason=the title disagrees with the track at this disc and number",
            ]
            .iter()
            .all(|needle| line.contains(needle))),
            "the refused file's line names its slot and why; captured:\n{captured}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_partially_imported_download_is_removed_with_its_refused_files() {
        const MARKER: &str = "MARK_refused_beside_an_import";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-partial", GrabStatus::Grabbed).await;
        let refused_title = format!("{MARKER} (Instrumental)");
        let release = instrumental_edition(&[(1, "Pigs on the Wing 1"), (2, &refused_title)]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-partial", "Animals", release.1.clone());
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();
        let capture = crate::acquire::shared::test::capture();

        for _ in 0..4 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        let captured = capture.text();
        assert_eq!(
            (
                GrabStatus::Imported,
                (
                    vec![("hash-partial".to_owned(), true)],
                    Vec::<String>::new()
                ),
                1,
            ),
            (
                grab_status(&storage, "hash-partial").await,
                (removed_handles(&client), held_handles(&storage).await),
                captured
                    .lines()
                    .filter(|line| line.contains(MARKER))
                    .count(),
            ),
            "the partial import's retirement removes the download and logs the refused \
             file once; captured:\n{captured}",
        );
        storage.close().await;
    }

    // Not refused track by track as a whole, so its entry names the nothing-new
    // reason, not the unmatched one.
    #[tokio::test]
    async fn a_retired_download_with_a_conflict_and_refused_files_is_removed_and_blocklisted() {
        let (storage, album_id, _tracks, provider, dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-mixed", GrabStatus::Grabbed).await;
        let destination = cider_import::album_destination_dir(
            dirs.0.path(),
            "Pink Floyd",
            "Animals",
            Some(1977),
            false,
            None,
        )
        .join("01 - Pigs on the Wing 1.flac");
        write_flac(&destination, 1, "An unrelated recording", ALBUM_RG);
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        write_flac(
            &release.join("01 Pigs on the Wing 1.flac"),
            1,
            "Pigs on the Wing 1",
            ALBUM_RG,
        );
        write_plain_flac(
            &release.join("02 Dogs (Instrumental).flac"),
            2,
            "Dogs (Instrumental)",
        );
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-mixed", "Animals", release);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        for _ in 0..3 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        assert_eq!(
            (
                GrabStatus::Failed,
                (vec![("hash-mixed".to_owned(), true)], Vec::<String>::new()),
                vec![super::DrainReason::ZeroProgress.label()],
            ),
            (
                grab_status(&storage, "hash-mixed").await,
                (removed_handles(&client), held_handles(&storage).await),
                storage
                    .blocklist()
                    .list()
                    .await
                    .expect("blocklist")
                    .into_iter()
                    .map(|entry| entry.reason)
                    .collect::<Vec<_>>(),
            ),
            "the grab retires, the download is removed, and the release is blocklisted \
             as having brought nothing new",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_hold_left_from_before_the_upgrade_is_removed_with_its_download_on_the_first_tick() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let client = cider_test_support::FakeDownloadClient::new();
        let _release = held_download(&storage, album_id, &client, "hash-held").await;
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("tick");

        assert_eq!(
            (vec![("hash-held".to_owned(), true)], Vec::<String>::new()),
            (removed_handles(&client), held_handles(&storage).await),
            "a download held when cider upgraded is removed with its files on the first \
             tick and its hold ended",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_held_download_that_left_completed_is_swept_on_the_first_tick() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let client = cider_test_support::FakeDownloadClient::new();
        let _release = held_download(&storage, album_id, &client, "hash-held").await;
        client.set_state(
            "hash-held",
            &QueueState::Errored {
                reason: "missingFiles".to_owned(),
            },
        );
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("tick");

        assert_eq!(
            (vec![("hash-held".to_owned(), true)], Vec::<String>::new()),
            (removed_handles(&client), held_handles(&storage).await),
            "a held download is swept whatever state it reads",
        );
        storage.close().await;
    }

    // Ending the hold keeps the download for the newer grab, judged on its own.
    #[tokio::test]
    async fn a_newer_grab_on_a_held_handle_ends_the_old_hold() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let client = cider_test_support::FakeDownloadClient::new();
        let _release = held_download(&storage, album_id, &client, "hash-held").await;
        let regrab = storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some("hash-held".to_owned()),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                ..test_util::new_grab("rid-regrab", "Pink Floyd - Animals (Instrumentals)", 200)
            })
            .await
            .expect("re-grab")
            .id;
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        for _ in 0..4 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        assert_eq!(
            (
                (GrabStatus::Failed, regrab),
                Vec::<String>::new(),
                vec![("hash-held".to_owned(), true)],
            ),
            (
                (
                    grab_status(&storage, "hash-held").await,
                    grab_of(&storage, "hash-held").await.id,
                ),
                held_handles(&storage).await,
                removed_handles(&client),
            ),
            "the re-grab is judged and retired, and its download removed with its files",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_hold_whose_download_left_its_client_is_ended() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-gone", GrabStatus::Failed).await;
        hold(&storage, "hash-gone").await;
        let client = cider_test_support::FakeDownloadClient::new();
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("tick");

        assert_eq!(
            Vec::<String>::new(),
            held_handles(&storage).await,
            "the hold of a download missing from the client is ended",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_download_a_manual_import_is_reading_is_neither_swept_nor_retired() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let client = cider_test_support::FakeDownloadClient::new();
        let _held = held_download(&storage, album_id, &client, "hash-held").await;
        insert_album_grab(&storage, album_id, "hash-stuck", GrabStatus::Grabbed).await;
        let stuck = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        client.add_completed("hash-stuck", "Animals (Instrumentals)", stuck.1.clone());
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        let held_lock = collaborators.download_locks.lock_for(
            DownloadKey::of_grab(&grab_of(&storage, "hash-held").await).expect("held key"),
        );
        let stuck_lock = collaborators.download_locks.lock_for(
            DownloadKey::of_grab(&grab_of(&storage, "hash-stuck").await).expect("stuck key"),
        );
        let held_guard = held_lock.lock().await;
        let stuck_guard = stuck_lock.lock().await;
        for _ in 0..4 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("locked tick");
        }
        let while_locked = (
            removed_handles(&client),
            grab_status(&storage, "hash-stuck").await,
            held_handles(&storage).await,
        );
        drop(held_guard);
        drop(stuck_guard);
        for _ in 0..3 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("unlocked tick");
        }

        assert_eq!(
            (
                (
                    Vec::new(),
                    GrabStatus::Grabbed,
                    vec!["hash-held".to_owned()]
                ),
                (
                    vec![
                        ("hash-held".to_owned(), true),
                        ("hash-stuck".to_owned(), true)
                    ],
                    GrabStatus::Failed,
                    Vec::<String>::new(),
                ),
            ),
            (
                while_locked,
                (
                    removed_handles(&client),
                    grab_status(&storage, "hash-stuck").await,
                    held_handles(&storage).await,
                ),
            ),
            "a locked download is left alone; unlocked, the held download is swept and the \
             stuck one retires and is removed with its files",
        );
        storage.close().await;
    }

    // Every history row of the album's tracks: these tests count rows, which the
    // grouped History lines do not.
    async fn album_history_rows(storage: &Storage, album_id: i64) -> Vec<cider_core::TrackHistory> {
        let mut rows = Vec::new();
        for track in storage.tracks().by_album(album_id).await.expect("tracks") {
            rows.extend(
                storage
                    .track_history()
                    .by_track(track.id)
                    .await
                    .expect("history"),
            );
        }
        rows
    }

    async fn album_failed_rows(storage: &Storage, album_id: i64) -> usize {
        album_history_rows(storage, album_id)
            .await
            .into_iter()
            .filter(|history| history.kind == cider_core::TrackHistoryKind::Failed)
            .count()
    }

    #[tokio::test]
    async fn a_manual_import_settles_the_grab_and_later_ticks_never_retire_it() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-manual", GrabStatus::Grabbed).await;
        let release = instrumental_edition(&[
            (1, "Pigs on the Wing 1 (Instrumental)"),
            (2, "Dogs (Instrumental)"),
        ]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-manual", "Animals (Instrumentals)", release.1.clone());
        client.set_default_save_path(release.0.path().to_path_buf());
        let collaborators = collaborators(&storage, provider);
        let grab = grab_of(&storage, "hash-manual").await;

        let files =
            manual_import::files_with_client(&collaborators, &client, album_id, "hash-manual")
                .await
                .expect("listing");
        let outcome = manual_import::import_with_client(
            &collaborators,
            &client,
            album_id,
            &grab,
            &DownloadKey::of_grab(&grab).expect("the grab names its download"),
            &[mapped(&files, 0, tracks[0].id)],
            Timestamp::now(),
        )
        .await
        .expect("manual import");
        let settled = (
            grab_status(&storage, "hash-manual").await,
            storage
                .track_files()
                .by_track(tracks[0].id)
                .await
                .expect("track files")
                .into_iter()
                .map(|file| file.grab_id)
                .collect::<Vec<_>>(),
            album_failed_rows(&storage, album_id).await,
        );
        let mut tracker = super::ZeroProgressTracker::default();
        for _ in 0..4 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("tick");
        }

        assert_eq!(
            (
                vec![cider_import::music::MappedOutcome::Imported],
                (GrabStatus::Imported, vec![Some(grab.id)], 1),
                (
                    GrabStatus::Imported,
                    true,
                    vec![("hash-manual".to_owned(), true)],
                    Vec::<String>::new(),
                ),
            ),
            (
                outcome
                    .into_iter()
                    .map(|file| file.outcome)
                    .collect::<Vec<_>>(),
                settled,
                (
                    grab_status(&storage, "hash-manual").await,
                    storage
                        .blocklist()
                        .list()
                        .await
                        .expect("blocklist")
                        .is_empty(),
                    removed_handles(&client),
                    held_handles(&storage).await,
                ),
            ),
            "the import lands linked to the grab and settles it; the loop keeps it imported, \
             blocklists nothing and removes the download, which brings nothing new",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_download_imported_by_hand_keeps_its_blocklist_entry() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        let client = cider_test_support::FakeDownloadClient::new();
        let downloads = refused_download(&storage, album_id, &client, "hash-refused").await;
        client.set_default_save_path(downloads.path().to_path_buf());
        let grab = grab_of(&storage, "hash-refused").await;
        storage
            .blocklist()
            .insert_for_grab(
                &grab,
                &super::DrainReason::Unmatched.label(),
                Timestamp::now().as_second(),
                BlocklistKind::Matcher {
                    version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                },
            )
            .await
            .expect("blocklist the refused release");
        let collaborators = collaborators(&storage, provider);
        let failed_before = album_failed_rows(&storage, album_id).await;

        let files =
            manual_import::files_with_client(&collaborators, &client, album_id, "hash-refused")
                .await
                .expect("listing");
        manual_import::import_with_client(
            &collaborators,
            &client,
            album_id,
            &grab,
            &DownloadKey::of_grab(&grab).expect("the grab names its download"),
            &[mapped(&files, 1, tracks[1].id)],
            Timestamp::now(),
        )
        .await
        .expect("manual import");

        let settled = grab_of(&storage, "hash-refused").await;
        assert_eq!(
            ((GrabStatus::Imported, None), 1, failed_before),
            (
                (settled.status, settled.failure_reason),
                storage.blocklist().list().await.expect("blocklist").len(),
                album_failed_rows(&storage, album_id).await,
            ),
            "the refused download imports; its blocklist entry stays, and no Failed row is \
             added",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_loop_tick_during_a_manual_import_leaves_the_download_alone() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        let client = cider_test_support::FakeDownloadClient::new();
        let downloads = held_download(&storage, album_id, &client, "hash-held").await;
        client.set_default_save_path(downloads.path().to_path_buf());
        let collaborators = collaborators(&storage, provider);
        let grab = grab_of(&storage, "hash-held").await;
        let files =
            manual_import::files_with_client(&collaborators, &client, album_id, "hash-held")
                .await
                .expect("listing");
        let during = Arc::new(std::sync::Mutex::new(None));
        {
            let collaborators = Arc::clone(&collaborators);
            let client_in_tick = client.clone();
            let during = Arc::clone(&during);
            client.during_save_path(move || async move {
                super::import_completed_with_client(
                    &collaborators,
                    &client_in_tick,
                    &mut super::ZeroProgressTracker::default(),
                )
                .await
                .expect("tick during the import");
                *during.lock().expect("record") = Some(removed_handles(&client_in_tick));
            });
        }

        let outcome = manual_import::import_with_client(
            &collaborators,
            &client,
            album_id,
            &grab,
            &DownloadKey::of_grab(&grab).expect("the grab names its download"),
            &[mapped(&files, 1, tracks[1].id)],
            Timestamp::now(),
        )
        .await
        .expect("manual import");
        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("tick after the import");

        assert_eq!(
            (
                Some(Vec::new()),
                vec![cider_import::music::MappedOutcome::Imported],
                vec![("hash-held".to_owned(), true)],
            ),
            (
                during.lock().expect("recorded").clone(),
                outcome
                    .into_iter()
                    .map(|file| file.outcome)
                    .collect::<Vec<_>>(),
                removed_handles(&client),
            ),
            "the tick inside the import removes nothing; the import lands; the next tick \
             sweeps the held download",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_imported_download_records_the_running_matchers_verdict() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-landed", GrabStatus::Grabbed).await;
        let release = instrumental_edition(&[(1, "Pigs on the Wing 1"), (2, "Dogs")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-landed", "Animals", release.1);
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        let judged: Vec<String> = storage
            .grab_history()
            .judged_releases(album_id, MatcherVersion::new(cider_import::MATCHER_VERSION))
            .await
            .expect("judged releases")
            .into_iter()
            .map(|judged| judged.release_id)
            .collect();
        assert_eq!(
            (GrabStatus::Imported, vec!["rid-hash-landed".to_owned()]),
            (grab_status(&storage, "hash-landed").await, judged),
            "the imported grab carries the running matcher's verdict",
        );
        storage.close().await;
    }

    // A correct release that ships each session-suffixed track twice (FLAC and
    // MP3 copies in their own folders) has every track claimed by two decorated
    // copies of one title: the first copy of each lands, the grab imports and the
    // release is never blocklisted.
    #[tokio::test]
    async fn a_release_shipping_each_track_twice_lands_one_copy_of_each() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-copies", GrabStatus::Grabbed).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (Sessions) [FLAC+MP3]");
        for folder in ["FLAC", "MP3"] {
            let copy = release.join(folder);
            std::fs::create_dir_all(&copy).expect("mkdir copy");
            for (track, title) in [
                (1, "Pigs on the Wing 1 (120321_01)"),
                (2, "Dogs (120321_02)"),
            ] {
                // Both copies are written as FLAC: matching reads the tags,
                // never the container.
                write_plain_flac(&copy.join(format!("{track:02} {title}.flac")), track, title);
            }
        }
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-copies", "Animals", release);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("import tick");

        let mut files_per_track = Vec::new();
        for track in &tracks {
            files_per_track.push(
                storage
                    .track_files()
                    .by_track(track.id)
                    .await
                    .expect("track files")
                    .len(),
            );
        }
        assert_eq!(
            (
                GrabStatus::Imported,
                vec![1; tracks.len()],
                Vec::<String>::new()
            ),
            (
                grab_status(&storage, "hash-copies").await,
                files_per_track,
                storage
                    .blocklist()
                    .list()
                    .await
                    .expect("blocklist")
                    .into_iter()
                    .map(|entry| entry.release_id)
                    .collect::<Vec<_>>(),
            ),
            "one copy of each track lands, the grab imports and nothing is blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_partly_transferred_batch_lands_its_files_then_retires_blocklisted() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        let grab = storage
            .grab_history()
            .by_external_id(BATCH)
            .await
            .expect("grab lookup")
            .expect("grab row");
        assert_eq!(
            (
                GrabStatus::Failed,
                Some("1 of 2 files did not transfer: 1 rejected by the peer"),
            ),
            (grab.status, grab.failure_reason.as_deref()),
            "the grab fails saying which files did not transfer and why",
        );
        let mut landed = Vec::new();
        let mut failed = Vec::new();
        for track in &tracks {
            if !storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("track files")
                .is_empty()
            {
                landed.push(track.track_number);
            }
            if storage
                .track_history()
                .by_track(track.id)
                .await
                .expect("history")
                .iter()
                .any(|history| history.kind == cider_core::TrackHistoryKind::Failed)
            {
                failed.push(track.track_number);
            }
        }
        assert_eq!(
            (vec![1], Vec::<u16>::new()),
            (landed, failed),
            "the file that arrived lands, and the peer's fault fails no track",
        );
        storage
            .blocklist()
            .expire(0, MatcherVersion::new(cider_import::MATCHER_VERSION + 1))
            .await
            .expect("expire");
        let blocklisted: Vec<(String, String)> = storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| (entry.release_id, entry.reason))
            .collect();
        assert_eq!(
            vec![(format!("rid-{BATCH}"), transfer_failed_label(),)],
            blocklisted,
            "the peer's folder is blocklisted, and no matcher bump lifts it",
        );
        assert_eq!(
            vec![(BATCH.to_owned(), true)],
            client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect::<Vec<_>>(),
            "the batch is removed with its files once the import pass is done",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_partly_transferred_batch_leaves_no_matcher_verdict_on_its_copy() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            Vec::<String>::new(),
            storage
                .grab_history()
                .judged_releases(album_id, MatcherVersion::new(cider_import::MATCHER_VERSION))
                .await
                .expect("judged releases")
                .into_iter()
                .map(|judged| judged.release_id)
                .collect::<Vec<_>>(),
            "the retired batch leaves no matcher verdict on the album",
        );
        crate::reconcile::expire_blocklist(
            &storage,
            Timestamp::now() + SignedDuration::from_hours(24 * 14),
        )
        .await;
        assert!(
            !storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains(&format!("rid-{BATCH}")),
            "the copy's entry expires after fourteen days, and nothing else bars it",
        );
        storage.close().await;
    }

    fn one_file_refused() -> TransferFailures {
        TransferFailures::of([TransferOutcome::Transferred, TransferOutcome::Rejected])
            .expect("one refused file")
    }

    fn transfer_failed_label() -> String {
        super::DrainReason::TransferFailed {
            failures: one_file_refused(),
            remove_failed: super::Fact::Known(true),
        }
        .label()
    }

    #[tokio::test]
    async fn a_batch_whose_file_timed_out_asks_the_peer_again_once_before_it_retires() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
        let timed_out =
            TransferFailures::of([TransferOutcome::Transferred, TransferOutcome::TimedOut])
                .expect("one timed-out file");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, timed_out);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("retry tick");
        let after_the_retry = (
            grab_status(&storage, BATCH).await,
            client
                .resumed()
                .into_iter()
                .map(|handle| handle.external_id)
                .collect::<Vec<_>>(),
        );
        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("judging tick");

        assert_eq!(
            (
                (GrabStatus::Grabbed, vec![BATCH.to_owned()]),
                GrabStatus::Failed,
                1,
            ),
            (
                after_the_retry,
                grab_status(&storage, BATCH).await,
                client.resumed().len(),
            ),
            "the first tick asks the peer again and waits; the batch ended again, the grab retires",
        );
        storage.close().await;
    }

    // Every transfer has ended, so no later tick can bring more.
    #[tokio::test]
    async fn a_partly_transferred_batch_that_lands_nothing_retires_on_its_first_tick() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        let reasons: Vec<String> = storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| entry.reason)
            .collect();
        assert_eq!(
            (GrabStatus::Failed, vec![transfer_failed_label()],),
            (grab_status(&storage, BATCH).await, reasons),
            "the grab fails and the peer's folder is blocklisted on the first tick",
        );
        storage.close().await;
    }

    // cider deletes nothing it did not grab.
    #[tokio::test]
    async fn a_partly_transferred_batch_cider_never_grabbed_is_left_on_the_client() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            (Vec::<(String, bool)>::new(), 0),
            (
                client
                    .removed()
                    .into_iter()
                    .map(|(handle, delete_files)| (handle.external_id, delete_files))
                    .collect::<Vec<_>>(),
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "a batch with no grab behind it is neither removed nor blocklisted",
        );
        storage.close().await;
    }

    // A partly refused batch behind an open grab with no library target — a
    // raw `/api/grab` of a `slsk://` folder — that lands nothing
    // retires like a targeted one: the grab fails, the peer's folder is
    // blocklisted and the batch is removed. Left open, nothing else would
    // ever close it: the reconciler leaves a batch that reads completed.
    #[tokio::test]
    async fn an_untargeted_partly_transferred_batch_that_lands_nothing_retires() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_untargeted_grab(&storage, BATCH).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        let reasons: Vec<String> = storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| entry.reason)
            .collect();
        assert_eq!(
            (
                GrabStatus::Failed,
                vec![transfer_failed_label()],
                vec![(BATCH.to_owned(), true)],
            ),
            (
                grab_status(&storage, BATCH).await,
                reasons,
                client
                    .removed()
                    .into_iter()
                    .map(|(handle, delete_files)| (handle.external_id, delete_files))
                    .collect::<Vec<_>>(),
            ),
            "the open untargeted grab fails, its folder is blocklisted and the batch removed",
        );
        storage.close().await;
    }

    // With no album there is no missing track to hold it to.
    #[tokio::test]
    async fn an_untargeted_partly_transferred_batch_that_lands_files_is_imported() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_untargeted_grab(&storage, BATCH).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        write_flac(
            &release.join("01 Pigs on the Wing 1.flac"),
            1,
            "Pigs on the Wing 1",
            ALBUM_RG,
        );
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", release, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            (GrabStatus::Imported, 0),
            (
                grab_status(&storage, BATCH).await,
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "an untargeted batch that landed files is imported, not blocklisted",
        );
        storage.close().await;
    }

    // Nothing else would ever close it: the reconciler leaves a completed batch,
    // and the zero-progress retirement needs an album.
    #[tokio::test]
    async fn an_untargeted_completed_batch_that_lands_nothing_retires_once_its_grab_is_a_day_old() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_untargeted_grab(&storage, BATCH).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(BATCH, "Animals", arrived.1);
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        let mut history = Vec::new();
        for track in &tracks {
            history.extend(
                storage
                    .track_history()
                    .by_track(track.id)
                    .await
                    .expect("history"),
            );
        }
        let grab = storage
            .grab_history()
            .by_external_id(BATCH)
            .await
            .expect("grab lookup")
            .expect("grab row");
        assert_eq!(
            (
                GrabStatus::Failed,
                Some(
                    super::DrainReason::UntargetedUnimported {
                        remove_failed: super::Fact::Known(true),
                    }
                    .label(),
                ),
                0,
                0,
                vec![(BATCH.to_owned(), true)],
            ),
            (
                grab.status,
                grab.failure_reason,
                storage.blocklist().list().await.expect("blocklist").len(),
                history.len(),
                removed_handles(&client),
            ),
            "the day-old untargeted grab fails unblocklisted, with no track history, and the batch is removed",
        );
        storage.close().await;
    }

    // One tracker across the ticks, as the loop carries it.
    async fn run_import_ticks(
        collaborators: &Arc<MusicCollaborators>,
        client: &cider_test_support::FakeDownloadClient,
        ticks: u32,
    ) {
        let mut zero_progress = super::ZeroProgressTracker::default();
        for _ in 0..ticks {
            super::import_completed_with_client(collaborators, client, &mut zero_progress)
                .await
                .expect("import tick");
        }
    }

    fn removed_handles(client: &cider_test_support::FakeDownloadClient) -> Vec<(String, bool)> {
        client
            .removed()
            .into_iter()
            .map(|(handle, delete_files)| (handle.external_id, delete_files))
            .collect()
    }

    // A raw grab made before its album is in the library still imports once the
    // album is added.
    #[tokio::test]
    async fn an_untargeted_completed_batch_younger_than_a_day_stays_open() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_untargeted_grab_at(
            &storage,
            BATCH,
            Timestamp::now().as_second() - super::UNTARGETED_IMPORT_GRACE_SECS + 3_600,
        )
        .await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(BATCH, "Animals", arrived.1);
        let collaborators = collaborators(&storage, provider);

        run_import_ticks(
            &collaborators,
            &client,
            super::ZERO_PROGRESS_RETIRE_TICKS + 1,
        )
        .await;

        assert_eq!(
            (GrabStatus::Grabbed, Vec::<(String, bool)>::new()),
            (grab_status(&storage, BATCH).await, removed_handles(&client)),
            "a grab inside the grace stays open and its batch stays on the client",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_untargeted_batch_retires_once_its_grab_is_exactly_the_grace_old() {
        const AT_GRACE: &str = "slsk://peer/Animals";
        const YOUNGER: &str = "slsk://peer/Meddle";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let now = Timestamp::now();
        let grace_start = now.as_second() - super::UNTARGETED_IMPORT_GRACE_SECS;
        insert_untargeted_grab_at(&storage, AT_GRACE, grace_start).await;
        insert_untargeted_grab_at(&storage, YOUNGER, grace_start + 1).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(AT_GRACE, "Animals", arrived.1.clone());
        client.add_completed(YOUNGER, "Meddle", arrived.1);
        let collaborators = collaborators(&storage, provider);

        for item in DownloadClient::queue(&client).await.expect("queue") {
            let grab = grab_of(&storage, &item.handle.external_id).await;
            super::retire_stale_untargeted_batch(
                &completed_download(&collaborators, &client, &item, now),
                Some(&grab),
            )
            .await;
        }

        assert_eq!(
            (
                GrabStatus::Failed,
                GrabStatus::Grabbed,
                vec![(AT_GRACE.to_owned(), true)],
            ),
            (
                grab_status(&storage, AT_GRACE).await,
                grab_status(&storage, YOUNGER).await,
                removed_handles(&client),
            ),
            "the grab at the grace retires and its batch is removed; the one a second younger stays",
        );
        storage.close().await;
    }

    // The movie and TV loops claim it too, and may still import it.
    #[tokio::test]
    async fn an_untargeted_completed_torrent_that_lands_nothing_is_left_alone() {
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_untargeted_grab(&storage, HASH).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(HASH, "Animals", arrived.1);
        let collaborators = collaborators(&storage, provider);

        run_import_ticks(
            &collaborators,
            &client,
            super::ZERO_PROGRESS_RETIRE_TICKS + 1,
        )
        .await;

        assert_eq!(
            (GrabStatus::Grabbed, Vec::<(String, bool)>::new()),
            (grab_status(&storage, HASH).await, removed_handles(&client)),
            "the music loop neither retires nor removes an untargeted torrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_completed_batch_cider_never_grabbed_that_lands_nothing_is_left_on_the_client() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(BATCH, "Animals", arrived.1);
        let collaborators = collaborators(&storage, provider);

        run_import_ticks(
            &collaborators,
            &client,
            super::ZERO_PROGRESS_RETIRE_TICKS + 1,
        )
        .await;

        assert_eq!(
            (Vec::<(String, bool)>::new(), 0),
            (
                removed_handles(&client),
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "a batch with no grab behind it is neither removed nor blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_unchanged_zero_import_result_is_logged_once_and_again_when_it_changes() {
        const BATCH: &str = "slsk://peer/MARK_zero_import_logged_once";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(BATCH, "Animals", arrived.1.clone());
        let collaborators = collaborators(&storage, provider);
        let mut zero_progress = super::ZeroProgressTracker::default();
        let capture = crate::acquire::shared::test::capture();
        let zero_import_lines = || {
            capture
                .text()
                .lines()
                .filter(|line| {
                    line.contains(BATCH)
                        && line.contains(" INFO ")
                        && line.contains("imported no new files from a completed download")
                })
                .count()
        };
        let mut tick = async |ticks: u32| {
            for _ in 0..ticks {
                super::import_completed_with_client(&collaborators, &client, &mut zero_progress)
                    .await
                    .expect("import tick");
            }
        };

        tick(super::ZERO_PROGRESS_RETIRE_TICKS + 1).await;
        let unchanged = zero_import_lines();
        write_plain_flac(
            &arrived.1.join("02 Dogs (Instrumental).flac"),
            2,
            "Dogs (Instrumental)",
        );
        tick(2).await;
        let changed = zero_import_lines();
        let handle = DownloadClient::queue(&client)
            .await
            .expect("queue")
            .into_iter()
            .map(|item| item.handle)
            .find(|handle| handle.external_id == BATCH)
            .expect("the batch is listed");
        DownloadClient::remove(&client, &handle, false)
            .await
            .expect("remove");
        tick(1).await;
        client.add_completed(BATCH, "Animals", arrived.1.clone());
        tick(2).await;

        assert_eq!(
            (1, 2, 3),
            (unchanged, changed, zero_import_lines()),
            "one line for the unchanged result, one more once its file count changes, \
             and one more once the download is listed again after its client dropped it; \
             captured:\n{}",
            capture.text(),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_untargeted_completed_batch_stays_on_the_client_while_failed_downloads_are_kept() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_untargeted_grab(&storage, BATCH).await;
        let settings = storage
            .reconcile_settings()
            .get()
            .await
            .expect("reconcile settings");
        storage
            .reconcile_settings()
            .put(
                &cider_storage::ReconcileSettingsUpdate {
                    reconcile_enabled: settings.reconcile_enabled,
                    reconcile_interval_secs: settings.reconcile_interval_secs,
                    stall_ttl_secs: settings.stall_ttl_secs,
                    removal_grace_secs: settings.removal_grace_secs,
                    soulseek_removal_grace_secs: settings.soulseek_removal_grace_secs,
                    remove_failed_from_client: false,
                    orphan_tmp_min_age_secs: settings.orphan_tmp_min_age_secs,
                    orphan_sweep_interval_secs: settings.orphan_sweep_interval_secs,
                },
                0,
            )
            .await
            .expect("keep failed downloads");
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(BATCH, "Animals", arrived.1);
        let collaborators = collaborators(&storage, provider);

        run_import_ticks(&collaborators, &client, 2).await;

        assert_eq!(
            (GrabStatus::Failed, Vec::<(String, bool)>::new()),
            (grab_status(&storage, BATCH).await, removed_handles(&client)),
            "the grab retires and the batch stays on the client",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_download_cider_never_grabbed_stays_on_its_client_after_its_import() {
        assert_eq!(
            (None, 2, Vec::new()),
            land_every_track_without_a_typed_grab(false).await,
            "a download no grab row is behind lands both tracks and stays on its client",
        );
    }

    #[tokio::test]
    async fn an_album_download_behind_an_untargeted_grab_stays_on_its_client_after_its_import() {
        assert_eq!(
            (Some(GrabStatus::Imported), 2, Vec::new()),
            land_every_track_without_a_typed_grab(true).await,
            "a download behind a grab with no library target lands both tracks, flips the \
             grab and stays on its client",
        );
    }

    #[tokio::test]
    async fn an_untargeted_completed_batch_that_lands_files_is_imported() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_untargeted_grab(&storage, BATCH).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        write_flac(
            &release.join("01 Pigs on the Wing 1.flac"),
            1,
            "Pigs on the Wing 1",
            ALBUM_RG,
        );
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(BATCH, "Animals", release);
        let collaborators = collaborators(&storage, provider);

        run_import_ticks(&collaborators, &client, 1).await;

        assert_eq!(
            (GrabStatus::Imported, 0),
            (
                grab_status(&storage, BATCH).await,
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "an untargeted batch that landed files is imported, not retired",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_partly_transferred_batch_stays_on_the_client_while_failed_downloads_are_kept() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let settings = storage
            .reconcile_settings()
            .get()
            .await
            .expect("reconcile settings");
        storage
            .reconcile_settings()
            .put(
                &cider_storage::ReconcileSettingsUpdate {
                    reconcile_enabled: settings.reconcile_enabled,
                    reconcile_interval_secs: settings.reconcile_interval_secs,
                    stall_ttl_secs: settings.stall_ttl_secs,
                    removal_grace_secs: settings.removal_grace_secs,
                    soulseek_removal_grace_secs: settings.soulseek_removal_grace_secs,
                    remove_failed_from_client: false,
                    orphan_tmp_min_age_secs: settings.orphan_tmp_min_age_secs,
                    orphan_sweep_interval_secs: settings.orphan_sweep_interval_secs,
                },
                0,
            )
            .await
            .expect("keep failed downloads");
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);
        let mut zero_progress = super::ZeroProgressTracker::default();

        for _ in 0..=super::ZERO_PROGRESS_RETIRE_TICKS {
            super::import_completed_with_client(&collaborators, &client, &mut zero_progress)
                .await
                .expect("import tick");
        }

        assert_eq!(
            (GrabStatus::Failed, 1, Vec::<(String, bool)>::new()),
            (
                grab_status(&storage, BATCH).await,
                storage.blocklist().list().await.expect("blocklist").len(),
                client
                    .removed()
                    .into_iter()
                    .map(|(handle, delete_files)| (handle.external_id, delete_files))
                    .collect::<Vec<_>>(),
            ),
            "the grab retires blocklisted, and the batch stays on the client across later ticks",
        );
        storage.close().await;
    }

    // The refused file is audio outside the tracklist.
    #[tokio::test]
    async fn a_partly_transferred_batch_that_lands_the_whole_album_is_imported() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1"), (2, "Dogs")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            (GrabStatus::Imported, 0),
            (
                grab_status(&storage, BATCH).await,
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "a batch that landed every track of its album is imported, not blocklisted",
        );
        storage.close().await;
    }

    fn completed_download<'a>(
        collaborators: &'a Arc<MusicCollaborators>,
        client: &'a FakeDownloadClient,
        item: &'a QueueItem,
        now: Timestamp,
    ) -> super::CompletedDownload<'a> {
        super::CompletedDownload {
            collaborators,
            download_client: client,
            item,
            now,
        }
    }

    async fn settle_with_the_album_tracks_unreadable(
        collaborators: &Arc<MusicCollaborators>,
        client: &FakeDownloadClient,
        external_id: &str,
    ) -> Vec<cider_import::music::MusicImportOutcome> {
        let storage = collaborators.storage();
        let item = DownloadClient::queue(client)
            .await
            .expect("queue")
            .into_iter()
            .find(|item| item.handle.external_id == external_id)
            .expect("the download is listed");
        let claim = crate::acquire::loop_claim(storage, 1, external_id, MediaType::Music).await;
        let hint = super::album_hint(&claim).expect("the music loop claims the download");
        let pipeline = cider_import::music::MusicImportPipeline::new(
            storage,
            collaborators.events(),
            collaborators.notifiers(),
            collaborators.adoptions(),
        );
        let outcomes = pipeline
            .on_download_complete(
                client,
                external_id,
                &hint,
                cider_import::music::Listings::StoredOnly,
                at(20_000),
            )
            .await
            .expect("import pass");
        cider_test_support::fault::rename_column(
            storage,
            "tracks",
            "edition_extra",
            "edition_extra_unreadable",
        )
        .await;
        super::settle_import_pass(
            &completed_download(collaborators, client, &item, at(20_000)),
            super::ImportTick {
                pipeline: &pipeline,
                hint: &hint,
                outcomes: &outcomes,
                claim: &claim,
            },
            &mut super::ZeroProgressTracker::default(),
        )
        .await;
        outcomes
    }

    #[tokio::test]
    async fn an_already_held_pass_whose_album_files_cannot_be_read_leaves_the_grab_open() {
        let grab = stage_album_grab(true).await;
        tick_album_grab(&grab).await;
        let storage = &grab.storage;
        storage
            .albums()
            .set_monitored(grab.album_id, true)
            .await
            .expect("monitor the album again");
        insert_album_grab(storage, grab.album_id, "hash-again", GrabStatus::Grabbed).await;
        let client = FakeDownloadClient::new();
        client.add_completed(
            "hash-again",
            "Animals",
            grab.dirs.2.path().join("Animals (1977) [FLAC]"),
        );

        let outcomes =
            settle_with_the_album_tracks_unreadable(&grab.collaborators, &client, "hash-again")
                .await;

        assert_eq!(
            (true, GrabStatus::Grabbed, Vec::new()),
            (
                super::already_held(&outcomes),
                grab_status(storage, "hash-again").await,
                client.removed(),
            ),
            "a pass whose files the library holds, settled while the album's tracks \
             cannot be read, leaves its grab open and its download on the client",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_partial_batch_that_landed_files_whose_album_cannot_be_read_is_neither_finalized_nor_retired()
     {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
        let client = FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        let outcomes =
            settle_with_the_album_tracks_unreadable(&collaborators, &client, BATCH).await;

        let landed = outcomes
            .iter()
            .filter(|outcome| {
                matches!(
                    outcome,
                    cider_import::music::MusicImportOutcome::Imported { .. }
                )
            })
            .count();
        assert_eq!(
            (1, GrabStatus::Grabbed, 0, Vec::new()),
            (
                landed,
                grab_status(&storage, BATCH).await,
                storage.blocklist().list().await.expect("blocklist").len(),
                client.removed(),
            ),
            "a partly transferred batch that landed a file, settled while its album's \
             tracks cannot be read, is neither imported nor retired: its grab stays open, \
             nothing is blocklisted and the batch stays on its client",
        );
        storage.close().await;
    }

    // The deferred pass landed the files, so the next pass finds them held and
    // imports nothing; the album's completeness still decides it.
    #[tokio::test]
    async fn a_partial_batch_deferred_after_landing_the_whole_album_is_imported_next_tick() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1"), (2, "Dogs")]);
        let client = FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);
        settle_with_the_album_tracks_unreadable(&collaborators, &client, BATCH).await;
        let deferred = (
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
        );
        cider_test_support::fault::rename_column(
            &storage,
            "tracks",
            "edition_extra_unreadable",
            "edition_extra",
        )
        .await;

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            ((GrabStatus::Grabbed, 0), GrabStatus::Imported, 0),
            (
                deferred,
                grab_status(&storage, BATCH).await,
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "a partly transferred batch deferred after landing every track of its album \
             is imported on the next tick, not retired or blocklisted",
        );
        storage.close().await;
    }

    const TABLE_ALBUM: i64 = 7;

    fn wanting_album() -> super::AlbumFacts {
        super::AlbumFacts {
            id: TABLE_ALBUM,
            gone: super::Fact::Known(false),
            wants_tracks: super::Fact::Known(true),
        }
    }

    fn album_wanting(wants_tracks: super::Fact<bool>) -> super::AlbumFacts {
        super::AlbumFacts {
            wants_tracks,
            ..wanting_album()
        }
    }

    fn partial_batch(
        newest_grab: Option<GrabStatus>,
        remove_failed: super::Fact<bool>,
    ) -> super::TransferFacts {
        super::TransferFacts {
            failures: one_file_refused(),
            newest_grab,
            remove_failed,
        }
    }

    fn claimed_pass() -> super::PassFacts {
        super::PassFacts {
            imported: 0,
            already_held: false,
            stuck_reason: super::DrainReason::ZeroProgress,
            target: super::PassTarget::OpenAlbum(wanting_album()),
            transfer: None,
            zero_progress_ticks: 1,
        }
    }

    fn untargeted_pass() -> super::PassFacts {
        super::PassFacts {
            target: super::PassTarget::Untargeted,
            ..claimed_pass()
        }
    }

    fn terminal_pass() -> super::PassFacts {
        super::PassFacts {
            target: super::PassTarget::TerminalAlbum(wanting_album()),
            ..claimed_pass()
        }
    }

    fn assert_settles(rows: &[(&str, super::PassFacts, super::Settle)]) {
        let expected: Vec<(&str, super::Settle)> = rows
            .iter()
            .map(|(row, _, settle)| (*row, *settle))
            .collect();
        let decided: Vec<(&str, super::Settle)> = rows
            .iter()
            .map(|(row, facts, _)| (*row, super::decide(facts)))
            .collect();
        assert_eq!(
            expected, decided,
            "each row of the settle table answers its own settle",
        );
    }

    #[test]
    fn the_settle_table_finalizes_or_retires_a_pass_by_what_it_landed() {
        use super::{Fact, PassFacts, Settle};
        let open = Some(GrabStatus::Grabbed);
        let retire = Settle::RetireTransferFailed(partial_batch(open, Fact::Known(true)));
        assert_settles(&[
            (
                "a pass that landed files",
                PassFacts {
                    imported: 2,
                    ..claimed_pass()
                },
                Settle::Finalize,
            ),
            (
                "a claimed partial batch that landed files, its album wanting more",
                PassFacts {
                    imported: 1,
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    ..claimed_pass()
                },
                retire,
            ),
            (
                "a claimed partial batch that landed files, its album wanting no more",
                PassFacts {
                    imported: 1,
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                    ..claimed_pass()
                },
                Settle::Finalize,
            ),
            (
                "a claimed partial batch that landed files, its album unreadable",
                PassFacts {
                    imported: 1,
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                    ..claimed_pass()
                },
                Settle::Defer,
            ),
            (
                "a claimed partial batch that landed nothing",
                PassFacts {
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    ..claimed_pass()
                },
                retire,
            ),
            (
                "a claimed partial batch whose files are already held, its album wanting more",
                PassFacts {
                    already_held: true,
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    ..claimed_pass()
                },
                retire,
            ),
            (
                "a claimed partial batch whose files are already held, its album wanting no more",
                PassFacts {
                    already_held: true,
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                    ..claimed_pass()
                },
                Settle::Finalize,
            ),
            (
                "a claimed partial batch whose files are already held, its album unreadable",
                PassFacts {
                    already_held: true,
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                    ..claimed_pass()
                },
                Settle::Defer,
            ),
            (
                "an untargeted partial batch that landed nothing, its grab open",
                PassFacts {
                    transfer: Some(partial_batch(open, Fact::Known(true))),
                    ..untargeted_pass()
                },
                retire,
            ),
        ]);
    }

    #[test]
    fn the_settle_table_skips_finalizes_or_removes_a_pass_that_landed_nothing() {
        use super::{AlbumFacts, Fact, PassFacts, Settle};
        let retired = Some(GrabStatus::Failed);
        assert_settles(&[
            (
                "a claimed pass, its album gone",
                PassFacts {
                    target: super::PassTarget::OpenAlbum(AlbumFacts {
                        gone: Fact::Known(true),
                        wants_tracks: Fact::Known(false),
                        ..wanting_album()
                    }),
                    ..claimed_pass()
                },
                Settle::SkipGoneAlbum,
            ),
            (
                "a claimed pass, its album unreadable",
                PassFacts {
                    target: super::PassTarget::OpenAlbum(AlbumFacts {
                        gone: Fact::Unknown,
                        wants_tracks: Fact::Unknown,
                        ..wanting_album()
                    }),
                    ..claimed_pass()
                },
                Settle::Defer,
            ),
            (
                "a claimed pass already held, its album wanting no more",
                PassFacts {
                    already_held: true,
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                    ..claimed_pass()
                },
                Settle::Finalize,
            ),
            (
                "a claimed pass already held, its album's tracks unreadable",
                PassFacts {
                    already_held: true,
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                    ..claimed_pass()
                },
                Settle::Defer,
            ),
            (
                "a partial batch whose grab retired, failed downloads kept",
                PassFacts {
                    transfer: Some(partial_batch(retired, Fact::Known(false))),
                    ..terminal_pass()
                },
                Settle::LeaveOnClient,
            ),
            (
                "a partial batch whose grab retired, the removal setting unreadable",
                PassFacts {
                    transfer: Some(partial_batch(retired, Fact::Unknown)),
                    ..terminal_pass()
                },
                Settle::Defer,
            ),
            (
                "a partial batch whose grab retired, failed downloads removed",
                PassFacts {
                    transfer: Some(partial_batch(retired, Fact::Known(true))),
                    ..terminal_pass()
                },
                Settle::RemoveRetiredBatch,
            ),
        ]);
    }

    #[test]
    fn the_settle_table_counts_a_pass_that_landed_nothing_toward_retirement() {
        use super::{DrainReason, Fact, PassFacts, Settle, ZERO_PROGRESS_RETIRE_TICKS, ZeroImport};
        assert_settles(&[
            (
                "below the ceiling",
                claimed_pass(),
                Settle::ZeroImport(ZeroImport::Count),
            ),
            (
                "at the ceiling",
                PassFacts {
                    zero_progress_ticks: ZERO_PROGRESS_RETIRE_TICKS,
                    ..claimed_pass()
                },
                Settle::ZeroImport(ZeroImport::RetireStuck {
                    reason: DrainReason::ZeroProgress,
                    album_id: TABLE_ALBUM,
                }),
            ),
            (
                "its album wanting no more",
                PassFacts {
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                    ..claimed_pass()
                },
                Settle::ZeroImport(ZeroImport::Reset),
            ),
            (
                "its album's tracks unreadable",
                PassFacts {
                    target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                    ..claimed_pass()
                },
                Settle::Defer,
            ),
            (
                "no album behind it",
                untargeted_pass(),
                Settle::ZeroImport(ZeroImport::UntargetedBatch),
            ),
        ]);
    }

    #[tokio::test]
    async fn a_partly_transferred_batch_missing_only_an_optional_track_is_imported() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        let dogs = tracks
            .iter()
            .find(|track| track.title == "Dogs")
            .expect("the seeded album lists Dogs")
            .id;
        storage
            .tracks()
            .mark_edition_extras(album_id, &[dogs], at(20_000))
            .await
            .expect("Dogs is marked optional");
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            (GrabStatus::Imported, 0),
            (
                grab_status(&storage, BATCH).await,
                storage.blocklist().list().await.expect("blocklist").len(),
            ),
            "a batch that landed every wanted track of its album is imported, not blocklisted",
        );
        storage.close().await;
    }

    // The reconciler's errored-batch sweep never sees it: it reads as completed.
    #[tokio::test]
    async fn a_partly_transferred_batch_whose_grab_already_failed_is_removed() {
        const BATCH: &str = "slsk://peer/Animals";
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, BATCH, GrabStatus::Failed).await;
        storage
            .albums()
            .update(
                album_id,
                &cider_storage::AlbumUpdate {
                    monitored: Some(false),
                    ..cider_storage::AlbumUpdate::default()
                },
            )
            .await
            .expect("unmonitor album");
        let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
        let collaborators = collaborators(&storage, provider);

        super::import_completed_with_client(
            &collaborators,
            &client,
            &mut super::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");

        assert_eq!(
            vec![(BATCH.to_owned(), true)],
            client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect::<Vec<_>>(),
            "the retired batch is removed with its files",
        );
        storage.close().await;
    }

    // The album stays partial and re-searches its missing track.
    #[tokio::test]
    async fn a_partial_import_is_not_blocklisted() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-partial", GrabStatus::Grabbed).await;
        let release =
            instrumental_edition(&[(1, "Pigs on the Wing 1"), (2, "Dogs (Instrumental)")]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-partial", "Animals", release.1);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("landing tick");
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-partial").await,
            "the landed track flips the grab to imported",
        );
        for _ in 0..3 {
            super::import_completed_with_client(&collaborators, &client, &mut tracker)
                .await
                .expect("zero-progress tick");
        }

        assert_eq!(
            (
                vec![("hash-partial".to_owned(), true)],
                Vec::<String>::new()
            ),
            (removed_handles(&client), held_handles(&storage).await),
            "the drained partial download is removed with its files, not held",
        );
        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty(),
            "a partial import never blocklists its release",
        );
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-partial").await,
            "the imported grab stays imported",
        );
        storage.close().await;
    }

    // An album deleted mid-download is cider-side state, not a release
    // mismatch: the delete retires the grab, failed and naming no album, so the
    // next album to take the freed id does not inherit it, and the loop then
    // leaves the download on the client and blocklists nothing.
    #[tokio::test]
    async fn an_album_deleted_mid_download_retires_its_grab_without_blocklisting() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-deleted", GrabStatus::Grabbed).await;
        let release = instrumental_edition(&[
            (1, "Pigs on the Wing 1 (Instrumental)"),
            (2, "Dogs (Instrumental)"),
        ]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-deleted", "Animals (Instrumentals)", release.1);
        let collaborators = collaborators(&storage, provider);
        let mut tracker = super::ZeroProgressTracker::default();

        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("counting tick");
        storage
            .albums()
            .delete(album_id)
            .await
            .expect("the album is deleted");
        super::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("tick after the album is gone");

        let grab = storage
            .grab_history()
            .by_external_id("hash-deleted")
            .await
            .expect("grab lookup")
            .expect("grab row");
        let blocklist = storage.blocklist().list().await.expect("blocklist");
        assert_eq!(
            (
                GrabStatus::Failed,
                Some("its library title was deleted"),
                None,
                true,
                true
            ),
            (
                grab.status,
                grab.failure_reason.as_deref(),
                grab.media_target,
                blocklist.is_empty(),
                client.removed().is_empty(),
            ),
            "the grab is retired as failed with the title delete's reason and names no album, \
             nothing is blocklisted, and the download stays on the client",
        );
        storage.close().await;
    }

    // An unmatched drain of a download whose album was deleted since its claim
    // writes no blocklist row, and the grab stays failed and naming no album, so
    // the next album to take the freed id inherits neither.
    #[tokio::test]
    async fn an_unmatched_drain_of_a_gone_album_is_not_blocklisted() {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-gone", GrabStatus::Grabbed).await;
        let claimed = grab_of(&storage, "hash-gone").await;
        storage
            .albums()
            .delete(album_id)
            .await
            .expect("the album is deleted");
        let dl = TempDir::new().expect("download dir");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-gone", "Animals", dl.path().join("Animals"));
        let item = DownloadClient::queue(&client)
            .await
            .expect("queue")
            .remove(0);
        let collaborators = collaborators(&storage, provider);

        super::retire_drained_download(
            &completed_download(&collaborators, &client, &item, at(5_000)),
            Some(&claimed),
            super::DrainReason::Unmatched,
            Some(super::MatcherVerdict { album_id }),
        )
        .await;

        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty(),
            "a gone album's release is never blocklisted",
        );
        let grab = storage
            .grab_history()
            .by_external_id("hash-gone")
            .await
            .expect("grab lookup")
            .expect("grab row");
        assert_eq!(
            (GrabStatus::Failed, None),
            (grab.status, grab.media_target),
            "the grab is failed and names no album",
        );
        storage.close().await;
    }

    #[test]
    fn a_stuck_download_names_the_unmatched_reason_only_when_track_matching_refused_every_file() {
        use cider_import::music::MusicImportOutcome as Outcome;
        let refused = || Outcome::NoTrackMatch {
            source: "/dl/01.flac".to_owned(),
        };
        let conflict = Outcome::Conflict {
            album_id: 1,
            source: "/dl/02.flac".to_owned(),
            destination: "/lib/02.flac".to_owned(),
        };
        assert_eq!(
            super::DrainReason::Unmatched,
            super::DrainReason::for_stuck_download(&[refused(), refused()]),
            "every file refused by track matching",
        );
        let far = Outcome::LengthRefused {
            album_id: 1,
            track_id: 1,
            source: "/dl/03.flac".to_owned(),
            file_ms: 184_200,
            track_ms: 282_485,
        };
        assert_eq!(
            super::DrainReason::LengthRefused,
            super::DrainReason::for_stuck_download(&[refused(), far]),
            "every file refused by track matching, one of them on its length",
        );
        assert_eq!(
            [Some(BlocklistKind::Matcher {
                version: MatcherVersion::new(cider_import::MATCHER_VERSION),
            }); 3],
            [
                super::DrainReason::Unmatched,
                super::DrainReason::LengthRefused,
                super::DrainReason::ZeroProgress
            ]
            .map(super::DrainReason::blocklist_kind),
            "an unmatched, length-refused or nothing-new download blocklists until a newer \
             matcher",
        );
        assert_eq!(
            super::DrainReason::ZeroProgress,
            super::DrainReason::for_stuck_download(&[refused(), conflict]),
            "a conflict beside the refusals",
        );
        let contested = || Outcome::ContestedSlot {
            album_id: 1,
            track_id: 1,
            source: "/dl/MP3/01.flac".to_owned(),
            duration_ms: None,
            held: false,
        };
        assert_eq!(
            super::DrainReason::ZeroProgress,
            super::DrainReason::for_stuck_download(&[contested(), contested()]),
            "every file's claim yielded to a competing copy",
        );
        assert_eq!(
            super::DrainReason::ZeroProgress,
            super::DrainReason::for_stuck_download(&[refused(), contested()]),
            "a yielded claim beside a refusal",
        );
        assert_eq!(
            super::DrainReason::ZeroProgress,
            super::DrainReason::for_stuck_download(&[]),
            "a pass with no outcomes",
        );
        assert_eq!(
            [None; 2],
            [
                super::DrainReason::SourceGone,
                super::DrainReason::UntargetedUnimported {
                    remove_failed: super::Fact::Known(true),
                },
            ]
            .map(super::DrainReason::blocklist_kind),
            "the other reasons never blocklist",
        );
    }

    #[test]
    fn zero_import_reasons_tally_counts_every_outcome_variant() {
        use cider_import::music::{LandedTrack, MusicImportOutcome as Outcome};
        let landed = LandedTrack {
            track_id: 1,
            disc: 1,
            track: 1,
            title: "T".to_owned(),
            artist: None,
            path: "/x".to_owned(),
            source: "/x".to_owned(),
            size_bytes: 1,
            quality: None,
        };
        let outcomes = vec![
            Outcome::NoTrackMatch {
                source: "a".to_owned(),
            },
            Outcome::NoTrackMatch {
                source: "b".to_owned(),
            },
            Outcome::LengthRefused {
                album_id: 1,
                track_id: 3,
                source: "g".to_owned(),
                file_ms: 184_200,
                track_ms: 282_485,
            },
            Outcome::ContestedSlot {
                album_id: 1,
                track_id: 1,
                source: "e".to_owned(),
                duration_ms: None,
                held: false,
            },
            Outcome::ContestedSlot {
                album_id: 1,
                track_id: 2,
                source: "f".to_owned(),
                duration_ms: None,
                held: true,
            },
            Outcome::Conflict {
                album_id: 1,
                source: "c".to_owned(),
                destination: "d".to_owned(),
            },
            Outcome::SkippedIdentical {
                album_id: 1,
                landed: landed.clone(),
            },
            Outcome::Imported {
                album_id: 1,
                landed,
            },
        ];
        let reasons = super::ZeroImportReasons::tally(&outcomes);
        assert_eq!(
            super::ZeroImportReasons {
                no_track_match: 2,
                length_refused: 1,
                held_track: 1,
                competing_claim: 1,
                conflict: 1,
                skipped_identical: 1,
                imported: 1,
            },
            reasons,
        );
        assert_eq!(
            "no_track_match=2 length_refused=1 held_track=1 competing_claim=1 conflict=1 \
             skipped_identical=1 imported=1",
            reasons.to_string(),
        );
    }

    #[test]
    fn a_zero_import_tally_counts_a_replacement_as_imported() {
        use cider_import::music::{LandedTrack, MusicImportOutcome as Outcome};
        let outcomes = vec![Outcome::Replaced {
            album_id: 1,
            landed: LandedTrack {
                track_id: 1,
                disc: 1,
                track: 1,
                title: "T".to_owned(),
                artist: None,
                path: "/album/01 - T.flac".to_owned(),
                source: "/download/01 - T.flac".to_owned(),
                size_bytes: 1,
                quality: None,
            },
            replaced: "/album/01 T.mp3".to_owned(),
        }];
        assert_eq!(
            super::ZeroImportReasons {
                imported: 1,
                ..super::ZeroImportReasons::default()
            },
            super::ZeroImportReasons::tally(&outcomes),
        );
    }

    struct HiresCopy {
        storage: Storage,
        collaborators: Arc<MusicCollaborators>,
        client: FakeDownloadClient,
        held: PathBuf,
        // Held so the temp dirs live as long as the fixture.
        _dirs: ((TempDir, TempDir), TempDir),
    }

    // Both tracks hold a 16-bit FLAC in the album's folder, and a completed
    // download behind an open grab brings a 24-bit copy of the first.
    async fn a_hires_copy_of_a_held_track() -> HiresCopy {
        let (storage, album_id, tracks, provider, dirs) = seed_populated_album().await;
        let folder = dirs.0.path().join("Pink Floyd/Animals");
        let mut held = Vec::new();
        for track in &tracks {
            let path = folder.join(format!("{:02} {}.flac", track.track_number, track.title));
            write_lasting_flac(&path, track, 16, 44_100);
            let size = std::fs::metadata(&path).expect("the held file").len();
            storage
                .track_files()
                .insert(&track_file(
                    track.id,
                    path.display().to_string(),
                    size,
                    Some(QualityTier::Flac),
                    None,
                    at(100),
                ))
                .await
                .expect("record the held file");
            held.push(path);
        }
        insert_album_grab(&storage, album_id, HIRES, GrabStatus::Grabbed).await;
        let downloads = TempDir::new().expect("download dir");
        let release = downloads.path().join("Animals [24-96]");
        let first = &tracks[0];
        write_lasting_flac(
            &release.join(format!("01 {}.flac", first.title)),
            first,
            24,
            96_000,
        );
        let client = FakeDownloadClient::new();
        client.add_completed(HIRES, "Animals", release);
        HiresCopy {
            collaborators: collaborators(&storage, provider),
            storage,
            client,
            held: held.swap_remove(0),
            _dirs: (dirs, downloads),
        }
    }

    // A FLAC of `bits` bits at `rate` Hz, as long as every other one here.
    fn write_lasting_flac(path: &Path, track: &Track, bits: u8, rate: u32) {
        use lofty::config::WriteOptions;
        use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
        use lofty::tag::{Tag, TagType};
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        let stream =
            media_files::flac(Duration::from_secs(200), bits, rate).expect("a FLAC stream");
        std::fs::write(path, stream).expect("write the stream");
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_track(u32::from(track.track_number));
        tag.set_title(track.title.clone());
        tag.insert_text(ItemKey::MusicBrainzReleaseGroupId, ALBUM_RG.to_owned());
        tag.save_to_path(path, WriteOptions::default())
            .expect("save the tags");
    }

    #[tokio::test]
    async fn a_pass_that_replaces_a_held_file_finalizes_its_grab() {
        let copy = a_hires_copy_of_a_held_track().await;

        run_import_ticks(&copy.collaborators, &copy.client, 1).await;

        assert_eq!(
            (GrabStatus::Imported, vec![(HIRES.to_owned(), true)], false),
            (
                grab_status(&copy.storage, HIRES).await,
                removed_handles(&copy.client),
                copy.held.exists(),
            ),
            "the replacement lands the download's file, so the grab imports and its \
             download leaves the client",
        );
        copy.storage.close().await;
    }

    // An import replacement takes the turn a scan's settle holds.
    #[tokio::test]
    async fn the_import_loop_replaces_a_held_file_only_on_the_scans_turn() {
        const TURNS_A_FREE_IMPORT_NEEDS: usize = 100_000;
        let copy = a_hires_copy_of_a_held_track().await;
        let adoptions = copy.collaborators.adoptions();
        let settling = adoptions.turn().await;

        let tick = tokio::spawn({
            let collaborators = Arc::clone(&copy.collaborators);
            let client = copy.client.clone();
            async move { run_import_ticks(&collaborators, &client, 1).await }
        });
        for _ in 0..TURNS_A_FREE_IMPORT_NEEDS {
            if tick.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let waited = (!tick.is_finished(), copy.held.exists());
        drop(settling);
        tick.await.expect("the tick joins");

        assert_eq!(
            ((true, true), false),
            (waited, copy.held.exists()),
            "the tick replaces nothing while the scan holds the turn, then replaces the \
             16-bit file",
        );
        copy.storage.close().await;
    }

    async fn land_every_track_without_a_typed_grab(
        untargeted_grab: bool,
    ) -> (Option<GrabStatus>, usize, Vec<(DownloadHandle, bool)>) {
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        if untargeted_grab {
            insert_untargeted_grab(&storage, "hash-raw").await;
        }
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (1977) [FLAC]");
        write_flac(
            &release.join("01 Pigs on the Wing 1.flac"),
            1,
            "Pigs on the Wing 1",
            ALBUM_RG,
        );
        write_flac(&release.join("02 Dogs.flac"), 2, "Dogs", ALBUM_RG);
        let client = FakeDownloadClient::new();
        client.add_completed("hash-raw", "Animals", release);
        run_import_ticks(&collaborators(&storage, provider), &client, 1).await;

        let status = storage
            .grab_history()
            .by_external_id("hash-raw")
            .await
            .expect("grab lookup")
            .map(|grab| grab.status);
        let wanted: Vec<i64> = storage
            .tracks()
            .wanted_by_album(album_id)
            .await
            .expect("wanted tracks")
            .iter()
            .map(|track| track.id)
            .collect();
        let with_files = storage
            .track_files()
            .track_ids_with_files(&wanted)
            .await
            .expect("file presence")
            .len();
        storage.close().await;
        (status, with_files, client.removed())
    }

    mod already_held {
        use cider_core::GrabStatus;

        use super::{
            FakeDownloadClient, grab_status, import_album_grab, test_util, tick_music_client,
        };

        #[tokio::test]
        async fn an_album_grab_over_files_the_library_holds_is_imported_and_leaves_its_client() {
            let (_first, storage, album_id, (_lib, _db, dl)) = import_album_grab(true).await;
            storage
                .grab_history()
                .insert(&cider_storage::NewGrab {
                    external_id: Some("hash-again".to_owned()),
                    media_target: Some(cider_storage::GrabTarget {
                        kind: cider_core::GrabTargetKind::Album,
                        id: album_id,
                    }),
                    ..test_util::new_grab("rid-animals-again", "Pink Floyd - Animals", 200)
                })
                .await
                .expect("second grab");
            let client = FakeDownloadClient::new();
            client.add_completed(
                "hash-again",
                "Animals",
                dl.path().join("Animals (1977) [FLAC]"),
            );

            tick_music_client(&storage, &client).await;

            let removed: Vec<(String, bool)> = client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect();
            assert_eq!(
                (vec![("hash-again".to_owned(), true)], GrabStatus::Imported),
                (removed, grab_status(&storage, "hash-again").await),
                "a typed grab whose files the library already holds byte for byte is \
                 finalized as the TV loop does: grab imported, download removed with its files",
            );
            storage.close().await;
        }
    }
}
