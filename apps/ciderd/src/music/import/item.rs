use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::Timestamp;

use cider_core::GrabTargetKind;
use cider_download::{DownloadClient, QueueItem};
use cider_import::ImportError;
use cider_import::music::{
    CoveredTrack, ItemHint, Listings, MusicImportOutcome, MusicImportPipeline,
};
use cider_search::SearchServiceError;
use cider_storage::{GrabRecord, MatcherVersion};

use crate::acquire::LoopClaim;
use crate::music::{DownloadKey, MusicCollaborators};

use super::{DrainReason, Fact, ServedKey, ZERO_PROGRESS_RETIRE_TICKS, ZeroProgressTracker};

/// One tick's walk of a completed download the music import loop claimed.
pub struct CompletedDownload<'a> {
    pub collaborators: &'a Arc<MusicCollaborators>,
    pub download_client: &'a dyn DownloadClient,
    pub item: &'a QueueItem,
    /// The grab the walk serves it to; `None` when no grab is behind it.
    pub grab_id: Option<i64>,
    pub now: Timestamp,
}

impl CompletedDownload<'_> {
    /// When an item grab is behind the download, or its read failed, walk it
    /// as one: import and settle it, or drain it once its grab ended, and
    /// answer the artists whose albums a file landed on; `None` for a download
    /// no item grab is behind.
    pub async fn walk_item(
        &self,
        pipeline: &MusicImportPipeline<'_>,
        claim: &LoopClaim,
        zero_progress: &mut ZeroProgressTracker,
    ) -> Option<BTreeSet<i64>> {
        match self.item_grab(claim).await {
            Fact::Known(Some(grab)) => Some(self.process(&grab, pipeline, zero_progress).await),
            Fact::Known(None) => None,
            Fact::Unknown => Some(BTreeSet::new()),
        }
    }

    async fn item_grab<'claim>(&self, claim: &'claim LoopClaim) -> Fact<Option<ItemGrab<'claim>>> {
        match claim {
            LoopClaim::Claim(claimed) | LoopClaim::Terminal(claimed) => {
                self.coverage_of(&claimed.record).await
            }
            LoopClaim::Untargeted(_) | LoopClaim::Overdue | LoopClaim::Skip => Fact::Known(None),
        }
    }

    async fn coverage_of<'claim>(
        &self,
        record: &'claim GrabRecord,
    ) -> Fact<Option<ItemGrab<'claim>>> {
        let album_id = record
            .media_target
            .filter(|target| target.kind == GrabTargetKind::Album)
            .map(|target| target.id);
        match album_id {
            Some(album_id) => match self
                .collaborators
                .storage()
                .grab_tracks()
                .for_grab(record.id)
                .await
            {
                Ok(rows) => Fact::Known((!rows.is_empty()).then(|| {
                    ItemGrab {
                        hint: ItemHint {
                            album_id,
                            grab_id: record.id,
                            covered: rows
                                .into_iter()
                                .filter_map(|row| {
                                    row.track_id.map(|track_id| CoveredTrack {
                                        track_id,
                                        file: row.file,
                                    })
                                })
                                .collect(),
                        },
                        record,
                    }
                })),
                Err(err) => {
                    tracing::warn!(external_id = %self.external_id(), error = %err, "music import loop could not read a grab's coverage; the download waits for the next tick");
                    Fact::Unknown
                }
            },
            None => Fact::Known(None),
        }
    }

    async fn process(
        &self,
        grab: &ItemGrab<'_>,
        pipeline: &MusicImportPipeline<'_>,
        zero_progress: &mut ZeroProgressTracker,
    ) -> BTreeSet<i64> {
        let external_id = self.external_id();
        if grab.record.is_terminal() {
            zero_progress.clear(&self.key());
            self.remove_download(grab, "an item grab that already ended")
                .await;
            BTreeSet::new()
        } else {
            let metadata = self.collaborators.metadata();
            let listings = zero_progress.listings(&self.key(), &*metadata, self.now);
            let imported = pipeline
                .on_item_download_complete(
                    self.download_client,
                    external_id,
                    &grab.hint,
                    listings,
                    self.now,
                )
                .await;
            self.settle_import(grab, imported, listings, zero_progress)
                .await
        }
    }

    async fn settle_import(
        &self,
        grab: &ItemGrab<'_>,
        imported: Result<Vec<MusicImportOutcome>, ImportError>,
        listings: Listings<'_>,
        zero_progress: &mut ZeroProgressTracker,
    ) -> BTreeSet<i64> {
        let external_id = self.external_id();
        let key = self.key();
        match imported {
            Ok(outcomes) => {
                zero_progress.listings_answered(&key, external_id, listings);
                zero_progress.clear(&key);
                self.settle(grab, &outcomes).await;
                super::changed_artists(self.collaborators.storage(), &outcomes).await
            }
            // MusicBrainz was busy or unreachable while a file's length was
            // judged: nothing landed, and the download waits as an album's does.
            Err(ImportError::Metadata(err)) => {
                zero_progress.listings_unanswered(key, external_id, &err, self.now);
                BTreeSet::new()
            }
            Err(err) if err.is_source_missing() => {
                zero_progress.clear(&key);
                self.retire(grab, ItemEnd::SourceGone).await;
                BTreeSet::new()
            }
            Err(ImportError::NoMediaFile { save_path }) => {
                tracing::debug!(external_id = %external_id, save_path = %save_path, "music import loop found no importable audio file an item grab selected");
                if ZERO_PROGRESS_RETIRE_TICKS <= zero_progress.note(key.clone()) {
                    zero_progress.clear(&key);
                    self.retire(grab, ItemEnd::NoImportableAudio).await;
                }
                BTreeSet::new()
            }
            Err(err) => {
                zero_progress.clear(&key);
                tracing::warn!(external_id = %external_id, error = %err, "music import loop could not import an item grab's download");
                BTreeSet::new()
            }
        }
    }

    async fn settle(&self, grab: &ItemGrab<'_>, outcomes: &[MusicImportOutcome]) {
        let covered: Vec<i64> = grab.hint.covered.iter().map(|row| row.track_id).collect();
        match self
            .collaborators
            .storage()
            .track_files()
            .track_ids_with_files(&covered)
            .await
        {
            Ok(held) if !covered.is_empty() && covered.iter().all(|track| held.contains(track)) => {
                self.import(grab, outcomes).await;
            }
            Ok(_) => {
                let name_taken = outcomes
                    .iter()
                    .any(|outcome| matches!(outcome, MusicImportOutcome::Conflict { .. }));
                self.retire(grab, ItemEnd::NotLanded { name_taken }).await;
            }
            Err(err) => {
                tracing::warn!(grab_id = grab.record.id, error = %err, "music import loop could not read whether an item grab's tracks hold a file; it is settled next tick");
            }
        }
    }

    async fn import(&self, grab: &ItemGrab<'_>, outcomes: &[MusicImportOutcome]) {
        let storage = self.collaborators.storage();
        let ended = crate::acquire::shared::finalize_imported(
            storage,
            super::LOOP_KIND,
            self.download_client,
            Some(grab.record),
            self.external_id(),
            self.now,
            std::future::ready(true),
        )
        .await;
        if ended {
            for album_id in super::landed_album_ids(outcomes) {
                crate::acquire::auto_unmonitor::after_album_import(storage, album_id, self.now)
                    .await;
            }
        }
    }

    // By id: a newer grab on the handle is not the one this walk settles.
    async fn retire(&self, grab: &ItemGrab<'_>, end: ItemEnd) {
        let grab_history = self.collaborators.storage().grab_history();
        match grab_history
            .fail_by_id(grab.record.id, &end.label(), self.now.as_second())
            .await
        {
            Ok(()) => {
                if end.judges_the_release()
                    && let Err(err) = grab_history
                        .stamp_matcher_version_of(
                            grab.record.id,
                            MatcherVersion::new(cider_import::MATCHER_VERSION),
                        )
                        .await
                {
                    tracing::warn!(grab_id = grab.record.id, error = %err, "music import loop could not record the matcher's verdict on an item grab");
                }
                tracing::warn!(external_id = %self.external_id(), grab_id = grab.record.id, reason = %end.label(), "music import loop retired an item grab");
                self.remove_download(grab, "a retired item grab").await;
            }
            Err(err) => {
                tracing::warn!(grab_id = grab.record.id, error = %err, "music import loop could not flip an item grab to failed; it is retired next tick");
            }
        }
    }

    async fn remove_download(&self, grab: &ItemGrab<'_>, whose: &str) {
        let external_id = self.external_id();
        match cider_search::remove_from_client(
            self.collaborators.storage(),
            self.download_client,
            &self.item.handle,
            true,
        )
        .await
        {
            Ok(()) => {
                tracing::info!(external_id = %external_id, grab_id = grab.record.id, whose, "music import loop removed a download with its files");
            }
            Err(SearchServiceError::StillGrabbed) => {
                tracing::info!(external_id = %external_id, grab_id = grab.record.id, whose, "music import loop kept a download: another grab waits on it");
            }
            Err(err) => {
                tracing::warn!(external_id = %external_id, grab_id = grab.record.id, whose, error = %err, "music import loop could not remove a download; retrying next tick");
            }
        }
    }

    fn external_id(&self) -> &str {
        self.item.handle.external_id.as_str()
    }

    pub fn key(&self) -> ServedKey {
        ServedKey {
            download: DownloadKey::of_item(self.item),
            grab_id: self.grab_id,
        }
    }
}

/// Why the music import loop ended an item grab. Each end fails the grab with
/// no blocklist entry and no `Failed` track row, and removes its download with
/// its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemEnd {
    SourceGone,
    NoImportableAudio,
    /// A covered track was left without a file; `name_taken` when another
    /// file holds the name it would take.
    NotLanded {
        name_taken: bool,
    },
}

impl ItemEnd {
    /// The grab's failure reason.
    pub fn label(self) -> String {
        match self {
            Self::SourceGone => DrainReason::SourceGone.label(),
            Self::NoImportableAudio => DrainReason::NoImportableAudio.label(),
            Self::NotLanded { name_taken: false } => {
                "the download holds no copy of the wanted track".to_owned()
            }
            Self::NotLanded { name_taken: true } => {
                "another file holds the wanted track's name in its album's folder".to_owned()
            }
        }
    }

    // A name another file holds says nothing about the release.
    const fn judges_the_release(self) -> bool {
        matches!(self, Self::NotLanded { name_taken: false })
    }
}

struct ItemGrab<'claim> {
    record: &'claim GrabRecord,
    hint: ItemHint,
}
