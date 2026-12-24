use std::path::PathBuf;

use cider_storage::test_util::at;
use cider_storage::{ActivitySubject, MatcherVersion, NewTrackFile, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::tv_newznab_mock;

use super::super::music_search_once;
use super::item::{
    Library, failed_album_grab, folder_release_id, library, missing_album, partly_filled,
    pigs_name, row, slskd_answering, soulseek_fake,
};
use super::{
    RELEASE_MAGNET, RELEASE_TITLE, qbit_router, quiet_collaborators, seed_download_client,
    seed_indexer, seed_soulseek_indexer,
};
use crate::acquire::test_support::no_throttle;

const FLAC_FOLDER: &str = "Music/Pink Floyd/Animals [FLAC]";

async fn last_outcome(storage: &Storage, album_id: i64) -> Option<&'static str> {
    storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Album(album_id)])
        .await
        .expect("the outcome reads")
        .map(|stored| stored.outcome.reason().as_str())
}

async fn held_by_another_album(lib: &Library, album_id: i64) -> PathBuf {
    let holder = pigs_name(lib.root.path());
    std::fs::create_dir_all(holder.parent().expect("the album folder")).expect("mkdir");
    crate::music::test::write_plain_flac(&holder, 2, "Pigs from another album");
    let (_other_album, other_track) = missing_album(&lib.storage, album_id, "Meddle", "Pigs").await;
    lib.storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: other_track,
            path: holder.to_string_lossy().into_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(200),
            grab_id: None,
        })
        .await
        .expect("a row of the other album records the file");
    holder
}

async fn one_pass(lib: &Library, client: &FakeDownloadClient, at_secs: i64) {
    let collaborators = quiet_collaborators(&lib.storage);
    music_search_once(
        &collaborators,
        &soulseek_fake(client),
        no_throttle(),
        || at(at_secs),
    )
    .await;
}

#[tokio::test]
async fn a_folder_whose_missing_track_s_name_another_album_s_file_holds_is_not_grabbed() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    let holder = held_by_another_album(&lib, album_id).await;
    let slskd = slskd_answering(&[
        row(FLAC_FOLDER, "01 - Dogs.flac"),
        row(FLAC_FOLDER, "02 - Pigs.flac"),
        row("Music/Pink Floyd/Animals [CD]", "01 - Dogs.flac"),
        row("Music/Pink Floyd/Animals [CD]", "02 - Pigs.flac"),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let judged_id = folder_release_id(&lib.storage, &["Dogs", "Pigs"], "Animals [CD]").await;
    let judged = failed_album_grab(&lib.storage, album_id, judged_id).await;
    lib.storage
        .grab_history()
        .stamp_matcher_version_of(
            judged.id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("the running matcher's verdict");
    let client = FakeDownloadClient::new();

    one_pass(&lib, &client, 10_000).await;
    let while_held = (
        client.enqueued_count(),
        last_outcome(&lib.storage, album_id).await,
    );
    std::fs::remove_file(&holder).expect("the holder goes");
    one_pass(&lib, &client, 20_000).await;

    assert_eq!(
        (
            (0, Some("all_refused")),
            (1, Some("Animals [FLAC]".to_owned()))
        ),
        (
            while_held,
            (client.enqueued_count(), client.last_enqueued_title())
        ),
        "no album grab starts while every missing track's name is held, a judged folder \
         beside it, and the next pass once the name is free grabs the folder",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_unrecorded_file_at_the_name_holds_it_whether_or_not_its_stream_reads() {
    let mut seen = Vec::new();
    for readable in [true, false] {
        let lib = library().await;
        let (album_id, _tracks) =
            partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
        let holder = pigs_name(lib.root.path());
        std::fs::create_dir_all(holder.parent().expect("the album folder")).expect("mkdir");
        if readable {
            crate::music::test::write_plain_flac(&holder, 2, "Pigs from another album");
        } else {
            std::fs::write(&holder, b"a FLAC download stopped before its stream").expect("write");
        }
        let slskd = slskd_answering(&[
            row(FLAC_FOLDER, "01 - Dogs.flac"),
            row(FLAC_FOLDER, "02 - Pigs.flac"),
        ])
        .await;
        seed_soulseek_indexer(&lib.storage, &slskd).await;
        let client = FakeDownloadClient::new();

        one_pass(&lib, &client, 10_000).await;

        seen.push((
            readable,
            client.enqueued_count(),
            last_outcome(&lib.storage, album_id).await,
            holder.exists(),
        ));
        lib.storage.close().await;
    }

    assert_eq!(
        vec![
            (true, 0, Some("all_refused"), true),
            (false, 0, Some("all_refused"), true)
        ],
        seen,
        "the album import refuses any file at the name, so neither holder lets a grab start, \
         and each stays as it was",
    );
}

#[tokio::test]
async fn a_folder_with_one_free_missing_name_is_grabbed() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs", "Sheep"], 1).await;
    held_by_another_album(&lib, album_id).await;
    let slskd = slskd_answering(&[
        row(FLAC_FOLDER, "01 - Dogs.flac"),
        row(FLAC_FOLDER, "02 - Pigs.flac"),
        row(FLAC_FOLDER, "03 - Sheep.flac"),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();

    one_pass(&lib, &client, 10_000).await;

    assert_eq!(
        (1, Some("Animals [FLAC]".to_owned())),
        (client.enqueued_count(), client.last_enqueued_title()),
        "Sheep's name is free, so the folder that fills it is grabbed though Pigs' is held",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_folder_in_a_format_whose_name_is_free_is_grabbed() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    held_by_another_album(&lib, album_id).await;
    let slskd = slskd_answering(&[
        row("Music/Pink Floyd/Animals [MP3 320]", "01 - Dogs.mp3"),
        row("Music/Pink Floyd/Animals [MP3 320]", "02 - Pigs.mp3"),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();

    one_pass(&lib, &client, 10_000).await;

    assert_eq!(
        (1, Some("Animals [MP3 320]".to_owned())),
        (client.enqueued_count(), client.last_enqueued_title()),
        "an MP3 folder lands on `02 - Pigs.mp3`, which no file holds",
    );
    lib.storage.close().await;
}

// The import lands only the first of a track's twins, so this grab can land
// nothing for Pigs: a false keep the extension rule accepts, never a false drop.
#[tokio::test]
async fn a_folder_holding_the_track_in_a_second_format_is_grabbed() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    held_by_another_album(&lib, album_id).await;
    let slskd = slskd_answering(&[
        row(FLAC_FOLDER, "01 - Dogs.flac"),
        row(FLAC_FOLDER, "02 - Pigs.flac"),
        row(FLAC_FOLDER, "02 - Pigs.mp3"),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();

    one_pass(&lib, &client, 10_000).await;

    assert_eq!(
        (1, Some("Animals [FLAC]".to_owned())),
        (client.enqueued_count(), client.last_enqueued_title()),
        "the folder holds an MP3, whose name for Pigs is free, so the folder is kept",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_torrent_of_the_album_is_grabbed_whatever_name_is_held() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    held_by_another_album(&lib, album_id).await;
    seed_download_client(&lib.storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&lib.storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
        at(10_000)
    })
    .await;

    assert_eq!(
        (1, Some(RELEASE_MAGNET.to_owned())),
        (client.enqueued_count(), client.last_enqueued_url()),
        "a magnet lists no files, so the album search grabs it as before",
    );
    lib.storage.close().await;
}
