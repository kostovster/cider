use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cider_core::{Genre, GenreSource, MbId, MediaType, VotedGenre};
use cider_events::{LibraryChange, LibraryChangeAction, NoopLibraryPublisher};
use cider_search::AdapterCache;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{NewTrack, NewTrackFile, Storage};
use cider_test_support::FakeMusicMetadataProvider;
use cider_test_support::media_files::{self, AudioTags};

use super::super::test::{seed_artist, seeded_artist_id};
use super::GenrePicks;
use crate::library_publisher::test::RecordingLibrary;
use crate::music::run_track_refresh_loop;
use crate::music::test::{collaborators_with, quiet_bus};

const VOTED: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const TAGGED: &str = "a1b2c3d4-0000-4000-8000-000000000002";
const UNTAGGED: &str = "a1b2c3d4-0000-4000-8000-000000000003";

struct Library {
    storage: Storage,
    songs: PathBuf,
    // The database's and the songs' folder.
    _dir: tempfile::TempDir,
}

impl Library {
    async fn new() -> Self {
        let TestStorage { storage, dir } = storage().await;
        Self {
            storage,
            songs: dir.path().join("songs"),
            _dir: dir,
        }
    }

    // One FLAC a genre, in track order.
    async fn hold(&self, album_id: i64, genres: &[Option<&str>]) {
        for (number, genre) in (1..).zip(genres) {
            let path = self.song(album_id, number);
            media_files::write_tagged_flac(
                Path::new(&path),
                None,
                &AudioTags {
                    genre: *genre,
                    ..AudioTags::default()
                },
            );
            let track = self
                .storage
                .tracks()
                .create(&NewTrack {
                    album_id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: "A Song".to_owned(),
                    duration_ms: None,
                })
                .await
                .expect("track");
            self.storage
                .track_files()
                .insert(&NewTrackFile {
                    track_id: track.id,
                    path,
                    size_bytes: 1,
                    quality: None,
                    parsed: None,
                    imported_at: at(1_000),
                    grab_id: None,
                })
                .await
                .expect("file");
        }
    }

    fn song(&self, album_id: i64, number: u16) -> String {
        self.songs
            .join(format!("{album_id}/{number:02}.flac"))
            .to_str()
            .expect("a UTF-8 path")
            .to_owned()
    }

    async fn vote(&self, album_id: i64, release_group: &str, name: &str) {
        let artist_id = seeded_artist_id(&self.storage, album_id).await;
        let votes = BTreeMap::from([(
            MbId::try_from(release_group).expect("mbid"),
            vec![VotedGenre {
                genre: Genre::listed(name).expect("a genre"),
                votes: 2,
            }],
        )]);
        self.storage
            .albums()
            .note_genre_votes(artist_id, &votes)
            .await
            .expect("votes");
    }

    async fn genres(&self, album_id: i64) -> Option<(GenreSource, Vec<String>)> {
        self.storage
            .albums()
            .genres(album_id)
            .await
            .expect("the album's genres")
            .map(|picked| {
                let names = picked
                    .genres
                    .iter()
                    .map(|genre| genre.name().to_owned())
                    .collect();
                (picked.source, names)
            })
    }
}

fn from(source: GenreSource, names: &[&str]) -> (GenreSource, Vec<String>) {
    (source, names.iter().map(|&name| name.to_owned()).collect())
}

#[tokio::test]
async fn an_album_takes_its_votes_else_its_songs_genres_and_open_pages_are_told_once() {
    let library = Library::new().await;
    let albums = seed_artist(
        &library.storage,
        &[(VOTED, true), (TAGGED, true), (UNTAGGED, false)],
    )
    .await;
    let artist_id = seeded_artist_id(&library.storage, albums[0]).await;
    library.vote(albums[0], VOTED, "trip hop").await;
    library.hold(albums[0], &[Some("House")]).await;
    library.vote(albums[1], TAGGED, "electronic").await;
    library
        .hold(albums[1], &[Some("Deep House; Techno"), Some("Techno")])
        .await;
    library.hold(albums[2], &[None]).await;
    let (first, second) = (RecordingLibrary::default(), RecordingLibrary::default());
    let mut picks = GenrePicks::default();

    picks.pick_due(&library.storage, &first).await;
    picks.pick_due(&library.storage, &second).await;

    let mut picked = Vec::new();
    for album in albums {
        picked.push(library.genres(album).await);
    }
    assert_eq!(
        vec![
            Some(from(GenreSource::MusicBrainz, &["trip hop"])),
            Some(from(GenreSource::Songs, &["techno", "deep house"])),
            None,
        ],
        picked,
    );
    assert_eq!(
        (
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                artist_id,
            )],
            vec![],
        ),
        (first.told(), second.told()),
        "the artist once for both albums, and no one while nothing changes",
    );
}

#[tokio::test]
async fn new_votes_pick_an_albums_genres_again() {
    let library = Library::new().await;
    let album = seed_artist(&library.storage, &[(VOTED, true)]).await[0];
    library.hold(album, &[Some("House")]).await;
    let mut picks = GenrePicks::default();

    picks
        .pick_due(&library.storage, &NoopLibraryPublisher)
        .await;
    let by_its_song = library.genres(album).await;
    library.vote(album, VOTED, "trip hop").await;
    picks
        .pick_due(&library.storage, &NoopLibraryPublisher)
        .await;

    assert_eq!(
        [
            Some(from(GenreSource::Songs, &["house"])),
            Some(from(GenreSource::MusicBrainz, &["trip hop"])),
        ],
        [by_its_song, library.genres(album).await],
    );
}

#[tokio::test]
async fn five_songs_at_most_speak_for_an_album_from_its_first_to_its_last() {
    let library = Library::new().await;
    let album = seed_artist(&library.storage, &[(TAGGED, true)]).await[0];
    let techno_first: Vec<Option<&str>> = (0..10)
        .map(|song| Some(if song < 4 { "Techno" } else { "House" }))
        .collect();
    library.hold(album, &techno_first).await;
    for passed_over in [2, 4, 6, 8, 10] {
        std::fs::remove_file(library.song(album, passed_over)).expect("the song goes");
    }

    GenrePicks::default()
        .pick_due(&library.storage, &NoopLibraryPublisher)
        .await;

    assert_eq!(
        Some(from(GenreSource::Songs, &["house", "techno"])),
        library.genres(album).await,
        "the first five alone would name techno first",
    );
}

#[tokio::test]
async fn an_album_whose_songs_cannot_be_read_waits_for_them_and_holds_up_no_other() {
    let library = Library::new().await;
    let albums = seed_artist(&library.storage, &[(TAGGED, true), (UNTAGGED, true)]).await;
    for album in &albums {
        library.hold(*album, &[Some("House")]).await;
    }
    let (song, away) = (library.song(albums[0], 1), library.songs.join("away.flac"));
    std::fs::rename(&song, &away).expect("the song goes away");
    let mut picks = GenrePicks::default();

    picks
        .pick_due(&library.storage, &NoopLibraryPublisher)
        .await;
    let while_away = [
        library.genres(albums[0]).await,
        library.genres(albums[1]).await,
    ];
    std::fs::rename(&away, &song).expect("the song comes back");
    picks
        .pick_due(&library.storage, &NoopLibraryPublisher)
        .await;

    let house = Some(from(GenreSource::Songs, &["house"]));
    assert_eq!(
        ([None, house.clone()], house),
        (while_away, library.genres(albums[0]).await),
    );
}

#[tokio::test]
async fn the_track_refresh_loop_picks_the_genres_on_its_first_tick() {
    let library = Library::new().await;
    let album = seed_artist(&library.storage, &[(TAGGED, true)]).await[0];
    library.hold(album, &[Some("House")]).await;
    let (bus, _dispatcher) = quiet_bus();
    let collaborators = collaborators_with(
        &library.storage,
        FakeMusicMetadataProvider::new(),
        bus,
        AdapterCache::default(),
    );

    let picked = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::select! {
            () = run_track_refresh_loop(Arc::new(collaborators), Arc::new(NoopLibraryPublisher)) => {}
            () = async {
                while library.genres(album).await.is_none() {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
    })
    .await;

    assert!(picked.is_ok(), "the loop's tick picks the album's genres");
}
