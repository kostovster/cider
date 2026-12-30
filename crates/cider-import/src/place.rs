//! Placing a file into its title: the title's folder, the file's destination
//! there, and the move that lands a track's file with its row.

use std::cmp::Reverse;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use cider_core::{EpisodeFile, MediaType, QualityTier, RootFolder, Series, TrackFile};
use cider_storage::{NewTrackFile, Storage};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::fs::moves::Move;
use crate::fs::prune::EmptiedFolder;
use crate::fs::{self, FileOpError};
use crate::music::tags::TitleTags;
use crate::{held, landing};

// Folders below a root that name a title: a series, then an artist and album.
const SERIES_TITLE_DEPTH: usize = 1;
const ALBUM_TITLE_DEPTH: usize = 2;
// The component a movie file's own name takes below its folder.
const FILE_NAME_COMPONENTS: usize = 1;

// An album folder's parent, the artist folder, lies strictly inside its root.
const _: () = assert!(1 < ALBUM_TITLE_DEPTH);

/// The title whose own folder a library delete prunes up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleLevel {
    Movie,
    Series,
    Album,
    /// The artist folder holding its album folders.
    Artist,
}

impl TitleLevel {
    /// The level of a delete of one file of `media`.
    #[must_use]
    pub const fn of_file(media: MediaType) -> Self {
        match media {
            MediaType::Movies => Self::Movie,
            MediaType::Tv => Self::Series,
            MediaType::Music => Self::Album,
        }
    }

    const fn media(self) -> MediaType {
        match self {
            Self::Movie => MediaType::Movies,
            Self::Series => MediaType::Tv,
            Self::Album | Self::Artist => MediaType::Music,
        }
    }

    fn top<R>(self, path: &Path, roots: &[R]) -> Option<PathBuf>
    where
        R: AsRef<Path>,
    {
        // A movie's featurette in an extras folder is stepped over as a disc
        // folder is, so every file of one movie prunes up to the movie's folder.
        let titled = match self {
            Self::Movie if held::is_extra(path) => path.parent(),
            Self::Movie | Self::Series | Self::Album | Self::Artist => Some(path),
        };
        titled
            .and_then(|named| TitleFolder::of(self.media(), named, roots))
            .and_then(|folder| match self {
                Self::Artist => folder.0.parent().map(Path::to_path_buf),
                Self::Movie | Self::Series | Self::Album => Some(folder.0),
            })
    }
}

/// The folder a title's files live in, strictly inside a library root.
///
/// It is a movie file's own folder (the one above it for a disc folder such as
/// `CD2`), a series' `<root>/<series>`, an album's `<root>/<artist>/<album>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TitleFolder(PathBuf);

impl TitleFolder {
    /// The title folder of the file at `path` under the longest of `roots`
    /// holding it; `None` when it lies under no root or too shallow under it.
    #[must_use]
    pub fn of<R>(media: MediaType, path: &Path, roots: &[R]) -> Option<Self>
    where
        R: AsRef<Path>,
    {
        let root = deepest_holding(roots.iter().map(AsRef::as_ref), |root| *root, path)?;
        let below: Vec<Component<'_>> = path.strip_prefix(root).ok()?.components().collect();
        let depth = NonZeroUsize::new(match media {
            MediaType::Movies => movie_depth(&below)?,
            MediaType::Tv => SERIES_TITLE_DEPTH,
            MediaType::Music => ALBUM_TITLE_DEPTH,
        })?
        .get();
        let plain = below
            .iter()
            .all(|component| matches!(component, Component::Normal(_)));
        (plain && depth < below.len()).then(|| {
            Self(
                below[..depth]
                    .iter()
                    .fold(root.to_path_buf(), |folder, part| folder.join(part)),
            )
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

/// Where a placed file lands: its title folder and, inside it, its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    home: TitleFolder,
    path: PathBuf,
}

impl Destination {
    /// The file name of `scheme_path`, the naming scheme's path for the file,
    /// directly in `home`.
    ///
    /// # Errors
    /// The path in `home` when it is over the length limit, or `scheme_path`
    /// when it names no file.
    pub fn in_home(home: TitleFolder, scheme_path: &Path) -> Result<Self, PathBuf> {
        match scheme_path.file_name().map(|name| home.path().join(name)) {
            Some(path) if fs::path_within_limit(&path) => Ok(Self { home, path }),
            Some(overlong) => Err(overlong),
            None => Err(scheme_path.to_path_buf()),
        }
    }

    /// An episode's destination in `home`: the season folder most of its
    /// season's `siblings` outside an extras folder lie in, else the season
    /// folder `scheme_path` names.
    ///
    /// # Errors
    /// The path too long, or `scheme_path` when it names no file or season.
    pub fn for_episode<P>(
        home: TitleFolder,
        siblings: &[P],
        scheme_path: &Path,
    ) -> Result<Self, PathBuf>
    where
        P: AsRef<Path>,
    {
        let used: Vec<PathBuf> = siblings
            .iter()
            .map(AsRef::as_ref)
            .filter(|sibling| !held::is_extra(sibling))
            .filter_map(Path::parent)
            .filter(|folder| folder.parent() == Some(home.path()) || *folder == home.path())
            .map(Path::to_path_buf)
            .collect();
        let season = most_held(&used).cloned().or_else(|| {
            scheme_path
                .parent()
                .and_then(Path::file_name)
                .map(|season| home.path().join(season))
        });
        match season.zip(scheme_path.file_name()) {
            Some((season, name)) if fs::path_within_limit(&season.join(name)) => Ok(Self {
                home,
                path: season.join(name),
            }),
            Some((season, name)) => Err(season.join(name)),
            None => Err(scheme_path.to_path_buf()),
        }
    }

    pub(crate) fn named_as(&self, path: &Path) -> Result<Self, PathBuf> {
        Self::in_home(self.home.clone(), path)
    }

    pub(crate) fn home(&self) -> &Path {
        self.home.path()
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Where a placed track file comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A download's file at `source`, which stays where it is for its client;
    /// a new row records it on the track `track_id`, linked to `grab_id`.
    Download {
        source: PathBuf,
        grab_id: Option<i64>,
        track_id: i64,
    },
    /// A recorded library file, as the caller read its row: the file moves from
    /// the row's path, the row moves with it and the old name goes.
    Library(TrackFile),
}

/// One track file to place: where it comes from, its destination, the tier its
/// row records and the tags it takes, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    origin: Origin,
    destination: Destination,
    tier: QualityTier,
    retag: Option<TitleTags>,
}

impl Placement {
    #[must_use]
    pub const fn new(origin: Origin, destination: Destination, tier: QualityTier) -> Self {
        Self {
            origin,
            destination,
            tier,
            retag: None,
        }
    }

    /// The same placement landing a copy tagged with `tags`.
    #[must_use]
    pub fn retagged(self, tags: TitleTags) -> Self {
        Self {
            retag: Some(tags),
            ..self
        }
    }

    fn source(&self) -> PathBuf {
        match &self.origin {
            Origin::Download { source, .. } => source.clone(),
            Origin::Library(row) => PathBuf::from(&row.path),
        }
    }
}

/// How a placement ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placed {
    /// The file lies at `path` and its row records it there.
    Landed { path: PathBuf, size_bytes: u64 },
    /// The library row was no longer the one the caller read; the new name was
    /// removed and the source stays.
    RowChanged,
}

/// The root of `media` among `roots` holding `path` with the most path
/// components, matched on whole components (`/lib/tv` holds no
/// `/lib/tvshows/x.mkv`); `None` when no root of `media` holds it.
#[must_use]
pub fn owning_root<'roots>(
    roots: &'roots [RootFolder],
    media: MediaType,
    path: &Path,
) -> Option<&'roots RootFolder> {
    deepest_holding(
        roots.iter().filter(|root| root.media_type == media),
        |root| Path::new(&root.path),
        path,
    )
}

/// The title folder holding the most of a title's kept files, given oldest
/// recorded first; a tie goes to the folder of the oldest. `None` with no kept
/// file under a root.
#[must_use]
pub fn home_of<P, R>(media: MediaType, kept_oldest_first: &[P], roots: &[R]) -> Option<TitleFolder>
where
    P: AsRef<Path>,
    R: AsRef<Path>,
{
    let folders: Vec<TitleFolder> = kept_oldest_first
        .iter()
        .filter_map(|kept| TitleFolder::of(media, kept.as_ref(), roots))
        .collect();
    most_held(&folders).cloned()
}

/// The title folder of `series` among `roots`, the one holding most of its
/// recorded files.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub(crate) async fn series_home(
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
    Ok(home_of(MediaType::Tv, &paths, roots))
}

/// The recorded files of season `season` of the series `series_id`.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub(crate) async fn season_files(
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

/// Land one placement inside `roots`: stage the file at its destination, record
/// its row there, then, for a library file, unlink its old name and prune the
/// folders it emptied.
///
/// # Errors
/// [`ImportError::File`] when the move fails, having staged nothing;
/// [`ImportError::Storage`] when the row write fails, after the new name has
/// been removed. A failed clean-up afterwards is only logged.
pub async fn place_one(
    storage: &Storage,
    roots: Vec<PathBuf>,
    placement: Placement,
    now: Timestamp,
) -> Result<Placed, ImportError> {
    let source = placement.source();
    let Placement {
        origin,
        destination,
        tier,
        retag,
    } = placement;
    let to = destination.path.clone();
    let staged = Move::new(source.clone(), to.clone());
    let staged = match retag {
        Some(tags) => staged.retagged(tags),
        None => staged,
    };
    fs::moves::stage_moves(roots.clone(), vec![staged]).await?;
    let size_bytes = landing::file_size(&to).await?;
    match record(storage, &origin, &to, size_bytes, tier, now).await {
        Ok(true) => {
            if matches!(origin, Origin::Library(_))
                && let Err(err) = finish_library_move(roots, &source, &destination).await
            {
                tracing::warn!(source = %source.display(), error = %err, "a placed file's old name or emptied folder stays");
            }
            Ok(Placed::Landed {
                path: to,
                size_bytes,
            })
        }
        unrecorded => {
            if let Err(err) = fs::delete::delete_within_roots(roots, vec![to.clone()]).await {
                tracing::warn!(path = %to.display(), error = %err, "a placed file its row did not take stays");
            }
            unrecorded.map(|_moved| Placed::RowChanged)
        }
    }
}

/// Delete library files and the folders they leave empty.
///
/// Every file in `paths` goes only when every one lies in one of `roots`, a
/// video's with the subtitles cider made of it; then each folder left holding
/// nothing at all goes, up to the title's own folder at `level`, never a root.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] before any file goes, or the first failed
/// removal's error; a subtitle or folder that cannot be removed is only logged.
pub async fn delete_from_library(
    level: TitleLevel,
    roots: Vec<PathBuf>,
    paths: Vec<PathBuf>,
) -> Result<(), FileOpError> {
    let emptied = emptied_folders(level, &roots, &paths);
    fs::delete::delete_within_roots(roots.clone(), paths.clone()).await?;
    if !matches!(level.media(), MediaType::Music)
        && let Err(err) = fs::own_subtitles::drop_orphaned_subtitles(roots.clone(), paths).await
    {
        tracing::warn!(error = %err, "a subtitle cider made of a deleted video stays");
    }
    if let Err(err) = fs::prune::prune_empty_folders(roots, emptied).await {
        tracing::warn!(error = %err, "a folder the delete emptied stays");
    }
    Ok(())
}

/// The folder each file `gone` left, with the topmost folder a prune may remove
/// at `level`; a file whose title folder `roots` do not hold names none.
pub(crate) fn emptied_folders<P>(
    level: TitleLevel,
    roots: &[PathBuf],
    gone: &[P],
) -> Vec<EmptiedFolder>
where
    P: AsRef<Path>,
{
    gone.iter()
        .map(AsRef::as_ref)
        .filter_map(|path| {
            path.parent()
                .zip(level.top(path, roots))
                .map(|(folder, top)| EmptiedFolder::new(folder.to_path_buf(), top))
        })
        .collect()
}

/// The longest of `roots` holding `path`; `None` when none does.
pub(crate) fn root_of<'roots>(path: &Path, roots: &'roots [PathBuf]) -> Option<&'roots Path> {
    deepest_holding(roots.iter().map(PathBuf::as_path), |root| *root, path)
}

fn deepest_holding<I, T, F>(items: I, path_of: F, path: &Path) -> Option<T>
where
    I: IntoIterator<Item = T>,
    F: Fn(&T) -> &Path,
{
    items
        .into_iter()
        .filter(|item| path.starts_with(path_of(item)))
        .max_by_key(|item| path_of(item).components().count())
}

fn movie_depth(below: &[Component<'_>]) -> Option<usize> {
    let depth = below.len().checked_sub(FILE_NAME_COMPONENTS)?;
    let in_part = 1 < depth
        && below
            .get(depth.strict_sub(1))
            .and_then(|folder| folder.as_os_str().to_str())
            .is_some_and(|folder| cider_parser::is_part_folder(folder, MediaType::Movies));
    Some(if in_part { depth.strict_sub(1) } else { depth })
}

// The most frequent of `items`, the earliest on a tie.
fn most_held<T>(items: &[T]) -> Option<&T>
where
    T: Eq,
{
    items
        .iter()
        .enumerate()
        .map(|(first, item)| {
            (
                items.iter().filter(|other| *other == item).count(),
                first,
                item,
            )
        })
        .min_by_key(|(count, first, _item)| (Reverse(*count), *first))
        .map(|(_count, _first, item)| item)
}

// `true` when the row now records the file at `to`.
async fn record(
    storage: &Storage,
    origin: &Origin,
    to: &Path,
    size_bytes: u64,
    tier: QualityTier,
    now: Timestamp,
) -> Result<bool, ImportError> {
    let path = to.display().to_string();
    let quality = tier.is_classified().then_some(tier);
    let recorded = match origin {
        Origin::Library(row) => {
            storage
                .track_files()
                .relocate(row, &path, size_bytes, quality)
                .await
        }
        Origin::Download {
            grab_id, track_id, ..
        } => {
            let file = NewTrackFile {
                track_id: *track_id,
                path,
                size_bytes,
                quality,
                parsed: None,
                imported_at: now,
                grab_id: *grab_id,
            };
            storage
                .track_files()
                .record_landed(&[file], None)
                .await
                .map(|()| true)
        }
    };
    recorded.map_err(ImportError::from)
}

// The move never lands on its source's own name (a held destination is refused),
// so the old name is never the moved file's only one.
async fn finish_library_move(
    roots: Vec<PathBuf>,
    source: &Path,
    destination: &Destination,
) -> Result<(), ImportError> {
    fs::delete::delete_within_roots(roots.clone(), vec![source.to_path_buf()]).await?;
    let emptied = source
        .parent()
        .zip(TitleFolder::of(MediaType::Music, source, &roots))
        .map(|(folder, top)| EmptiedFolder::new(folder.to_path_buf(), top.0));
    match emptied {
        Some(emptied) => {
            fs::prune::prune_emptied_folders(roots, destination.home.0.clone(), vec![emptied])
                .await
                .map_err(ImportError::from)
        }
        None => Ok(()),
    }
}

#[cfg(test)]
mod test;
