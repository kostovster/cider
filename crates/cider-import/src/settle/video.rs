//! Settling a video file the library scan adopts against the files its movie
//! or episode set already holds: a copy as good or worse is deleted, a better
//! copy replaces the held file, any other version is recorded beside it, and a
//! kept copy takes the scheme's name in the title's folder when it is free. Also
//! which held files a movie or TV import's copy replaces.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use cider_core::{
    BetterCopy, EpisodeFile, MediaType, Movie, MovieFile, QualityProfile, QualityTier, Series,
};
use cider_storage::{
    CopySettled, EpisodeCopyChange, EpisodeRelocation, HeldEpisodeFile, MovieCopyChange,
    MovieRelocation, NewEpisodeFile, NewEpisodeImport, NewMovieFile, SettledEpisodeCopy,
    SettledMovieCopy, Storage,
};
use jiff::Timestamp;

use super::{self as settle, Claim, Judgement, SlotCopy};
use crate::error::ImportError;
use crate::fs::{self, Duplicate, FileIdentity, Move, PendingReplacement};
use crate::pipeline::ImportOutcome;
use crate::place::{self, Destination, TitleFolder, TitleLevel};
use crate::tv::TvImportOutcome;
use crate::{landing, naming};

const EXTRAS_FOLDERS: [&str; 9] = [
    "extras",
    "featurettes",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "scenes",
    "shorts",
    "trailers",
    "other",
];

/// A movie's recorded files, as the settle of a further file of it reads them.
pub struct MovieCopies<'a> {
    settle: Settle<'a, MovieTitle<'a>>,
    held: Vec<(MovieFile, SlotCopy)>,
}

impl<'a> MovieCopies<'a> {
    /// Read `held`, the movie's recorded files outside any extras folder,
    /// oldest first, and its title folder among the movie roots.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a file read fails.
    pub async fn read(
        storage: &'a Storage,
        movie: &'a Movie,
        profile: QualityProfile,
        held: Vec<MovieFile>,
        now: Timestamp,
    ) -> Result<Self, ImportError> {
        let roots = storage.root_folders().paths_for(MediaType::Movies).await?;
        let paths: Vec<&str> = held.iter().map(|file| file.path.as_str()).collect();
        let disk = Disk {
            media: MediaType::Movies,
            home: place::home_of(MediaType::Movies, &paths, &roots),
            roots,
        };
        let mut copies = Vec::with_capacity(held.len());
        for file in held {
            if let Some(copy) = disk.copy(Path::new(&file.path), Some(file.quality)).await? {
                copies.push((file, copy));
            }
        }
        Ok(Self {
            settle: Settle {
                title: MovieTitle { storage, movie },
                storage,
                profile,
                disk,
                now,
            },
            held: copies,
        })
    }

    /// Settle the unrecorded movie file `file` against the held files.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a file read fails.
    pub async fn settle(&self, file: &Path) -> Result<ImportOutcome, ImportError> {
        self.settle.decide(&(), file, &self.held).await
    }
}

/// One episode file the TV adopt settles: its path and what it names.
pub struct EpisodeClaim<'a> {
    pub file: &'a Path,
    pub season: u16,
    pub numbers: &'a [u16],
    pub episode_ids: &'a [i64],
    pub episode_title: Option<&'a str>,
}

/// A series' recorded files, as the settle of its further episode files reads
/// them.
pub struct EpisodeCopies<'a> {
    settle: Settle<'a, EpisodeTitle<'a>>,
    settled_any: bool,
}

impl<'a> EpisodeCopies<'a> {
    /// Read the series' title folder among the TV roots, from its recorded
    /// files.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails.
    pub async fn read(
        storage: &'a Storage,
        series: &'a Series,
        profile: QualityProfile,
        now: Timestamp,
    ) -> Result<Self, ImportError> {
        let roots = storage.root_folders().paths_for(MediaType::Tv).await?;
        let disk = Disk {
            media: MediaType::Tv,
            home: series_home(storage, series, &roots).await?,
            roots,
        };
        Ok(Self {
            settle: Settle {
                title: EpisodeTitle { storage, series },
                storage,
                profile,
                disk,
                now,
            },
            settled_any: false,
        })
    }

    /// Whether a settle of this series deleted or replaced a file.
    #[must_use]
    pub const fn settled_any(&self) -> bool {
        self.settled_any
    }

    /// Note a file the adopt recorded where it lies; the first one of a series
    /// that held none names its title folder.
    pub fn recorded(&mut self, path: &Path) {
        let disk = &mut self.settle.disk;
        if disk.home.is_none() {
            disk.home = TitleFolder::of(MediaType::Tv, path, &disk.roots);
        }
    }

    /// Settle the unrecorded episode file of `claim` against the files its
    /// episodes hold outside any extras folder; `None` when they hold none,
    /// for the caller to record it where it lies.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a file read fails.
    pub async fn settle(
        &mut self,
        claim: &EpisodeClaim<'_>,
    ) -> Result<Option<TvImportOutcome>, ImportError> {
        let held = held_outside_extras(self.settle.storage, claim.episode_ids).await?;
        if held.is_empty() || is_extra(claim.file) {
            return Ok(None);
        }
        let wanted: BTreeSet<i64> = claim.episode_ids.iter().copied().collect();
        let mut same_set = Vec::new();
        for HeldEpisodeFile { file, .. } in
            held.into_iter().filter(|held| held.backs_exactly(&wanted))
        {
            let tier = file.quality.unwrap_or(QualityTier::Unknown);
            if let Some(copy) = self
                .settle
                .disk
                .copy(Path::new(&file.path), Some(tier))
                .await?
            {
                same_set.push((file, copy));
            }
        }
        let outcome = self
            .settle
            .decide(&EpisodeKey::of(claim), claim.file, &same_set)
            .await?;
        self.settled_any |= matches!(
            outcome,
            TvImportOutcome::RemovedAsCopy { .. } | TvImportOutcome::Upgraded { .. }
        );
        Ok(Some(outcome))
    }

    /// Move `file`, recorded where it lay for `claim`'s episodes, into the
    /// series' folder; the file as it is recorded afterwards.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a file read fails.
    pub async fn follow(
        &self,
        file: EpisodeFile,
        claim: &EpisodeClaim<'_>,
    ) -> Result<EpisodeFile, ImportError> {
        self.settle.follow(&EpisodeKey::of(claim), file).await
    }
}

/// The files `episode_ids` hold outside any extras folder, each with every
/// episode it backs, newest first.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn held_outside_extras(
    storage: &Storage,
    episode_ids: &[i64],
) -> Result<Vec<HeldEpisodeFile>, ImportError> {
    let mut held = storage
        .episode_files()
        .held_by_episodes(episode_ids)
        .await?;
    held.retain(|held| !is_extra(Path::new(&held.file.path)));
    Ok(held)
}

/// A recorded video file's row: its path and the tier it records.
pub trait VideoRow: Clone + Send + Sync {
    fn path(&self) -> &str;
    fn recorded_tier(&self) -> QualityTier;
}

impl VideoRow for MovieFile {
    fn path(&self) -> &str {
        &self.path
    }

    fn recorded_tier(&self) -> QualityTier {
        self.quality
    }
}

impl VideoRow for EpisodeFile {
    fn path(&self) -> &str {
        &self.path
    }

    fn recorded_tier(&self) -> QualityTier {
        self.quality.unwrap_or(QualityTier::Unknown)
    }
}

impl VideoRow for HeldEpisodeFile {
    fn path(&self) -> &str {
        self.file.path()
    }

    fn recorded_tier(&self) -> QualityTier {
        self.file.recorded_tier()
    }
}

/// The tiers an import's upgrade gate reads `held` at, the rows in an extras
/// folder left out.
pub fn held_tiers<Row>(held: &[Row]) -> impl Iterator<Item = QualityTier> + use<'_, Row>
where
    Row: VideoRow,
{
    held.iter()
        .filter(|row| !is_extra(Path::new(row.path())))
        .map(row_tier)
}

/// The better copy `episode` may take under `profile` over the files of `held`
/// that back it, weighed as an import of that episode alone weighs them;
/// `None` when it keeps them.
pub fn episode_better_copy(
    profile: &QualityProfile,
    held: &[HeldEpisodeFile],
    episode: i64,
) -> Option<BetterCopy> {
    let backing: Vec<HeldEpisodeFile> = held
        .iter()
        .filter(|file| file.episodes.contains(&episode))
        .cloned()
        .collect();
    profile
        .best_held(held_tiers(&backing))
        .and_then(|best| profile.better_copy(best).ok())
}

/// The `copy_settled` events of a file landed at `landed`: one `replaced` per
/// file it replaced, then one `kept_beside` per held file it lands beside.
pub fn landing_events<Row>(landed: &Path, replaced: &[Row], beside: &[Row]) -> Vec<CopySettled>
where
    Row: VideoRow,
{
    let landed = display(landed);
    replaced
        .iter()
        .map(|replaced| CopySettled::Replaced {
            replaced: replaced.path().to_owned(),
            kept: landed.clone(),
        })
        .chain(beside.iter().map(|held| CopySettled::KeptBeside {
            landed: landed.clone(),
            beside: held.path().to_owned(),
        }))
        .collect()
}

/// The held files a landing replaces and the rest, which stay beside it, of rows
/// outside every extras folder.
pub struct Replacing<Row> {
    pub replaced: Vec<Row>,
    pub beside: Vec<Row>,
}

impl<Row> Replacing<Row>
where
    Row: VideoRow,
{
    /// A copy the upgrade gate admitted replaces the files of an effective tier
    /// `profile` ranks.
    pub fn of(held: Vec<Row>, profile: &QualityProfile) -> Self {
        let (replaced, beside) = held
            .into_iter()
            .partition(|row| profile.ranks(row_tier(row)));
        Self { replaced, beside }
    }

    /// A single copy the operator picked replaces every file.
    pub const fn all(held: Vec<Row>) -> Self {
        Self {
            replaced: held,
            beside: Vec::new(),
        }
    }

    /// A copy of tier `candidate` from a pack the operator picked replaces every
    /// file but the better ones: those `profile` ranks above it, or ranks while
    /// it does not rank the copy.
    pub fn no_better_than(
        candidate: QualityTier,
        held: Vec<Row>,
        profile: &QualityProfile,
    ) -> Self {
        let rank = |tier| {
            profile
                .ranks(tier)
                .then(|| profile.preference_rank(tier))
                .flatten()
        };
        let candidate = rank(candidate);
        let (beside, replaced) = held.into_iter().partition(|row| {
            rank(row_tier(row)).is_some_and(|held| candidate.is_none_or(|copy| held < copy))
        });
        Self { replaced, beside }
    }

    /// The replaced files of an effective tier `profile` ranks.
    pub fn ranked(&self, profile: &QualityProfile) -> Vec<&Row> {
        self.replaced
            .iter()
            .filter(|row| profile.ranks(row_tier(*row)))
            .collect()
    }

    /// The best tier, by `profile`'s order, among the replaced files of a tier it
    /// ranks; `None` when it replaces none.
    pub fn previous_quality(&self, profile: &QualityProfile) -> Option<QualityTier> {
        profile.best_held(self.ranked(profile).into_iter().map(row_tier))
    }
}

fn row_tier<Row>(row: &Row) -> QualityTier
where
    Row: VideoRow,
{
    settle::effective_tier(Some(row.recorded_tier()), Path::new(row.path()))
}

/// Delete `replaced`, the file a landing at `kept` replaced, inside `roots`
/// of `media`; its subtitles then take `kept`'s name and the folders it
/// emptied go.
pub async fn retire_replaced(media: MediaType, roots: Vec<PathBuf>, replaced: &Path, kept: &Path) {
    let home = TitleFolder::of(media, kept, &roots);
    let disk = Disk { media, roots, home };
    if disk.delete_copy(replaced, kept).await && disk.subtitles_follow(replaced, kept).await {
        disk.prune(&[replaced]).await;
    }
}

/// The title folder of `series` among `roots`, the one holding most of its
/// recorded files.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn series_home(
    storage: &Storage,
    series: &Series,
    roots: &[PathBuf],
) -> Result<Option<TitleFolder>, ImportError> {
    let episode_ids: Vec<i64> = storage
        .episodes()
        .by_series(series.id)
        .await?
        .iter()
        .map(|episode| episode.id)
        .collect();
    let mut files: Vec<EpisodeFile> = storage
        .episode_files()
        .held_by_episodes(&episode_ids)
        .await?
        .into_iter()
        .map(|held| held.file)
        .collect();
    files.sort_by_key(|file| (file.imported_at, file.id));
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    Ok(place::home_of(MediaType::Tv, &paths, roots))
}

/// The recorded files of season `season` of the series `series_id`.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn season_files(
    storage: &Storage,
    series_id: i64,
    season: u16,
) -> Result<Vec<PathBuf>, ImportError> {
    let Some(season) = storage
        .seasons()
        .by_series_and_number(series_id, season)
        .await?
    else {
        return Ok(Vec::new());
    };
    let episode_ids: Vec<i64> = storage
        .episodes()
        .by_series(series_id)
        .await?
        .iter()
        .filter(|episode| episode.season_id == season.id)
        .map(|episode| episode.id)
        .collect();
    let held = storage
        .episode_files()
        .held_by_episodes(&episode_ids)
        .await?;
    // Once per episode a file backs, in episode order, newest first within one:
    // the season folder the most entries name wins, a tie going to the first.
    Ok(episode_ids
        .iter()
        .flat_map(|episode| {
            held.iter()
                .filter(|held| held.episodes.contains(episode))
                .map(|held| PathBuf::from(&held.file.path))
        })
        .collect())
}

trait Title: Sync {
    type Row: VideoRow;
    type Claim: Sync;
    type Outcome: Send;

    // The scheme's path for `source` in the title's folder; `None` when the
    // title has no folder or the path is too long.
    fn destination(
        &self,
        disk: &Disk,
        claim: &Self::Claim,
        source: &Path,
        tier: QualityTier,
    ) -> impl Future<Output = Result<Option<PathBuf>, ImportError>> + Send;
    fn record(
        &self,
        claim: &Self::Claim,
        change: Change<'_, Self::Row>,
        settled: &[CopySettled],
        at: Timestamp,
    ) -> impl Future<Output = Result<bool, ImportError>> + Send;
    fn stored(&self, path: &str) -> impl Future<Output = Result<Self::Row, ImportError>> + Send;
    fn removed(source: String, kept: String) -> Self::Outcome;
    fn unsettled(source: String) -> Self::Outcome;
    fn landed(claim: &Self::Claim, row: Self::Row, replaced: Option<&Self::Row>) -> Self::Outcome;
}

struct MovieTitle<'a> {
    storage: &'a Storage,
    movie: &'a Movie,
}

impl Title for MovieTitle<'_> {
    type Row = MovieFile;
    type Claim = ();
    type Outcome = ImportOutcome;

    async fn destination(
        &self,
        disk: &Disk,
        _claim: &Self::Claim,
        source: &Path,
        tier: QualityTier,
    ) -> Result<Option<PathBuf>, ImportError> {
        let Some(home) = &disk.home else {
            return Ok(None);
        };
        let scheme = naming::destination_path(
            home.path(),
            &self.movie.title,
            self.movie.year,
            tier,
            &landing::extension_lossy(source),
        );
        Ok(disk.destination(&scheme, &[]))
    }

    async fn record(
        &self,
        _claim: &Self::Claim,
        change: Change<'_, MovieFile>,
        settled: &[CopySettled],
        at: Timestamp,
    ) -> Result<bool, ImportError> {
        let row = |landing: &Landing| NewMovieFile {
            movie_id: self.movie.id,
            path: landing.path.clone(),
            size_bytes: landing.size_bytes,
            quality: landing.tier,
            added_at: at,
            grab_id: None,
        };
        let relocations: Vec<MovieRelocation>;
        let landed: NewMovieFile;
        let change = match change {
            Change::Relocated(moved) => {
                relocations = moved
                    .iter()
                    .map(|relocation| MovieRelocation {
                        file: relocation.row.clone(),
                        path: relocation.path.clone(),
                        size_bytes: relocation.size_bytes,
                        quality: relocation.tier,
                    })
                    .collect();
                MovieCopyChange::Relocated(&relocations)
            }
            Change::Replaced { landing, replaced } => {
                landed = row(landing);
                MovieCopyChange::Replaced {
                    landed: &landed,
                    replaced,
                }
            }
            Change::Kept(landing) => {
                landed = row(landing);
                MovieCopyChange::Kept(&landed)
            }
        };
        let unit = SettledMovieCopy {
            movie_id: self.movie.id,
            change,
            settled,
            at,
        };
        self.storage
            .movie_files()
            .record_settled(&unit)
            .await
            .map_err(ImportError::from)
    }

    async fn stored(&self, path: &str) -> Result<MovieFile, ImportError> {
        self.storage
            .movie_files()
            .by_path(path)
            .await?
            .ok_or_else(|| ImportError::InvalidReference {
                kind: "movie_file",
                detail: format!("the settled movie file {path} reads back no row"),
            })
    }

    fn removed(source: String, kept: String) -> ImportOutcome {
        ImportOutcome::RemovedAsCopy { source, kept }
    }

    fn unsettled(source: String) -> ImportOutcome {
        ImportOutcome::Unsettled { source }
    }

    fn landed(_claim: &(), file: MovieFile, replaced: Option<&MovieFile>) -> ImportOutcome {
        match replaced {
            Some(replaced) => ImportOutcome::Upgraded {
                file,
                previous_quality: replaced.quality,
            },
            None => ImportOutcome::Imported { file },
        }
    }
}

struct EpisodeKey {
    season: u16,
    numbers: Vec<u16>,
    episode_ids: Vec<i64>,
    episode_title: Option<String>,
}

impl EpisodeKey {
    fn of(claim: &EpisodeClaim<'_>) -> Self {
        Self {
            season: claim.season,
            numbers: claim.numbers.to_vec(),
            episode_ids: claim.episode_ids.to_vec(),
            episode_title: claim.episode_title.map(str::to_owned),
        }
    }
}

struct EpisodeTitle<'a> {
    storage: &'a Storage,
    series: &'a Series,
}

impl Title for EpisodeTitle<'_> {
    type Row = EpisodeFile;
    type Claim = EpisodeKey;
    type Outcome = TvImportOutcome;

    async fn destination(
        &self,
        disk: &Disk,
        claim: &Self::Claim,
        source: &Path,
        tier: QualityTier,
    ) -> Result<Option<PathBuf>, ImportError> {
        let Some(home) = &disk.home else {
            return Ok(None);
        };
        let scheme = naming::episode_destination_path(
            home.path(),
            &self.series.title,
            claim.season,
            &claim.numbers,
            claim.episode_title.as_deref(),
            tier,
            &landing::extension_lossy(source),
        );
        let siblings = season_files(self.storage, self.series.id, claim.season).await?;
        Ok(disk.destination(&scheme, &siblings))
    }

    async fn record(
        &self,
        claim: &Self::Claim,
        change: Change<'_, EpisodeFile>,
        settled: &[CopySettled],
        at: Timestamp,
    ) -> Result<bool, ImportError> {
        let replaced_ids: BTreeSet<i64> = claim.episode_ids.iter().copied().collect();
        let none = BTreeSet::new();
        let import = |landing: &Landing, upgraded_episode_ids| NewEpisodeImport {
            file: NewEpisodeFile {
                path: landing.path.clone(),
                size_bytes: landing.size_bytes,
                quality: landing.tier.is_classified().then_some(landing.tier),
                parsed: None,
                imported_at: at,
                grab_id: None,
            },
            episode_ids: &claim.episode_ids,
            upgraded_episode_ids,
            superseded: &[],
            unlinked: &[],
            monitors_landed: true,
            settled: &[],
        };
        let relocations: Vec<EpisodeRelocation>;
        let landed: NewEpisodeImport<'_>;
        let change = match change {
            Change::Relocated(moved) => {
                relocations = moved
                    .iter()
                    .map(|relocation| EpisodeRelocation {
                        file: relocation.row.clone(),
                        path: relocation.path.clone(),
                        size_bytes: relocation.size_bytes,
                        quality: relocation.tier.is_classified().then_some(relocation.tier),
                    })
                    .collect();
                EpisodeCopyChange::Relocated(&relocations)
            }
            Change::Replaced { landing, replaced } => {
                landed = import(landing, &replaced_ids);
                EpisodeCopyChange::Replaced {
                    landed: &landed,
                    replaced,
                }
            }
            Change::Kept(landing) => {
                landed = import(landing, &none);
                EpisodeCopyChange::Kept(&landed)
            }
        };
        let unit = SettledEpisodeCopy {
            change,
            episode_ids: &claim.episode_ids,
            settled,
            at,
        };
        self.storage
            .episode_files()
            .record_settled(&unit)
            .await
            .map_err(ImportError::from)
    }

    async fn stored(&self, path: &str) -> Result<EpisodeFile, ImportError> {
        self.storage
            .episode_files()
            .by_path(path)
            .await?
            .ok_or_else(|| ImportError::InvalidReference {
                kind: "episode_file",
                detail: format!("the settled episode file {path} reads back no row"),
            })
    }

    fn removed(source: String, kept: String) -> TvImportOutcome {
        TvImportOutcome::RemovedAsCopy { source, kept }
    }

    fn unsettled(source: String) -> TvImportOutcome {
        TvImportOutcome::Unsettled { source }
    }

    fn landed(
        claim: &EpisodeKey,
        file: EpisodeFile,
        replaced: Option<&EpisodeFile>,
    ) -> TvImportOutcome {
        let episode_ids = claim.episode_ids.clone();
        match replaced {
            Some(replaced) => TvImportOutcome::Upgraded {
                file,
                episode_ids,
                previous_quality: replaced.quality,
            },
            None => TvImportOutcome::Imported { file, episode_ids },
        }
    }
}

enum Change<'c, Row> {
    Relocated(&'c [Relocation<Row>]),
    Replaced {
        landing: &'c Landing,
        replaced: &'c Row,
    },
    Kept(&'c Landing),
}

struct Landing {
    path: String,
    size_bytes: u64,
    tier: QualityTier,
}

#[derive(Clone)]
struct Relocation<Row> {
    row: Row,
    path: String,
    size_bytes: u64,
    tier: QualityTier,
}

struct Moved<Row> {
    target: Target,
    relocation: Relocation<Row>,
}

struct Staged {
    target: Target,
    pending: Vec<PendingReplacement>,
}

struct Finished {
    replaced_gone: bool,
    moved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Redundant(usize),
    Replaces(usize),
    Distinct,
}

impl Verdict {
    // Each held file is judged on its own: a copy of one held cut is never
    // measured by another cut's tier.
    fn of<'h, H>(candidate: &SlotCopy, held: H, profile: &QualityProfile) -> Self
    where
        H: IntoIterator<Item = &'h SlotCopy>,
    {
        let judgements: Vec<Judgement> = held
            .into_iter()
            .map(|held| settle::judgement_against(candidate, held, profile))
            .collect();
        let first = |wanted: Judgement| judgements.iter().position(|judged| *judged == wanted);
        first(Judgement::Redundant).map_or_else(
            || first(Judgement::Replaces).map_or(Self::Distinct, Self::Replaces),
            Self::Redundant,
        )
    }
}

struct Target {
    path: PathBuf,
    // The replaced file that holds the name, renamed over once its row is gone.
    over: Option<FileIdentity>,
}

impl Target {
    async fn at(path: PathBuf, replaced: Option<&Path>) -> Result<Option<Self>, ImportError> {
        Ok(match fs::identity(&path).await? {
            None => Some(Self { path, over: None }),
            Some(held) if replaced == Some(path.as_path()) => Some(Self {
                path,
                over: Some(held),
            }),
            Some(_) => None,
        })
    }
}

struct Disk {
    media: MediaType,
    roots: Vec<PathBuf>,
    home: Option<TitleFolder>,
}

impl Disk {
    fn in_home(&self, path: &Path) -> bool {
        self.home.is_some() && TitleFolder::of(self.media, path, &self.roots) == self.home
    }

    async fn copy(
        &self,
        path: &Path,
        recorded: Option<QualityTier>,
    ) -> Result<Option<SlotCopy>, ImportError> {
        if !fs::exists(path).await? {
            return Ok(None);
        }
        let size = landing::file_size(path).await?;
        let length = settle::media_length(path).await.unwrap_or_else(|err| {
            tracing::warn!(path = %path.display(), error = %err, "a video's length could not be read; it is kept as its own content");
            None
        });
        Ok(Some(SlotCopy {
            path: path.to_path_buf(),
            tier: settle::effective_tier(recorded, path),
            length,
            audio: None,
            claim: Claim::Video,
            recording: None,
            in_title_folder: self.in_home(path),
            size,
            at_slot_length: false,
            image_of_slot: false,
            heard: BTreeMap::new(),
        }))
    }

    fn destination(&self, scheme_path: &Path, siblings: &[PathBuf]) -> Option<PathBuf> {
        let home = self.home.clone()?;
        match self.media {
            MediaType::Tv => Destination::for_episode(home, siblings, scheme_path),
            MediaType::Movies | MediaType::Music => Destination::in_home(home, scheme_path),
        }
        .inspect_err(|path| {
            tracing::debug!(path = %path.display(), "no destination: the name is too long or names no file");
        })
        .ok()
        .map(|destination| destination.path().to_path_buf())
    }

    async fn stage(&self, from: &Path, target: &Target) -> Option<Vec<PendingReplacement>> {
        let staged = Move::new(from.to_path_buf(), target.path.clone());
        let staged = match target.over {
            Some(replaced) => staged.replacing(replaced),
            None => staged,
        };
        fs::stage_moves(self.roots.clone(), vec![staged])
            .await
            .inspect_err(|err| {
                tracing::warn!(path = %from.display(), error = %err, "a kept copy stays where it is: it could not be placed");
            })
            .ok()
    }

    async fn delete_copy(&self, copy: &Path, kept: &Path) -> bool {
        let duplicate = Duplicate {
            copy: copy.to_path_buf(),
            kept: kept.to_path_buf(),
        };
        fs::delete_copy_within_roots(self.roots.clone(), duplicate)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(copy = %copy.display(), error = %err, "a copy stays: it could not be deleted");
                false
            })
    }

    // Disk follows the transaction; a failed clean-up leaves an extra name for
    // the next pass, never a lost file, so it is only logged.
    async fn unlink(&self, old: &Path, kept: &Path) -> bool {
        let unlinked = self.delete_copy(old, kept).await;
        if !unlinked {
            tracing::warn!(path = %old.display(), "a settled file's old name stays");
        }
        unlinked
    }

    async fn subtitles_follow(&self, from: &Path, to: &Path) -> bool {
        fs::move_subtitles(self.roots.clone(), from.to_path_buf(), to.to_path_buf())
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(path = %from.display(), error = %err, "a subtitle of a settled video stays");
                false
            })
    }

    async fn finish_move(&self, from: &Path, to: &Path) -> bool {
        self.unlink(from, to).await && self.subtitles_follow(from, to).await
    }

    async fn undo(&self, from: &Path, staged: Option<Staged>) {
        let Some(Staged { target, pending }) = staged else {
            return;
        };
        if let Err(err) = fs::discard_replacements(pending).await {
            tracing::warn!(path = %target.path.display(), error = %err, "a staged copy stays for the orphan sweep");
        }
        if target.over.is_none() {
            self.unlink(&target.path, from).await;
        }
    }

    async fn prune(&self, gone: &[&Path]) {
        let Some(home) = &self.home else {
            return;
        };
        let emptied = place::emptied_folders(TitleLevel::of_file(self.media), &self.roots, gone);
        if let Err(err) =
            fs::prune_emptied_folders(self.roots.clone(), home.path().to_path_buf(), emptied).await
        {
            tracing::warn!(error = %err, "a folder the settle emptied stays");
        }
    }
}

struct Settle<'a, T> {
    title: T,
    storage: &'a Storage,
    profile: QualityProfile,
    disk: Disk,
    now: Timestamp,
}

impl<T> Settle<'_, T>
where
    T: Title,
{
    async fn decide(
        &self,
        claim: &T::Claim,
        file: &Path,
        held: &[(T::Row, SlotCopy)],
    ) -> Result<T::Outcome, ImportError> {
        let candidate = self.disk.copy(file, None).await?.ok_or_else(|| {
            ImportError::File(fs::FileOpError::from_io(
                file,
                io::Error::from(ErrorKind::NotFound),
            ))
        })?;
        let copies = held.iter().map(|(_row, copy)| copy);
        match Verdict::of(&candidate, copies, &self.profile) {
            Verdict::Redundant(kept) => self.remove(claim, file, &held[kept].0).await,
            Verdict::Replaces(replaced) => {
                self.replace(claim, file, candidate.tier, &held[replaced].0)
                    .await
            }
            Verdict::Distinct => self.keep(claim, file, candidate.tier).await,
        }
    }

    async fn remove(
        &self,
        claim: &T::Claim,
        file: &Path,
        kept: &T::Row,
    ) -> Result<T::Outcome, ImportError> {
        let source = display(file);
        if landing::recorded_anywhere(self.storage, &source).await? {
            tracing::info!(copy = %source, "a copy stays: the library records it");
            Ok(T::unsettled(source))
        } else if self.disk.delete_copy(file, Path::new(kept.path())).await {
            self.removed(claim, file, kept).await
        } else {
            Ok(T::unsettled(source))
        }
    }

    async fn removed(
        &self,
        claim: &T::Claim,
        file: &Path,
        kept: &T::Row,
    ) -> Result<T::Outcome, ImportError> {
        let source = display(file);
        let kept_path = Path::new(kept.path());
        let moved = self.relocation(claim, kept).await?;
        let kept_at = moved.as_ref().map_or_else(
            || kept_path.to_path_buf(),
            |moved| moved.target.path.clone(),
        );
        let mut settled = vec![CopySettled::RemovedCopy {
            copy: source.clone(),
            kept: display(&kept_at),
        }];
        settled.extend(moved.as_ref().map(|moved| CopySettled::Moved {
            from: display(kept_path),
            to: display(&moved.target.path),
        }));
        let relocations: Vec<Relocation<T::Row>> =
            moved.iter().map(|moved| moved.relocation.clone()).collect();
        let kept_at = if self
            .record(claim, Change::Relocated(&relocations), &settled)
            .await?
        {
            if moved.is_some() && self.disk.finish_move(kept_path, &kept_at).await {
                self.disk.prune(&[kept_path]).await;
            }
            kept_at
        } else {
            tracing::info!(path = %kept_path.display(), "a kept file's row changed meanwhile; it stays where it is");
            if let Some(moved) = moved {
                self.disk.unlink(&moved.target.path, kept_path).await;
            }
            let removed = [CopySettled::RemovedCopy {
                copy: source.clone(),
                kept: display(kept_path),
            }];
            let recorded = self.record(claim, Change::Relocated(&[]), &removed).await?;
            debug_assert!(recorded, "a settle that relocates nothing is never refused");
            kept_path.to_path_buf()
        };
        if self.disk.subtitles_follow(file, &kept_at).await {
            self.disk.prune(&[file]).await;
        }
        Ok(T::removed(source, display(&kept_at)))
    }

    async fn relocation(
        &self,
        claim: &T::Claim,
        row: &T::Row,
    ) -> Result<Option<Moved<T::Row>>, ImportError> {
        let path = Path::new(row.path());
        let tier = settle::effective_tier(Some(row.recorded_tier()), path);
        let Some(Staged { target, .. }) = self.place(claim, path, tier, None).await? else {
            return Ok(None);
        };
        let relocation = Relocation {
            row: row.clone(),
            path: display(&target.path),
            size_bytes: landing::file_size(&target.path).await?,
            tier,
        };
        Ok(Some(Moved { target, relocation }))
    }

    async fn place(
        &self,
        claim: &T::Claim,
        file: &Path,
        tier: QualityTier,
        replaced: Option<&Path>,
    ) -> Result<Option<Staged>, ImportError> {
        let destination = self
            .title
            .destination(&self.disk, claim, file, tier)
            .await?;
        let at_its_name = destination.as_deref() == Some(file);
        let target = match destination {
            Some(path) if !at_its_name => Target::at(path, replaced).await?,
            _ => None,
        };
        Ok(if let Some(target) = target {
            self.disk
                .stage(file, &target)
                .await
                .map(|pending| Staged { target, pending })
        } else {
            if !at_its_name {
                tracing::warn!(path = %file.display(), "a kept copy stays where it lies: it has no free name in its title's folder");
            }
            None
        })
    }

    async fn replace(
        &self,
        claim: &T::Claim,
        file: &Path,
        tier: QualityTier,
        replaced: &T::Row,
    ) -> Result<T::Outcome, ImportError> {
        let source = display(file);
        let replaced_path = Path::new(replaced.path());
        let staged = self.place(claim, file, tier, Some(replaced_path)).await?;
        let at = staged
            .as_ref()
            .map_or_else(|| file.to_path_buf(), |staged| staged.target.path.clone());
        let landing = Landing {
            path: display(&at),
            size_bytes: landed_size(&at, staged.as_ref()).await?,
            tier,
        };
        let mut settled = vec![CopySettled::Replaced {
            replaced: display(replaced_path),
            kept: landing.path.clone(),
        }];
        if staged.is_some() {
            settled.push(CopySettled::Moved {
                from: source.clone(),
                to: landing.path.clone(),
            });
        }
        let change = Change::Replaced {
            landing: &landing,
            replaced,
        };
        if self.record(claim, change, &settled).await? {
            self.finish_replacement(file, replaced_path, &at, staged)
                .await;
            let row = self.title.stored(&landing.path).await?;
            Ok(T::landed(claim, row, Some(replaced)))
        } else {
            tracing::info!(path = %replaced_path.display(), "a replaced file's row changed meanwhile; the better copy stays unrecorded");
            self.disk.undo(file, staged).await;
            Ok(T::unsettled(source))
        }
    }

    async fn finish_replacement(
        &self,
        file: &Path,
        replaced: &Path,
        at: &Path,
        staged: Option<Staged>,
    ) {
        let finished = match staged {
            None => Some(Finished {
                replaced_gone: self.disk.unlink(replaced, at).await,
                moved: false,
            }),
            Some(Staged { target, pending }) => match target.over {
                None => Some(Finished {
                    replaced_gone: self.disk.unlink(replaced, at).await,
                    moved: self.disk.finish_move(file, at).await,
                }),
                Some(_) => match fs::commit_replacements(pending).await {
                    Ok(()) => Some(Finished {
                        replaced_gone: true,
                        moved: self.disk.finish_move(file, at).await,
                    }),
                    Err(err) => {
                        tracing::warn!(path = %at.display(), error = %err, "a better copy could not take its replaced file's name; its source stays");
                        None
                    }
                },
            },
        };
        if let Some(finished) = finished {
            if finished.replaced_gone && self.disk.subtitles_follow(replaced, at).await {
                self.disk.prune(&[replaced]).await;
            }
            if finished.moved {
                self.disk.prune(&[file]).await;
            }
        }
    }

    async fn keep(
        &self,
        claim: &T::Claim,
        file: &Path,
        tier: QualityTier,
    ) -> Result<T::Outcome, ImportError> {
        if self.disk.in_home(file) {
            return self.record_kept(claim, file, tier, None).await;
        }
        match self.place(claim, file, tier, None).await? {
            Some(Staged { target, .. }) => {
                self.record_kept(claim, &target.path, tier, Some(file))
                    .await
            }
            None => self.record_kept(claim, file, tier, None).await,
        }
    }

    async fn record_kept(
        &self,
        claim: &T::Claim,
        at: &Path,
        tier: QualityTier,
        moved_from: Option<&Path>,
    ) -> Result<T::Outcome, ImportError> {
        let landing = Landing {
            path: display(at),
            size_bytes: landing::file_size(at).await?,
            tier,
        };
        let settled: Vec<CopySettled> = moved_from
            .map(|from| CopySettled::Moved {
                from: display(from),
                to: landing.path.clone(),
            })
            .into_iter()
            .collect();
        let recorded = self.record(claim, Change::Kept(&landing), &settled).await?;
        debug_assert!(
            recorded,
            "a settle that replaces and relocates nothing is never refused"
        );
        if let Some(from) = moved_from
            && self.disk.finish_move(from, at).await
        {
            self.disk.prune(&[from]).await;
        }
        let row = self.title.stored(&landing.path).await?;
        Ok(T::landed(claim, row, None))
    }

    async fn follow(&self, claim: &T::Claim, row: T::Row) -> Result<T::Row, ImportError> {
        if self.disk.in_home(Path::new(row.path())) {
            return Ok(row);
        }
        let Some(Moved { target, relocation }) = self.relocation(claim, &row).await? else {
            return Ok(row);
        };
        let from = Path::new(row.path());
        let settled = [CopySettled::Moved {
            from: display(from),
            to: relocation.path.clone(),
        }];
        if self
            .record(claim, Change::Relocated(&[relocation]), &settled)
            .await?
        {
            if self.disk.finish_move(from, &target.path).await {
                self.disk.prune(&[from]).await;
            }
            self.title.stored(&display(&target.path)).await
        } else {
            self.disk.unlink(&target.path, from).await;
            Ok(row)
        }
    }

    async fn record(
        &self,
        claim: &T::Claim,
        change: Change<'_, T::Row>,
        settled: &[CopySettled],
    ) -> Result<bool, ImportError> {
        self.title.record(claim, change, settled, self.now).await
    }
}

/// Whether the video at `path` lies in one of Plex's local-extras folders
/// (`Extras`, `Featurettes`, `Trailers`, …), which the settle never touches.
#[must_use]
pub fn is_extra(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .and_then(|folder| folder.to_str())
        .is_some_and(|folder| {
            EXTRAS_FOLDERS
                .iter()
                .any(|extras| extras.eq_ignore_ascii_case(folder))
        })
}

/// The tier a video file adopted where it lies is recorded at: its effective
/// tier, or [`QualityTier::Unknown`] when it lies in a Plex extras folder.
#[must_use]
pub fn adopted_tier(path: &Path) -> QualityTier {
    if is_extra(path) {
        QualityTier::Unknown
    } else {
        settle::effective_tier(None, path)
    }
}

async fn landed_size(at: &Path, staged: Option<&Staged>) -> Result<u64, ImportError> {
    match staged.and_then(|Staged { target, pending }| {
        target
            .over
            .and_then(|_replaced| pending.iter().find(|each| each.lands_at(&target.path)))
    }) {
        Some(pending) => Ok(pending.size_bytes()),
        None => landing::file_size(at).await,
    }
}

fn display(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use cider_core::{
        EpisodeFile, MediaType, ProfileLanguage, QualityProfile, QualityTier, SeriesStatus, TvdbId,
    };
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        HeldEpisodeFile, NewEpisode, NewEpisodeFile, NewQualityProfile, NewRootFolder, NewSeason,
        NewSeries, Storage,
    };

    use crate::place::{Destination, TitleFolder};

    use super::{episode_better_copy, is_extra, season_files};

    // B's files are newer than A's, and both folders hold two of the season's
    // episodes: the tie goes to the folder of the season's first episode.
    #[tokio::test]
    async fn a_season_file_counts_once_per_episode_in_episode_order() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (series_id, [e1, e2, e3, e4]) = season_of_four(&storage).await;
        let double = "/data/tv/Show/Season 1/Show - S01E01-E02.mkv";
        let third = "/data/tv/Show/Season 01/Show - S01E03.mkv";
        let fourth = "/data/tv/Show/Season 01/Show - S01E04.mkv";
        record(&storage, double, 100, &[e1, e2]).await;
        record(&storage, third, 200, &[e3]).await;
        record(&storage, fourth, 300, &[e4]).await;

        let siblings = season_files(&storage, series_id, 1)
            .await
            .expect("season files");
        let home = TitleFolder::of(MediaType::Tv, Path::new(double), &["/data/tv"]).expect("home");
        let destination = Destination::for_episode(
            home,
            &siblings,
            Path::new("/data/tv/Show/Season 01/Show - S01E05.mkv"),
        )
        .expect("destination");
        assert_eq!(
            (
                [double, double, third, fourth].map(PathBuf::from).to_vec(),
                Path::new("/data/tv/Show/Season 1/Show - S01E05.mkv"),
            ),
            (siblings, destination.path()),
            "each file once per episode it backs, in episode order; the tie keeps season 1's folder",
        );
        storage.close().await;
    }

    #[test]
    fn a_video_in_a_plex_extras_folder_is_an_extra() {
        for (path, extra) in [
            ("/movies/Heat (1995)/Extras/Making of.mkv", true),
            ("/movies/Heat (1995)/behind the scenes/Robbery.mkv", true),
            ("/movies/Heat (1995)/Trailers/Heat.mkv", true),
            ("/movies/Heat (1995)/Heat.mkv", false),
            ("/movies/Extras (2009)/Extras.mkv", false),
            ("/tv/Show/Season 01/Show - S01E01.mkv", false),
        ] {
            assert_eq!(extra, is_extra(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn an_episode_is_weighed_by_the_files_that_back_it_alone() {
        let order = [
            QualityTier::WebDl2160p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
        ];
        let profile = QualityProfile {
            name: "4K".to_owned(),
            media_type: MediaType::Tv,
            allowed: order.iter().copied().collect(),
            preferred_order: order.to_vec(),
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl2160p,
            language: ProfileLanguage::Any,
        };
        let held = |id, name: &str, quality, episodes: &[i64]| HeldEpisodeFile {
            file: EpisodeFile {
                id,
                path: format!("/data/tv/Show/Season 01/{name}"),
                size_bytes: 1,
                quality,
                parsed: None,
                imported_at: at(1),
                grab_id: None,
            },
            episodes: episodes.iter().copied().collect(),
        };
        let files = [
            held(
                1,
                "Show - S01E01-E02 - WEBDL-1080p.mkv",
                Some(QualityTier::WebDl1080p),
                &[1, 2],
            ),
            held(
                2,
                "Show - S01E02 - WEBDL-2160p.mkv",
                Some(QualityTier::WebDl2160p),
                &[2],
            ),
            held(3, "Show - S01E03.mkv", None, &[3]),
        ];

        assert_eq!(
            [
                Some(
                    profile
                        .better_copy(QualityTier::WebDl1080p)
                        .expect("a 4K copy is better than WEB-DL 1080p")
                ),
                None,
                None,
                None,
            ],
            [1, 2, 3, 4].map(|episode| episode_better_copy(&profile, &files, episode)),
            "E1 may take a copy better than the shared 1080p file; E2 holds its own 4K file at \
             the cutoff; E3's file is of no tier the profile ranks; E4 holds nothing",
        );
    }

    async fn season_of_four(storage: &Storage) -> (i64, [i64; 4]) {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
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
            .create(&NewSeries {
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
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let mut episodes = [0; 4];
        for (number, id) in (1..).zip(&mut episodes) {
            *id = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: None,
                    aired_at: None,
                    monitored: true,
                })
                .await
                .expect("episode")
                .id;
        }
        (series.id, episodes)
    }

    async fn record(storage: &Storage, path: &str, imported_at: i64, episodes: &[i64]) {
        let file = storage
            .episode_files()
            .create(&NewEpisodeFile {
                path: path.to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(imported_at),
                grab_id: None,
            })
            .await
            .expect("file row");
        storage
            .episode_files()
            .attach(file.id, episodes)
            .await
            .expect("attach");
    }
}
