use std::sync::Arc;

use cider_api::music_routes::port::ArtistLibrary as _;
use cider_core::{MbId, TrackMetadata};
use cider_storage::test_util::at;
use cider_storage::{ActivitySubject, AlbumUpdate, NewTrack};
use cider_test_support::fake_music_metadata::MusicCall;
use cider_test_support::{FakeDownloadClient, FakeFailure, FakeMusicMetadataProvider};
use tokio::time::Instant;

use super::super::{MusicAcquisition, music_search_once};
use super::item::{
    Library, Row, library, partly_filled, pigs_name, row, slskd_answering, soulseek_fake,
};
use super::{failed_track_rows, no_clients, seed_soulseek_indexer};
use crate::acquire::shared::test::capture;
use crate::acquire::strategy::MediaAcquisition as _;
use crate::acquire::test_support::{dialling_cache, no_throttle};
use crate::music::MusicCollaborators;
use crate::music::fill::HeldChange;
use crate::music::test::{ALBUM_RG, collaborators_with, quiet_bus, write_plain_flac};

const FOLDER: &str = "Music/Pink Floyd/Animals [FLAC]";
const RECORDING: &str = "297d21b5-dac3-421b-9add-bd26d5736e05";
// The length the album's tracks store.
const STORED_SECS: u32 = 200;
const STORED_MS: i64 = 200_000;
const FAR_SECS: u32 = 258;

#[derive(Debug, PartialEq, Eq)]
struct Pass {
    enqueued: Vec<String>,
    outcome: Option<&'static str>,
}

impl Pass {
    fn grabs(title: &str) -> Self {
        Self {
            enqueued: vec![title.to_owned()],
            outcome: Some("grabbed"),
        }
    }

    const fn refuses_every_folder() -> Self {
        Self {
            enqueued: Vec::new(),
            outcome: Some("all_refused"),
        }
    }
}

// Pigs, the song the album misses, as the library stores it.
#[derive(Clone, Copy)]
struct Pigs {
    disc: u16,
    number: u16,
    length_ms: Option<i64>,
}

const SECOND: Pigs = Pigs {
    disc: 1,
    number: 2,
    length_ms: Some(STORED_MS),
};

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("a fixture mbid")
}

fn stating(folder: &str, name: &str, length_secs: Option<u32>) -> Row {
    Row {
        length_secs,
        ..row(folder, name)
    }
}

fn animals_with(name: &str, length_secs: Option<u32>) -> Vec<Row> {
    vec![
        row(FOLDER, "01 - Dogs.flac"),
        stating(FOLDER, name, length_secs),
    ]
}

// Every release of the album lists Pigs at the stored length.
fn musicbrainz() -> FakeMusicMetadataProvider {
    listing(&[STORED_MS])
}

// The album's releases and Pigs' recording list it at each of `pigs_ms`.
fn listing(pigs_ms: &[i64]) -> FakeMusicMetadataProvider {
    let listed = pigs_ms.iter().map(|length_ms| TrackMetadata {
        mb_id: None,
        disc_number: 1,
        track_number: 2,
        title: "Pigs".to_owned(),
        artist_credit: "Pink Floyd".to_owned(),
        duration_ms: Some(*length_ms),
    });
    FakeMusicMetadataProvider::new()
        .with_release_group_listings(&mbid(ALBUM_RG), listed.collect())
        .with_recording_listed_lengths(&mbid(RECORDING), pigs_ms.to_vec())
}

async fn animals_missing(lib: &Library, pigs: Pigs) -> (i64, i64) {
    let (album_id, _tracks) = partly_filled(&lib.storage, lib.root.path(), &["Dogs"], 1).await;
    let track = lib
        .storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: Some(mbid(RECORDING)),
            disc_number: pigs.disc,
            track_number: pigs.number,
            title: "Pigs".to_owned(),
            duration_ms: pigs.length_ms,
        })
        .await
        .expect("the missing song");
    (album_id, track.id)
}

fn asking(lib: &Library, provider: FakeMusicMetadataProvider) -> Arc<MusicCollaborators> {
    let (bus, _dispatcher) = quiet_bus();
    Arc::new(collaborators_with(
        &lib.storage,
        provider,
        bus,
        dialling_cache(),
    ))
}

async fn one_pass(
    lib: &Library,
    album_id: i64,
    collaborators: &Arc<MusicCollaborators>,
    rows: &[Row],
) -> Pass {
    let slskd = slskd_answering(rows).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    music_search_once(
        collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;
    Pass {
        enqueued: client.last_enqueued_title().into_iter().collect(),
        outcome: lib
            .storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads")
            .map(|stored| stored.outcome.reason().as_str()),
    }
}

// One search of an album that holds Dogs and misses `pigs`, slskd answering
// `rows` and MusicBrainz as `provider`.
async fn searched(pigs: Pigs, rows: &[Row], provider: FakeMusicMetadataProvider) -> Pass {
    let lib = library().await;
    let (album_id, _track) = animals_missing(&lib, pigs).await;
    let pass = one_pass(&lib, album_id, &asking(&lib, provider), rows).await;
    lib.storage.close().await;
    pass
}

#[tokio::test]
async fn no_folder_is_grabbed_while_every_copy_of_the_missing_song_has_another_length() {
    let lib = library().await;
    let (album_id, track_id) = animals_missing(&lib, SECOND).await;
    let provider = musicbrainz();
    let collaborators = asking(&lib, provider.clone());

    let pass = one_pass(
        &lib,
        album_id,
        &collaborators,
        &[
            row("Music/Animals", "01 - Dogs.flac"),
            stating("Music/Animals", "02 - Pigs.flac", Some(FAR_SECS)),
            row("Music/Pink Floyd - Animals", "01 - Dogs.flac"),
            stating(
                "Music/Pink Floyd - Animals",
                "02 - Pigs.flac",
                Some(FAR_SECS + 1),
            ),
        ],
    )
    .await;

    assert_eq!(
        (Pass::refuses_every_folder(), 0, 1),
        (
            pass,
            failed_track_rows(&lib.storage, track_id).await,
            provider.calls(MusicCall::ReleaseGroupListings),
        ),
        "neither folder is downloaded, the empty search is no failure, and the two folders \
         cost one question about the album",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn the_import_s_ten_seconds_and_one_for_the_whole_second_stated_decide() {
    let mut seen = Vec::new();
    for secs in [188, 189, 211, 212] {
        let rows = animals_with("02 - Pigs.flac", Some(secs));
        seen.push(searched(SECOND, &rows, musicbrainz()).await);
    }

    assert_eq!(
        vec![
            Pass::refuses_every_folder(),
            Pass::grabs("Animals [FLAC]"),
            Pass::grabs("Animals [FLAC]"),
            Pass::refuses_every_folder(),
        ],
        seen,
        "against {STORED_SECS} s, 11 s either way is grabbed and 12 s is not",
    );
}

#[tokio::test]
async fn a_folder_is_grabbed_unless_the_import_is_sure_to_refuse_its_song() {
    let far = || animals_with("02 - Pigs.flac", Some(FAR_SECS));
    let unanswering =
        |call| listing(&[STORED_MS]).failing(call, FakeFailure::Unreachable("busy".to_owned()));
    let cases = [
        (
            "another edition lists the length",
            SECOND,
            far(),
            listing(&[STORED_MS, i64::from(FAR_SECS) * 1_000]),
        ),
        (
            "only the recording lists the length",
            SECOND,
            far(),
            musicbrainz()
                .with_recording_listed_lengths(&mbid(RECORDING), vec![i64::from(FAR_SECS) * 1_000]),
        ),
        (
            "the peer states no length",
            SECOND,
            animals_with("02 - Pigs.flac", None),
            musicbrainz(),
        ),
        (
            "the peer states a length of nothing",
            SECOND,
            animals_with("02 - Pigs.flac", Some(0)),
            musicbrainz(),
        ),
        (
            "the song stores no length",
            Pigs {
                length_ms: None,
                ..SECOND
            },
            far(),
            musicbrainz(),
        ),
        (
            "the name has no number",
            SECOND,
            animals_with("Pigs.flac", Some(FAR_SECS)),
            musicbrainz(),
        ),
        (
            "the name has another number",
            SECOND,
            animals_with("07 - Pigs.flac", Some(FAR_SECS)),
            musicbrainz(),
        ),
        (
            "the name has another song's number",
            SECOND,
            animals_with("01 - Pigs.flac", Some(FAR_SECS)),
            musicbrainz(),
        ),
        (
            "MusicBrainz does not answer for the album",
            SECOND,
            far(),
            unanswering(MusicCall::ReleaseGroupListings),
        ),
        (
            "MusicBrainz does not answer for the recording",
            SECOND,
            far(),
            unanswering(MusicCall::RecordingListedLengths),
        ),
    ];

    for (case, pigs, rows, provider) in cases {
        assert_eq!(
            Pass::grabs("Animals [FLAC]"),
            searched(pigs, &rows, provider).await,
            "{case}: the folder is downloaded as before",
        );
    }
}

#[tokio::test]
async fn a_song_s_disc_is_read_from_the_folder_holding_its_file() {
    let on_disc_two = Pigs {
        disc: 2,
        number: 1,
        length_ms: Some(STORED_MS),
    };
    let discs = |pigs_folder: &str| {
        vec![
            row(&format!("{FOLDER}/CD1"), "01 - Dogs.flac"),
            stating(
                &format!("{FOLDER}/{pigs_folder}"),
                "01 - Pigs.flac",
                Some(FAR_SECS),
            ),
        ]
    };

    assert_eq!(
        [Pass::refuses_every_folder(), Pass::grabs("Animals [FLAC]"),],
        [
            searched(on_disc_two, &discs("CD2"), musicbrainz()).await,
            searched(on_disc_two, &discs("CD3"), musicbrainz()).await,
        ],
        "disc 2's first song is judged in the second disc's folder alone",
    );
}

#[tokio::test]
async fn a_folder_with_one_missing_song_that_fits_is_grabbed() {
    let lib = library().await;
    let (album_id, _track) = animals_missing(&lib, SECOND).await;
    lib.storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 3,
            title: "Sheep".to_owned(),
            duration_ms: Some(STORED_MS),
        })
        .await
        .expect("a second missing song");
    let mut rows = animals_with("02 - Pigs.flac", Some(FAR_SECS));
    rows.push(row(FOLDER, "03 - Sheep.flac"));

    let pass = one_pass(&lib, album_id, &asking(&lib, musicbrainz()), &rows).await;

    assert_eq!(
        Pass::grabs("Animals [FLAC]"),
        pass,
        "Sheep fits, so the folder that brings it is downloaded though its Pigs cannot land",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_folder_whose_songs_are_held_or_too_long_is_not_grabbed_nor_noted_as_held() {
    let lib = library().await;
    let (album_id, _track) = animals_missing(&lib, SECOND).await;
    lib.storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 3,
            title: "Sheep".to_owned(),
            duration_ms: Some(STORED_MS),
        })
        .await
        .expect("a second missing song");
    let holder = pigs_name(lib.root.path()).with_file_name("03 - Sheep.flac");
    std::fs::create_dir_all(holder.parent().expect("the album folder")).expect("mkdir");
    write_plain_flac(&holder, 3, "Sheep from another album");
    let mut rows = animals_with("02 - Pigs.flac", Some(FAR_SECS));
    rows.push(row(FOLDER, "03 - Sheep.flac"));
    let collaborators = asking(&lib, musicbrainz());

    let pass = one_pass(&lib, album_id, &collaborators, &rows).await;
    let album = lib
        .storage
        .albums()
        .by_id(album_id)
        .await
        .expect("the album reads")
        .expect("the album");

    assert_eq!(
        (Pass::refuses_every_folder(), HeldChange::Unchanged),
        (pass, collaborators.held_names().note_album(&album, None)),
        "Sheep's name is held and Pigs is too long; the album was never noted as held, since \
         Pigs' name is free",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_name_that_is_free_again_is_not_said_to_bring_a_refused_folder_back() {
    let capture = capture();
    let lib = library().await;
    let (album_id, _track) = animals_missing(&lib, SECOND).await;
    let slskd = slskd_answering(&animals_with("02 - Pigs.flac", Some(FAR_SECS))).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = asking(&lib, musicbrainz());
    let strategy = MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = lib
        .storage
        .artists()
        .list()
        .await
        .expect("the artists read");
    let subs = strategy
        .plan(&artist[0], at(10_000))
        .await
        .expect("the artist plans");
    let folders = collaborators
        .search_album(artist[0].id, album_id)
        .await
        .expect("the release list")
        .releases;
    let holder = pigs_name(lib.root.path());
    std::fs::create_dir_all(holder.parent().expect("the album folder")).expect("mkdir");
    write_plain_flac(&holder, 2, "Pigs from another album");

    let held = strategy
        .free_to_land(&subs[0], folders.clone(), None)
        .await
        .expect("the folders are judged");
    std::fs::remove_file(&holder).expect("the name is freed");
    let freed = strategy
        .free_to_land(&subs[0], folders, None)
        .await
        .expect("the folders are judged");

    let album = format!("album_id={album_id}");
    let free = [album.as_str(), "a name a missing track would take is free"];
    assert_eq!(
        (0, 0, true, false),
        (
            held.len(),
            freed.len(),
            capture.has_line_with(&free),
            capture.has_line_with(&[free[0], free[1], "takes an album's folders"]),
        ),
        "the folder stays passed over, now for its length, and the line about the name says no more",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn the_release_list_still_shows_a_folder_the_loop_passes_over() {
    let lib = library().await;
    let (album_id, _track) = animals_missing(&lib, SECOND).await;
    let slskd = slskd_answering(&animals_with("02 - Pigs.flac", Some(FAR_SECS))).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let artist_id = lib
        .storage
        .albums()
        .by_id(album_id)
        .await
        .expect("the album reads")
        .expect("the album")
        .artist_id;

    let offered: Vec<String> = asking(&lib, musicbrainz())
        .search_album(artist_id, album_id)
        .await
        .expect("the release list")
        .releases
        .into_iter()
        .map(|release| release.title)
        .collect();

    assert_eq!(
        vec!["Animals [FLAC]".to_owned()],
        offered,
        "a person may still pick the copy",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_musicbrainz_that_does_not_answer_in_the_search_s_time_keeps_the_folder() {
    let lib = library().await;
    let (album_id, _track) = animals_missing(&lib, SECOND).await;
    let slskd = slskd_answering(&animals_with("02 - Pigs.flac", Some(FAR_SECS))).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let never = musicbrainz().before_each_call(Arc::new(|_call| Box::pin(std::future::pending())));
    let collaborators = asking(&lib, never);
    let strategy = MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = lib
        .storage
        .artists()
        .list()
        .await
        .expect("the artists read");
    let subs = strategy
        .plan(&artist[0], at(10_000))
        .await
        .expect("the artist plans");
    let folders = collaborators
        .search_album(artist[0].id, album_id)
        .await
        .expect("the release list")
        .releases;

    let kept = strategy
        .free_to_land(&subs[0], folders.clone(), Some(Instant::now()))
        .await
        .expect("the folders are judged");

    assert_eq!(
        (1, folders),
        (kept.len(), kept),
        "a search with no time left waits for no length and passes over nothing",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn one_line_says_which_song_kept_an_album_s_folders_from_the_download() {
    const MARKER: &str = "MARK_animals_passed_over_for_a_length";
    let capture = capture();
    let lib = library().await;
    let (album_id, _track) = animals_missing(&lib, SECOND).await;
    lib.storage
        .albums()
        .update(
            album_id,
            &AlbumUpdate {
                title: Some(MARKER.to_owned()),
                ..AlbumUpdate::default()
            },
        )
        .await
        .expect("the album takes the marker");

    one_pass(
        &lib,
        album_id,
        &asking(&lib, musicbrainz()),
        &animals_with("02 - Pigs.flac", Some(FAR_SECS)),
    )
    .await;

    assert!(
        capture.has_line_with(&[
            "INFO",
            MARKER,
            "song=Pigs",
            "copy_secs=258",
            "track_ms=200000",
            "folders=1",
        ]),
        "the operator reads the album, the song, both lengths and how many folders",
    );
    lib.storage.close().await;
}
