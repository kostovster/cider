use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::{
    GrabTargetKind, MediaType, ProfileLanguage, QualityProfile, QualityTier, RootFolder,
    SeriesStatus, TrackFile, TvdbId,
};
use cider_storage::test_util::{TestStorage, at, seed_title, storage};
use cider_storage::{
    GrabTarget, NewEpisode, NewEpisodeFile, NewQualityProfile, NewRootFolder, NewSeason, NewSeries,
    NewTrack, NewTrackFile, Storage,
};
use lofty::file::TaggedFileExt as _;
use lofty::prelude::Accessor as _;
use tempfile::TempDir;

use crate::audio_fixtures;
use crate::music::tags::{SongTags, SourceRelease, TitleTags};

use super::{
    Destination, Origin, Placed, Placement, TitleFolder, TitleLevel, delete_from_library, home_of,
    owning_root, place_one, season_files,
};

const ALBUM_ID: i64 = 9;

#[test]
fn a_title_folder_is_the_movie_folder_the_series_folder_or_the_album_folder() {
    let roots = [PathBuf::from("/media/movies"), PathBuf::from("/media")];
    let of = |media, path: &str| {
        TitleFolder::of(media, Path::new(path), &roots).map(|folder| folder.path().to_path_buf())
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
        owning_root(roots, MediaType::Tv, Path::new("/lib/tv/show/ep.mkv")).map(|found| found.id)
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

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("folder")).expect("mkdir");
    std::fs::write(path, bytes).expect("write");
}

fn album_destination(root: &TempDir) -> Destination {
    let scheme = root.path().join("Artist/Album (2003)/02 - Song.flac");
    let home = TitleFolder::of(MediaType::Music, &scheme, &[root.path()]).expect("an album folder");
    Destination::in_home(home, &scheme).expect("a destination")
}

fn title_tags() -> TitleTags {
    TitleTags {
        album: "Album".to_owned(),
        album_artist: "Artist".to_owned(),
        year: Some(2003),
        song: Some(SongTags {
            title: None,
            disc: 1,
            disc_total: 1,
            track: 2,
            track_total: 10,
            recording: None,
        }),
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
