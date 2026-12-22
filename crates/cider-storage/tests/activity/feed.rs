use std::collections::HashSet;

use cider_core::{
    EpisodeHistoryKind, GrabTargetKind, MediaType, MovieHistoryKind, QualityTier, ReleaseType,
    TrackHistoryKind,
};
use cider_storage::repo::{
    ActivityCursor, ActivityFilter, ActivityKind, ActivityKinds, ActivityMedia, ActivityRecord,
    ActivitySubject, AutoUnmonitorReason, NewAlbum, NewEpisode, NewEpisodeHistory, NewMovieHistory,
    NewSeason, NewSeries, NewTrack, NewTrackHistory,
};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{GrabTarget, NewCleanupRun, NewGrab, NewMovie, Storage};

pub async fn seed_movie(storage: &Storage, title: &str) -> i64 {
    let placement = Placement::seed(
        storage,
        &format!("/data/movies/{title}"),
        test_util::quality_profile(
            title,
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let tmdb = u32::try_from(placement.root_folder_id).expect("id");
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            ..test_util::new_movie(tmdb, title, placement)
        })
        .await
        .expect("movie")
        .id
}

// A series with one season of `episodes` episodes: `(series id, season id, episode ids)`.
pub async fn seed_series(storage: &Storage, title: &str, episodes: u16) -> (i64, i64, Vec<i64>) {
    let placement = Placement::seed(
        storage,
        &format!("/data/tv/{title}"),
        test_util::quality_profile(
            title,
            MediaType::Tv,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let tvdb = u32::try_from(placement.root_folder_id).expect("id");
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2008),
            ..test_util::new_series(tvdb, title, placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 2,
            monitored: true,
        })
        .await
        .expect("season");
    let mut ids = Vec::new();
    for number in 1..=episodes {
        ids.push(
            storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: Some(format!("Episode {number}")),
                    aired_at: Some(at(100)),
                    monitored: true,
                })
                .await
                .expect("episode")
                .id,
        );
    }
    (series.id, season.id, ids)
}

// An artist with one album of `tracks` tracks: `(album id, track ids)`.
pub async fn seed_album(
    storage: &Storage,
    artist: &str,
    album: &str,
    tracks: u16,
) -> (i64, Vec<i64>) {
    let placement = Placement::seed(
        storage,
        &format!("/data/music/{artist}"),
        test_util::quality_profile(
            artist,
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        ),
    )
    .await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&test_util::new_artist(artist, placement, metadata))
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: album.to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(1)),
            monitored: true,
        })
        .await
        .expect("album");
    let mut ids = Vec::new();
    for number in 1..=tracks {
        ids.push(
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("Track {number}"),
                    duration_ms: None,
                })
                .await
                .expect("track")
                .id,
        );
    }
    (album.id, ids)
}

pub async fn grab(
    storage: &Storage,
    release: &str,
    target: Option<GrabTarget>,
    at_secs: i64,
) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("indexer".to_owned()),
            media_target: target,
            ..test_util::new_grab(&format!("rid-{release}-{at_secs}"), release, at_secs)
        })
        .await
        .expect("grab")
        .id
}

pub async fn movie_event(storage: &Storage, movie_id: i64, event: MovieHistoryKind, at_secs: i64) {
    storage
        .movie_history()
        .insert(&NewMovieHistory {
            movie_id,
            event,
            detail: (event == MovieHistoryKind::Failed).then(|| "disk full".to_owned()),
            created_at: at(at_secs),
        })
        .await
        .expect("movie history");
}

pub async fn episode_event(
    storage: &Storage,
    episode_id: i64,
    kind: EpisodeHistoryKind,
    at_secs: i64,
) {
    let failed = kind == EpisodeHistoryKind::Failed;
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind,
            release_title: Some("Show.S02.1080p".to_owned()),
            quality: None,
            error: failed.then(|| "stalled".to_owned()),
            grab_id: None,
            created_at: at(at_secs),
        })
        .await
        .expect("episode history");
}

pub async fn track_event(
    storage: &Storage,
    track_id: i64,
    kind: TrackHistoryKind,
    release: Option<&str>,
    at_secs: i64,
) {
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id,
            kind,
            release_title: release.map(str::to_owned),
            created_at: at(at_secs),
        })
        .await
        .expect("track history");
}

// A cleanup run whose report lists `movies` as `(movie_id, title)`, in the shape `cider-api`'s `CleanupReport` serialises to.
async fn cleanup_run(storage: &Storage, mode: &str, movies: &[(i64, &str)], ran_at: i64) {
    let movies = movies
        .iter()
        .map(|(id, title)| format!(r#"{{"movie_id":{id},"title":"{title}","bytes":5}}"#))
        .collect::<Vec<_>>()
        .join(",");
    storage
        .cleanup_runs()
        .record(&NewCleanupRun {
            ran_at,
            mode: mode.to_owned(),
            report: format!(
                r#"{{"movies":[{movies}],"episodes":[],"accounts":[],"skipped":0,"reason":null}}"#
            ),
        })
        .await
        .expect("cleanup run");
}

async fn page_all(storage: &Storage, filter: ActivityFilter) -> Vec<ActivityRecord> {
    storage
        .activity()
        .page(filter, None, 50)
        .await
        .expect("page")
        .items
}

fn kinds(rows: &[ActivityRecord]) -> Vec<(ActivityKind, String)> {
    rows.iter()
        .map(|row| (row.kind, row.title.clone()))
        .collect()
}

#[tokio::test]
async fn grabs_come_only_from_grab_history() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_series, _season, episodes) = seed_series(&storage, "Severance", 1).await;
    let (album, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    movie_event(&storage, movie, MovieHistoryKind::Grabbed, 10).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Grabbed, 11).await;
    track_event(&storage, tracks[0], TrackHistoryKind::Grabbed, None, 12).await;
    grab(
        &storage,
        "Pink.Floyd-Animals-FLAC",
        Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album,
        }),
        13,
    )
    .await;

    let rows = page_all(&storage, ActivityFilter::default()).await;
    assert_eq!(
        vec![(ActivityKind::Grabbed, "Animals".to_owned())],
        kinds(&rows)
    );
    let row = &rows[0];
    assert_eq!(Some(ActivityMedia::Album), row.media);
    assert_eq!(Some(album), row.title_id);
    assert_eq!(Some("Pink Floyd".to_owned()), row.artist);
    assert_eq!(Some("Pink.Floyd-Animals-FLAC".to_owned()), row.release);
    assert_eq!(13, row.at);
    assert_eq!(1, row.count);
}

#[tokio::test]
async fn an_untargeted_grab_is_titled_by_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    grab(&storage, "Some.Release.2024", None, 50).await;

    let rows = page_all(&storage, ActivityFilter::default()).await;
    assert_eq!(1, rows.len());
    assert_eq!("Some.Release.2024", rows[0].title);
    assert_eq!(None, rows[0].media);
    assert_eq!(None, rows[0].title_id);
}

#[tokio::test]
async fn a_failed_grab_is_a_failure_when_it_ended_beside_its_grab_entry() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let untargeted = grab(&storage, "Some.Release.2024", None, 50).await;
    storage
        .grab_history()
        .fail_by_id(untargeted, "completed but imported nothing", 1_000)
        .await
        .expect("fail untargeted");
    let movie = seed_movie(&storage, "Furiosa").await;
    let targeted = grab(
        &storage,
        "Furiosa.2024.1080p",
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie,
        }),
        60,
    )
    .await;
    storage
        .grab_history()
        .fail_by_id(targeted, "stalled", 1_100)
        .await
        .expect("fail targeted");

    let rows = page_all(&storage, ActivityFilter::default()).await;
    let summary: Vec<_> = rows
        .iter()
        .map(|row| (row.kind, row.title.clone(), row.at, row.reason.clone()))
        .collect();
    assert_eq!(
        vec![
            (
                ActivityKind::Failed,
                "Furiosa".to_owned(),
                1_100,
                Some("stalled".to_owned())
            ),
            (
                ActivityKind::Failed,
                "Some.Release.2024".to_owned(),
                1_000,
                Some("completed but imported nothing".to_owned())
            ),
            (ActivityKind::Grabbed, "Furiosa".to_owned(), 60, None),
            (
                ActivityKind::Grabbed,
                "Some.Release.2024".to_owned(),
                50,
                None
            ),
        ],
        summary,
        "each grab is a grabbed entry when grabbed and a failed one when it ended"
    );
    assert_eq!(
        Some("Some.Release.2024".to_owned()),
        rows[1].release,
        "an untargeted failure is titled and released by its release"
    );
}

#[tokio::test]
async fn a_title_delete_retirement_is_not_a_failure() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = grab(&storage, "Gone.Release", None, 50).await;
    sqlx::query(
        "UPDATE grab_history SET status = 'failed', failure_reason = 'its library title was deleted' WHERE id = ?1",
    )
    .bind(id)
    .execute(storage.pool().write())
    .await
    .expect("retire as a title delete does");

    assert!(
        page_all(&storage, failures()).await.is_empty(),
        "a grab retired with no end time ended by no download outcome, as the totals agree"
    );
}

#[tokio::test]
async fn track_rows_group_by_album_kind_and_time() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 4).await;
    for track in &tracks[..3] {
        track_event(&storage, *track, TrackHistoryKind::Imported, None, 100).await;
    }
    track_event(&storage, tracks[3], TrackHistoryKind::Upgraded, None, 100).await;
    track_event(&storage, tracks[3], TrackHistoryKind::Imported, None, 200).await;

    let rows = page_all(&storage, ActivityFilter::default()).await;
    let summary: Vec<(ActivityKind, i64, i64)> = rows
        .iter()
        .map(|row| (row.kind, row.at, row.count))
        .collect();
    assert_eq!(
        vec![
            (ActivityKind::Imported, 200, 1),
            (ActivityKind::Upgraded, 100, 1),
            (ActivityKind::Imported, 100, 3),
        ],
        summary,
        "equal times order by the newest row id first"
    );
    assert!(rows.iter().all(|row| row.title_id == Some(album)));
    assert!(
        rows.iter()
            .all(|row| row.media == Some(ActivityMedia::Album))
    );
    assert!(
        rows.iter().all(|row| row.release.is_none()),
        "a per-title entry names no release"
    );
}

#[tokio::test]
async fn episode_rows_group_by_series_kind_and_time() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series, _season, episodes) = seed_series(&storage, "Severance", 3).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 100).await;
    episode_event(&storage, episodes[1], EpisodeHistoryKind::Imported, 100).await;
    episode_event(&storage, episodes[2], EpisodeHistoryKind::Imported, 150).await;

    let rows = page_all(&storage, ActivityFilter::default()).await;
    assert_eq!(2, rows.len());
    let single = &rows[0];
    assert_eq!(
        ActivityKind::Imported,
        single.kind,
        "the newest entry is the single import"
    );
    assert_eq!(1, single.count, "it covers one episode");
    assert_eq!(
        Some(episodes[2]),
        single.episode_id,
        "it names that episode"
    );
    assert_eq!(Some(2), single.season_number, "with its season");
    assert_eq!(Some(3), single.episode_number, "and its number");
    assert_eq!(
        Some("Episode 3".to_owned()),
        single.episode_title,
        "a one-episode entry carries that episode's title"
    );
    let imported = &rows[1];
    assert_eq!(ActivityKind::Imported, imported.kind);
    assert_eq!(2, imported.count);
    assert_eq!(None, imported.episode_id);
    assert_eq!(None, imported.episode_number);
    assert_eq!(
        None, imported.episode_title,
        "a two-episode group carries no episode title"
    );
    assert_eq!(None, imported.release);
    assert!(rows.iter().all(|row| row.title_id == Some(series)));
    assert!(rows.iter().all(|row| row.title == "Severance"));
    assert!(
        rows.iter()
            .all(|row| row.media == Some(ActivityMedia::Series))
    );
}

#[test]
fn an_empty_kind_list_is_no_kind_set() {
    assert_eq!(
        None,
        ActivityKinds::new(Vec::new()),
        "no kinds is not a filter; `None` on the filter means every kind"
    );
}

#[tokio::test]
async fn an_episode_with_an_empty_title_carries_no_episode_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_series, _season, episodes) = seed_series(&storage, "Severance", 1).await;
    sqlx::query("UPDATE episodes SET title = '' WHERE id = ?1")
        .bind(episodes[0])
        .execute(storage.pool().write())
        .await
        .expect("empty title");
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 100).await;

    let rows = page_all(&storage, ActivityFilter::default()).await;
    assert_eq!(1, rows.len(), "the one import is one entry");
    assert_eq!(
        Some(episodes[0]),
        rows[0].episode_id,
        "the entry names its episode"
    );
    assert_eq!(
        None, rows[0].episode_title,
        "an empty stored title is served as none"
    );
}

#[tokio::test]
async fn movie_rows_show_imports_upgrades_and_deletes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 10).await;
    movie_event(&storage, movie, MovieHistoryKind::Upgraded, 20).await;
    movie_event(&storage, movie, MovieHistoryKind::Deleted, 30).await;
    movie_event(&storage, movie, MovieHistoryKind::Failed, 40).await;

    let rows = page_all(&storage, ActivityFilter::default()).await;
    assert_eq!(
        vec![
            ActivityKind::Deleted,
            ActivityKind::Upgraded,
            ActivityKind::Imported,
        ],
        rows.iter().map(|row| row.kind).collect::<Vec<_>>(),
        "a movie's own failure row is not a timeline entry"
    );
    assert!(
        rows.iter().all(|row| row.reason.is_none()),
        "an import, upgrade or delete carries no reason"
    );
    assert!(rows.iter().all(|row| row.title_id == Some(movie)));
}

#[tokio::test]
async fn auto_unmonitors_appear_and_remonitors_and_search_outcomes_do_not() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (series, season, episodes) = seed_series(&storage, "Severance", 1).await;
    let (album, _tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    let events = storage.activity_events();
    for (subject, secs) in [
        (ActivitySubject::Movie(movie), 10),
        (ActivitySubject::Episode(episodes[0]), 20),
        (ActivitySubject::Season(season), 30),
        (ActivitySubject::Album(album), 40),
    ] {
        assert!(
            events
                .auto_unmonitor(subject, AutoUnmonitorReason::CutoffReached, at(secs))
                .await
                .expect("auto unmonitor")
        );
    }
    sqlx::query("UPDATE movies SET monitored = 1 WHERE id = ?1")
        .bind(movie)
        .execute(storage.pool().write())
        .await
        .expect("remonitor");
    sqlx::query(
        "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason)
         VALUES (50, 'album', ?1, 'search_outcome', 'no_results')",
    )
    .bind(album)
    .execute(storage.pool().write())
    .await
    .expect("search outcome");

    let rows = page_all(&storage, ActivityFilter::default()).await;
    assert!(
        rows.iter()
            .all(|row| row.kind == ActivityKind::AutoUnmonitored)
    );
    let summary: Vec<(Option<ActivityMedia>, Option<i64>, String)> = rows
        .iter()
        .map(|row| (row.media, row.title_id, row.title.clone()))
        .collect();
    assert_eq!(
        vec![
            (
                Some(ActivityMedia::Album),
                Some(album),
                "Animals".to_owned()
            ),
            (
                Some(ActivityMedia::Series),
                Some(series),
                "Severance".to_owned()
            ),
            (
                Some(ActivityMedia::Series),
                Some(series),
                "Severance".to_owned()
            ),
            (
                Some(ActivityMedia::Movie),
                Some(movie),
                "Furiosa".to_owned()
            ),
        ],
        summary
    );
    assert!(
        rows.iter()
            .all(|row| row.reason.as_deref() == Some("cutoff_reached"))
    );
    assert_eq!(Some("Pink Floyd".to_owned()), rows[0].artist);
    assert_eq!(Some(2), rows[1].season_number);
    assert_eq!(None, rows[1].episode_id);
    assert_eq!(Some(episodes[0]), rows[2].episode_id);
    assert_eq!(Some(1), rows[2].episode_number);
    assert_eq!(
        None, rows[1].episode_title,
        "a season entry carries no episode title"
    );
    assert_eq!(
        Some("Episode 1".to_owned()),
        rows[2].episode_title,
        "an episode's auto-unmonitor carries its title"
    );
}

#[tokio::test]
async fn cleanups_movie_deletes_come_from_its_executed_run_reports() {
    let TestStorage { storage, dir: _dir } = storage().await;
    cleanup_run(&storage, "execute", &[(7, "Furiosa"), (9, "Heat")], 100).await;
    cleanup_run(&storage, "report", &[(11, "Alien")], 200).await;
    cleanup_run(&storage, "execute", &[], 300).await;

    let rows = page_all(&storage, ActivityFilter::default()).await;
    assert_eq!(
        vec![
            (ActivityKind::Deleted, "Heat".to_owned()),
            (ActivityKind::Deleted, "Furiosa".to_owned()),
        ],
        kinds(&rows),
        "only an executed run's movies show; a report-only run removed nothing",
    );
    for row in &rows {
        assert_eq!(Some(ActivityMedia::Movie), row.media);
        assert_eq!(
            None, row.title_id,
            "the movie is gone, so the entry links nowhere"
        );
        assert_eq!(100, row.at, "dated at the run");
        assert_eq!(1, row.count);
    }
    let movie_deletes = page_all(
        &storage,
        ActivityFilter {
            media: Some(ActivityMedia::Movie),
            kinds: ActivityKinds::new(vec![ActivityKind::Deleted]),
        },
    )
    .await;
    assert_eq!(2, movie_deletes.len());
    let series = page_all(
        &storage,
        ActivityFilter {
            media: Some(ActivityMedia::Series),
            kinds: None,
        },
    )
    .await;
    assert!(series.is_empty());
}

#[tokio::test]
async fn filters_narrow_by_media_and_kind() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (album, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, 10).await;
    let movie_grab = grab(
        &storage,
        "Furiosa.2024.1080p",
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie,
        }),
        11,
    )
    .await;
    storage
        .grab_history()
        .fail_by_id(movie_grab, "stalled", 15)
        .await
        .expect("fail movie grab");
    track_event(&storage, tracks[0], TrackHistoryKind::Imported, None, 12).await;
    grab(
        &storage,
        "Animals.FLAC",
        Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album,
        }),
        13,
    )
    .await;
    grab(&storage, "Untargeted", None, 14).await;

    let albums = page_all(
        &storage,
        ActivityFilter {
            media: Some(ActivityMedia::Album),
            ..ActivityFilter::default()
        },
    )
    .await;
    assert_eq!(
        vec![
            (ActivityKind::Grabbed, "Animals".to_owned()),
            (ActivityKind::Imported, "Animals".to_owned()),
        ],
        kinds(&albums)
    );

    let imports = page_all(
        &storage,
        ActivityFilter {
            kinds: ActivityKinds::new(vec![ActivityKind::Imported]),
            ..ActivityFilter::default()
        },
    )
    .await;
    assert_eq!(
        vec![
            (ActivityKind::Imported, "Animals".to_owned()),
            (ActivityKind::Imported, "Furiosa".to_owned()),
        ],
        kinds(&imports)
    );

    let movie_failures = page_all(
        &storage,
        ActivityFilter {
            media: Some(ActivityMedia::Movie),
            kinds: ActivityKinds::new(vec![ActivityKind::Failed]),
        },
    )
    .await;
    assert_eq!(
        vec![(ActivityKind::Failed, "Furiosa".to_owned())],
        kinds(&movie_failures)
    );

    let outcomes = page_all(
        &storage,
        ActivityFilter {
            kinds: ActivityKinds::new(vec![ActivityKind::Imported, ActivityKind::Failed]),
            ..ActivityFilter::default()
        },
    )
    .await;
    assert_eq!(
        vec![
            (ActivityKind::Failed, "Furiosa".to_owned()),
            (ActivityKind::Imported, "Animals".to_owned()),
            (ActivityKind::Imported, "Furiosa".to_owned()),
        ],
        kinds(&outcomes),
        "several kinds narrow the page to any of them, grabs left out"
    );
}

#[tokio::test]
async fn cursor_pages_are_stable_across_equal_timestamps_from_different_tables() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_series, _season, episodes) = seed_series(&storage, "Severance", 2).await;
    let (album, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 2).await;
    // Every source writes at the same second, and ids collide across tables
    // (each table's first row is id 1).
    let failed = grab(&storage, "Release.A", None, 500).await;
    grab(&storage, "Release.B", None, 500).await;
    storage
        .grab_history()
        .fail_by_id(failed, "stalled", 500)
        .await
        .expect("fail grab");
    movie_event(&storage, movie, MovieHistoryKind::Imported, 500).await;
    movie_event(&storage, movie, MovieHistoryKind::Deleted, 500).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, 500).await;
    episode_event(&storage, episodes[1], EpisodeHistoryKind::Failed, 500).await;
    track_event(&storage, tracks[0], TrackHistoryKind::Imported, None, 500).await;
    track_event(&storage, tracks[1], TrackHistoryKind::Failed, None, 500).await;
    storage
        .activity_events()
        .auto_unmonitor(
            ActivitySubject::Album(album),
            AutoUnmonitorReason::CutoffReached,
            at(500),
        )
        .await
        .expect("auto unmonitor");
    cleanup_run(&storage, "execute", &[(1, "Heat"), (2, "Alien")], 500).await;
    grab(&storage, "Older", None, 499).await;

    let everything = page_all(&storage, ActivityFilter::default()).await;
    assert_eq!(
        11,
        everything.len(),
        "every source at one second, the per-title failures left out"
    );

    for limit in 1..=4 {
        let mut seen: Vec<ActivityCursor> = Vec::new();
        let mut before = None;
        loop {
            let page = storage
                .activity()
                .page(ActivityFilter::default(), before, limit)
                .await
                .expect("page");
            assert!(page.items.len() <= usize::try_from(limit).expect("limit"));
            seen.extend(page.items.iter().map(|row| row.cursor));
            match page.next {
                Some(next) => {
                    assert_eq!(Some(next), page.items.last().map(|row| row.cursor));
                    before = Some(next);
                }
                None => break,
            }
        }
        let expected: Vec<ActivityCursor> = everything.iter().map(|row| row.cursor).collect();
        assert_eq!(expected, seen, "limit {limit} pages must tile the feed");
        let unique: HashSet<String> = seen.iter().map(ToString::to_string).collect();
        assert_eq!(seen.len(), unique.len(), "no row repeats across pages");
    }
}

#[tokio::test]
async fn the_page_size_is_clamped_to_one_through_fifty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    for secs in 1..=60 {
        grab(&storage, &format!("Release.{secs}"), None, secs).await;
    }
    let repo = storage.activity();
    let one = repo
        .page(ActivityFilter::default(), None, 0)
        .await
        .expect("page");
    assert_eq!(1, one.items.len());
    assert!(one.next.is_some());
    let capped = repo
        .page(ActivityFilter::default(), None, 1_000)
        .await
        .expect("page");
    assert_eq!(50, capped.items.len());
    let rest = repo
        .page(ActivityFilter::default(), capped.next, 50)
        .await
        .expect("page");
    assert_eq!(10, rest.items.len());
    assert_eq!(None, rest.next);
}

#[tokio::test]
async fn an_empty_library_has_an_empty_feed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let page = storage
        .activity()
        .page(ActivityFilter::default(), None, 8)
        .await
        .expect("page");
    assert!(page.items.is_empty());
    assert_eq!(None, page.next);
}

#[test]
fn a_cursor_round_trips_through_its_text_form() {
    let cursor = ActivityCursor::parse("1790000000.3.561095").expect("cursor");
    assert_eq!("1790000000.3.561095", cursor.to_string());
    assert_eq!(Some(cursor), ActivityCursor::parse(&cursor.to_string()));
    let cleanup = ActivityCursor::parse("1790000000.5.7").expect("a cleanup run's cursor");
    assert_eq!("1790000000.5.7", cleanup.to_string());
    let failure = ActivityCursor::parse("1790000000.6.7").expect("a failed grab's cursor");
    assert_eq!(
        "1790000000.6.7",
        failure.to_string(),
        "a failed grab's cursor round-trips with rank 6"
    );
}

#[test]
fn a_malformed_cursor_does_not_parse() {
    for text in [
        "",
        "abc",
        "1.2",
        "1.2.3.4",
        "1.x.3",
        "1.2.",
        ".2.3",
        "1.7.3",
        "1.9.3",
        "1.-1.3",
        "99999999999999999999.1.1",
    ] {
        assert_eq!(None, ActivityCursor::parse(text), "{text:?}");
    }
}

fn failures() -> ActivityFilter {
    ActivityFilter {
        kinds: ActivityKinds::new(vec![ActivityKind::Failed]),
        ..ActivityFilter::default()
    }
}

#[tokio::test]
async fn every_failed_album_grab_the_totals_count_is_listed_under_failed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, _tracks) = seed_album(&storage, "Pink Floyd", "Animals", 2).await;
    let target = GrabTarget {
        kind: GrabTargetKind::Album,
        id: album,
    };
    let id = grab(&storage, "Animals.FLAC", Some(target), 10).await;
    storage
        .grab_history()
        .fail_by_id(id, "stalled: no download progress", 1_000)
        .await
        .expect("fail grab");

    let totals = storage
        .grab_history()
        .outcomes_since(0)
        .await
        .expect("outcomes");
    let failed = page_all(&storage, failures()).await;
    assert_eq!(
        1, totals.album.failed,
        "the 30-day total counts the failed album grab"
    );
    assert_eq!(
        usize::try_from(totals.album.failed).expect("count"),
        failed.len(),
        "History's Failed lists every failure the totals and Home's row count"
    );
}

#[tokio::test]
async fn a_failed_album_grab_that_wrote_track_failures_is_listed_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 2).await;
    let id = grab(
        &storage,
        "Animals.FLAC",
        Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album,
        }),
        10,
    )
    .await;
    for track in &tracks {
        track_event(
            &storage,
            *track,
            TrackHistoryKind::Failed,
            Some("Animals.FLAC"),
            1_000,
        )
        .await;
    }
    storage
        .grab_history()
        .fail_by_id(id, "stalled: no download progress", 1_000)
        .await
        .expect("fail grab");

    let failed = page_all(&storage, failures()).await;
    assert_eq!(1, failed.len(), "the failed grab is one entry, not two");
    let entry = &failed[0];
    assert_eq!(
        (Some(ActivityMedia::Album), Some(album), "Animals"),
        (entry.media, entry.title_id, entry.title.as_str()),
        "the entry is titled through the grab's album"
    );
    assert_eq!(
        Some("Pink Floyd".to_owned()),
        entry.artist,
        "with its artist"
    );
    assert_eq!(1_000, entry.at, "dated when the grab ended");
    assert_eq!(1, entry.count, "one grab");
    assert_eq!(
        Some("stalled: no download progress".to_owned()),
        entry.reason,
        "the grab's own failure reason"
    );
    assert_eq!(
        Some("Animals.FLAC".to_owned()),
        entry.release,
        "the grab's release"
    );
}

#[tokio::test]
async fn failed_movie_and_series_grabs_are_listed_with_their_reasons() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (series, _season, _episodes) = seed_series(&storage, "Severance", 1).await;
    let movie_grab = grab(
        &storage,
        "Furiosa.2024.1080p",
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie,
        }),
        10,
    )
    .await;
    let series_grab = grab(
        &storage,
        "Severance.S02.1080p",
        Some(GrabTarget {
            kind: GrabTargetKind::Series,
            id: series,
        }),
        20,
    )
    .await;
    let repo = storage.grab_history();
    repo.fail_by_id(movie_grab, "tracker refused the torrent", 300)
        .await
        .expect("fail movie grab");
    repo.fail_by_id(series_grab, "stalled", 400)
        .await
        .expect("fail series grab");

    let failed = page_all(&storage, failures()).await;
    let summary: Vec<_> = failed
        .iter()
        .map(|row| {
            (
                row.media,
                row.title_id,
                row.title.clone(),
                row.reason.clone(),
            )
        })
        .collect();
    assert_eq!(
        vec![
            (
                Some(ActivityMedia::Series),
                Some(series),
                "Severance".to_owned(),
                Some("stalled".to_owned())
            ),
            (
                Some(ActivityMedia::Movie),
                Some(movie),
                "Furiosa".to_owned(),
                Some("tracker refused the torrent".to_owned())
            ),
        ],
        summary,
        "each failed grab is titled through its target and carries its reason"
    );
}

#[tokio::test]
async fn failed_entries_order_by_when_their_grab_ended() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let early = grab(&storage, "Grabbed.First", None, 10).await;
    let late = grab(&storage, "Grabbed.Second", None, 20).await;
    let repo = storage.grab_history();
    repo.fail_by_id(early, "stalled", 500)
        .await
        .expect("fail first");
    repo.fail_by_id(late, "stalled", 300)
        .await
        .expect("fail second");

    let failed = page_all(&storage, failures()).await;
    assert_eq!(
        vec![
            ("Grabbed.First".to_owned(), 500),
            ("Grabbed.Second".to_owned(), 300),
        ],
        failed
            .iter()
            .map(|row| (row.title.clone(), row.at))
            .collect::<Vec<_>>(),
        "the grab that ended last is listed first, whenever it was grabbed"
    );
}

#[tokio::test]
async fn a_per_title_failure_with_no_failed_grab_is_not_listed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (_series, _season, episodes) = seed_series(&storage, "Severance", 1).await;
    let (_album, tracks) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    movie_event(&storage, movie, MovieHistoryKind::Failed, 10).await;
    episode_event(&storage, episodes[0], EpisodeHistoryKind::Failed, 20).await;
    track_event(
        &storage,
        tracks[0],
        TrackHistoryKind::Failed,
        Some("import conflict: /music/Pink Floyd/Animals/01.flac already exists"),
        30,
    )
    .await;

    assert!(
        page_all(&storage, failures()).await.is_empty(),
        "an import conflict or other per-title failure is not a failed grab"
    );
    assert!(
        page_all(&storage, ActivityFilter::default())
            .await
            .iter()
            .all(|row| row.kind != ActivityKind::Failed),
        "nor does it show under any other filter"
    );
}
