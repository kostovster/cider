#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;

use cider_core::{MediaType, ReleaseType, SeriesStatus};

use super::{
    ActivitySubject, ActivitySubjectKind, AutoUnmonitorReason, CopySettled, CutoffSweep, SearchEnd,
    SourceNames, StoredSearchOutcome, TargetSearchOutcome, record_copy_settled,
};
use crate::repo::{ArtistUpdate, NewAlbum, NewEpisode, NewMovie, NewSeason, NewSeries};
use crate::storage::Storage;
use crate::test_util::{self, Placement, TestStorage, at, storage};

// The metadata profile migration 0001 seeds for music.
const SEEDED_METADATA_PROFILE: i64 = 1;

// Read back raw: the writer and the triggers are the code under test.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct StoredEvent {
    at: i64,
    kind: String,
    reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct SweptEvent {
    at: i64,
    kind: String,
    reason: String,
    sweep_id: Option<String>,
}

struct Library {
    movie: i64,
    series: i64,
    season: i64,
    episode: i64,
    artist: i64,
    album: i64,
}

impl Library {
    const fn subjects(&self) -> [ActivitySubject; 4] {
        [
            ActivitySubject::Movie(self.movie),
            ActivitySubject::Episode(self.episode),
            ActivitySubject::Season(self.season),
            ActivitySubject::Album(self.album),
        ]
    }
}

#[tokio::test]
async fn an_auto_unmonitor_flips_each_kind_of_subject_and_records_one_event() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;

    let mut outcomes = Vec::new();
    for subject in library.subjects() {
        outcomes.push(auto_unmonitor(&storage, subject, 500).await);
    }

    assert_eq!(
        (
            vec![true; 4],
            vec![vec![auto_unmonitored(500)]; 4],
            [false; 4],
        ),
        (
            outcomes,
            events_of(&storage, &library).await,
            monitored(&storage, &library).await,
        ),
        "each flip writes the flag off and exactly one auto_unmonitored event",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_auto_unmonitor_of_an_unmonitored_or_absent_subject_records_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    storage
        .movies()
        .set_monitored(library.movie, false)
        .await
        .expect("unmonitor by hand");

    let outcomes = (
        auto_unmonitor(&storage, ActivitySubject::Movie(library.movie), 500).await,
        auto_unmonitor(&storage, ActivitySubject::Album(9_999), 500).await,
    );

    assert_eq!(
        (
            (false, false),
            Vec::<StoredEvent>::new(),
            Vec::<StoredEvent>::new()
        ),
        (
            outcomes,
            for_subject(&storage, ActivitySubject::Movie(library.movie)).await,
            for_subject(&storage, ActivitySubject::Album(9_999)).await,
        ),
        "only a flip the call made is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn monitoring_again_through_any_path_records_a_remonitor() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    for subject in library.subjects() {
        auto_unmonitor(&storage, subject, 500).await;
    }

    storage
        .movies()
        .set_monitored(library.movie, true)
        .await
        .expect("monitor the movie");
    storage
        .series()
        .set_series_monitored(library.series, true)
        .await
        .expect("monitor the series, which fans out to its season and episode");
    storage
        .artists()
        .update(
            library.artist,
            &ArtistUpdate {
                monitored: Some(true),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("monitor the artist, which fans out to its album");

    let remonitored = events_of(&storage, &library)
        .await
        .into_iter()
        .map(|events| {
            events
                .into_iter()
                .map(|event| (event.kind, event.reason))
                .collect()
        })
        .collect::<Vec<Vec<(String, String)>>>();
    assert_eq!(
        vec![
            vec![
                ("auto_unmonitored".to_owned(), "cutoff_reached".to_owned()),
                ("remonitored".to_owned(), "flag_set".to_owned()),
            ];
            4
        ],
        remonitored,
        "a single PATCH and both fan-outs each append one remonitored event",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_write_that_does_not_switch_monitoring_on_records_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;

    storage
        .movies()
        .set_monitored(library.movie, true)
        .await
        .expect("monitored stays on");
    storage
        .episodes()
        .set_monitored(library.episode, true)
        .await
        .expect("monitored stays on");
    set_season_flag(&storage, library.season, false).await;
    storage
        .albums()
        .set_monitored(library.album, false)
        .await
        .expect("monitored goes off");

    assert_eq!(
        vec![Vec::<StoredEvent>::new(); 4],
        events_of(&storage, &library).await,
        "on to on and on to off append no event",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_is_unmonitored_by_cider_only_while_that_is_its_newest_monitor_event() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let movie = ActivitySubject::Movie(library.movie);
    let mut stopped = Vec::new();

    auto_unmonitor(&storage, movie, 500).await;
    stopped.push(stopped_by_cider(&storage, library.movie).await);
    storage
        .movies()
        .set_monitored(library.movie, true)
        .await
        .expect("monitor again");
    stopped.push(stopped_by_cider(&storage, library.movie).await);
    storage
        .movies()
        .set_monitored(library.movie, false)
        .await
        .expect("unmonitor by hand");
    stopped.push(stopped_by_cider(&storage, library.movie).await);
    storage
        .movies()
        .set_monitored(library.movie, true)
        .await
        .expect("monitor again");
    auto_unmonitor(&storage, movie, 900).await;
    stopped.push(stopped_by_cider(&storage, library.movie).await);

    assert_eq!(
        vec![true, false, false, true],
        stopped,
        "a remonitor ends it, a later unmonitor by hand does not bring it back, and a \
             new auto-unmonitor does",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_auto_unmonitored_read_answers_only_for_the_ids_asked_about() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    auto_unmonitor(&storage, ActivitySubject::Episode(library.episode), 500).await;
    set_season_flag(&storage, library.season, false).await;

    let stopped = (
        storage
            .activity_events()
            .auto_unmonitored(ActivitySubjectKind::Episode, &[library.episode, 9_999])
            .await
            .expect("episodes"),
        storage
            .activity_events()
            .auto_unmonitored(ActivitySubjectKind::Season, &[])
            .await
            .expect("no ids"),
        storage
            .activity_events()
            .auto_unmonitored(
                ActivitySubjectKind::Season,
                &[library.season, library.episode],
            )
            .await
            .expect("seasons"),
    );

    assert_eq!(
        (vec![library.episode], Vec::new(), Vec::new()),
        stopped,
        "the read answers for the asked ids of the asked kind only: an episode's event \
             never answers for a season, whatever its id",
    );
    storage.close().await;
}

#[tokio::test]
async fn deleting_a_title_deletes_its_subjects_events_through_the_cascade() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    for subject in library.subjects() {
        auto_unmonitor(&storage, subject, 500).await;
    }

    storage
        .movies()
        .delete(library.movie)
        .await
        .expect("delete the movie");
    storage
        .series()
        .delete(library.series)
        .await
        .expect("delete the series, cascading to its season and episode");
    storage
        .artists()
        .delete(library.artist)
        .await
        .expect("delete the artist, cascading to its album");

    assert_eq!(
        vec![Vec::<StoredEvent>::new(); 4],
        events_of(&storage, &library).await,
        "no event outlives its subject, so a later row taking the id inherits none",
    );
    storage.close().await;
}

#[tokio::test]
async fn deleting_one_album_leaves_its_siblings_events() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let sibling = album(&storage, library.artist, "Meddle").await;
    auto_unmonitor(&storage, ActivitySubject::Album(library.album), 500).await;
    auto_unmonitor(&storage, ActivitySubject::Album(sibling), 600).await;

    storage
        .albums()
        .delete(library.album)
        .await
        .expect("delete one album");

    assert_eq!(
        (Vec::<StoredEvent>::new(), vec![auto_unmonitored(600)]),
        (
            for_subject(&storage, ActivitySubject::Album(library.album)).await,
            for_subject(&storage, ActivitySubject::Album(sibling)).await,
        ),
        "a delete removes only the deleted subject's events",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_cutoff_sweep_flips_what_is_monitored_and_records_its_id_on_each_flip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    storage
        .albums()
        .set_monitored(library.album, false)
        .await
        .expect("unmonitor the album by hand");

    let sweep = cutoff_sweep(&storage, &library.subjects(), 500).await;

    let mut events = Vec::new();
    for subject in library.subjects() {
        events.push(swept_events(&storage, subject).await);
    }
    assert_eq!(
        (
            library.subjects()[..3].to_vec(),
            [false; 4],
            vec![
                vec![swept(500, &sweep.sweep_id)],
                vec![swept(500, &sweep.sweep_id)],
                vec![swept(500, &sweep.sweep_id)],
                Vec::new(),
            ],
        ),
        (
            sweep.unmonitored.clone(),
            monitored(&storage, &library).await,
            events,
        ),
        "the movie, episode and season flip with one cutoff_sweep event carrying the \
             sweep id; the album unmonitored by hand records nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn each_cutoff_sweep_records_a_new_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;

    let first = cutoff_sweep(&storage, &[ActivitySubject::Movie(library.movie)], 500).await;
    let second = cutoff_sweep(&storage, &[ActivitySubject::Album(library.album)], 600).await;
    let empty = cutoff_sweep(&storage, &[ActivitySubject::Movie(library.movie)], 700).await;

    let is_hex_id = |id: &str| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit());
    assert_eq!(
        (
            true,
            vec![swept(600, &second.sweep_id)],
            Vec::<ActivitySubject>::new(),
        ),
        (
            is_hex_id(&first.sweep_id)
                && is_hex_id(&second.sweep_id)
                && first.sweep_id != second.sweep_id,
            swept_events(&storage, ActivitySubject::Album(library.album)).await,
            empty.unmonitored,
        ),
        "each sweep has its own 16-hex-digit id, and a sweep finding nothing \
             monitored flips nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_undo_recipe_monitors_again_only_what_the_sweep_still_holds() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let undone = cutoff_sweep(&storage, &library.subjects()[..3], 500).await;
    cutoff_sweep(&storage, &[ActivitySubject::Album(library.album)], 600).await;
    storage
        .movies()
        .set_monitored(library.movie, true)
        .await
        .expect("monitor the movie again");
    storage
        .movies()
        .set_monitored(library.movie, false)
        .await
        .expect("unmonitor the movie by hand");

    let mut tx = storage
        .pool()
        .write()
        .begin()
        .await
        .expect("begin the undo");
    for step in undo_recipe(&undone.sweep_id) {
        sqlx::query(sqlx::AssertSqlSafe(step))
            .execute(&mut *tx)
            .await
            .expect("undo step");
    }
    tx.commit().await.expect("commit the undo");

    assert_eq!(
        [false, true, true, false],
        monitored(&storage, &library).await,
        "the undo monitors the sweep's episode and season again; the movie the \
             operator changed since and the other sweep's album stay unmonitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_outcome_is_recorded_for_each_kind_of_subject_and_read_back() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let outcome = TargetSearchOutcome::AllIdentityRejected {
        candidates: 4,
        sample_titles: vec!["Animals Live 1977".to_owned()],
    };

    let mut written = Vec::new();
    let mut read_back = Vec::new();
    for subject in library.subjects() {
        written.push(record_outcome(&storage, subject, &outcome, 700).await);
        read_back.push(latest_outcome(&storage, &[subject]).await);
    }

    assert_eq!(
        (
            vec![true; 4],
            library
                .subjects()
                .map(|subject| Some(stored(subject, 700, outcome.clone())))
                .to_vec(),
        ),
        (written, read_back),
        "each subject keeps the outcome recorded for it",
    );
    storage.close().await;
}

#[tokio::test]
async fn every_outcome_of_a_kind_reads_back_by_id_and_no_other_subjects() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let outcome = TargetSearchOutcome::AllBlocklisted { candidates: 2 };
    for subject in library.subjects() {
        record_outcome(&storage, subject, &outcome, 700).await;
    }
    let events = storage.activity_events();

    let albums = events
        .search_outcomes(ActivitySubjectKind::Album, &[library.album, 9_999])
        .await
        .expect("the album outcomes read back");
    let movies = events
        .search_outcomes(ActivitySubjectKind::Movie, &[library.movie])
        .await
        .expect("the movie outcomes read back");
    let others = events
        .search_outcomes(ActivitySubjectKind::Album, &[9_999])
        .await
        .expect("no outcome reads back");

    assert!(others.is_empty(), "only the asked ids are answered for");
    assert_eq!(
        (
            HashMap::from([(
                library.album,
                stored(ActivitySubject::Album(library.album), 700, outcome.clone()),
            )]),
            HashMap::from([(
                library.movie,
                stored(ActivitySubject::Movie(library.movie), 700, outcome),
            )]),
        ),
        (albums, movies),
        "each kind reads only its own subjects' outcomes, keyed by their ids",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_same_reason_again_writes_nothing_and_keeps_when_it_began() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let movie = ActivitySubject::Movie(library.movie);
    record_outcome(
        &storage,
        movie,
        &TargetSearchOutcome::AllBlocklisted { candidates: 2 },
        700,
    )
    .await;

    let written = record_outcome(
        &storage,
        movie,
        &TargetSearchOutcome::AllBlocklisted { candidates: 3 },
        900,
    )
    .await;

    assert_eq!(
        (
            false,
            vec![search_outcome(700, "all_blocklisted")],
            Some(stored(
                movie,
                700,
                TargetSearchOutcome::AllBlocklisted { candidates: 2 }
            )),
        ),
        (
            written,
            for_subject(&storage, movie).await,
            latest_outcome(&storage, &[movie]).await,
        ),
        "a search ending the same way leaves the first row of that outcome alone",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_that_missed_other_sources_ends_another_way_and_reads_them_back() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let album = ActivitySubject::Album(library.album);
    let missed = SourceNames::new(["The Pirate Bay"]);
    let unavailable = TargetSearchOutcome::SourcesUnavailable {
        sources: SourceNames::new(["The Pirate Bay", "slskd"]),
    };

    let written = vec![
        record_outcome(&storage, album, &TargetSearchOutcome::NoResults, 700).await,
        record_end(
            &storage,
            album,
            &SearchEnd::new(TargetSearchOutcome::NoResults, missed.clone()),
            800,
        )
        .await,
        record_end(
            &storage,
            album,
            &SearchEnd::new(TargetSearchOutcome::NoResults, missed.clone()),
            900,
        )
        .await,
    ];
    let missing = latest_outcome(&storage, &[album]).await;
    record_outcome(&storage, album, &unavailable, 1000).await;

    assert_eq!(
        (
            vec![true, true, false],
            Some(StoredSearchOutcome {
                subject: album,
                at: at(800),
                outcome: TargetSearchOutcome::NoResults,
                missed,
            }),
            Some(stored(album, 1000, unavailable)),
        ),
        (written, missing, latest_outcome(&storage, &[album]).await),
        "a found-nothing search that missed other sources is written, its sources read back, \
             one missing the same ones is not, and one no source could answer reads back the \
             sources it names",
    );
    storage.close().await;
}

// Another writer holds the write lock while the searches end, so each
// passes the read-pool check before any of them writes: the check inside
// the transaction is what keeps every search after the first from writing.
#[tokio::test]
async fn searches_ending_the_same_way_together_write_one_outcome() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let movie = ActivitySubject::Movie(library.movie);
    let outcome = TargetSearchOutcome::NoResults;
    let writer = storage
        .pool()
        .begin_immediate()
        .await
        .expect("another writer takes the write lock");
    let other_writer_finishes = async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        writer.commit().await.expect("the other writer commits");
    };

    let (written, ()) = tokio::join!(
        async {
            tokio::join!(
                record_outcome(&storage, movie, &outcome, 700),
                record_outcome(&storage, movie, &outcome, 701),
                record_outcome(&storage, movie, &outcome, 702),
                record_outcome(&storage, movie, &outcome, 703),
            )
        },
        other_writer_finishes,
    );

    let rows = for_subject(&storage, movie).await;
    assert_eq!(
        (1, 1),
        (
            [written.0, written.1, written.2, written.3]
                .into_iter()
                .filter(|&wrote| wrote)
                .count(),
            rows.len(),
        ),
        "only the first of the searches writes, and the subject keeps one row: {rows:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_new_reason_replaces_the_subjects_outcome() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let album = ActivitySubject::Album(library.album);
    auto_unmonitor(&storage, album, 600).await;
    record_outcome(&storage, album, &TargetSearchOutcome::NoResults, 700).await;
    let grabbed = TargetSearchOutcome::Grabbed {
        candidates: 1,
        release_title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
    };

    let written = record_outcome(&storage, album, &grabbed, 900).await;

    assert_eq!(
        (
            true,
            vec![auto_unmonitored(600), search_outcome(900, "grabbed")],
            Some(stored(album, 900, grabbed)),
        ),
        (
            written,
            for_subject(&storage, album).await,
            latest_outcome(&storage, &[album]).await,
        ),
        "the older outcome goes; the subject's other events stay",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_no_capable_client_outcome_round_trips() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let movie = ActivitySubject::Movie(library.movie);
    let outcome = TargetSearchOutcome::NoCapableClient { candidates: 3 };

    let written = record_outcome(&storage, movie, &outcome, 700).await;

    assert_eq!(
        (
            true,
            vec![search_outcome(700, "no_capable_client")],
            Some(stored(movie, 700, outcome)),
        ),
        (
            written,
            for_subject(&storage, movie).await,
            latest_outcome(&storage, &[movie]).await,
        ),
        "the outcome is stored under its own reason and reads back with its count",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_outcome_for_an_absent_subject_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let absent = ActivitySubject::Season(9_999);

    let written = record_outcome(&storage, absent, &TargetSearchOutcome::SearchError, 700).await;

    assert_eq!(
        (false, Vec::<StoredEvent>::new(), None),
        (
            written,
            for_subject(&storage, absent).await,
            latest_outcome(&storage, &[absent]).await,
        ),
        "no row is left for a later subject that takes the id",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_newer_of_an_episodes_and_its_seasons_outcomes_is_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let episode = ActivitySubject::Episode(library.episode);
    let season = ActivitySubject::Season(library.season);
    record_outcome(&storage, episode, &TargetSearchOutcome::NoResults, 700).await;
    record_outcome(
        &storage,
        season,
        &TargetSearchOutcome::AllJudged { candidates: 2 },
        700,
    )
    .await;
    let season_newer = latest_outcome(&storage, &[episode, season]).await;
    record_outcome(&storage, episode, &TargetSearchOutcome::Unreached, 800).await;

    assert_eq!(
        (
            Some(stored(
                season,
                700,
                TargetSearchOutcome::AllJudged { candidates: 2 }
            )),
            Some(stored(episode, 800, TargetSearchOutcome::Unreached)),
        ),
        (
            season_newer,
            latest_outcome(&storage, &[episode, season]).await,
        ),
        "the outcome written last wins, whichever subject it is on",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_outcome_leaves_a_movie_unmonitored_by_cider() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let movie = ActivitySubject::Movie(library.movie);
    auto_unmonitor(&storage, movie, 600).await;

    record_outcome(&storage, movie, &TargetSearchOutcome::NoResults, 700).await;

    assert!(
        stopped_by_cider(&storage, library.movie).await,
        "only auto_unmonitored and remonitored events count",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_albums_last_moved_in_the_window_are_read_by_their_newest_move() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let moved_in_the_window = library.album;
    let moved_at_its_oldest_end = album(&storage, library.artist, "Meddle").await;
    let moved_before_it = album(&storage, library.artist, "Obscured by Clouds").await;
    let moved_again_after_it = album(&storage, library.artist, "Wish You Were Here").await;
    let replaced_in_it = album(&storage, library.artist, "The Wall").await;
    settle(&storage, moved_in_the_window, &moved(), 300).await;
    settle(&storage, moved_in_the_window, &moved(), 500).await;
    settle(&storage, moved_at_its_oldest_end, &moved(), 200).await;
    settle(&storage, moved_before_it, &moved(), 150).await;
    settle(&storage, moved_again_after_it, &moved(), 400).await;
    settle(&storage, moved_again_after_it, &moved(), 700).await;
    let replaced = CopySettled::Replaced {
        replaced: "/music/a.flac".to_owned(),
        kept: "/music/b.flac".to_owned(),
    };
    settle(&storage, replaced_in_it, &replaced, 400).await;

    let read = storage
        .activity_events()
        .albums_last_moved_between(at(200), at(600))
        .await
        .expect("the moved albums read");

    let mut expected = vec![moved_in_the_window, moved_at_its_oldest_end];
    expected.sort_unstable();
    assert_eq!(
        expected, read,
        "only the albums whose newest move falls in the window, both ends included, \
             and no album that was only replaced in it",
    );
    storage.close().await;
}

fn moved() -> CopySettled {
    CopySettled::Moved {
        from: "/music/Animals (1)/01.flac".to_owned(),
        to: "/music/Animals/01.flac".to_owned(),
    }
}

async fn settle(storage: &Storage, album: i64, settled: &CopySettled, secs: i64) {
    let mut tx = storage
        .pool()
        .begin_immediate()
        .await
        .expect("a write transaction");
    record_copy_settled(&mut tx, ActivitySubject::Album(album), settled, at(secs))
        .await
        .expect("the event is recorded");
    tx.commit().await.expect("the event commits");
}

mod lost_file {
    use cider_core::{
        EpisodeFile, MovieFile, MovieHistoryKind, QualityTier, TrackFile, TrackHistoryKind,
    };

    use crate::error::StorageError;
    use crate::repo::{
        NewEpisodeFile, NewMovieFile, NewMovieHistory, NewTrack, NewTrackFile, NewTrackHistory,
        OnDelete,
    };
    use crate::test_util::{TestStorage, at, storage};

    use super::{
        ActivitySubject, Library, Storage, TargetSearchOutcome, auto_unmonitor, cutoff_sweep,
        latest_outcome, library, monitored, record_outcome, stored,
    };

    #[tokio::test]
    async fn a_lost_file_brings_back_each_kind_of_subject_cider_unmonitored_at_its_cutoff() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        for subject in library.subjects() {
            auto_unmonitor(&storage, subject, 500).await;
        }

        lose_every_file(&storage, &library).await;

        assert_eq!(
            [true; 4],
            monitored(&storage, &library).await,
            "the movie, the episode, its season and the album are wanted again"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_lost_file_brings_back_what_a_cutoff_sweep_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        cutoff_sweep(&storage, &library.subjects(), 500).await;

        lose_every_file(&storage, &library).await;

        assert_eq!(
            [true; 4],
            monitored(&storage, &library).await,
            "what the sweep unmonitored is wanted again once its file is lost"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_lost_file_leaves_an_album_its_discography_leaves_out_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        for subject in library.subjects() {
            auto_unmonitor(&storage, subject, 500).await;
        }
        sqlx::query("UPDATE albums SET left_out_of_discography = 1 WHERE id = ?1")
            .bind(library.album)
            .execute(storage.pool().write())
            .await
            .expect("the re-check marks the album left out");

        lose_every_file(&storage, &library).await;

        assert_eq!(
            [true, true, true, false],
            monitored(&storage, &library).await,
            "the movie, the episode and its season are wanted again; the album the \
                 artist's discography leaves out is not"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_lost_file_leaves_what_the_operator_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        set_monitored_by_hand(&storage, &library, false).await;

        lose_every_file(&storage, &library).await;

        assert_eq!(
            [false; 4],
            monitored(&storage, &library).await,
            "what the operator unmonitored stays unmonitored after its file is lost"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_lost_file_leaves_what_the_operator_unmonitored_after_cider_did() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        for subject in library.subjects() {
            auto_unmonitor(&storage, subject, 500).await;
        }
        set_monitored_by_hand(&storage, &library, true).await;
        set_monitored_by_hand(&storage, &library, false).await;

        lose_every_file(&storage, &library).await;

        assert_eq!(
            [false; 4],
            monitored(&storage, &library).await,
            "the operator's monitoring since is newer than cider's unmonitor"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_file_lost_beside_another_keeps_its_movie_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        auto_unmonitor(&storage, ActivitySubject::Movie(library.movie), 500).await;
        let files = storage.movie_files();
        files
            .insert(&movie_file(library.movie, "/library/movies/kept.mkv"))
            .await
            .expect("the kept file");
        let lost = files
            .insert(&movie_file(library.movie, "/library/movies/lost.mkv"))
            .await
            .expect("the lost file");

        files
            .delete_vanished(lost.id, &lost.path, library.movie, at(600))
            .await
            .expect("retire the lost file");

        assert!(
            !monitored(&storage, &library).await[0],
            "the movie still has a file, so nothing is lost"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_lost_file_forgets_the_search_made_while_it_was_held() {
        for loss in [
            Loss::Vanished,
            Loss::Deleted(None),
            Loss::Deleted(Some(OnDelete::GetAnother(None))),
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            let nothing = TargetSearchOutcome::NoResults;
            for subject in library.subjects() {
                record_outcome(&storage, subject, &nothing, 500).await;
            }

            lose_every_file_by(&storage, &library, loss).await;

            let mut forgotten = Vec::new();
            let mut since = Vec::new();
            for subject in library.subjects() {
                forgotten.push(latest_outcome(&storage, &[subject]).await);
                record_outcome(&storage, subject, &nothing, 900).await;
                since.push(latest_outcome(&storage, &[subject]).await);
            }
            assert_eq!(
                (
                    vec![None; 4],
                    library
                        .subjects()
                        .map(|subject| Some(stored(subject, 900, nothing.clone())))
                        .to_vec(),
                ),
                (forgotten, since),
                "{loss:?}: how a search ended while the file was held says nothing of the \
                     file that is missing now, and the next search is kept though it ends the \
                     same way",
            );
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_file_lost_beside_another_keeps_how_its_movie_was_searched() {
        for loss in [
            Loss::Vanished,
            Loss::Deleted(Some(OnDelete::GetAnother(None))),
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            let movie = ActivitySubject::Movie(library.movie);
            record_outcome(&storage, movie, &TargetSearchOutcome::NoResults, 500).await;
            storage
                .movie_files()
                .insert(&movie_file(library.movie, "/library/movies/kept.mkv"))
                .await
                .expect("the kept file");

            lose_every_file_by(&storage, &library, loss).await;

            assert_eq!(
                Some(stored(movie, 500, TargetSearchOutcome::NoResults)),
                latest_outcome(&storage, &[movie]).await,
                "{loss:?}: the movie still holds a file, so its last search still speaks of it"
            );
            storage.close().await;
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum Loss {
        Vanished,
        Deleted(Option<OnDelete<'static>>),
    }

    async fn lose_every_file(storage: &Storage, library: &Library) {
        lose_every_file_by(storage, library, Loss::Vanished).await;
    }

    async fn lose_every_file_by(storage: &Storage, library: &Library, loss: Loss) {
        let movie_file = storage
            .movie_files()
            .insert(&movie_file(library.movie, "/library/movies/movie.mkv"))
            .await
            .expect("movie file");
        let episode_file = storage
            .episode_files()
            .create(&NewEpisodeFile {
                path: "/library/tv/episode.mkv".to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(400),
                grab_id: None,
            })
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(episode_file.id, &[library.episode])
            .await
            .expect("attach the episode");
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: library.album,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Pigs on the Wing".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        let track_file = storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: "/library/music/track.flac".to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(400),
                grab_id: None,
            })
            .await
            .expect("track file");

        let retired = match loss {
            Loss::Vanished => [
                storage
                    .movie_files()
                    .delete_vanished(movie_file.id, &movie_file.path, library.movie, at(600))
                    .await,
                storage
                    .episode_files()
                    .delete_vanished(episode_file.id, &episode_file.path, at(600))
                    .await,
                storage
                    .track_files()
                    .delete_vanished(track_file.id, &track_file.path, track.id, at(600))
                    .await,
            ],
            Loss::Deleted(asked) => {
                delete_each(storage, (&movie_file, &episode_file, &track_file), asked).await
            }
        }
        .map(|matched| matched.expect("the file's row goes"));
        assert_eq!([true; 3], retired, "each file row is retired");
    }

    async fn delete_each(
        storage: &Storage,
        (movie, episode, track): (&MovieFile, &EpisodeFile, &TrackFile),
        asked: Option<OnDelete<'_>>,
    ) -> [Result<bool, StorageError>; 3] {
        let movie_row = NewMovieHistory {
            movie_id: movie.movie_id,
            event: MovieHistoryKind::Deleted,
            detail: None,
            created_at: at(600),
        };
        let track_row = NewTrackHistory {
            track_id: track.track_id,
            kind: TrackHistoryKind::Deleted,
            release_title: None,
            created_at: at(600),
        };
        [
            storage
                .movie_files()
                .delete_recorded(movie.id, &movie.path, None, &movie_row, asked)
                .await,
            storage
                .episode_files()
                .delete_recorded(episode.id, &episode.path, None, &[], asked)
                .await,
            storage
                .track_files()
                .delete_recorded(track.id, &track.path, None, &track_row, asked)
                .await,
        ]
    }

    fn movie_file(movie_id: i64, path: &str) -> NewMovieFile {
        NewMovieFile {
            movie_id,
            path: path.to_owned(),
            size_bytes: 1,
            quality: QualityTier::WebDl1080p,
            added_at: at(400),
            grab_id: None,
        }
    }

    // Write every subject's flag the way an operator's edit does: no
    // `auto_unmonitored` event, and the trigger's `remonitored` when on.
    async fn set_monitored_by_hand(storage: &Storage, library: &Library, on: bool) {
        for subject in library.subjects() {
            let sql = match subject {
                ActivitySubject::Movie(_) => "UPDATE movies SET monitored = ?1 WHERE id = ?2",
                ActivitySubject::Episode(_) => "UPDATE episodes SET monitored = ?1 WHERE id = ?2",
                ActivitySubject::Season(_) => "UPDATE seasons SET monitored = ?1 WHERE id = ?2",
                ActivitySubject::Album(_) => "UPDATE albums SET monitored = ?1 WHERE id = ?2",
            };
            sqlx::query(sql)
                .bind(on)
                .bind(subject.id())
                .execute(storage.pool().write())
                .await
                .expect("set monitored by hand");
        }
    }
}

fn auto_unmonitored(secs: i64) -> StoredEvent {
    StoredEvent {
        at: secs,
        kind: "auto_unmonitored".to_owned(),
        reason: "cutoff_reached".to_owned(),
    }
}

fn search_outcome(secs: i64, reason: &str) -> StoredEvent {
    StoredEvent {
        at: secs,
        kind: "search_outcome".to_owned(),
        reason: reason.to_owned(),
    }
}

fn stored(
    subject: ActivitySubject,
    secs: i64,
    outcome: TargetSearchOutcome,
) -> StoredSearchOutcome {
    StoredSearchOutcome {
        subject,
        at: at(secs),
        outcome,
        missed: SourceNames::default(),
    }
}

async fn record_outcome(
    storage: &Storage,
    subject: ActivitySubject,
    outcome: &TargetSearchOutcome,
    secs: i64,
) -> bool {
    record_end(
        storage,
        subject,
        &SearchEnd::new(outcome.clone(), SourceNames::default()),
        secs,
    )
    .await
}

async fn record_end(
    storage: &Storage,
    subject: ActivitySubject,
    end: &SearchEnd,
    secs: i64,
) -> bool {
    storage
        .activity_events()
        .record_search_outcome(subject, end, at(secs))
        .await
        .expect("record a search outcome")
}

async fn latest_outcome(
    storage: &Storage,
    subjects: &[ActivitySubject],
) -> Option<StoredSearchOutcome> {
    storage
        .activity_events()
        .latest_search_outcome(subjects)
        .await
        .expect("read the latest search outcome")
}

async fn auto_unmonitor(storage: &Storage, subject: ActivitySubject, secs: i64) -> bool {
    storage
        .activity_events()
        .auto_unmonitor(subject, AutoUnmonitorReason::CutoffReached, at(secs))
        .await
        .expect("auto-unmonitor")
}

fn swept(secs: i64, sweep_id: &str) -> SweptEvent {
    SweptEvent {
        at: secs,
        kind: "auto_unmonitored".to_owned(),
        reason: "cutoff_sweep".to_owned(),
        sweep_id: Some(sweep_id.to_owned()),
    }
}

async fn cutoff_sweep(storage: &Storage, subjects: &[ActivitySubject], secs: i64) -> CutoffSweep {
    storage
        .activity_events()
        .cutoff_sweep(subjects, at(secs))
        .await
        .expect("cutoff sweep")
}

async fn swept_events(storage: &Storage, subject: ActivitySubject) -> Vec<SweptEvent> {
    sqlx::query_as(
        "SELECT at, kind, reason, json_extract(detail, '$.sweep_id') AS sweep_id
             FROM activity_event
             WHERE subject_kind = ?1 AND subject_id = ?2
             ORDER BY id",
    )
    .bind(subject.kind().as_str())
    .bind(subject.id())
    .fetch_all(storage.pool().read())
    .await
    .expect("events of a subject with their sweep id")
}

// An operator runs this file through `sqlite3 -bail` to undo one cutoff sweep: the statements between its `BEGIN;` and `COMMIT;`, one per line, with the sweep id filled in.
fn undo_recipe(sweep_id: &str) -> Vec<String> {
    const RECIPE: &str = include_str!("../../../../../examples/sql/undo-cutoff-sweep.sql");
    const PLACEHOLDER: &str = "<sweep-id>";
    RECIPE
        .lines()
        .skip_while(|line| *line != "BEGIN;")
        .skip(1)
        .take_while(|line| *line != "COMMIT;")
        .map(|line| line.replace(PLACEHOLDER, sweep_id))
        .collect()
}

async fn for_subject(storage: &Storage, subject: ActivitySubject) -> Vec<StoredEvent> {
    sqlx::query_as(
        "SELECT at, kind, reason FROM activity_event
             WHERE subject_kind = ?1 AND subject_id = ?2
             ORDER BY id",
    )
    .bind(subject.kind().as_str())
    .bind(subject.id())
    .fetch_all(storage.pool().read())
    .await
    .expect("events of a subject")
}

// A season flipped alone, its episodes left as they are.
async fn set_season_flag(storage: &Storage, season: i64, monitored: bool) {
    sqlx::query("UPDATE seasons SET monitored = ?2 WHERE id = ?1")
        .bind(season)
        .bind(monitored)
        .execute(storage.pool().write())
        .await
        .expect("season flag");
}

async fn events_of(storage: &Storage, library: &Library) -> Vec<Vec<StoredEvent>> {
    let mut events = Vec::new();
    for subject in library.subjects() {
        events.push(for_subject(storage, subject).await);
    }
    events
}

async fn stopped_by_cider(storage: &Storage, movie_id: i64) -> bool {
    storage
        .activity_events()
        .auto_unmonitored(ActivitySubjectKind::Movie, &[movie_id])
        .await
        .expect("auto-unmonitored read")
        == [movie_id]
}

async fn monitored(storage: &Storage, library: &Library) -> [bool; 4] {
    [
        storage
            .movies()
            .by_id(library.movie)
            .await
            .expect("read movie")
            .expect("movie row")
            .movie
            .monitored,
        storage
            .episodes()
            .by_id(library.episode)
            .await
            .expect("read episode")
            .expect("episode row")
            .monitored,
        storage
            .seasons()
            .by_id(library.season)
            .await
            .expect("read season")
            .expect("season row")
            .monitored,
        storage
            .albums()
            .by_id(library.album)
            .await
            .expect("read album")
            .expect("album row")
            .monitored,
    ]
}

async fn library(storage: &Storage) -> Library {
    let movie = movie(storage).await;
    let (series, season, episode) = series(storage).await;
    let placement = Placement::on_seeded_profile(storage, MediaType::Music, "/library/music").await;
    let artist = storage
        .artists()
        .create(&test_util::new_artist(
            "Pink Floyd",
            placement,
            SEEDED_METADATA_PROFILE,
        ))
        .await
        .expect("artist")
        .id;
    let album = album(storage, artist, "Animals").await;
    Library {
        movie,
        series,
        season,
        episode,
        artist,
        album,
    }
}

async fn movie(storage: &Storage) -> i64 {
    let placement =
        Placement::on_seeded_profile(storage, MediaType::Movies, "/library/movies").await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            ..test_util::new_movie(550, "Fight Club", placement)
        })
        .await
        .expect("movie")
        .id
}

async fn series(storage: &Storage) -> (i64, i64, i64) {
    let placement = Placement::on_seeded_profile(storage, MediaType::Tv, "/library/tv").await;
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2008),
            status: SeriesStatus::Ended,
            ..test_util::new_series(81_189, "Breaking Bad", placement)
        })
        .await
        .expect("series")
        .id;
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season")
        .id;
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series,
            season_id: season,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("episode")
        .id;
    (series, season, episode)
}

async fn album(storage: &Storage, artist_id: i64, title: &str) -> i64 {
    storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album")
        .id
}
