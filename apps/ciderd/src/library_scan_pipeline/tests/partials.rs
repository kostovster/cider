use super::*;

use cider_core::QualityTier;
use cider_storage::{ActivitySubject, NewTrack, NewTrackFile};
use cider_test_support::activity_events::activity_events;

// The real folder: OXP, Onra & Pomrad's 'Swing Convention' held whole in its
// album folder, and a second folder beside it holding twelve 'NN - Title.m4a'
// downloads cut off before their moov atom (one of 413 KB) and fourteen
// readable copies of the held files, twelve named 'NN - Title(1).m4a'.
const POMRAD_MB: &str = "6f0f1d6e-3a52-4c8e-9a51-2f3b1d7c9e01";
const SWING_CONVENTION_RG: &str = "773c8827-1904-4f3e-afae-34a650b748a6";
const HELD_FOLDER: &str = "OXP/Swing Convention (2020)";
const REVIEW_FOLDER: &str = "Onra/OXP, Onra & Pomrad - Swing Convention (2020)";
const TITLES: [&str; 14] = [
    "Intro",
    "Swish",
    "California",
    "Want You To Love Me",
    "Low Down",
    "Let Go",
    "Messin' Around",
    "Ruff Ryder Ryde",
    "That Something",
    "Century",
    "In The 90's",
    "Making Love",
    "Goodbye",
    "Game Over",
];
const LENGTH_MS: u32 = 1_000;
const MAKING_LOVE_PARTIAL_BYTES: usize = 413_542;

fn atom(kind: &[u8], body: &[u8]) -> Vec<u8> {
    let mut atom = u32::try_from(body.len() + 8)
        .expect("an atom size")
        .to_be_bytes()
        .to_vec();
    atom.extend_from_slice(kind);
    atom.extend_from_slice(body);
    atom
}

fn ftyp() -> Vec<u8> {
    atom(b"ftyp", b"M4A \0\0\0\0M4A isom")
}

// After cider-import's MP4 fixture: one sound track of `length_ms` and an
// empty ilst to tag, its `mdat` filled with `content` at 512 kbps, which
// tiers the file as ALAC.
fn m4a(length_ms: u32, content: u8) -> Vec<u8> {
    let mdhd = atom(
        b"mdhd",
        &[
            [0_u8; 12].as_slice(),
            &1_000_u32.to_be_bytes(),
            &length_ms.to_be_bytes(),
            &[0x55, 0xC4, 0, 0],
        ]
        .concat(),
    );
    let hdlr = atom(
        b"hdlr",
        &[[0_u8; 8].as_slice(), b"soun", &[0_u8; 13]].concat(),
    );
    let stbl = atom(b"stbl", &atom(b"stsd", &[0_u8; 8]));
    let mdia = atom(b"mdia", &[mdhd, hdlr, atom(b"minf", &stbl)].concat());
    let meta_hdlr = atom(
        b"hdlr",
        &[[0_u8; 8].as_slice(), b"mdir", b"appl", &[0_u8; 9]].concat(),
    );
    let meta = [[0_u8; 4].as_slice(), &meta_hdlr, &atom(b"ilst", &[])].concat();
    let moov = atom(
        b"moov",
        &[atom(b"trak", &mdia), atom(b"udta", &atom(b"meta", &meta))].concat(),
    );
    let samples = vec![content; usize::try_from(length_ms).expect("a length") * 64];
    [ftyp(), moov, atom(b"mdat", &samples)].concat()
}

// A download cut off before its moov atom: no stream properties read.
fn partial_m4a(bytes: usize, content: u8) -> Vec<u8> {
    let head = ftyp();
    let body = vec![content; bytes - head.len() - 8];
    [head, atom(b"mdat", &body)].concat()
}

fn write_m4a(folder: &Path, name: &str, number: u32, length_ms: u32, content: u8) -> PathBuf {
    fs::create_dir_all(folder).expect("mkdir the folder");
    let path = folder.join(name);
    fs::write(&path, m4a(length_ms, content)).expect("write the stream");
    let mut tag = Tag::new(TagType::Mp4Ilst);
    tag.set_track(number);
    tag.set_title(TITLES[usize::try_from(number).expect("a number") - 1].to_owned());
    tag.set_artist("Pomrad".to_owned());
    tag.set_album("Swing Convention".to_owned());
    tag.insert_text(ItemKey::AlbumArtist, "Pomrad".to_owned());
    tag.save_to_path(&path, WriteOptions::default())
        .expect("save the tags");
    path
}

fn write_partial(folder: &Path, name: &str, bytes: usize) -> PathBuf {
    fs::create_dir_all(folder).expect("mkdir the folder");
    let path = folder.join(name);
    fs::write(&path, partial_m4a(bytes, 0xA5)).expect("write the partial download");
    path
}

fn numbered(number: u32, suffix: &str) -> String {
    format!(
        "{number:02} - {}{suffix}.m4a",
        TITLES[usize::try_from(number).expect("a number") - 1]
    )
}

struct Held {
    album: Album,
    files: Vec<PathBuf>,
}

impl Held {
    fn every_file_stands(&self) -> bool {
        self.files.iter().all(|path| path.is_file())
    }

    async fn recorded(&self, storage: &Storage) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for track in storage
            .tracks()
            .by_album(self.album.id)
            .await
            .expect("the album's tracks")
        {
            for file in storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("the track's files")
            {
                paths.push(PathBuf::from(file.path));
            }
        }
        paths
    }

    async fn settle_reasons(&self, storage: &Storage) -> Vec<String> {
        activity_events(storage, ActivitySubject::Album(self.album.id))
            .await
            .into_iter()
            .filter(|event| event.kind == "copy_settled")
            .map(|event| event.reason)
            .collect()
    }
}

// The album held whole, each file's `mdat` filled with its track number; with
// `recordings`, each track carries a recording id its copies can name.
async fn hold_swing_convention(storage: &Storage, root: &Path, recordings: bool) -> Held {
    let pomrad = seed_artist(storage, POMRAD_MB, "Pomrad").await;
    let album = seed_album(storage, pomrad.id, SWING_CONVENTION_RG, "Swing Convention").await;
    let folder = root.join(HELD_FOLDER);
    let mut files = Vec::with_capacity(TITLES.len());
    for (number, title) in (1_u8..).zip(TITLES) {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: recordings.then(|| mbid(&recording_of(number))),
                disc_number: 1,
                track_number: u16::from(number),
                title: title.to_owned(),
                duration_ms: Some(i64::from(LENGTH_MS)),
            })
            .await
            .expect("store the track");
        let path = write_m4a(
            &folder,
            &numbered(u32::from(number), ""),
            u32::from(number),
            LENGTH_MS,
            number,
        );
        if recordings {
            tag_recording(&path, number);
        }
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: path.display().to_string(),
                size_bytes: fs::metadata(&path).map_or(0, |meta| meta.len()),
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: Timestamp::now(),
                grab_id: None,
            })
            .await
            .expect("record the held file");
        files.push(path);
    }
    Held { album, files }
}

fn recording_of(number: u8) -> String {
    format!("5d1c2b3a-4e5f-4a6b-8c7d-9e0f1a2b3c{number:02}")
}

fn tag_recording(path: &Path, number: u8) {
    use lofty::file::TaggedFileExt as _;

    let mut tagged = lofty::read_from_path(path).expect("the copy reads");
    let tag = tagged.primary_tag_mut().expect("the copy's tag");
    tag.insert_text(ItemKey::MusicBrainzRecordingId, recording_of(number));
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the recording id");
}

// The review folder as the real one: twelve '(1)' copies and two bare ones of
// the held files, each with its held file's audio, beside twelve partials.
fn stage_review_folder(root: &Path, recordings: bool) -> ReviewFolder {
    let folder = root.join(REVIEW_FOLDER);
    let mut copies = Vec::with_capacity(TITLES.len());
    let mut partials = Vec::with_capacity(12);
    for number in 1_u8..=14 {
        let suffix = if number <= 12 { "(1)" } else { "" };
        let copy = write_m4a(
            &folder,
            &numbered(u32::from(number), suffix),
            u32::from(number),
            LENGTH_MS,
            number,
        );
        if recordings {
            tag_recording(&copy, number);
        }
        copies.push(copy);
        if number <= 12 {
            let bytes = if number == 12 {
                MAKING_LOVE_PARTIAL_BYTES
            } else {
                8_192
            };
            partials.push(write_partial(
                &folder,
                &numbered(u32::from(number), ""),
                bytes,
            ));
        }
    }
    ReviewFolder {
        folder,
        copies,
        partials,
    }
}

struct ReviewFolder {
    folder: PathBuf,
    copies: Vec<PathBuf>,
    partials: Vec<PathBuf>,
}

async fn review_row(storage: &Storage, folder: &Path, candidates: &[&str]) -> ScanReviewItem {
    let candidates: Vec<serde_json::Value> = candidates
        .iter()
        .map(|release_group| {
            serde_json::json!({
                "id": format!("mbid:{POMRAD_MB}:{release_group}"),
                "title": "Swing Convention",
                "score": 0.8,
            })
        })
        .collect();
    let row = super::review_row(
        storage,
        ReviewMedia::Music,
        folder.to_string_lossy(),
        serde_json::Value::from(candidates).to_string(),
        1_000,
    )
    .await;
    cider_storage::test_util::forget_scan_judgements(storage).await;
    row
}

fn standing(paths: &[PathBuf]) -> usize {
    paths.iter().filter(|path| path.exists()).count()
}

fn no_tracklists() -> Box<FakeMusicMetadataProvider> {
    Box::new(FakeMusicMetadataProvider::new())
}

#[tokio::test]
async fn partial_downloads_go_once_their_copies_settle_and_the_folder_goes_with_them() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let root = dir.path().join("music");
    let held = hold_swing_convention(&storage, &root, false).await;
    let ReviewFolder {
        folder,
        copies,
        partials,
    } = stage_review_folder(&root, false);
    let row = review_row(&storage, &folder, &[SWING_CONVENTION_RG]).await;

    let tally = rejudge(pipeline).await;

    let mut expected_reasons = vec!["removed_copy".to_owned(); 14];
    expected_reasons.extend(vec!["removed_partial".to_owned(); 12]);
    assert_eq!(
        (
            1,
            ReviewStatus::Adopted,
            (0, 0, false),
            (true, held.files.clone()),
            expected_reasons,
        ),
        (
            tally.adopted,
            review_state_of(&storage, row.id).await,
            (standing(&copies), standing(&partials), folder.exists()),
            (held.every_file_stands(), held.recorded(&storage).await),
            held.settle_reasons(&storage).await,
        ),
        "the 14 readable files prove the album as copies of its held files and are deleted; \
         then each unreadable partial download goes, its '(1)' twin having taken its track, \
         and the emptied folder goes",
    );
}

#[tokio::test]
async fn an_operators_adopt_keeps_a_partial_whose_twin_took_no_track_and_never_touches_a_readable_file()
 {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let root = dir.path().join("music");
    let held = hold_swing_convention(&storage, &root, false).await;
    let folder = root.join(REVIEW_FOLDER);
    // A copy of the held 'Goodbye', and beside it a readable file named as
    // its copy holding other audio.
    let goodbye = write_m4a(&folder, &numbered(13, ""), 13, LENGTH_MS, 13);
    let other_goodbye = write_m4a(&folder, &numbered(13, "(1)"), 13, 6 * LENGTH_MS, 0x31);
    // A twin of other audio, which its track keeps out, and its partial.
    let other_low_down = write_m4a(&folder, &numbered(5, "(1)"), 5, 6 * LENGTH_MS, 0x32);
    let low_down_partial = write_partial(&folder, &numbered(5, ""), 8_192);
    // A partial no readable file of the folder is named after.
    let lone_partial = write_partial(&folder, "07 - Messin' Around (Live).m4a", 8_192);
    let row = review_row(&storage, &folder, &[SWING_CONVENTION_RG]).await;

    let adopted = pipeline
        .adopt(
            &row,
            &candidate_ref(&format!("mbid:{POMRAD_MB}:{SWING_CONVENTION_RG}")),
            Timestamp::now(),
        )
        .await;

    assert_eq!(
        (
            true,
            (false, true, true),
            (true, true),
            (true, held.files.clone()),
            vec!["removed_copy".to_owned()],
        ),
        (
            adopted.is_ok(),
            (
                goodbye.exists(),
                other_goodbye.exists(),
                other_low_down.exists()
            ),
            (low_down_partial.exists(), lone_partial.exists()),
            (held.every_file_stands(), held.recorded(&storage).await),
            held.settle_reasons(&storage).await,
        ),
        "the Adopt deletes the copy of 'Goodbye'; the readable file named as its copy, the \
         twin its track keeps out, that twin's partial and the partial no file is named after \
         all stay",
    );
}

#[tokio::test]
async fn a_folder_no_candidate_proves_dissolves_with_its_partials() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let root = dir.path().join("music");
    let held = hold_swing_convention(&storage, &root, true).await;
    let ReviewFolder {
        folder,
        copies,
        partials,
    } = stage_review_folder(&root, true);
    let row = review_row(&storage, &folder, &[]).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            1,
            ReviewStatus::Skipped,
            (0, 0, false),
            (true, held.files.clone()),
        ),
        (
            tally.settled,
            review_state_of(&storage, row.id).await,
            (standing(&copies), standing(&partials), folder.exists()),
            (held.every_file_stands(), held.recorded(&storage).await),
        ),
        "every readable file names a held recording and carries its audio, so the folder \
         dissolves: the copies go, then the partials beside the twins that settled, then the \
         folder",
    );
}

#[tokio::test]
async fn a_folder_holding_only_unreadable_audio_settles_and_keeps_its_files() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let root = dir.path().join("music");
    let held = hold_swing_convention(&storage, &root, false).await;
    let only_partials = root.join("Onra/Swing Convention (partials)");
    let partials: Vec<PathBuf> = (1_u32..=3)
        .map(|number| write_partial(&only_partials, &numbered(number, ""), 8_192))
        .collect();
    let beside_held = root.join(HELD_FOLDER);
    let held_partial = write_partial(&beside_held, &numbered(1, "(1)"), 8_192);
    let rows = [
        review_row(&storage, &only_partials, &[SWING_CONVENTION_RG]).await,
        review_row(&storage, &beside_held, &[SWING_CONVENTION_RG]).await,
    ];

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            2,
            (ReviewStatus::Skipped, ReviewStatus::Skipped),
            (3, true),
            held.files.clone(),
        ),
        (
            tally.settled,
            (
                review_state_of(&storage, rows[0].id).await,
                review_state_of(&storage, rows[1].id).await,
            ),
            (standing(&partials), held_partial.exists()),
            held.recorded(&storage).await,
        ),
        "a folder whose audio all fails to read holds no file to place, and one whose every \
         readable file the library records is recorded whole: both rows settle and nothing is \
         deleted",
    );
}

#[tokio::test]
async fn an_adopt_drops_a_partial_whose_readable_twin_the_album_records_already() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let root = dir.path().join("music");
    let held = hold_swing_convention(&storage, &root, false).await;
    let held_folder = root.join(HELD_FOLDER);
    let partial = write_partial(&held_folder, &numbered(1, "(1)"), 8_192);
    let row = review_row(&storage, &held_folder, &[SWING_CONVENTION_RG]).await;

    let adopted = pipeline
        .adopt(
            &row,
            &candidate_ref(&format!("mbid:{POMRAD_MB}:{SWING_CONVENTION_RG}")),
            Timestamp::now(),
        )
        .await;

    assert_eq!(
        (
            true,
            false,
            (true, held.files.clone()),
            vec!["removed_partial".to_owned()],
        ),
        (
            adopted.is_ok(),
            partial.exists(),
            (held.every_file_stands(), held.recorded(&storage).await),
            held.settle_reasons(&storage).await,
        ),
        "the album records the readable '01 - Intro.m4a', so its '(1)' partial goes and every \
         recorded file stays",
    );
}

#[tokio::test]
async fn an_adopt_keeps_a_partial_whose_only_twin_is_a_recorded_unreadable_file() {
    let (pipeline, storage, dir) = music_harness_with(no_tracklists()).await;
    let root = dir.path().join("music");
    let _held = hold_swing_convention(&storage, &root, false).await;
    let held_folder = root.join(HELD_FOLDER);
    // Track 1's recorded file is itself a download cut off before its moov
    // atom (a file lofty cannot read is recorded with a NULL tier), and a
    // second unreadable copy lies beside it under a copy suffix.
    let recorded_partial = write_partial(&held_folder, &numbered(1, ""), 8_192);
    let second_partial = write_partial(&held_folder, &numbered(1, "(1)"), 8_192);
    let row = review_row(&storage, &held_folder, &[SWING_CONVENTION_RG]).await;

    let adopted = pipeline
        .adopt(
            &row,
            &candidate_ref(&format!("mbid:{POMRAD_MB}:{SWING_CONVENTION_RG}")),
            Timestamp::now(),
        )
        .await;

    assert_eq!(
        (true, true, true),
        (
            adopted.is_ok(),
            recorded_partial.exists(),
            second_partial.exists()
        ),
        "no readable file named as its twin took track 1, so the unreadable '(1)' copy stays: \
         {adopted:?}",
    );
}
