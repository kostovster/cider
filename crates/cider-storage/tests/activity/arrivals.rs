use cider_core::{
    EpisodeHistoryKind, GrabStatus, GrabTargetKind, MovieFile, MovieHistoryKind, QualityTier,
    TrackHistoryKind,
};
use cider_storage::repo::{Arrivals, ArrivedEpisodes, ArrivedMovie, ArrivedSeries};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    GrabTarget, GrabbedBy, NewEpisodeFile, NewEpisodeHistory, NewGrab, NewMovieFile,
    NewMovieImport, NewTrackFile, Storage,
};

use crate::feed::{
    episode_event, grab, movie_event, seed_album, seed_movie, seed_series, track_event,
};

const SINCE: i64 = 1_000;

#[tokio::test]
async fn arrivals_count_each_title_once_and_name_a_lone_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (lone, _, lone_episodes) = seed_series(&storage, "Severance", 3).await;
    let (several, _, several_episodes) = seed_series(&storage, "Andor", 3).await;
    let (_, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 2).await;
    let grab = grab(&storage, "any", None, 1).await;
    hold_movie(&storage, movie, Some(grab)).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 1_010).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 1_020).await;
    hold_episode(&storage, lone_episodes[1], Some(grab)).await;
    for time in [1_011, 1_012] {
        episode_event(
            &storage,
            lone_episodes[1],
            EpisodeHistoryKind::Imported,
            time,
        )
        .await;
    }
    for episode in &several_episodes[..2] {
        hold_episode(&storage, *episode, Some(grab)).await;
        episode_event(&storage, *episode, EpisodeHistoryKind::Imported, 1_030).await;
    }
    for track in tracks {
        hold_track(&storage, track, Some(grab)).await;
        track_event(&storage, track, TrackHistoryKind::Imported, None, 1_040).await;
    }

    assert_eq!(
        Arrivals {
            movies: vec![ArrivedMovie {
                movie_id: movie,
                title: "Furiosa".to_owned(),
                poster_url: None,
                arrived_at: 1_020,
            }],
            series: vec![
                ArrivedSeries {
                    series_id: several,
                    title: "Andor".to_owned(),
                    poster_url: None,
                    episodes: ArrivedEpisodes::Several(2),
                },
                ArrivedSeries {
                    series_id: lone,
                    title: "Severance".to_owned(),
                    poster_url: None,
                    episodes: ArrivedEpisodes::One {
                        episode_id: lone_episodes[1],
                        season_number: 2,
                        number: 2,
                    },
                },
            ],
            albums: 1,
        },
        arrived(&storage).await,
    );
}

#[tokio::test]
async fn an_adopted_file_is_no_arrival() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_, _, episodes) = seed_series(&storage, "Severance", 1).await;
    let (_, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    hold_movie(&storage, movie, None).await;
    hold_episode(&storage, episodes[0], None).await;
    hold_track(&storage, tracks[0], None).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 1_010).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 1_010).await;
    track_event(&storage, tracks[0], TrackHistoryKind::Imported, None, 1_010).await;

    assert_eq!(nothing(), arrived(&storage).await);
}

#[tokio::test]
async fn a_better_copy_is_no_arrival() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_, _, episodes) = seed_series(&storage, "Severance", 1).await;
    let (_, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    let grab = grab(&storage, "any", None, 1).await;
    hold_movie(&storage, movie, Some(grab)).await;
    hold_episode(&storage, episodes[0], Some(grab)).await;
    hold_track(&storage, tracks[0], Some(grab)).await;
    movie_event(&storage, movie, MovieHistoryKind::Upgraded, 1_010).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Upgraded, 1_010).await;
    track_event(&storage, tracks[0], TrackHistoryKind::Upgraded, None, 1_010).await;

    assert_eq!(nothing(), arrived(&storage).await);
}

#[tokio::test]
async fn a_better_copy_of_an_adopted_file_is_no_arrival() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_, _, episodes) = seed_series(&storage, "Severance", 1).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 1_010).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 1_010).await;

    better_copy_lands(&storage, movie, episodes[0], 1_100).await;

    assert_eq!(nothing(), arrived(&storage).await);
}

#[tokio::test]
async fn a_download_and_its_better_copy_arrive_once_on_the_day_the_first_came() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_, _, episodes) = seed_series(&storage, "Severance", 1).await;
    download_ends(&storage, movie, episodes[0], 1_005).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 1_010).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 1_010).await;

    better_copy_lands(&storage, movie, episodes[0], 1_100).await;

    let arrivals = arrived(&storage).await;
    assert_eq!(
        (vec![(movie, 1_010)], 1),
        (
            arrivals
                .movies
                .iter()
                .map(|movie| (movie.movie_id, movie.arrived_at))
                .collect::<Vec<_>>(),
            arrivals.series.len(),
        ),
    );
}

#[tokio::test]
async fn a_file_adopted_while_its_better_copy_downloads_is_no_arrival() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_, _, episodes) = seed_series(&storage, "Severance", 1).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 1_102).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 1_102).await;

    better_copy_lands(&storage, movie, episodes[0], 1_100).await;

    assert_eq!(nothing(), arrived(&storage).await);
}

#[tokio::test]
async fn a_copy_picked_by_hand_over_a_held_one_arrives_when_recorded_as_imported() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let held = hold_movie(
        &storage,
        movie,
        Some(grab(&storage, "first", None, 1).await),
    )
    .await;
    let picked = storage
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie,
            }),
            by: GrabbedBy::Operator { episode_id: None },
            ..test_util::new_grab("rid-picked", "Furiosa.720p", 1_000)
        })
        .await
        .expect("the pick is stored")
        .id;
    storage
        .movie_files()
        .record_import(NewMovieImport {
            file: NewMovieFile {
                path: "/data/movies/Furiosa/picked.mkv".to_owned(),
                added_at: at(1_010),
                ..movie_file(movie, Some(picked))
            },
            replaced: &[held],
            is_upgrade: false,
            detail: None,
            monitors_movie: false,
            settled: &[],
        })
        .await
        .expect("the picked copy is recorded");

    assert_eq!(
        vec![(movie, 1_010)],
        arrived(&storage)
            .await
            .movies
            .iter()
            .map(|movie| (movie.movie_id, movie.arrived_at))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn an_arrival_whose_file_is_gone_is_not_counted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_, _, episodes) = seed_series(&storage, "Severance", 1).await;
    let (_, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 1_010).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 1_010).await;
    track_event(&storage, tracks[0], TrackHistoryKind::Imported, None, 1_010).await;

    assert_eq!(nothing(), arrived(&storage).await);
}

#[tokio::test]
async fn arrivals_older_than_the_window_are_left_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let grab = grab(&storage, "any", None, 1).await;
    let mut movies = Vec::new();
    for (title, time) in [("Before", SINCE - 1), ("From", SINCE), ("After", SINCE + 1)] {
        let movie = seed_movie(&storage, title).await;
        hold_movie(&storage, movie, Some(grab)).await;
        movie_event(&storage, movie, MovieHistoryKind::Imported, time).await;
        movies.push(movie);
    }
    let (_, _, episodes) = seed_series(&storage, "Severance", 1).await;
    hold_episode(&storage, episodes[0], Some(grab)).await;
    episode_event(
        &storage,
        episodes[0],
        EpisodeHistoryKind::Imported,
        SINCE - 1,
    )
    .await;
    let (_, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    hold_track(&storage, tracks[0], Some(grab)).await;
    track_event(
        &storage,
        tracks[0],
        TrackHistoryKind::Imported,
        None,
        SINCE - 1,
    )
    .await;

    let arrivals = arrived(&storage).await;
    assert_eq!(
        vec![movies[2], movies[1]],
        arrivals
            .movies
            .iter()
            .map(|movie| movie.movie_id)
            .collect::<Vec<_>>(),
        "newest arrival first, the window's first second in it",
    );
    assert_eq!((0, 0), (arrivals.series.len(), arrivals.albums));
}

async fn arrived(storage: &Storage) -> Arrivals {
    storage
        .activity()
        .arrivals_since(SINCE)
        .await
        .expect("the arrivals read")
}

// A grab of each, begun at `from` and ended as imported ten seconds later.
async fn download_ends(storage: &Storage, movie: i64, episode: i64, from: i64) -> [i64; 2] {
    let series = storage
        .episodes()
        .by_id(episode)
        .await
        .expect("the episode reads")
        .expect("the episode is stored")
        .series_id;
    let mut grabs = [0; 2];
    for (grabbed, (kind, id)) in grabs.iter_mut().zip([
        (GrabTargetKind::Movie, movie),
        (GrabTargetKind::Series, series),
    ]) {
        *grabbed = grab(storage, "download", Some(GrabTarget { kind, id }), from).await;
        storage
            .grab_history()
            .mark_status(*grabbed, GrabStatus::Imported, from + 10)
            .await
            .expect("the grab is imported");
    }
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id: episode,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grabs[1]),
            created_at: at(from),
        })
        .await
        .expect("the grab names its episode");
    grabs
}

async fn better_copy_lands(storage: &Storage, movie: i64, episode: i64, from: i64) {
    let [of_movie, of_episode] = download_ends(storage, movie, episode, from).await;
    hold_movie(storage, movie, Some(of_movie)).await;
    hold_episode(storage, episode, Some(of_episode)).await;
    movie_event(storage, movie, MovieHistoryKind::Upgraded, from + 5).await;
    episode_event(storage, episode, EpisodeHistoryKind::Upgraded, from + 5).await;
}

const fn nothing() -> Arrivals {
    Arrivals {
        movies: Vec::new(),
        series: Vec::new(),
        albums: 0,
    }
}

fn movie_file(movie_id: i64, grab_id: Option<i64>) -> NewMovieFile {
    NewMovieFile {
        movie_id,
        path: format!("/data/movies/{movie_id}.mkv"),
        size_bytes: 1,
        quality: QualityTier::WebDl1080p,
        added_at: at(1),
        grab_id,
    }
}

async fn hold_movie(storage: &Storage, movie_id: i64, grab_id: Option<i64>) -> MovieFile {
    storage
        .movie_files()
        .insert(&movie_file(movie_id, grab_id))
        .await
        .expect("the movie's file is seeded")
}

async fn hold_episode(storage: &Storage, episode_id: i64, grab_id: Option<i64>) {
    let file = storage
        .episode_files()
        .create(&NewEpisodeFile {
            path: format!("/data/tv/{episode_id}.mkv"),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(1),
            grab_id,
        })
        .await
        .expect("the episode's file is seeded");
    storage
        .episode_files()
        .attach(file.id, &[episode_id])
        .await
        .expect("the file backs the episode");
}

async fn hold_track(storage: &Storage, track_id: i64, grab_id: Option<i64>) {
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id,
            path: format!("/data/music/{track_id}.flac"),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(1),
            grab_id,
        })
        .await
        .expect("the track's file is seeded");
}
