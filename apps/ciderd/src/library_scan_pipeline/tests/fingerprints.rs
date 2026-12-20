use super::library_copies::{
    list, music_root, no_tracklists, record, review_row, songs, tagged, write_song,
};
use super::*;

use cider_import::settle::fingerprint::{self, Program};
use cider_test_support::media_files::{self, melody};

// The real folders' files, scaled to a minute, one a line as the library
// copies' tests read them: name | track | title | artist | length in ms | bit
// rate in kbps, or flac | recording id, or -. A file's sound is a melody
// rendered beside the tree and printed there, which the stand-in child answers.

const NETSKY: &str = "\
01 - Memory Lane.mp3|1|Memory Lane|Netsky|60000|320|-
02 - Moving With You.mp3|2|Moving With You|Netsky|61400|320|-";
const NETSKY_CUT: &str = "02 - Moving With You.mp3|2|Moving With You|Netsky|52800|320|-";

const WORK: &str =
    "04 - Work.mp3|4|Work|The 2 Bears|60000|320|2f35d48d-6c1e-4b9a-8f2d-3a4b5c6d7e8f";
const WORK_COPY: &str =
    "01-04 - Work.mp3|4|Work|The 2 Bears|49000|320|2f35d48d-6c1e-4b9a-8f2d-3a4b5c6d7e8f";

const FORTUNA: &str = "04 - Fortuna.mp3|4|Fortuna|Landslide|48000|320|-";
const FORTUNA_TAKE: &str = "04 - Fortuna.flac|4|Fortuna|Landslide|40800|flac|-";

const SMASH_AND_GRAB: &str =
    "Skeewiff - Private Funktion - 01 - Smash & Grab.mp3|1|Smash & Grab|Skeewiff|50800|320|-";
const SMASH_AND_GRAB_COPY: &str =
    "01 - Smash & Grab.mp3|1|Smash & Grab|Skeewiff|50400|320|7c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e4f";
const NU_DIRECTION: &str = "01 - Nu Direction.flac|1|Nu Direction|Skeewiff|240000|flac|-";

const NETSKY_MB: &str = "4a7e9c1d-2b3f-4e5a-8c6d-7e8f9a0b1c2d";
const NETSKY_RG: &str = "587fd8ec-2e9d-4ce6-8bc5-97d0a9334883";
const TWO_BEARS_MB: &str = "5b8f0d2e-3c4a-4f6b-9d7e-8f9a0b1c2d3e";
const BE_STRONG_RG: &str = "6c9a1e3f-4d5b-4a7c-8e8f-9a0b1c2d3e4f";
const LANDSLIDE_MB: &str = "7d0b2f4a-5e6c-4b8d-9f9a-0b1c2d3e4f5a";
const DRUM_AND_BOSSA_RG: &str = "a615a122-9ff0-36b8-84f4-c997eac48f25";
const SKEEWIFF_MB: &str = "8e1c3a5b-6f7d-4c9e-8a0b-1c2d3e4f5a6b";
const PRIVATE_FUNKTION_RG: &str = "9f2d4b6c-7a8e-4d0f-9b1c-2d3e4f5a6b7c";
const NU_DIRECTIONS_RG: &str = "0a3e5c7d-8b9f-4e1a-8c2d-3e4f5a6b7c8d";

const STUB: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/fingerprint-child.sh"
);
const RATE: u32 = 11_025;
const SPAN: Duration = Duration::from_mins(15);

async fn listening_harness() -> (CiderScanPipeline, Storage, TempDir) {
    let (mut pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    pipeline.fingerprints = Some(Program::new(PathBuf::from(STUB)));
    (pipeline, storage, dir)
}

// Prints `sound` for the library file at `file`, where the stand-in child
// answers it from.
async fn sounds(dir: &TempDir, file: &Path, sound: &[f64]) {
    let relative = file
        .strip_prefix(music_root(dir))
        .expect("a file under the music root");
    let render = dir
        .path()
        .join("renders")
        .join(relative)
        .with_extension("wav");
    let print = dir.path().join("prints").join(relative);
    for path in [&render, &print] {
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir the folder");
    }
    std::fs::write(
        &render,
        media_files::wav(RATE, 1, sound).expect("a WAV file"),
    )
    .expect("write the render");
    let out = std::fs::File::create(&print).expect("create the print");
    fingerprint::answer(&render, SPAN, out)
        .await
        .expect("the render prints");
}

fn first(sound: &[f64], part: usize, whole: usize) -> &[f64] {
    &sound[..sound.len() * part / whole]
}

async fn recorded_on(storage: &Storage, track_id: i64) -> Vec<PathBuf> {
    storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("the track's files")
        .into_iter()
        .map(|file| PathBuf::from(file.path))
        .collect()
}

// Netsky 'Moving With You': the album's track holds the first 270 s of the
// 314 s copy the folder holds, which agrees with the track's length.
#[tokio::test]
async fn a_whole_copy_replaces_the_cut_off_file_its_track_holds() {
    let (pipeline, storage, dir) = listening_harness().await;
    let netsky = seed_artist(&storage, NETSKY_MB, "Netsky").await;
    let album = seed_album(&storage, netsky.id, NETSKY_RG, "Netsky").await;
    let [memory_lane, moving] = songs(NETSKY)[..] else {
        panic!("two songs");
    };
    let cut_song = songs(NETSKY_CUT)[0];
    let tags = tagged("Netsky", "Netsky");
    let unit = music_root(&dir).join("Netsky/Netsky (2010)");
    let first_track = list(&storage, &album, &memory_lane).await;
    let held_first = write_song(&unit, &memory_lane, tags, 1);
    record(&storage, first_track.id, &held_first, memory_lane.quality()).await;
    let second_track = list(&storage, &album, &moving).await;
    let cut = write_song(&music_root(&dir).join("Netsky/Netsky"), &cut_song, tags, 2);
    record(&storage, second_track.id, &cut, cut_song.quality()).await;
    let whole = write_song(&unit, &moving, tags, 3);
    let sound = melody(11, RATE, 61.4);
    sounds(&dir, &whole, &sound).await;
    sounds(&dir, &cut, first(&sound, 528, 614)).await;
    let row = review_row(&storage, &unit, &[(NETSKY_MB, NETSKY_RG)]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (ReviewStatus::Adopted, false, vec![whole.clone()]),
        (
            review_state_of(&storage, row).await,
            cut.exists(),
            recorded_on(&storage, second_track.id).await,
        ),
        "the whole copy takes its track where it lies and the cut it holds is deleted",
    );
}

// The 2 Bears 'Work': the folder's copy is the first 252 s of the 263 s
// file the track holds, both of the track's recording.
#[tokio::test]
async fn a_copy_inside_the_file_its_track_holds_is_deleted() {
    let (pipeline, storage, dir) = listening_harness().await;
    let bears = seed_artist(&storage, TWO_BEARS_MB, "The 2 Bears").await;
    let album = seed_album(&storage, bears.id, BE_STRONG_RG, "Be Strong").await;
    let (work, copy_song) = (songs(WORK)[0], songs(WORK_COPY)[0]);
    let tags = tagged("Be Strong", "The 2 Bears");
    let track = list(&storage, &album, &work).await;
    let held = write_song(
        &music_root(&dir).join("The 2 Bears/Be Strong"),
        &work,
        tags,
        1,
    );
    record(&storage, track.id, &held, work.quality()).await;
    let unit = music_root(&dir).join("The 2 Bears/Be Strong (2012)");
    let copy = write_song(&unit, &copy_song, tags, 2);
    let sound = melody(12, RATE, 60.0);
    sounds(&dir, &held, &sound).await;
    sounds(&dir, &copy, first(&sound, 490, 600)).await;
    let row = review_row(&storage, &unit, &[(TWO_BEARS_MB, BE_STRONG_RG)]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (ReviewStatus::Adopted, false, vec![held.clone()]),
        (
            review_state_of(&storage, row).await,
            copy.exists(),
            recorded_on(&storage, track.id).await,
        ),
        "the copy the held file holds is deleted and the held file kept",
    );
}

// Landslide 'Fortuna': the folder's FLAC is another take of the track the
// held MP3 holds, 7 s shorter.
#[tokio::test]
async fn another_take_of_a_held_track_keeps_both_files() {
    let (pipeline, storage, dir) = listening_harness().await;
    let landslide = seed_artist(&storage, LANDSLIDE_MB, "Landslide").await;
    let album = seed_album(&storage, landslide.id, DRUM_AND_BOSSA_RG, "Drum and Bossa").await;
    let (held_song, take_song) = (songs(FORTUNA)[0], songs(FORTUNA_TAKE)[0]);
    let tags = tagged("Drum and Bossa", "Landslide");
    let track = list(&storage, &album, &take_song).await;
    let held = write_song(
        &music_root(&dir).join("Landslide/Drum and Bossa"),
        &held_song,
        tags,
        1,
    );
    record(&storage, track.id, &held, held_song.quality()).await;
    let unit = music_root(&dir).join("Landslide/Drum and Bossa (2000)");
    let take = write_song(&unit, &take_song, tags, 2);
    sounds(&dir, &held, &melody(21, RATE, 48.0)).await;
    sounds(&dir, &take, &melody(22, RATE, 40.8)).await;
    let row = review_row(&storage, &unit, &[(LANDSLIDE_MB, DRUM_AND_BOSSA_RG)]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (ReviewStatus::Pending, true, true, vec![held.clone()]),
        (
            review_state_of(&storage, row).await,
            held.exists(),
            take.exists(),
            recorded_on(&storage, track.id).await,
        ),
        "a take that prints apart from the held file is other content: both stay",
    );
}

// Skeewiff 'Smash & Grab': the folder's one file names no recording the
// library holds; the artist's 'Private Funktion' holds the same audio under
// the same title.
#[tokio::test]
async fn a_folder_whose_file_sounds_like_its_artists_track_of_its_title_dissolves() {
    let (pipeline, storage, dir) = listening_harness().await;
    let skeewiff = seed_artist(&storage, SKEEWIFF_MB, "Skeewiff").await;
    let funktion = seed_album(
        &storage,
        skeewiff.id,
        PRIVATE_FUNKTION_RG,
        "Private Funktion",
    )
    .await;
    let directions = seed_album(&storage, skeewiff.id, NU_DIRECTIONS_RG, "Nu-Directions").await;
    let (held_song, copy_song) = (songs(SMASH_AND_GRAB)[0], songs(SMASH_AND_GRAB_COPY)[0]);
    let direction = songs(NU_DIRECTION)[0];
    let track = list(&storage, &funktion, &held_song).await;
    let held = write_song(
        &music_root(&dir).join("Skeewiff/Private Funktion (2006)"),
        &held_song,
        tagged("Private Funktion", "Skeewiff"),
        1,
    );
    record(&storage, track.id, &held, held_song.quality()).await;
    let other = list(&storage, &directions, &direction).await;
    let held_direction = write_song(
        &music_root(&dir).join("Skeewiff/Nu-Directions (2005)"),
        &direction,
        tagged("Nu-Directions", "Skeewiff"),
        2,
    );
    record(&storage, other.id, &held_direction, direction.quality()).await;
    let unit = music_root(&dir).join("Skeewiff/Nu-Directions");
    let copy = write_song(&unit, &copy_song, tagged("Nu-Directions", "Skeewiff"), 3);
    let sound = melody(9, RATE, 50.8);
    sounds(&dir, &held, &sound).await;
    sounds(&dir, &copy, first(&sound, 504, 508)).await;
    let row = review_row(&storage, &unit, &[(SKEEWIFF_MB, NU_DIRECTIONS_RG)]).await;

    rejudge(pipeline).await;

    assert_eq!(
        (
            ReviewStatus::Skipped,
            false,
            vec![held.with_file_name("01 - Smash & Grab.mp3")]
        ),
        (
            review_state_of(&storage, row).await,
            copy.exists(),
            recorded_on(&storage, track.id).await,
        ),
        "the copy is deleted as a copy of the artist's held track of its title, which takes \
         the scheme's name, and the row settles",
    );
}
