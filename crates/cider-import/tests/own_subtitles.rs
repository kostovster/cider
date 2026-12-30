// What becomes of the subtitles cider made when their video is replaced,
// renamed or deleted, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cider_core::{GrabTargetKind, MediaType, QualityProfile, QualityTier, SubtitleLanguage};
use cider_import::pipeline::{ImportPipeline, MatchHint};
use cider_import::tv::{SeriesGrab, TvImportPipeline, refile};
use cider_import::{AdoptionLock, FileOpError, ImportError, TitleLevel};
use cider_storage::test_util::{
    self, Placement, TestStorage, at, episode_file, movie_file, storage,
};
use cider_storage::{
    GrabTarget, GrabbedBy, NewEpisode, NewEpisodeFile, NewGrab, NewSeason, Storage,
};
use cider_test_support::{FakeDownloadClient, fault, media_files};
use tempfile::TempDir;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const BY_HAND: GrabbedBy = GrabbedBy::Operator { episode_id: None };
const LENGTH: Duration = Duration::from_mins(100);
const LONGER: Duration = Duration::from_mins(130);
const OWN: &str = "cider.bg.srt";
const SOMEONE_S: &str = "de.srt";
const CIDER_S_TEXT: &str = "cider's of the held file";
const SOMEONE_S_TEXT: &str = "somebody's";
// What a video deleted by hand left under a name until the next sweep.
const LONG_GONE_TEXT: &str = "cider's of a file long gone";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Movie,
    Episode,
}

const KINDS: [Kind; 2] = [Kind::Movie, Kind::Episode];

impl Kind {
    const fn media(self) -> MediaType {
        match self {
            Self::Movie => MediaType::Movies,
            Self::Episode => MediaType::Tv,
        }
    }

    const fn folder(self) -> &'static str {
        match self {
            Self::Movie => "Harbor Lights",
            Self::Episode => "Northbound/Season 01",
        }
    }

    // The scheme's name of the title's file of WEB-DL quality.
    const fn name(self, height: Height) -> &'static str {
        match (self, height) {
            (Self::Movie, Height::P720) => "Harbor Lights WEBDL-720p.mkv",
            (Self::Movie, Height::P1080) => "Harbor Lights WEBDL-1080p.mkv",
            (Self::Episode, Height::P720) => "Northbound - S01E01 WEBDL-720p.mkv",
            (Self::Episode, Height::P1080) => "Northbound - S01E01 WEBDL-1080p.mkv",
        }
    }

    const fn release(self, height: Height) -> &'static str {
        match (self, height) {
            (Self::Movie, Height::P720) => "Harbor.Lights.720p.WEB-DL.x264-GRP",
            (Self::Movie, Height::P1080) => "Harbor.Lights.1080p.WEB-DL.x264-GRP",
            (Self::Episode, Height::P720) => "Northbound.S01E01.720p.WEB-DL.x264-GRP",
            (Self::Episode, Height::P1080) => "Northbound.S01E01.1080p.WEB-DL.x264-GRP",
        }
    }

    const fn history(self) -> &'static str {
        match self {
            Self::Movie => "movie_history",
            Self::Episode => "episode_history",
        }
    }

    const fn files(self) -> &'static str {
        match self {
            Self::Movie => "movie_files",
            Self::Episode => "episode_files",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Height {
    P720,
    P1080,
}

impl Height {
    const fn tier(self) -> QualityTier {
        match self {
            Self::P720 => QualityTier::WebDl720p,
            Self::P1080 => QualityTier::WebDl1080p,
        }
    }
}

// A movie or a one-episode series in a library of its own, its profile putting
// WEB-DL 1080p before 720p.
struct Title {
    kind: Kind,
    storage: Storage,
    // The movie's id, or the series'.
    id: i64,
    leaf: i64,
    library: TempDir,
    _db: TempDir,
}

impl Title {
    async fn seed(kind: Kind) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let library = TempDir::new().expect("library dir");
        let placement = Placement::seed(
            &storage,
            &library.path().display().to_string(),
            profile(kind.media()),
        )
        .await;
        let (id, leaf) = match kind {
            Kind::Movie => {
                let movie = storage
                    .movies()
                    .create(&test_util::new_movie(949, "Harbor Lights", placement))
                    .await
                    .expect("movie");
                (movie.id, movie.id)
            }
            Kind::Episode => {
                let series = storage
                    .series()
                    .create(&test_util::new_series(81_189, "Northbound", placement))
                    .await
                    .expect("series");
                let leaf = seed_season(&storage, series.id, 1, &[None]).await[0];
                (series.id, leaf)
            }
        };
        Self {
            kind,
            storage,
            id,
            leaf,
            library,
            _db: dir,
        }
    }

    // The title holding a file of `height` under its scheme name, with what
    // cider and somebody else made of it beside it.
    async fn holding(kind: Kind, height: Height) -> (Self, PathBuf) {
        let title = Self::seed(kind).await;
        let video = title.folder().join(kind.name(height));
        put_video(&video, "held");
        title.record(&video, height).await;
        put(&video.with_extension(OWN), CIDER_S_TEXT);
        put(&video.with_extension(SOMEONE_S), SOMEONE_S_TEXT);
        (title, video)
    }

    fn folder(&self) -> PathBuf {
        self.library.path().join(self.kind.folder())
    }

    fn roots(&self) -> Vec<PathBuf> {
        vec![self.library.path().to_path_buf()]
    }

    async fn record(&self, video: &Path, height: Height) {
        self.record_as(video, height.tier()).await;
    }

    async fn record_as(&self, video: &Path, tier: QualityTier) {
        let path = video.display().to_string();
        match self.kind {
            Kind::Movie => {
                self.storage
                    .movie_files()
                    .insert(&movie_file(self.leaf, path, 10, tier, at(1)))
                    .await
                    .expect("the movie's row");
            }
            Kind::Episode => {
                let row = self
                    .storage
                    .episode_files()
                    .create(&episode_file(path, 10, Some(tier), None, at(1)))
                    .await
                    .expect("the episode's row");
                self.storage
                    .episode_files()
                    .attach(row.id, &[self.leaf])
                    .await
                    .expect("the episode's file");
            }
        }
    }

    async fn grab(&self, height: Height, by: GrabbedBy) -> i64 {
        let target = GrabTarget {
            kind: match self.kind {
                Kind::Movie => GrabTargetKind::Movie,
                Kind::Episode => GrabTargetKind::Series,
            },
            id: self.id,
        };
        self.storage
            .grab_history()
            .insert(&NewGrab {
                media_target: Some(target),
                by,
                ..test_util::new_grab("rid", self.kind.release(height), 10)
            })
            .await
            .expect("the grab")
            .id
    }

    async fn import(&self, height: Height, by: GrabbedBy) -> Result<(), ImportError> {
        let grab_id = self.grab(height, by).await;
        self.import_grab(grab_id, height).await
    }

    async fn import_grab(&self, grab_id: i64, height: Height) -> Result<(), ImportError> {
        let release = self.kind.release(height);
        let download = TempDir::new().expect("download dir");
        put_video(&download.path().join(format!("{release}.mkv")), "new");
        let client = FakeDownloadClient::completed("d", release, download.path().to_path_buf());
        let (bus, _dispatcher) = common::quiet_bus();
        match self.kind {
            Kind::Movie => {
                let hint = MatchHint {
                    movie_id: Some(self.id),
                    grab_id: Some(grab_id),
                };
                ImportPipeline::new(&self.storage, &bus, &[], AdoptionLock::default())
                    .measured_by(Some(common::lengths()))
                    .on_download_complete(&client, "d", &hint, at(100))
                    .await
                    .map(|_outcomes| ())
            }
            Kind::Episode => {
                let grab = SeriesGrab {
                    grab_id,
                    series_id: self.id,
                    covered_episode_ids: [self.leaf].into(),
                };
                TvImportPipeline::new(&self.storage, &bus, &[], AdoptionLock::default())
                    .measured_by(Some(common::lengths()))
                    .on_download_complete(&client, "d", Some(&grab), at(100))
                    .await
                    .map(|_outcomes| ())
            }
        }
    }

    // The library scan's adoption of the file at `path`.
    async fn adopt(&self, path: &Path) {
        match self.kind {
            Kind::Movie => {
                let (bus, _dispatcher) = common::quiet_bus();
                let movie = self
                    .storage
                    .movies()
                    .by_id(self.id)
                    .await
                    .expect("the movie reads")
                    .expect("the movie")
                    .movie;
                ImportPipeline::new(&self.storage, &bus, &[], AdoptionLock::default())
                    .adopt_in_place(&movie, path, at(200))
                    .await
                    .expect("the movie's file is adopted");
            }
            Kind::Episode => {
                let folder = path.parent().expect("the file's folder");
                self.adopt_episodes(folder, &[path.to_path_buf()]).await;
            }
        }
    }

    async fn adopt_episodes(&self, folder: &Path, files: &[PathBuf]) {
        let (bus, _dispatcher) = common::quiet_bus();
        let series = self
            .storage
            .series()
            .by_id(self.id)
            .await
            .expect("the series reads")
            .expect("the series");
        TvImportPipeline::new(&self.storage, &bus, &[], AdoptionLock::default())
            .adopt_in_place(&series, folder, files, at(200))
            .await
            .expect("the episodes' files are adopted");
    }

    async fn sweep(&self) {
        cider_import::cleanup_orphan_tmps(self.library.path(), self.roots(), Duration::ZERO)
            .await
            .expect("the sweep");
    }

    async fn recorded(&self) -> Vec<PathBuf> {
        let paths: Vec<String> = match self.kind {
            Kind::Movie => self
                .storage
                .movie_files()
                .by_movie(self.leaf)
                .await
                .expect("the movie's files")
                .into_iter()
                .map(|file| file.path)
                .collect(),
            Kind::Episode => self
                .storage
                .episode_files()
                .for_episode(self.leaf)
                .await
                .expect("the episode's files")
                .into_iter()
                .map(|file| file.path)
                .collect(),
        };
        paths.into_iter().map(PathBuf::from).collect()
    }
}

#[tokio::test]
async fn a_better_copy_under_the_same_name_starts_without_the_old_subtitles() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P1080).await;

        title
            .import(Height::P1080, BY_HAND)
            .await
            .expect("the picked copy lands");

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "new"),
                beside(&video, SOMEONE_S)
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_better_copy_under_another_name_starts_without_the_old_subtitles() {
    for kind in KINDS {
        let (title, _video) = Title::holding(kind, Height::P720).await;
        let landed = title.folder().join(kind.name(Height::P1080));

        title
            .import(Height::P1080, GrabbedBy::Cider)
            .await
            .expect("the better copy lands");

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "new"),
                beside(&landed, SOMEONE_S)
            ]),
            below(&title.folder()),
            "{kind:?}: somebody's subtitle follows, cider's own is made anew",
        );
    }
}

// The destination is free, or a pass that stopped placed the file there and
// recorded nothing.
#[tokio::test]
async fn a_name_that_was_used_before_starts_without_its_old_subtitles() {
    for kind in KINDS {
        for is_placed in [false, true] {
            let title = Title::seed(kind).await;
            let video = title.folder().join(kind.name(Height::P1080));
            put(&video.with_extension(OWN), LONG_GONE_TEXT);
            if is_placed {
                put_video(&video, "new");
            }

            title
                .import(Height::P1080, GrabbedBy::Cider)
                .await
                .expect("the file lands");

            assert_eq!(
                (
                    BTreeMap::from([file(kind.name(Height::P1080), "new")]),
                    vec![video]
                ),
                (below(&title.folder()), title.recorded().await),
                "{kind:?}, placed before: {is_placed}",
            );
        }
    }
}

#[tokio::test]
async fn a_stop_after_the_drop_leaves_the_old_film_recorded_and_bare() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P1080).await;
        fault::fail_inserts(&title.storage, kind.history()).await;

        let stopped = title.import(Height::P1080, BY_HAND).await;

        assert!(
            matches!(stopped, Err(ImportError::Storage(_))),
            "{kind:?}: the record fails: {stopped:?}",
        );
        assert_eq!(
            (
                BTreeMap::from([
                    file(kind.name(Height::P1080), "held"),
                    beside(&video, SOMEONE_S)
                ]),
                vec![video],
            ),
            (below(&title.folder()), title.recorded().await),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_landing_finished_after_a_stop_drops_what_the_old_film_was_given_meanwhile() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P1080).await;
        let grab_id = title.grab(Height::P1080, BY_HAND).await;
        record_unfinished(&title, &video, grab_id).await;

        title
            .import_grab(grab_id, Height::P1080)
            .await
            .expect("the next pass finishes the landing");

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "new"),
                beside(&video, SOMEONE_S)
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_better_copy_the_scan_finds_starts_without_the_old_subtitles() {
    for kind in KINDS {
        let (title, _video) = Title::holding(kind, Height::P720).await;
        let release = kind.release(Height::P1080);
        let found = title.folder().join(format!("{release}.mkv"));
        put_video(&found, "found");
        let landed = title.folder().join(kind.name(Height::P1080));

        title.adopt(&found).await;

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "found"),
                beside(&landed, SOMEONE_S)
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_deleted_copy_s_own_subtitles_never_come_to_the_kept_film() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P1080).await;
        std::fs::remove_file(video.with_extension(OWN)).expect("the kept file has none");
        std::fs::remove_file(video.with_extension(SOMEONE_S)).expect("nor somebody's");
        let release = kind.release(Height::P1080);
        let copy = title.folder().join(format!("{release}.mkv"));
        put_video(&copy, "copy");
        put(&copy.with_extension(OWN), "cider's of the copy");
        put(&copy.with_extension(SOMEONE_S), SOMEONE_S_TEXT);

        title.adopt(&copy).await;

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "held"),
                beside(&video, SOMEONE_S)
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_deleted_copy_leaves_the_subtitles_of_its_twin() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P1080).await;
        let twin = video.with_extension("mp4");
        put_video(&twin, "twin");

        cider_import::delete_from_library(level(kind), title.roots(), vec![twin])
            .await
            .expect("the twin goes");

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "held"),
                beside(&video, OWN),
                beside(&video, SOMEONE_S),
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_deleted_film_takes_its_subtitles_and_its_folder() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P1080).await;
        std::fs::remove_file(video.with_extension(SOMEONE_S)).expect("only cider's is left");

        cider_import::delete_from_library(level(kind), title.roots(), vec![video])
            .await
            .expect("the file goes");

        assert_eq!(
            Vec::<PathBuf>::new(),
            std::fs::read_dir(title.library.path())
                .expect("the library stands")
                .map(|entry| entry.expect("an entry").path())
                .collect::<Vec<_>>(),
            "{kind:?}: the title's folder went",
        );
    }
}

#[tokio::test]
async fn someone_s_subtitles_follow_as_before() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P720).await;
        std::fs::remove_file(video.with_extension(OWN)).expect("cider made none");
        put(&video.with_extension("bg.forced.srt"), "somebody's other");
        let landed = title.folder().join(kind.name(Height::P1080));

        title
            .import(Height::P1080, GrabbedBy::Cider)
            .await
            .expect("the better copy lands");

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "new"),
                beside(&landed, SOMEONE_S),
                file(&named(&landed, "bg.forced.srt"), "somebody's other"),
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_film_recorded_where_it_lies_keeps_them() {
    for kind in KINDS {
        let title = Title::seed(kind).await;
        let video = title.folder().join(kind.name(Height::P1080));
        put_video(&video, "held");
        put(&video.with_extension(OWN), CIDER_S_TEXT);

        title.adopt(&video).await;

        assert_eq!(
            (
                BTreeMap::from([file(kind.name(Height::P1080), "held"), beside(&video, OWN),]),
                vec![video],
            ),
            (below(&title.folder()), title.recorded().await),
            "{kind:?}",
        );
    }
}

// The kept file takes the scheme's name once its copy went.
#[tokio::test]
async fn a_renamed_film_keeps_them() {
    for kind in KINDS {
        let title = Title::seed(kind).await;
        let release = kind.release(Height::P1080);
        let held = title.folder().join(format!("{release}.mkv"));
        put_video(&held, "held");
        title.record(&held, Height::P1080).await;
        put(&held.with_extension(OWN), CIDER_S_TEXT);
        let copy = title.folder().join(format!("{release}.copy.mkv"));
        put_video(&copy, "copy");
        let renamed = title.folder().join(kind.name(Height::P1080));

        title.adopt(&copy).await;

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "held"),
                beside(&renamed, OWN)
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_better_copy_the_scan_puts_under_a_used_name_starts_without_its_old_subtitles() {
    for kind in KINDS {
        let (title, _video) = Title::holding(kind, Height::P720).await;
        let found = title
            .folder()
            .join(format!("{}.mkv", kind.release(Height::P1080)));
        put_video(&found, "found");
        let landed = title.folder().join(kind.name(Height::P1080));
        put(&landed.with_extension(OWN), LONG_GONE_TEXT);

        title.adopt(&found).await;

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "found"),
                beside(&landed, SOMEONE_S)
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

// The name the kept file takes is one a file long gone left a subtitle under,
// or its deleted copy's own.
#[tokio::test]
async fn a_film_renamed_onto_a_used_name_keeps_its_own_subtitles_alone() {
    for kind in KINDS {
        let release = kind.release(Height::P1080);
        for copy in [
            format!("{release}.copy.mkv").as_str(),
            kind.name(Height::P1080),
        ] {
            let title = Title::seed(kind).await;
            let held = title.folder().join(format!("{release}.mkv"));
            put_video(&held, "held");
            title.record(&held, Height::P1080).await;
            put(&held.with_extension(OWN), CIDER_S_TEXT);
            let copy = title.folder().join(copy);
            put_video(&copy, "copy");
            let renamed = title.folder().join(kind.name(Height::P1080));
            put(&renamed.with_extension(OWN), LONG_GONE_TEXT);

            title.adopt(&copy).await;

            assert_eq!(
                BTreeMap::from([
                    file(kind.name(Height::P1080), "held"),
                    beside(&renamed, OWN)
                ]),
                below(&title.folder()),
                "{kind:?}, its copy at {}",
                copy.display(),
            );
        }
    }
}

// Another cut, found outside the title's folder, moves into it.
#[tokio::test]
async fn another_cut_moved_onto_a_used_name_keeps_its_own_subtitles_alone() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P720).await;
        let release = kind.release(Height::P1080);
        let loose = title
            .library
            .path()
            .join(format!("{release}/{release}.mkv"));
        put_longer(&loose, "another cut");
        put(&loose.with_extension(OWN), "cider's of the other cut");
        let landed = title.folder().join(kind.name(Height::P1080));
        put(&landed.with_extension(OWN), LONG_GONE_TEXT);

        title.adopt(&loose).await;

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P720), "held"),
                beside(&video, OWN),
                beside(&video, SOMEONE_S),
                file(kind.name(Height::P1080), "another cut"),
                file(&named(&landed, OWN), "cider's of the other cut"),
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

// The new episode of a second folder follows its settled neighbour into the
// series' folder.
#[tokio::test]
async fn an_episode_that_follows_onto_a_used_name_keeps_its_own_subtitles_alone() {
    let title = Title::seed(Kind::Episode).await;
    let ids = seed_season(&title.storage, title.id, 2, &[None, None]).await;
    let season = title.library.path().join("Northbound/Season 02");
    let held = season.join("Northbound - S02E01 WEBDL-1080p.mkv");
    put_video(&held, "held");
    record_grabbed(&title, &held, "Northbound.S02E01.1080p.WEB-DL", ids[0]).await;
    let landed = season.join("Northbound - S02E02 WEBDL-1080p.mkv");
    put(&landed.with_extension(OWN), LONG_GONE_TEXT);
    let second = title.library.path().join("Northbound (copy)");
    let copy = second.join("Season 2/Northbound.S02E01.1080p.WEB-DL.mkv");
    put_video(&copy, "copy");
    let new = second.join("Season 2/Northbound.S02E02.1080p.WEB-DL.mkv");
    put_video(&new, "new");
    put(&new.with_extension(OWN), CIDER_S_TEXT);

    title.adopt_episodes(&second, &[copy, new]).await;

    assert_eq!(
        (
            false,
            BTreeMap::from([
                file("Northbound - S02E01 WEBDL-1080p.mkv", "held"),
                file("Northbound - S02E02 WEBDL-1080p.mkv", "new"),
                beside(&landed, OWN),
            ]),
        ),
        (second.exists(), below(&season)),
    );
}

// The folder the better copy leaves holds a subtitle of a video gone from it,
// which has the very name the copy takes.
#[tokio::test]
async fn a_left_folder_s_orphaned_subtitles_never_come_to_the_moved_film() {
    for kind in KINDS {
        let (title, _video) = Title::holding(kind, Height::P720).await;
        let left = title.library.path().join(kind.release(Height::P1080));
        let found = left.join(format!("{}.mkv", kind.release(Height::P1080)));
        put_video(&found, "found");
        put(
            &left.join(kind.name(Height::P1080)).with_extension(OWN),
            LONG_GONE_TEXT,
        );
        let landed = title.folder().join(kind.name(Height::P1080));

        title.adopt(&found).await;

        assert_eq!(
            (
                false,
                BTreeMap::from([
                    file(kind.name(Height::P1080), "found"),
                    beside(&landed, SOMEONE_S)
                ]),
            ),
            (left.exists(), below(&title.folder())),
            "{kind:?}",
        );
    }
}

// Files lying directly in the library folder have no folder of their title to
// move into.
#[tokio::test]
async fn a_better_copy_that_stays_where_it_lies_keeps_its_own_subtitles() {
    for kind in KINDS {
        let title = Title::seed(kind).await;
        let root = title.library.path();
        let video = root.join(kind.name(Height::P720));
        put_video(&video, "held");
        title.record(&video, Height::P720).await;
        put(&video.with_extension(OWN), "cider's of the old copy");
        let found = root.join(format!("{}.mkv", kind.release(Height::P1080)));
        put_video(&found, "found");
        put(&found.with_extension(OWN), CIDER_S_TEXT);

        title.adopt(&found).await;

        assert_eq!(
            BTreeMap::from([
                file(&format!("{}.mkv", kind.release(Height::P1080)), "found"),
                beside(&found, OWN),
            ]),
            below(root),
            "{kind:?}",
        );
    }
}

// `X.mkv` is replaced; `X.Extended.mkv`, of a tier the profile does not rank,
// stays beside it.
#[tokio::test]
async fn a_standing_film_of_a_longer_stem_keeps_its_own_subtitles() {
    for kind in KINDS {
        let (title, video) = Title::holding(kind, Height::P720).await;
        let longer = video.with_extension("Extended.mkv");
        put_video(&longer, "extended");
        title.record_as(&longer, QualityTier::Unknown).await;
        put(&longer.with_extension(OWN), CIDER_S_TEXT);
        let landed = title.folder().join(kind.name(Height::P1080));

        title
            .import(Height::P1080, GrabbedBy::Cider)
            .await
            .expect("the better copy lands");
        title.sweep().await;

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "new"),
                beside(&landed, SOMEONE_S),
                file(&named(&video, "Extended.mkv"), "extended"),
                beside(&longer, OWN),
            ]),
            below(&title.folder()),
            "{kind:?}",
        );
    }
}

// The scan deletes `X.mkv`, a copy of the kept film; `X.mp4`, another cut,
// stands.
#[tokio::test]
async fn a_standing_film_of_the_same_stem_keeps_its_own_subtitles() {
    for kind in KINDS {
        let title = Title::seed(kind).await;
        let kept = title.folder().join(kind.name(Height::P1080));
        put_video(&kept, "held");
        title.record(&kept, Height::P1080).await;
        let copy = title
            .folder()
            .join(format!("{}.mkv", kind.release(Height::P1080)));
        put_video(&copy, "copy");
        let twin = copy.with_extension("mp4");
        put_longer(&twin, "another cut");
        title.record_as(&twin, QualityTier::Unknown).await;
        put(&twin.with_extension(OWN), CIDER_S_TEXT);
        put(&twin.with_extension(SOMEONE_S), SOMEONE_S_TEXT);

        title.adopt(&copy).await;

        assert_eq!(
            BTreeMap::from([
                file(kind.name(Height::P1080), "held"),
                beside(&kept, SOMEONE_S),
                file(
                    &format!("{}.mp4", kind.release(Height::P1080)),
                    "another cut"
                ),
                beside(&twin, OWN),
            ]),
            below(&title.folder()),
            "{kind:?}: somebody's follows the deleted copy as before, cider's own stays",
        );
    }
}

#[tokio::test]
async fn an_episode_re_filed_onto_a_used_name_starts_without_its_old_subtitles() {
    let title = Title::seed(Kind::Episode).await;
    let titles = [Some("Paper Lanterns"), Some("Low Tide")];
    let ids = seed_season(&title.storage, title.id, 2, &titles).await;
    let folder = title.library.path().join("Northbound/Season 02");
    let video = folder.join("Northbound - S02E01 - Paper Lanterns WEBDL-1080p.mkv");
    let release = "Northbound.S02E01.Low.Tide.1080p.WEB-DL.x264-GRP";
    put(&video, release);
    put(&video.with_extension(OWN), CIDER_S_TEXT);
    record_grabbed(&title, &video, release, ids[0]).await;
    let name = "Northbound - S02E02 - Low Tide WEBDL-1080p.mkv";
    put(&folder.join(name).with_extension(OWN), LONG_GONE_TEXT);

    let summary = refile::run(&title.storage, &[], &AdoptionLock::default(), at(300)).await;

    assert_eq!(
        (1, BTreeMap::from([file(name, release)])),
        (summary.moved, below(&folder)),
        "{summary:?}",
    );
}

#[tokio::test]
async fn a_stop_once_a_file_took_a_used_name_leaves_no_old_subtitle_beside_it() {
    for (kind, held) in [
        (Kind::Movie, false),
        (Kind::Movie, true),
        (Kind::Episode, false),
        (Kind::Episode, true),
    ] {
        let title = if held {
            Title::holding(kind, Height::P720).await.0
        } else {
            Title::seed(kind).await
        };
        let landed = title.folder().join(kind.name(Height::P1080));
        put(&landed.with_extension(OWN), LONG_GONE_TEXT);
        let grab = title.grab(Height::P1080, GrabbedBy::Cider).await;

        stop_once_placed(title.import_grab(grab, Height::P1080), &landed).await;

        assert!(
            !landed.with_extension(OWN).exists(),
            "an import as {kind:?}, a worse copy held: {held}",
        );
    }

    let title = Title::seed(Kind::Episode).await;
    let titles = [Some("Paper Lanterns"), Some("Low Tide")];
    let ids = seed_season(&title.storage, title.id, 2, &titles).await;
    let folder = title.library.path().join("Northbound/Season 02");
    let video = folder.join("Northbound - S02E01 - Paper Lanterns WEBDL-1080p.mkv");
    let release = "Northbound.S02E01.Low.Tide.1080p.WEB-DL.x264-GRP";
    put(&video, release);
    record_grabbed(&title, &video, release, ids[0]).await;
    let landed = folder.join("Northbound - S02E02 - Low Tide WEBDL-1080p.mkv");
    put(&landed.with_extension(OWN), LONG_GONE_TEXT);

    let lock = AdoptionLock::default();
    stop_once_placed(refile::run(&title.storage, &[], &lock, at(300)), &landed).await;

    assert!(!landed.with_extension(OWN).exists(), "a re-file at boot");
}

#[tokio::test]
async fn episodes_that_trade_names_at_the_re_file_keep_none() {
    let title = Title::seed(Kind::Episode).await;
    let titles = [Some("Paper Lanterns"), Some("Low Tide")];
    let ids = seed_season(&title.storage, title.id, 2, &titles).await;
    let names = [
        "Northbound - S02E01 - Paper Lanterns WEBDL-1080p.mkv",
        "Northbound - S02E02 - Low Tide WEBDL-1080p.mkv",
    ];
    let folder = title.library.path().join("Northbound/Season 02");
    let releases = [
        "Northbound.S02E01.Low.Tide.1080p.WEB-DL.x264-GRP",
        "Northbound.S02E02.Paper.Lanterns.1080p.WEB-DL.x264-GRP",
    ];
    for ((name, release), episode) in names.iter().zip(releases).zip(ids) {
        let video = folder.join(name);
        put(&video, release);
        put(
            &video.with_extension(OWN),
            "cider's of the file that lay here",
        );
        put(&video.with_extension(SOMEONE_S), SOMEONE_S_TEXT);
        record_grabbed(&title, &video, release, episode).await;
    }

    let summary = refile::run(&title.storage, &[], &AdoptionLock::default(), at(300)).await;

    assert_eq!(2, summary.moved, "the two trade places: {summary:?}");
    let [first, second] = names.map(|name| folder.join(name));
    assert_eq!(
        BTreeMap::from([
            file(names[0], releases[1]),
            beside(&first, SOMEONE_S),
            file(names[1], releases[0]),
            beside(&second, SOMEONE_S),
        ]),
        below(&folder),
    );
}

// The held file lies in no library folder cider knows, so its subtitles cannot
// be told from a stranger's.
#[tokio::test]
async fn an_import_goes_on_when_a_subtitle_cannot_be_removed() {
    for kind in KINDS {
        let title = Title::seed(kind).await;
        let elsewhere = TempDir::new().expect("a folder outside the library");
        let video = elsewhere.path().join(kind.name(Height::P720));
        put_video(&video, "held");
        title.record(&video, Height::P720).await;
        put(&video.with_extension(OWN), CIDER_S_TEXT);

        title
            .import(Height::P1080, GrabbedBy::Cider)
            .await
            .expect("the better copy lands all the same");

        assert_eq!(
            (
                BTreeMap::from([file(kind.name(Height::P1080), "new")]),
                BTreeMap::from([
                    file(kind.name(Height::P720), "held"),
                    file(&named(&video, OWN), CIDER_S_TEXT),
                ]),
                vec![title.folder().join(kind.name(Height::P1080))],
            ),
            (
                below(&title.folder()),
                below(elsewhere.path()),
                title.recorded().await,
            ),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn a_subtitle_is_never_written_over_a_file() {
    let library = TempDir::new().expect("library dir");
    let video = library.path().join("Harbor Lights.mkv");
    put_video(&video, "held");
    let write = |text: &str| {
        cider_import::write_own_subtitle(
            vec![library.path().to_path_buf()],
            video.clone(),
            SubtitleLanguage::Bulgarian,
            text.to_owned(),
        )
    };

    write("the first").await.expect("the name is free");
    let refused = write("the second").await;

    assert!(
        matches!(refused, Err(FileOpError::DestinationExists { .. })),
        "{refused:?}",
    );
    assert_eq!(
        BTreeMap::from([
            file("Harbor Lights.mkv", "held"),
            file("Harbor Lights.cider.bg.srt", "the first"),
        ]),
        below(library.path()),
        "the first stays and nothing staged is left",
    );
}

#[tokio::test]
async fn a_written_subtitle_has_the_video_s_owner_and_mode() {
    let library = TempDir::new().expect("library dir");
    let video = library.path().join("Harbor Lights.mkv");
    put_video(&video, "held");
    std::fs::set_permissions(&video, std::fs::Permissions::from_mode(0o751)).expect("the mode");
    // Only root may give a file away; anybody else's is his already.
    std::os::unix::fs::chown(&video, Some(12_345), Some(23_456)).ok();

    cider_import::write_own_subtitle(
        vec![library.path().to_path_buf()],
        video.clone(),
        SubtitleLanguage::Spanish,
        "text".to_owned(),
    )
    .await
    .expect("the subtitle is written");

    let [video, subtitle] = [video.clone(), video.with_extension("cider.es.srt")]
        .map(|path| std::fs::metadata(path).expect("the file stands"));
    assert_eq!(
        (video.uid(), video.gid(), 0o640),
        (subtitle.uid(), subtitle.gid(), subtitle.mode() & 0o7777),
        "its owner's, readable as the video is, never a program",
    );
}

fn profile(media: MediaType) -> QualityProfile {
    test_util::quality_profile(
        "HD",
        media,
        &[
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
        ],
        QualityTier::BluRay1080p,
    )
}

const fn level(kind: Kind) -> TitleLevel {
    TitleLevel::of_file(kind.media())
}

async fn seed_season(
    storage: &Storage,
    series_id: i64,
    number: u16,
    titles: &[Option<&str>],
) -> Vec<i64> {
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number,
            monitored: true,
        })
        .await
        .expect("season");
    let mut ids = Vec::new();
    for (number, title) in (1..).zip(titles) {
        let episode = NewEpisode {
            series_id,
            season_id: season.id,
            number,
            absolute_number: None,
            title: title.map(str::to_owned),
            aired_at: Some(at(1)),
            monitored: true,
        };
        let episode = storage.episodes().create(&episode).await.expect("episode");
        ids.push(episode.id);
    }
    ids
}

// A file `release` brought, recorded on `episode` by its number.
async fn record_grabbed(title: &Title, video: &Path, release: &str, episode: i64) {
    let grab = title
        .storage
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: title.id,
            }),
            ..test_util::new_grab(release, release, 10)
        })
        .await
        .expect("the grab");
    let row = title
        .storage
        .episode_files()
        .create(&NewEpisodeFile {
            grab_id: Some(grab.id),
            ..episode_file(
                video.display().to_string(),
                std::fs::metadata(video).expect("the file").len(),
                Some(QualityTier::WebDl1080p),
                None,
                at(20),
            )
        })
        .await
        .expect("the row");
    title
        .storage
        .episode_files()
        .attach(row.id, &[episode])
        .await
        .expect("the episode's file");
}

// The row an earlier pass wrote for the picked copy, whose file never took the
// old one's name.
async fn record_unfinished(title: &Title, video: &Path, grab_id: i64) {
    let sized = title.library.path().join("sized");
    put_video(&sized, "new");
    let size = std::fs::metadata(&sized)
        .expect("the new file's size")
        .len();
    std::fs::remove_file(&sized).expect("only its size was needed");
    let statement = format!(
        "UPDATE {} SET grab_id = ?1, size_bytes = ?2",
        title.kind.files()
    );
    sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(grab_id)
        .bind(i64::try_from(size).expect("a small file"))
        .execute(title.storage.pool().write())
        .await
        .expect("the picked copy is recorded");
    std::fs::File::options()
        .write(true)
        .open(video)
        .expect("the held file opens")
        .set_modified(SystemTime::UNIX_EPOCH)
        .expect("the held file is older than its new row");
}

// Drops `pass` as soon as `placed` stands, as a stop right after the placing does.
async fn stop_once_placed<F>(pass: F, placed: &Path)
where
    F: Future,
{
    let stands = async {
        while !placed.exists() {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        biased;
        () = stands => {}
        _ended = pass => panic!("the pass ended before it was stopped"),
    }
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

// A film's length in its header, told apart by the bytes behind it.
fn put_video(path: &Path, tag: &str) {
    put_lasting(LENGTH, path, tag);
}

// Another cut than `put_video`'s.
fn put_longer(path: &Path, tag: &str) {
    put_lasting(LONGER, path, tag);
}

fn put_lasting(length: Duration, path: &Path, tag: &str) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    let mut bytes = media_files::mkv(length).expect("a video's bytes");
    bytes.extend_from_slice(tag.as_bytes());
    std::fs::write(path, bytes).expect("write");
}

fn named(video: &Path, ending: &str) -> String {
    let stem = video.file_stem().and_then(OsStr::to_str).expect("a stem");
    format!("{stem}.{ending}")
}

fn file(name: &str, text: &str) -> (String, String) {
    (name.to_owned(), text.to_owned())
}

fn beside(video: &Path, ending: &str) -> (String, String) {
    let text = if ending == OWN {
        CIDER_S_TEXT
    } else {
        SOMEONE_S_TEXT
    };
    file(&named(video, ending), text)
}

// Every file of the folder with its text, a video's the bytes behind its header.
fn below(folder: &Path) -> BTreeMap<String, String> {
    let headers = [LENGTH, LONGER].map(|length| media_files::mkv(length).expect("a video's bytes"));
    std::fs::read_dir(folder)
        .expect("the folder lists")
        .map(|entry| {
            let entry = entry.expect("an entry");
            let bytes = std::fs::read(entry.path()).expect("the file reads");
            let text = headers
                .iter()
                .find_map(|header| bytes.strip_prefix(header.as_slice()))
                .unwrap_or(&bytes);
            (
                entry.file_name().into_string().expect("a name in UTF-8"),
                String::from_utf8(text.to_vec()).expect("a text"),
            )
        })
        .collect()
}
