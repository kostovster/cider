use std::collections::BTreeSet;

use cider_core::SubtitleLanguage::{self, Bulgarian, English, German, Spanish};
use cider_core::{EnglishSource, MediaType, QualityTier, Stamp, SubtitlesBeside, SubtitlesInFile};
use tempfile::TempDir;

use crate::Storage;
use crate::error::StorageError;
use crate::test_util::{self, Placement, TestStorage, at, storage};

use super::{LanguageCount, LookedVideo, SubtitleCounts, Video, VideoFile};

const SEEN: Stamp = Stamp::new(4_700_000_000, 1_700_000_000);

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

    async fn film(&self, tmdb: u32, title: &str, added_at: i64) -> Video {
        let movie = self
            .storage
            .movies()
            .create(&test_util::new_movie(tmdb, title, self.movies))
            .await
            .expect("the movie is seeded");
        let path = format!("/data/movies/{title}.mkv");
        let file = self
            .storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie.id,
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
