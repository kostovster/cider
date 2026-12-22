//! The download-complete import pipeline.
//!
//! All `std::fs` mutation is delegated to the [`crate::fs`] module; this file
//! performs no `std::fs` writes of its own (it only *reads* directory listings to
//! locate files, which is not a mutation).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use cider_core::{MediaType, Movie, MovieFile, QualityProfile, QualityTier, Resolution};
use cider_download::DownloadClient;
use cider_events::{
    Event, EventBus, FilePayload, MediaImportConflict, MediaImported, MediaUpgraded,
};
use cider_mediaserver::LibraryNotifier;
use cider_parser::{ParsedRelease, parse, title_of};
use cider_storage::{
    CopySettled, MovieFailure, MovieTitleKey, NewMovieFile, NewMovieImport, RecordedMovieImport,
    Storage,
};

use crate::AdoptionLock;
use crate::error::ImportError;
use crate::fs::{self, FileOpError};
use crate::landing::{self, CollisionVerdict, DestinationRecord};
use crate::naming::destination_path;
use crate::place::{self, Destination, TitleFolder};
use crate::reference;
use crate::settle::{self, video};

const REFRESH_SITE: &str = "movie_import";

// cider ships no video prober, so duration is unavailable and size stands in for it. The floors are deliberately far below any real encode — 1080p web runs 8-60 MB/min, and the floor is 4 — so the gate fires only on a gross mismatch.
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

// `replaced` are the held files the landing replaces and `beside` the held files
// it is kept with; `previous_quality` is the best tier it upgrades, `None` for a
// landing that is no upgrade.
// `monitors_movie` makes the transaction that records the file also monitor the
// movie.
struct Landing<'a> {
    replaced: Vec<MovieFile>,
    previous_quality: Option<QualityTier>,
    beside: Vec<MovieFile>,
    passed_over: &'a [String],
    grab_id: Option<i64>,
    monitors_movie: bool,
}

impl<'a> Landing<'a> {
    const fn alone(passed_over: &'a [String], grab_id: Option<i64>) -> Self {
        Self {
            replaced: Vec::new(),
            previous_quality: None,
            beside: Vec::new(),
            passed_over,
            grab_id,
            monitors_movie: false,
        }
    }

    const fn in_place_monitoring() -> Self {
        Self {
            replaced: Vec::new(),
            previous_quality: None,
            beside: Vec::new(),
            passed_over: &[],
            grab_id: None,
            monitors_movie: true,
        }
    }

    fn settled(&self, destination: &Path) -> Vec<CopySettled> {
        video::landing_events(destination, &self.replaced, &self.beside)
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

// The movie's files outside any extras folder and whether the operator picked
// this copy, read on the adoption turn.
struct Arrival {
    quality: QualityTier,
    profile: QualityProfile,
    held: Vec<MovieFile>,
    is_picked: bool,
}

impl Arrival {
    fn gate(&self) -> Option<landing::RejectImport> {
        landing::upgrade_decision(self.quality, video::held_tiers(&self.held), &self.profile)
    }

    // The gate is for the copies cider chose; a picked one always lands.
    fn refusal(&self) -> Option<landing::RejectImport> {
        if self.is_picked { None } else { self.gate() }
    }

    fn takes_a_held_files_name(&self, destination: &Path) -> bool {
        self.is_picked
            && self
                .held
                .iter()
                .any(|held| Path::new(&held.path) == destination)
    }

    fn beside_held(self, passed_over: &[String], grab_id: Option<i64>) -> Landing<'_> {
        Landing {
            beside: self.held,
            ..Landing::alone(passed_over, grab_id)
        }
    }

    // A picked copy replaces every held file, and is an upgrade only when the
    // gate would have admitted it.
    fn replacing(self, passed_over: &[String], grab_id: Option<i64>) -> Landing<'_> {
        let is_upgrade = self.gate().is_none();
        let replacing = if self.is_picked {
            video::Replacing::all(self.held)
        } else {
            video::Replacing::of(self.held, &self.profile)
        };
        Landing {
            previous_quality: is_upgrade
                .then(|| replacing.previous_quality(&self.profile))
                .flatten(),
            replaced: replacing.replaced,
            beside: replacing.beside,
            ..Landing::alone(passed_over, grab_id)
        }
    }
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

enum AtDestination {
    Settled(ImportOutcome),
    // An unrecorded file of the source's bytes holds the destination: the one
    // an earlier pass placed and never recorded.
    TakeOver,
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
}

impl<'a> ImportPipeline<'a> {
    /// A pipeline over its collaborators that lands each download's file on a
    /// turn of `adoptions`, the library's lock.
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

    /// Handle the finished download `client` lists as `external_id`.
    ///
    /// Locates the queue item, walks its media files, picks the one feature
    /// file, and imports it against the movie matched by `hint` (then by
    /// title+year). Returns that single outcome.
    ///
    /// # Errors
    /// - [`ImportError::DownloadItemNotFound`] when no queue item has the id.
    /// - [`ImportError::NoMediaFile`] when the item holds no importable video.
    /// - [`ImportError::NoMovieMatch`] when a file matches no tracked movie.
    /// - any [`ImportError`] from a per-file import step.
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
        let arrival = Arrival {
            quality: arriving.quality,
            profile,
            held,
            is_picked: landing::picked_grab(self.storage, arriving.grab_id)
                .await?
                .is_some(),
        };
        let exists = fs::exists(&destination).await?;
        if exists
            && arrival.takes_a_held_files_name(&destination)
            && DestinationRecord::Ours
                .judge(arriving.source, &destination)
                .await?
                == CollisionVerdict::Conflict
        {
            let landing = arrival.replacing(arriving.passed_over, arriving.grab_id);
            return self.land_over(arriving, &destination, landing).await;
        }
        let at_destination = if exists {
            Some(
                self.collision(arriving.movie, arriving.source, &destination, arriving.now)
                    .await?,
            )
        } else {
            None
        };
        match (at_destination, arrival.refusal()) {
            (Some(AtDestination::Settled(outcome)), _) => Ok(Landed::Settled(outcome)),
            (Some(AtDestination::TakeOver), refusal) => {
                // A file a stopped pass placed that the gate now refuses is
                // recorded beside the held files, replacing none.
                let landing = match refusal {
                    Some(_refusal) => arrival.beside_held(arriving.passed_over, arriving.grab_id),
                    None => arrival.replacing(arriving.passed_over, arriving.grab_id),
                };
                self.record_landed(
                    arriving.movie,
                    &destination,
                    arriving.quality,
                    landing,
                    arriving.now,
                )
                .await
                .map(Landed::Recorded)
            }
            (None, Some(decision)) => Err(decision.into_error(arriving.source)),
            (None, None) => {
                let landing = arrival.replacing(arriving.passed_over, arriving.grab_id);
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
        match fs::stage_and_commit(vec![(source.to_path_buf(), destination.to_path_buf())]).await {
            Ok(()) => self
                .record_landed(movie, destination, quality, landing, now)
                .await
                .map(Landed::Recorded),
            Err(FileOpError::DestinationExists { .. }) => {
                match self.collision(movie, source, destination, now).await? {
                    AtDestination::Settled(outcome) => Ok(Landed::Settled(outcome)),
                    AtDestination::TakeOver => self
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
            arriving.source,
            destination,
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

    // The landed file already took the place of a replaced file at its own name.
    async fn retire_replaced(
        &self,
        landing: Landing<'_>,
        persisted: RecordedMovieImport,
        destination: &Path,
    ) -> Recorded {
        // A row removed while the upgrade copied (an operator delete keeping the
        // file) leaves its file alone: it is no longer the upgrade's.
        for previous in landing
            .replaced
            .iter()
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
            previous_quality: landing.previous_quality,
        }
    }

    // A destination is taken over only while no row of any title records it.
    async fn collision(
        &self,
        movie: &Movie,
        source: &Path,
        destination: &Path,
        now: Timestamp,
    ) -> Result<AtDestination, ImportError> {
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
                AtDestination::Settled(ImportOutcome::SkippedIdentical { path })
            }
            CollisionVerdict::AdoptInPlace => AtDestination::TakeOver,
            CollisionVerdict::Conflict => AtDestination::Settled(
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
        let settled = landing.settled(destination);
        let import = NewMovieImport {
            file: NewMovieFile {
                movie_id: movie.id,
                path: destination.display().to_string(),
                size_bytes,
                quality,
                added_at: now,
                grab_id: landing.grab_id,
            },
            replaced: &landing.replaced,
            is_upgrade: landing.previous_quality.is_some(),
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::Path;

    use cider_core::{
        MediaType, MovieFile, ProfileLanguage, QualityProfile, QualityTier, Resolution,
    };
    use cider_events::{BusConfig, EventBus};
    use cider_storage::NewMovieHistory;
    use cider_storage::test_util::{TestStorage, at, storage};

    use super::{
        ImplausibleBitrate, ImportOutcome, ImportPipeline, Landing, MovieTitleKey, NewMovieFile,
        best_title_year_match, choose_feature_file, import_detail, min_bytes_per_minute,
        runtime_plausibility, year_filter,
    };
    use crate::AdoptionLock;

    use crate::fs::is_same_file;

    #[test]
    fn an_outcome_names_the_movie_it_landed_a_file_for() {
        let file = MovieFile {
            id: 1,
            movie_id: 7,
            path: "/movies/Heat (1995)/Heat (1995).mkv".to_owned(),
            size_bytes: 1,
            quality: QualityTier::BluRay1080p,
            added_at: at(1),
            grab_id: None,
        };
        let path = || "/dl/Heat.1995.1080p.mkv".to_owned();
        let outcomes = [
            ImportOutcome::Imported { file: file.clone() },
            ImportOutcome::Upgraded {
                file,
                previous_quality: QualityTier::WebDl720p,
            },
            ImportOutcome::SkippedIdentical { path: path() },
            ImportOutcome::Conflict {
                source: path(),
                destination: path(),
            },
            ImportOutcome::RemovedAsCopy {
                source: path(),
                kept: path(),
            },
            ImportOutcome::Unsettled { source: path() },
        ];
        assert_eq!(
            vec![Some(7), Some(7), None, None, None, None],
            outcomes
                .iter()
                .map(ImportOutcome::landed_movie_id)
                .collect::<Vec<_>>(),
            "an imported or upgraded file names its movie; every other outcome none",
        );
    }

    #[test]
    fn a_short_file_claiming_1080p_fails_the_runtime_plausibility_gate() {
        // The incident file: 418 MB standing in for a 173-minute film.
        let actual = runtime_plausibility(418_000_000, Some(173), Some(Resolution::R1080p));
        assert_eq!(
            Err(ImplausibleBitrate {
                actual_bytes_per_minute: 2_416_184,
                minimum_bytes_per_minute: 4_000_000,
            }),
            actual
        );
    }

    #[test]
    fn every_resolution_rung_reports_its_own_floor() {
        // The 2160p and 720p arms had no direct coverage, so a wrong floor on
        // either would only surface as a rejected (or admitted) real import.
        assert_eq!(
            Some(8_000_000),
            min_bytes_per_minute(Some(Resolution::R2160p))
        );
        assert_eq!(
            Some(4_000_000),
            min_bytes_per_minute(Some(Resolution::R1080p))
        );
        assert_eq!(
            Some(2_000_000),
            min_bytes_per_minute(Some(Resolution::R720p))
        );
        assert_eq!(None, min_bytes_per_minute(Some(Resolution::R576p)));
        assert_eq!(None, min_bytes_per_minute(Some(Resolution::R480p)));
        assert_eq!(None, min_bytes_per_minute(None));
    }

    #[test]
    fn the_2160p_and_720p_rungs_gate_on_their_own_floors() {
        // A 100-minute 2160p claim at 5 MB/min: implausible for UHD, and well
        // clear of the 720p floor the same file would be judged by.
        assert_eq!(
            Err(ImplausibleBitrate {
                actual_bytes_per_minute: 5_000_000,
                minimum_bytes_per_minute: 8_000_000,
            }),
            runtime_plausibility(500_000_000, Some(100), Some(Resolution::R2160p))
        );
        assert_eq!(
            Ok(()),
            runtime_plausibility(500_000_000, Some(100), Some(Resolution::R720p))
        );
        // A 100-minute 720p claim at 1 MB/min is below even the lowest floor.
        assert_eq!(
            Err(ImplausibleBitrate {
                actual_bytes_per_minute: 1_000_000,
                minimum_bytes_per_minute: 2_000_000,
            }),
            runtime_plausibility(100_000_000, Some(100), Some(Resolution::R720p))
        );
    }

    #[test]
    fn a_real_feature_clears_the_runtime_plausibility_gate() {
        // A 173-minute 1080p feature at a modest 12 MB/min.
        assert_eq!(
            Ok(()),
            runtime_plausibility(2_076_000_000, Some(173), Some(Resolution::R1080p))
        );
    }

    #[test]
    fn the_runtime_gate_passes_what_it_cannot_judge() {
        assert_eq!(
            Ok(()),
            runtime_plausibility(1, None, Some(Resolution::R1080p))
        );
        assert_eq!(
            Ok(()),
            runtime_plausibility(1, Some(0), Some(Resolution::R1080p))
        );
        assert_eq!(Ok(()), runtime_plausibility(1, Some(173), None));
        assert_eq!(
            Ok(()),
            runtime_plausibility(1, Some(173), Some(Resolution::R480p))
        );
    }

    #[tokio::test]
    async fn the_feature_is_the_largest_file_not_the_alphabetically_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let extra = dir.path().join("A.Bonus.mkv");
        let feature = dir.path().join("Z.Feature.mkv");
        std::fs::write(&extra, vec![0_u8; 1_024]).expect("write extra");
        std::fs::write(&feature, vec![0_u8; 8_192]).expect("write feature");

        let chosen = choose_feature_file(vec![extra, feature.clone()], dir.path())
            .await
            .expect("a feature is chosen");
        assert_eq!(feature, chosen.feature);
        assert_eq!(vec!["A.Bonus.mkv".to_owned()], chosen.passed_over);
    }

    #[tokio::test]
    async fn the_passed_over_parts_reach_the_import_history_detail() {
        // A multi-part rip imports one half and abandons the other; without the
        // names in the history the operator sees a clean import and half a film.
        let dir = tempfile::tempdir().expect("tempdir");
        let cd1 = dir.path().join("Film.CD1.avi");
        let cd2 = dir.path().join("Film.CD2.avi");
        std::fs::write(&cd1, vec![0_u8; 2_048]).expect("write cd1");
        std::fs::write(&cd2, vec![0_u8; 1_024]).expect("write cd2");

        let chosen = choose_feature_file(vec![cd1.clone(), cd2], dir.path())
            .await
            .expect("a feature is chosen");
        let detail = import_detail(std::path::Path::new("/lib/Film.avi"), &chosen.passed_over);
        assert_eq!("/lib/Film.avi; passed over: Film.CD2.avi", detail);
    }

    #[test]
    fn a_passed_over_name_is_capped() {
        // The names come from inside a torrent, so their length is the
        // uploader's choice, not cider's.
        let long = format!("{}.mkv", "x".repeat(400));
        let detail = import_detail(std::path::Path::new("/lib/Film.mkv"), &[long]);
        assert!(detail.contains('…'), "truncation is visible: {detail}");
        assert!(detail.chars().count() < 200, "the row stays bounded");
    }

    #[test]
    fn a_long_passed_over_list_is_summarised() {
        let names: Vec<String> = (0..11).map(|n| format!("part{n}.mkv")).collect();
        let detail = import_detail(std::path::Path::new("/lib/Film.mkv"), &names);
        assert!(
            detail.ends_with("(+3 more)"),
            "expected a bounded summary, got {detail}"
        );
    }

    #[tokio::test]
    async fn an_empty_download_reports_no_media_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = choose_feature_file(Vec::new(), dir.path())
            .await
            .expect_err("an empty download has no feature");
        assert!(matches!(err, super::ImportError::NoMediaFile { .. }));
    }

    fn profile(upgrade_allowed: bool) -> QualityProfile {
        QualityProfile {
            name: "HD".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([
                QualityTier::WebDl1080p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl720p,
            ]),
            preferred_order: vec![
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
            ],
            upgrade_allowed,
            cutoff: QualityTier::BluRay1080p,
            language: ProfileLanguage::Any,
        }
    }

    fn movie(id: i64, title: &str, year: Option<u16>) -> MovieTitleKey {
        MovieTitleKey {
            id,
            title: title.to_owned(),
            year,
        }
    }

    // A scene release names extra words after the library title, so the parsed release title is a SUPERSET of the library title.
    #[test]
    fn library_title_contained_in_release_title_with_matching_year_matches() {
        let library = vec![movie(23, "Nosferatu", Some(1922))];
        let matched = best_title_year_match(library, "Nosferatu A Symphony of Horror", Some(1922))
            .expect("the contained library title matches");
        assert_eq!(23, matched.id);
    }

    #[test]
    fn contained_match_requires_the_year_to_agree() {
        let library = vec![movie(23, "Nosferatu", Some(1922))];
        assert!(
            best_title_year_match(library, "Nosferatu the Vampyre", Some(1979)).is_none(),
            "a different year must not match on the title prefix",
        );
    }

    #[test]
    fn contained_match_is_whole_word_and_prefers_the_longest_title() {
        // "Up" (2009) must not match the release "Wake Up Dead Man 2009" — well,
        // it WOULD as a word run, so the guard here is the longest-title pick:
        // both "Up" and "Wake Up Dead Man" are contained, the specific one wins.
        let library = vec![
            movie(1, "Up", Some(2009)),
            movie(2, "Wake Up Dead Man", Some(2009)),
        ];
        let matched =
            best_title_year_match(library, "Wake Up Dead Man", Some(2009)).expect("match");
        assert_eq!(2, matched.id, "the most specific contained title wins");

        // A one-word library title is not matched inside a longer word.
        let library = vec![movie(3, "Her", Some(2013))];
        assert!(
            best_title_year_match(library, "Gather 2013", Some(2013)).is_none(),
            "'Her' must not match inside the word 'Gather'",
        );
    }

    #[test]
    fn punctuated_library_title_is_contained_in_a_scene_release_title() {
        let library = vec![movie(1, "Dune: Part Three", Some(2026))];
        let matched = best_title_year_match(library, "Dune Part Three Extended Cut", Some(2026))
            .expect("the punctuated library title matches its scene release");
        assert_eq!(1, matched.id);
    }

    // A comma is dropped and `&` spells out, so `The Good, the Bad & the Ugly` is contained in the scene release title `The Good the Bad and the Ugly …`.
    #[test]
    fn comma_and_ampersand_library_title_is_contained_in_a_scene_release_title() {
        let library = vec![movie(1, "The Good, the Bad & the Ugly", Some(1966))];
        let matched = best_title_year_match(
            library,
            "The Good the Bad and the Ugly 1966 Remastered",
            Some(1966),
        )
        .expect("the punctuated library title matches its scene release");
        assert_eq!(1, matched.id);
    }

    #[test]
    fn exact_match_wins_over_contained() {
        let library = vec![
            movie(1, "Nosferatu the Beast", Some(1922)),
            movie(2, "Nosferatu", Some(1922)),
        ];
        let matched = best_title_year_match(library, "Nosferatu", Some(1922)).expect("exact");
        assert_eq!(2, matched.id, "the exact title beats the contained one");
    }

    // With a parsed year the candidate set is year-narrowed and NOT title-validated, so a lone same-year film that fails the exact/contained gate must not match.
    #[test]
    fn single_candidate_fallback_only_without_a_year() {
        let no_year = vec![movie(9, "The Northman", None)];
        let matched = best_title_year_match(no_year, "The Northman", None).expect("no-year single");
        assert_eq!(9, matched.id);

        let with_year = vec![movie(9, "The Northman", Some(2022))];
        assert!(
            best_title_year_match(with_year, "Some Other Film", Some(2022)).is_none(),
            "a year-narrowed lone candidate is not a blind match",
        );
    }

    // A release whose title folds to nothing carries no evidence, so it must claim nothing — not even the sole row of a one-movie library.
    #[test]
    fn empty_title_does_not_blind_match_a_one_movie_library() {
        let library = vec![movie(1, "The Northman", None)];
        assert!(
            best_title_year_match(library, "", None).is_none(),
            "an empty extracted title must not claim the lone library movie",
        );
    }

    // The stricter per-row rule is the intended semantics; refusal by accidental over-matching was not a safety property.
    #[test]
    fn a_generic_release_title_resolves_only_the_whole_word_containing_row() {
        let library = vec![
            movie(1, "Wake Up Dead Man", None),
            movie(2, "The Batman", None),
        ];
        let matched = best_title_year_match(library, "Man", None)
            .expect("whole-word containment leaves exactly one row");
        assert_eq!(1, matched.id, "'Man' is a word in one title, not the other");
    }

    // Resolving that by row order would import into whichever title sorted first — the exact arm refuses, like every other rule.
    #[test]
    fn titles_colliding_only_under_the_fold_are_refused_not_ordered() {
        let library = vec![movie(1, "Up", Some(2009)), movie(2, "Up!", Some(2009))];
        assert!(
            best_title_year_match(library, "Up", Some(2009)).is_none(),
            "two titles folding equal are ambiguous, not a first-row win",
        );
    }

    #[test]
    fn two_equally_specific_containment_matches_are_refused() {
        let tie = vec![
            movie(1, "Frozen", Some(2015)),
            movie(2, "Fever", Some(2015)),
        ];
        assert!(
            best_title_year_match(tie, "Frozen Fever", Some(2015)).is_none(),
            "two one-word titles tie at the longest contained length",
        );

        let both_contain = vec![
            movie(1, "The Matrix", None),
            movie(2, "Matrix Reloaded", None),
        ];
        assert!(
            best_title_year_match(both_contain, "Matrix", None).is_none(),
            "a bare release title inside two library titles is ambiguous",
        );
    }

    // Its `title_contains` is a raw `LIKE '%term%'` against the UNfolded stored title, so narrowing that way withheld every punctuated library row from the folded matcher entirely.
    #[test]
    fn the_storage_narrow_never_keys_on_the_title() {
        assert!(
            year_filter(None).title_contains.is_none(),
            "a no-year release must not narrow by the unfolded stored title",
        );
        let with_year = year_filter(Some(2026));
        assert!(with_year.title_contains.is_none());
        assert_eq!(Some(2026), with_year.year_min);
        assert_eq!(Some(2026), with_year.year_max);
    }

    #[test]
    fn no_year_release_matches_a_punctuated_library_title_among_several() {
        let library = vec![
            movie(1, "Dune: Part Three", None),
            movie(2, "The Northman", None),
        ];
        let matched = best_title_year_match(library, "Dune Part Three", None)
            .expect("the punctuated library title matches its scene release");
        assert_eq!(1, matched.id);
    }

    // The whole title validation on the year-less leg lives in this matcher, so a one-movie library must refuse a release that has nothing to do with it.
    #[test]
    fn no_year_release_does_not_blind_match_an_unrelated_one_movie_library() {
        let library = vec![movie(1, "The Northman", None)];
        assert!(
            best_title_year_match(library, "Some Unrelated Film", None).is_none(),
            "a lone candidate is returned only when the release title is inside it",
        );
    }

    #[test]
    fn a_bare_release_title_resolves_the_sole_library_title_containing_it() {
        let library = vec![movie(1, "The Matrix", None)];
        let matched = best_title_year_match(library, "Matrix", None)
            .expect("the sole containing library title matches");
        assert_eq!(1, matched.id);
    }

    async fn seed_movie(storage: &cider_storage::Storage) -> cider_core::Movie {
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&cider_storage::NewQualityProfile {
                profile: profile(false),
                created_at: at(1),
            })
            .await
            .expect("profile");
        storage
            .movies()
            .create(&cider_storage::NewMovie {
                tmdb_id: cider_core::TmdbId::try_from(550_u32).expect("tmdb"),
                imdb_id: None,
                title: "Fight Club".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(1999),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id: root.id,
                quality_profile_id: profile.id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at(1),
            })
            .await
            .expect("movie")
    }

    // An upgrade reads the file it replaces before the copy, which can take minutes. An operator delete that keeps the file on disk can retire that row meanwhile, freeing its id for the next file recorded.
    #[tokio::test]
    async fn an_upgrade_leaves_a_replaced_file_whose_row_was_removed_meanwhile() {
        let TestStorage { storage, dir } = storage().await;
        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let movie = seed_movie(&storage).await;
        let folder = dir.path().join("library").join("Fight Club (1999)");
        std::fs::create_dir_all(&folder).expect("movie folder");
        let replaced_path = folder.join("Fight Club (1999) WEBDL-720p.mkv");
        std::fs::write(&replaced_path, b"720p").expect("replaced file");
        let source = dir
            .path()
            .join("download")
            .join("Fight.Club.1999.1080p.mkv");
        std::fs::create_dir_all(source.parent().expect("parent")).expect("download dir");
        std::fs::write(&source, b"1080p").expect("source file");
        let destination = folder.join("Fight Club (1999) WEBDL-1080p.mkv");

        let file = |path: &Path| NewMovieFile {
            movie_id: movie.id,
            path: path.display().to_string(),
            size_bytes: 1,
            quality: QualityTier::WebDl720p,
            added_at: at(2),
            grab_id: None,
        };
        let files = storage.movie_files();
        let replaced = files
            .insert(&file(&replaced_path))
            .await
            .expect("replaced row");
        assert!(
            files
                .delete_recorded(
                    replaced.id,
                    &replaced.path,
                    None,
                    &NewMovieHistory {
                        movie_id: movie.id,
                        event: cider_core::MovieHistoryKind::Deleted,
                        detail: None,
                        created_at: at(3),
                    },
                    None,
                )
                .await
                .expect("operator delete"),
            "the operator deletes the replaced row while the upgrade copies",
        );
        let newcomer = files
            .insert(&file(&folder.join("Fight Club (1999) Extended.mkv")))
            .await
            .expect("newcomer row");
        assert_eq!(replaced.id, newcomer.id, "the freed id is reused");

        ImportPipeline::new(&storage, &events, &[], AdoptionLock::default())
            .land_file(
                &movie,
                &source,
                &destination,
                QualityTier::WebDl1080p,
                Landing {
                    replaced: vec![replaced],
                    previous_quality: Some(QualityTier::WebDl720p),
                    beside: Vec::new(),
                    passed_over: &[],
                    grab_id: None,
                    monitors_movie: false,
                },
                at(4),
            )
            .await
            .expect("the upgrade lands");

        assert_eq!(
            Some(newcomer.clone()),
            files.by_id(newcomer.id).await.expect("by_id"),
            "the file that took the freed id survives the upgrade",
        );
        assert!(
            replaced_path.exists(),
            "the replaced file the operator kept stays on disk",
        );
        assert!(destination.exists(), "the upgrade landed its file");
        storage.close().await;
    }

    // This is the cheap discriminator that skips the per-tick re-compare of a completed-but-seeding torrent's hardlinked library copy.
    #[tokio::test]
    async fn is_same_file_identifies_hardlinks_not_distinct_copies() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let original = dir.path().join("original.mkv");
        std::fs::write(&original, b"shared bytes").expect("write original");

        let link = dir.path().join("link.mkv");
        std::fs::hard_link(&original, &link).expect("hardlink");
        assert!(
            is_same_file(&original, &link).await.expect("stat"),
            "a hardlink shares the inode and is the same file",
        );

        let copy = dir.path().join("copy.mkv");
        std::fs::write(&copy, b"shared bytes").expect("write copy");
        assert!(
            !is_same_file(&original, &copy).await.expect("stat"),
            "a byte-identical but distinct copy is a different inode",
        );

        let missing = dir.path().join("missing.mkv");
        assert!(
            !is_same_file(&original, &missing).await.expect("stat"),
            "a missing path is never the same file",
        );
    }
}

// Both tests are `#[ignore]`d, so `cargo test --workspace --all-targets` never schedules them. They still run, on every push, in their own serialized invocation: `cargo xtask test:serial`.
// That default run is exactly the environment they cannot survive honestly: an oversubscribed 5 ms ticker can be denied the executor even when the code is correct.
#[cfg(test)]
mod starvation_test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle as ThreadHandle;
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use tokio::task::JoinHandle;

    use cider_core::{MediaType, Movie, ProfileLanguage, QualityProfile, QualityTier, TmdbId};
    use cider_events::{BusConfig, EventBus};
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{NewMovie, NewQualityProfile, NewRootFolder, Storage};

    use super::{ImportOutcome, ImportPipeline, MatchHint};
    use crate::fs::FileOpError;
    use crate::naming::destination_path;

    // Created **sparse** (`set_len`), so setup writes no bytes and costs no disk, while the pipeline's end-to-end byte compare still has to stream this much through `read(2)`.
    const FIXTURE_BYTES: u64 = 3 * 1024 * 1024 * 1024;

    // Raise it again if the floor fires; never lower the floor to meet the fixture.
    // The EXDEV path *copies*: every byte is written for real at the destination — and that destination is `/dev/shm`, i.e. RAM. Sizing is therefore a trade between blocking long enough to measure and not thrashing the machine running the suite.
    const EXDEV_FIXTURE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

    // A run below this means the fixture stopped being heavy enough and the starvation assertion has gone vacuous — fail loudly and raise the fixture size rather than pass for the wrong reason.
    const MIN_IMPORT_WORK: Duration = Duration::from_millis(250);

    // **Maintenance: raise the fixture, never relax the floor.** This bound and `MIN_TICK_FRACTION` *are* the assertion; loosening either to quiet a red is how a starvation regression ships.
    // 150 ms sits 30x above the cadence and comfortably below the ~250 ms floor of a real regression, so neither a jittery wakeup nor a slow-but-correct machine reaches it, and no broken code stays under it.
    const MAX_STARVATION: Duration = Duration::from_millis(150);

    const TICK: Duration = Duration::from_millis(5);

    // **Maintenance: raise the fixture, never relax the floor** — same rule as `MAX_STARVATION` and `MIN_IMPORT_WORK`.
    const MIN_TICK_FRACTION: u32 = 2;

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "real-clock executor-denial measurement: runs serialized via `cargo xtask test:serial`, never in the parallel default run"]
    async fn import_fs_work_does_not_starve_the_runtime() {
        let fx = Fixture::new().await;
        let source = fx
            .dir
            .path()
            .join("downloads/Fight.Club.1999.1080p.WEB-DL.x264.mkv");
        sparse_file(&source, FIXTURE_BYTES);
        // Land a byte-identical file at the destination the pipeline will build,
        // with no `movie_files` row: the import takes the collision path and has
        // to stream BOTH files end to end to tell an idempotent re-import from a
        // real conflict. That compare is the pipeline's heaviest request-path
        // blocking call.
        let destination = fx.destination_for(&source);
        sparse_file(&destination, FIXTURE_BYTES);
        let planted = inode_of(&destination);

        let hint = MatchHint {
            movie_id: Some(fx.movie.id),
            grab_id: None,
        };
        let Measured { output, run } =
            measure(fx.pipeline().import_file(&source, &hint, &[], at(10))).await;
        let outcome = output.expect("the import completes");
        let elapsed = run.elapsed;

        let ImportOutcome::Imported { file } = &outcome else {
            panic!("the byte-identical orphan destination is adopted, got {outcome:?}");
        };
        // The fixture is only heavy because it forces the COLLISION path. Assert
        // the import actually took it, so a `destination_for` that drifts from the
        // pipeline's naming fails with its real cause instead of the misleading
        // "raise FIXTURE_BYTES" below: a drifted destination is un-collided, the
        // import stages a fresh hardlink somewhere else, and no byte compare runs.
        assert_eq!(
            destination.display().to_string(),
            file.path,
            "the import landed somewhere other than the planted destination: \
             `destination_for` has drifted from the pipeline's naming, so the \
             collision path this test exists to exercise never ran",
        );
        assert_eq!(
            planted,
            inode_of(&destination),
            "the planted destination was replaced rather than adopted: the import \
             staged a new file, so it never reached the whole-file byte compare",
        );
        assert!(
            MIN_IMPORT_WORK <= elapsed,
            "the fixture no longer blocks long enough to measure starvation \
             (import took {elapsed:?}); raise FIXTURE_BYTES",
        );
        assert!(
            run.starvation <= MAX_STARVATION,
            "the import starved the runtime for {:?} (import took {elapsed:?}, worst \
             raw gap {:?}): its filesystem work is running on a tokio worker thread, \
             not the blocking pool",
            run.starvation,
            run.worst_gap,
        );
        run.assert_measured();
    }

    // **The test's job is to fail on STARVATION, never on a runner that cannot host its fixture:** an ENOSPC red here would blame the seam for a property of the box.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "real-clock executor-denial measurement: runs serialized via `cargo xtask test:serial`, never in the parallel default run"]
    async fn cross_device_copy_does_not_starve_the_runtime() {
        let shm = PathBuf::from("/dev/shm");
        if !shm.is_dir() {
            return;
        }
        // Source on the local filesystem, destination on the separate tmpfs — the
        // same two-mount pairing `fs.rs`'s EXDEV tests use. The source is sparse,
        // so it allocates nothing; the destination is written for real, and that
        // write is the blocking work being measured.
        let src_dir = TempDir::new()
            .or_else(|_| TempDir::new_in("."))
            .expect("src tempdir on a disk-backed mount");
        let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
        let source = src_dir.path().join("Fight.Club.1999.1080p.WEB-DL.x264.mkv");
        sparse_file(&source, EXDEV_FIXTURE_BYTES);
        if std::fs::hard_link(&source, dst_dir.path().join("probe")).is_ok() {
            // The two dirs share a filesystem here, so no EXDEV fallback fires and
            // the copy this test exists to measure never runs.
            return;
        }
        let destination = dst_dir.path().join("Fight Club (1999)/Fight Club.mkv");

        let Measured {
            output: staged,
            run,
        } = measure(crate::fs::stage_and_commit(vec![(
            source.clone(),
            destination.clone(),
        )]))
        .await;
        let elapsed = run.elapsed;

        if matches!(&staged, Err(FileOpError::NoSpace { .. })) {
            // The tmpfs cannot hold the fixture. Skipping is the honest outcome:
            // the copy never ran long enough to measure, and asserting on the
            // ticker now would report a starvation verdict about nothing.
            eprintln!(
                "cross_device_copy_does_not_starve_the_runtime: SKIPPED — {} has no room for \
                 the {EXDEV_FIXTURE_BYTES}-byte fixture (ENOSPC). This measures starvation, not \
                 the runner's tmpfs size.",
                shm.display(),
            );
            return;
        }
        staged.expect("the cross-device copy stages and commits");

        assert!(destination.is_file(), "the copy fallback landed the file");
        assert!(
            MIN_IMPORT_WORK <= elapsed,
            "the cross-device copy no longer blocks long enough to measure \
             starvation (it took {elapsed:?}); raise EXDEV_FIXTURE_BYTES",
        );
        assert!(
            run.starvation <= MAX_STARVATION,
            "the cross-device copy starved the runtime for {:?} (it took {elapsed:?}, \
             worst raw gap {:?}): `stage_and_commit`'s `std::fs::copy` is running on a \
             tokio worker thread, not the blocking pool",
            run.starvation,
            run.worst_gap,
        );
        run.assert_measured();
    }

    struct Run {
        elapsed: Duration,
        starvation: Duration,
        worst_gap: Duration,
        runtime_ticks: u64,
        control_ticks: u64,
    }

    impl Run {
        // The tick COUNTS are the vacuity net: a runtime ticker never polled has no gaps, so its zero starvation would pass arbitrarily broken code, and a control thread that barely ran would excuse every runtime gap as a host stall.
        fn assert_measured(&self) {
            let ideal = self.elapsed.as_micros() / TICK.as_micros();
            let floor = u64::try_from(ideal).unwrap_or(u64::MAX) / u64::from(MIN_TICK_FRACTION);
            for (ticker, ticks) in [
                ("runtime ticker", self.runtime_ticks),
                ("control thread", self.control_ticks),
            ] {
                assert!(
                    floor <= ticks,
                    "the {ticker} woke {ticks} times in {:?}, below the floor of {floor}: \
                     it was not running, so the starvation measured over it proves nothing",
                    self.elapsed,
                );
            }
        }
    }

    struct Measured<T> {
        output: T,
        run: Run,
    }

    // The control thread starts first and stops last, so its ticks bracket the runtime ticker's.
    async fn measure<T, F>(work: F) -> Measured<T>
    where
        F: Future<Output = T>,
    {
        let control = Control::start();
        let ticker = Ticker::start().await;
        let began = Instant::now();
        let output = work.await;
        let elapsed = began.elapsed();
        let runtime = ticker.stop().await;
        let control = control.stop();
        let run = Run {
            elapsed,
            starvation: starvation(&runtime, &control),
            worst_gap: gaps(&runtime)
                .map(|gap| gap.span())
                .max()
                .unwrap_or_default(),
            runtime_ticks: tick_count(&runtime),
            control_ticks: tick_count(&control),
        };
        Measured { output, run }
    }

    // A control stretch overdue past two TICKs is a host stall, not executor denial, so it comes off the runtime gaps it overlaps; the second TICK is grace ordinary sleep overshoot never reaches.
    fn starvation(runtime: &[Instant], control: &[Instant]) -> Duration {
        let overdue: Vec<Gap> = gaps(control)
            .map(|gap| Gap {
                from: gap.from + 2 * TICK,
                to: gap.to,
            })
            .filter(|gap| gap.from < gap.to)
            .collect();
        gaps(runtime)
            .map(|gap| {
                let stalled: Duration = overdue.iter().map(|stall| gap.overlap(stall)).sum();
                gap.span().checked_sub(stalled).expect(
                    "invariant: the overdue stretches are disjoint, so their overlaps fit inside one gap",
                )
            })
            .max()
            .unwrap_or_default()
    }

    struct Gap {
        from: Instant,
        to: Instant,
    }

    impl Gap {
        fn span(&self) -> Duration {
            self.to.duration_since(self.from)
        }

        fn overlap(&self, other: &Self) -> Duration {
            self.to
                .min(other.to)
                .saturating_duration_since(self.from.max(other.from))
        }
    }

    fn gaps(ticks: &[Instant]) -> impl Iterator<Item = Gap> + use<'_> {
        ticks
            .iter()
            .zip(ticks.iter().skip(1))
            .map(|(&from, &to)| Gap { from, to })
    }

    // The first instant is the ticker's start, not a wakeup.
    fn tick_count(ticks: &[Instant]) -> u64 {
        debug_assert!(!ticks.is_empty(), "every ticker records its start");
        u64::try_from(ticks.len() - 1).expect("a tick count fits in u64")
    }

    struct Ticker {
        stop: Arc<AtomicBool>,
        handle: JoinHandle<Vec<Instant>>,
    }

    impl Ticker {
        // Spawning alone guarantees nothing: on a `current_thread` runtime nothing polls it until the spawner yields — so without this the ticker could first run *after* the work under test, and measure none of it.
        async fn start() -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = Arc::clone(&stop);
            let handle = tokio::spawn(async move {
                let mut ticks = vec![Instant::now()];
                while !stopped.load(Ordering::Relaxed) {
                    tokio::time::sleep(TICK).await;
                    ticks.push(Instant::now());
                }
                ticks
            });
            tokio::time::sleep(2 * TICK).await;
            Self { stop, handle }
        }

        // A starvation stretch is only recorded on the NEXT wakeup after it, and on a `current_thread` runtime nothing polls the ticker between the work under test returning and this call.
        async fn stop(self) -> Vec<Instant> {
            tokio::time::sleep(2 * TICK).await;
            self.stop.store(true, Ordering::Relaxed);
            self.handle
                .await
                .expect("the runtime ticker runs to its stop")
        }
    }

    // The same 5 ms ticker on an OS thread of its own: nothing the runtime runs can hold it up, so a stretch it sits through overdue is the host's doing.
    struct Control {
        stop: Arc<AtomicBool>,
        handle: ThreadHandle<Vec<Instant>>,
    }

    impl Control {
        fn start() -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                let mut ticks = vec![Instant::now()];
                while !stopped.load(Ordering::Relaxed) {
                    std::thread::sleep(TICK);
                    ticks.push(Instant::now());
                }
                ticks
            });
            Self { stop, handle }
        }

        fn stop(self) -> Vec<Instant> {
            self.stop.store(true, Ordering::Relaxed);
            self.handle
                .join()
                .expect("the control thread runs to its stop")
        }
    }

    // A collision the pipeline ADOPTS keeps the planted destination's inode; one it stages over lands a new file with a new inode.
    fn inode_of(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(path).expect("stat the fixture").ino()
    }

    fn sparse_file(path: &Path, bytes: u64) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir fixture parent");
        }
        let file = std::fs::File::create(path).expect("create sparse fixture");
        file.set_len(bytes).expect("size sparse fixture");
    }

    struct Fixture {
        storage: Storage,
        events: EventBus,
        movie: Movie,
        dir: TempDir,
        _dispatcher: JoinHandle<()>,
    }

    impl Fixture {
        async fn new() -> Self {
            let TestStorage { storage, dir } = storage().await;
            let (events, dispatcher) =
                EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
            let root = storage
                .root_folders()
                .create(&NewRootFolder {
                    path: dir.path().join("library").display().to_string(),
                    media_type: MediaType::Movies,
                    created_at: at(1),
                })
                .await
                .expect("root folder");
            let profile = storage
                .quality_profiles()
                .create(&NewQualityProfile {
                    profile: QualityProfile {
                        name: "HD".to_owned(),
                        media_type: MediaType::Movies,
                        allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                        preferred_order: vec![QualityTier::WebDl1080p],
                        upgrade_allowed: true,
                        cutoff: QualityTier::WebDl1080p,
                        language: ProfileLanguage::Any,
                    },
                    created_at: at(1),
                })
                .await
                .expect("quality profile");
            let movie = storage
                .movies()
                .create(&NewMovie {
                    tmdb_id: TmdbId::try_from(550_u32).expect("tmdb id"),
                    imdb_id: None,
                    title: "Fight Club".to_owned(),
                    original_title: None,
                    original_language: None,
                    year: Some(1999),
                    runtime_minutes: None,
                    overview: None,
                    genres: Vec::new(),
                    poster_url: None,
                    backdrop_url: None,
                    monitored: true,
                    root_folder_id: root.id,
                    quality_profile_id: profile.id,
                    in_cinemas_at: None,
                    digital_release_at: None,
                    physical_release_at: None,
                    added_at: at(2),
                })
                .await
                .expect("movie");
            Self {
                storage,
                events,
                movie,
                dir,
                _dispatcher: dispatcher,
            }
        }

        fn pipeline(&self) -> ImportPipeline<'_> {
            ImportPipeline::new(
                &self.storage,
                &self.events,
                &[],
                crate::AdoptionLock::default(),
            )
        }

        // The same naming call the pipeline makes, so the fixture lands its collision file exactly where the pipeline looks for it.
        fn destination_for(&self, source: &Path) -> PathBuf {
            destination_path(
                &self.dir.path().join("library"),
                &self.movie.title,
                self.movie.year,
                crate::settle::effective_tier(None, source),
                "mkv",
            )
        }
    }
}
