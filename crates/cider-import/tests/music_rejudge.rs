#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use cider_core::{
    GrabStatus, GrabTargetKind, MbId, MediaType, QualityTier, ReleaseType, Track, TrackFile,
    TrackHistoryKind, TrackMetadata,
};
use cider_import::AdoptionLock;
use cider_import::music::rejudge::{self, Plan, RejudgeSources, RejudgeSummary};
use cider_import::music::{
    AlbumMatchHint, Listings, MusicImportOutcome, MusicImportPipeline, unrecorded,
};
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_storage::{
    AlbumEvent, CopySettled, GrabTarget, NewGrab, NewGrabTrack, NewTrackFile, NewTrackHistory,
    Refile, RejudgedSet, Storage,
};
use cider_test_support::fake_music_metadata::MusicCall;
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{FakeDownloadClient, FakeFailure, FakeMusicMetadataProvider};
use lofty::tag::TagType;
use tempfile::TempDir;

use self::common::music::{
    self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, SeededAlbum, TrackSpec,
};

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST: &str = "Adam F";
const ARTIST_MB: &str = "1a2b3c4d-1111-4a1b-9c2d-3e4f5a6b7c8d";
const RG_ONE: &str = "162b4267-fe79-4c02-8cc7-59fd75e0f159";
const RG_FOUR: &str = "7ec0c371-f797-403d-a698-8a80ba94b1cb";
const RG_FIVE: &str = "967a9b56-51b6-4ff9-95e2-e61b08aba0bc";
const RG_OWN: &str = "3411f535-e705-32f8-9f63-82aa188f9e4a";
const RECORDING: &str = "8694a098-40b0-4706-92c8-0f9eefedea3b";
const OTHER_RECORDING: &str = "a4cc41eb-ce6b-40a1-8b15-36ae30a0975c";
const BEFORE_THE_RULE: Option<i64> = Some(11);

struct Library {
    _dir: TempDir,
    root: PathBuf,
    artist_id: i64,
}

impl Library {
    fn folder(&self, album: &str) -> PathBuf {
        self.root.join(ARTIST).join(album)
    }
}

// A file's audio: its length and bytes no other content shares, its bit depth.
#[derive(Clone, Copy)]
struct Audio {
    length_ms: u64,
    content: u8,
    bits: u8,
}

const fn audio(length_ms: u64, content: u8) -> Audio {
    Audio {
        length_ms,
        content,
        bits: 16,
    }
}

#[derive(Clone, Copy, Default)]
struct Tags<'tags> {
    number: Option<u32>,
    title: Option<&'tags str>,
    recording: Option<&'tags str>,
    release_group: Option<&'tags str>,
}

const fn titled(number: u32, title: &str) -> Tags<'_> {
    Tags {
        number: Some(number),
        title: Some(title),
        recording: None,
        release_group: None,
    }
}

async fn library(storage: &Storage) -> Library {
    let dir = TempDir::new().expect("library");
    let root = dir.path().join("music");
    std::fs::create_dir_all(&root).expect("mkdir the root");
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root: &root,
            profile: Profile::Own(quality_profile(
                "Lossless",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            )),
            metadata: MetadataProfile::Default,
            name: ARTIST,
            sort_name: ARTIST,
            mb_id: Some(ARTIST_MB),
        },
    )
    .await;
    Library {
        _dir: dir,
        root,
        artist_id,
    }
}

async fn album(
    storage: &Storage,
    library: &Library,
    title: &str,
    release_group: Option<&str>,
    tracks: &[(&str, i64, Option<&str>)],
) -> SeededAlbum {
    let specs: Vec<TrackSpec<'_>> = (1..)
        .zip(tracks)
        .map(|(number, &(title, length_ms, recording))| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms: Some(length_ms),
            recording,
        })
        .collect();
    music::seed_album(
        storage,
        library.artist_id,
        &AlbumSpec {
            title,
            mb_id: release_group,
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            tracks: &specs,
        },
    )
    .await
}

async fn grab(storage: &Storage, album_id: i64, matcher_version: Option<i64>) -> i64 {
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            status: GrabStatus::Imported,
            ..cider_storage::test_util::new_grab("release", "Release", 1_000)
        })
        .await
        .expect("grab");
    sqlx::query("UPDATE grab_history SET matcher_version = ?1 WHERE id = ?2")
        .bind(matcher_version)
        .bind(grab.id)
        .execute(storage.pool().write())
        .await
        .expect("the grab's matcher version is set");
    grab.id
}

fn write(path: &Path, audio: Audio, tags: Tags<'_>) {
    let rate = if audio.bits == 16 { 44_100 } else { 48_000 };
    let header = media_files::flac(Duration::from_millis(audio.length_ms), audio.bits, rate)
        .expect("a FLAC stream");
    media_files::write_tagged(
        path,
        &[header, vec![audio.content; 4_096]].concat(),
        TagType::VorbisComments,
        &AudioTags {
            disc: None,
            track: tags.number,
            title: tags.title,
            artist: Some(ARTIST),
            album: None,
            album_artist: Some(ARTIST),
            genre: None,
            release: None,
            release_group: tags.release_group,
            recording: tags.recording,
        },
    );
}

// Writes the file at its track's scheme name in its album's folder and records
// it there, landed by `grab_id`.
async fn land(
    storage: &Storage,
    library: &Library,
    album: &SeededAlbum,
    track: usize,
    audio: Audio,
    tags: Tags<'_>,
    grab_id: Option<i64>,
) -> TrackFile {
    let track = &album.tracks[track];
    let path = library
        .folder(&album.album.title)
        .join(format!("{:02} - {}.flac", track.track_number, track.title));
    write(&path, audio, tags);
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: track.id,
            path: path.display().to_string(),
            size_bytes: std::fs::metadata(&path).expect("stat").len(),
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(100),
            grab_id,
        })
        .await
        .expect("record the file")
}

// A MusicBrainz that knows every id the tests name and lists no length for it
// beside the stored ones.
fn answered() -> FakeMusicMetadataProvider {
    let known = |id: &str| MbId::try_from(id).expect("a valid id");
    let groups = [RG_ONE, RG_FOUR, RG_FIVE, RG_OWN]
        .into_iter()
        .fold(FakeMusicMetadataProvider::new(), |provider, group| {
            provider.with_release_group_listings(&known(group), Vec::new())
        });
    [RECORDING, OTHER_RECORDING]
        .into_iter()
        .fold(groups, |provider, recording| {
            provider.with_recording_listed_lengths(&known(recording), Vec::new())
        })
}

fn sources<'run>(
    storage: &'run Storage,
    listings: &'run FakeMusicMetadataProvider,
    stopping: &'run AtomicBool,
) -> RejudgeSources<'run> {
    RejudgeSources {
        storage,
        listings,
        fingerprints: None,
        stopping,
    }
}

async fn rejudged(storage: &Storage, listings: &FakeMusicMetadataProvider) -> RejudgeSummary {
    let stopping = AtomicBool::new(false);
    rejudge::run(
        &sources(storage, listings, &stopping),
        &AdoptionLock::default(),
        &[],
        at(9_000),
    )
    .await
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .expect("the folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

async fn files_on(storage: &Storage, track: &Track) -> Vec<(i64, String)> {
    storage
        .track_files()
        .by_track(track.id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| (file.id, file.path))
        .collect()
}

fn content_of(path: &str) -> Option<u8> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| bytes.last().copied())
}

async fn history(storage: &Storage, track: &Track) -> Vec<TrackHistoryKind> {
    storage
        .track_history()
        .by_track(track.id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect()
}

fn summary(
    moved: usize,
    dropped: usize,
    replaced: usize,
    set_aside: usize,
    left: usize,
) -> RejudgeSummary {
    RejudgeSummary {
        moved,
        dropped,
        replaced,
        set_aside,
        left,
        ..RejudgeSummary::default()
    }
}

fn without_artists(mut summary: RejudgeSummary) -> RejudgeSummary {
    summary.artists.clear();
    summary
}

async fn swapped_pair(
    storage: &Storage,
    library: &Library,
    lengths: [i64; 2],
    files: [u64; 2],
) -> (SeededAlbum, [TrackFile; 2]) {
    let album = album(
        storage,
        library,
        "Gypsy Breaks",
        None,
        &[
            ("Spark Arrester", lengths[0], None),
            ("Breakbeat Junkie", lengths[1], None),
        ],
    )
    .await;
    let grab_id = grab(storage, album.album.id, BEFORE_THE_RULE).await;
    let first = land(
        storage,
        library,
        &album,
        0,
        audio(files[0], 1),
        titled(1, "Spark Arrester"),
        Some(grab_id),
    )
    .await;
    let second = land(
        storage,
        library,
        &album,
        1,
        audio(files[1], 2),
        titled(2, "Breakbeat Junkie"),
        Some(grab_id),
    )
    .await;
    (album, [first, second])
}

#[tokio::test]
async fn a_swapped_pair_trades_tracks_and_names() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (album, [first, second]) =
        swapped_pair(&storage, &library, [300_000, 279_000], [279_200, 300_500]).await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (
            summary(2, 0, 0, 0, 0),
            vec![(second.id, first.path.clone())],
            vec![(first.id, second.path.clone())],
            (Some(2), Some(1)),
            vec![TrackHistoryKind::Imported],
            vec![
                "01 - Spark Arrester.flac".to_owned(),
                "02 - Breakbeat Junkie.flac".to_owned(),
            ],
        ),
        (
            without_artists(done),
            files_on(&storage, &album.tracks[0]).await,
            files_on(&storage, &album.tracks[1]).await,
            (content_of(&first.path), content_of(&second.path)),
            history(&storage, &album.tracks[0]).await,
            names_in(&library.folder("Gypsy Breaks")),
        ),
        "each file takes the track its length is and that track's name, keeping its row, \
         with one Imported row and no Deleted row",
    );
}

#[tokio::test]
async fn a_second_run_changes_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (album, _files) =
        swapped_pair(&storage, &library, [300_000, 279_000], [279_200, 300_500]).await;
    rejudged(&storage, &answered()).await;
    let after_first = (
        files_on(&storage, &album.tracks[0]).await,
        files_on(&storage, &album.tracks[1]).await,
    );

    let second = rejudged(&storage, &answered()).await;

    assert_eq!(
        (RejudgeSummary::default(), after_first),
        (
            second,
            (
                files_on(&storage, &album.tracks[0]).await,
                files_on(&storage, &album.tracks[1]).await,
            ),
        ),
        "the files now lie at their tracks' lengths, so the second run plans nothing",
    );
}

#[tokio::test]
async fn a_pair_swapped_seven_seconds_apart_trades_and_a_shift_moves_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    swapped_pair(&storage, &library, [359_000, 272_000], [272_100, 365_400]).await;
    let shifted = album(
        &storage,
        &library,
        "Phantomile EP",
        None,
        &[
            ("Phantomile", 326_000, None),
            ("Gryzor", 404_000, None),
            ("Shadow Boxing", 360_000, None),
            ("The King Is Dead", 347_000, None),
        ],
    )
    .await;
    let grab_id = grab(&storage, shifted.album.id, BEFORE_THE_RULE).await;
    let mut held = Vec::new();
    for (index, (length, title)) in [
        (403_600, "Phantomile"),
        (360_000, "Gryzor"),
        (347_000, "Shadow Boxing"),
        (351_400, "The King Is Dead"),
    ]
    .into_iter()
    .enumerate()
    {
        let number = u32::try_from(index).expect("small") + 1;
        let content = u8::try_from(10 + index).expect("small");
        held.push(
            land(
                &storage,
                &library,
                &shifted,
                index,
                audio(length, content),
                titled(number, title),
                Some(grab_id),
            )
            .await,
        );
    }

    let done = rejudged(&storage, &answered()).await;
    let mut shifted_files = Vec::new();
    for track in &shifted.tracks {
        shifted_files.extend(files_on(&storage, track).await);
    }

    assert_eq!(
        (
            summary(2, 0, 0, 0, 3),
            held.iter()
                .map(|file| (file.id, file.path.clone()))
                .collect::<Vec<_>>(),
        ),
        (without_artists(done), shifted_files),
        "the pair 6.4 s apart trades at 10 s; three files shifted by one onto a track a kept \
         file holds close no cycle and, tagged as their own tracks, stay",
    );
}

async fn volumes(storage: &Storage, library: &Library) -> (SeededAlbum, SeededAlbum, SeededAlbum) {
    let one = album(
        storage,
        library,
        "Volume 1",
        Some(RG_ONE),
        &[("The EXP Tapes: Volume 1", 2_669_557, None)],
    )
    .await;
    let four = album(
        storage,
        library,
        "Volume 4",
        Some(RG_FOUR),
        &[("The EXP Tapes: Volume 4", 2_797_191, None)],
    )
    .await;
    let five = album(
        storage,
        library,
        "Volume 5",
        Some(RG_FIVE),
        &[("The EXP Tapes: Volume 5", 2_761_064, None)],
    )
    .await;
    (one, four, five)
}

#[tokio::test]
async fn volumes_holding_other_volumes_go_home_and_a_copy_the_library_holds_is_dropped() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (one, four, five) = volumes(&storage, &library).await;
    let vol_one = Tags {
        release_group: Some(RG_ONE),
        ..titled(1, "The EXP Tapes: Volume 1")
    };
    let vol_four = Tags {
        release_group: Some(RG_FOUR),
        ..titled(1, "The EXP Tapes: Volume 4")
    };
    let held = land(
        &storage,
        &library,
        &one,
        0,
        audio(2_669_400, 1),
        vol_one,
        Some(grab(&storage, one.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    let copy = land(
        &storage,
        &library,
        &four,
        0,
        audio(2_669_400, 1),
        vol_one,
        Some(grab(&storage, four.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    let moving = land(
        &storage,
        &library,
        &five,
        0,
        audio(2_797_000, 4),
        vol_four,
        Some(grab(&storage, five.album.id, BEFORE_THE_RULE).await),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (
            summary(1, 1, 0, 0, 0),
            vec![(held.id, held.path.clone())],
            vec![(moving.id, copy.path.clone())],
            Vec::<(i64, String)>::new(),
            (Some(4), false),
            vec!["01 - The EXP Tapes: Volume 4.flac".to_owned()],
        ),
        (
            without_artists(done),
            files_on(&storage, &one.tracks[0]).await,
            files_on(&storage, &four.tracks[0]).await,
            files_on(&storage, &five.tracks[0]).await,
            (content_of(&copy.path), Path::new(&moving.path).exists()),
            names_in(&library.folder("Volume 4")),
        ),
        "Volume 5's file holds Volume 4 and takes its track and name, Volume 4's file, a byte \
         for byte copy of Volume 1's, is deleted, and Volume 5's track is left wanted",
    );
}

#[tokio::test]
async fn a_spare_copy_of_a_file_its_album_holds_is_deleted() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let reworks = album(
        &storage,
        &library,
        "Lost Reworks",
        None,
        &[("River of Life", 327_500, None), ("Deceive", 458_100, None)],
    )
    .await;
    let grab_id = grab(&storage, reworks.album.id, BEFORE_THE_RULE).await;
    let kept = land(
        &storage,
        &library,
        &reworks,
        0,
        audio(327_500, 3),
        titled(1, "River of Life"),
        Some(grab_id),
    )
    .await;
    let copy = land(
        &storage,
        &library,
        &reworks,
        1,
        audio(327_500, 3),
        titled(2, "Deceive"),
        Some(grab_id),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (
            summary(0, 1, 0, 0, 0),
            vec![(kept.id, kept.path.clone())],
            Vec::<(i64, String)>::new(),
            (true, false),
            vec![(
                "removed_copy".to_owned(),
                common::track_files::detail(&[
                    ("from", Path::new(&copy.path)),
                    ("kept", Path::new(&kept.path))
                ]),
            )],
        ),
        (
            without_artists(done),
            files_on(&storage, &reworks.tracks[0]).await,
            files_on(&storage, &reworks.tracks[1]).await,
            (
                Path::new(&kept.path).exists(),
                Path::new(&copy.path).exists()
            ),
            common::track_files::settled_events(&storage, reworks.album.id).await,
        ),
        "the copy carrying the other track's audio goes, and the file it copies stays",
    );
}

#[tokio::test]
async fn a_recording_id_alone_never_drops_a_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let single = album(
        &storage,
        &library,
        "She's the One",
        None,
        &[
            ("She's the One", 235_700, Some(OTHER_RECORDING)),
            ("She's the One (Kelley Polar)", 271_700, Some(RECORDING)),
        ],
    )
    .await;
    let grab_id = grab(&storage, single.album.id, BEFORE_THE_RULE).await;
    land(
        &storage,
        &library,
        &single,
        1,
        audio(271_700, 6),
        titled(2, "She's the One (Kelley Polar)"),
        Some(grab_id),
    )
    .await;
    let tagged = land(
        &storage,
        &library,
        &single,
        0,
        audio(271_000, 7),
        Tags {
            recording: Some(RECORDING),
            ..titled(1, "She's the One")
        },
        Some(grab_id),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (summary(0, 0, 0, 1, 0), true),
        (
            without_artists(done),
            Path::new(&format!("{}.set-aside", tagged.path)).exists()
        ),
        "a file whose recording id and length name a held track but whose audio is other \
         content is never deleted: its tags name another recording, so it is set aside",
    );
}

#[tokio::test]
async fn a_better_copy_replaces_the_file_another_album_holds() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let fan = album(
        &storage,
        &library,
        "Hybrid Theory 2023",
        None,
        &[("In the End", 231_605, None)],
    )
    .await;
    let studio = album(
        &storage,
        &library,
        "Hybrid Theory",
        None,
        &[("In the End", 216_000, None)],
    )
    .await;
    let held = land(
        &storage,
        &library,
        &studio,
        0,
        audio(216_300, 8),
        titled(1, "In the End"),
        None,
    )
    .await;
    let better = land(
        &storage,
        &library,
        &fan,
        0,
        Audio {
            bits: 24,
            ..audio(216_300, 8)
        },
        titled(1, "In the End"),
        Some(grab(&storage, fan.album.id, BEFORE_THE_RULE).await),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;
    let now: Vec<String> = files_on(&storage, &studio.tracks[0])
        .await
        .into_iter()
        .map(|(_, path)| path)
        .collect();

    assert_eq!(
        (
            summary(0, 0, 1, 0, 0),
            vec![held.path.clone()],
            Vec::<(i64, String)>::new(),
            false,
            vec![TrackHistoryKind::Upgraded],
            vec!["01 - In the End.flac".to_owned()],
        ),
        (
            without_artists(done),
            now,
            files_on(&storage, &fan.tracks[0]).await,
            Path::new(&better.path).exists(),
            history(&storage, &studio.tracks[0]).await,
            names_in(&library.folder("Hybrid Theory")),
        ),
        "the 24-bit copy takes the studio album's track and name, the 16-bit file goes, and \
         the fan album's track is left wanted",
    );
}

#[tokio::test]
async fn a_wrong_recording_with_tag_evidence_is_set_aside_and_a_right_copy_lands_at_its_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let scruff = album(
        &storage,
        &library,
        "Mr Scruff",
        None,
        &[("Chicken in a Box", 505_400, None)],
    )
    .await;
    let wrong = land(
        &storage,
        &library,
        &scruff,
        0,
        audio(299_600, 9),
        titled(1, "Bonce"),
        Some(grab(&storage, scruff.album.id, BEFORE_THE_RULE).await),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;
    let aside = format!("{}.set-aside", wrong.path);
    let downloads = TempDir::new().expect("downloads");
    let release = downloads.path().join("Mr Scruff - Mr Scruff");
    write(
        &release.join("01 - Chicken in a Box.flac"),
        audio(505_400, 10),
        titled(1, "Chicken in a Box"),
    );
    let client = FakeDownloadClient::completed("hash-scruff", "Mr Scruff", release);
    let (bus, _dispatch) = common::quiet_bus();
    let outcomes = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            "hash-scruff",
            &AlbumMatchHint {
                album_id: Some(scruff.album.id),
                grab_id: None,
            },
            Listings::StoredOnly,
            at(10_000),
        )
        .await
        .expect("the right copy imports");

    assert_eq!(
        (
            summary(0, 0, 0, 1, 0),
            (Some(9), true),
            true,
            vec![wrong.path.clone()],
            vec![(
                "set_aside".to_owned(),
                common::track_files::detail(&[
                    ("from", Path::new(&wrong.path)),
                    ("to", Path::new(&aside))
                ]),
            )],
        ),
        (
            without_artists(done),
            (content_of(&aside), Path::new(&wrong.path).exists()),
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            files_on(&storage, &scruff.tracks[0])
                .await
                .into_iter()
                .map(|(_, path)| path)
                .collect::<Vec<_>>(),
            common::track_files::settled_events(&storage, scruff.album.id).await,
        ),
        "the file titled as another song leaves its track and its name for <name>.set-aside, \
         and the right copy then lands at the name",
    );
}

#[tokio::test]
async fn a_refused_file_without_tag_evidence_stays_recorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let dilla = album(
        &storage,
        &library,
        "Beat Dilla",
        None,
        &[("Here Comes Our Dilla", 241_000, None)],
    )
    .await;
    let untagged = land(
        &storage,
        &library,
        &dilla,
        0,
        audio(185_500, 11),
        Tags::default(),
        Some(grab(&storage, dilla.album.id, BEFORE_THE_RULE).await),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (
            summary(0, 0, 0, 0, 1),
            vec![(untagged.id, untagged.path.clone())]
        ),
        (
            without_artists(done),
            files_on(&storage, &dilla.tracks[0]).await
        ),
        "an untagged file numbered by its name has no tag evidence and stays",
    );
}

#[tokio::test]
async fn a_file_titled_as_an_empty_track_is_never_moved_there_by_its_title_alone() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let ep = album(
        &storage,
        &library,
        "Pure Sin EP",
        None,
        &[("Pure", 300_000, None), ("Sin", 200_000, None)],
    )
    .await;
    let titled_as_sin = land(
        &storage,
        &library,
        &ep,
        0,
        audio(200_000, 21),
        titled(1, "Sin"),
        Some(grab(&storage, ep.album.id, BEFORE_THE_RULE).await),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (summary(0, 0, 0, 1, 0), Vec::new(), Vec::new(), Some(21)),
        (
            without_artists(done),
            files_on(&storage, &ep.tracks[0]).await,
            files_on(&storage, &ep.tracks[1]).await,
            content_of(&format!("{}.set-aside", titled_as_sin.path)),
        ),
        "a title naming the empty track of its length is evidence to set the file aside, \
         never a move onto that track",
    );
}

async fn far_file_on_a_release_group(
    storage: &Storage,
    library: &Library,
) -> (SeededAlbum, TrackFile) {
    let single = album(
        storage,
        library,
        "When the Sun Goes Down",
        Some(RG_OWN),
        &[("When the Sun Goes Down", 192_000, Some(OTHER_RECORDING))],
    )
    .await;
    let file = land(
        storage,
        library,
        &single,
        0,
        audio(334_800, 12),
        titled(1, "Dillinja remix"),
        Some(grab(storage, single.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    (single, file)
}

#[tokio::test]
async fn an_unanswered_listing_leaves_the_album_unjudged() {
    for (failure, what) in [
        (
            FakeFailure::NotFound,
            "a release group MusicBrainz does not know",
        ),
        (
            FakeFailure::Malformed("not a browse".to_owned()),
            "an answer cider cannot read",
        ),
        (FakeFailure::RateLimited, "a busy MusicBrainz"),
    ] {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (single, file) = far_file_on_a_release_group(&storage, &library).await;
        let listings = answered().failing(MusicCall::ReleaseGroupListings, failure);

        let done = rejudged(&storage, &listings).await;

        assert_eq!(
            (
                RejudgeSummary::default(),
                vec![(file.id, file.path.clone())]
            ),
            (done, files_on(&storage, &single.tracks[0]).await),
            "{what} leaves the far file recorded where it is",
        );
    }
}

#[tokio::test]
async fn a_file_near_its_stored_or_listed_length_stays_and_asks_only_what_it_needs() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let near = album(
        &storage,
        &library,
        "Near",
        None,
        &[("Ghost Ship", 241_700, None)],
    )
    .await;
    land(
        &storage,
        &library,
        &near,
        0,
        audio(250_000, 13),
        titled(1, "Ghost Ship"),
        Some(grab(&storage, near.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    let (single, file) = far_file_on_a_release_group(&storage, &library).await;
    let listed = TrackMetadata {
        mb_id: None,
        disc_number: 1,
        track_number: 1,
        title: "When the Sun Goes Down".to_owned(),
        artist_credit: ARTIST.to_owned(),
        duration_ms: Some(334_000),
    };
    let listings = answered()
        .with_release_group_listings(&MbId::try_from(RG_OWN).expect("mbid"), vec![listed]);

    let done = rejudged(&storage, &listings).await;

    assert_eq!(
        (
            summary(0, 0, 0, 0, 0),
            vec![(file.id, file.path.clone())],
            1
        ),
        (
            without_artists(done),
            files_on(&storage, &single.tracks[0]).await,
            listings.calls(MusicCall::ReleaseGroupListings),
        ),
        "a file within 10 s of its stored length asks nothing, and one within 10 s of a listed \
         length stays",
    );
}

#[tokio::test]
async fn a_file_landed_before_the_length_rule_is_judged_whatever_its_grab_s_matcher_says_now() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let scruff = album(
        &storage,
        &library,
        "Mr Scruff",
        None,
        &[("Chicken in a Box", 505_400, None)],
    )
    .await;
    let wrong = land(
        &storage,
        &library,
        &scruff,
        0,
        audio(299_600, 14),
        titled(1, "Bonce"),
        Some(grab(&storage, scruff.album.id, Some(12)).await),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (summary(0, 0, 0, 1, 0), Some(14)),
        (
            without_artists(done),
            content_of(&format!("{}.set-aside", wrong.path)),
        ),
        "a grab whose retired download the running matcher judged again still brought its file \
         before the rule, so the file is judged",
    );
}

#[tokio::test]
async fn files_landed_once_the_length_rule_ran_and_files_of_an_item_grab_are_never_judged() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let scruff = album(
        &storage,
        &library,
        "Mr Scruff",
        None,
        &[
            ("Chicken in a Box", 505_400, None),
            ("Bobby's Jazz Pony", 303_000, None),
        ],
    )
    .await;
    let judged = land(
        &storage,
        &library,
        &scruff,
        0,
        audio(299_600, 14),
        titled(1, "Bonce"),
        Some(grab(&storage, scruff.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    sqlx::query(
        "UPDATE track_files SET imported_at =
             (SELECT unixepoch(installed_on) FROM _sqlx_migrations WHERE version = 128)
         WHERE id = ?1",
    )
    .bind(judged.id)
    .execute(storage.pool().write())
    .await
    .expect("the file landed once the rule ran");
    let item_grab = grab(&storage, scruff.album.id, BEFORE_THE_RULE).await;
    let _coverage = storage
        .grab_tracks()
        .insert(&NewGrabTrack {
            grab_id: item_grab,
            track_id: scruff.tracks[1].id,
            file: "After Time.flac",
        })
        .await
        .expect("coverage");
    let item = land(
        &storage,
        &library,
        &scruff,
        1,
        audio(152_000, 15),
        titled(2, "After Time"),
        Some(item_grab),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (
            RejudgeSummary::default(),
            vec![(judged.id, judged.path.clone())],
            vec![(item.id, item.path.clone())],
        ),
        (
            done,
            files_on(&storage, &scruff.tracks[0]).await,
            files_on(&storage, &scruff.tracks[1]).await,
        ),
        "a file a grab of an older matcher landed once the length rule ran and an item grab's \
         file are never candidates",
    );
}

#[tokio::test]
async fn a_move_never_lands_on_a_track_the_operator_deleted_a_file_of() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let single = album(
        &storage,
        &library,
        "She's the One",
        None,
        &[
            ("She's the One", 235_700, Some(OTHER_RECORDING)),
            ("She's the One (Kelley Polar)", 271_700, Some(RECORDING)),
        ],
    )
    .await;
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: single.tracks[1].id,
            kind: TrackHistoryKind::Deleted,
            release_title: None,
            created_at: at(50),
        })
        .await
        .expect("the operator's delete");
    let tagged = Tags {
        recording: Some(RECORDING),
        ..titled(1, "She's the One")
    };
    land(
        &storage,
        &library,
        &single,
        0,
        audio(271_700, 16),
        tagged,
        Some(grab(&storage, single.album.id, BEFORE_THE_RULE).await),
    )
    .await;

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (summary(0, 0, 0, 1, 0), Vec::<(i64, String)>::new()),
        (
            without_artists(done),
            files_on(&storage, &single.tracks[1]).await
        ),
        "the track the operator deleted a file of takes nothing; the file, tagged as another \
         recording, is set aside",
    );
}

#[tokio::test]
async fn nothing_the_pass_does_reads_as_an_operator_delete() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let single = album(
        &storage,
        &library,
        "She's the One",
        None,
        &[
            ("She's the One", 235_700, Some(OTHER_RECORDING)),
            ("She's the One (Kelley Polar)", 271_700, Some(RECORDING)),
        ],
    )
    .await;
    let tagged = Tags {
        recording: Some(RECORDING),
        ..titled(1, "She's the One")
    };
    let moved = land(
        &storage,
        &library,
        &single,
        0,
        audio(271_700, 17),
        tagged,
        Some(grab(&storage, single.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    rejudged(&storage, &answered()).await;
    let folder = library.folder(&single.album.title);
    write(
        &folder.join("01 - She's the One.flac"),
        audio(235_700, 18),
        titled(1, "She's the One"),
    );

    let recorded = unrecorded::run(&storage, &AdoptionLock::default(), at(10_000)).await;
    let deletes = storage
        .track_history()
        .operator_deletes()
        .await
        .expect("operator deletes");

    assert_eq!(
        (
            true,
            true,
            1,
            vec![(
                moved.id,
                folder
                    .join("02 - She's the One (Kelley Polar).flac")
                    .display()
                    .to_string()
            )]
        ),
        (
            deletes.tracks.is_empty(),
            deletes.paths.is_empty(),
            recorded.recorded,
            files_on(&storage, &single.tracks[1]).await,
        ),
        "the move writes no Deleted row, so the boot pass records a right copy on the track it \
         emptied",
    );
}

#[tokio::test]
async fn a_set_aside_never_overwrites_a_name_another_file_holds() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let scruff = album(
        &storage,
        &library,
        "Mr Scruff",
        None,
        &[("Chicken in a Box", 505_400, None)],
    )
    .await;
    let wrong = land(
        &storage,
        &library,
        &scruff,
        0,
        audio(299_600, 19),
        titled(1, "Bonce"),
        Some(grab(&storage, scruff.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    let taken = format!("{}.set-aside", wrong.path);
    std::fs::write(&taken, b"an earlier file set aside").expect("write the taken name");

    let done = rejudged(&storage, &answered()).await;
    let counted = library
        .folder("Mr Scruff")
        .join("01 - Chicken in a Box (1).flac.set-aside");

    assert_eq!(
        (
            summary(0, 0, 0, 1, 0),
            b"an earlier file set aside".to_vec(),
            Some(19),
        ),
        (
            without_artists(done),
            std::fs::read(&taken).expect("the taken name"),
            content_of(&counted.display().to_string()),
        ),
        "the file set aside takes a counted name; the file already holding the plain one stays",
    );
}

#[tokio::test]
async fn a_set_aside_whose_old_name_a_stop_left_finishes_at_the_next_start() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let scruff = album(
        &storage,
        &library,
        "Mr Scruff",
        None,
        &[("Chicken in a Box", 505_400, None)],
    )
    .await;
    let wrong = land(
        &storage,
        &library,
        &scruff,
        0,
        audio(299_600, 20),
        titled(1, "Bonce"),
        Some(grab(&storage, scruff.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    rejudged(&storage, &answered()).await;
    let aside = format!("{}.set-aside", wrong.path);
    std::fs::hard_link(&aside, &wrong.path).expect("the old name a stop left");

    let second = rejudged(&storage, &answered()).await;

    assert_eq!(
        (RejudgeSummary::default(), false, Some(20)),
        (second, Path::new(&wrong.path).exists(), content_of(&aside)),
        "the next start removes the old name still linking the file set aside",
    );
}

#[tokio::test]
async fn a_file_landed_on_the_destination_since_the_plan_refuses_the_set() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let single = album(
        &storage,
        &library,
        "She's the One",
        None,
        &[
            ("She's the One", 235_700, Some(OTHER_RECORDING)),
            ("She's the One (Kelley Polar)", 271_700, Some(RECORDING)),
        ],
    )
    .await;
    let tagged = Tags {
        recording: Some(RECORDING),
        ..titled(1, "She's the One")
    };
    let moving = land(
        &storage,
        &library,
        &single,
        0,
        audio(271_700, 21),
        tagged,
        Some(grab(&storage, single.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    let listings = answered();
    let stopping = AtomicBool::new(false);
    let sources = RejudgeSources {
        storage: &storage,
        listings: &listings,
        fingerprints: None,
        stopping: &stopping,
    };
    let plan = Plan::read(&sources).await.expect("the plan");
    let landed_at = library
        .folder(&single.album.title)
        .join("02 - She's the One (Kelley Polar).mp3");
    std::fs::write(&landed_at, b"a download landed since the plan").expect("write the landed file");
    let landed = storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: single.tracks[1].id,
            path: landed_at.display().to_string(),
            size_bytes: 32,
            quality: Some(QualityTier::Mp3_320),
            parsed: None,
            imported_at: at(8_000),
            grab_id: None,
        })
        .await
        .expect("the landing since the plan");

    let done = plan
        .carry_out(&sources, &AdoptionLock::default(), at(9_000))
        .await;

    assert_eq!(
        (
            1,
            vec![(moving.id, moving.path.clone())],
            vec![(landed.id, landed.path.clone())],
            Some(21)
        ),
        (
            done.refused_sets,
            files_on(&storage, &single.tracks[0]).await,
            files_on(&storage, &single.tracks[1]).await,
            content_of(&moving.path),
        ),
        "an import landing on the track the move takes refuses the set, nothing moved",
    );
}

#[tokio::test]
async fn a_copy_a_stopped_pass_placed_is_taken_over() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let single = album(
        &storage,
        &library,
        "She's the One",
        None,
        &[
            ("She's the One", 235_700, Some(OTHER_RECORDING)),
            ("She's the One (Kelley Polar)", 271_700, Some(RECORDING)),
        ],
    )
    .await;
    let tagged = Tags {
        recording: Some(RECORDING),
        ..titled(1, "She's the One")
    };
    let moving = land(
        &storage,
        &library,
        &single,
        0,
        audio(271_700, 23),
        tagged,
        Some(grab(&storage, single.album.id, BEFORE_THE_RULE).await),
    )
    .await;
    let destination = library
        .folder(&single.album.title)
        .join("02 - She's the One (Kelley Polar).flac");
    write(
        &destination,
        audio(271_700, 23),
        titled(2, "She's the One (Kelley Polar)"),
    );

    let done = rejudged(&storage, &answered()).await;

    assert_eq!(
        (
            summary(1, 0, 0, 0, 0),
            vec![(moving.id, destination.display().to_string())],
            false
        ),
        (
            without_artists(done),
            files_on(&storage, &single.tracks[1]).await,
            Path::new(&moving.path).exists(),
        ),
        "an unrecorded copy of the moving file's audio at its destination, which a stopped pass \
         placed, is recorded there and the old name goes",
    );
}

#[tokio::test]
async fn a_stop_before_the_judgement_changes_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (album, [first, second]) =
        swapped_pair(&storage, &library, [300_000, 279_000], [279_200, 300_500]).await;
    let listings = answered();
    let stopping = AtomicBool::new(true);

    let done = rejudge::run(
        &RejudgeSources {
            storage: &storage,
            listings: &listings,
            fingerprints: None,
            stopping: &stopping,
        },
        &AdoptionLock::default(),
        &[],
        at(9_000),
    )
    .await;

    assert_eq!(
        (
            RejudgeSummary::default(),
            vec![(first.id, first.path.clone())],
            vec![(second.id, second.path.clone())]
        ),
        (
            done,
            files_on(&storage, &album.tracks[0]).await,
            files_on(&storage, &album.tracks[1]).await
        ),
        "a stop ends the judgement and no set starts",
    );
}

#[tokio::test]
async fn a_move_onto_an_album_holding_no_file_is_carried_out() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let EmptySingle { home, mover, aside } = EmptySingle::seed(&storage, &library).await;

    let done = rejudged(&storage, &answered()).await;
    let landed = library
        .folder("Home Single")
        .join("01 - The Real One.flac")
        .display()
        .to_string();

    assert_eq!(
        (
            summary(1, 0, 0, 1, 0),
            vec![(mover.id, landed.clone())],
            Some(7),
            Some(8),
        ),
        (
            without_artists(done),
            files_on(&storage, &home.tracks[0]).await,
            content_of(&landed),
            content_of(&format!("{}.set-aside", aside.path)),
        ),
        "a file whose recording id names the one empty track of an album holding no file moves \
         into the folder the scheme gives that album, and the set-aside planned beside it is \
         carried out",
    );
}

#[tokio::test]
async fn a_refused_move_onto_an_album_holding_no_file_leaves_no_folder_of_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let home = EmptySingle::seed(&storage, &library).await.home;
    let listings = answered();
    let stopping = AtomicBool::new(false);
    let sources = sources(&storage, &listings, &stopping);
    let plan = Plan::read(&sources).await.expect("the plan");
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            home.tracks[0].id,
            "/elsewhere/01 - The Real One.flac".to_owned(),
            32,
            Some(QualityTier::Flac),
            None,
            at(8_000),
        ))
        .await
        .expect("a landing since the plan");

    let done = plan
        .carry_out(&sources, &AdoptionLock::default(), at(9_000))
        .await;

    assert_eq!(
        (
            1,
            false,
            vec![
                "01 - Some Song.flac".to_owned(),
                "02 - Other Song.flac".to_owned()
            ],
        ),
        (
            done.refused_sets,
            library.folder("Home Single").exists(),
            names_in(&library.folder("Wrong Album")),
        ),
        "a set refused at its record leaves every file under its one name and no folder it made",
    );
}

// The single `home` holds no file; another album's `mover` is its one track's
// recording, and that album's `aside` nothing the library lists.
struct EmptySingle {
    home: SeededAlbum,
    mover: TrackFile,
    aside: TrackFile,
}

impl EmptySingle {
    async fn seed(storage: &Storage, library: &Library) -> Self {
        let wrong = album(
            storage,
            library,
            "Wrong Album",
            None,
            &[("Some Song", 300_000, None), ("Other Song", 300_000, None)],
        )
        .await;
        let home = album(
            storage,
            library,
            "Home Single",
            None,
            &[("The Real One", 200_000, Some(RECORDING))],
        )
        .await;
        let grab_id = grab(storage, wrong.album.id, BEFORE_THE_RULE).await;
        let mover = land(
            storage,
            library,
            &wrong,
            0,
            audio(200_500, 7),
            Tags {
                recording: Some(RECORDING),
                ..titled(1, "The Real One")
            },
            Some(grab_id),
        )
        .await;
        let aside = land(
            storage,
            library,
            &wrong,
            1,
            audio(100_000, 8),
            titled(2, "Not It"),
            Some(grab_id),
        )
        .await;
        Self { home, mover, aside }
    }
}

// Volume 6's track holds another recording, to be set aside, and Volume 8's
// file is Volume 6's.
struct WrongVolumes {
    six: SeededAlbum,
    eight: SeededAlbum,
    leaving: TrackFile,
    mover: TrackFile,
}

const LEAVING_AUDIO: u8 = 5;
const MOVED_AUDIO: u8 = 6;

impl WrongVolumes {
    async fn seed(storage: &Storage, library: &Library) -> Self {
        let six = album(
            storage,
            library,
            "Volume 6",
            Some(RG_FOUR),
            &[("Vol 6", 300_000, None)],
        )
        .await;
        let eight = album(
            storage,
            library,
            "Volume 8",
            Some(RG_FIVE),
            &[("Vol 8", 400_000, None)],
        )
        .await;
        let leaving = land(
            storage,
            library,
            &six,
            0,
            audio(500_000, LEAVING_AUDIO),
            titled(1, "Vol 5"),
            Some(grab(storage, six.album.id, BEFORE_THE_RULE).await),
        )
        .await;
        let mover = land(
            storage,
            library,
            &eight,
            0,
            audio(300_200, MOVED_AUDIO),
            Tags {
                release_group: Some(RG_FOUR),
                ..titled(1, "Vol 6")
            },
            Some(grab(storage, eight.album.id, BEFORE_THE_RULE).await),
        )
        .await;
        Self {
            six,
            eight,
            leaving,
            mover,
        }
    }

    fn aside(&self) -> String {
        format!("{}.set-aside", self.leaving.path)
    }

    fn counted(&self) -> String {
        self.folder()
            .join("01 - Vol 6 (1).flac")
            .display()
            .to_string()
    }

    fn folder(&self) -> &Path {
        Path::new(&self.leaving.path).parent().expect("a folder")
    }
}

async fn until<C>(what: &str, condition: C)
where
    C: Fn() -> bool + Send + Sync,
{
    tokio::time::timeout(Duration::from_secs(20), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_elapsed| panic!("{what}"));
}

#[tokio::test]
async fn a_held_scheme_name_leaves_the_moved_file_recorded_under_its_counted_name() {
    const NEWER_AUDIO: u8 = 9;
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let volumes = WrongVolumes::seed(&storage, &library).await;
    let listings = answered();
    let stopping = AtomicBool::new(false);
    let sources = sources(&storage, &listings, &stopping);
    let plan = Plan::read(&sources).await.expect("the plan");
    let adoptions = AdoptionLock::default();
    // With the library's one writer held, the set places its names and then
    // waits for its record; meanwhile another file takes the scheme's name.
    let writer = storage
        .pool()
        .write()
        .begin()
        .await
        .expect("hold the writer");

    let (done, ()) = tokio::join!(plan.carry_out(&sources, &adoptions, at(9_000)), async {
        until("the set places the moved file", || {
            2 < names_in(volumes.folder()).len()
        })
        .await;
        let newer = library.root.join("newer.flac");
        write(&newer, audio(310_000, NEWER_AUDIO), titled(1, "Vol 6"));
        std::fs::rename(&newer, &volumes.leaving.path).expect("another file takes the name");
        writer.rollback().await.expect("release the writer");
    });

    assert_eq!(
        (
            summary(1, 0, 0, 1, 0),
            vec![(volumes.mover.id, volumes.counted())],
            Vec::<(i64, String)>::new(),
            [Some(MOVED_AUDIO), Some(LEAVING_AUDIO), Some(NEWER_AUDIO)],
            vec![
                "01 - Vol 6 (1).flac".to_owned(),
                "01 - Vol 6.flac".to_owned(),
                "01 - Vol 6.flac.set-aside".to_owned(),
            ],
        ),
        (
            without_artists(done),
            files_on(&storage, &volumes.six.tracks[0]).await,
            files_on(&storage, &volumes.eight.tracks[0]).await,
            [
                content_of(&volumes.counted()),
                content_of(&volumes.aside()),
                content_of(&volumes.leaving.path),
            ],
            names_in(volumes.folder()),
        ),
        "the moved file keeps its counted name, its audio and its row, the file set aside its \
         name aside, and the file holding the scheme's name stays as it is",
    );
}

#[tokio::test]
async fn a_pass_stopped_before_its_record_is_finished_by_the_next_with_no_name_left_over() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let volumes = WrongVolumes::seed(&storage, &library).await;
    let listings = answered();
    let stopping = AtomicBool::new(false);
    let sources = sources(&storage, &listings, &stopping);
    let plan = Plan::read(&sources).await.expect("the plan");
    let adoptions = AdoptionLock::default();
    let writer = storage
        .pool()
        .write()
        .begin()
        .await
        .expect("hold the writer");
    tokio::select! {
        done = plan.carry_out(&sources, &adoptions, at(9_000)) => {
            panic!("the set records while the writer is held: {done:?}")
        }
        () = until("the set places the moved file", || {
            Path::new(&volumes.counted()).exists()
        }) => {}
    }
    writer.rollback().await.expect("release the writer");
    let stopped = (
        files_on(&storage, &volumes.six.tracks[0]).await,
        files_on(&storage, &volumes.eight.tracks[0]).await,
        names_in(volumes.folder()),
    );

    let done = rejudged(&storage, &listings).await;

    assert_eq!(
        (
            vec![(volumes.leaving.id, volumes.leaving.path.clone())],
            vec![(volumes.mover.id, volumes.mover.path.clone())],
            vec![
                "01 - Vol 6 (1).flac".to_owned(),
                "01 - Vol 6.flac".to_owned(),
                "01 - Vol 6.flac.set-aside".to_owned(),
            ],
        ),
        stopped,
        "the stopped pass recorded nothing and left the names it placed",
    );
    assert_eq!(
        (
            summary(1, 0, 0, 1, 0),
            vec![(volumes.mover.id, volumes.leaving.path.clone())],
            [Some(MOVED_AUDIO), Some(LEAVING_AUDIO)],
            vec![
                "01 - Vol 6.flac".to_owned(),
                "01 - Vol 6.flac.set-aside".to_owned(),
            ],
            false,
        ),
        (
            without_artists(done),
            files_on(&storage, &volumes.six.tracks[0]).await,
            [
                content_of(&volumes.leaving.path),
                content_of(&volumes.aside()),
            ],
            names_in(volumes.folder()),
            Path::new(&volumes.mover.path).exists(),
        ),
        "the next start takes over the copy and the name aside the stopped pass placed, so \
         each file ends under its one name",
    );
}

#[tokio::test]
async fn a_pass_stopped_after_its_record_leaves_every_row_on_its_own_audio() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let volumes = WrongVolumes::seed(&storage, &library).await;
    let (counted, aside) = (volumes.counted(), volumes.aside());
    std::fs::hard_link(&volumes.leaving.path, &aside).expect("the name aside");
    std::fs::copy(&volumes.mover.path, &counted).expect("the placed copy");
    let tracks = [
        volumes.six.tracks[0].clone(),
        volumes.eight.tracks[0].clone(),
    ];
    let recorded = storage
        .track_files()
        .record_rejudged(&RejudgedSet {
            refiles: &[Refile {
                file: volumes.mover.clone(),
                track_id: volumes.six.tracks[0].id,
                path: counted.clone(),
                size_bytes: volumes.mover.size_bytes,
            }],
            replacements: &[],
            removals: std::slice::from_ref(&volumes.leaving),
            tracks: &tracks,
            settled: &[
                AlbumEvent {
                    album_id: volumes.six.album.id,
                    settled: CopySettled::SetAside {
                        from: volumes.leaving.path.clone(),
                        to: aside.clone(),
                    },
                },
                AlbumEvent {
                    album_id: volumes.six.album.id,
                    settled: CopySettled::Moved {
                        from: volumes.mover.path.clone(),
                        to: counted.clone(),
                    },
                },
            ],
            at: at(9_000),
        })
        .await
        .expect("the record before the stop");

    let next = rejudged(&storage, &answered()).await;

    assert_eq!(
        (
            true,
            RejudgeSummary::default(),
            vec![(volumes.mover.id, counted.clone())],
            [Some(MOVED_AUDIO), Some(LEAVING_AUDIO), Some(MOVED_AUDIO)],
            vec![
                "01 - Vol 6 (1).flac".to_owned(),
                "01 - Vol 6.flac.set-aside".to_owned(),
            ],
        ),
        (
            recorded,
            next,
            files_on(&storage, &volumes.six.tracks[0]).await,
            [
                content_of(&counted),
                content_of(&aside),
                content_of(&volumes.mover.path),
            ],
            names_in(volumes.folder()),
        ),
        "the row names the moved file's audio, the next start removes the scheme's name of the \
         file set aside, and no audio is gone",
    );
}

#[tokio::test]
async fn a_placed_copy_whose_set_is_not_planned_again_is_recorded_and_its_source_goes_later() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let single = album(
        &storage,
        &library,
        "She's the One",
        Some(RG_ONE),
        &[
            ("She's the One", 235_700, Some(OTHER_RECORDING)),
            ("Kelley Polar", 271_700, Some(RECORDING)),
        ],
    )
    .await;
    let tagged = |number| Tags {
        recording: Some(RECORDING),
        ..titled(number, "Kelley Polar")
    };
    let grab_id = grab(&storage, single.album.id, BEFORE_THE_RULE).await;
    let moving = land(
        &storage,
        &library,
        &single,
        0,
        audio(271_700, 25),
        tagged(1),
        Some(grab_id),
    )
    .await;
    let folder = library.folder("She's the One");
    let placed = folder.join("02 - Kelley Polar.flac");
    write(&placed, audio(271_700, 25), tagged(2));
    let unanswered = answered().failing(MusicCall::ReleaseGroupListings, FakeFailure::RateLimited);

    let first = rejudged(&storage, &unanswered).await;
    let recorded = unrecorded::run(&storage, &AdoptionLock::default(), at(9_500)).await;
    let after_first = (
        common::track_files::recorded(&storage, single.tracks[0].id).await,
        common::track_files::recorded(&storage, single.tracks[1].id).await,
        names_in(&folder),
    );
    let second = rejudged(&storage, &answered()).await;

    let placed = placed.display().to_string();
    assert_eq!(
        (
            RejudgeSummary::default(),
            1,
            (
                vec![moving.path.clone()],
                vec![placed.clone()],
                vec![
                    "01 - She's the One.flac".to_owned(),
                    "02 - Kelley Polar.flac".to_owned(),
                ],
            ),
        ),
        (first, recorded.recorded, after_first),
        "while MusicBrainz does not answer the set is not planned, the same start records the \
         copy on its empty track, and the moving file keeps its row and its name",
    );
    assert_eq!(
        (
            summary(0, 1, 0, 0, 0),
            Vec::<String>::new(),
            vec![placed.clone()],
            vec!["02 - Kelley Polar.flac".to_owned()],
            Some(25),
        ),
        (
            without_artists(second),
            common::track_files::recorded(&storage, single.tracks[0].id).await,
            common::track_files::recorded(&storage, single.tracks[1].id).await,
            names_in(&folder),
            content_of(&placed),
        ),
        "the next answered start drops the moving file and its row as a spare copy, and the \
         audio stays once",
    );
}

#[tokio::test]
async fn a_second_name_a_stop_left_on_a_moved_file_goes_at_the_album_s_refresh() {
    const SCHEME: &str = "01 - Ghost Ship.flac";
    const COUNTED: &str = "01 - Ghost Ship (1).flac";
    for recorded_at in [COUNTED, SCHEME] {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let near = album(
            &storage,
            &library,
            "Near",
            None,
            &[("Ghost Ship", 241_700, None)],
        )
        .await;
        let folder = library.folder("Near");
        write(
            &folder.join(SCHEME),
            audio(241_700, 24),
            titled(1, "Ghost Ship"),
        );
        std::fs::hard_link(folder.join(SCHEME), folder.join(COUNTED)).expect("the second name");
        common::track_files::record(
            &storage,
            near.tracks[0].id,
            &folder.join(recorded_at),
            QualityTier::Flac,
        )
        .await;

        cider_import::rescan_album(&storage, near.album.id, at(10_000))
            .await
            .expect("the album's refresh");

        assert_eq!(
            (
                vec![folder.join(SCHEME).display().to_string()],
                vec![SCHEME.to_owned()]
            ),
            (
                common::track_files::recorded(&storage, near.tracks[0].id).await,
                names_in(&folder),
            ),
            "a file recorded as {recorded_at} under both names ends under its scheme name alone",
        );
    }
}
