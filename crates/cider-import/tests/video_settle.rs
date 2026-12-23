// The settle of a movie's and an episode's duplicate copies in the library-scan adopt, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{
    GrabTargetKind, LengthRefusal, MediaType, Movie, MovieHistoryKind, QualityProfile, QualityTier,
    Series,
};
use cider_events::{BusConfig, EventBus};
use cider_import::pipeline::{ImportOutcome, ImportPipeline, MatchHint};
use cider_import::tv::{TvImportOutcome, TvImportPipeline};
use cider_import::{AdoptionLock, ImportError, destination_path, episode_destination_path};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    GrabTarget, NewEpisode, NewEpisodeFile, NewGrab, NewMovie, NewMovieFile, NewSeason, NewSeries,
    QualityProfileUpdate, Storage,
};
use cider_test_support::FakeDownloadClient;
use cider_test_support::media_files::LengthAnswer;
use tempfile::TempDir;
use tokio::task::JoinHandle;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const RUNTIME: Duration = Duration::from_mins(100);
const EPISODE: Duration = Duration::from_mins(45);
const AVI_HEADER: &[u8] = b"RIFF\x08\0\0\0AVI LIST";

fn profile(media_type: MediaType) -> QualityProfile {
    QualityProfile {
        upgrade_allowed: false,
        ..test_util::quality_profile(
            "HD",
            media_type,
            &[
                QualityTier::WebDl1080p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl720p,
                QualityTier::BluRay720p,
            ],
            QualityTier::WebDl1080p,
        )
    }
}

// A Matroska file stating `length`, its bytes told apart by `tag`.
fn put(path: &Path, length: Duration, tag: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let mut bytes = cider_test_support::media_files::mkv(length).expect("mkv");
    bytes.extend_from_slice(tag.as_bytes());
    std::fs::write(path, bytes).expect("write");
    path.to_path_buf()
}

fn put_bytes(path: &Path, bytes: &[u8]) -> PathBuf {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, bytes).expect("write");
    path.to_path_buf()
}

fn longer(length: Duration) -> Duration {
    length + length / 10
}

async fn seed_movie(storage: &Storage, library: &Path) -> Movie {
    seed_movie_running(storage, library, Some(100)).await
}

async fn seed_movie_running(
    storage: &Storage,
    library: &Path,
    runtime_minutes: Option<u16>,
) -> Movie {
    let placement = Placement::seed(
        storage,
        &library.display().to_string(),
        profile(MediaType::Movies),
    )
    .await;
    let movie = storage
        .movies()
        .create(&NewMovie {
            year: Some(1995),
            runtime_minutes,
            monitored: false,
            ..test_util::new_movie(949, "Heat", placement)
        })
        .await
        .expect("movie");
    storage
        .movies()
        .by_id(movie.id)
        .await
        .expect("read")
        .expect("movie present")
        .movie
}

async fn seed_series(storage: &Storage, library: &Path, episodes: &[u16]) -> Series {
    let placement = Placement::seed(
        storage,
        &library.display().to_string(),
        profile(MediaType::Tv),
    )
    .await;
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2008),
            ..test_util::new_series(81_189, "Show", placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: false,
        })
        .await
        .expect("season");
    for &number in episodes {
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: Some(number),
                title: Some(format!("Episode {number}")),
                aired_at: Some(at(1_000)),
                monitored: false,
            })
            .await
            .expect("episode");
    }
    series
}

async fn adopt_movie(storage: &Storage, movie: &Movie, file: &Path, secs: i64) -> ImportOutcome {
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("bus");
    ImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .adopt_in_place(movie, file, at(secs))
        .await
        .expect("adopt")
}

async fn adopt_series(
    storage: &Storage,
    series: &Series,
    folder: &Path,
    files: &[PathBuf],
) -> Vec<TvImportOutcome> {
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("bus");
    TvImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .adopt_in_place(series, folder, files, at(5_000))
        .await
        .expect("adopt")
}

async fn movie_files(storage: &Storage, movie: &Movie) -> Vec<(String, QualityTier)> {
    storage
        .movie_files()
        .by_movie(movie.id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| (file.path, file.quality))
        .collect()
}

async fn movie_paths(storage: &Storage, movie: &Movie) -> Vec<String> {
    movie_files(storage, movie)
        .await
        .into_iter()
        .map(|(path, _quality)| path)
        .collect()
}

async fn episode_id(storage: &Storage, series: &Series, number: u16) -> i64 {
    storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes")
        .into_iter()
        .find(|episode| episode.number == number)
        .expect("episode")
        .id
}

async fn episode_files(
    storage: &Storage,
    series: &Series,
    number: u16,
) -> Vec<(String, Option<QualityTier>)> {
    let mut files: Vec<(String, Option<QualityTier>)> = storage
        .episode_files()
        .for_episode(episode_id(storage, series, number).await)
        .await
        .expect("files")
        .into_iter()
        .map(|file| (file.path, file.quality))
        .collect();
    files.sort();
    files
}

async fn episode_paths(storage: &Storage, series: &Series, number: u16) -> Vec<String> {
    episode_files(storage, series, number)
        .await
        .into_iter()
        .map(|(path, _quality)| path)
        .collect()
}

async fn settled_events(storage: &Storage, kind: &str, id: i64) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT reason, detail FROM activity_event
          WHERE kind = 'copy_settled' AND subject_kind = ?1 AND subject_id = ?2 ORDER BY id",
    )
    .bind(kind)
    .bind(id)
    .fetch_all(storage.pool().read())
    .await
    .expect("the events read")
}

fn event(reason: &str, pairs: &[(&str, &Path)]) -> (String, String) {
    let detail = serde_json::Value::Object(
        pairs
            .iter()
            .map(|(key, path)| ((*key).to_owned(), serde_json::json!(text(path))))
            .collect(),
    );
    (reason.to_owned(), detail.to_string())
}

fn text(path: &Path) -> String {
    path.display().to_string()
}

fn movie_scheme(library: &Path, tier: QualityTier, extension: &str) -> PathBuf {
    destination_path(library, "Heat", Some(1995), tier, extension)
}

fn episode_scheme(library: &Path, number: u16, tier: QualityTier) -> PathBuf {
    let scheme = episode_destination_path(
        library,
        "Show",
        1,
        &[number],
        Some(&format!("Episode {number}")),
        tier,
        "mkv",
    );
    library
        .join("Show/Season 1")
        .join(scheme.file_name().expect("a file name"))
}

fn tree(root: &Path) -> BTreeMap<PathBuf, (u64, std::time::SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let meta = std::fs::symlink_metadata(&path).expect("metadata");
            if meta.is_dir() {
                stack.push(path);
            } else {
                out.insert(path, (meta.len(), meta.modified().expect("mtime")));
            }
        }
    }
    out
}

#[tokio::test]
async fn a_second_folder_of_an_adopted_movie_is_removed_when_it_is_no_better() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    let copy = put(
        &library.path().join("Heat copy/Heat.1995.1080p.WEB-DL.mkv"),
        RUNTIME + Duration::from_secs(3),
        "copy",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    assert_eq!(
        (
            ImportOutcome::RemovedAsCopy {
                source: text(&copy),
                kept: text(&held),
            },
            vec![text(&held)],
            (true, false, false),
            vec![event("removed_copy", &[("from", &copy), ("kept", &held)])],
        ),
        (
            outcome,
            movie_paths(&storage, &movie).await,
            (
                held.exists(),
                copy.exists(),
                library.path().join("Heat copy").exists()
            ),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a copy no better than the movie's file is deleted with its emptied folder, and the \
         delete is kept as an event of the movie",
    );
}

#[tokio::test]
async fn a_better_tier_copy_replaces_the_adopted_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    let copy = put(
        &library
            .path()
            .join("Heat 1080p/Heat.1995.1080p.BluRay.x264-GRP.mkv"),
        RUNTIME,
        "copy",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    let upgraded = storage
        .movie_history()
        .by_movie(movie.id)
        .await
        .expect("history")
        .into_iter()
        .any(|row| row.event == MovieHistoryKind::Upgraded);
    assert_eq!(
        (
            Some((text(&landed), QualityTier::WebDl720p)),
            vec![(text(&landed), QualityTier::BluRay1080p)],
            (true, false, false, false),
            true,
            vec![
                event("replaced", &[("from", &held), ("kept", &landed)]),
                event("moved", &[("from", &copy), ("to", &landed)]),
            ],
        ),
        (
            match outcome {
                ImportOutcome::Upgraded {
                    file,
                    previous_quality,
                } => Some((file.path, previous_quality)),
                _ => None,
            },
            movie_files(&storage, &movie).await,
            (
                landed.exists(),
                held.exists(),
                copy.exists(),
                library.path().join("Heat 1080p").exists(),
            ),
            upgraded,
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a BluRay-1080p copy of the movie's WEBDL-720p file replaces it in the movie's folder \
         under the scheme's name, its tier in its name and row",
    );
}

#[tokio::test]
async fn a_2160p_copy_outside_the_profile_is_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    let copy = put(
        &library.path().join("Heat 2160p/Heat.1995.2160p.WEB-DL.mkv"),
        RUNTIME,
        "copy",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    let moved = movie_scheme(library.path(), QualityTier::WebDl2160p, "mkv");
    assert_eq!(
        (
            true,
            vec![
                (text(&held), QualityTier::WebDl1080p),
                (text(&moved), QualityTier::WebDl2160p),
            ],
            (true, true, false),
        ),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_files(&storage, &movie).await,
            (held.exists(), moved.exists(), copy.exists()),
        ),
        "a tier the profile does not rank is never the same content: both copies are kept, \
         the 2160p one moved into the movie's folder",
    );
}

#[tokio::test]
async fn an_extended_cut_is_kept_and_moves_into_the_movie_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    let folder = library.path().join("Heat Extended");
    let cut = put(
        &folder.join("Heat.1995.Extended.Cut.1080p.BluRay.mkv"),
        longer(RUNTIME),
        "extended",
    );
    let subtitle = put_bytes(
        &folder.join("Heat.1995.Extended.Cut.1080p.BluRay.en.srt"),
        b"1\n00:00:01,000 --> 00:00:02,000\nHeat\n",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &cut, 6_000).await;

    let moved = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    let moved_subtitle = moved.with_extension("en.srt");
    assert_eq!(
        (
            true,
            vec![
                (text(&held), QualityTier::WebDl1080p),
                (text(&moved), QualityTier::BluRay1080p),
            ],
            (true, true, false, false),
            vec![event("moved", &[("from", &cut), ("to", &moved)])],
        ),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_files(&storage, &movie).await,
            (
                moved.exists(),
                moved_subtitle.exists(),
                subtitle.exists(),
                folder.exists()
            ),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a cut of another length is its own content: it is recorded beside the movie's file \
         and moves into its folder with its subtitle, both under the scheme's name",
    );
}

#[tokio::test]
async fn a_copy_of_unknown_length_is_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    let copy = put_bytes(
        &library.path().join("Heat avi/Heat.1995.1080p.WEB-DL.avi"),
        AVI_HEADER,
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    let moved = movie_scheme(library.path(), QualityTier::WebDl1080p, "avi");
    assert_eq!(
        (true, vec![text(&held), text(&moved)], (true, true)),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_paths(&storage, &movie).await,
            (held.exists(), moved.exists()),
        ),
        "a copy whose length cannot be read is never deleted",
    );
}

#[tokio::test]
async fn a_featurette_in_extras_is_not_moved() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    let featurette = put(
        &library
            .path()
            .join("Heat (1995)/Extras/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "featurette",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;
    let before = tree(library.path());

    let outcome = adopt_movie(&storage, &movie, &featurette, 6_000).await;

    assert_eq!(
        (true, vec![text(&held), text(&featurette)], before),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_paths(&storage, &movie).await,
            tree(library.path()),
        ),
        "a file in an Extras folder is never a copy: it is recorded where it lies, untouched",
    );
}

#[tokio::test]
async fn a_movie_split_in_cd_folders_moves_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let first = put(
        &library
            .path()
            .join("Heat (1995)/CD1/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME / 2,
        "first half",
    );
    let second = put(
        &library
            .path()
            .join("Heat (1995)/CD2/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME / 2,
        "second half",
    );
    let before = tree(library.path());

    adopt_movie(&storage, &movie, &first, 5_000).await;
    let outcome = adopt_movie(&storage, &movie, &second, 6_000).await;

    assert_eq!(
        (true, vec![text(&first), text(&second)], before),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_paths(&storage, &movie).await,
            tree(library.path()),
        ),
        "one part of a split movie is never a copy of another, and a part folder is the \
         movie's own folder",
    );
}

#[tokio::test]
async fn a_copy_better_than_one_held_cut_and_worse_than_another_is_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let theatrical = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "theatrical",
    );
    let extended = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) Extended WEBDL-1080p.mkv"),
        longer(RUNTIME),
        "extended",
    );
    let copy = put(
        &library.path().join("Heat new/Heat.1995.1080p.BluRay.mkv"),
        RUNTIME,
        "copy",
    );
    adopt_movie(&storage, &movie, &theatrical, 5_000).await;
    adopt_movie(&storage, &movie, &extended, 5_500).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            true,
            vec![
                (text(&extended), QualityTier::WebDl1080p),
                (text(&landed), QualityTier::BluRay1080p),
            ],
            (true, true, false),
        ),
        (
            matches!(outcome, ImportOutcome::Upgraded { .. }),
            movie_files(&storage, &movie).await,
            (extended.exists(), landed.exists(), theatrical.exists()),
        ),
        "the copy is judged against each held cut on its own: it replaces the theatrical cut \
         it is a better copy of and is never measured by the extended cut's tier",
    );
}

#[tokio::test]
async fn a_moved_movie_keeps_its_tier_in_its_name_and_row() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let home = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "home",
    );
    let kept = put(
        &library
            .path()
            .join("Heat Extended/Heat.1995.Extended.720p.WEB-DL.mkv"),
        longer(RUNTIME),
        "kept",
    );
    for (secs, path) in [(1, &home), (2, &kept)] {
        storage
            .movie_files()
            .insert(&NewMovieFile {
                movie_id: movie.id,
                path: text(path),
                size_bytes: std::fs::metadata(path).expect("size").len(),
                quality: QualityTier::Unknown,
                added_at: at(secs),
                grab_id: None,
            })
            .await
            .expect("an earlier adopt's row");
    }
    let copy = put(
        &library
            .path()
            .join("Heat Extended copy/Heat.1995.Extended.720p.WEB-DL.mkv"),
        longer(RUNTIME),
        "copy",
    );

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    let relocated = movie_scheme(library.path(), QualityTier::WebDl720p, "mkv");
    assert_eq!(
        (
            ImportOutcome::RemovedAsCopy {
                source: text(&copy),
                kept: text(&relocated),
            },
            vec![
                (text(&home), QualityTier::Unknown),
                (text(&relocated), QualityTier::WebDl720p),
            ],
            (true, false, false, false),
            vec![
                event("removed_copy", &[("from", &copy), ("kept", &relocated)]),
                event("moved", &[("from", &kept), ("to", &relocated)]),
            ],
        ),
        (
            outcome,
            movie_files(&storage, &movie).await,
            (
                relocated.exists(),
                kept.exists(),
                library.path().join("Heat Extended").exists(),
                library.path().join("Heat Extended copy").exists(),
            ),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "the kept file outside the movie's folder moves into it named with the tier its name \
         reads, and its row records that tier",
    );
}

#[tokio::test]
async fn a_folder_left_with_a_plexmatch_is_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    let folder = library.path().join("Heat copy");
    let copy = put(&folder.join("Heat.1995.1080p.WEB-DL.mkv"), RUNTIME, "copy");
    let plexmatch = put_bytes(&folder.join(".plexmatch"), b"tmdbid: 949\n");
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    assert_eq!(
        (true, (false, true)),
        (
            matches!(outcome, ImportOutcome::RemovedAsCopy { .. }),
            (copy.exists(), plexmatch.exists()),
        ),
        "a folder holding a .plexmatch is never pruned",
    );
}

#[tokio::test]
async fn an_episode_in_two_season_folders_is_removed_when_it_is_no_better() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let folder = library.path().join("Show");
    let first = put(
        &folder.join("Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "first",
    );
    let second = put(
        &folder.join("Season 01/Show.S01E01.1080p.WEB-DL.mkv"),
        EPISODE,
        "second",
    );

    let outcomes = adopt_series(&storage, &series, &folder, &[first.clone(), second.clone()]).await;

    let episode = episode_id(&storage, &series, 1).await;
    let named = episode_scheme(library.path(), 1, QualityTier::WebDl1080p);
    assert_eq!(
        (
            true,
            Some(TvImportOutcome::RemovedAsCopy {
                source: text(&second),
                kept: text(&named),
            }),
            vec![text(&named)],
            (false, false, false),
            vec![
                event("removed_copy", &[("from", &second), ("kept", &named)]),
                event("moved", &[("from", &first), ("to", &named)]),
            ],
        ),
        (
            matches!(outcomes.first(), Some(TvImportOutcome::Imported { .. })),
            outcomes.get(1).cloned(),
            episode_paths(&storage, &series, 1).await,
            (
                second.exists(),
                folder.join("Season 01").exists(),
                first.exists()
            ),
            settled_events(&storage, "episode", episode).await,
        ),
        "the episode's second copy is deleted with its emptied season folder, and the kept \
         file takes the scheme's name: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_better_tier_episode_copy_replaces_the_adopted_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-720p.mkv"),
        EPISODE,
        "held",
    );
    adopt_series(
        &storage,
        &series,
        &library.path().join("Show"),
        std::slice::from_ref(&held),
    )
    .await;
    let copies = library.path().join("Show (copy)");
    let copy = put(
        &copies.join("Season 1/Show.S01E01.1080p.BluRay.mkv"),
        EPISODE,
        "copy",
    );

    let outcomes = adopt_series(&storage, &series, &copies, std::slice::from_ref(&copy)).await;

    let landed = episode_scheme(library.path(), 1, QualityTier::BluRay1080p);
    let episode = episode_id(&storage, &series, 1).await;
    assert_eq!(
        (
            true,
            vec![(text(&landed), Some(QualityTier::BluRay1080p))],
            (false, false, false),
            vec![
                event("replaced", &[("from", &held), ("kept", &landed)]),
                event("moved", &[("from", &copy), ("to", &landed)]),
            ],
        ),
        (
            matches!(outcomes.first(), Some(TvImportOutcome::Upgraded { .. })),
            episode_files(&storage, &series, 1).await,
            (held.exists(), copy.exists(), copies.exists()),
            settled_events(&storage, "episode", episode).await,
        ),
        "a better copy replaces the episode's file in the series' season folder: {outcomes:?}",
    );
}

#[tokio::test]
async fn an_episode_copy_named_with_no_tier_is_kept_with_no_stored_quality() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "held",
    );
    record_episode(&storage, &series, &held, QualityTier::WebDl1080p).await;
    let copies = library.path().join("Show (copy)");
    let copy = put(&copies.join("Season 1/Show.S01E01.mkv"), EPISODE, "copy");

    let outcomes = adopt_series(&storage, &series, &copies, std::slice::from_ref(&copy)).await;

    let mut qualities: Vec<_> = episode_files(&storage, &series, 1)
        .await
        .into_iter()
        .map(|(_path, quality)| quality)
        .collect();
    qualities.sort();
    assert_eq!(
        vec![None, Some(QualityTier::WebDl1080p)],
        qualities,
        "a copy of no known tier is kept beside the held file with no stored quality: \
         {outcomes:?}",
    );
}

#[tokio::test]
async fn a_seasonless_episode_file_is_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let folder = library.path().join("Show");
    let held = put(
        &folder.join("Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "held",
    );
    let seasonless = put(&folder.join("Show - 01.mkv"), EPISODE, "seasonless");

    let outcomes = adopt_series(
        &storage,
        &series,
        &folder,
        &[held.clone(), seasonless.clone()],
    )
    .await;

    assert_eq!(
        (true, vec![text(&held)], (true, true)),
        (
            matches!(
                outcomes.get(1),
                Some(TvImportOutcome::NoEpisodeInRelease { .. })
            ),
            episode_paths(&storage, &series, 1).await,
            (held.exists(), seasonless.exists()),
        ),
        "a file naming no season claims no episode, so it is never a copy: {outcomes:?}",
    );
}

#[tokio::test]
async fn an_episode_held_with_its_neighbour_is_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1, 2]).await;
    let folder = library.path().join("Show");
    let double = put(
        &folder.join("Season 1/Show - S01E01-E02 WEBDL-1080p.mkv"),
        EPISODE,
        "double",
    );
    let single = put(
        &folder.join("Season 1/Show.S01E01.1080p.WEB-DL.mkv"),
        EPISODE,
        "single",
    );

    let outcomes = adopt_series(
        &storage,
        &series,
        &folder,
        &[double.clone(), single.clone()],
    )
    .await;

    assert_eq!(
        (true, vec![text(&double), text(&single)], (true, true)),
        (
            matches!(outcomes.get(1), Some(TvImportOutcome::Imported { .. })),
            episode_paths(&storage, &series, 1).await,
            (double.exists(), single.exists()),
        ),
        "a held file shared with another episode is no copy of a one-episode file: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_copy_folders_new_episodes_follow_its_settled_copies_into_the_series_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1, 2]).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "held",
    );
    adopt_series(
        &storage,
        &series,
        &library.path().join("Show"),
        std::slice::from_ref(&held),
    )
    .await;
    let copies = library.path().join("Show (copy)");
    let copy = put(
        &copies.join("Season 1/Show.S01E01.1080p.WEB-DL.mkv"),
        EPISODE,
        "copy",
    );
    let new = put(
        &copies.join("Season 1/Show.S01E02.1080p.WEB-DL.mkv"),
        EPISODE,
        "new",
    );

    let outcomes = adopt_series(&storage, &series, &copies, &[copy.clone(), new.clone()]).await;

    let followed = episode_scheme(library.path(), 2, QualityTier::WebDl1080p);
    let second = episode_id(&storage, &series, 2).await;
    assert_eq!(
        (
            vec![(text(&followed), Some(QualityTier::WebDl1080p))],
            (false, false, true),
            vec![event("moved", &[("from", &new), ("to", &followed)])],
        ),
        (
            episode_files(&storage, &series, 2).await,
            (copy.exists(), copies.exists(), followed.exists()),
            settled_events(&storage, "episode", second).await,
        ),
        "once the unit's copy is deleted, its new episode moves into the series' folder: \
         {outcomes:?}",
    );
}

#[tokio::test]
async fn an_episode_following_its_settled_copies_with_no_tier_moves_with_no_stored_quality() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1, 2]).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "held",
    );
    adopt_series(
        &storage,
        &series,
        &library.path().join("Show"),
        std::slice::from_ref(&held),
    )
    .await;
    let copies = library.path().join("Show (copy)");
    let copy = put(
        &copies.join("Season 1/Show.S01E01.1080p.WEB-DL.mkv"),
        EPISODE,
        "copy",
    );
    let new = put(&copies.join("Season 1/Show.S01E02.mkv"), EPISODE, "new");

    let outcomes = adopt_series(&storage, &series, &copies, &[copy, new.clone()]).await;

    let files = episode_files(&storage, &series, 2).await;
    assert_eq!(
        (vec![None], false, true),
        (
            files
                .iter()
                .map(|(_path, quality)| *quality)
                .collect::<Vec<_>>(),
            new.exists(),
            files
                .iter()
                .all(|(path, _quality)| path.starts_with(&text(&library.path().join("Show/")))),
        ),
        "the new episode of no known tier follows into the series' folder with no stored \
         quality: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_same_tier_extended_cut_beside_a_scheme_named_file_is_recorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &movie_scheme(library.path(), QualityTier::WebDl1080p, "mkv"),
        RUNTIME,
        "held",
    );
    let cut = put(
        &library
            .path()
            .join("Heat Extended/Heat.1995.Extended.Cut.1080p.WEB-DL.mkv"),
        longer(RUNTIME),
        "extended",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &cut, 6_000).await;

    assert_eq!(
        (true, vec![text(&held), text(&cut)]),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_paths(&storage, &movie).await,
        ),
        "a cut whose scheme name the movie's file holds is recorded where it lies: {outcome:?}",
    );
}

#[tokio::test]
async fn a_kept_movie_file_in_its_folder_under_a_release_name_takes_its_scheme_name_when_its_copy_is_removed()
 {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat.1995.1080p.WEB-DL.x264-GRP.mkv"),
        RUNTIME,
        "held",
    );
    let copy = put(
        &library.path().join("Heat copy/Heat.1995.1080p.WEB-DL.mkv"),
        RUNTIME,
        "copy",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    let named = movie_scheme(library.path(), QualityTier::WebDl1080p, "mkv");
    assert_eq!(
        (
            ImportOutcome::RemovedAsCopy {
                source: text(&copy),
                kept: text(&named),
            },
            vec![(text(&named), QualityTier::WebDl1080p)],
            (false, false, true),
            vec![
                event("removed_copy", &[("from", &copy), ("kept", &named)]),
                event("moved", &[("from", &held), ("to", &named)]),
            ],
        ),
        (
            outcome,
            movie_files(&storage, &movie).await,
            (held.exists(), copy.exists(), named.exists()),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "the copy goes and the kept file in the movie's folder takes the scheme's name with \
         its tier, its row relocated",
    );
}

#[tokio::test]
async fn a_better_copy_in_the_movie_folder_takes_its_scheme_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &movie_scheme(library.path(), QualityTier::WebDl720p, "mkv"),
        RUNTIME,
        "held",
    );
    let copy = put(
        &library
            .path()
            .join("Heat (1995)/Heat.1995.1080p.BluRay.x264-GRP.mkv"),
        RUNTIME,
        "copy",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    let named = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            true,
            vec![text(&named)],
            (false, false, true),
            vec![
                event("replaced", &[("from", &held), ("kept", &named)]),
                event("moved", &[("from", &copy), ("to", &named)]),
            ],
        ),
        (
            matches!(outcome, ImportOutcome::Upgraded { .. }),
            movie_paths(&storage, &movie).await,
            (held.exists(), copy.exists(), named.exists()),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a better copy in the movie's folder replaces the held file under the scheme's name: \
         {outcome:?}",
    );
}

#[tokio::test]
async fn a_distinct_cut_in_the_movie_folder_keeps_its_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &movie_scheme(library.path(), QualityTier::WebDl1080p, "mkv"),
        RUNTIME,
        "held",
    );
    let cut = put(
        &library
            .path()
            .join("Heat (1995)/Heat.1995.Extended.Cut.1080p.BluRay.mkv"),
        longer(RUNTIME),
        "extended",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &cut, 6_000).await;

    assert_eq!(
        (true, vec![text(&held), text(&cut)], Vec::new()),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_paths(&storage, &movie).await,
            settled_events(&storage, "movie", movie.id).await,
        ),
        "another version adopted in the movie's folder is recorded under its own name: \
         {outcome:?}",
    );
}

#[tokio::test]
async fn a_better_copy_of_a_root_level_movie_replaces_it_where_it_lies() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library.path().join("Heat.1995.720p.WEB-DL.mkv"),
        RUNTIME,
        "held",
    );
    let copy = put(
        &library.path().join("Heat copy/Heat.1995.1080p.BluRay.mkv"),
        RUNTIME,
        "copy",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    assert_eq!(
        (true, vec![text(&copy)], false),
        (
            matches!(outcome, ImportOutcome::Upgraded { .. }),
            movie_paths(&storage, &movie).await,
            held.exists(),
        ),
        "a better copy of the same content keeps the best and deletes the rest, \
         even when it cannot move: {outcome:?}",
    );
}

#[tokio::test]
async fn a_better_copy_whose_scheme_name_another_file_holds_replaces_where_it_lies() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &movie_scheme(library.path(), QualityTier::WebDl720p, "mkv"),
        RUNTIME,
        "held",
    );
    let blocker = put(
        &movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv"),
        longer(RUNTIME),
        "another file",
    );
    let copy = put(
        &library.path().join("Heat copy/Heat.1995.1080p.BluRay.mkv"),
        RUNTIME,
        "copy",
    );
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    assert_eq!(
        (
            true,
            vec![text(&copy)],
            (false, true, true),
            vec![event("replaced", &[("from", &held), ("kept", &copy)])],
        ),
        (
            matches!(outcome, ImportOutcome::Upgraded { .. }),
            movie_paths(&storage, &movie).await,
            (held.exists(), blocker.exists(), copy.exists()),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a better copy whose name in the movie's folder another file holds replaces the \
         held file where it lies, leaving that file alone: {outcome:?}",
    );
}

#[tokio::test]
async fn a_better_copy_of_a_root_level_episode_replaces_it_where_it_lies() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let held = put(
        &library.path().join("Show.S01E01.720p.WEB-DL.mkv"),
        EPISODE,
        "held",
    );
    adopt_series(
        &storage,
        &series,
        library.path(),
        std::slice::from_ref(&held),
    )
    .await;
    let copies = library.path().join("Show (copy)");
    let copy = put(
        &copies.join("Season 1/Show.S01E01.1080p.BluRay.mkv"),
        EPISODE,
        "copy",
    );

    let outcomes = adopt_series(&storage, &series, &copies, std::slice::from_ref(&copy)).await;

    let episode = episode_id(&storage, &series, 1).await;
    assert_eq!(
        (
            true,
            vec![(text(&copy), Some(QualityTier::BluRay1080p))],
            false,
            vec![event("replaced", &[("from", &held), ("kept", &copy)])],
        ),
        (
            matches!(outcomes.first(), Some(TvImportOutcome::Upgraded { .. })),
            episode_files(&storage, &series, 1).await,
            held.exists(),
            settled_events(&storage, "episode", episode).await,
        ),
        "a better copy of an episode with no series folder replaces its file where the \
         copy lies: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_better_episode_copy_whose_scheme_name_another_file_holds_replaces_where_it_lies() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-720p.mkv"),
        EPISODE,
        "held",
    );
    adopt_series(
        &storage,
        &series,
        &library.path().join("Show"),
        std::slice::from_ref(&held),
    )
    .await;
    let blocker = put(
        &episode_scheme(library.path(), 1, QualityTier::BluRay1080p),
        longer(EPISODE),
        "another file",
    );
    let copies = library.path().join("Show (copy)");
    let copy = put(
        &copies.join("Season 1/Show.S01E01.1080p.BluRay.mkv"),
        EPISODE,
        "copy",
    );

    let outcomes = adopt_series(&storage, &series, &copies, std::slice::from_ref(&copy)).await;

    assert_eq!(
        (
            true,
            vec![(text(&copy), Some(QualityTier::BluRay1080p))],
            (false, true, true),
        ),
        (
            matches!(outcomes.first(), Some(TvImportOutcome::Upgraded { .. })),
            episode_files(&storage, &series, 1).await,
            (held.exists(), blocker.exists(), copy.exists()),
        ),
        "a better episode copy whose name in the season folder another file holds replaces \
         the held file where it lies: {outcomes:?}",
    );
}

#[tokio::test]
async fn an_episode_copy_is_never_judged_against_an_extra() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let folder = library.path().join("Show");
    let extra = put(
        &folder.join("Season 1/Extras/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "extra",
    );
    let episode = put(
        &folder.join("Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "episode",
    );
    adopt_series(&storage, &series, &folder, std::slice::from_ref(&extra)).await;

    let outcomes = adopt_series(&storage, &series, &folder, std::slice::from_ref(&episode)).await;

    assert_eq!(
        (true, true, vec![text(&extra), text(&episode)]),
        (
            matches!(outcomes.first(), Some(TvImportOutcome::Imported { .. })),
            episode.exists(),
            episode_paths(&storage, &series, 1).await,
        ),
        "a held file in an Extras folder is never judged against: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_deleted_copys_subtitle_takes_the_kept_videos_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    let folder = library.path().join("Heat copy");
    let copy = put(&folder.join("Heat.1995.1080p.WEB-DL.mkv"), RUNTIME, "copy");
    put_bytes(&copy.with_extension("en.srt"), b"copy subtitle");
    adopt_movie(&storage, &movie, &held, 5_000).await;

    let outcome = adopt_movie(&storage, &movie, &copy, 6_000).await;

    assert_eq!(
        (true, Some(b"copy subtitle".to_vec()), false),
        (
            matches!(outcome, ImportOutcome::RemovedAsCopy { .. }),
            std::fs::read(held.with_extension("en.srt")).ok(),
            folder.exists(),
        ),
        "the deleted copy's subtitle takes the kept video's name and its folder goes",
    );
}

#[tokio::test]
async fn a_deleted_copys_subtitle_identical_to_the_kept_one_is_removed() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    put_bytes(&held.with_extension("en.srt"), b"the same subtitle");
    let folder = library.path().join("Heat copy");
    let copy = put(&folder.join("Heat.1995.1080p.WEB-DL.mkv"), RUNTIME, "copy");
    let subtitle = put_bytes(&copy.with_extension("en.srt"), b"the same subtitle");
    adopt_movie(&storage, &movie, &held, 5_000).await;

    adopt_movie(&storage, &movie, &copy, 6_000).await;

    let home = held.parent().expect("the movie's folder");
    assert_eq!(
        (false, false, false),
        (
            subtitle.exists(),
            folder.exists(),
            home.join(subtitle.file_name().expect("a name")).exists(),
        ),
        "an identical subtitle is deleted with its copy, never moved beside the kept one",
    );
}

#[tokio::test]
async fn a_different_subtitle_keeps_its_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held",
    );
    put_bytes(&held.with_extension("en.srt"), b"the kept subtitle");
    let folder = library.path().join("Heat copy");
    let copy = put(&folder.join("Heat.1995.1080p.WEB-DL.mkv"), RUNTIME, "copy");
    let subtitle = put_bytes(&copy.with_extension("en.srt"), b"another subtitle");
    adopt_movie(&storage, &movie, &held, 5_000).await;

    adopt_movie(&storage, &movie, &copy, 6_000).await;

    assert_eq!(
        (false, true, Some(b"the kept subtitle".to_vec())),
        (
            copy.exists(),
            subtitle.exists(),
            std::fs::read(held.with_extension("en.srt")).ok(),
        ),
        "a subtitle whose name beside the kept video holds another file stays, and so does \
         its folder",
    );
}

const DOWNLOAD: &str = "hash-upgrade";

async fn allow_upgrades(storage: &Storage, profile_id: i64, media_type: MediaType) {
    let mut upgrading = profile(media_type);
    upgrading.upgrade_allowed = true;
    set_profile(storage, profile_id, upgrading).await;
}

async fn set_profile(storage: &Storage, profile_id: i64, profile: QualityProfile) {
    storage
        .quality_profiles()
        .update(profile_id, &QualityProfileUpdate { profile })
        .await
        .expect("update")
        .expect("the profile is stored");
}

// Production's movie order: 4K first, up to its cutoff.
fn four_k_profile() -> QualityProfile {
    test_util::quality_profile(
        "4K",
        MediaType::Movies,
        &[
            QualityTier::WebDl2160p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
        ],
        QualityTier::WebDl2160p,
    )
}

// A movie naming no runtime, so the import's size floor passes the small fixtures.
async fn seed_upgradable_movie(storage: &Storage, library: &Path) -> Movie {
    let movie = seed_movie_running(storage, library, None).await;
    allow_upgrades(storage, movie.quality_profile_id, MediaType::Movies).await;
    movie
}

async fn record_movie(storage: &Storage, movie: &Movie, path: &Path, quality: QualityTier) {
    storage
        .movie_files()
        .insert(&NewMovieFile {
            movie_id: movie.id,
            path: text(path),
            size_bytes: 1,
            quality,
            added_at: at(2),
            grab_id: None,
        })
        .await
        .expect("the held row");
}

// A completed download holding one Matroska file named `release` stating `length`.
fn download(release: &str, length: Duration) -> (TempDir, FakeDownloadClient, PathBuf) {
    let downloads = TempDir::new().expect("downloads");
    let folder = downloads.path().join(release);
    let source = put(&folder.join(format!("{release}.mkv")), length, release);
    let client = FakeDownloadClient::new();
    client.add_completed(DOWNLOAD, release, folder);
    (downloads, client, source)
}

async fn try_import_movie(
    storage: &Storage,
    movie: &Movie,
    client: &FakeDownloadClient,
) -> Result<ImportOutcome, ImportError> {
    try_import_claimed_movie(storage, movie, client, None).await
}

async fn try_import_claimed_movie(
    storage: &Storage,
    movie: &Movie,
    client: &FakeDownloadClient,
    grab_id: Option<i64>,
) -> Result<ImportOutcome, ImportError> {
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("bus");
    let hint = MatchHint {
        movie_id: Some(movie.id),
        grab_id,
    };
    ImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()))
        .on_download_complete(client, DOWNLOAD, &hint, at(7_000))
        .await
        .map(|mut outcomes| outcomes.remove(0))
}

async fn movie_grab(storage: &Storage, movie: &Movie, release: &str) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(DOWNLOAD.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie.id,
            }),
            ..test_util::new_grab("rid-upgrade", release, 6_000)
        })
        .await
        .expect("the grab")
        .id
}

async fn movie_history(storage: &Storage, movie: &Movie) -> Vec<MovieHistoryKind> {
    storage
        .movie_history()
        .by_movie(movie.id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.event)
        .collect()
}

async fn import_movie(
    storage: &Storage,
    movie: &Movie,
    client: &FakeDownloadClient,
) -> ImportOutcome {
    try_import_movie(storage, movie, client)
        .await
        .expect("the import runs")
}

fn upgraded_path(outcome: &ImportOutcome) -> Option<String> {
    match outcome {
        ImportOutcome::Upgraded { file, .. } => Some(file.path.clone()),
        _ => None,
    }
}

fn replaced_quality(outcome: &ImportOutcome) -> Option<QualityTier> {
    match outcome {
        ImportOutcome::Upgraded {
            previous_quality, ..
        } => Some(*previous_quality),
        _ => None,
    }
}

#[tokio::test]
async fn a_better_copy_of_another_cut_replaces_the_held_file() {
    const RELEASE: &str = "Heat.1995.Extended.2160p.WEB-DL.x265-GRP";
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie_running(&storage, library.path(), None).await;
    set_profile(&storage, movie.quality_profile_id, four_k_profile()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) Bluray-1080p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::BluRay1080p).await;
    let grab = movie_grab(&storage, &movie, RELEASE).await;
    let (_downloads, client, _source) = download(RELEASE, longer(RUNTIME));

    let outcome = try_import_claimed_movie(&storage, &movie, &client, Some(grab))
        .await
        .expect("the import runs");

    let landed = movie_scheme(library.path(), QualityTier::WebDl2160p, "mkv");
    let rows: Vec<(String, QualityTier, Option<i64>)> = storage
        .movie_files()
        .by_movie(movie.id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| (file.path, file.quality, file.grab_id))
        .collect();
    assert_eq!(
        (
            Some(QualityTier::BluRay1080p),
            vec![(text(&landed), QualityTier::WebDl2160p, Some(grab))],
            (false, true),
            vec![MovieHistoryKind::Upgraded],
            vec![event("replaced", &[("from", &held), ("kept", &landed)])],
        ),
        (
            replaced_quality(&outcome),
            rows,
            (held.exists(), landed.exists()),
            movie_history(&storage, &movie).await,
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a better copy of another cut and length replaces the held file, which is deleted: \
         {outcome:?}",
    );
}

#[tokio::test]
async fn a_better_copy_cider_chose_leaves_a_held_file_that_states_no_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put_bytes(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.avi"),
        &[AVI_HEADER, LengthAnswer::Unstated.file_end().as_bytes()].concat(),
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);

    let outcome = try_import_movie(&storage, &movie, &client).await;

    assert!(
        matches!(
            outcome,
            Err(ImportError::LengthRefused {
                refusal: LengthRefusal::HeldUnstated,
                ..
            })
        ),
        "nothing says that the copy is as long as the held film: {outcome:?}",
    );
    assert_eq!(
        (vec![(text(&held), QualityTier::WebDl720p)], true),
        (movie_files(&storage, &movie).await, held.exists()),
        "the held film stays, recorded and on disk",
    );
}

#[tokio::test]
async fn an_upgrade_lands_in_the_folder_the_movie_already_uses() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let folder = library.path().join("Heat 1995 rip");
    let held = put(&folder.join("Heat.1995.720p.WEB-DL.mkv"), RUNTIME, "held");
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) =
        download("Heat.1995.1080p.BluRay.x264-GRP", longer(RUNTIME));

    let outcome = import_movie(&storage, &movie, &client).await;

    let scheme = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    let landed = folder.join(scheme.file_name().expect("a name"));
    assert_eq!(
        (
            vec![(text(&landed), QualityTier::BluRay1080p)],
            false,
            false,
        ),
        (
            movie_files(&storage, &movie).await,
            held.exists(),
            library.path().join("Heat (1995)").exists(),
        ),
        "the download lands in the folder holding the movie's file, under the scheme's name, \
         and replaces that file: {outcome:?}",
    );
}

#[tokio::test]
async fn a_same_content_upgrade_replaces_the_held_file_through_the_probe() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, source) = download(
        "Heat.1995.1080p.BluRay.x264-GRP",
        RUNTIME + Duration::from_secs(30),
    );

    let outcome = import_movie(&storage, &movie, &client).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            Some(text(&landed)),
            vec![(text(&landed), QualityTier::BluRay1080p)],
            (false, true, true),
            vec![event("replaced", &[("from", &held), ("kept", &landed)])],
        ),
        (
            upgraded_path(&outcome),
            movie_files(&storage, &movie).await,
            (held.exists(), landed.exists(), source.exists()),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a better copy of the held file's length replaces it, and the held file is deleted",
    );
}

#[tokio::test]
async fn a_replaced_file_outside_every_movie_root_stays_on_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let elsewhere = TempDir::new().expect("outside every root");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &elsewhere.path().join("Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);

    let outcome = import_movie(&storage, &movie, &client).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            Some(text(&landed)),
            vec![(text(&landed), QualityTier::BluRay1080p)],
            true,
        ),
        (
            upgraded_path(&outcome),
            movie_files(&storage, &movie).await,
            held.exists(),
        ),
        "the replaced row goes, but a file outside every movie root is never deleted",
    );
}

#[tokio::test]
async fn a_better_copy_replaces_every_held_cut_and_reports_the_best_replaced_tier() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let folder = library.path().join("Heat (1995)");
    let theatrical = put(&folder.join("Heat (1995) WEBDL-720p.mkv"), RUNTIME, "cut");
    let extended = put(
        &folder.join("Heat (1995) Extended Bluray-1080p.mkv"),
        longer(RUNTIME),
        "extended",
    );
    record_movie(&storage, &movie, &theatrical, QualityTier::WebDl720p).await;
    record_movie(&storage, &movie, &extended, QualityTier::BluRay1080p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.WEB-DL.x264-GRP", RUNTIME);

    let outcome = import_movie(&storage, &movie, &client).await;

    let landed = movie_scheme(library.path(), QualityTier::WebDl1080p, "mkv");
    let mut replaced = vec![
        event("replaced", &[("from", &theatrical), ("kept", &landed)]),
        event("replaced", &[("from", &extended), ("kept", &landed)]),
    ];
    replaced.sort();
    let mut events = settled_events(&storage, "movie", movie.id).await;
    events.sort();
    assert_eq!(
        (
            Some(QualityTier::BluRay1080p),
            vec![(text(&landed), QualityTier::WebDl1080p)],
            (false, false),
            replaced,
        ),
        (
            replaced_quality(&outcome),
            movie_files(&storage, &movie).await,
            (theatrical.exists(), extended.exists()),
            events,
        ),
        "a better copy replaces every held cut, and the best replaced tier is reported: \
         {outcome:?}",
    );
}

#[tokio::test]
async fn a_better_copy_replaces_the_ranked_held_file_and_keeps_an_unranked_one() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let mut unranked_allowed = profile(MediaType::Movies);
    unranked_allowed.upgrade_allowed = true;
    unranked_allowed.allowed.insert(QualityTier::WebDl480p);
    set_profile(&storage, movie.quality_profile_id, unranked_allowed).await;
    let folder = library.path().join("Heat (1995)");
    let ranked = put(
        &folder.join("Heat (1995) WEBDL-720p.mkv"),
        longer(RUNTIME),
        "ranked",
    );
    let unranked = put(
        &folder.join("Heat (1995) WEBDL-480p.mkv"),
        RUNTIME,
        "unranked",
    );
    record_movie(&storage, &movie, &ranked, QualityTier::WebDl720p).await;
    record_movie(&storage, &movie, &unranked, QualityTier::WebDl480p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);

    let outcome = import_movie(&storage, &movie, &client).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            Some(QualityTier::WebDl720p),
            vec![
                (text(&unranked), QualityTier::WebDl480p),
                (text(&landed), QualityTier::BluRay1080p),
            ],
            (false, true),
            vec![
                event("replaced", &[("from", &ranked), ("kept", &landed)]),
                event("kept_beside", &[("from", &landed), ("beside", &unranked)]),
            ],
        ),
        (
            replaced_quality(&outcome),
            movie_files(&storage, &movie).await,
            (ranked.exists(), unranked.exists()),
            settled_events(&storage, "movie", movie.id).await,
        ),
        "the held file the profile ranks is replaced, the one it does not rank stays beside: \
         {outcome:?}",
    );
}

#[tokio::test]
async fn a_copy_not_ranked_above_the_held_file_is_refused_and_deletes_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat.1995.Theatrical.1080p.BluRay.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::BluRay1080p).await;
    let (_downloads, client, _source) = download(
        "Heat.1995.Extended.Cut.1080p.BluRay.x264-GRP",
        longer(RUNTIME),
    );

    let imported = try_import_movie(&storage, &movie, &client).await;

    assert_eq!(
        (
            true,
            vec![(text(&held), QualityTier::BluRay1080p)],
            true,
            Vec::<MovieHistoryKind>::new(),
            Vec::<(String, String)>::new(),
        ),
        (
            matches!(imported, Err(ImportError::NotAnUpgrade { .. })),
            movie_files(&storage, &movie).await,
            held.exists(),
            movie_history(&storage, &movie).await,
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a copy the profile ranks no higher than the held file is refused, whatever its cut: \
         {imported:?}",
    );
}

#[tokio::test]
async fn a_better_copy_whose_placement_fails_deletes_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library.path().join("Heat.1995.720p.WEB-DL.mkv"),
        longer(RUNTIME),
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    put_bytes(
        &library.path().join("Heat (1995)"),
        b"a file where the folder goes",
    );
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);

    let imported = try_import_movie(&storage, &movie, &client).await;

    assert_eq!(
        (
            true,
            vec![(text(&held), QualityTier::WebDl720p)],
            true,
            Vec::<MovieHistoryKind>::new(),
            Vec::<(String, String)>::new(),
        ),
        (
            imported.is_err(),
            movie_files(&storage, &movie).await,
            held.exists(),
            movie_history(&storage, &movie).await,
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a better copy that cannot be placed records and deletes nothing: {imported:?}",
    );
}

#[tokio::test]
async fn a_better_copy_whose_record_fails_deletes_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        longer(RUNTIME),
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    sqlx::query(
        "CREATE TRIGGER refuse_the_landing BEFORE INSERT ON movie_files \
         BEGIN SELECT RAISE(ABORT, 'the record is refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("arm the failing write");

    let imported = try_import_movie(&storage, &movie, &client).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            true,
            vec![(text(&held), QualityTier::WebDl720p)],
            (true, true),
        ),
        (
            imported.is_err(),
            movie_files(&storage, &movie).await,
            (held.exists(), landed.exists()),
        ),
        "a better copy whose record fails stays unrecorded where it was placed, and the held \
         file stays: {imported:?}",
    );
}

#[tokio::test]
async fn an_out_of_profile_upgrade_is_kept_beside_the_held_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-480p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl480p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);

    let outcome = import_movie(&storage, &movie, &client).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            true,
            vec![
                (text(&held), QualityTier::WebDl480p),
                (text(&landed), QualityTier::BluRay1080p),
            ],
            true,
        ),
        (
            matches!(outcome, ImportOutcome::Imported { .. }),
            movie_files(&storage, &movie).await,
            held.exists(),
        ),
        "a held file of a tier the profile does not rank is never the same content: both stay",
    );
}

#[tokio::test]
async fn a_placed_but_unrecorded_upgrade_is_taken_on_the_next_pass() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    let placed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    std::fs::hard_link(&source, &placed).expect("the stopped pass placed its copy");

    let outcome = import_movie(&storage, &movie, &client).await;

    assert_eq!(
        (
            Some(text(&placed)),
            vec![(text(&placed), QualityTier::BluRay1080p)],
            false,
        ),
        (
            upgraded_path(&outcome),
            movie_files(&storage, &movie).await,
            held.exists(),
        ),
        "the next pass takes the better copy it placed and replaces the held file",
    );
}

#[tokio::test]
async fn a_taken_over_upgrade_whose_record_fails_stays_on_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    let placed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    std::fs::hard_link(&source, &placed).expect("the stopped pass placed its copy");
    sqlx::query(
        "CREATE TRIGGER settle_record_fails BEFORE INSERT ON activity_event \
         BEGIN SELECT RAISE(ABORT, 'the record is refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("arm the failing write");

    let imported = try_import_movie(&storage, &movie, &client).await;

    assert_eq!(
        (
            true,
            vec![(text(&held), QualityTier::WebDl720p)],
            (true, true)
        ),
        (
            imported.is_err(),
            movie_files(&storage, &movie).await,
            (held.exists(), placed.exists()),
        ),
        "a copy this pass did not place stays on disk, unrecorded, when its record fails",
    );
}

#[tokio::test]
async fn a_file_another_row_records_is_never_taken_over() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    let placed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    std::fs::hard_link(&source, &placed).expect("a file with the download's bytes");
    storage
        .episode_files()
        .create(&NewEpisodeFile {
            path: text(&placed),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(2),
            grab_id: None,
        })
        .await
        .expect("another title's row");

    let outcome = import_movie(&storage, &movie, &client).await;

    assert_eq!(
        (
            true,
            vec![(text(&held), QualityTier::WebDl720p)],
            (true, true)
        ),
        (
            matches!(outcome, ImportOutcome::Conflict { .. }),
            movie_files(&storage, &movie).await,
            (held.exists(), placed.exists()),
        ),
        "a file another row records is a conflict, never taken over: {outcome:?}",
    );
}

#[tokio::test]
async fn an_upgrades_subtitle_follows_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    let subtitle = put_bytes(&held.with_extension("en.srt"), b"the held file's subtitle");
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);

    let outcome = import_movie(&storage, &movie, &client).await;

    let landed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    assert_eq!(
        (
            Some(text(&landed)),
            false,
            Some(b"the held file's subtitle".to_vec())
        ),
        (
            upgraded_path(&outcome),
            subtitle.exists(),
            std::fs::read(landed.with_extension("en.srt")).ok(),
        ),
        "the replaced file's subtitle takes the upgrade's name beside it",
    );
}

// The scan's settle holds the turn; the import's landing waits for it. An import
// on a turn of its own finishes well inside the yields given it.
#[tokio::test]
async fn a_movie_upgrade_waits_for_a_running_scan_settle() {
    const TURNS_A_FREE_IMPORT_NEEDS: usize = 100_000;
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    let adoptions = AdoptionLock::default();
    let settling = adoptions.turn().await;

    let import = tokio::spawn({
        let (storage, movie, adoptions) = (storage.clone(), movie.clone(), adoptions.clone());
        async move {
            let (bus, _dispatch) = EventBus::start(BusConfig::default(), Vec::new()).expect("bus");
            let hint = MatchHint {
                movie_id: Some(movie.id),
                grab_id: None,
            };
            ImportPipeline::new(&storage, &bus, &[], adoptions)
                .measured_by(Some(common::lengths()))
                .on_download_complete(&client, DOWNLOAD, &hint, at(7_000))
                .await
                .expect("the import runs")
        }
    });
    for _ in 0..TURNS_A_FREE_IMPORT_NEEDS {
        if import.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    let waited = (!import.is_finished(), held.exists());
    drop(settling);
    let outcomes = import.await.expect("the import task joins");

    assert_eq!(
        ((true, true), true, false),
        (
            waited,
            outcomes.first().and_then(upgraded_path).is_some(),
            held.exists(),
        ),
        "the import replaces nothing while the settle holds the turn, then replaces the file",
    );
}

async fn seed_upgradable_series(storage: &Storage, library: &Path) -> Series {
    let series = seed_series(storage, library, &[1]).await;
    allow_upgrades(storage, series.quality_profile_id, MediaType::Tv).await;
    let episode = episode_id(storage, &series, 1).await;
    storage
        .episodes()
        .set_monitored(episode, true)
        .await
        .expect("monitor");
    series
}

async fn record_episode(storage: &Storage, series: &Series, path: &Path, quality: QualityTier) {
    let file = storage
        .episode_files()
        .create(&NewEpisodeFile {
            path: text(path),
            size_bytes: 1,
            quality: Some(quality),
            parsed: None,
            imported_at: at(2),
            grab_id: None,
        })
        .await
        .expect("the held row");
    storage
        .episode_files()
        .attach(file.id, &[episode_id(storage, series, 1).await])
        .await
        .expect("attach");
}

async fn import_episode(
    storage: &Storage,
    client: &FakeDownloadClient,
) -> Result<TvImportOutcome, ImportError> {
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("bus");
    TvImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()))
        .on_download_complete(client, DOWNLOAD, None, at(7_000))
        .await
        .map(|mut outcomes| outcomes.remove(0))
}

#[tokio::test]
async fn a_better_episode_copy_of_another_length_replaces_the_held_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_upgradable_series(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-720p.mkv"),
        EPISODE,
        "held",
    );
    record_episode(&storage, &series, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) =
        download("Show.S01E01.1080p.BluRay.x264-GRP", longer(EPISODE));

    let outcome = import_episode(&storage, &client).await.expect("import");

    let landed = episode_scheme(library.path(), 1, QualityTier::BluRay1080p);
    let episode = episode_id(&storage, &series, 1).await;
    assert_eq!(
        (
            Some(Some(QualityTier::WebDl720p)),
            vec![(text(&landed), Some(QualityTier::BluRay1080p))],
            false,
            vec![event("replaced", &[("from", &held), ("kept", &landed)])],
        ),
        (
            match &outcome {
                TvImportOutcome::Upgraded {
                    previous_quality, ..
                } => Some(*previous_quality),
                _ => None,
            },
            episode_files(&storage, &series, 1).await,
            held.exists(),
            settled_events(&storage, "episode", episode).await,
        ),
        "a better episode file of another length replaces the held one: {outcome:?}",
    );
}

#[tokio::test]
async fn an_episode_upgrade_lands_in_the_folder_the_series_already_uses() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_upgradable_series(&storage, library.path()).await;
    let season = library.path().join("Show (2008)/Season 01");
    let held = put(&season.join("Show.S01E01.720p.WEB-DL.mkv"), EPISODE, "held");
    record_episode(&storage, &series, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) =
        download("Show.S01E01.1080p.BluRay.x264-GRP", longer(EPISODE));

    let outcome = import_episode(&storage, &client).await.expect("import");

    let scheme = episode_scheme(library.path(), 1, QualityTier::BluRay1080p);
    let landed = season.join(scheme.file_name().expect("a name"));
    assert_eq!(
        (vec![text(&landed)], false, false),
        (
            episode_paths(&storage, &series, 1).await,
            held.exists(),
            library.path().join("Show").exists(),
        ),
        "the download lands in the season folder the series' files use and replaces the \
         held file: {outcome:?}",
    );
}

#[tokio::test]
async fn a_same_content_episode_upgrade_replaces_the_held_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_upgradable_series(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-720p.mkv"),
        EPISODE,
        "held",
    );
    record_episode(&storage, &series, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Show.S01E01.1080p.BluRay.x264-GRP", EPISODE);

    let outcome = import_episode(&storage, &client).await.expect("import");

    let landed = episode_scheme(library.path(), 1, QualityTier::BluRay1080p);
    let episode = episode_id(&storage, &series, 1).await;
    assert_eq!(
        (
            true,
            vec![(text(&landed), Some(QualityTier::BluRay1080p))],
            false,
            vec![event("replaced", &[("from", &held), ("kept", &landed)])],
        ),
        (
            matches!(outcome, TvImportOutcome::Upgraded { .. }),
            episode_files(&storage, &series, 1).await,
            held.exists(),
            settled_events(&storage, "episode", episode).await,
        ),
        "a better copy of the episode's file replaces it: {outcome:?}",
    );
}

#[tokio::test]
async fn a_placed_but_unrecorded_episode_upgrade_is_taken_on_the_next_pass() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_upgradable_series(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-720p.mkv"),
        EPISODE,
        "held",
    );
    record_episode(&storage, &series, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, source) = download("Show.S01E01.1080p.BluRay.x264-GRP", EPISODE);
    let placed = episode_scheme(library.path(), 1, QualityTier::BluRay1080p);
    std::fs::hard_link(&source, &placed).expect("the stopped pass placed its copy");

    let outcome = import_episode(&storage, &client).await.expect("import");

    assert_eq!(
        (
            true,
            vec![(text(&placed), Some(QualityTier::BluRay1080p))],
            false
        ),
        (
            matches!(outcome, TvImportOutcome::Upgraded { .. }),
            episode_files(&storage, &series, 1).await,
            held.exists(),
        ),
        "the next pass takes the better episode file it placed: {outcome:?}",
    );
}

// Yields until `task` finishes or an import on a turn of its own would have;
// `true` while it still waits.
async fn still_waiting<T>(task: &JoinHandle<T>) -> bool {
    const TURNS_A_FREE_IMPORT_NEEDS: usize = 100_000;
    for _ in 0..TURNS_A_FREE_IMPORT_NEEDS {
        if task.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    !task.is_finished()
}

fn spawn_movie_import(
    storage: &Storage,
    movie: &Movie,
    client: FakeDownloadClient,
    adoptions: &AdoptionLock,
) -> JoinHandle<Result<Vec<ImportOutcome>, ImportError>> {
    let (storage, movie, adoptions) = (storage.clone(), movie.clone(), adoptions.clone());
    tokio::spawn(async move {
        let (bus, _dispatch) = EventBus::start(BusConfig::default(), Vec::new()).expect("bus");
        let hint = MatchHint {
            movie_id: Some(movie.id),
            grab_id: None,
        };
        ImportPipeline::new(&storage, &bus, &[], adoptions)
            .on_download_complete(&client, DOWNLOAD, &hint, at(7_000))
            .await
    })
}

// The scan's settle, on its turn, replaces the 720p file with a copy at the
// profile's cutoff; the import that waited judges what the settle left.
#[tokio::test]
async fn an_import_waiting_for_the_scan_judges_the_files_the_scan_left() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    let adoptions = AdoptionLock::default();
    let settling = adoptions.turn().await;
    let import = spawn_movie_import(&storage, &movie, client, &adoptions);
    let waited = still_waiting(&import).await;
    let better = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "the scan's better copy",
    );
    sqlx::query("DELETE FROM movie_files WHERE path = ?")
        .bind(text(&held))
        .execute(storage.pool().write())
        .await
        .expect("the scan removes the replaced row");
    std::fs::remove_file(&held).expect("the scan deletes the replaced file");
    record_movie(&storage, &movie, &better, QualityTier::WebDl1080p).await;
    drop(settling);

    let imported = import.await.expect("the import task joins");

    assert_eq!(
        (true, true, vec![(text(&better), QualityTier::WebDl1080p)]),
        (
            waited,
            matches!(imported, Err(ImportError::CutoffSatisfied { .. })),
            movie_files(&storage, &movie).await,
        ),
        "the import refuses a download once the scan left the movie at its cutoff: {imported:?}",
    );
}

#[tokio::test]
async fn a_taken_over_landing_beside_a_held_file_waits_for_the_scans_turn() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_upgradable_movie(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-1080p.mkv"),
        RUNTIME,
        "held at the cutoff",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl1080p).await;
    let (_downloads, client, source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    let placed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    std::fs::hard_link(&source, &placed).expect("a stopped pass placed its copy");
    let adoptions = AdoptionLock::default();
    let settling = adoptions.turn().await;
    let import = spawn_movie_import(&storage, &movie, client, &adoptions);
    let waited = (
        still_waiting(&import).await,
        movie_files(&storage, &movie).await,
    );
    drop(settling);
    let imported = import.await.expect("the import task joins");

    assert_eq!(
        (
            (true, vec![(text(&held), QualityTier::WebDl1080p)]),
            vec![
                (text(&held), QualityTier::WebDl1080p),
                (text(&placed), QualityTier::BluRay1080p),
            ],
        ),
        (waited, movie_files(&storage, &movie).await),
        "a placed copy is recorded beside the held file only on the import's turn: {imported:?}",
    );
}

#[tokio::test]
async fn a_taken_over_file_landed_beside_a_held_one_records_a_kept_beside_event() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let movie = seed_movie_running(&storage, library.path(), None).await;
    let held = put(
        &library
            .path()
            .join("Heat (1995)/Heat (1995) WEBDL-720p.mkv"),
        RUNTIME,
        "held",
    );
    record_movie(&storage, &movie, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, source) = download("Heat.1995.1080p.BluRay.x264-GRP", RUNTIME);
    let placed = movie_scheme(library.path(), QualityTier::BluRay1080p, "mkv");
    std::fs::hard_link(&source, &placed).expect("the stopped pass placed its copy");

    let outcome = import_movie(&storage, &movie, &client).await;

    assert_eq!(
        (
            vec![
                (text(&held), QualityTier::WebDl720p),
                (text(&placed), QualityTier::BluRay1080p),
            ],
            vec![event(
                "kept_beside",
                &[("from", &placed), ("beside", &held)]
            )],
        ),
        (
            movie_files(&storage, &movie).await,
            settled_events(&storage, "movie", movie.id).await,
        ),
        "a file recorded beside the held file is a kept_beside event: {outcome:?}",
    );
}

#[tokio::test]
async fn an_import_waiting_for_the_scan_judges_the_episode_files_the_scan_left() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_upgradable_series(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-720p.mkv"),
        EPISODE,
        "held",
    );
    record_episode(&storage, &series, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, _source) = download("Show.S01E01.1080p.BluRay.x264-GRP", EPISODE);
    let adoptions = AdoptionLock::default();
    let settling = adoptions.turn().await;
    let import = spawn_episode_import(&storage, client, &adoptions);
    let waited = still_waiting(&import).await;
    let better = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "the scan's better copy",
    );
    sqlx::query("DELETE FROM episode_files WHERE path = ?")
        .bind(text(&held))
        .execute(storage.pool().write())
        .await
        .expect("the scan removes the replaced row");
    std::fs::remove_file(&held).expect("the scan deletes the replaced file");
    record_episode(&storage, &series, &better, QualityTier::WebDl1080p).await;
    drop(settling);

    let outcomes = import.await.expect("the import task joins");

    assert_eq!(
        (
            true,
            true,
            vec![(text(&better), Some(QualityTier::WebDl1080p))]
        ),
        (
            waited,
            matches!(
                outcomes.as_deref(),
                Ok([TvImportOutcome::NotAnUpgrade { .. }])
            ),
            episode_files(&storage, &series, 1).await,
        ),
        "the import refuses a download once the scan left the episode at its cutoff: \
         {outcomes:?}",
    );
}

fn spawn_episode_import(
    storage: &Storage,
    client: FakeDownloadClient,
    adoptions: &AdoptionLock,
) -> JoinHandle<Result<Vec<TvImportOutcome>, ImportError>> {
    let (storage, adoptions) = (storage.clone(), adoptions.clone());
    tokio::spawn(async move {
        let (bus, _dispatch) = EventBus::start(BusConfig::default(), Vec::new()).expect("bus");
        TvImportPipeline::new(&storage, &bus, &[], adoptions)
            .on_download_complete(&client, DOWNLOAD, None, at(7_000))
            .await
    })
}

#[tokio::test]
async fn a_taken_over_episode_landing_beside_a_held_file_waits_for_the_scans_turn() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_upgradable_series(&storage, library.path()).await;
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-1080p.mkv"),
        EPISODE,
        "held at the cutoff",
    );
    record_episode(&storage, &series, &held, QualityTier::WebDl1080p).await;
    let (_downloads, client, source) = download("Show.S01E01.1080p.BluRay.x264-GRP", EPISODE);
    let placed = episode_scheme(library.path(), 1, QualityTier::BluRay1080p);
    std::fs::hard_link(&source, &placed).expect("a stopped pass placed its copy");
    let adoptions = AdoptionLock::default();
    let settling = adoptions.turn().await;
    let import = spawn_episode_import(&storage, client, &adoptions);
    let waited = (
        still_waiting(&import).await,
        episode_files(&storage, &series, 1).await,
    );
    drop(settling);
    let imported = import.await.expect("the import task joins");

    let mut both = vec![
        (text(&held), Some(QualityTier::WebDl1080p)),
        (text(&placed), Some(QualityTier::BluRay1080p)),
    ];
    both.sort();
    assert_eq!(
        (
            (true, vec![(text(&held), Some(QualityTier::WebDl1080p))]),
            both,
        ),
        (waited, episode_files(&storage, &series, 1).await),
        "a placed episode copy is recorded beside the held file only on the import's turn: \
         {imported:?}",
    );
}

#[tokio::test]
async fn a_taken_over_episode_file_the_gate_refuses_records_a_kept_beside_event() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = TempDir::new().expect("library");
    let series = seed_series(&storage, library.path(), &[1]).await;
    let episode = episode_id(&storage, &series, 1).await;
    storage
        .episodes()
        .set_monitored(episode, true)
        .await
        .expect("monitor");
    let held = put(
        &library
            .path()
            .join("Show/Season 1/Show - S01E01 WEBDL-720p.mkv"),
        EPISODE,
        "held",
    );
    record_episode(&storage, &series, &held, QualityTier::WebDl720p).await;
    let (_downloads, client, source) = download("Show.S01E01.1080p.BluRay.x264-GRP", EPISODE);
    let placed = episode_scheme(library.path(), 1, QualityTier::BluRay1080p);
    std::fs::hard_link(&source, &placed).expect("the stopped pass placed its copy");

    let outcome = import_episode(&storage, &client).await;

    let mut both = vec![
        (text(&held), Some(QualityTier::WebDl720p)),
        (text(&placed), Some(QualityTier::BluRay1080p)),
    ];
    both.sort();
    assert_eq!(
        (
            both,
            vec![event(
                "kept_beside",
                &[("from", &placed), ("beside", &held)]
            )],
        ),
        (
            episode_files(&storage, &series, 1).await,
            settled_events(&storage, "episode", episode).await,
        ),
        "a placed episode file the gate refuses is recorded beside the held one: {outcome:?}",
    );
}
