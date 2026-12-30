use std::collections::BTreeSet;

use cider_core::SubtitleLanguage::{self, Bulgarian, English, German, Spanish};
use cider_core::{
    EnglishSource, MediaType, QualityTier, Stamp, SubtitlesBeside, SubtitlesInFile, TmdbId, TvdbId,
};
use tempfile::TempDir;

use crate::Storage;
use crate::error::StorageError;
use crate::repo::{NewEpisode, NewSeason};
use crate::test_util::{self, Placement, TestStorage, at, storage};

use super::{
    LanguageCount, LookedVideo, StoredDraft, SubtitleCounts, SubtitleTask, SubtitleTitle, Video,
    VideoFile,
};

const SEEN: Stamp = Stamp::new(4_700_000_000, 1_700_000_000);
const NOW: i64 = 100;
const LATER: i64 = 101;

#[tokio::test]
async fn a_new_video_is_not_looked_at_until_its_look_is_recorded() {
    let library = Library::new().await;
    let old = library.film(1, "Harbor Lights", 10).await;
    let episode = library.episode_file("Northbound S01E01", 30).await;
    let new = library.film(2, "Paper Lanterns", 20).await;
    let work = library.storage.subtitle_work();

    assert_eq!(
        vec![episode.clone(), new.clone(), old.clone()],
        work.unlooked(10).await.expect("the new videos read"),
        "films and episodes, newest first",
    );
    assert_eq!(
        vec![episode.clone()],
        work.unlooked(1).await.expect("the newest video reads"),
    );

    let (film_id, episode_id) = (
        library.look(&new, &[], None).await,
        library.look(&episode, &[], None).await,
    );

    assert_eq!(
        vec![old],
        work.unlooked(10).await.expect("the new videos read"),
    );
    assert_eq!(
        vec![
            LookedVideo {
                id: film_id,
                video: new,
                seen: Some(SEEN),
            },
            LookedVideo {
                id: episode_id,
                video: episode,
                seen: Some(SEEN),
            },
        ],
        work.looked().await.expect("the looked videos read"),
        "each is known by its path, whichever kind it is",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_failed_look_leaves_the_unlooked_and_every_language_count() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let work = library.storage.subtitle_work();
    let id = library
        .look(&film, &[English], Some(EnglishSource::Track))
        .await;

    assert!(work.record_unread(&film).await.expect("the look is stored"));

    assert_eq!(
        vec![LookedVideo {
            id,
            video: film,
            seen: None,
        }],
        work.looked().await.expect("the looked videos read"),
    );
    assert_eq!(
        Vec::<Video>::new(),
        work.unlooked(10).await.expect("the new videos read"),
        "a file that cannot be read does not hold the others up",
    );
    assert_eq!(
        SubtitleCounts {
            videos: 1,
            looked: 1,
            made: 0,
            languages: SubtitleLanguage::ALL
                .map(|language| lacking(language, 0, 0, 0))
                .to_vec(),
        },
        work.counts().await.expect("the counts read"),
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_look_at_a_moved_video_is_not_recorded() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let episode = library.episode_file("Northbound S01E01", 10).await;
    let work = library.storage.subtitle_work();
    let ids = [film.file, episode.file].map(|file| match file {
        VideoFile::Movie(id) | VideoFile::Episode(id) => id,
    });
    assert_eq!(ids[0], ids[1], "the two kinds share an id here");

    for video in [
        Video {
            path: "/data/movies/Harbor Lights (1998).mkv".to_owned(),
            ..film.clone()
        },
        Video {
            file: film.file,
            path: episode.path,
        },
    ] {
        let looked = work
            .record_look(&video, SEEN, &in_file(&[], None), &nothing_beside())
            .await
            .expect("the look is asked to be stored");
        let unread = work
            .record_unread(&video)
            .await
            .expect("the failed look is asked to be stored");
        assert_eq!(
            (false, false),
            (looked, unread),
            "no file of this kind and id is at {}",
            video.path,
        );
    }

    assert_eq!(
        Vec::<LookedVideo>::new(),
        work.looked().await.expect("the looked videos read"),
    );
    library.storage.close().await;
}

#[tokio::test]
async fn the_same_listing_writes_nothing() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let work = library.storage.subtitle_work();
    let id = library.look(&film, &[], None).await;
    let listing = SubtitlesBeside::new(
        BTreeSet::from([English, German]),
        true,
        BTreeSet::from([Spanish]),
    );
    let first = work.record_beside(id, &listing).await;
    sqlx::query(
        "CREATE TRIGGER no_write BEFORE UPDATE ON subtitle_work
         BEGIN SELECT RAISE(ABORT, 'a write'); END",
    )
    .execute(library.storage.pool().write())
    .await
    .expect("writes are refused from here on");

    let again = work.record_beside(id, &listing).await;
    let other = work.record_beside(id, &nothing_beside()).await;
    let gone = work.record_beside(id + 1, &listing).await;

    assert!(
        matches!(
            (&first, &again, &other, &gone),
            (
                Ok(true),
                Ok(true),
                Err(StorageError::Query { .. }),
                Ok(false),
            )
        ),
        "the same listing is told apart from another one and from work that is gone, got \
         {first:?}, {again:?}, {other:?}, {gone:?}",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn counts_tell_what_can_be_made_from_text_and_what_from_sound() {
    let library = Library::new().await;
    let work = library.storage.subtitle_work();
    for (tmdb, title, languages, english) in [
        (
            1,
            "Track",
            &[English, Spanish][..],
            Some(EnglishSource::Track),
        ),
        (2, "Captions", &[], Some(EnglishSource::Captions)),
        (3, "Sound", &[German], Some(EnglishSource::Sound)),
        (4, "Nothing", &[], None),
    ] {
        let film = library.film(tmdb, title, 10).await;
        library.look(&film, languages, english).await;
    }
    let made = library.film(5, "Made", 10).await;
    let id = library
        .look(&made, &[], Some(EnglishSource::Captions))
        .await;
    let own = SubtitlesBeside::new(
        BTreeSet::from([German]),
        false,
        BTreeSet::from([Spanish, Bulgarian]),
    );
    assert!(
        work.record_beside(id, &own)
            .await
            .expect("cider's own files are stored"),
    );
    library.film(6, "New", 10).await;

    assert_eq!(
        SubtitleCounts {
            videos: 6,
            looked: 5,
            made: 2,
            languages: vec![
                lacking(English, 2, 0, 1),
                lacking(Spanish, 3, 1, 1),
                lacking(German, 3, 2, 0),
                lacking(Bulgarian, 4, 2, 1),
            ],
        },
        work.counts().await.expect("the counts read"),
    );
    library.storage.close().await;
}

#[tokio::test]
async fn someone_s_english_file_counts_as_text() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let work = library.storage.subtitle_work();
    let id = library.look(&film, &[], Some(EnglishSource::Sound)).await;
    let text = SubtitlesBeside::new(BTreeSet::new(), true, BTreeSet::new());
    // A picture subtitle says English and gives nothing to translate.
    let picture = SubtitlesBeside::new(BTreeSet::from([English]), false, BTreeSet::new());

    for (beside, from_text, from_sound) in [(text, 1, 0), (picture, 0, 1)] {
        assert!(
            work.record_beside(id, &beside)
                .await
                .expect("the listing is stored"),
        );
        assert_eq!(
            vec![
                lacking(English, 0, 0, 0),
                lacking(Spanish, 1, from_text, from_sound),
                lacking(German, 1, from_text, from_sound),
                lacking(Bulgarian, 1, from_text, from_sound),
            ],
            work.counts().await.expect("the counts read").languages,
            "beside the film lie {beside:?}",
        );
    }
    library.storage.close().await;
}

#[tokio::test]
async fn a_changed_file_forgets_its_script_and_its_draft() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let id = library.begun(&film, &[English]).await;
    let begun = SubtitleTask {
        id,
        video: film.clone(),
        seen: SEEN,
        held: BTreeSet::from([English]),
        failures: 1,
        script: Some("the script".to_owned()),
        draft: Some(draft(Spanish)),
    };
    assert_eq!(Some(begun.clone()), library.next(&[Spanish], false).await);
    let changed = Stamp::new(4_800_000_000, 1_700_000_500);

    assert!(
        library
            .storage
            .subtitle_work()
            .record_look(
                &film,
                changed,
                &in_file(&[], Some(EnglishSource::Captions)),
                &nothing_beside(),
            )
            .await
            .expect("the second look is stored"),
    );

    assert_eq!(
        Some(SubtitleTask {
            seen: changed,
            failures: 0,
            script: None,
            draft: None,
            ..begun
        }),
        library.next(&[Spanish], false).await,
        "the work keeps its id and nothing of the file before",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_start_over_forgets_what_is_at_hand_and_keeps_the_failures() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let id = library.begun(&film, &[English]).await;

    assert!(
        library
            .storage
            .subtitle_work()
            .start_over(id)
            .await
            .expect("the start over is stored"),
    );

    assert_eq!(
        Some(SubtitleTask {
            id,
            video: film,
            seen: SEEN,
            held: BTreeSet::from([English]),
            failures: 1,
            script: None,
            draft: None,
        }),
        library.next(&[Spanish], false).await,
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_new_english_file_ends_the_wait() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let id = library.look(&film, &[], Some(EnglishSource::Sound)).await;
    let work = library.storage.subtitle_work();
    let others = |languages: &[SubtitleLanguage], english_text| {
        SubtitlesBeside::new(
            languages.iter().copied().collect(),
            english_text,
            BTreeSet::new(),
        )
    };
    assert!(work.wait(id, at(LATER)).await.expect("the wait is stored"));

    for (beside, failures) in [
        (others(&[German], false), None),
        (others(&[German], true), Some(0)),
    ] {
        assert!(
            work.record_beside(id, &beside)
                .await
                .expect("the listing is stored"),
        );
        assert_eq!(
            failures,
            library
                .next(&[Spanish], true)
                .await
                .map(|task| task.failures),
            "beside the film lie {beside:?}",
        );
    }

    assert!(work.wait(id, at(LATER)).await.expect("the wait is stored"));
    assert!(
        work.record_beside(id, &others(&[German, Bulgarian], true))
            .await
            .expect("the listing is stored"),
    );
    assert_eq!(
        None,
        library.next(&[Spanish], true).await,
        "an English file that lay there already ends no wait",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn the_newest_video_comes_first_and_a_begun_language_before_it() {
    let library = Library::new().await;
    let work = library.storage.subtitle_work();
    let old = library.film(1, "Harbor Lights", 10).await;
    let new = library.episode_file("Northbound S01E01", 30).await;
    let between = library.film(2, "Paper Lanterns", 20).await;
    let track = Some(EnglishSource::Track);
    let old_id = library.look(&old, &[], track).await;
    let new_id = library.look(&new, &[], track).await;
    library.look(&between, &[], track).await;

    let mut order = vec![library.next_video().await];
    assert!(
        work.save_draft(old_id, &draft(Spanish))
            .await
            .expect("the draft is stored"),
    );
    order.push(library.next_video().await);
    for id in [old_id, new_id] {
        assert!(work.wait(id, at(LATER)).await.expect("the wait is stored"));
        order.push(library.next_video().await);
    }

    assert_eq!(
        vec![Some(new.clone()), Some(old), Some(new), Some(between)],
        order,
        "at first; with a draft of the old film; while that waits; while the episode does too",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_video_with_sound_alone_waits_for_a_listening_model() {
    let library = Library::new().await;
    let silent = library.film(1, "Harbor Lights", 20).await;
    library.look(&silent, &[], None).await;
    let spoken = library.film(2, "Paper Lanterns", 10).await;
    let id = library.look(&spoken, &[], Some(EnglishSource::Sound)).await;
    let next = async |listening| {
        library
            .next(&[Spanish], listening)
            .await
            .map(|task| task.id)
    };

    let without_a_script = [next(false).await, next(true).await];
    assert!(
        library
            .storage
            .subtitle_work()
            .save_script(id, "the script")
            .await
            .expect("the script is stored"),
    );
    let with_one = next(false).await;

    assert_eq!(
        ([None, Some(id)], Some(id)),
        (without_a_script, with_one),
        "what was heard already needs no model that listens, and a film without any English is \
         never next",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_video_that_waits_is_passed_over_until_its_time() {
    let library = Library::new().await;
    let work = library.storage.subtitle_work();
    let old = library.film(1, "Harbor Lights", 10).await;
    let old_id = library.look(&old, &[], Some(EnglishSource::Track)).await;
    let new = library.film(2, "Paper Lanterns", 20).await;
    let new_id = library.look(&new, &[], Some(EnglishSource::Track)).await;
    for next_at in [at(500), at(1_000)] {
        assert!(
            work.wait(new_id, next_at)
                .await
                .expect("the wait is stored")
        );
    }

    let mut order = Vec::new();
    for now in [999, 1_000] {
        let task = work
            .next(at(now), &BTreeSet::from([Spanish]), false)
            .await
            .expect("the next video reads")
            .expect("a video is due");
        order.push((task.id, task.failures));
    }

    assert_eq!(vec![(old_id, 0), (new_id, 2)], order);
    library.storage.close().await;
}

#[tokio::test]
async fn a_video_with_every_chosen_language_is_never_next() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let id = library
        .look(&film, &[Spanish], Some(EnglishSource::Track))
        .await;
    let beside = SubtitlesBeside::new(BTreeSet::from([German]), false, BTreeSet::from([Bulgarian]));
    assert!(
        library
            .storage
            .subtitle_work()
            .record_beside(id, &beside)
            .await
            .expect("the listing is stored"),
    );
    for chosen in [&[][..], &[English], &[Spanish], &[German], &[Bulgarian]] {
        assert_eq!(None, library.next(chosen, true).await, "{chosen:?} chosen");
    }
    assert_eq!(None, library.next(&SubtitleLanguage::ALL, true).await);

    assert!(
        library
            .storage
            .subtitle_work()
            .record_beside(id, &nothing_beside())
            .await
            .expect("the listing is stored"),
    );

    assert_eq!(
        Some(BTreeSet::from([English, Spanish])),
        library
            .next(&[Spanish, Bulgarian], true)
            .await
            .map(|task| task.held),
        "one that lacks a chosen language is next, with what it holds",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn the_last_language_takes_the_script_with_it() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let id = library.begun(&film, &[English]).await;
    let begun = library
        .next(&[Spanish, German], false)
        .await
        .expect("the film is next");

    for (own, keeps_script, script) in [
        (vec![Spanish], true, begun.script.clone()),
        (vec![Spanish, German], false, None),
    ] {
        let beside = SubtitlesBeside::new(BTreeSet::new(), false, own.iter().copied().collect());
        assert!(
            library
                .storage
                .subtitle_work()
                .finish_language(id, &beside, keeps_script)
                .await
                .expect("the finished language is stored"),
        );
        assert_eq!(
            Some(SubtitleTask {
                held: own.into_iter().chain([English]).collect(),
                failures: 0,
                script,
                draft: None,
                ..begun.clone()
            }),
            library.next(&SubtitleLanguage::ALL, false).await,
            "the script stays while it is kept: {keeps_script}",
        );
    }
    library.storage.close().await;
}

#[tokio::test]
async fn a_deleted_file_takes_its_work_and_a_late_save_finds_nothing() {
    let library = Library::new().await;
    let work = library.storage.subtitle_work();
    let gone = library.film(1, "Harbor Lights", 10).await;
    let gone_id = library.look(&gone, &[], None).await;
    assert_eq!(
        (true, false),
        (
            work.is_at(gone_id, &gone.path)
                .await
                .expect("the work reads"),
            work.is_at(gone_id, "/data/movies/Harbor Lights (1998).mkv")
                .await
                .expect("the work reads"),
        ),
        "the video is where it was read, and nowhere else",
    );
    sqlx::query("DELETE FROM movie_files")
        .execute(library.storage.pool().write())
        .await
        .expect("the file's row is deleted");
    let new = library.film(2, "Paper Lanterns", 20).await;
    let new_id = library.look(&new, &[], None).await;
    assert_eq!(gone.file, new.file, "the new film took the file's id over");
    assert_ne!(gone_id, new_id, "the work's id is never given out again");

    let late = [
        work.is_at(gone_id, &gone.path).await,
        work.record_beside(gone_id, &nothing_beside()).await,
        work.save_script(gone_id, "the script").await,
        work.save_draft(gone_id, &draft(Spanish)).await,
        work.finish_language(gone_id, &nothing_beside(), false)
            .await,
        work.start_over(gone_id).await,
        work.wait(gone_id, at(LATER)).await,
        work.record_look(&gone, SEEN, &in_file(&[], None), &nothing_beside())
            .await,
    ]
    .map(|late| late.expect("the save is asked"));

    assert_eq!([false; 8], late);
    library.storage.close().await;
}

#[tokio::test]
async fn a_written_subtitle_is_untold_until_the_servers_are_asked() {
    let library = Library::new().await;
    let work = library.storage.subtitle_work();
    let film = library.film(1, "Harbor Lights", 10).await;
    let film_id = library.look(&film, &[], None).await;
    let episode = library.episode_file("Northbound S01E01", 10).await;
    let episode_id = library.look(&episode, &[], None).await;
    let untold = async |but| work.untold(but).await.expect("the untold work reads");

    let at_first = untold(None).await;
    for id in [film_id, episode_id] {
        assert!(
            work.finish_language(id, &nothing_beside(), false)
                .await
                .expect("the finished language is stored"),
        );
    }
    let written = (untold(None).await, untold(Some(film_id)).await);
    work.told(film_id).await.expect("the film is told");
    assert!(
        work.record_look(&episode, SEEN, &in_file(&[], None), &nothing_beside())
            .await
            .expect("another look is stored"),
    );

    assert_eq!(
        (
            Vec::new(),
            (
                vec![(film_id, MediaType::Movies), (episode_id, MediaType::Tv)],
                vec![(episode_id, MediaType::Tv)],
            ),
            vec![(episode_id, MediaType::Tv)],
        ),
        (at_first, written, untold(None).await),
        "each is untold until it is told, another look at it included",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_subtitle_of_cider_s_own_the_row_did_not_know_is_untold() {
    let library = Library::new().await;
    let work = library.storage.subtitle_work();
    let own = |languages: &[SubtitleLanguage]| {
        SubtitlesBeside::new(BTreeSet::new(), false, languages.iter().copied().collect())
    };
    let looks = async |video: &Video, beside: &SubtitlesBeside| {
        work.record_look(video, SEEN, &in_file(&[], None), beside)
            .await
            .expect("the look is stored");
    };
    let lists = async |id, beside: &SubtitlesBeside| {
        work.record_beside(id, beside)
            .await
            .expect("the listing is stored");
    };
    let is_untold = async || {
        !work
            .untold(None)
            .await
            .expect("the untold work reads")
            .is_empty()
    };
    let film = library.film(1, "Harbor Lights", 10).await;

    looks(&film, &own(&[Spanish])).await;
    let at_the_first_look = is_untold().await;
    let id = work.looked().await.expect("the looked videos read")[0].id;
    work.told(id).await.expect("the film is told");
    looks(&film, &own(&[Spanish])).await;
    lists(id, &own(&[Spanish])).await;
    let known = is_untold().await;
    lists(id, &own(&[German, Spanish])).await;
    let listed = is_untold().await;
    work.told(id).await.expect("the film is told");
    lists(id, &own(&[German])).await;
    let removed = is_untold().await;
    looks(&film, &own(&[Bulgarian])).await;

    assert_eq!(
        [true, false, true, false, true],
        [at_the_first_look, known, listed, removed, is_untold().await],
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_film_s_title_is_its_movie_s() {
    let library = Library::new().await;
    // A movie without a file, so that the file's id is not its movie's.
    library.movie(1, "Paper Lanterns").await;
    let film = library.film(2, "Harbor Lights", 10).await;
    sqlx::query("UPDATE movies SET year = 1998, overview = 'A keeper stays.' WHERE tmdb_id = 2")
        .execute(library.storage.pool().write())
        .await
        .expect("the movie is described");

    assert_eq!(
        Some(SubtitleTitle::Movie {
            title: "Harbor Lights".to_owned(),
            year: Some(1998),
            overview: Some("A keeper stays.".to_owned()),
            tmdb_id: TmdbId::try_from(2_u32).expect("a TMDB id"),
        }),
        library
            .storage
            .subtitle_work()
            .title(film.file)
            .await
            .expect("the title reads"),
    );
    library.storage.close().await;
}

#[tokio::test]
async fn a_title_of_two_episodes_names_both() {
    let library = Library::new().await;
    let work = library.storage.subtitle_work();
    let lone = library.episode_file("Northbound S01E01", 10).await;
    let double = library.episode_file("Northbound S02E03-E10", 10).await;
    let episodes = library.season_of("Northbound", 2, &[10, 3, 4]).await;
    let VideoFile::Episode(double_id) = double.file else {
        panic!("the double episode is an episode file");
    };
    library
        .storage
        .episode_files()
        .attach(double_id, &episodes[..2])
        .await
        .expect("the file backs two episodes");

    assert_eq!(
        (
            None,
            Some(SubtitleTitle::Episode {
                series: "Northbound".to_owned(),
                year: None,
                overview: None,
                tvdb_id: TvdbId::try_from(7_u32).expect("a TVDB id"),
                season: 2,
                episodes: vec![3, 10],
            }),
        ),
        (
            work.title(lone.file).await.expect("the lone file reads"),
            work.title(double.file).await.expect("the title reads"),
        ),
        "a file that backs no episode has no title, one that backs two names both in order",
    );
    library.storage.close().await;
}

#[tokio::test]
async fn stored_work_that_does_not_read_is_malformed_data() {
    let library = Library::new().await;
    let film = library.film(1, "Harbor Lights", 10).await;
    let work = library.storage.subtitle_work();
    for garbled in [
        "UPDATE subtitle_work SET seen = 'yesterday'",
        "UPDATE subtitle_work SET in_file = '[\"fr\"]'",
        "UPDATE subtitle_work SET own = '[\"EN\"]'",
    ] {
        library.look(&film, &[], Some(EnglishSource::Track)).await;
        sqlx::query(garbled)
            .execute(library.storage.pool().write())
            .await
            .expect("the row is garbled");

        let read = work.next(at(0), &BTreeSet::from([Spanish]), false).await;

        assert!(
            matches!(read, Err(StorageError::MalformedData(_))),
            "after {garbled}, got {read:?}",
        );
    }
    library.storage.close().await;
}

struct Library {
    storage: Storage,
    movies: Placement,
    _dir: TempDir,
}

impl Library {
    async fn new() -> Self {
        let TestStorage { storage, dir } = storage().await;
        let movies =
            Placement::on_seeded_profile(&storage, MediaType::Movies, "/data/movies").await;
        Self {
            storage,
            movies,
            _dir: dir,
        }
    }

    async fn movie(&self, tmdb: u32, title: &str) -> i64 {
        self.storage
            .movies()
            .create(&test_util::new_movie(tmdb, title, self.movies))
            .await
            .expect("the movie is seeded")
            .id
    }

    async fn film(&self, tmdb: u32, title: &str, added_at: i64) -> Video {
        let movie_id = self.movie(tmdb, title).await;
        let path = format!("/data/movies/{title}.mkv");
        let file = self
            .storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie_id,
                path.clone(),
                1,
                QualityTier::WebDl1080p,
                at(added_at),
            ))
            .await
            .expect("its file is seeded");
        Video {
            file: VideoFile::Movie(file.id),
            path,
        }
    }

    async fn episode_file(&self, name: &str, imported_at: i64) -> Video {
        let path = format!("/data/tv/{name}.mkv");
        let file = self
            .storage
            .episode_files()
            .create(&test_util::episode_file(
                path.clone(),
                1,
                None,
                None,
                at(imported_at),
            ))
            .await
            .expect("the episode file is seeded");
        Video {
            file: VideoFile::Episode(file.id),
            path,
        }
    }

    // Season `number` of a new series, holding episodes `numbers`; answers their ids.
    async fn season_of(&self, series: &str, number: u16, numbers: &[u16]) -> Vec<i64> {
        let placement =
            Placement::on_seeded_profile(&self.storage, MediaType::Tv, "/data/tv").await;
        let series_id = self
            .storage
            .series()
            .create(&test_util::new_series(7, series, placement))
            .await
            .expect("the series is seeded")
            .id;
        let season_id = self
            .storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number,
                monitored: true,
            })
            .await
            .expect("the season is seeded")
            .id;
        let mut ids = Vec::new();
        for number in numbers {
            let episode = self
                .storage
                .episodes()
                .create(&NewEpisode {
                    series_id,
                    season_id,
                    number: *number,
                    absolute_number: None,
                    title: None,
                    aired_at: None,
                    monitored: true,
                })
                .await
                .expect("the episode is seeded");
            ids.push(episode.id);
        }
        ids
    }

    // The next video at `NOW` with `languages` chosen.
    async fn next(&self, languages: &[SubtitleLanguage], listening: bool) -> Option<SubtitleTask> {
        self.storage
            .subtitle_work()
            .next(at(NOW), &languages.iter().copied().collect(), listening)
            .await
            .expect("the next video reads")
    }

    async fn next_video(&self) -> Option<Video> {
        self.next(&[Spanish], false).await.map(|task| task.video)
    }

    // A video that failed once and is due again, with a script and a Spanish draft.
    async fn begun(&self, video: &Video, languages: &[SubtitleLanguage]) -> i64 {
        let id = self
            .look(video, languages, Some(EnglishSource::Track))
            .await;
        let work = self.storage.subtitle_work();
        let saved = [
            work.save_script(id, "the script").await,
            work.save_draft(id, &draft(Spanish)).await,
            work.wait(id, at(NOW)).await,
        ]
        .map(|saved| saved.expect("the work is stored"));
        assert_eq!([true; 3], saved, "the video is there");
        id
    }

    // Records a look at `video` that found nothing beside it; answers its work's id.
    async fn look(
        &self,
        video: &Video,
        languages: &[SubtitleLanguage],
        english: Option<EnglishSource>,
    ) -> i64 {
        let work = self.storage.subtitle_work();
        assert!(
            work.record_look(video, SEEN, &in_file(languages, english), &nothing_beside())
                .await
                .expect("the look is stored"),
            "the video is there",
        );
        work.looked()
            .await
            .expect("the looked videos read")
            .into_iter()
            .find(|looked| looked.video == *video)
            .expect("the look at the video is recorded")
            .id
    }
}

fn in_file(languages: &[SubtitleLanguage], english: Option<EnglishSource>) -> SubtitlesInFile {
    SubtitlesInFile::new(languages.iter().copied().collect(), english)
}

fn nothing_beside() -> SubtitlesBeside {
    SubtitlesBeside::new(BTreeSet::new(), false, BTreeSet::new())
}

fn draft(language: SubtitleLanguage) -> StoredDraft {
    StoredDraft {
        language,
        text: "the draft".to_owned(),
    }
}

const fn lacking(
    language: SubtitleLanguage,
    lacking: u32,
    from_text: u32,
    from_sound: u32,
) -> LanguageCount {
    LanguageCount {
        language,
        lacking,
        from_text,
        from_sound,
    }
}
