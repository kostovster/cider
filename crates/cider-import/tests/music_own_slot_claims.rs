#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_common::base_url::BaseUrl;
use cider_core::{Album, MbId, MediaType, QualityProfile, QualityTier, ReleaseType, TrackMetadata};
use cider_import::music::{AlbumMatchHint, Listings, MusicImportOutcome, MusicImportPipeline};
use cider_import::{AdoptionLock, ImportError};
use cider_metadata::MetadataError;
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_test_support::fake_music_metadata::MusicCall;
use cider_test_support::media_files::AudioTags;
use cider_test_support::{FakeDownloadClient, FakeFailure, FakeMusicMetadataProvider, media_files};
use lofty::config::WriteOptions;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use self::common::music::{self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST: &str = "The 2 Bears";
const ARTIST_MB: &str = "61c156ae-25ab-4df5-923b-087208d0a92d";
const ALBUM: &str = "Warm & Easy";
const ALBUM_RG: &str = "fad2e930-5fed-4d4e-a6f5-04a72c35b589";
const DOWNLOAD: &str = "hash-warm-and-easy";
const INSTRUMENTAL_MS: u64 = 427_624;

const EDITION: [(&str, i64); 5] = [
    ("Warm & Easy", 182_733),
    ("Warm & Easy (Leo Zero Mix)", 435_388),
    ("Warm & Easy (Jack Fell Down Mix)", 485_730),
    ("Warm & Easy (Leo Zero House Dub)", 457_001),
    ("Warm & Easy (Leo Zero Instrumental)", 427_587),
];

const HELD: [(&str, &str, u64); 4] = [
    (
        "01 - Warm & Easy - Original Mix.mp3",
        "Warm & Easy - Original Mix",
        182_779,
    ),
    (
        "02 - Warm & Easy - Leo Zero Mix.mp3",
        "Warm & Easy - Leo Zero Mix",
        435_435,
    ),
    (
        "03 - Warm & Easy - Jack Fell Down Mix.mp3",
        "Warm & Easy - Jack Fell Down Mix",
        485_773,
    ),
    (
        "04 - Warm & Easy - Leo Zero House Dub.mp3",
        "Warm & Easy - Leo Zero House Dub",
        457_038,
    ),
];

const INSTRUMENTAL_FILE: &str = "05 - Warm & Easy - Instrumental.mp3";
const INSTRUMENTAL_TITLE: &str = "Warm & Easy - Instrumental";

struct Library {
    root: TempDir,
    album: Album,
    tracks: Vec<i64>,
}

impl Library {
    fn folder(&self) -> PathBuf {
        self.root.path().join(ARTIST).join(ALBUM)
    }
}

async fn library(storage: &Storage, edition: &[(&str, i64)]) -> Library {
    let root = TempDir::new().expect("library root");
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root: root.path(),
            profile: Profile::Own(QualityProfile {
                upgrade_allowed: false,
                ..quality_profile(
                    "Any",
                    MediaType::Music,
                    &[QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
                    QualityTier::Flac,
                )
            }),
            metadata: MetadataProfile::FirstListed,
            name: ARTIST,
            sort_name: "2 Bears, The",
            mb_id: Some(ARTIST_MB),
        },
    )
    .await;
    let tracks: Vec<TrackSpec<'_>> = (1..)
        .zip(edition)
        .map(|(number, (title, length))| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms: Some(*length),
            recording: None,
        })
        .collect();
    let seeded = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: ALBUM,
            mb_id: Some(ALBUM_RG),
            release_type: ReleaseType::Single,
            released_at: None,
            monitored: false,
            tracks: &tracks,
        },
    )
    .await;
    Library {
        root,
        album: seeded.album,
        tracks: seeded.tracks.iter().map(|track| track.id).collect(),
    }
}

// An MP3 tagged as the folder's files are: number, title, album and album artist, no MusicBrainz ids.
fn mp3(path: &Path, track: u32, title: &str, length_ms: u64) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    let stream = media_files::mp3(Duration::from_millis(length_ms), 320, 0).expect("an MP3 stream");
    std::fs::write(path, stream).expect("write the stream");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.set_track(track);
    tag.set_title(title.to_owned());
    tag.set_album(ALBUM.to_owned());
    tag.set_artist(ARTIST.to_owned());
    tag.insert_text(ItemKey::AlbumArtist, ARTIST.to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

async fn held(storage: &Storage, library: &Library) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for ((track, (name, title, length)), track_id) in (1..).zip(HELD).zip(&library.tracks) {
        let path = library.folder().join(name);
        mp3(&path, track, title, length);
        track_files::record(storage, *track_id, &path, QualityTier::Mp3_320).await;
        paths.push(path);
    }
    paths
}

async fn adopt(storage: &Storage, album: &Album, files: &[PathBuf]) {
    let (bus, _dispatch) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .adopt_album_in_place(album, files, at(5_000))
        .await
        .expect("adopt in place");
}

async fn import(storage: &Storage, album: &Album, release: &Path) -> Vec<MusicImportOutcome> {
    let client = FakeDownloadClient::completed(DOWNLOAD, ALBUM, release.to_path_buf());
    let (bus, _dispatch) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            DOWNLOAD,
            &AlbumMatchHint {
                album_id: Some(album.id),
                grab_id: None,
            },
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("the import runs")
}

#[tokio::test]
async fn in_the_adopt_an_instrumental_takes_the_track_crediting_its_remixer() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &EDITION).await;
    let mut unit = held(&storage, &library).await;
    let instrumental = library.folder().join(INSTRUMENTAL_FILE);
    mp3(&instrumental, 5, INSTRUMENTAL_TITLE, INSTRUMENTAL_MS);
    unit.push(instrumental.clone());

    adopt(&storage, &library.album, &unit).await;

    assert_eq!(
        (vec![instrumental.display().to_string()], true, true),
        (
            track_files::recorded(&storage, library.tracks[4]).await,
            instrumental.exists(),
            unit.iter().all(|path| path.exists()),
        ),
        "the fifth file lands on 'Warm & Easy (Leo Zero Instrumental)' where it lies, and \
         every file of the folder stays",
    );
}

#[tokio::test]
async fn in_the_adopt_an_instrumental_never_takes_a_remix_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let mut edition = EDITION;
    edition[4].0 = "Warm & Easy (Leo Zero Remix)";
    let library = library(&storage, &edition).await;
    let mut unit = held(&storage, &library).await;
    let instrumental = library.folder().join(INSTRUMENTAL_FILE);
    mp3(&instrumental, 5, INSTRUMENTAL_TITLE, INSTRUMENTAL_MS);
    unit.push(instrumental.clone());

    adopt(&storage, &library.album, &unit).await;

    assert_eq!(
        (Vec::<String>::new(), true),
        (
            track_files::recorded(&storage, library.tracks[4]).await,
            instrumental.exists()
        ),
        "the track names a remix the file does not, so it stays empty and the file stays put",
    );
}

#[tokio::test]
async fn a_download_of_the_instrumental_lands_on_the_track_crediting_its_remixer() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &EDITION).await;
    held(&storage, &library).await;
    let downloads = TempDir::new().expect("downloads");
    let release = downloads
        .path()
        .join("The 2 Bears - Warm & Easy (2012) [MP3 320]");
    mp3(
        &release.join(INSTRUMENTAL_FILE),
        5,
        INSTRUMENTAL_TITLE,
        INSTRUMENTAL_MS,
    );

    let outcomes = import(&storage, &library.album, &release).await;

    assert_eq!(
        (
            true,
            vec![
                library
                    .folder()
                    .join("05 - Warm & Easy (Leo Zero Instrumental).mp3")
                    .display()
                    .to_string()
            ],
        ),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            track_files::recorded(&storage, library.tracks[4]).await,
        ),
        "the download's file lands on the fifth track in the album's folder",
    );
}

struct CreditedAlike {
    track: (&'static str, i64),
    file: (&'static str, u64),
}

const CREDITED_ALIKE: [CreditedAlike; 3] = [
    CreditedAlike {
        track: ("Sabor Tropical (DJ Sabo ft. Dario Boente Remix)", 416_418),
        file: ("Sabor Tropical (DJ Sabo Feat Dario Boente Remix)", 416_470),
    },
    CreditedAlike {
        track: (
            "Sabor Tropical (DJ Sabo ft. Dario Boente Instrumental)",
            415_514,
        ),
        file: (
            "Sabor Tropical (DJ Sabo Feat Dario Boente Instrumental)",
            415_556,
        ),
    },
    CreditedAlike {
        track: ("Back 2 Love (Minx remix)", 354_495),
        file: ("Back 2 Love (DJ Minx Remix)", 354_534),
    },
];

// The library of `EDITION` with its first four tracks held and `fifth` as its fifth track.
async fn missing_its_fifth(storage: &Storage, fifth: (&str, i64)) -> Library {
    let mut edition: Vec<(&str, i64)> = EDITION.to_vec();
    edition[4] = fifth;
    let library = library(storage, &edition).await;
    held(storage, &library).await;
    library
}

#[tokio::test]
async fn a_download_crediting_the_remixer_in_other_words_lands_on_its_track() {
    for CreditedAlike {
        track,
        file: (title, length),
    } in CREDITED_ALIKE
    {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = missing_its_fifth(&storage, track).await;
        let downloads = TempDir::new().expect("downloads");
        let release = downloads.path().join("release");
        mp3(&release.join("05.mp3"), 5, title, length);

        import(&storage, &library.album, &release).await;

        assert_eq!(
            vec![
                library
                    .folder()
                    .join(format!("05 - {}.mp3", track.0))
                    .display()
                    .to_string()
            ],
            track_files::recorded(&storage, library.tracks[4]).await,
            "{title:?} lands on {:?}",
            track.0,
        );
    }
}

#[tokio::test]
async fn a_rescan_records_a_file_crediting_the_remixer_in_other_words_where_it_lies() {
    for CreditedAlike {
        track,
        file: (title, length),
    } in CREDITED_ALIKE
    {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = missing_its_fifth(&storage, track).await;
        let file = library.folder().join(format!("05 - {}.mp3", track.0));
        mp3(&file, 5, title, length);

        cider_import::rescan_album(&storage, library.album.id, at(5_000))
            .await
            .expect("rescan");

        assert_eq!(
            vec![file.display().to_string()],
            track_files::recorded(&storage, library.tracks[4]).await,
            "{title:?} is recorded on {:?}",
            track.0,
        );
    }
}

#[tokio::test]
async fn a_remix_never_lands_on_the_instrumental_credited_alike() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = missing_its_fifth(
        &storage,
        (
            "Sabor Tropical (DJ Sabo Feat Dario Boente Instrumental)",
            416_470,
        ),
    )
    .await;
    let downloads = TempDir::new().expect("downloads");
    let release = downloads.path().join("release");
    mp3(
        &release.join("05.mp3"),
        5,
        "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)",
        416_470,
    );

    import(&storage, &library.album, &release).await;

    assert_eq!(
        Vec::<String>::new(),
        track_files::recorded(&storage, library.tracks[4]).await,
        "the instrumental's track stays empty, number and length agreeing or not",
    );
}

const LINKIN_PARK: &str = "Linkin Park";
const LINKIN_PARK_MB: &str = "f59c5520-5f46-4d2c-b2c4-822eabf53419";
const FAN_EDIT: &str = "Hybrid Theory";
const FAN_EDIT_RG: &str = "43091de5-04b6-46e6-b181-b457694f4ce0";
const FAN_PAPERCUT: &str = "297d21b5-dac3-421b-9add-bd26d5736e05";
const STUDIO_PAPERCUT: &str = "9aa621e1-46f2-4c91-8111-741583985612";
const FAN_STEP: &str = "6b0a3a6c-3b5e-4f4e-9f3a-4b8f3c2a1d10";
const GRABBED: &str = "hash-hybrid-theory";
const PAPERCUT_MS: i64 = 282_485;
const STUDIO_PAPERCUT_MS: u64 = 184_200;

// The 2023 fan reedit album: its own recordings, the last track storing no
// length.
const FAN_TRACKS: [(&str, Option<i64>, Option<&str>); 11] = [
    ("Papercut", Some(PAPERCUT_MS), Some(FAN_PAPERCUT)),
    ("One Step Closer", Some(320_453), Some(FAN_STEP)),
    ("With You", Some(230_000), None),
    ("Points of Authority", Some(200_168), None),
    ("Crawling", Some(240_000), None),
    ("Runaway", Some(210_000), None),
    ("By Myself", Some(215_000), None),
    ("In the End", Some(231_605), None),
    ("A Place for My Head", Some(205_000), None),
    ("Forgotten", Some(194_000), None),
    ("Cure for the Itch", None, None),
];

async fn fan_edit(storage: &Storage, root: &Path) -> (Album, Vec<i64>) {
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root,
            profile: Profile::Seeded,
            metadata: MetadataProfile::FirstListed,
            name: LINKIN_PARK,
            sort_name: LINKIN_PARK,
            mb_id: Some(LINKIN_PARK_MB),
        },
    )
    .await;
    let tracks: Vec<TrackSpec<'_>> = (1..)
        .zip(FAN_TRACKS)
        .map(|(number, (title, length_ms, recording))| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms,
            recording,
        })
        .collect();
    let seeded = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: FAN_EDIT,
            mb_id: Some(FAN_EDIT_RG),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            tracks: &tracks,
        },
    )
    .await;
    (
        seeded.album,
        seeded.tracks.iter().map(|track| track.id).collect(),
    )
}

// One FLAC of the download: its number, title, length and release-group tag.
struct Grabbed<'file> {
    name: &'file str,
    track: u32,
    title: &'file str,
    length_ms: Option<u64>,
    release_group: Option<&'file str>,
}

fn write_grabbed(folder: &Path, file: &Grabbed<'_>) -> PathBuf {
    let path = folder.join(file.name);
    media_files::write_tagged_flac(
        &path,
        file.length_ms.map(Duration::from_millis),
        &AudioTags {
            track: Some(file.track),
            title: Some(file.title),
            album: Some(FAN_EDIT),
            album_artist: Some(LINKIN_PARK),
            release_group: file.release_group,
            ..AudioTags::default()
        },
    );
    path
}

fn papercut(length_ms: Option<u64>) -> Grabbed<'static> {
    Grabbed {
        name: "01 Papercut.flac",
        track: 1,
        title: "Papercut",
        length_ms,
        release_group: None,
    }
}

// A downloads folder holding `files`, kept alive by the returned `TempDir`.
fn grabbed_release(files: &[Grabbed<'_>]) -> (TempDir, PathBuf) {
    let downloads = TempDir::new().expect("downloads");
    let release = downloads
        .path()
        .join("Linkin Park - Hybrid Theory (2000) [FLAC]");
    std::fs::create_dir_all(&release).expect("mkdir release");
    for file in files {
        write_grabbed(&release, file);
    }
    (downloads, release)
}

async fn import_grabbed(
    storage: &Storage,
    album: &Album,
    release: &Path,
    listings: Listings<'_>,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    let client = FakeDownloadClient::completed(GRABBED, FAN_EDIT, release.to_path_buf());
    let (bus, _dispatch) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            GRABBED,
            &AlbumMatchHint {
                album_id: Some(album.id),
                grab_id: None,
            },
            listings,
            at(5_000),
        )
        .await
}

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("fixture mbid")
}

fn listing(number: u16, title: &str, recording: &str, length_ms: Option<i64>) -> TrackMetadata {
    TrackMetadata {
        mb_id: Some(mbid(recording)),
        disc_number: 1,
        track_number: number,
        title: title.to_owned(),
        artist_credit: LINKIN_PARK.to_owned(),
        duration_ms: length_ms,
    }
}

// MusicBrainz as it lists the fan reedit: Papercut on its one release, at its
// stored length alone.
fn fan_listings() -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new()
        .with_release_group_listings(
            &mbid(FAN_EDIT_RG),
            vec![
                listing(1, "Papercut", FAN_PAPERCUT, Some(PAPERCUT_MS)),
                listing(2, "One Step Closer", FAN_STEP, Some(320_453)),
            ],
        )
        .with_recording_listed_lengths(&mbid(FAN_PAPERCUT), vec![PAPERCUT_MS])
        .with_recording_listed_lengths(&mbid(FAN_STEP), vec![320_453])
}

fn length_refused(outcome: &MusicImportOutcome) -> Option<(i64, i64)> {
    match outcome {
        MusicImportOutcome::LengthRefused {
            file_ms, track_ms, ..
        } => Some((*file_ms, *track_ms)),
        _ => None,
    }
}

#[tokio::test]
async fn a_grabbed_file_far_from_every_listed_length_of_its_track_lands_nowhere() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[papercut(Some(STUDIO_PAPERCUT_MS))]);
    let listings = fan_listings();

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (vec![Some((184_200, PAPERCUT_MS))], Vec::<String>::new()),
        (
            outcomes.iter().map(length_refused).collect::<Vec<_>>(),
            track_files::recorded(&storage, tracks[0]).await,
        ),
        "the studio Papercut, 184.2 s against the reedit's 282.5 s, lands nowhere",
    );
}

#[tokio::test]
async fn a_grabbed_file_within_ten_seconds_of_its_stored_length_lands_without_asking() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[papercut(Some(292_000))]);
    let listings = fan_listings();

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (true, 1, 0, 0),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            track_files::recorded(&storage, tracks[0]).await.len(),
            listings.calls(MusicCall::ReleaseGroupListings),
            listings.calls(MusicCall::RecordingListedLengths),
        ),
        "9.5 s off the stored length lands, and MusicBrainz is not asked",
    );
}

#[tokio::test]
async fn a_grabbed_file_within_ten_seconds_of_another_listing_of_its_recording_lands() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[papercut(Some(STUDIO_PAPERCUT_MS))]);
    let listings = fan_listings()
        .with_recording_listed_lengths(&mbid(FAN_PAPERCUT), vec![PAPERCUT_MS, 186_000]);

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (true, 1),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            track_files::recorded(&storage, tracks[0]).await.len(),
        ),
        "the recording's other release lists 186.0 s, within 10 s of the file",
    );
}

#[tokio::test]
async fn a_grabbed_file_within_ten_seconds_of_its_slot_on_another_edition_lands() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[papercut(Some(STUDIO_PAPERCUT_MS))]);
    let listings = fan_listings().with_release_group_listings(
        &mbid(FAN_EDIT_RG),
        vec![
            listing(1, "Papercut", FAN_PAPERCUT, Some(PAPERCUT_MS)),
            listing(1, "Papercut", STUDIO_PAPERCUT, Some(185_000)),
        ],
    );

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (true, 1, 0),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            track_files::recorded(&storage, tracks[0]).await.len(),
            listings.calls(MusicCall::RecordingListedLengths),
        ),
        "another edition of the album lists its first track 'Papercut' at 185.0 s, so the \
         file lands and the recording is not asked",
    );
}

#[tokio::test]
async fn a_grabbed_file_or_track_of_unknown_length_lands_as_before() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[
        papercut(None),
        Grabbed {
            name: "11 Cure for the Itch.flac",
            track: 11,
            title: "Cure for the Itch",
            length_ms: Some(999_000),
            release_group: None,
        },
    ]);

    let outcomes = import_grabbed(&storage, &album, &release, Listings::StoredOnly)
        .await
        .expect("the import runs");

    assert_eq!(
        (true, 1, 1),
        (
            outcomes
                .iter()
                .all(|outcome| matches!(outcome, MusicImportOutcome::Imported { .. })),
            track_files::recorded(&storage, tracks[0]).await.len(),
            track_files::recorded(&storage, tracks[10]).await.len(),
        ),
        "a file of no stated length, and a track storing none, land as before",
    );
}

#[tokio::test]
async fn an_untagged_file_far_from_its_track_is_refused_at_its_own_number() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[]);
    std::fs::write(
        release.join("01 - Points of Authority.flac"),
        media_files::flac(Duration::from_secs(365), 16, 44_100).expect("a FLAC stream"),
    )
    .expect("write the untagged file");

    let outcomes = import_grabbed(&storage, &album, &release, Listings::StoredOnly)
        .await
        .expect("the import runs");

    assert_eq!(
        (vec![Some((365_000, PAPERCUT_MS))], Vec::<String>::new()),
        (
            outcomes.iter().map(length_refused).collect::<Vec<_>>(),
            track_files::recorded(&storage, tracks[0]).await,
        ),
        "a file with no tags is judged by the length its stream states, like a tagged one",
    );
}

#[tokio::test]
async fn a_swapped_pair_of_grabbed_files_lands_neither() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[
        papercut(Some(320_450)),
        Grabbed {
            name: "02 One Step Closer.flac",
            track: 2,
            title: "One Step Closer",
            length_ms: Some(282_480),
            release_group: None,
        },
    ]);
    let listings = fan_listings();

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (
            vec![Some((320_450, PAPERCUT_MS)), Some((282_480, 320_453))],
            0,
            0
        ),
        (
            outcomes.iter().map(length_refused).collect::<Vec<_>>(),
            track_files::recorded(&storage, tracks[0]).await.len(),
            track_files::recorded(&storage, tracks[1]).await.len(),
        ),
        "each file holds the other's length, so neither lands",
    );
}

#[tokio::test]
async fn a_file_tagged_with_the_albums_release_group_is_refused_on_its_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[Grabbed {
        release_group: Some(FAN_EDIT_RG),
        ..papercut(Some(STUDIO_PAPERCUT_MS))
    }]);
    let listings = fan_listings();

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (vec![Some((184_200, PAPERCUT_MS))], 0),
        (
            outcomes.iter().map(length_refused).collect::<Vec<_>>(),
            track_files::recorded(&storage, tracks[0]).await.len(),
        ),
        "the album's own release-group tag places the file by its number alone, and its \
         length still refuses it",
    );
}

#[tokio::test]
async fn a_measured_downloads_file_is_refused_on_its_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let names: Vec<String> = (2..=10).map(|number| format!("{number:02}.flac")).collect();
    let mut files: Vec<Grabbed<'_>> = (2_u32..)
        .zip(FAN_TRACKS.iter().skip(1))
        .zip(&names)
        .map(|((track, (title, length_ms, _)), name)| Grabbed {
            name,
            track,
            title,
            length_ms: length_ms.and_then(|ms| u64::try_from(ms).ok()),
            release_group: None,
        })
        .collect();
    files.push(Grabbed {
        name: "01.flac",
        track: 1,
        title: "Track 01",
        length_ms: Some(STUDIO_PAPERCUT_MS),
        release_group: None,
    });
    let (_downloads, release) = grabbed_release(&files);
    let listings = fan_listings();

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (vec![Some((184_200, PAPERCUT_MS))], 0, 9),
        (
            outcomes
                .iter()
                .filter_map(length_refused)
                .map(Some)
                .collect::<Vec<_>>(),
            track_files::recorded(&storage, tracks[0]).await.len(),
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, MusicImportOutcome::Imported { .. }))
                .count(),
        ),
        "nine files agreeing with their tracks' lengths would place the tenth at its number, \
         and its length refuses it",
    );
}

#[tokio::test]
async fn a_refused_claim_leaves_its_track_to_a_rival_copy_of_its_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[
        papercut(Some(STUDIO_PAPERCUT_MS)),
        Grabbed {
            name: "01 Papercut (Remastered).flac",
            track: 1,
            title: "Papercut (Remastered)",
            length_ms: Some(282_000),
            release_group: None,
        },
    ]);
    let listings = fan_listings();

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("the import runs");

    assert_eq!(
        (1, 1, 1),
        (
            outcomes.iter().filter_map(length_refused).count(),
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, MusicImportOutcome::Imported { .. }))
                .count(),
            track_files::recorded(&storage, tracks[0]).await.len(),
        ),
        "the title as written is refused on its length, so the decorated copy of the track's \
         length no longer yields to it",
    );
}

#[tokio::test]
async fn a_busy_musicbrainz_fails_the_import_and_lands_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[
        papercut(Some(STUDIO_PAPERCUT_MS)),
        Grabbed {
            name: "03 With You.flac",
            track: 3,
            title: "With You",
            length_ms: Some(230_000),
            release_group: None,
        },
    ]);
    let listings =
        fan_listings().failing(MusicCall::ReleaseGroupListings, FakeFailure::RateLimited);

    let err = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect_err("a busy MusicBrainz fails the import");

    assert_eq!(
        (true, 0, 0),
        (
            matches!(err, ImportError::Metadata(MetadataError::RateLimited)),
            track_files::recorded(&storage, tracks[0]).await.len(),
            track_files::recorded(&storage, tracks[2]).await.len(),
        ),
        "the import fails as rate limited and lands nothing, the agreeing file included: {err}",
    );
}

#[tokio::test]
async fn a_malformed_answer_judges_on_the_other_listings() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let (_downloads, release) = grabbed_release(&[papercut(Some(STUDIO_PAPERCUT_MS))]);
    let listings = fan_listings()
        .with_recording_listed_lengths(&mbid(FAN_PAPERCUT), vec![PAPERCUT_MS, 186_000])
        .failing(
            MusicCall::ReleaseGroupListings,
            FakeFailure::Malformed("not a browse".to_owned()),
        );

    let outcomes = import_grabbed(&storage, &album, &release, Listings::Ask(&listings))
        .await
        .expect("a malformed answer does not fail the import");

    assert_eq!(
        (true, 1),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            track_files::recorded(&storage, tracks[0]).await.len(),
        ),
        "the release group's answer reads as no listing, and the recording's 186.0 s lands it",
    );
}

#[tokio::test]
async fn rescan_album_records_a_file_at_its_own_number_whatever_its_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let folder = root.path().join(LINKIN_PARK).join(FAN_EDIT);
    std::fs::create_dir_all(&folder).expect("mkdir album folder");
    let file = write_grabbed(&folder, &papercut(Some(STUDIO_PAPERCUT_MS)));

    cider_import::rescan_album(&storage, album.id, at(5_000))
        .await
        .expect("rescan");

    assert_eq!(
        vec![file.display().to_string()],
        track_files::recorded(&storage, tracks[0]).await,
        "the operator's rescan records the far file as before",
    );
}

#[tokio::test]
async fn the_adopt_records_a_file_at_its_own_number_whatever_its_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let (album, tracks) = fan_edit(&storage, root.path()).await;
    let folder = root.path().join(LINKIN_PARK).join(FAN_EDIT);
    std::fs::create_dir_all(&folder).expect("mkdir album folder");
    let file = write_grabbed(&folder, &papercut(Some(STUDIO_PAPERCUT_MS)));

    adopt(&storage, &album, std::slice::from_ref(&file)).await;

    assert_eq!(
        vec![file.display().to_string()],
        track_files::recorded(&storage, tracks[0]).await,
        "the library scan's adopt records the far file as before",
    );
}

const SIMPLE_THINGS_RG: &str = "7cda193a-7284-309a-bc05-df04de833030";
const LIKUFANELE: &str = "9bc206cc-b373-4099-99b0-82b7ec8d573c";

#[tokio::test]
async fn a_real_listing_page_lands_a_file_at_its_slot_on_another_edition() {
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let artist_id = music::seed_artist(
        &storage,
        ArtistSpec {
            root: root.path(),
            profile: Profile::Seeded,
            metadata: MetadataProfile::FirstListed,
            name: "Zero 7",
            sort_name: "Zero 7",
            mb_id: Some("1fc2a9da-2ef5-4e1a-a1d6-2c3c24b3e4c2"),
        },
    )
    .await;
    let titles: Vec<String> = (1..=10).map(|number| format!("Track {number}")).collect();
    let mut specs: Vec<TrackSpec<'_>> = (1..)
        .zip(&titles)
        .map(|(number, title)| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms: Some(300_000),
            recording: None,
        })
        .collect();
    specs.push(TrackSpec {
        disc: 1,
        number: 11,
        title: "Likufanele",
        length_ms: Some(384_106),
        recording: Some(LIKUFANELE),
    });
    let seeded = music::seed_album(
        &storage,
        artist_id,
        &AlbumSpec {
            title: "Simple Things",
            mb_id: Some(SIMPLE_THINGS_RG),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            tracks: &specs,
        },
    )
    .await;
    let server = MockServer::start().await;
    let page = std::fs::read_to_string(format!(
        "{}/tests/fixtures/musicbrainz/simple-things-listings.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("the listing page reads");
    Mock::given(method("GET"))
        .and(path("/ws/2/release"))
        .and(query_param("release-group", SIMPLE_THINGS_RG))
        .and(query_param("inc", "recordings"))
        .respond_with(ResponseTemplate::new(200).set_body_string(page))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/recording/{LIKUFANELE}")))
        .respond_with(ResponseTemplate::new(404))
        .expect(0)
        .mount(&server)
        .await;
    let provider = MusicBrainzProvider::create(
        MusicBrainzConfig::new("cider-test ( test@example.com )".to_owned())
            .expect("config")
            .with_base_url(BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("base url")),
    )
    .expect("provider builds");
    let downloads = TempDir::new().expect("downloads");
    let release = downloads.path().join("Zero 7 - Simple Things");
    std::fs::create_dir_all(&release).expect("mkdir release");
    media_files::write_tagged_flac(
        &release.join("11 Likufanele.flac"),
        Some(Duration::from_millis(371_400)),
        &AudioTags {
            track: Some(11),
            title: Some("Likufanele"),
            ..AudioTags::default()
        },
    );

    let outcomes = import_grabbed(&storage, &seeded.album, &release, Listings::Ask(&provider))
        .await
        .expect("the import runs");

    assert_eq!(
        (true, 1),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            track_files::recorded(&storage, seeded.tracks[10].id)
                .await
                .len(),
        ),
        "the CD edition lists 'Likufanele' at 1-11 as another recording of 371.4 s, beside a \
         vinyl `A1` and tracks of no length, so the 371.4 s file lands 12.7 s from the stored \
         length",
    );
}
