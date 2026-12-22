//! The TV download-complete import pipeline.
//!
//! [`TvImportPipeline`] is the TV twin of the movie [`crate::pipeline::ImportPipeline`]:
//! it turns a finished TV download into one or more library [`EpisodeFile`]s.
//!
//! ## Movie-vs-TV routing
//!
//! The import loops do not tag a download as "movie" or "TV" up front — the qBit
//! category the grab recorded is not read for dispatch. Routing is by **library
//! match**: this pipeline parses each file and looks for a series — a monitored
//! one, or the grab's own target — that the name the file gives its series names,
//! by the TV identity rule acquisition grabs by.
//! When no series matches, [`TvImportPipeline::import_file`] returns
//! [`TvImportOutcome::NoSeriesMatch`] (a skip, not an error) so the download is
//! left for the movie pipeline; symmetrically the movie pipeline's title+year
//! match leaves a TV download alone.
//!
//! All `std::fs` mutation is delegated to the [`crate::fs`] module.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use cider_core::{
    Episode, EpisodeFile, EpisodeIndex, MediaType, QualityProfile, QualityTier, Series,
};
use cider_download::DownloadClient;
use cider_events::{
    EpisodeFilePayload, EpisodeImportConflict, EpisodeImported, EpisodeUpgraded, Event, EventBus,
};
use cider_mediaserver::LibraryNotifier;
use cider_parser::{EpisodeName, EpisodeNumbers, parse};
use cider_storage::{
    CopySettled, EpisodeFailure, HeldEpisodeFile, NewEpisodeFile, NewEpisodeImport,
    RecordedEpisodeImport, Storage,
};

use crate::AdoptionLock;
use crate::error::ImportError;
use crate::fs::{self, FileOpError};
use crate::landing::{self, CollisionVerdict, DestinationRecord};
use crate::naming::episode_destination_path;
use crate::place::Destination;
use crate::reference;
use crate::settle;
use crate::settle::video::{self, EpisodeClaim, EpisodeCopies};

// A module, not re-exported items: its path names the boot pass apart from the import (`tv::refile::run`).
pub mod refile;

const REFRESH_SITE: &str = "tv_import";

/// The grab a completed TV download came from, as the import weighs it: its
/// `grab_history` row, the series it targeted and the episodes it recorded as
/// its coverage (its `Grabbed` history rows).
///
/// Coverage is the acquisition decision itself, persisted when the release was
/// grabbed — the operator's pick in the picker, or the episodes the loop found
/// wanted — so an episode it names takes its file whether or not it is still
/// monitored, and the targeted series is matched even when none of its
/// episodes is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesGrab {
    /// The `grab_history` row the download came from, which every file row the
    /// import writes records.
    pub grab_id: i64,
    /// The library series the grab targeted.
    pub series_id: i64,
    /// The episodes the grab covered; empty when it recorded none.
    pub covered_episode_ids: BTreeSet<i64>,
}

/// Outcome of a single [`TvImportPipeline::import_file`] step.
///
/// A file that matched no candidate series is reported as
/// [`TvImportOutcome::NoSeriesMatch`] rather than an error, so the import loop
/// can leave it for the movie pipeline. A file with no parsed episode number is
/// [`TvImportOutcome::NoEpisodeInRelease`] for the same reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvImportOutcome {
    /// A file landed and was attached to its episode(s) and is no upgrade: a
    /// fresh one, or an operator's pick the upgrade gate would have refused.
    Imported {
        /// The stored episode-file row.
        file: EpisodeFile,
        /// The episode ids the file was attached to.
        episode_ids: Vec<i64>,
    },
    /// A better copy replaced held files of the matched episode(s); a replaced
    /// file that also backs another episode keeps that episode.
    Upgraded {
        /// The stored episode-file row for the new file.
        file: EpisodeFile,
        /// The episode ids the new file was attached to.
        episode_ids: Vec<i64>,
        /// The best tier among the replaced files, when it was classified.
        previous_quality: Option<QualityTier>,
    },
    /// The destination existed with byte-identical content; the re-import was an
    /// idempotent no-op.
    SkippedIdentical {
        /// The destination path that already held the same bytes.
        path: String,
    },
    /// The destination held another file — other bytes, or a file recorded for
    /// another episode; nothing was imported. The
    /// import emits a conflict event; the in-place adopt, whose source is its
    /// destination, emits none.
    Conflict {
        /// The source path that could not be imported.
        source: String,
        /// The conflicting destination path.
        destination: String,
    },
    /// The file matched no candidate series — no monitored series, nor the
    /// grab's target — so it is left for the movie pipeline.
    NoSeriesMatch {
        /// The release title that failed to match a series.
        release: String,
    },
    /// The file carried no episode number (a season-pack folder name or a
    /// non-episode file) — nothing to attach it to, so it is skipped.
    NoEpisodeInRelease {
        /// The release name that carried no `SxxEyy`.
        release: String,
    },
    /// The file parsed to an `SxxEyy` tag but the matched series has no episode
    /// row for it (the season or episode number is not yet in the library —
    /// metadata sync may add it later). A per-file skip rather than a whole-
    /// download abort, so the other files in a pack still import. The
    /// on-disk file is left in place.
    NoEpisodeMatch {
        /// The `S{NN}E{MM}` tag that resolved no episode row.
        tag: String,
        /// The source path that could not be attached to an episode.
        source: String,
    },
    /// The file matched a series and resolved to its episode rows, but none of
    /// them accepts an import ([`cider_core::episode_accepts_import`]): not
    /// monitored, and not covered by the grab the download came from. Nothing
    /// lands and the file is left where it is.
    NotWanted {
        /// The series the file matched.
        series_id: i64,
        /// The `S{NN}E{MM}` tag the file carries.
        tag: String,
        /// The source path that was not imported.
        source: String,
    },
    /// The file's episodes hold a file it does not replace, for `reason`.
    /// Nothing lands and the held file stays.
    NotAnUpgrade {
        /// The source path that was not imported.
        source: String,
        /// Why the held file stays.
        reason: HeldFileKept,
    },
    /// The file's path is not valid UTF-8, so it cannot be stored losslessly in
    /// the `TEXT` `path` column — skipped, never adopted, so two
    /// distinct non-UTF-8 paths can never collide on one lossy `U+FFFD` key.
    SkippedNonUtf8Path {
        /// A lossy rendering of the skipped path, for the run summary only —
        /// never stored and never used as an idempotency key.
        path: String,
    },
    /// The in-place adopt's file held the content of a file its episodes
    /// keep, which ranks equal or better, and was deleted from disk.
    RemovedAsCopy {
        /// The deleted file's path.
        source: String,
        /// Where the file holding its content lies.
        kept: String,
    },
    /// The in-place adopt's file is a copy or another version of a file its
    /// episodes hold that could not be settled: nothing was deleted, moved or
    /// recorded.
    Unsettled {
        /// The file's path.
        source: String,
    },
}

impl TvImportOutcome {
    /// The episodes this outcome landed a file on: at least one for an
    /// imported or upgraded file, none for any other outcome.
    #[must_use]
    pub fn landed_episode_ids(&self) -> &[i64] {
        match self {
            Self::Imported { episode_ids, .. } | Self::Upgraded { episode_ids, .. } => episode_ids,
            Self::SkippedIdentical { .. }
            | Self::Conflict { .. }
            | Self::NoSeriesMatch { .. }
            | Self::NoEpisodeInRelease { .. }
            | Self::NoEpisodeMatch { .. }
            | Self::NotWanted { .. }
            | Self::NotAnUpgrade { .. }
            | Self::SkippedNonUtf8Path { .. }
            | Self::RemovedAsCopy { .. }
            | Self::Unsettled { .. } => &[],
        }
    }
}

/// Why a file did not replace the file its episodes hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldFileKept {
    /// The profile allows no upgrade, or the file ranks no higher than the
    /// best held file.
    NotAnUpgrade {
        /// The file's quality tier.
        candidate: QualityTier,
        /// The best held file's quality tier.
        existing: QualityTier,
    },
    /// The best held file already meets the profile's cutoff.
    CutoffSatisfied {
        /// The best held file's quality tier.
        existing: QualityTier,
        /// The profile's cutoff tier.
        cutoff: QualityTier,
    },
}

impl From<landing::RejectImport> for HeldFileKept {
    fn from(refusal: landing::RejectImport) -> Self {
        match refusal {
            landing::RejectImport::NotAnUpgrade {
                candidate,
                existing,
            } => Self::NotAnUpgrade {
                candidate,
                existing,
            },
            landing::RejectImport::CutoffSatisfied {
                existing, cutoff, ..
            } => Self::CutoffSatisfied { existing, cutoff },
        }
    }
}

/// The TV import pipeline. Cheap to construct (borrows its collaborators); built
/// per import-loop iteration, exactly like the movie [`crate::pipeline::ImportPipeline`].
///
/// Media servers are optional: an operator who runs none passes an empty slice
/// and the refresh asks nobody, as it sends nothing to a server with no series
/// library.
pub struct TvImportPipeline<'a> {
    storage: &'a Storage,
    events: &'a EventBus,
    notifiers: &'a [Arc<dyn LibraryNotifier>],
    /// Upper bound on each media server's refresh; defaults to
    /// [`cider_mediaserver::DEFAULT_REFRESH_TIMEOUT`].
    refresh_timeout: Duration,
    adoptions: AdoptionLock,
}

impl<'a> TvImportPipeline<'a> {
    /// A pipeline that lands each download's file on a turn of `adoptions`, the
    /// library's lock.
    #[must_use]
    pub fn new(
        storage: &'a Storage,
        events: &'a EventBus,
        notifiers: &'a [Arc<dyn LibraryNotifier>],
        adoptions: AdoptionLock,
    ) -> Self {
        Self {
            storage,
            events,
            notifiers,
            refresh_timeout: cider_mediaserver::DEFAULT_REFRESH_TIMEOUT,
            adoptions,
        }
    }

    /// This pipeline with each media server's refresh bounded by
    /// `refresh_timeout` in place of the default.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_refresh_timeout(mut self, refresh_timeout: Duration) -> Self {
        self.refresh_timeout = refresh_timeout;
        self
    }

    /// Import every video file of the finished download `client` lists as
    /// `external_id` and return the per-file outcomes in directory order;
    /// `grab` is the series grab it came from, `None` when untargeted.
    ///
    /// # Errors
    /// [`ImportError::DownloadItemNotFound`] for an unknown id,
    /// [`ImportError::NoMediaFile`] when it holds no video, and any storage,
    /// filesystem or download-client error of a file, which aborts the import.
    pub async fn on_download_complete(
        &self,
        client: &dyn DownloadClient,
        external_id: &str,
        grab: Option<&SeriesGrab>,
        now: Timestamp,
    ) -> Result<Vec<TvImportOutcome>, ImportError> {
        let item = landing::locate_item(client, external_id).await?;
        // Scan THIS torrent's own path, never the shared `save_path` base dir.
        // `save_path` is the download client's base directory under which every
        // torrent from every client is written; walking it would import files
        // belonging to other torrents (e.g. a co-located Radarr's downloads). An
        // empty/missing `content_path` surfaces as NoMediaFile — never a fallback
        // to `save_path`, which would reintroduce the cross-client hazard.
        // No claimed title: an episode name's title run ends at its first quality
        // tag or year, never at `SxxEyy`, so it already exempts the episode title
        // (`Show.S01E03.The.Trailer.Park.1080p.WEB.mkv`); the series title would
        // narrow that. A name with neither passes, and the per-file `SxxEyy`
        // mapping is then the net.
        let files = landing::locate_video_files(&item.content_path, None).await?;
        let download_quality = parse(&item.name).quality_tier();
        let download_name = cider_parser::episode_name_of(&item.name);
        if files.is_empty() {
            return Err(ImportError::NoMediaFile {
                save_path: item.content_path.display().to_string(),
            });
        }
        let mut outcomes = Vec::with_capacity(files.len());
        for source in files {
            // Per-file isolation: a file whose parsed `SxxEyy` resolves no
            // episode row is a per-file skip, not a whole-download abort — the
            // other files in a pack still import, and the row-less file surfaces
            // as a `NoEpisodeMatch` outcome (metadata sync may add the row later;
            // the on-disk file stays in place).
            // Every other error is systemic (storage, fs, download client) and
            // still aborts the download.
            let outcome = match self
                .import_file(&source, grab, download_quality, download_name.as_ref(), now)
                .await
            {
                Ok(outcome) => outcome,
                Err(ImportError::NoEpisodeMatch { tag, .. }) => TvImportOutcome::NoEpisodeMatch {
                    tag,
                    source: source.display().to_string(),
                },
                Err(err) => return Err(err),
            };
            outcomes.push(outcome);
        }
        Ok(outcomes)
    }

    /// Import the file at `source` into the episodes its name is (its title
    /// judged against the series' episodes) that accept it, in the series it
    /// names or else `grab`'s, recording `grab`; a file whose name and folder
    /// carry no quality takes `download_quality`, a name with no title
    /// `download_name`'s. A file landing nothing returns why as its [`TvImportOutcome`].
    ///
    /// # Errors
    /// Any storage or filesystem error of the file.
    pub async fn import_file(
        &self,
        source: &Path,
        grab: Option<&SeriesGrab>,
        download_quality: QualityTier,
        download_name: Option<&EpisodeName>,
        now: Timestamp,
    ) -> Result<TvImportOutcome, ImportError> {
        let stem = landing::file_stem_lossy(source);
        let Some(written) = cider_parser::episode_name_of(&stem) else {
            return Ok(TvImportOutcome::NoEpisodeInRelease { release: stem });
        };
        let episode_name = match download_name {
            Some(download) => written.titled_by(download),
            None => written,
        };
        let name = cider_parser::series_name_of(&stem);
        let Some(series) = self.file_series(&name, &stem, grab).await? else {
            return Ok(TvImportOutcome::NoSeriesMatch { release: name });
        };
        let index = EpisodeIndex::of_series(
            &self.storage.seasons().numbers(series.id).await?,
            &self.storage.episodes().by_series(series.id).await?,
        );
        let numbers = episode_name.episodes_in(&index);
        let numbered = numbered_only(&episode_name);
        if numbers != numbered {
            tracing::info!(
                series_id = series.id,
                file = %source.display(),
                numbered = %cider_core::format_season_episode_tag(numbered.season(), numbered.episodes()),
                titled = %cider_core::format_season_episode_tag(numbers.season(), numbers.episodes()),
                "importing a file for the episode its title names, not its number",
            );
        }
        let season = numbers.season();
        let episodes = self
            .match_episodes(&series, season, numbers.episodes())
            .await?;
        if !accepts_import(&episodes, grab) {
            return Ok(TvImportOutcome::NotWanted {
                series_id: series.id,
                tag: cider_core::format_season_episode_tag(season, numbers.episodes()),
                source: source.display().to_string(),
            });
        }
        let quality = match settle::effective_tier(None, source) {
            QualityTier::Unknown => download_quality,
            named => named,
        };
        let profile = reference::quality_profile(self.storage, series.quality_profile_id).await?;
        let root = reference::root_path(self.storage, series.root_folder_id).await?;

        let episode_title = single_episode_title(&episodes);
        let extension = landing::extension_lossy(source);
        let scheme = episode_destination_path(
            &root,
            &series.title,
            season,
            numbers.episodes(),
            episode_title.as_deref(),
            quality,
            &extension,
        );
        let episode_ids: Vec<i64> = episodes.iter().map(|episode| episode.id).collect();
        let arriving = Arriving {
            series: &series,
            season,
            episode_numbers: numbers.episodes(),
            episode_ids: &episode_ids,
            source,
            quality,
            scheme: &scheme,
            grab,
            now,
        };
        // The media servers are asked to rescan once the turn is over.
        let landed = {
            let _turn = self.adoptions.turn().await;
            self.land(&arriving, profile).await?
        };
        Ok(self.announce(&arriving, landed).await)
    }

    // The title's files are read on the turn, so the gate and the replacement
    // see what a settle that held it left.
    async fn land(
        &self,
        arriving: &Arriving<'_>,
        profile: QualityProfile,
    ) -> Result<Landed, ImportError> {
        let destination = series_destination(
            self.storage,
            arriving.series,
            arriving.season,
            arriving.scheme,
        )
        .await?;
        let chosen = self.chosen(arriving).await?;
        let arrival = Arrival {
            quality: arriving.quality,
            profile,
            held: video::held_outside_extras(self.storage, arriving.episode_ids).await?,
            episodes: arriving.episode_ids.iter().copied().collect(),
            chosen,
        };
        let (refusal, supersession) = match arrival.weigh() {
            Weighed::Lands(supersession) => (None, supersession),
            Weighed::Refused {
                refusal,
                beside_held,
            } => (Some(refusal), beside_held),
        };
        let request = arriving.request(&destination, &supersession);
        let exists = fs::exists(&destination).await?;
        if exists
            && !matches!(chosen, Chosen::BySearch)
            && supersession.takes_the_name_of(&destination)
            && DestinationRecord::Ours
                .judge(arriving.source, &destination)
                .await?
                == CollisionVerdict::Conflict
        {
            return self.land_over(&request).await;
        }
        let at_destination = if exists {
            Some(self.collision(&arriving.collision(&destination)).await?)
        } else {
            None
        };
        match (at_destination, refusal) {
            (Some(AtDestination::Settled(outcome)), _) => Ok(Landed::Settled(outcome)),
            // A file a stopped pass placed that is refused now is recorded
            // beside the held files, replacing none.
            (Some(AtDestination::TakeOver), _) => {
                self.record_landed(&request).await.map(Landed::Recorded)
            }
            (None, Some(refusal)) => Ok(Landed::Settled(TvImportOutcome::NotAnUpgrade {
                source: arriving.source.display().to_string(),
                reason: refusal.into(),
            })),
            (None, None) => self.land_file(&request).await,
        }
    }

    // A pick speaks for a file whose every episode its grab covers, so of the
    // grab's own series; any other file of its download, one that also holds an
    // episode nobody picked included, is weighed as one cider chose.
    async fn chosen(&self, arriving: &Arriving<'_>) -> Result<Chosen, ImportError> {
        let covering = arriving.grab.filter(|grab| {
            arriving
                .episode_ids
                .iter()
                .all(|id| grab.covered_episode_ids.contains(id))
        });
        let picked = landing::picked_grab(self.storage, covering.map(|grab| grab.grab_id)).await?;
        Ok(match picked {
            None => Chosen::BySearch,
            Some(grab) if names_its_episodes(&grab.title) => Chosen::PickedAlone,
            Some(_pack) => Chosen::PickedInPack,
        })
    }

    async fn announce(&self, arriving: &Arriving<'_>, landed: Landed) -> TvImportOutcome {
        match landed {
            Landed::Settled(outcome) => outcome,
            Landed::Recorded(recorded) => {
                self.refresh_libraries().await;
                self.emit_landed(arriving, &recorded);
                let episode_ids = arriving.episode_ids.to_vec();
                match recorded.landed_as {
                    LandedAs::Upgraded { previous_quality } => TvImportOutcome::Upgraded {
                        file: recorded.file,
                        episode_ids,
                        previous_quality,
                    },
                    LandedAs::Imported => TvImportOutcome::Imported {
                        file: recorded.file,
                        episode_ids,
                    },
                }
            }
        }
    }

    async fn land_file(&self, request: &LandRequest<'_>) -> Result<Landed, ImportError> {
        let staged = fs::stage_and_commit(vec![(
            request.source.to_path_buf(),
            request.destination.to_path_buf(),
        )])
        .await;
        match staged {
            Ok(()) => self.record_landed(request).await.map(Landed::Recorded),
            Err(FileOpError::DestinationExists { .. }) => {
                let collision = Collision {
                    series: request.series,
                    season: request.season,
                    episode_numbers: request.episode_numbers,
                    episode_ids: request.episode_ids,
                    source: request.source,
                    destination: request.destination,
                    now: request.now,
                };
                match self.collision(&collision).await? {
                    AtDestination::Settled(outcome) => Ok(Landed::Settled(outcome)),
                    AtDestination::TakeOver => {
                        self.record_landed(request).await.map(Landed::Recorded)
                    }
                }
            }
            Err(err) => Err(ImportError::File(err)),
        }
    }

    async fn record_landed(&self, request: &LandRequest<'_>) -> Result<Recorded, ImportError> {
        let size_bytes = landing::file_size(request.destination).await?;
        let persisted = self.persist_import(request, size_bytes).await?;
        Ok(self.retire_superseded(request, persisted).await)
    }

    async fn land_over(&self, request: &LandRequest<'_>) -> Result<Landed, ImportError> {
        let persisted = landing::land_over(
            self.storage,
            MediaType::Tv,
            request.source,
            request.destination,
            |size_bytes| self.persist_import(request, size_bytes),
        )
        .await?;
        Ok(Landed::Recorded(
            self.retire_superseded(request, persisted).await,
        ))
    }

    // The landed file already took the place of a superseded file at its own
    // name.
    async fn retire_superseded(
        &self,
        request: &LandRequest<'_>,
        persisted: RecordedEpisodeImport,
    ) -> Recorded {
        // A row removed while the upgrade copied (an operator delete keeping the
        // file) leaves its file alone: it is no longer the upgrade's. A file
        // only unlinked still backs another episode and is never deleted.
        for previous in request
            .supersession
            .superseded
            .iter()
            .filter(|previous| Path::new(&previous.path) != request.destination)
        {
            if persisted.removed_superseded_ids.contains(&previous.id) {
                landing::delete_superseded(
                    self.storage,
                    MediaType::Tv,
                    &previous.path,
                    request.destination,
                )
                .await;
            } else {
                tracing::info!(
                    path = %previous.path,
                    "left a superseded episode file on disk: its row was removed while the \
                     upgrade copied",
                );
            }
        }

        let landed_as = if request.is_upgrade() {
            LandedAs::Upgraded {
                previous_quality: request.supersession.previous_quality,
            }
        } else {
            LandedAs::Imported
        };
        Recorded {
            file: persisted.file,
            landed_as,
        }
    }

    async fn persist_import(
        &self,
        request: &LandRequest<'_>,
        size_bytes: u64,
    ) -> Result<RecordedEpisodeImport, ImportError> {
        let settled = request.supersession.settled(request.destination);
        let import = NewEpisodeImport {
            file: NewEpisodeFile {
                path: request.destination.display().to_string(),
                size_bytes,
                quality: request.quality.is_classified().then_some(request.quality),
                parsed: None,
                imported_at: request.now,
                grab_id: request.grab_id,
            },
            episode_ids: request.episode_ids,
            upgraded_episode_ids: &request.supersession.upgraded_episode_ids,
            superseded: &request.supersession.superseded,
            unlinked: &request.supersession.unlinked,
            monitors_landed: request.monitors_landed,
            settled: &settled,
        };
        self.storage
            .episode_files()
            .record_import(&import)
            .await
            .map_err(ImportError::from)
    }

    // A destination is taken over only while no row of any title records it.
    async fn collision(&self, collision: &Collision<'_>) -> Result<AtDestination, ImportError> {
        let destination = collision.destination.display().to_string();
        let record = match self
            .path_record(&destination, collision.episode_ids)
            .await?
        {
            DestinationRecord::Unrecorded
                if landing::recorded_anywhere(self.storage, &destination).await? =>
            {
                DestinationRecord::Others
            }
            record => record,
        };
        Ok(
            match record
                .judge(collision.source, collision.destination)
                .await?
            {
                CollisionVerdict::AlreadyLanded => {
                    AtDestination::Settled(TvImportOutcome::SkippedIdentical { path: destination })
                }
                CollisionVerdict::AdoptInPlace => AtDestination::TakeOver,
                CollisionVerdict::Conflict => {
                    AtDestination::Settled(self.record_conflict(collision).await?)
                }
            },
        )
    }

    async fn path_record(
        &self,
        path: &str,
        episode_ids: &[i64],
    ) -> Result<DestinationRecord, ImportError> {
        let Some(file) = self.storage.episode_files().by_path(path).await? else {
            return Ok(DestinationRecord::Unrecorded);
        };
        let attached = self.storage.episode_files().episode_ids(file.id).await?;
        Ok(if attached.iter().any(|id| episode_ids.contains(id)) {
            DestinationRecord::Ours
        } else {
            DestinationRecord::Others
        })
    }

    // The event goes out only with a row, so a download polled again records and publishes its conflict once.
    async fn record_conflict(
        &self,
        collision: &Collision<'_>,
    ) -> Result<TvImportOutcome, ImportError> {
        let (source_path, destination_path) = (
            collision.source.display().to_string(),
            collision.destination.display().to_string(),
        );
        let episodes = self
            .match_episodes(
                collision.series,
                collision.season,
                collision.episode_numbers,
            )
            .await?;
        let mut recorded = false;
        for episode in &episodes {
            recorded |= self
                .storage
                .episode_history()
                .record_failed_once(
                    episode.id,
                    EpisodeFailure::ImportConflict {
                        source: &source_path,
                        destination: &destination_path,
                    },
                    collision.now,
                )
                .await?;
        }
        if recorded {
            self.events
                .publish(Event::EpisodeImportConflict(EpisodeImportConflict {
                    series_id: collision.series.id,
                    series_title: collision.series.title.clone(),
                    season: collision.season,
                    episodes: collision.episode_numbers.to_vec(),
                    source_path: source_path.clone(),
                    destination_path: destination_path.clone(),
                }))
                .ok();
        }
        Ok(TvImportOutcome::Conflict {
            source: source_path,
            destination: destination_path,
        })
    }

    /// Adopt the importable episode files of `series` below its `folder`, each
    /// by the season and episodes the scan reads for it: recorded where it
    /// lies while its episodes hold no file, else settled against their held
    /// files. One outcome per file, in order; a per-file refusal is an outcome.
    ///
    /// # Errors
    /// A storage, size or file read failure.
    pub async fn adopt_in_place(
        &self,
        series: &Series,
        folder: &Path,
        files: &[PathBuf],
        now: Timestamp,
    ) -> Result<Vec<TvImportOutcome>, ImportError> {
        let profile = reference::quality_profile(self.storage, series.quality_profile_id).await?;
        let mut copies = EpisodeCopies::read(self.storage, series, profile, now).await?;
        let mut outcomes = Vec::with_capacity(files.len());
        let mut landed_in_place = Vec::new();
        for file in files {
            let Some(path) = file.to_str() else {
                outcomes.push(TvImportOutcome::SkippedNonUtf8Path {
                    path: file.to_string_lossy().into_owned(),
                });
                continue;
            };
            let path = path.to_owned();
            let Some(numbers) = episode_below(folder, file) else {
                outcomes.push(TvImportOutcome::NoEpisodeInRelease {
                    release: landing::file_stem_lossy(file),
                });
                continue;
            };
            let season = numbers.season();
            let episodes = match self
                .match_episodes(series, season, numbers.episodes())
                .await
            {
                Ok(episodes) => episodes,
                Err(ImportError::NoEpisodeMatch { tag, .. }) => {
                    outcomes.push(TvImportOutcome::NoEpisodeMatch { tag, source: path });
                    continue;
                }
                Err(err) => return Err(err),
            };
            let episode_ids: Vec<i64> = episodes.iter().map(|episode| episode.id).collect();
            match self.path_record(&path, &episode_ids).await? {
                DestinationRecord::Unrecorded => {}
                DestinationRecord::Ours => {
                    outcomes.push(TvImportOutcome::SkippedIdentical { path });
                    continue;
                }
                DestinationRecord::Others => {
                    outcomes.push(TvImportOutcome::Conflict {
                        source: path.clone(),
                        destination: path,
                    });
                    continue;
                }
            }
            let episode_title = single_episode_title(&episodes);
            let claim = EpisodeClaim {
                file,
                season,
                numbers: numbers.episodes(),
                episode_ids: &episode_ids,
                episode_title: episode_title.as_deref(),
            };
            if let Some(settled) = copies.settle(&claim).await? {
                outcomes.push(settled);
                continue;
            }
            let size_bytes = landing::file_size(file).await?;
            let stored = self
                .persist_import(
                    &LandRequest {
                        series,
                        season,
                        episode_numbers: numbers.episodes(),
                        episode_ids: &episode_ids,
                        source: file,
                        destination: file,
                        quality: video::adopted_tier(file),
                        supersession: &Supersession::default(),
                        grab_id: None,
                        monitors_landed: true,
                        now,
                    },
                    size_bytes,
                )
                .await?
                .file;
            copies.recorded(file);
            landed_in_place.push((outcomes.len(), numbers, episode_title));
            outcomes.push(TvImportOutcome::Imported {
                file: stored,
                episode_ids,
            });
        }
        if copies.settled_any() {
            follow_into_home(&copies, &mut outcomes, landed_in_place).await?;
        }
        Ok(outcomes)
    }

    async fn refresh_libraries(&self) {
        cider_mediaserver::refresh_all(
            self.notifiers,
            MediaType::Tv,
            self.refresh_timeout,
            REFRESH_SITE,
        )
        .await;
    }

    fn emit_landed(&self, arriving: &Arriving<'_>, recorded: &Recorded) {
        let stored = &recorded.file;
        let file = EpisodeFilePayload::new(stored.path.clone(), stored.size_bytes, stored.quality);
        let event = match &recorded.landed_as {
            LandedAs::Upgraded { previous_quality } => Event::EpisodeUpgraded(EpisodeUpgraded {
                series_id: arriving.series.id,
                series_title: arriving.series.title.clone(),
                season: arriving.season,
                episodes: arriving.episode_numbers.to_vec(),
                file,
                previous_quality: *previous_quality,
            }),
            LandedAs::Imported => Event::EpisodeImported(EpisodeImported {
                series_id: arriving.series.id,
                series_title: arriving.series.title.clone(),
                season: arriving.season,
                episodes: arriving.episode_numbers.to_vec(),
                file,
            }),
        };
        self.events.publish(event).ok();
    }

    async fn file_series(
        &self,
        name: &str,
        stem: &str,
        grab: Option<&SeriesGrab>,
    ) -> Result<Option<Series>, ImportError> {
        match grab {
            Some(grab) if name.is_empty() => self
                .storage
                .series()
                .by_id(grab.series_id)
                .await
                .map_err(ImportError::from),
            _ => {
                self.match_series(name, cider_parser::series_year_of(stem), grab)
                    .await
            }
        }
    }

    // The routing seam: a non-matching download is left for the movie pipeline.
    async fn match_series(
        &self,
        name: &str,
        year: Option<u16>,
        grab: Option<&SeriesGrab>,
    ) -> Result<Option<Series>, ImportError> {
        let mut candidates = self.storage.series().list_monitored().await?;
        if let Some(grab) = grab
            && !candidates.iter().any(|series| series.id == grab.series_id)
            && let Some(targeted) = self.storage.series().by_id(grab.series_id).await?
        {
            candidates.push(targeted);
        }
        Ok(series_named_by(&candidates, name, year))
    }

    async fn match_episodes(
        &self,
        series: &Series,
        season: u16,
        episode_numbers: &[u16],
    ) -> Result<Vec<Episode>, ImportError> {
        let Some(season_row) = self
            .storage
            .seasons()
            .by_series_and_number(series.id, season)
            .await?
        else {
            return Err(ImportError::NoEpisodeMatch {
                series_id: series.id,
                tag: cider_core::format_season_episode_tag(season, episode_numbers),
            });
        };
        let mut episodes = Vec::with_capacity(episode_numbers.len());
        for &number in episode_numbers {
            let episode = self
                .storage
                .episodes()
                .by_season_and_number(season_row.id, number)
                .await?
                .ok_or_else(|| ImportError::NoEpisodeMatch {
                    series_id: series.id,
                    tag: cider_core::format_season_episode_tag(season, episode_numbers),
                })?;
            episodes.push(episode);
        }
        Ok(episodes)
    }
}

struct LandRequest<'a> {
    series: &'a Series,
    season: u16,
    episode_numbers: &'a [u16],
    episode_ids: &'a [i64],
    source: &'a Path,
    destination: &'a Path,
    quality: QualityTier,
    supersession: &'a Supersession,
    grab_id: Option<i64>,
    // Whether the transaction that records the file also monitors each episode it backs, the season holding it, and that season's episodes airing after `now`.
    monitors_landed: bool,
    now: Timestamp,
}

impl LandRequest<'_> {
    fn is_upgrade(&self) -> bool {
        !self.supersession.upgraded_episode_ids.is_empty()
    }
}

struct Collision<'a> {
    series: &'a Series,
    season: u16,
    episode_numbers: &'a [u16],
    episode_ids: &'a [i64],
    source: &'a Path,
    destination: &'a Path,
    now: Timestamp,
}

#[derive(Clone, Copy)]
struct Arriving<'a> {
    series: &'a Series,
    season: u16,
    episode_numbers: &'a [u16],
    episode_ids: &'a [i64],
    source: &'a Path,
    quality: QualityTier,
    scheme: &'a Path,
    grab: Option<&'a SeriesGrab>,
    now: Timestamp,
}

impl<'a> Arriving<'a> {
    const fn collision(self, destination: &'a Path) -> Collision<'a> {
        Collision {
            series: self.series,
            season: self.season,
            episode_numbers: self.episode_numbers,
            episode_ids: self.episode_ids,
            source: self.source,
            destination,
            now: self.now,
        }
    }

    const fn request(
        self,
        destination: &'a Path,
        supersession: &'a Supersession,
    ) -> LandRequest<'a> {
        LandRequest {
            series: self.series,
            season: self.season,
            episode_numbers: self.episode_numbers,
            episode_ids: self.episode_ids,
            source: self.source,
            destination,
            quality: self.quality,
            supersession,
            grab_id: match self.grab {
                Some(grab) => Some(grab.grab_id),
                None => None,
            },
            monitors_landed: false,
            now: self.now,
        }
    }
}

enum Landed {
    Settled(TvImportOutcome),
    Recorded(Recorded),
}

struct Recorded {
    file: EpisodeFile,
    landed_as: LandedAs,
}

enum LandedAs {
    // `previous_quality` is the best tier among the replaced files.
    Upgraded {
        previous_quality: Option<QualityTier>,
    },
    Imported,
}

enum AtDestination {
    Settled(TvImportOutcome),
    // An unrecorded file of the source's bytes holds the destination: the one
    // an earlier pass placed and never recorded.
    TakeOver,
}

// Who chose the copy a file is of, and how: what it may replace follows.
#[derive(Clone, Copy)]
enum Chosen {
    BySearch,
    // The operator picked a release that names this episode or these ones.
    PickedAlone,
    // The operator picked a season's release or one spanning several.
    PickedInPack,
}

// The files the landing's episodes hold outside any extras folder, read on the
// adoption turn, each with every episode it backs.
struct Arrival {
    quality: QualityTier,
    profile: QualityProfile,
    held: Vec<HeldEpisodeFile>,
    episodes: BTreeSet<i64>,
    chosen: Chosen,
}

enum Weighed {
    Lands(Supersession),
    // `beside_held` replaces nothing.
    Refused {
        refusal: landing::RejectImport,
        beside_held: Supersession,
    },
}

impl Arrival {
    fn weigh(self) -> Weighed {
        let gate =
            landing::upgrade_decision(self.quality, video::held_tiers(&self.held), &self.profile);
        let is_upgrade = gate.is_none();
        let refusal = match (self.chosen, gate) {
            (Chosen::BySearch, Some(refusal)) => Some(refusal),
            (Chosen::PickedInPack, Some(_gate)) => self.better_file_of_every_episode(),
            (Chosen::PickedAlone, _) | (Chosen::BySearch | Chosen::PickedInPack, None) => None,
        };
        match refusal {
            Some(refusal) => Weighed::Refused {
                refusal,
                beside_held: Supersession {
                    beside: self.held.into_iter().map(|held| held.file).collect(),
                    ..Supersession::default()
                },
            },
            None => Weighed::Lands(self.supersession(is_upgrade)),
        }
    }

    // A pack's file brings nothing where every episode it holds keeps a better
    // one.
    fn better_file_of_every_episode(&self) -> Option<landing::RejectImport> {
        let better =
            video::Replacing::no_better_than(self.quality, self.held.clone(), &self.profile).beside;
        self.episodes
            .iter()
            .all(|episode| better.iter().any(|held| held.episodes.contains(episode)))
            .then(|| self.profile.best_held(video::held_tiers(&better)))
            .flatten()
            .map(|existing| landing::RejectImport::NotAnUpgrade {
                candidate: self.quality,
                existing,
            })
    }

    // A replaced file backing only the landing's episodes goes, one also backing
    // another episode only loses its links to them. A picked copy the gate would
    // refuse is no upgrade of what it replaces.
    fn supersession(self, is_upgrade: bool) -> Supersession {
        let replacing = match self.chosen {
            Chosen::BySearch => video::Replacing::of(self.held, &self.profile),
            Chosen::PickedAlone => video::Replacing::all(self.held),
            Chosen::PickedInPack => {
                video::Replacing::no_better_than(self.quality, self.held, &self.profile)
            }
        };
        let (upgraded_episode_ids, previous_quality) = if is_upgrade {
            (
                replacing
                    .ranked(&self.profile)
                    .into_iter()
                    .flat_map(|held| held.episodes.intersection(&self.episodes).copied())
                    .collect(),
                replacing.previous_quality(&self.profile),
            )
        } else {
            (BTreeSet::new(), None)
        };
        let (superseded, unlinked): (Vec<HeldEpisodeFile>, Vec<HeldEpisodeFile>) = replacing
            .replaced
            .into_iter()
            .partition(|held| held.backs_only(&self.episodes));
        Supersession {
            superseded: superseded.into_iter().map(|held| held.file).collect(),
            unlinked: unlinked.into_iter().map(|held| held.file).collect(),
            upgraded_episode_ids,
            previous_quality,
            beside: replacing.beside.into_iter().map(|held| held.file).collect(),
        }
    }
}

// What a landing changes beside its episodes' held files: the replaced files
// backing only its episodes (deleted, row and file, once the new file lands),
// the replaced files also backing another episode (unlinked from its episodes,
// kept), the episodes it upgrades and the best tier it upgrades, and the held
// files it lands beside, which stay.
#[derive(Default)]
struct Supersession {
    superseded: Vec<EpisodeFile>,
    unlinked: Vec<EpisodeFile>,
    upgraded_episode_ids: BTreeSet<i64>,
    previous_quality: Option<QualityTier>,
    beside: Vec<EpisodeFile>,
}

impl Supersession {
    fn takes_the_name_of(&self, destination: &Path) -> bool {
        self.superseded
            .iter()
            .any(|superseded| Path::new(&superseded.path) == destination)
    }

    // An unlinked file is still on disk and keeps its other episodes, so it
    // has no copy_settled event.
    fn settled(&self, destination: &Path) -> Vec<CopySettled> {
        video::landing_events(destination, &self.superseded, &self.beside)
    }
}

async fn follow_into_home(
    copies: &EpisodeCopies<'_>,
    outcomes: &mut [TvImportOutcome],
    landed: Vec<(usize, EpisodeNumbers, Option<String>)>,
) -> Result<(), ImportError> {
    for (index, numbers, episode_title) in landed {
        let TvImportOutcome::Imported { file, episode_ids } = &mut outcomes[index] else {
            unreachable!("invariant: a file recorded where it lies is an import")
        };
        let source = PathBuf::from(&file.path);
        let claim = EpisodeClaim {
            file: &source,
            season: numbers.season(),
            numbers: numbers.episodes(),
            episode_ids,
            episode_title: episode_title.as_deref(),
        };
        *file = copies.follow(file.clone(), &claim).await?;
    }
    Ok(())
}

fn episode_below(folder: &Path, file: &Path) -> Option<EpisodeNumbers> {
    let below = file.strip_prefix(folder).ok()?;
    let segments: Option<Vec<&str>> = folder
        .file_name()
        .into_iter()
        .chain(below.components().map(Component::as_os_str))
        .map(|segment| segment.to_str())
        .collect();
    cider_parser::library_episode(&segments?)
}

// Any, not all: a multi-episode file lands for its one wanted episode, and attaching it to the sibling it also holds records what is on disk.
fn accepts_import(episodes: &[Episode], grab: Option<&SeriesGrab>) -> bool {
    episodes.iter().any(|episode| {
        cider_core::episode_accepts_import(
            episode.monitored,
            grab.is_some_and(|grab| grab.covered_episode_ids.contains(&episode.id)),
        )
    })
}

// The exact year goes first because the identity rule's ±1 tolerance alone would tie a series with a same-titled one a year apart; a tie is refused, never settled by row order.
fn series_named_by(candidates: &[Series], name: &str, year: Option<u16>) -> Option<Series> {
    let named = || {
        candidates
            .iter()
            .filter(|series| cider_core::release_names_the_series(series.titled(), name))
    };
    exactly_one_series(
        named()
            .filter(|series| year.is_none_or(|year| series.titled().is_named_in_year(name, year))),
    )
    .or_else(|| exactly_one_series(named()))
}

fn exactly_one_series<'c>(mut kept: impl Iterator<Item = &'c Series>) -> Option<Series> {
    kept.next().filter(|_only| kept.next().is_none()).cloned()
}

// Sonarr drops the title segment for a range, since the parts have different titles.
fn single_episode_title(episodes: &[Episode]) -> Option<String> {
    match episodes {
        [only] => only.title.clone(),
        _ => None,
    }
}

// A series holding files lands in their folder and its season's folder, so
// an import never splits a title the scan gathered; else the scheme's.
async fn series_destination(
    storage: &Storage,
    series: &Series,
    season: u16,
    scheme: &Path,
) -> Result<PathBuf, ImportError> {
    let roots = storage.root_folders().paths_for(MediaType::Tv).await?;
    let home = video::series_home(storage, series, &roots).await?;
    let destination = match &home {
        Some(home) => {
            let siblings = video::season_files(storage, series.id, season).await?;
            Destination::for_episode(home.clone(), &siblings, scheme)
                .map(|destination| destination.path().to_path_buf())
        }
        None if fs::path_within_limit(scheme) => Ok(scheme.to_path_buf()),
        None => Err(scheme.to_path_buf()),
    };
    destination.map_err(|overlong| landing::too_long(&overlong))
}

// A release naming a season or several is a pack, whatever it holds.
fn names_its_episodes(release_title: &str) -> bool {
    cider_parser::season_span_of(release_title).is_none()
        && cider_parser::episode_name_of(release_title).is_some()
}

// Judged against no episode, a name is the episodes it numbers.
fn numbered_only(name: &EpisodeName) -> EpisodeNumbers {
    name.episodes_in(&std::iter::empty().collect())
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::Path;

    use cider_core::{
        Episode, EpisodeFile, MediaType, ProfileLanguage, QualityProfile, QualityTier, Series,
        SeriesAlias, SeriesStatus, TvdbId,
    };
    use cider_events::{BusConfig, EventBus};
    use cider_storage::test_util::{TestStorage, at, storage};
    use jiff::Timestamp;

    use super::{
        HeldFileKept, LandRequest, Supersession, TvImportOutcome, TvImportPipeline, series_named_by,
    };
    use crate::AdoptionLock;

    // The transaction-scoped writer bypasses `EpisodeHistoryRepo::record`, so it carries that repo's write gate itself — the `error` column exists only on a failure row, and a failure quotes the download client's own words.
    async fn seed_episode(storage: &cider_storage::Storage) -> Episode {
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&cider_storage::NewQualityProfile {
                profile: QualityProfile {
                    name: "HD".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let series = storage
            .series()
            .create(&cider_storage::NewSeries {
                tvdb_id: TvdbId::try_from(81_189_i64).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Show".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2008),
                status: SeriesStatus::Continuing,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&cider_storage::NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        storage
            .episodes()
            .create(&cider_storage::NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number: 1,
                absolute_number: None,
                title: Some("Pilot".to_owned()),
                aired_at: None,
                monitored: true,
            })
            .await
            .expect("episode")
    }

    // An operator delete that keeps the file on disk can retire such a row meanwhile, freeing its id for the next file recorded.
    #[tokio::test]
    async fn an_upgrade_leaves_a_superseded_file_whose_row_was_removed_meanwhile() {
        let TestStorage { storage, dir } = storage().await;
        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let episode = seed_episode(&storage).await;
        let series = storage
            .series()
            .by_id(episode.series_id)
            .await
            .expect("series read")
            .expect("series");
        let folder = dir.path().join("library").join("Show").join("Season 01");
        std::fs::create_dir_all(&folder).expect("season folder");
        let superseded_path = folder.join("Show - S01E01 - 720p.mkv");
        std::fs::write(&superseded_path, b"720p").expect("superseded file");
        let source = dir.path().join("download").join("Show.S01E01.1080p.mkv");
        std::fs::create_dir_all(source.parent().expect("parent")).expect("download dir");
        std::fs::write(&source, b"1080p").expect("source file");
        let destination = folder.join("Show - S01E01 - 1080p.mkv");

        let file = |path: &Path| cider_storage::NewEpisodeFile {
            path: path.display().to_string(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(1),
            grab_id: None,
        };
        let files = storage.episode_files();
        let superseded = files
            .create(&file(&superseded_path))
            .await
            .expect("superseded row");
        assert!(
            files
                .delete_recorded(superseded.id, &superseded.path, None, &[], None)
                .await
                .expect("operator delete"),
            "the operator deletes the superseded row while the upgrade copies",
        );
        let newcomer = files
            .create(&file(&dir.path().join("Other - S02E05.mkv")))
            .await
            .expect("newcomer row");
        assert_eq!(superseded.id, newcomer.id, "the freed id is reused");

        TvImportPipeline::new(&storage, &events, &[], AdoptionLock::default())
            .land_file(&LandRequest {
                series: &series,
                season: 1,
                episode_numbers: &[1],
                episode_ids: &[episode.id],
                source: &source,
                destination: &destination,
                quality: QualityTier::WebDl1080p,
                supersession: &Supersession {
                    superseded: vec![superseded.clone()],
                    unlinked: Vec::new(),
                    upgraded_episode_ids: BTreeSet::from([episode.id]),
                    previous_quality: None,
                    beside: Vec::new(),
                },
                grab_id: None,
                monitors_landed: false,
                now: at(3),
            })
            .await
            .expect("the upgrade lands");

        assert_eq!(
            Some(newcomer.clone()),
            files.by_id(newcomer.id).await.expect("by_id"),
            "the file that took the freed id survives the upgrade",
        );
        assert!(
            superseded_path.exists(),
            "the superseded file the operator kept stays on disk",
        );
        assert!(destination.exists(), "the upgrade landed its file");
        storage.close().await;
    }

    #[test]
    fn a_plex_form_name_matches_its_series_by_title_and_bracketed_year() {
        assert_eq!(
            Some("Some Show".to_owned()),
            matched(
                &[monitored_series("Some Show", Some(2024))],
                "Some Show (2024) S01E01 1080p WEB-DL",
            ),
            "a plex-form name with its bracketed year names the series of that year",
        );
    }

    #[test]
    fn plex_stem_matches_a_monitored_series() {
        assert_eq!(
            Some("House of the Dragon".to_owned()),
            matched(
                &[monitored_series("House of the Dragon", Some(2022))],
                "House of the Dragon - S03E04 - Tumbleton",
            ),
            "a plex-form name with a dash before its marker names the series",
        );
    }

    #[test]
    fn punctuated_library_title_matches_its_scene_named_release() {
        // A scene name never carries a colon while the library row keeps `Star
        // Trek: Strange New Worlds`; refusing it would retire the download as
        // unusable and blocklist the release the search grabbed.
        assert_eq!(
            Some("Star Trek: Strange New Worlds".to_owned()),
            matched(
                &[monitored_series(
                    "Star Trek: Strange New Worlds",
                    Some(2022)
                )],
                "Star.Trek.Strange.New.Worlds.S02E01.1080p.WEB-DL",
            ),
            "the scene name without the colon names the punctuated library title",
        );
    }

    #[test]
    fn comma_and_ampersand_library_title_matches_its_scene_named_release() {
        // A comma is dropped and `&` spells out, so the scene form of `Sex, Love &
        // Goop` is `Sex.Love.and.Goop`.
        assert_eq!(
            Some("Sex, Love & Goop".to_owned()),
            matched(
                &[monitored_series("Sex, Love & Goop", Some(2021))],
                "Sex.Love.and.Goop.S01E01.1080p.WEB-DL",
            ),
            "the scene name spelling out `&` and dropping the comma names the series",
        );
    }

    #[test]
    fn series_titles_colliding_only_under_the_fold_are_refused_not_ordered() {
        // Resolving the tie by candidate order would import episodes into
        // whichever series the library listed first.
        let library = [
            monitored_series("Up", Some(2009)),
            monitored_series("Up!", Some(2009)),
        ];
        assert_eq!(
            None,
            matched(&library, "Up.S01E01.1080p.WEB-DL"),
            "two series folding equal are ambiguous, not a first-row win",
        );
    }

    #[test]
    fn single_monitored_series_does_not_claim_an_unrelated_year_less_release() {
        // `match_series` builds its candidate set from every monitored series
        // with no title narrowing, so the name gate is all that keeps a lone
        // candidate from claiming an unrelated release.
        assert_eq!(
            None,
            matched(
                &[monitored_series("Breaking Bad", Some(2008))],
                "Some.Unrelated.Show.S01E01.1080p.WEB-DL",
            ),
            "an unrelated release must not match the lone monitored series",
        );
    }

    #[test]
    fn the_year_fallback_takes_only_a_series_whose_year_agrees() {
        // A release year one off the first-air year, or against a series with no
        // year on record, still matches; a year decades off names another
        // same-titled series and matches nothing.
        let against = |year, stem| matched(&[monitored_series("Battlestar Galactica", year)], stem);
        assert_eq!(
            [
                Some("Battlestar Galactica".to_owned()),
                Some("Battlestar Galactica".to_owned()),
                None,
            ],
            [
                against(Some(2004), "Battlestar.Galactica.2003.S01E01.720p"),
                against(None, "Battlestar.Galactica.1978.S01E01.720p"),
                against(Some(2004), "Battlestar.Galactica.1978.S01E01.720p"),
            ],
            "a year within one of the first-air year, or against none, matches; one decades off does not",
        );
    }

    #[test]
    fn the_written_year_picks_the_series_of_that_year_among_same_titled_ones() {
        let library = [
            monitored_series("Shogun", Some(1980)),
            monitored_series("Shogun", Some(1981)),
        ];
        assert_eq!(
            [Some(Some(1981)), None],
            [
                "Shogun.1981.S01E01.1080p.WEB-DL",
                "Shogun.S01E01.1080p.WEB-DL",
            ]
            .map(|stem| series_named_by(
                &library,
                &cider_parser::series_name_of(stem),
                cider_parser::series_year_of(stem),
            )
            .map(|series| series.year)),
            "an exact year picks its series; no year leaves the two ambiguous",
        );
    }

    #[test]
    fn a_series_title_owning_a_year_like_word_matches_it() {
        assert_eq!(
            [
                Some("Blade Runner 2099".to_owned()),
                Some("Blade Runner 2099".to_owned()),
                Some("Mystery Science Theater 3000".to_owned()),
                None,
            ],
            [
                (
                    "Blade Runner 2099",
                    "Blade.Runner.2099.S01E01.1080p.WEB.H264-CAKES"
                ),
                (
                    "Blade Runner 2099",
                    "Blade.Runner.2099.2026.S01E01.1080p.WEB.H264-CAKES"
                ),
                (
                    "Mystery Science Theater 3000",
                    "Mystery.Science.Theater.3000.S01E01.480p"
                ),
                (
                    "Blade Runner",
                    "Blade.Runner.2099.S01E01.1080p.WEB.H264-CAKES"
                ),
            ]
            .map(|(title, stem)| matched(&[monitored_series(title, Some(2026))], stem)),
            "the title keeps its own number, and a series without it is not named",
        );
    }

    #[test]
    fn a_name_its_alias_gives_names_the_series_at_the_aliases_year() {
        let library = [aliased_series(
            "Great Greek Myths",
            Some(2015),
            &[("Great Greek Myths The Iliad", Some(2019))],
        )];
        let named = |stem| matched(&library, stem);
        assert_eq!(
            [
                Some("Great Greek Myths".to_owned()),
                Some("Great Greek Myths".to_owned()),
                Some("Great Greek Myths".to_owned()),
                None,
                None,
                None,
                None,
            ],
            [
                named("Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB"),
                named("Great.Greek.Myths.The.Iliad.S02E01.The.Apple.of.Discord.1080p.WEB"),
                named("Great.Greek.Myths.The.Iliad.2020.S02E01.1080p.WEB"),
                named("Great.Greek.Myths.The.Iliad.2016.S02E01.1080p.WEB"),
                named("Great.Greek.Myths.The.Iliad.2022.S02E01.1080p.WEB"),
                named("Great.Greek.Myths.The.Iliad.Extended.2019.S02E01.1080p.WEB"),
                named("Great.Greek.Myths.The.Odyssey.2020.S03E01.1080p.WEB"),
            ],
            "the alias names the series with or without its year and within one of it; \
             another year, more words or another name is another show",
        );
    }

    #[test]
    fn the_written_year_is_judged_against_the_year_of_the_title_naming_the_release() {
        // An alias and a later series titled alike both name the 2018 and 2019
        // releases within a year; the exact year tells which is which.
        let mut library = [
            aliased_series(
                "Great Greek Myths",
                Some(2015),
                &[("Great Greek Myths The Iliad", Some(2019))],
            ),
            monitored_series("Great Greek Myths The Iliad", Some(2018)),
        ];
        library[1].id = 2;
        assert_eq!(
            [Some(1), Some(2), None],
            [
                "Great.Greek.Myths.The.Iliad.2019.S01E01.1080p.WEB",
                "Great.Greek.Myths.The.Iliad.2018.S01E01.1080p.WEB",
                "Great.Greek.Myths.The.Iliad.S01E01.1080p.WEB",
            ]
            .map(|stem| series_named_by(
                &library,
                &cider_parser::series_name_of(stem),
                cider_parser::series_year_of(stem),
            )
            .map(|series| series.id)),
            "2019 is the alias's year, 2018 the other series' first-air year; no year is a tie",
        );
    }

    fn aliased_series(title: &str, year: Option<u16>, aliases: &[(&str, Option<u16>)]) -> Series {
        Series {
            aliases: aliases
                .iter()
                .map(|&(alias, year)| SeriesAlias::new(alias, year).expect("a valid alias"))
                .collect(),
            ..monitored_series(title, year)
        }
    }

    fn matched(library: &[Series], stem: &str) -> Option<String> {
        series_named_by(
            library,
            &cider_parser::series_name_of(stem),
            cider_parser::series_year_of(stem),
        )
        .map(|series| series.title)
    }

    fn monitored_series(title: &str, year: Option<u16>) -> Series {
        Series {
            id: 1,
            tvdb_id: TvdbId::try_from(1_i64).expect("tvdb id"),
            tmdb_id: None,
            imdb_id: None,
            title: title.to_owned(),
            original_title: None,
            original_language: None,
            year,
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: Timestamp::from_second(0).expect("epoch"),
            last_search_at: None,
            aliases: Vec::new(),
        }
    }

    #[test]
    fn an_outcome_names_the_episodes_it_landed_a_file_on() {
        let file = EpisodeFile {
            id: 1,
            path: "/tv/Show/Season 01/Show - S01E01.mkv".to_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(1),
            grab_id: None,
        };
        let path = || "/dl/Show.S01E01.mkv".to_owned();
        let outcomes = [
            TvImportOutcome::Imported {
                file: file.clone(),
                episode_ids: vec![11, 12],
            },
            TvImportOutcome::Upgraded {
                file,
                episode_ids: vec![13],
                previous_quality: None,
            },
            TvImportOutcome::SkippedIdentical { path: path() },
            TvImportOutcome::Conflict {
                source: path(),
                destination: path(),
            },
            TvImportOutcome::NoSeriesMatch { release: path() },
            TvImportOutcome::NoEpisodeInRelease { release: path() },
            TvImportOutcome::NoEpisodeMatch {
                tag: "S01E01".to_owned(),
                source: path(),
            },
            TvImportOutcome::NotWanted {
                series_id: 1,
                tag: "S01E01".to_owned(),
                source: path(),
            },
            TvImportOutcome::NotAnUpgrade {
                source: path(),
                reason: HeldFileKept::CutoffSatisfied {
                    existing: QualityTier::BluRay1080p,
                    cutoff: QualityTier::BluRay1080p,
                },
            },
            TvImportOutcome::SkippedNonUtf8Path { path: path() },
            TvImportOutcome::RemovedAsCopy {
                source: path(),
                kept: path(),
            },
            TvImportOutcome::Unsettled { source: path() },
        ];
        let landed: Vec<&[i64]> = outcomes
            .iter()
            .map(TvImportOutcome::landed_episode_ids)
            .collect();
        let mut expected: Vec<&[i64]> = vec![&[11, 12], &[13]];
        expected.resize(outcomes.len(), &[]);
        assert_eq!(
            expected, landed,
            "an imported or upgraded file names its episodes; every other outcome none",
        );
    }
}
