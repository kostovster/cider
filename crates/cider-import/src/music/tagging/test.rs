use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use cider_core::Album;
use cider_storage::LibrarySettingsUpdate;
use cider_test_support::media_files::{self, AudioTags};
use lofty::tag::TagType;

use crate::AdoptionLock;
use crate::audio_fixtures;
use crate::error::ImportError;
use crate::fs::cut;
use crate::music::parse;
use crate::music::payload;
use crate::music::tidy::test::shelf::Shelf;

use super::{
    BYTES_A_TURN, DueSong, Ended, NamesMark, Outcome, Run, SONGS_A_TURN, Step, first_songs,
};

const SONGS: [&str; 2] = ["Caribou/Swim/01.flac", "Caribou/Disc 2/02.flac"];

#[tokio::test]
async fn a_run_killed_between_any_two_steps_is_finished_by_the_next() {
    let mut steps = 0;
    loop {
        let (shelf, album) = swim().await;
        let ended = cut::after(steps, run(&shelf)).await;
        let marked = marks_and_names(&shelf, &album).await;
        let finished = run(&shelf).await.expect("the next run");

        assert!(
            marked.iter().all(|(marked, named)| !marked || *named),
            "after {steps} steps a song is marked that does not carry its names: {marked:?}",
        );
        assert_whole(&shelf, &album, finished, steps).await;
        if ended.is_some() {
            break;
        }
        steps += 1;
    }
    assert!(5 < steps, "the run takes more than {steps} steps");
}

#[tokio::test]
async fn a_step_the_disk_refuses_leaves_its_song_to_the_next_run() {
    for steps in 0..steps_of_a_run().await {
        let (shelf, album) = swim().await;
        let refused = cut::failing(steps, run(&shelf)).await;
        let finished = run(&shelf).await.expect("the next run");

        assert_eq!(Ended::Finished, refused.expect("one song's failure"));
        assert_whole(&shelf, &album, finished, steps).await;
    }
}

#[tokio::test]
async fn a_disk_without_space_ends_the_run_with_what_was_written_recorded() {
    for steps in 0..steps_of_a_run().await {
        let (shelf, album) = swim().await;
        let ended = cut::full(steps, run(&shelf)).await.expect("the run ends");
        let marked = marks_and_names(&shelf, &album).await;
        let finished = run(&shelf).await.expect("the next run");

        assert_eq!(Ended::DiskFull, ended, "after {steps} steps");
        assert!(
            marked.iter().all(|(marked, named)| !marked || *named),
            "after {steps} steps a song is marked that does not carry its names: {marked:?}",
        );
        assert_whole(&shelf, &album, finished, steps).await;
    }
}

#[tokio::test]
async fn a_song_put_in_place_of_the_one_read_keeps_what_it_says() {
    let of_the_song = {
        let shelf = songs_of_one_album().await;
        let folder = shelf.path("Caribou/Swim");
        let steps = cut::trace_of(run(&shelf)).await;
        steps
            .iter()
            .position(|step| *step == folder)
            .expect("the folder is synced")
    };
    for steps in 0..of_the_song {
        for gone in [false, true] {
            let shelf = songs_of_one_album().await;
            let (path, other) = (shelf.path("Caribou/Swim/01.flac"), shelf.path("other.flac"));
            write_titled_flac(&other, "Kaili");
            let onto = path.clone();
            let ended = cut::meanwhile(
                steps,
                move || {
                    if gone {
                        std::fs::remove_file(&onto).expect("the song goes");
                    } else {
                        std::fs::rename(&other, &onto).expect("another song");
                    }
                },
                run(&shelf),
            )
            .await;

            let marks = shelf
                .storage
                .track_files()
                .names_marks(1)
                .await
                .expect("the marks");
            let title = parse::read_tags(&path).await.expect("the tags").title;
            assert_eq!(
                (true, 0, (!gone).then(|| "Kaili".to_owned())),
                (ended.is_ok(), marks.len(), title),
                "after {steps} steps, gone: {gone}",
            );
        }
    }
}

#[tokio::test]
async fn songs_whose_folder_does_not_reach_the_disk_are_written_and_looked_at_again() {
    let shelf = songs_of_one_album().await;
    let folder = shelf.path("Caribou/Swim");
    let sync = cut::trace_of(run(&songs_of_one_album().await))
        .await
        .iter()
        .position(|step| step.ends_with("Caribou/Swim"))
        .expect("the folder is synced");

    let first = cut::failing(sync, outcomes(&shelf)).await;
    let second = outcomes(&shelf).await;

    assert!(folder.is_dir());
    assert_eq!(
        (vec!["written"], vec!["right"], Vec::<&str>::new()),
        (first, second, outcomes(&shelf).await),
    );
}

#[test]
fn a_turn_takes_a_few_songs_and_a_big_one_alone() {
    let turn = |sizes: &[u64]| {
        let songs: Vec<DueSong> = sizes.iter().map(|size| due(*size)).collect();
        first_songs(&songs).len()
    };

    assert_eq!(
        [0, SONGS_A_TURN, 2, 1, 1],
        [
            turn(&[]),
            turn(&[1; 9]),
            turn(&[BYTES_A_TURN - 1, 1, 1]),
            turn(&[BYTES_A_TURN + 1, 1]),
            turn(&[1, BYTES_A_TURN]),
        ],
    );
}

async fn swim() -> (Shelf, Album) {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    for (number, below) in (1..).zip(SONGS) {
        audio_fixtures::write_flac_blocking(&shelf.path(below), "Rip");
        let track = shelf.track(&album, 1, number, "Odessa").await;
        shelf.record(track, below).await;
    }
    switch_on(&shelf).await;
    (shelf, album)
}

async fn switch_on(shelf: &Shelf) {
    shelf
        .storage
        .library_settings()
        .put(
            &LibrarySettingsUpdate {
                tidy_music_folders: false,
                tag_music_files: true,
            },
            5,
        )
        .await
        .expect("the switch");
}

// An album of "Odessa" and "Kaili" that holds the first, which says "odessa".
async fn songs_of_one_album() -> Shelf {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    write_titled_flac(&shelf.path("Caribou/Swim/01.flac"), "odessa");
    let track = shelf.track(&album, 1, 1, "Odessa").await;
    shelf.track(&album, 1, 2, "Kaili").await;
    shelf.record(track, "Caribou/Swim/01.flac").await;
    switch_on(&shelf).await;
    shelf
}

fn write_titled_flac(path: &Path, title: &str) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    media_files::write_tagged(
        path,
        &audio_fixtures::flac_stream(),
        TagType::VorbisComments,
        &AudioTags {
            title: Some(title),
            album: Some("Rip"),
            ..AudioTags::default()
        },
    );
}

async fn outcomes(shelf: &Shelf) -> Vec<&'static str> {
    let folders = [shelf.root.clone()];
    let (adoptions, stopping) = (AdoptionLock::default(), AtomicBool::new(false));
    let mut run = Run::open(&shelf.storage, &folders, &adoptions, &stopping)
        .await
        .expect("the run opens");
    let mut outcomes = Vec::new();
    while let Step::Turn(turn) = run.next_step().await.expect("a turn") {
        outcomes.extend(turn.songs.iter().map(|song| match song.outcome {
            Outcome::Written { .. } => "written",
            Outcome::AlreadyRight => "right",
            _ => "other",
        }));
    }
    outcomes
}

async fn run(shelf: &Shelf) -> Result<Ended, ImportError> {
    let folders = [shelf.root.clone()];
    let (adoptions, stopping) = (AdoptionLock::default(), AtomicBool::new(false));
    let mut run = Run::open(&shelf.storage, &folders, &adoptions, &stopping).await?;
    loop {
        if let Step::Ended(ended) = run.next_step().await? {
            return Ok(ended);
        }
    }
}

async fn steps_of_a_run() -> usize {
    let (shelf, _album) = swim().await;
    cut::steps_of(run(&shelf)).await
}

// Whether each song is marked, and whether it carries the album's name.
async fn marks_and_names(shelf: &Shelf, album: &Album) -> Vec<(bool, bool)> {
    let files = shelf.storage.track_files();
    let marks = files.names_marks(album.id).await.expect("the marks");
    let mut songs = Vec::new();
    for file in files.by_album(album.id).await.expect("the rows") {
        let tags = parse::read_tags(&PathBuf::from(&file.path))
            .await
            .expect("the tags");
        songs.push((
            marks.contains_key(&file.id),
            tags.album_title.as_deref() == Some("Swim"),
        ));
    }
    songs
}

async fn assert_whole(shelf: &Shelf, album: &Album, ended: Ended, steps: usize) {
    let original = shelf.path("original.flac");
    audio_fixtures::write_flac_blocking(&original, "Rip");
    let mut sounds = Vec::new();
    for below in SONGS {
        sounds.push(
            payload::same_payload(&shelf.path(below), &original)
                .await
                .expect("the sound"),
        );
    }
    assert_eq!(
        (
            Ended::Finished,
            vec![(true, true), (true, true)],
            vec![true, true]
        ),
        (ended, marks_and_names(shelf, album).await, sounds),
        "the run after one cut off at step {steps} ends as a whole one does",
    );
}

fn due(size_bytes: u64) -> DueSong {
    let track = cider_core::Track {
        id: 1,
        album_id: 1,
        mb_id: None,
        disc_number: 1,
        track_number: 1,
        title: "Odessa".to_owned(),
        duration_ms: None,
    };
    DueSong {
        file: cider_core::TrackFile {
            id: 1,
            track_id: 1,
            path: "/music/01.flac".to_owned(),
            size_bytes,
            quality: None,
            parsed: None,
            imported_at: cider_storage::test_util::at(1),
            grab_id: None,
        },
        track,
        mark: NamesMark::new([0; 32]),
    }
}
