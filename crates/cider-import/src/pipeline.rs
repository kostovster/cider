//! The download-complete import pipeline.
//!
//! All `std::fs` mutation is delegated to the [`crate::fs`] module; this file
//! performs no `std::fs` writes of its own (it only *reads* directory listings to
//! locate files, which is not a mutation).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use cider_core::{
    GrabTargetKind, MediaType, Movie, MovieFile, QualityProfile, QualityTier, Resolution,
};
use cider_download::DownloadClient;
use cider_events::{
    Event, EventBus, FilePayload, MediaImportConflict, MediaImported, MediaUpgraded,
};
use cider_mediaserver::LibraryNotifier;
use cider_parser::{ParsedRelease, parse, title_of};
use cider_storage::{
    GrabTarget, MovieFailure, MovieTitleKey, NewMovieFile, NewMovieImport, RecordedMovieImport,
    Storage,
};

use crate::AdoptionLock;
use crate::error::ImportError;
use crate::fs::{self, FileOpError};
use crate::landing::{self, AtDestination, Collided, CollisionVerdict, DestinationRecord, Paths};
use crate::length::{self, Ruler};
use crate::naming::destination_path;
use crate::place::{self, Destination, TitleFolder};
use crate::reference;
use crate::settle::fingerprint::Program;
use crate::settle::{self, video};
use crate::weigh::{Arrival, Held, Pick, Supersession, Weighed};

const REFRESH_SITE: &str = "movie_import";

// The size speaks where a file states no length cider reads. The floors are deliberately far below any real encode — 1080p web runs 8-60 MB/min, and the floor is 4 — so the gate fires only on a gross mismatch.
const fn min_bytes_per_minute(resolution: Option<Resolution>) -> Option<u64> {
    const MB: u64 = 1_000_000;
    match resolution {
        Some(Resolution::R2160p) => Some(8 * MB),
        Some(Resolution::R1080p) => Some(4 * MB),
        Some(Resolution::R720p) => Some(2 * MB),
        // Sub-720p and resolution-less names have no floor: SD encodes vary too widely to draw one, and a name stating no resolution makes no claim to check against.
        Some(Resolution::R480p | Resolution::R576p) | None => None,
    }
}

// A season pack can hold dozens; the point is to name the CD1/CD2 shape an operator would otherwise never see, not to mirror the whole directory into a `TEXT` column.
const PASSED_OVER_DETAIL_LIMIT: usize = 8;

// The names come from inside a torrent, so their length is the uploader's choice.
const PASSED_OVER_NAME_MAX_CHARS: usize = 80;

// `monitors_movie` makes the transaction that records the file also monitor the
// movie.
struct Landing<'a> {
    supersession: Supersession<MovieFile>,
    passed_over: &'a [String],
    grab_id: Option<i64>,
    monitors_movie: bool,
}

impl Landing<'_> {
    fn in_place_monitoring() -> Self {
        Self {
            supersession: Supersession::beside(Vec::new()),
            passed_over: &[],
            grab_id: None,
            monitors_movie: true,
        }
    }
}

#[derive(Clone, Copy)]
struct Arriving<'a> {
    movie: &'a Movie,
    source: &'a Path,
    quality: QualityTier,
    scheme: &'a Path,
    passed_over: &'a [String],
    grab_id: Option<i64>,
    now: Timestamp,
}

enum Landed {
    Settled(ImportOutcome),
    Recorded(Recorded),
}

struct Recorded {
    file: MovieFile,
    previous_quality: Option<QualityTier>,
}

// A movie holding files lands in their folder, so an import never splits a
// title the scan gathered.
fn movie_destination(home: Option<TitleFolder>, scheme: &Path) -> Result<PathBuf, ImportError> {
    match home {
        Some(home) => Destination::in_home(home, scheme)
            .map(|destination| destination.path().to_path_buf())
            .map_err(|overlong| landing::too_long(&overlong)),
        None if fs::path_within_limit(scheme) => Ok(scheme.to_path_buf()),
        None => Err(landing::too_long(scheme)),
    }
}

// A multi-part rip (`…CD1.avi` / `…CD2.avi`) imports only its largest file, so without this the operator sees a successful import and half a film, with nothing in the history saying the other half was abandoned.
fn import_detail(destination: &Path, passed_over: &[String]) -> String {
    if passed_over.is_empty() {
        return destination.display().to_string();
    }
    format!(
        "{}; passed over: {}",
        destination.display(),
        passed_over_summary(passed_over)
    )
}

// One rendering so the durable record and the log line agree.
fn passed_over_summary(passed_over: &[String]) -> String {
    let named = passed_over
        .iter()
        .take(PASSED_OVER_DETAIL_LIMIT)
        .map(|name| capped_name(name))
        .collect::<Vec<_>>()
        .join(", ");
    let rest = passed_over.len().saturating_sub(PASSED_OVER_DETAIL_LIMIT);
    if rest == 0 {
        named
    } else {
        format!("{named} (+{rest} more)")
    }
}

fn capped_name(name: &str) -> String {
    if name.chars().count() <= PASSED_OVER_NAME_MAX_CHARS {
        name.to_owned()
    } else {
        name.chars()
            .take(PASSED_OVER_NAME_MAX_CHARS.saturating_sub(1))
            .chain(std::iter::once('…'))
            .collect()
    }
}

// The two numbers a failed runtime-plausibility check is judged on, named so the caller cannot swap them on the way into its error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImplausibleBitrate {
    actual_bytes_per_minute: u64,
    minimum_bytes_per_minute: u64,
}

// A zero or absent runtime and a resolution with no floor both pass — the gate rejects only what it can positively judge implausible.
fn runtime_plausibility(
    size_bytes: u64,
    runtime_minutes: Option<u16>,
    resolution: Option<Resolution>,
) -> Result<(), ImplausibleBitrate> {
    let (Some(runtime), Some(floor)) = (
        runtime_minutes.filter(|minutes| 0 < *minutes),
        min_bytes_per_minute(resolution),
    ) else {
        return Ok(());
    };
    let per_minute = size_bytes / u64::from(runtime);
    if per_minute < floor {
        Err(ImplausibleBitrate {
            actual_bytes_per_minute: per_minute,
            minimum_bytes_per_minute: floor,
        })
    } else {
        Ok(())
    }
}

/// Outcome of importing a single file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportOutcome {
    /// A file landed in the library that is no upgrade: a fresh one, or an
    /// operator's pick the upgrade gate would have refused.
    Imported {
        /// The stored movie-file row.
        file: MovieFile,
    },
    /// A better copy replaced held files of the movie.
    Upgraded {
        /// The stored movie-file row for the new file.
        file: MovieFile,
        /// The best tier, by the profile's order, among the replaced files.
        previous_quality: QualityTier,
    },
    /// The file was already present with identical content (sha-equal); the
    /// re-import was an idempotent no-op.
    SkippedIdentical {
        /// The destination path that already held the same bytes.
        path: String,
    },
    /// The destination held another file — other bytes, or a file recorded for
    /// another movie; nothing was imported. The
    /// import emits a conflict event; the in-place adopt, whose source is its
    /// destination, emits none.
    Conflict {
        /// The source path that could not be imported.
        source: String,
        /// The conflicting destination path.
        destination: String,
    },
    /// The in-place adopt's file held the content of a file the movie keeps,
    /// which ranks equal or better, and was deleted from disk.
    RemovedAsCopy {
        /// The deleted file's path.
        source: String,
        /// Where the file holding its content lies.
        kept: String,
    },
    /// The in-place adopt's file is a copy or another version of a file the
    /// movie holds that could not be settled: nothing was deleted, moved or
    /// recorded.
    Unsettled {
        /// The file's path.
        source: String,
    },
}

impl ImportOutcome {
    /// The movie this outcome landed a file for: an imported or upgraded
    /// file's, `None` for any other outcome.
    #[must_use]
    pub const fn landed_movie_id(&self) -> Option<i64> {
        match self {
            Self::Imported { file } | Self::Upgraded { file, .. } => Some(file.movie_id),
            Self::SkippedIdentical { .. }
            | Self::Conflict { .. }
            | Self::RemovedAsCopy { .. }
            | Self::Unsettled { .. } => None,
        }
    }
}

/// How a download item correlates to a library movie when the pipeline runs.
#[derive(Debug, Clone, Default)]
pub struct MatchHint {
    /// An explicit movie id (e.g. carried from the grab that produced this
    /// download). When set it is tried first, before the title+year fallback.
    pub movie_id: Option<i64>,
    /// The `grab_history` row the download came from, which the file row the
    /// import writes records; `None` for an untargeted download or a manual
    /// import.
    pub grab_id: Option<i64>,
}

/// The import pipeline. Cheap to construct (borrows its collaborators); built per
/// import-loop iteration.
///
/// Media servers are optional: an operator who runs none passes an empty slice
/// and the refresh asks nobody, as it sends nothing to a server with no movies
/// library.
pub struct ImportPipeline<'a> {
    storage: &'a Storage,
    events: &'a EventBus,
    notifiers: &'a [Arc<dyn LibraryNotifier>],
    refresh_timeout: Duration,
    adoptions: AdoptionLock,
    lengths: Option<&'a Program>,
}

impl<'a> ImportPipeline<'a> {
    /// A pipeline over its collaborators that lands each download's file on a
    /// turn of `adoptions`, the library's lock. It reads no file's length
    /// ([`Self::measured_by`]).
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
            lengths: None,
        }
    }

    /// This pipeline reading a file's length through `program`. With none, a
    /// file whose length must be known does not land
    /// ([`ImportError::MeasureLength`]).
    #[must_use]
    pub const fn measured_by(mut self, program: Option<&'a Program>) -> Self {
        self.lengths = program;
        self
    }

    /// This pipeline with each media server's refresh bounded by
    /// `refresh_timeout` in place of the default.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_refresh_timeout(mut self, refresh_timeout: Duration) -> Self {
        self.refresh_timeout = refresh_timeout;
        self
    }

    /// Import the feature file of the finished download `client` lists as
    /// `external_id` into the movie `hint` names, else the one its title does.
    ///
    /// # Errors
    /// Any [`ImportError`] of the download or its file;
    /// [`ImportError::MeasureLength`] decided nothing and may pass.
    pub async fn on_download_complete(
        &self,
        client: &dyn DownloadClient,
        external_id: &str,
        hint: &MatchHint,
        now: Timestamp,
    ) -> Result<Vec<ImportOutcome>, ImportError> {
        let item = landing::locate_item(client, external_id).await?;
        // The claimed movie's own title exempts its words from the companion
        // filter, so a download grabbed for `The Interview` is not walked
        // away to nothing. An untargeted download has no such title and falls
        // back to the per-name title-run scoping.
        let claimed_title = self.claimed_title(hint).await?;
        // Scan THIS torrent's own path, never the shared `save_path` base dir.
        // `save_path` is the download client's base directory under which every
        // torrent from every client is written; walking it would import files
        // belonging to other torrents (e.g. a co-located Sonarr's downloads). An
        // empty/missing `content_path` surfaces as NoMediaFile — never a fallback
        // to `save_path`, which would reintroduce the cross-client hazard.
        let files =
            landing::locate_video_files(&item.content_path, claimed_title.as_deref()).await?;
        let choice = choose_feature_file(files, &item.content_path).await?;
        Ok(vec![
            self.import_file(&choice.feature, hint, &choice.passed_over, now)
                .await?,
        ])
    }

    /// Import a single media file at `source` into the library, matched to a
    /// movie by `hint` then by title+year.
    ///
    /// # Errors
    /// As [`Self::on_download_complete`] for the per-file path.
    pub async fn import_file(
        &self,
        source: &Path,
        hint: &MatchHint,
        passed_over: &[String],
        now: Timestamp,
    ) -> Result<ImportOutcome, ImportError> {
        let stem = landing::file_stem_lossy(source);
        let parsed = parse(&stem);
        let movie = self.match_movie(&stem, &parsed, hint).await?;
        let named = match settle::named_tier(source) {
            unnamed if unnamed.tier == QualityTier::Unknown => self.grabbed_tier(hint).await?,
            named => named,
        };
        let quality = named.tier;
        if let Err(bitrate) = runtime_plausibility(
            landing::file_size(source).await?,
            movie.runtime_minutes,
            named.resolution,
        ) {
            return Err(ImportError::ImplausibleForRuntime {
                path: source.display().to_string(),
                release: movie.title,
                runtime_minutes: movie.runtime_minutes.unwrap_or_default(),
                actual_bytes_per_minute: bitrate.actual_bytes_per_minute,
                minimum_bytes_per_minute: bitrate.minimum_bytes_per_minute,
            });
        }
        let profile = reference::quality_profile(self.storage, movie.quality_profile_id).await?;
        let root = reference::root_path(self.storage, movie.root_folder_id).await?;

        let extension = landing::extension_lossy(source);
        let scheme = destination_path(&root, &movie.title, movie.year, quality, &extension);
        let arriving = Arriving {
            movie: &movie,
            source,
            quality,
            scheme: &scheme,
            passed_over,
            grab_id: hint.grab_id,
            now,
        };
        // The media servers are asked to rescan once the turn is over.
        let landed = {
            let _turn = self.adoptions.turn().await;
            let title = GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie.id,
            };
            reference::require_awaited(self.storage, title, hint.grab_id).await?;
            self.land(&arriving, profile).await?
        };
        Ok(self.announce(&movie, landed).await)
    }

    // The movie's files are read on the turn, so the gate and the replacement
    // see what a settle that held it left. A destination that already exists
    // short-circuits before the upgrade gate: byte-identical content is an
    // idempotent retry skip, different content is a conflict (unless a picked
    // copy replaces that very file), so a re-run of the exact same completed
    // download is a no-op, not a "not-an-upgrade" rejection.
    async fn land(
        &self,
        arriving: &Arriving<'_>,
        profile: QualityProfile,
    ) -> Result<Landed, ImportError> {
        let roots = self
            .storage
            .root_folders()
            .paths_for(MediaType::Movies)
            .await?;
        let held = self.held_files(arriving.movie.id).await?;
        let paths: Vec<&str> = held.iter().map(|file| file.path.as_str()).collect();
        let home = place::home_of(MediaType::Movies, &paths, &roots);
        let destination = movie_destination(home, arriving.scheme)?;
        let paths = Paths {
            source: arriving.source,
            destination: &destination,
        };
        let leaves = BTreeSet::from([arriving.movie.id]);
        let pick = Pick::read(self.storage, arriving.grab_id, leaves.clone()).await?;
        let held: Vec<Held<MovieFile>> = held
            .into_iter()
            .map(|row| Held {
                row,
                leaves: leaves.clone(),
            })
            .collect();
        let unfinished = landing::unfinished(pick.as_ref(), &held, paths).await?;
        let Weighed {
            refusal,
            supersession,
        } = Arrival {
            quality: arriving.quality,
            profile: &profile,
            held,
            leaves,
            pick: pick.as_ref(),
        }
        .weigh();
        let at_destination = landing::at_destination(
            unfinished,
            pick.as_ref(),
            &supersession,
            paths,
            Ruler {
                program: self.lengths,
                runtime: length::stored_runtime(arriving.movie),
            },
            self.collision(arriving.movie, arriving.source, &destination, arriving.now),
        )
        .await?;
        let landing = Landing {
            supersession,
            passed_over: arriving.passed_over,
            grab_id: arriving.grab_id,
            monitors_movie: false,
        };
        match (at_destination, refusal) {
            (AtDestination::Unfinished(recorded), _) => {
                landing::finish(self.storage, MediaType::Movies, paths, recorded)
                    .await
                    .map(|file| {
                        Landed::Recorded(Recorded {
                            file,
                            previous_quality: None,
                        })
                    })
            }
            (AtDestination::ReplacedFile, _) => {
                self.land_over(arriving, &destination, landing).await
            }
            (AtDestination::Collided(Collided::Settled(outcome)), _) => {
                Ok(Landed::Settled(outcome))
            }
            // A file a stopped pass placed that is refused now is recorded
            // beside the held files, replacing none.
            (AtDestination::Collided(Collided::TakeOver), _) => self
                .record_landed(
                    arriving.movie,
                    &destination,
                    arriving.quality,
                    landing,
                    arriving.now,
                )
                .await
                .map(Landed::Recorded),
            (AtDestination::Free, Some(decision)) => Err(decision.into_error(arriving.source)),
            (AtDestination::Free, None) => {
                self.land_file(
                    arriving.movie,
                    arriving.source,
                    &destination,
                    arriving.quality,
                    landing,
                    arriving.now,
                )
                .await
            }
        }
    }

    async fn held_files(&self, movie_id: i64) -> Result<Vec<MovieFile>, ImportError> {
        self.storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .map(|files| {
                files
                    .into_iter()
                    .filter(|held| !video::is_extra(Path::new(&held.path)))
                    .collect()
            })
            .map_err(Into::into)
    }

    async fn announce(&self, movie: &Movie, landed: Landed) -> ImportOutcome {
        match landed {
            Landed::Settled(outcome) => outcome,
            Landed::Recorded(recorded) => {
                self.refresh_libraries().await;
                self.emit_landed(movie, &recorded.file, recorded.previous_quality);
                match recorded.previous_quality {
                    Some(previous_quality) => ImportOutcome::Upgraded {
                        file: recorded.file,
                        previous_quality,
                    },
                    None => ImportOutcome::Imported {
                        file: recorded.file,
                    },
                }
            }
        }
    }

    async fn land_file(
        &self,
        movie: &Movie,
        source: &Path,
        destination: &Path,
        quality: QualityTier,
        landing: Landing<'_>,
        now: Timestamp,
    ) -> Result<Landed, ImportError> {
        let paths = Paths {
            source,
            destination,
        };
        match paths.stage_and_commit().await {
            Ok(()) => self
                .record_landed(movie, destination, quality, landing, now)
                .await
                .map(Landed::Recorded),
            Err(FileOpError::DestinationExists { .. }) => {
                match self.collision(movie, source, destination, now).await? {
                    Collided::Settled(outcome) => Ok(Landed::Settled(outcome)),
                    Collided::TakeOver => self
                        .record_landed(movie, destination, quality, landing, now)
                        .await
                        .map(Landed::Recorded),
                }
            }
            Err(err) => Err(ImportError::File(err)),
        }
    }

    async fn record_landed(
        &self,
        movie: &Movie,
        destination: &Path,
        quality: QualityTier,
        landing: Landing<'_>,
        now: Timestamp,
    ) -> Result<Recorded, ImportError> {
        let size_bytes = landing::file_size(destination).await?;
        let persisted = self
            .persist_import(movie, destination, size_bytes, quality, &landing, now)
            .await?;
        Ok(self.retire_replaced(landing, persisted, destination).await)
    }

    async fn land_over(
        &self,
        arriving: &Arriving<'_>,
        destination: &Path,
        landing: Landing<'_>,
    ) -> Result<Landed, ImportError> {
        let persisted = landing::land_over(
            self.storage,
            MediaType::Movies,
            Paths {
                source: arriving.source,
                destination,
            },
            |size_bytes| {
                self.persist_import(
                    arriving.movie,
                    destination,
                    size_bytes,
                    arriving.quality,
                    &landing,
                    arriving.now,
                )
            },
        )
        .await?;
        Ok(Landed::Recorded(
            self.retire_replaced(landing, persisted, destination).await,
        ))
    }

    async fn retire_replaced(
        &self,
        landing: Landing<'_>,
        persisted: RecordedMovieImport,
        destination: &Path,
    ) -> Recorded {
        // A row removed while the upgrade copied (an operator delete keeping the
        // file) leaves its file alone: it is no longer the upgrade's.
        for previous in landing
            .supersession
            .superseded
            .iter()
            // The landed file already took this one's place on disk.
            .filter(|previous| Path::new(&previous.path) != destination)
        {
            if persisted.removed_replaced_ids.contains(&previous.id) {
                landing::delete_superseded(
                    self.storage,
                    MediaType::Movies,
                    &previous.path,
                    destination,
                )
                .await;
            } else {
                tracing::info!(
                    path = %previous.path,
                    "left a replaced movie file on disk: its row was removed while the \
                     upgrade copied",
                );
            }
        }
        Recorded {
            file: persisted.file,
            previous_quality: landing.supersession.previous_quality,
        }
    }

    // A destination is taken over only while no row of any title records it.
    async fn collision(
        &self,
        movie: &Movie,
        source: &Path,
        destination: &Path,
        now: Timestamp,
    ) -> Result<Collided<ImportOutcome>, ImportError> {
        let path = destination.display().to_string();
        let record = match self.storage.movie_files().by_path(&path).await? {
            Some(file) if file.movie_id == movie.id => DestinationRecord::Ours,
            Some(_) => DestinationRecord::Others,
            None if landing::recorded_anywhere(self.storage, &path).await? => {
                DestinationRecord::Others
            }
            None => DestinationRecord::Unrecorded,
        };
        Ok(match record.judge(source, destination).await? {
            CollisionVerdict::AlreadyLanded => {
                Collided::Settled(ImportOutcome::SkippedIdentical { path })
            }
            CollisionVerdict::AdoptInPlace => Collided::TakeOver,
            CollisionVerdict::Conflict => Collided::Settled(
                self.record_conflict(movie, source, destination, now)
                    .await?,
            ),
        })
    }

    // The event goes out only with the row, so a download polled again records and publishes its conflict once.
    async fn record_conflict(
        &self,
        movie: &Movie,
        source: &Path,
        destination: &Path,
        now: Timestamp,
    ) -> Result<ImportOutcome, ImportError> {
        let source = source.display().to_string();
        let destination = destination.display().to_string();
        let recorded = self
            .storage
            .movie_history()
            .record_failed_once(
                movie.id,
                MovieFailure::ImportConflict {
                    destination: &destination,
                },
                now,
            )
            .await?;
        if recorded {
            self.events
                .publish(Event::MediaImportConflict(MediaImportConflict {
                    movie_id: movie.id,
                    tmdb_id: movie.tmdb_id,
                    title: movie.title.clone(),
                    source_path: source.clone(),
                    destination_path: destination.clone(),
                }))
                .ok();
        }
        Ok(ImportOutcome::Conflict {
            source,
            destination,
        })
    }

    /// Adopt the importable library file `file` for `movie`, recorded where it
    /// lies when the movie holds no file, else settled against its held files
    /// ([`ImportOutcome::RemovedAsCopy`], [`ImportOutcome::Upgraded`],
    /// [`ImportOutcome::Imported`] or [`ImportOutcome::Unsettled`]). A file
    /// already recorded for `movie` is [`ImportOutcome::SkippedIdentical`], one
    /// recorded for another movie an [`ImportOutcome::Conflict`].
    ///
    /// # Errors
    /// [`ImportError::File`] if `file` is not valid UTF-8 (rejected, never
    /// stored); otherwise any [`ImportError`] from the size stat or the persist
    /// transaction.
    pub async fn adopt_in_place(
        &self,
        movie: &Movie,
        file: &Path,
        now: Timestamp,
    ) -> Result<ImportOutcome, ImportError> {
        let Some(path) = file.to_str() else {
            return Err(ImportError::File(FileOpError::Io {
                path: file.to_string_lossy().into_owned(),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "non-UTF-8 path cannot be adopted losslessly",
                ),
            }));
        };
        let path = path.to_owned();
        match self.storage.movie_files().by_path(&path).await? {
            Some(recorded) if recorded.movie_id == movie.id => {
                Ok(ImportOutcome::SkippedIdentical { path })
            }
            Some(_) => Ok(ImportOutcome::Conflict {
                source: path.clone(),
                destination: path,
            }),
            None => self.adopt_unrecorded(movie, file, now).await,
        }
    }

    async fn adopt_unrecorded(
        &self,
        movie: &Movie,
        file: &Path,
        now: Timestamp,
    ) -> Result<ImportOutcome, ImportError> {
        let held = self.held_files(movie.id).await?;
        if !held.is_empty() && !video::is_extra(file) {
            let profile =
                reference::quality_profile(self.storage, movie.quality_profile_id).await?;
            return video::MovieCopies::read(self.storage, movie, profile, held, now)
                .await?
                .settle(file)
                .await;
        }
        let size_bytes = landing::file_size(file).await?;
        let stored = self
            .persist_import(
                movie,
                file,
                size_bytes,
                video::adopted_tier(file),
                &Landing::in_place_monitoring(),
                now,
            )
            .await?
            .file;
        Ok(ImportOutcome::Imported { file: stored })
    }

    async fn persist_import(
        &self,
        movie: &Movie,
        destination: &Path,
        size_bytes: u64,
        quality: QualityTier,
        landing: &Landing<'_>,
        now: Timestamp,
    ) -> Result<RecordedMovieImport, ImportError> {
        let settled = landing.supersession.settled(destination);
        let import = NewMovieImport {
            file: NewMovieFile {
                movie_id: movie.id,
                path: destination.display().to_string(),
                size_bytes,
                quality,
                added_at: now,
                grab_id: landing.grab_id,
            },
            replaced: &landing.supersession.superseded,
            is_upgrade: landing.supersession.previous_quality.is_some(),
            detail: Some(import_detail(destination, landing.passed_over)),
            monitors_movie: landing.monitors_movie,
            settled: &settled,
        };
        self.storage
            .movie_files()
            .record_import(import)
            .await
            .map_err(ImportError::from)
    }

    async fn refresh_libraries(&self) {
        cider_mediaserver::refresh_all(
            self.notifiers,
            MediaType::Movies,
            self.refresh_timeout,
            REFRESH_SITE,
        )
        .await;
    }

    // The import itself is already durable, so a drop is logged by the bus and never fails the import.
    fn emit_landed(
        &self,
        movie: &Movie,
        stored: &MovieFile,
        previous_quality: Option<QualityTier>,
    ) {
        let file = FilePayload::new(stored.path.clone(), stored.size_bytes, stored.quality);
        let event = match previous_quality {
            Some(previous_quality) => Event::MediaUpgraded(MediaUpgraded {
                movie_id: movie.id,
                tmdb_id: movie.tmdb_id,
                title: movie.title.clone(),
                year: movie.year,
                file,
                previous_quality,
            }),
            None => Event::MediaImported(MediaImported {
                movie_id: movie.id,
                tmdb_id: movie.tmdb_id,
                title: movie.title.clone(),
                year: movie.year,
                file,
            }),
        };
        self.events.publish(event).ok();
    }

    // A pinned id that resolves no row answers `None` rather than erroring, so this pre-walk lookup never changes which failure the caller sees.
    async fn claimed_title(&self, hint: &MatchHint) -> Result<Option<String>, ImportError> {
        match hint.movie_id {
            Some(id) => Ok(self
                .storage
                .movies()
                .by_id(id)
                .await?
                .map(|tracked| tracked.movie.title)),
            None => Ok(None),
        }
    }

    // The tier the search judged the grab's release by, with the resolution
    // the runtime floor holds it to, for a file whose name and folder name
    // none, so the import weighs the copy the search took.
    async fn grabbed_tier(&self, hint: &MatchHint) -> Result<settle::NamedTier, ImportError> {
        match hint.grab_id {
            Some(id) => Ok(self
                .storage
                .grab_history()
                .by_id(id)
                .await?
                .map_or(settle::NamedTier::UNKNOWN, |grab| {
                    settle::titled_tier(&grab.title)
                })),
            None => Ok(settle::NamedTier::UNKNOWN),
        }
    }

    async fn match_movie(
        &self,
        stem: &str,
        parsed: &ParsedRelease,
        hint: &MatchHint,
    ) -> Result<Movie, ImportError> {
        if let Some(id) = hint.movie_id {
            return self
                .storage
                .movies()
                .by_id(id)
                .await?
                .map(|tracked| tracked.movie)
                .ok_or(ImportError::MovieNotFound { id });
        }
        let title = title_of(stem, parsed);
        let candidates = self
            .storage
            .movies()
            .title_keys(&year_filter(parsed.year))
            .await?;
        let matched = best_title_year_match(candidates, &title, parsed.year)
            .ok_or(ImportError::NoMovieMatch { release: title })?;
        self.storage
            .movies()
            .by_id(matched.id)
            .await?
            .map(|tracked| tracked.movie)
            .ok_or(ImportError::MovieNotFound { id: matched.id })
    }
}

#[derive(Debug)]
struct FeatureChoice {
    feature: PathBuf,
    passed_over: Vec<String>,
}

// The feature is the largest file: extras, trailers and behind-the-scenes reels are shorter at any comparable bitrate.
async fn choose_feature_file(
    files: Vec<PathBuf>,
    scanned: &Path,
) -> Result<FeatureChoice, ImportError> {
    let mut best: Option<(u64, PathBuf)> = None;
    let mut passed_over: Vec<String> = Vec::new();
    for path in files {
        let size = landing::file_size(&path).await?;
        match best.take() {
            Some((largest, previous)) if size <= largest => {
                passed_over.push(file_name_lossy(&path));
                best = Some((largest, previous));
            }
            Some((_, previous)) => {
                passed_over.push(file_name_lossy(&previous));
                best = Some((size, path));
            }
            None => best = Some((size, path)),
        }
    }
    let (size_bytes, feature) = best.ok_or_else(|| ImportError::NoMediaFile {
        save_path: scanned.display().to_string(),
    })?;
    tracing::info!(
        feature = %feature.display(),
        size_bytes,
        skipped = passed_over.len(),
        // The same bounded rendering the history row persists: these names come
        // from inside a torrent, so an unbounded join is the uploader's line
        // length, not cider's.
        passed_over = %passed_over_summary(&passed_over),
        "chose the feature file for the completed movie download"
    );
    Ok(FeatureChoice {
        feature,
        passed_over,
    })
}

fn file_name_lossy(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// **The narrow must never key on the title** — no in-memory rule can recover a row the query never returned.
fn year_filter(year: Option<u16>) -> cider_storage::MovieFilter {
    cider_storage::MovieFilter {
        year_min: year.map(i64::from),
        year_max: year.map(i64::from),
        ..cider_storage::MovieFilter::default()
    }
}

// A candidate beside its folded title tokens, so the priority ladder folds each library title exactly once.
struct FoldedCandidate {
    tokens: Vec<String>,
    movie: MovieTitleKey,
}

// **Ambiguity is refused on every rule**, never resolved by row order: two rows tying on the same rule return `None` and the download is left unmatched.
fn best_title_year_match(
    candidates: Vec<MovieTitleKey>,
    title: &str,
    year: Option<u16>,
) -> Option<MovieTitleKey> {
    let release = title_tokens(title);
    // A release whose title folds to nothing matches nothing: it carries no evidence, and every rule would degenerate into "claim whatever is there".
    if release.is_empty() {
        return None;
    }
    let folded: Vec<FoldedCandidate> = candidates
        .into_iter()
        .map(|movie| FoldedCandidate {
            tokens: title_tokens(&movie.title),
            movie,
        })
        .collect();
    exactly_one(folded.iter().filter(|candidate| {
        candidate.tokens == release && (year.is_none() || candidate.movie.year == year)
    }))
    .or_else(|| {
        year.map_or_else(
            || sole_containing(&folded, &release),
            |year| most_specific_contained(&folded, &release, year),
        )
    })
}

fn sole_containing(folded: &[FoldedCandidate], release: &[String]) -> Option<MovieTitleKey> {
    exactly_one(
        folded
            .iter()
            .filter(|candidate| tokens_contain(&candidate.tokens, release)),
    )
}

fn most_specific_contained(
    folded: &[FoldedCandidate],
    release: &[String],
    year: u16,
) -> Option<MovieTitleKey> {
    let contained: Vec<&FoldedCandidate> = folded
        .iter()
        .filter(|candidate| {
            candidate.movie.year == Some(year) && tokens_contain(release, &candidate.tokens)
        })
        .collect();
    let longest = contained
        .iter()
        .map(|candidate| candidate.tokens.len())
        .max()?;
    exactly_one(
        contained
            .into_iter()
            .filter(|candidate| candidate.tokens.len() == longest),
    )
}

fn exactly_one<'c>(mut kept: impl Iterator<Item = &'c FoldedCandidate>) -> Option<MovieTitleKey> {
    kept.next()
        .filter(|_only| kept.next().is_none())
        .map(|candidate| candidate.movie.clone())
}

// Both sides are folded through `cider_core::clean_title` first — the same fold the search side builds its indexer query with.
fn title_tokens(title: &str) -> Vec<String> {
    cider_core::clean_title(title)
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect()
}

// An empty needle never matches — which is also what keeps the zero-width `windows(0)` panic unreachable.
fn tokens_contain(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[cfg(test)]
mod test;

// Both tests are `#[ignore]`d, so `cargo test --workspace --all-targets` never schedules them. They still run, on every push, in their own serialized invocation: `cargo xtask test:serial`.
// That default run is exactly the environment they cannot survive honestly: an oversubscribed 5 ms ticker can be denied the executor even when the code is correct.
#[cfg(test)]
mod starvation_test;
