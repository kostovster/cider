// The runs that write cider's names into the recorded songs, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cider_core::{Album, QualityTier, ReleaseType, Track};
use cider_import::AdoptionLock;
use cider_import::music::parse;
use cider_import::music::tagging::{Ended, Outcome, Run, Step, Turn};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{AlbumUpdate, LibrarySettingsUpdate, LooksDue, PlexLook, Storage};
use cider_test_support::media_files::{self, AudioTags};
use lofty::file::TaggedFileExt as _;
use lofty::prelude::{Accessor as _, ItemKey};
use lofty::tag::TagType;
use tempfile::TempDir;

use self::common::music::{self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ALBUM_RG: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const RECORDING: &str = "0f6a5e3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f";
const LENGTH: Duration = Duration::from_secs(200);
// Later than any row of a test, and than the day its database came to be.
const LONG_AFTER: i64 = 100_000_000_000;

struct Library {
    storage: Storage,
    root: TempDir,
    album: Album,
    tracks: Vec<Track>,
    _db: TempDir,
}

impl Library {
    // An album of `titles` at tracks 1.. and no song yet, names in songs switched on.
    async fn new(titles: &[&str]) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let root = TempDir::new().expect("library root");
        let artist = music::seed_artist(
            &storage,
            ArtistSpec {
                root: root.path(),
                profile: Profile::Seeded,
                metadata: MetadataProfile::FirstListed,
                name: "Radiohead",
                sort_name: "Radiohead",
                mb_id: None,
            },
        )
        .await;
        let tracks: Vec<TrackSpec<'_>> = (1..)
            .zip(titles)
            .map(|(number, title)| TrackSpec {
                disc: 1,
                number,
                title,
                length_ms: i64::try_from(LENGTH.as_millis()).ok(),
                recording: Some(RECORDING),
            })
            .collect();
        let seeded = music::seed_album(
            &storage,
            artist,
            &AlbumSpec {
                title: "OK Computer",
                mb_id: Some(ALBUM_RG),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: false,
                tracks: &tracks,
            },
        )
        .await;
        switch(&storage, true).await;
        Self {
            storage,
            root,
            album: seeded.album,
            tracks: seeded.tracks,
            _db: dir,
        }
    }

    // `titles` as songs that name another album, each recorded on its track.
    async fn holding(titles: &[&str]) -> Self {
        let library = Self::new(titles).await;
        for (index, title) in titles.iter().enumerate() {
            library.song(index, title).await;
        }
        library
    }

    fn path(&self, index: usize) -> PathBuf {
        self.root
            .path()
            .join(format!("Radiohead/OK Computer/{:02}.flac", index + 1))
    }

    async fn song(&self, index: usize, title: &str) {
        let path = self.path(index);
        media_files::write_tagged_flac(
            &path,
            Some(LENGTH),
            &AudioTags {
                title: Some(title),
                album: Some("Rip"),
                ..AudioTags::default()
            },
        );
        self.record(index, &path).await;
    }

    async fn record(&self, index: usize, path: &Path) {
        track_files::record(
            &self.storage,
            self.tracks[index].id,
            path,
            QualityTier::Flac,
        )
        .await;
    }

    // Every turn of one run over the whole library, and how it ended.
    async fn run(&self) -> (Vec<Turn>, Ended) {
        let folders = [self.root.path().to_path_buf()];
        let (adoptions, stopping) = (AdoptionLock::default(), AtomicBool::new(false));
        let mut run = Run::open(&self.storage, &folders, &adoptions, &stopping)
            .await
            .expect("the run opens");
        let mut turns = Vec::new();
        loop {
            match run.next_step().await.expect("the step") {
                Step::Turn(turn) => turns.push(turn),
                Step::Ended(ended) => return (turns, ended),
            }
        }
    }

    // How many albums are due for a pick of their genres, and for a look in Plex.
    async fn genres_and_looks_due(&self) -> (usize, usize) {
        let genres = self.storage.albums().genres_due(0, 10).await;
        let looks = self.storage.plex_looks().due(long_after(), 10).await;
        (genres.expect("genres").len(), looks.expect("looks").len())
    }

    async fn pick_genres(&self) {
        let albums = self.storage.albums();
        for album in albums.genres_due(0, 10).await.expect("genres due") {
            albums.record_genres(&album, None).await.expect("the pick");
        }
    }

    async fn look_in_plex(&self) {
        let looks = self.storage.plex_looks();
        for album in looks.due(long_after(), 10).await.expect("looks due") {
            looks
                .record(&album, &PlexLook::default(), at(LONG_AFTER + 1))
                .await
                .expect("the look");
        }
    }

    async fn outcomes(&self) -> Vec<String> {
        let (turns, ended) = self.run().await;
        assert_eq!(Ended::Finished, ended);
        turns
            .iter()
            .flat_map(|turn| &turn.songs)
            .map(|song| {
                let name = Path::new(&song.path)
                    .file_name()
                    .expect("a name")
                    .to_string_lossy();
                format!("{name} {}", word(&song.outcome))
            })
            .collect()
    }
}

fn word(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Written { .. } => "written".to_owned(),
        Outcome::AlreadyRight => "right".to_owned(),
        Outcome::NamesAnother { title, written } => {
            format!("names {title}, written {}", written.is_some())
        }
        Outcome::Unwritable(reason) => reason.to_string(),
        Outcome::NoPlainFile => "no plain file".to_owned(),
        Outcome::Failed(_) => "failed".to_owned(),
    }
}

fn long_after() -> LooksDue {
    LooksDue {
        now: at(LONG_AFTER),
        settled_before: at(LONG_AFTER),
        unvoted_since: at(LONG_AFTER),
    }
}

async fn switch(storage: &Storage, on: bool) {
    storage
        .library_settings()
        .put(
            &LibrarySettingsUpdate {
                tidy_music_folders: false,
                tag_music_files: on,
            },
            5,
        )
        .await
        .expect("the switch");
}

// (album, title, track, recording id) as a player reads them.
fn names(path: &Path) -> (String, String, u32, Option<String>) {
    let tagged = lofty::read_from_path(path).expect("the song reads");
    let tag = tagged.primary_tag().expect("a tag");
    (
        tag.album().expect("an album").into_owned(),
        tag.title().expect("a title").into_owned(),
        tag.track().unwrap_or_default(),
        tag.get_string(ItemKey::MusicBrainzRecordingId)
            .map(str::to_owned),
    )
}

fn inode(path: &Path) -> u64 {
    std::fs::metadata(path).expect("stat").ino()
}

#[tokio::test]
async fn a_run_names_each_song_once_and_records_its_size() {
    let library = Library::holding(&["Airbag", "Lucky"]).await;

    let first = library.outcomes().await;
    let named = inode(&library.path(0));
    let second = library.outcomes().await;

    let recorded: Vec<u64> = library
        .storage
        .track_files()
        .by_album(library.album.id)
        .await
        .expect("the rows")
        .iter()
        .map(|file| file.size_bytes)
        .collect();
    let on_disk = [0, 1].map(|index| std::fs::metadata(library.path(index)).expect("stat").len());
    assert_eq!(
        (
            vec!["01.flac written".to_owned(), "02.flac written".to_owned()],
            Vec::<String>::new(),
            (
                "OK Computer".to_owned(),
                "Airbag".to_owned(),
                1,
                Some(RECORDING.to_owned())
            ),
            on_disk.to_vec(),
            named,
        ),
        (
            first,
            second,
            names(&library.path(0)),
            recorded,
            inode(&library.path(0)),
        ),
        "the second run looks at nothing",
    );
}

#[tokio::test]
async fn a_changed_name_makes_its_songs_due_again() {
    let library = Library::holding(&["Airbag", "Lucky"]).await;
    library.outcomes().await;
    sqlx::query("UPDATE tracks SET title = 'Lucky (Live)' WHERE id = ?1")
        .bind(library.tracks[1].id)
        .execute(library.storage.pool().write())
        .await
        .expect("the track's title changes");

    let one = library.outcomes().await;
    library
        .storage
        .albums()
        .update(
            library.album.id,
            &AlbumUpdate {
                title: Some("OK Computer OKNOTOK".to_owned()),
                ..AlbumUpdate::default()
            },
        )
        .await
        .expect("the album's title changes");
    let both = library.outcomes().await;

    assert_eq!(
        (
            vec!["01.flac right".to_owned(), "02.flac right".to_owned()],
            vec!["01.flac written".to_owned(), "02.flac written".to_owned()],
        ),
        (one, both),
        "a track's title is looked at in every song of its album, since one can name it, and a \
         title the song does not say stays as it is",
    );
}

#[tokio::test]
async fn a_song_that_names_another_takes_the_album_s_names_alone_at_every_run() {
    let library = Library::new(&["Airbag", "Lucky"]).await;
    library.song(0, "Lucky").await;

    let runs = [library.outcomes().await, library.outcomes().await];

    assert_eq!(
        (
            [
                vec!["01.flac names Lucky, written true".to_owned()],
                vec!["01.flac names Lucky, written false".to_owned()],
            ],
            ("OK Computer".to_owned(), "Lucky".to_owned(), 0, None),
        ),
        (runs, names(&library.path(0))),
    );
}

#[tokio::test]
async fn a_song_titled_without_a_latin_letter_takes_the_recording_id() {
    let library = Library::holding(&["劣等歌", "カガミ"]).await;

    library.outcomes().await;

    assert_eq!(
        (
            "OK Computer".to_owned(),
            "劣等歌".to_owned(),
            1,
            Some(RECORDING.to_owned())
        ),
        names(&library.path(0)),
    );
}

#[tokio::test]
async fn a_song_whose_title_names_a_guest_keeps_it_and_takes_every_other_name() {
    let library = Library::new(&["The Pit"]).await;
    library.song(0, "The Pit (feat. Method Man)").await;

    let first = library.outcomes().await;
    sqlx::query("UPDATE track_files SET names_mark = NULL")
        .execute(library.storage.pool().write())
        .await
        .expect("the song is due again");
    let second = library.outcomes().await;

    assert_eq!(
        (
            vec!["01.flac written".to_owned()],
            vec!["01.flac right".to_owned()],
            (
                "OK Computer".to_owned(),
                "The Pit (feat. Method Man)".to_owned(),
                1,
                Some(RECORDING.to_owned())
            ),
        ),
        (first, second, names(&library.path(0))),
    );
}

#[tokio::test]
async fn a_song_whose_title_names_another_guest_than_its_track_s_keeps_it() {
    let own = ["The Pit (feat. Method Man & Redman)", "Wu (feat. GZA)"];
    let library = Library::new(&["The Pit (feat. Method Man)", "Wu (feat. RZA)"]).await;
    for (index, title) in own.iter().enumerate() {
        library.song(index, title).await;
    }

    library.outcomes().await;

    assert_eq!(
        own.map(str::to_owned),
        [0, 1].map(|index| names(&library.path(index)).1),
    );
}

#[tokio::test]
async fn a_song_is_found_to_name_another_once_the_other_s_title_says_so() {
    let library = Library::new(&["Airbag", "Lucky"]).await;
    library.song(0, "Lucky (Live)").await;

    let before = library.outcomes().await;
    sqlx::query("UPDATE tracks SET title = 'Lucky (Live)' WHERE id = ?1")
        .bind(library.tracks[1].id)
        .execute(library.storage.pool().write())
        .await
        .expect("the other track's title changes");

    assert_eq!(
        (
            vec!["01.flac written".to_owned()],
            vec!["01.flac names Lucky (Live), written false".to_owned()],
        ),
        (before, library.outcomes().await),
    );
}

#[tokio::test]
async fn a_song_under_another_format_s_name_is_judged_by_what_it_is() {
    let library = Library::new(&["Airbag", "Lucky"]).await;
    let song = library.path(0).with_extension("mp3");
    media_files::write_tagged_flac(
        &library.path(0),
        Some(LENGTH),
        &AudioTags {
            title: Some("Lucky"),
            album: Some("Rip"),
            ..AudioTags::default()
        },
    );
    std::fs::rename(library.path(0), &song).expect("the wrong ending");
    library.record(0, &song).await;

    assert_eq!(
        vec!["01.mp3 names Lucky, written true".to_owned()],
        library.outcomes().await,
    );
}

#[tokio::test]
async fn a_song_that_cannot_take_the_names_is_looked_at_once_and_one_that_failed_again() {
    let library = Library::new(&["Opus", "Broken", "Link", "Gone", "Lucky", "Cut"]).await;
    let folder = library.path(0).parent().expect("a folder").to_path_buf();
    std::fs::create_dir_all(&folder).expect("mkdir");
    let songs = ["01.wav", "02.mp3", "03.flac", "04.flac"].map(|name| folder.join(name));
    std::fs::write(
        &songs[0],
        media_files::wav(8_000, 1, &[0.0; 80]).expect("wav"),
    )
    .expect("a song of a format cider does not write");
    let odd = [
        b"ID3\x04\0\0\0\0\0\x0bodd!\0\0\0\x01\0\0x".as_slice(),
        &media_files::mp3(LENGTH, 320, 0).expect("mp3"),
    ];
    std::fs::write(&songs[1], odd.concat()).expect("a song of an odd tag");
    std::os::unix::fs::symlink(&songs[1], &songs[2]).expect("a link");
    for (index, song) in songs.iter().enumerate() {
        library.record(index, song).await;
    }
    library.song(4, "Lucky").await;
    library.song(5, "Cut").await;
    let whole = std::fs::read(library.path(5)).expect("bytes");
    std::fs::write(library.path(5), &whole[..60]).expect("a song cut short");
    let before = [0, 1].map(|index: usize| std::fs::read(&songs[index]).expect("bytes"));

    let runs = [library.outcomes().await, library.outcomes().await];

    assert_eq!(
        (
            [
                vec![
                    "01.wav cider does not retag this format".to_owned(),
                    "02.mp3 the file's tag cannot be written: ID3v2 frames that do not end"
                        .to_owned(),
                    "03.flac no plain file".to_owned(),
                    "04.flac failed".to_owned(),
                    "05.flac written".to_owned(),
                    "06.flac the file could not be read as audio".to_owned(),
                ],
                vec!["04.flac failed".to_owned()],
            ],
            before,
        ),
        (
            runs,
            [0, 1].map(|index: usize| std::fs::read(&songs[index]).expect("bytes")),
        ),
    );
}

#[tokio::test]
async fn named_songs_say_the_same_genres_and_make_their_album_due_for_no_pick_and_no_look_in_plex()
{
    let library = Library::new(&["Airbag", "Lucky", "Lull"]).await;
    let songs = [
        (
            "01.flac",
            media_files::flac(LENGTH, 16, 44_100).expect("a FLAC stream"),
            TagType::VorbisComments,
        ),
        (
            "02.mp3",
            media_files::mp3(LENGTH, 320, 0).expect("an MP3 stream"),
            TagType::Id3v2,
        ),
        ("03.m4a", media_files::SILENT_M4A.to_vec(), TagType::Mp4Ilst),
    ]
    .map(|(name, stream, tag_type)| {
        let path = library.root.path().join("Radiohead/OK Computer").join(name);
        let tags = AudioTags {
            album: Some("Rip"),
            genre: Some("Trip Hop; Downtempo"),
            ..AudioTags::default()
        };
        media_files::write_tagged(&path, &stream, tag_type, &tags);
        path
    });
    for (index, song) in songs.iter().enumerate() {
        library.record(index, song).await;
    }
    let mut due = vec![library.genres_and_looks_due().await];
    library.pick_genres().await;
    due.push(library.genres_and_looks_due().await);
    library.look_in_plex().await;
    due.push(library.genres_and_looks_due().await);

    let outcomes = library.outcomes().await;
    due.push(library.genres_and_looks_due().await);

    let mut genres = Vec::new();
    for song in &songs {
        genres.push(parse::read_tags(song).await.expect("the tags").genres);
    }
    assert_eq!(
        (
            vec![(1, 0), (0, 1), (0, 0), (0, 0)],
            ["01.flac written", "02.mp3 written", "03.m4a written"]
                .map(str::to_owned)
                .to_vec(),
            vec![vec!["Trip Hop; Downtempo".to_owned()]; 3],
        ),
        (due, outcomes, genres),
    );
}

#[tokio::test]
async fn a_song_linked_to_a_download_leaves_the_download_its_bytes() {
    let library = Library::holding(&["Airbag"]).await;
    let downloads = TempDir::new_in(library.root.path()).expect("downloads");
    let download = downloads.path().join("01 Airbag.flac");
    std::fs::hard_link(library.path(0), &download).expect("the download");
    let bytes = std::fs::read(&download).expect("bytes");

    library.outcomes().await;

    assert_eq!(
        (true, "Rip".to_owned(), "OK Computer".to_owned()),
        (
            bytes == std::fs::read(&download).expect("bytes"),
            names(&download).0,
            names(&library.path(0)).0,
        ),
    );
}

#[tokio::test]
async fn a_run_gives_a_few_songs_a_turn_and_ends_on_a_stop_or_the_switch() {
    let titles = ["One", "Two", "Three", "Four", "Five", "Six"];
    let library = Library::holding(&titles).await;
    let folders = [library.root.path().to_path_buf()];
    let (adoptions, stopping) = (AdoptionLock::default(), AtomicBool::new(false));
    let mut run = Run::open(&library.storage, &folders, &adoptions, &stopping)
        .await
        .expect("the run opens");
    let mut told = vec![(run.done(), run.total())];

    let Step::Turn(turn) = run.next_step().await.expect("the first turn") else {
        panic!("songs are due");
    };
    told.push((run.done(), run.total()));
    drop(adoptions.turn().await);
    switch(&library.storage, false).await;
    let off = run.next_step().await.expect("the switch is read");
    switch(&library.storage, true).await;
    stopping.store(true, Ordering::Release);
    let stopped = run.next_step().await.expect("the stop is read");
    stopping.store(false, Ordering::Release);
    let (second, last) = (
        run.next_step().await.expect("the second turn"),
        run.next_step().await.expect("the end"),
    );
    told.push((run.done(), run.total()));

    assert_eq!(
        (
            vec![(0, 6), (4, 6), (6, 6)],
            4,
            "Ended(SwitchedOff) Ended(Stopped) Ended(Finished)".to_owned(),
            2,
        ),
        (
            told,
            turn.songs.len(),
            format!("{off:?} {stopped:?} {last:?}"),
            match second {
                Step::Turn(turn) => turn.songs.len(),
                Step::Ended(_) => 0,
            },
        ),
    );
}

#[tokio::test]
async fn songs_in_a_folder_that_is_not_usable_stay_and_an_album_has_a_run_of_its_own() {
    let library = Library::holding(&["Airbag", "Lucky"]).await;
    let (adoptions, stopping) = (AdoptionLock::default(), AtomicBool::new(false));
    let folders = [library.root.path().to_path_buf()];
    let shut = Run::open(&library.storage, &[], &adoptions, &stopping)
        .await
        .expect("the run opens");
    let shut = (shut.total(), shut.left_out());

    let mut run = Run::of_album(
        library.album.id,
        &library.storage,
        &folders,
        &adoptions,
        &stopping,
    )
    .await
    .expect("the album's run opens");
    let due = run.total();
    let _left = library
        .storage
        .albums()
        .delete(library.album.id)
        .await
        .expect("the album goes meanwhile");
    let ended = run.next_step().await.expect("the album is gone");

    assert_eq!(
        ((0, 2), 2, "Ended(Finished)".to_owned(), 2),
        (shut, due, format!("{ended:?}"), run.done()),
    );
}
