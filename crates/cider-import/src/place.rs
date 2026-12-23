//! Placing a file into its title: the title's folder, the file's destination
//! there, and the move that lands a track's file with its row.

use std::cmp::Reverse;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use cider_core::{MediaType, QualityTier, RootFolder, TrackFile};
use cider_storage::{NewTrackFile, Storage};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::fs::{self, EmptiedFolder, FileOpError, Move};
use crate::landing;
use crate::music::tags::TitleTags;
use crate::settle;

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
            Self::Movie if settle::video::is_extra(path) => path.parent(),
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
            .filter(|sibling| !settle::video::is_extra(sibling))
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
    fs::stage_moves(roots.clone(), vec![staged]).await?;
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
            if let Err(err) = fs::delete_within_roots(roots, vec![to.clone()]).await {
                tracing::warn!(path = %to.display(), error = %err, "a placed file its row did not take stays");
            }
            unrecorded.map(|_moved| Placed::RowChanged)
        }
    }
}

/// Delete library files and the folders they leave empty.
///
/// Every file in `paths` goes only when every one lies in one of `roots`; then
/// each folder left holding nothing at all goes, up to the title's own folder
/// at `level`, never a root.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] before any file goes, or the first failed
/// removal's error; a folder that cannot be removed is only logged.
pub async fn delete_from_library(
    level: TitleLevel,
    roots: Vec<PathBuf>,
    paths: Vec<PathBuf>,
) -> Result<(), FileOpError> {
    let emptied = emptied_folders(level, &roots, &paths);
    fs::delete_within_roots(roots.clone(), paths).await?;
    if let Err(err) = fs::prune_empty_folders(roots, emptied).await {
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
    fs::delete_within_roots(roots.clone(), vec![source.to_path_buf()]).await?;
    let emptied = source
        .parent()
        .zip(TitleFolder::of(MediaType::Music, source, &roots))
        .map(|(folder, top)| EmptiedFolder::new(folder.to_path_buf(), top.0));
    match emptied {
        Some(emptied) => {
            fs::prune_emptied_folders(roots, destination.home.0.clone(), vec![emptied])
                .await
                .map_err(ImportError::from)
        }
        None => Ok(()),
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::{Path, PathBuf};

    use cider_core::{GrabTargetKind, MediaType, QualityTier, RootFolder, TrackFile};
    use cider_storage::test_util::{TestStorage, at, seed_title, storage};
    use cider_storage::{GrabTarget, NewTrack, NewTrackFile, Storage};
    use lofty::file::TaggedFileExt as _;
    use lofty::prelude::Accessor as _;
    use tempfile::TempDir;

    use crate::audio_fixtures;
    use crate::music::tags::{SourceRelease, TitleTags};

    use super::{
        Destination, Origin, Placed, Placement, TitleFolder, TitleLevel, delete_from_library,
        home_of, owning_root, place_one,
    };

    const ALBUM_ID: i64 = 9;

    #[test]
    fn a_title_folder_is_the_movie_folder_the_series_folder_or_the_album_folder() {
        let roots = [PathBuf::from("/media/movies"), PathBuf::from("/media")];
        let of = |media, path: &str| {
            TitleFolder::of(media, Path::new(path), &roots)
                .map(|folder| folder.path().to_path_buf())
        };

        assert_eq!(
            vec![
                Some(PathBuf::from("/media/movies/Heat (1995)")),
                None,
                Some(PathBuf::from("/media/Show")),
                Some(PathBuf::from("/media/Artist/Album")),
                None,
                None,
            ],
            vec![
                of(MediaType::Movies, "/media/movies/Heat (1995)/Heat.mkv"),
                of(MediaType::Movies, "/media/movies/Heat.mkv"),
                of(MediaType::Tv, "/media/Show/Season 01/e.mkv"),
                of(MediaType::Music, "/media/Artist/Album/CD1/01.flac"),
                of(MediaType::Music, "/media/Artist/01.flac"),
                of(MediaType::Music, "/elsewhere/Artist/Album/01.flac"),
            ],
            "the longest root decides, and a file too shallow under it has no title folder",
        );
    }

    #[test]
    fn a_movie_part_in_a_disc_folder_takes_the_movie_folder_above_it() {
        let roots = [PathBuf::from("/movies")];
        let of = |path: &str| {
            TitleFolder::of(MediaType::Movies, Path::new(path), &roots)
                .map(|folder| folder.path().to_path_buf())
        };

        assert_eq!(
            vec![
                Some(PathBuf::from("/movies/Heat (1995)")),
                Some(PathBuf::from("/movies/Heat (1995)")),
                Some(PathBuf::from("/movies/CD1")),
                Some(PathBuf::from("/movies/Deathly Hallows/Part 1")),
            ],
            vec![
                of("/movies/Heat (1995)/CD2/Heat.mkv"),
                of("/movies/Heat (1995)/Disc 1/Heat.mkv"),
                of("/movies/CD1/Heat.mkv"),
                of("/movies/Deathly Hallows/Part 1/Hallows.mkv"),
            ],
            "a disc folder is stepped over while a folder stays above it; `Part 1` is a title",
        );
    }

    #[test]
    fn home_is_the_title_folder_holding_most_kept_files() {
        let roots = [PathBuf::from("/music")];
        let kept = [
            "/music/Artist/Album (2003)/01.flac",
            "/music/Artist/Album/02.flac",
            "/music/Artist/Album/03.flac",
            "/music/Artist/Album (2003)/CD2/01.flac",
            "/music/Artist/Album/04.flac",
        ];

        assert_eq!(
            Some(PathBuf::from("/music/Artist/Album")),
            home_of(MediaType::Music, &kept, &roots).map(|home| home.path().to_path_buf()),
            "three kept files outweigh two, whichever came first",
        );
    }

    #[test]
    fn a_tie_takes_the_folder_recorded_first() {
        let roots = [PathBuf::from("/music")];
        let kept = [
            "/music/Artist/Album (2003)/01.flac",
            "/music/Artist/Album/02.flac",
            "/music/Artist/Album/03.flac",
            "/music/Artist/Album (2003)/04.flac",
        ];

        assert_eq!(
            (Some(PathBuf::from("/music/Artist/Album (2003)")), None),
            (
                home_of(MediaType::Music, &kept, &roots).map(|home| home.path().to_path_buf()),
                home_of::<&str, PathBuf>(MediaType::Music, &[], &roots),
            ),
            "two against two goes to the oldest file's folder; no kept file, no home",
        );
    }

    #[test]
    fn owning_root_picks_the_longest_matching_prefix() {
        let outer = root_folder(1, "/lib", MediaType::Tv);
        let inner = root_folder(2, "/lib/tv", MediaType::Tv);
        let owner = |roots: &[RootFolder]| {
            owning_root(roots, MediaType::Tv, Path::new("/lib/tv/show/ep.mkv"))
                .map(|found| found.id)
        };

        assert_eq!(
            (Some(2), Some(2)),
            (
                owner(&[outer.clone(), inner.clone()]),
                owner(&[inner, outer]),
            ),
            "the inner root, whichever is listed first",
        );
    }

    #[test]
    fn owning_root_ignores_a_root_of_another_media_type() {
        let roots = [root_folder(1, "/lib", MediaType::Tv)];

        assert_eq!(
            None,
            owning_root(&roots, MediaType::Movies, Path::new("/lib/movie/x.mkv"))
        );
    }

    #[test]
    fn owning_root_respects_component_boundaries() {
        let roots = [root_folder(1, "/lib/tv", MediaType::Tv)];
        let owner =
            |path: &str| owning_root(&roots, MediaType::Tv, Path::new(path)).map(|found| found.id);

        assert_eq!(
            (Some(1), None),
            (owner("/lib/tv/x.mkv"), owner("/lib/tvshows/x.mkv")),
        );
    }

    #[test]
    fn an_episode_goes_to_the_season_folder_its_siblings_use() {
        let roots = [PathBuf::from("/tv")];
        let home = TitleFolder::of(MediaType::Tv, Path::new("/tv/Show/x.mkv"), &roots)
            .expect("a series folder");
        let scheme = Path::new("/tv/Show/Season 01/Show - S01E03 WEBDL-1080p.mkv");
        let siblings = ["/tv/Show/S1/Show.S01E01.mkv", "/tv/Show/S1/Show.S01E02.mkv"];

        assert_eq!(
            (
                PathBuf::from("/tv/Show/S1/Show - S01E03 WEBDL-1080p.mkv"),
                PathBuf::from("/tv/Show/Season 01/Show - S01E03 WEBDL-1080p.mkv"),
            ),
            (
                Destination::for_episode(home.clone(), &siblings, scheme)
                    .expect("a destination")
                    .path()
                    .to_path_buf(),
                Destination::for_episode::<&str>(home, &[], scheme)
                    .expect("a destination")
                    .path()
                    .to_path_buf(),
            ),
            "the folder its season already uses wins over the scheme's season folder",
        );
    }

    #[test]
    fn an_episode_never_goes_to_an_extras_folder() {
        let roots = [PathBuf::from("/tv")];
        let home = TitleFolder::of(MediaType::Tv, Path::new("/tv/Show/x.mkv"), &roots)
            .expect("a series folder");
        let scheme = Path::new("/tv/Show/Season 01/Show - S01E03 WEBDL-1080p.mkv");
        let extras = ["/tv/Show/Extras/S01E01.mkv", "/tv/Show/Extras/S01E02.mkv"];
        let lands = |siblings: &[&str]| {
            Destination::for_episode(home.clone(), siblings, scheme)
                .expect("a destination")
                .path()
                .to_path_buf()
        };

        assert_eq!(
            (
                PathBuf::from("/tv/Show/Season 01/Show - S01E03 WEBDL-1080p.mkv"),
                PathBuf::from("/tv/Show/S1/Show - S01E03 WEBDL-1080p.mkv"),
            ),
            (
                lands(&extras),
                lands(&[extras[0], extras[1], "/tv/Show/S1/Show.S01E04.mkv"]),
            ),
            "a season's extras name no season folder, however many they are",
        );
    }

    #[tokio::test]
    async fn a_library_file_placed_home_moves_its_row_and_its_old_folder_goes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = TempDir::new().expect("root");
        let copy_folder = root.path().join("Artist/Album [copy]");
        let source = copy_folder.join("02 Song.flac");
        write(&source, b"audio bytes");
        write(&copy_folder.join("album.nfo"), b"notes");
        let row = recorded_track_file(&storage, &source).await;
        let destination = album_destination(&root);
        let to = destination.path().to_path_buf();

        let placed = place_one(
            &storage,
            vec![root.path().to_path_buf()],
            Placement::new(Origin::Library(row.clone()), destination, QualityTier::Flac),
            at(2_000),
        )
        .await
        .expect("the placement lands");

        assert_eq!(
            (
                Placed::Landed {
                    path: to.clone(),
                    size_bytes: 11,
                },
                Some(to.display().to_string()),
                false,
                true,
            ),
            (
                placed,
                storage
                    .track_files()
                    .by_id(row.id)
                    .await
                    .expect("by_id")
                    .map(|file| file.path),
                copy_folder.exists(),
                to.with_file_name("album.nfo").exists(),
            ),
            "the row follows the file, the old name and its folder go, the leftover moves home",
        );
    }

    #[tokio::test]
    async fn a_download_placed_into_its_title_is_recorded_and_the_download_stays() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = TempDir::new().expect("root");
        let downloads = TempDir::new().expect("downloads");
        let source = downloads.path().join("Release/02 Song.flac");
        write(&source, b"audio bytes");
        let track_id = seed_track(&storage).await;
        let destination = album_destination(&root);
        let to = destination.path().to_path_buf();

        place_one(
            &storage,
            vec![root.path().to_path_buf()],
            Placement::new(
                Origin::Download {
                    source: source.clone(),
                    grab_id: None,
                    track_id,
                },
                destination,
                QualityTier::Flac,
            ),
            at(2_000),
        )
        .await
        .expect("the placement lands");

        assert_eq!(
            (true, vec![to.display().to_string()]),
            (
                source.exists(),
                storage
                    .track_files()
                    .by_track(track_id)
                    .await
                    .expect("by_track")
                    .into_iter()
                    .map(|file| file.path)
                    .collect::<Vec<_>>(),
            ),
            "the download keeps its file for its client and the library records the new one",
        );
    }

    #[tokio::test]
    async fn a_placement_whose_row_changed_removes_its_new_name_and_keeps_the_source() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = TempDir::new().expect("root");
        let source = root.path().join("Artist/Album [copy]/02 Song.flac");
        write(&source, b"audio bytes");
        let row = recorded_track_file(&storage, &source).await;
        let stale = TrackFile {
            grab_id: Some(99),
            ..row
        };
        let destination = album_destination(&root);
        let to = destination.path().to_path_buf();

        let placed = place_one(
            &storage,
            vec![root.path().to_path_buf()],
            Placement::new(Origin::Library(stale), destination, QualityTier::Flac),
            at(2_000),
        )
        .await
        .expect("the placement ends");

        assert_eq!(
            (Placed::RowChanged, false, true),
            (placed, to.exists(), source.exists()),
            "nothing is left at the destination and the source stays",
        );
    }

    #[tokio::test]
    async fn a_placement_whose_old_name_cannot_be_removed_still_lands() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = TempDir::new().expect("root");
        let elsewhere = TempDir::new().expect("outside every root");
        let source = elsewhere.path().join("02 Song.flac");
        write(&source, b"audio bytes");
        let row = recorded_track_file(&storage, &source).await;
        let destination = album_destination(&root);
        let to = destination.path().to_path_buf();

        let placed = place_one(
            &storage,
            vec![root.path().to_path_buf()],
            Placement::new(Origin::Library(row), destination, QualityTier::Flac),
            at(2_000),
        )
        .await
        .expect("the placement lands");

        assert_eq!(
            (
                Placed::Landed {
                    path: to.clone(),
                    size_bytes: 11
                },
                true
            ),
            (placed, source.exists()),
            "an old name outside the roots is refused its unlink, which only logs",
        );
    }

    #[tokio::test]
    async fn a_retagged_library_track_lands_tagged_with_its_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = TempDir::new().expect("root");
        let source = root.path().join("Artist/Album [copy]/02 Song.flac");
        audio_fixtures::write_flac_blocking(&source, "Old Folder Name");
        let row = recorded_track_file(&storage, &source).await;
        let destination = album_destination(&root);
        let to = destination.path().to_path_buf();

        let placed = place_one(
            &storage,
            vec![root.path().to_path_buf()],
            Placement::new(Origin::Library(row.clone()), destination, QualityTier::Flac)
                .retagged(title_tags()),
            at(2_000),
        )
        .await
        .expect("the placement lands");

        assert_eq!(
            (
                true,
                Some("Album".to_owned()),
                Some(to.display().to_string()),
                false
            ),
            (
                matches!(placed, Placed::Landed { .. }),
                album_tag(&to),
                storage
                    .track_files()
                    .by_id(row.id)
                    .await
                    .expect("by_id")
                    .map(|file| file.path),
                source.exists(),
            ),
            "the tagged copy takes the row and the old name goes",
        );
    }

    #[tokio::test]
    async fn a_retagged_download_lands_tagged_and_the_download_keeps_its_bytes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = TempDir::new().expect("root");
        let downloads = TempDir::new().expect("downloads");
        let source = downloads.path().join("Release/02 Song.flac");
        audio_fixtures::write_flac_blocking(&source, "Old Folder Name");
        let seeded = std::fs::read(&source).expect("download bytes");
        let track_id = seed_track(&storage).await;
        let destination = album_destination(&root);
        let to = destination.path().to_path_buf();

        place_one(
            &storage,
            vec![root.path().to_path_buf()],
            Placement::new(
                Origin::Download {
                    source: source.clone(),
                    grab_id: None,
                    track_id,
                },
                destination,
                QualityTier::Flac,
            )
            .retagged(title_tags()),
            at(2_000),
        )
        .await
        .expect("the placement lands");

        assert_eq!(
            (
                seeded,
                Some("Album".to_owned()),
                vec![to.display().to_string()]
            ),
            (
                std::fs::read(&source).expect("download bytes"),
                album_tag(&to),
                storage
                    .track_files()
                    .by_track(track_id)
                    .await
                    .expect("by_track")
                    .into_iter()
                    .map(|file| file.path)
                    .collect::<Vec<_>>(),
            ),
            "the download is untouched while its tagged copy is recorded",
        );
    }

    #[test]
    fn a_file_delete_prunes_up_to_its_own_title_folder() {
        assert_eq!(
            [TitleLevel::Movie, TitleLevel::Series, TitleLevel::Album],
            [MediaType::Movies, MediaType::Tv, MediaType::Music].map(TitleLevel::of_file),
            "a movie file's movie, an episode file's series, a track file's album",
        );
    }

    #[tokio::test]
    async fn a_library_delete_removes_the_folders_it_leaves_empty_up_to_the_title_folder() {
        let root = TempDir::new().expect("root");
        let movie = root.path().join("Dune (2021)/Dune.mkv");
        let episode = root.path().join("Show/Season 01/Show.S01E01.mkv");
        write(&movie, b"movie");
        write(&episode, b"episode");
        let roots = vec![root.path().to_path_buf()];

        delete_from_library(TitleLevel::Movie, roots.clone(), vec![movie])
            .await
            .expect("the movie delete");
        delete_from_library(TitleLevel::Series, roots, vec![episode])
            .await
            .expect("the episode delete");

        assert_eq!(
            (false, false, true),
            (
                root.path().join("Dune (2021)").exists(),
                root.path().join("Show").exists(),
                root.path().is_dir(),
            ),
            "the movie folder, and the season folder then the series folder, go; the root stays",
        );
    }

    #[tokio::test]
    async fn a_movie_delete_removes_its_folder_after_the_main_file_then_an_extra() {
        let root = TempDir::new().expect("root");
        let main = root.path().join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv");
        let extra = root
            .path()
            .join("Heat (1995)/Extras/Heat (1995) WEBDL-1080p.mkv");
        write(&main, b"movie");
        write(&extra, b"featurette");

        delete_from_library(
            TitleLevel::Movie,
            vec![root.path().to_path_buf()],
            vec![main, extra],
        )
        .await
        .expect("the movie delete");

        assert_eq!(
            (false, true),
            (
                root.path().join("Heat (1995)").exists(),
                root.path().is_dir()
            ),
            "the extras folder and then the movie folder go; the root stays",
        );
    }

    #[tokio::test]
    async fn a_movie_delete_removes_its_folder_after_an_extra_then_the_main_file() {
        let root = TempDir::new().expect("root");
        let main = root.path().join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv");
        let extra = root
            .path()
            .join("Heat (1995)/Extras/Heat (1995) WEBDL-1080p.mkv");
        write(&main, b"movie");
        write(&extra, b"featurette");

        delete_from_library(
            TitleLevel::Movie,
            vec![root.path().to_path_buf()],
            vec![extra, main],
        )
        .await
        .expect("the movie delete");

        assert_eq!(
            (false, true),
            (
                root.path().join("Heat (1995)").exists(),
                root.path().is_dir()
            ),
            "whatever the order of its files, the movie folder goes; the root stays",
        );
    }

    #[tokio::test]
    async fn a_library_delete_keeps_a_folder_holding_any_other_file() {
        let root = TempDir::new().expect("root");
        let movie = root.path().join("Dune (2021)/Dune.mkv");
        let subtitle = root.path().join("Dune (2021)/Dune.srt");
        let episode = root.path().join("Show/Season 01/Show.S01E01.mkv");
        let plexmatch = root.path().join("Show/.plexmatch");
        for (path, bytes) in [
            (&movie, b"movie".as_slice()),
            (&subtitle, b"subtitle"),
            (&episode, b"episode"),
            (&plexmatch, b"tvdbid: 1"),
        ] {
            write(path, bytes);
        }
        let roots = vec![root.path().to_path_buf()];

        delete_from_library(TitleLevel::Movie, roots.clone(), vec![movie.clone()])
            .await
            .expect("the movie delete");
        delete_from_library(TitleLevel::Series, roots, vec![episode])
            .await
            .expect("the episode delete");

        assert_eq!(
            (false, true, false, true),
            (
                movie.exists(),
                subtitle.is_file(),
                root.path().join("Show/Season 01").exists(),
                plexmatch.is_file(),
            ),
            "a folder holding any other file stays with it; only the emptied season folder goes",
        );
    }

    #[tokio::test]
    async fn an_album_delete_keeps_the_artist_folder() {
        let root = TempDir::new().expect("root");
        let track = root.path().join("Artist/A1/01.flac");
        write(&track, b"audio");

        delete_from_library(
            TitleLevel::Album,
            vec![root.path().to_path_buf()],
            vec![track],
        )
        .await
        .expect("the album delete");

        assert_eq!(
            (false, true),
            (
                root.path().join("Artist/A1").exists(),
                root.path().join("Artist").is_dir(),
            ),
            "the album folder goes and its artist folder stays, even empty",
        );
    }

    #[tokio::test]
    async fn an_artist_delete_removes_the_artist_folder_once_it_holds_nothing() {
        let root = TempDir::new().expect("root");
        let first = root.path().join("Artist/A1/01.flac");
        let second = root.path().join("Artist/A2/CD1/01.flac");
        write(&first, b"audio");
        write(&second, b"audio");

        delete_from_library(
            TitleLevel::Artist,
            vec![root.path().to_path_buf()],
            vec![first, second],
        )
        .await
        .expect("the artist delete");

        assert_eq!(
            (false, true),
            (root.path().join("Artist").exists(), root.path().is_dir()),
            "both album folders and the artist folder go; the root stays",
        );
    }

    #[tokio::test]
    async fn a_file_directly_in_a_root_leaves_the_root() {
        let root = TempDir::new().expect("root");
        let loose = root.path().join("loose.mkv");
        write(&loose, b"movie");

        delete_from_library(
            TitleLevel::Movie,
            vec![root.path().to_path_buf()],
            vec![loose.clone()],
        )
        .await
        .expect("the delete");

        assert_eq!(
            (false, true),
            (loose.exists(), root.path().is_dir()),
            "the file goes and the root it emptied stays",
        );
    }

    fn root_folder(id: i64, path: &str, media_type: MediaType) -> RootFolder {
        RootFolder {
            id,
            path: path.to_owned(),
            media_type,
            created_at: at(id),
            copies_accepted_at: None,
        }
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("folder")).expect("mkdir");
        std::fs::write(path, bytes).expect("write");
    }

    fn album_destination(root: &TempDir) -> Destination {
        let scheme = root.path().join("Artist/Album (2003)/02 - Song.flac");
        let home =
            TitleFolder::of(MediaType::Music, &scheme, &[root.path()]).expect("an album folder");
        Destination::in_home(home, &scheme).expect("a destination")
    }

    fn title_tags() -> TitleTags {
        TitleTags {
            title: None,
            album: "Album".to_owned(),
            album_artist: "Artist".to_owned(),
            disc: 1,
            disc_total: 1,
            track: 2,
            track_total: 10,
            year: Some(2003),
            recording: None,
            release_group: None,
            release: None,
            album_artist_id: None,
            source_release: SourceRelease::Kept,
        }
    }

    fn album_tag(path: &Path) -> Option<String> {
        lofty::read_from_path(path)
            .expect("tags")
            .primary_tag()
            .and_then(|tag| tag.album().map(|album| album.to_string()))
    }

    async fn seed_track(storage: &Storage) -> i64 {
        let album = GrabTarget {
            kind: GrabTargetKind::Album,
            id: ALBUM_ID,
        };
        seed_title(storage, album).await;
        storage
            .tracks()
            .create(&NewTrack {
                album_id: ALBUM_ID,
                mb_id: None,
                disc_number: 1,
                track_number: 2,
                title: "Song".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track")
            .id
    }

    async fn recorded_track_file(storage: &Storage, path: &Path) -> TrackFile {
        let track_id = seed_track(storage).await;
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id,
                path: path.display().to_string(),
                size_bytes: 1,
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(1_000),
                grab_id: None,
            })
            .await
            .expect("insert")
    }
}
