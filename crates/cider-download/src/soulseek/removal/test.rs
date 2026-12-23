use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::client::{DownloadClient as _, DownloadError};
use crate::path_mapping::PathMappings;
use crate::soulseek::test::{
    AUDIO, SLSKD_MARK, batch_handle, client_for, client_full, client_with_dir, completion,
    expect_removal, expect_transfer_deletes, forbid_transfer_deletes, listing, mount_batch,
    mount_downloads, mount_events, record, two_disc_downloads,
};

use super::{DiskReport, FileOutcome};

#[tokio::test]
async fn remove_with_delete_files_deletes_the_batch_files_and_the_emptied_folder() {
    // slskd's transfer delete drops only the record; the bytes are cider's to
    // delete, through the same container->host mapping `queue()` reads.
    let tmp = TempDir::new().expect("tempdir");
    let host_root = tmp.path().join("dl");
    write_files(&host_root.join("Album"), &["01.flac", "02.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\02.flac", "Completed, Succeeded"),
            ],
        ),
    )
    .await;
    expect_removal(&server, &["f1", "f2"]).await;
    let mappings = PathMappings::from_pairs([(
        "/downloads".to_owned(),
        host_root.to_str().expect("utf-8 tempdir").to_owned(),
    )]);

    client_full(&server, Some(PathBuf::from("/downloads")), mappings)
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("the batch's records and files are deleted");

    assert!(
        !host_root.join("Album").exists(),
        "the batch's files are deleted and the emptied folder with them",
    );
    assert!(
        host_root.is_dir(),
        "the downloads dir itself is never removed"
    );
}

#[tokio::test]
async fn remove_with_delete_files_deletes_every_disc_folder_and_the_album_folder() {
    let tmp = TempDir::new().expect("tempdir");
    let host_root = tmp.path().join("dl");
    write_files(&host_root.join("Album").join("Disc 1"), &["01.flac"]);
    write_files(&host_root.join("Album").join("Disc 2"), &["01.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        two_disc_downloads("Completed, Succeeded", "Completed, Succeeded"),
    )
    .await;
    expect_removal(&server, &["f1", "f2"]).await;
    let mappings = PathMappings::from_pairs([(
        "/downloads".to_owned(),
        host_root.to_str().expect("utf-8 tempdir").to_owned(),
    )]);

    client_full(&server, Some(PathBuf::from("/downloads")), mappings)
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("both discs' records and files are deleted");

    assert!(
        !host_root.join("Album").exists(),
        "each emptied disc folder goes, then the album folder",
    );
    assert!(host_root.is_dir(), "the downloads dir itself stays");
}

#[tokio::test]
async fn remove_keeps_a_foreign_file_and_the_folder_it_still_occupies() {
    // Two grabs whose remote folders sanitise to the same name share one local
    // folder: only this batch's own file goes.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac", "03.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("remove");

    assert!(
        !album.join("01.flac").exists(),
        "the batch's file is deleted"
    );
    assert!(
        album.join("03.flac").exists(),
        "a file no transfer record of this batch names is left alone",
    );
    assert!(album.is_dir(), "a folder that still holds a file stays");
}

#[tokio::test]
async fn remove_with_delete_files_deletes_the_renamed_copy_its_transfer_wrote_and_keeps_the_plain_name()
 {
    // The plain 01.flac is another batch's: f1 collided with it, and slskd's
    // completion event names the renamed copy f1 actually wrote.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac", "01_639198796559168130.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    mount_events(
        &server,
        &[completion(
            "f1",
            "/downloads/Album/01_639198796559168130.flac",
        )],
    )
    .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("the batch's file is deleted");

    assert!(
        !album.join("01_639198796559168130.flac").exists(),
        "the renamed copy the batch's transfer wrote is deleted",
    );
    assert!(
        album.join("01.flac").exists(),
        "the plain name no event of the batch names is left",
    );
}

#[tokio::test]
async fn remove_leaves_a_file_a_newer_transfer_of_another_batch_completed_at_the_same_path() {
    // f1 wrote 01.flac; once that was gone another peer's o1 wrote the same
    // path, so the file there now is o1's.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    mount_events(
        &server,
        &[
            completion("o1", "/downloads/Album/01.flac"),
            completion("f1", "/downloads/Album/01.flac"),
        ],
    )
    .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("a file left for another transfer is not a failure");

    assert!(
        album.join("01.flac").exists(),
        "a path another transfer completed after the batch's is that transfer's file",
    );
}

#[tokio::test]
async fn remove_deletes_a_path_a_newer_record_of_the_same_batch_completed() {
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\01.flac", "Completed, Succeeded"),
            ],
        ),
    )
    .await;
    mount_events(
        &server,
        &[
            completion("f2", "/downloads/Album/01.flac"),
            completion("f1", "/downloads/Album/01.flac"),
        ],
    )
    .await;
    expect_removal(&server, &["f1", "f2"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("the batch's newer record deletes the file");

    assert!(
        !album.exists(),
        "a path the batch's own newer record completed is the batch's file",
    );
}

#[tokio::test]
async fn remove_matches_a_completion_to_its_record_whatever_the_id_case() {
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    mount_events(&server, &[completion("F1", "/downloads/Album/01.flac")]).await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("the batch's file is deleted");

    assert!(!album.exists(), "the completion names the record's file");
}

#[tokio::test]
async fn remove_leaves_the_file_of_a_record_no_completion_names() {
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    mount_events(&server, &[completion("o1", "/downloads/Album/02.flac")]).await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("a file left with no completion is not a failure");

    assert!(
        album.join("01.flac").exists(),
        "with no completion of its record the batch cannot name its file",
    );
}

#[tokio::test]
async fn remove_leaves_a_file_its_completion_places_outside_the_record_folder() {
    // The record lands in `Album/Disc 1`; a completion naming `Album` itself
    // does not place the file there.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    write_files(&album.join("Disc 1"), &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album\CD1",
            &[record(
                "f1",
                r"Music\Album\CD1\01.flac",
                "Completed, Succeeded",
            )],
        ),
    )
    .await;
    mount_events(&server, &[completion("f1", "/downloads/Album/01.flac")]).await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("a file left with no completion in its folder is not a failure");

    assert!(
        album.join("01.flac").exists() && album.join("Disc 1/01.flac").exists(),
        "a completion outside the record's folder names no file of it",
    );
}

#[tokio::test]
async fn remove_keeps_the_records_and_every_file_when_the_events_cannot_be_read() {
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/events"))
        .respond_with(ResponseTemplate::new(500).set_body_string(SLSKD_MARK))
        .mount(&server)
        .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;

    let err = client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect_err("an unread event listing fails the removal");

    assert_eq!(
        "download client rejected request: slskd's completion events could not be read to \
             name the batch's files: download client unreachable: upstream 500 Internal Server \
             Error: slskd answered the event listing with a server error (500 Internal Server \
             Error); kept the batch's transfer records so a retry can find its files",
        err.to_string(),
    );
    assert!(album.join("01.flac").exists(), "no file is deleted");
    server.verify().await;
}

#[tokio::test]
async fn remove_reads_the_next_event_page_while_it_is_not_past_the_batch_end() {
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[ended_record("f1", "2026-11-21T10:00:00Z")],
        ),
    )
    .await;
    mount_event_page(&server, "0", full_page("2026-11-21T11:00:00")).await;
    mount_event_page(
        &server,
        "1000",
        vec![timed(
            completion("f1", "/downloads/Album/01.flac"),
            "2026-11-21T10:00:00",
        )],
    )
    .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("the batch's file is deleted");

    assert!(!album.exists(), "the completion on the second page is read");
}

#[tokio::test]
async fn remove_reads_no_event_page_past_the_batch_end() {
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[ended_record("f1", "2026-11-21T10:00:00Z")],
        ),
    )
    .await;
    let mut page = full_page("2026-11-21T11:00:00");
    page[998] = timed(
        completion("f1", "/downloads/Album/01.flac"),
        "2026-11-21T10:00:00",
    );
    if let Some(oldest) = page.last_mut() {
        *oldest = timed(oldest.clone(), "2026-11-21T09:00:00");
    }
    mount_event_page(&server, "0", page).await;
    Mock::given(method("GET"))
        .and(path("/api/v0/events"))
        .and(query_param("offset", "1000"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
        .expect(0)
        .mount(&server)
        .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("the batch's file is deleted");

    assert!(!album.exists(), "the batch's file is deleted");
    server.verify().await;
}

#[tokio::test]
async fn remove_keeps_the_records_and_every_file_when_a_completion_does_not_decode() {
    // The completion that does not decode could be a later transfer's at the
    // batch's path, so nothing is deleted on a listing read only in part.
    for data in ["not json", r#"{"transfer": {"id": "o1"}}"#] {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        let mut undecodable = completion("o1", "/downloads/Album/01.flac");
        undecodable["data"] = Value::from(data);
        mount_events(
            &server,
            &[undecodable, completion("f1", "/downloads/Album/01.flac")],
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let err = client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect_err("a completion that does not decode fails the removal");

        let reason = err.to_string();
        assert!(
            reason.contains(
                "slskd's completion events could not be read to name the batch's files: \
                     download client error: slskd's answer to the event listing did not decode"
            ) && reason
                .ends_with("kept the batch's transfer records so a retry can find its files"),
            "{data}: the error names the undecodable event listing and the kept records: \
                 {reason}",
        );
        assert!(album.join("01.flac").exists(), "{data}: no file is deleted");
        server.verify().await;
    }
}

#[tokio::test]
async fn remove_reads_every_event_page_while_a_record_end_does_not_read() {
    // f2's end does not read, so f1's end bounds nothing: f2's completion
    // lies on a page past it.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac", "02.flac"]);
    let server = MockServer::start().await;
    let mut unread_end = record("f2", r"Music\Album\02.flac", "Completed, Succeeded");
    unread_end["endedAt"] = Value::from("not a time");
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[ended_record("f1", "2026-11-21T10:00:00Z"), unread_end],
        ),
    )
    .await;
    let mut page = full_page("2026-11-21T11:00:00");
    page[998] = timed(
        completion("f1", "/downloads/Album/01.flac"),
        "2026-11-21T10:00:00",
    );
    if let Some(oldest) = page.last_mut() {
        *oldest = timed(oldest.clone(), "2026-11-21T09:00:00");
    }
    mount_event_page(&server, "0", page).await;
    mount_event_page(
        &server,
        "1000",
        vec![timed(
            completion("f2", "/downloads/Album/02.flac"),
            "2026-11-21T08:00:00",
        )],
    )
    .await;
    expect_removal(&server, &["f1", "f2"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("both of the batch's files are deleted");

    assert!(
        !album.exists(),
        "the completion past the other record's end is read and its file deleted",
    );
    server.verify().await;
}

#[tokio::test]
async fn remove_keeps_a_same_named_file_whose_size_differs_from_the_record() {
    // A file at the path the batch's completion names, but of another size,
    // cannot be proven the batch's: a path alone would delete it.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    let other_encode: &[u8] = b"the other grab's encode";
    std::fs::create_dir_all(&album).expect("create the album folder");
    std::fs::write(album.join("01.flac"), other_encode).expect("write the other encode");
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("a file left for its size is not a failure");

    assert_eq!(
        other_encode.to_vec(),
        std::fs::read(album.join("01.flac")).expect("the other encode survives"),
        "a name match alone never deletes a file of another size",
    );
}

#[tokio::test]
async fn remove_leaves_a_name_the_batch_never_completed() {
    // slskd moves a file into the downloads folder only once its transfer
    // succeeded; this batch's 02.flac errored, so the 02.flac on disk is some
    // other grab's and is not this batch's to delete.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac", "02.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\02.flac", "Completed, Errored"),
            ],
        ),
    )
    .await;
    expect_removal(&server, &["f1", "f2"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("remove");

    assert!(
        !album.join("01.flac").exists(),
        "the completed file is deleted"
    );
    assert!(
        album.join("02.flac").exists(),
        "an errored transfer never landed a file, so its name is not deleted",
    );
}

#[tokio::test]
async fn remove_without_delete_files_drops_the_records_and_keeps_every_file() {
    // `remove=true` is slskd's record drop, not a file purge, so it is sent on
    // both paths; delete_files=false only keeps cider off the disk.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_record_drops(&server, &["f1"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), false)
        .await
        .expect("the record is dropped");

    assert!(
        album.join("01.flac").exists(),
        "delete_files=false touches no file"
    );
}

#[tokio::test]
async fn remove_confines_a_hostile_peer_folder_name_to_the_downloads_dir() {
    // Folder and file names are peer-authored. A traversal, absolute, or
    // backslash-laden name resolves through the same sanitising reconstruction
    // `queue()` uses, so its delete lands inside the downloads dir and never on
    // the file the raw name points at.
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("downloads");
    let absolute = tmp.path().join("outside");
    let absolute_dir = absolute.to_str().expect("utf-8 tempdir").to_owned();
    write_files(tmp.path(), &["01.flac"]);
    write_files(&absolute, &["02.flac"]);
    write_files(&tmp.path().join("evil"), &["03.flac"]);
    write_files(&root.join("-"), &["01.flac"]);
    write_files(&root.join("outside"), &["02.flac"]);
    write_files(&root.join("evil"), &["03.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        serde_json::json!([{"username": "peer", "directories": [
            {"directory": "..", "files": [record("a1", r"..\01.flac", "Completed, Succeeded")]},
            {"directory": absolute_dir, "files": [
                record("b1", &format!("{absolute_dir}/02.flac"), "Completed, Succeeded")
            ]},
            {"directory": r"..\..\evil", "files": [
                record("c1", r"..\..\evil\03.flac", "Completed, Succeeded")
            ]}
        ]}]),
    )
    .await;
    expect_removal(&server, &["a1", "b1", "c1"]).await;
    let client = client_with_dir(&server, Some(root.clone()));

    for remote_dir in ["..", absolute_dir.as_str(), r"..\..\evil"] {
        client
            .remove(&batch_handle(remote_dir), true)
            .await
            .expect("a hostile batch removes cleanly inside the root");
    }

    assert!(
        tmp.path().join("01.flac").exists(),
        "`..` cannot climb out of the downloads dir",
    );
    assert!(
        absolute.join("02.flac").exists(),
        "an absolute folder name is not joined as an absolute path",
    );
    assert!(
        tmp.path().join("evil/03.flac").exists(),
        "a backslash traversal cannot climb out of the downloads dir",
    );
    for confined in ["-", "outside", "evil"] {
        assert!(
            !root.join(confined).exists(),
            "the delete landed on the sanitised folder `{confined}` inside the root",
        );
    }
}

#[tokio::test]
async fn remove_cancels_every_transfer_even_when_the_disk_pass_is_refused() {
    // The records stay for a retry when the disk pass fails, so the cancel
    // cannot ride on the record drop: an in-flight transfer must still stop.
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("downloads");
    let outside = tmp.path().join("elsewhere");
    write_files(&root, &[]);
    write_files(&outside, &["01.flac"]);
    std::os::unix::fs::symlink(&outside, root.join("Album")).expect("symlink the folder");
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\02.flac", "InProgress"),
            ],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1", "f2"]).await;

    let result = client_with_dir(&server, Some(root))
        .remove(&batch_handle(r"Music\Album"), true)
        .await;

    assert!(
        matches!(result, Err(DownloadError::Rejected { .. })),
        "a refused disk pass fails the removal: {result:?}",
    );
    server.verify().await;
}

#[tokio::test]
async fn remove_refuses_a_symlinked_album_folder_leading_out_of_the_downloads_dir() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("downloads");
    let outside = tmp.path().join("elsewhere");
    write_files(&root, &[]);
    write_files(&outside, &["01.flac"]);
    std::os::unix::fs::symlink(&outside, root.join("Album")).expect("symlink the folder");
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;

    let result = client_with_dir(&server, Some(root.clone()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await;

    let Err(DownloadError::Rejected { reason }) = result else {
        panic!("a refused folder must surface as an error, got {result:?}");
    };
    assert!(
        reason.contains("Album") && reason.contains("symlink"),
        "the error names the refused folder and why: {reason}",
    );
    assert!(
        outside.join("01.flac").exists(),
        "a symlinked folder is never descended into",
    );
    assert!(
        std::fs::symlink_metadata(root.join("Album"))
            .expect("the link survives")
            .file_type()
            .is_symlink(),
        "the folder link itself is left in place",
    );
}

#[tokio::test]
async fn remove_refuses_a_batch_folder_mapped_outside_the_downloads_dir() {
    // A path mapping more specific than the downloads dir's own can send the
    // batch folder elsewhere; containment is checked on the resolved folder,
    // not assumed from the join.
    let tmp = TempDir::new().expect("tempdir");
    let host_root = tmp.path().join("dl");
    let elsewhere = tmp.path().join("elsewhere");
    write_files(&host_root, &[]);
    write_files(&elsewhere, &["01.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;
    let mappings = PathMappings::from_pairs([
        (
            "/downloads".to_owned(),
            host_root.to_str().expect("utf-8 tempdir").to_owned(),
        ),
        (
            "/downloads/Album".to_owned(),
            elsewhere.to_str().expect("utf-8 tempdir").to_owned(),
        ),
    ]);

    let result = client_full(&server, Some(PathBuf::from("/downloads")), mappings)
        .remove(&batch_handle(r"Music\Album"), true)
        .await;

    let Err(DownloadError::Rejected { reason }) = result else {
        panic!("an unconfined folder must surface as an error, got {result:?}");
    };
    assert!(
        reason.contains("outside the downloads directory"),
        "the error says why the folder was refused: {reason}",
    );
    assert!(
        elsewhere.join("01.flac").exists(),
        "nothing outside is deleted"
    );
}

#[tokio::test]
async fn remove_fails_when_the_downloads_dir_cannot_be_resolved() {
    // A vanished downloads mount cannot prove any path is inside it, so the
    // batch's files are reported as not deleted rather than silently skipped.
    let tmp = TempDir::new().expect("tempdir");
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;

    let result = client_with_dir(&server, Some(tmp.path().join("unmounted")))
        .remove(&batch_handle(r"Music\Album"), true)
        .await;

    let Err(DownloadError::Rejected { reason }) = result else {
        panic!("an unresolvable downloads dir must surface as an error, got {result:?}");
    };
    assert!(
        reason.contains("downloads directory") && reason.contains("unmounted"),
        "the error names the unresolvable downloads dir: {reason}",
    );
}

#[tokio::test]
async fn remove_refuses_a_regular_file_where_the_batch_folder_should_be() {
    let tmp = TempDir::new().expect("tempdir");
    std::fs::write(tmp.path().join("Album"), AUDIO).expect("a file named like the folder");
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;

    let result = client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await;

    let Err(DownloadError::Rejected { reason }) = result else {
        panic!("a file where the batch folder should be must surface, got {result:?}");
    };
    assert!(
        reason.contains("is not a directory"),
        "the error says why the folder was refused: {reason}",
    );
    assert!(
        tmp.path().join("Album").is_file(),
        "the file standing in for the folder is left alone",
    );
}

#[tokio::test]
async fn remove_refuses_a_directory_under_a_batch_file_name() {
    let tmp = TempDir::new().expect("tempdir");
    let squatter = tmp.path().join("Album/01.flac");
    write_files(&squatter, &["inside.txt"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;

    let result = client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await;

    let Err(DownloadError::Rejected { reason }) = result else {
        panic!("a directory where a batch file should be must surface, got {result:?}");
    };
    assert!(
        reason.contains("is a directory")
            && reason.contains("1 of 1 Soulseek file delete(s) failed")
            && reason
                .contains("kept the batch's transfer records so a retry can find the files left"),
        "the error says why, counts file deletes alone, and keeps the records: {reason}",
    );
    assert!(
        squatter.join("inside.txt").exists(),
        "a directory is never descended into or removed",
    );
}

#[tokio::test]
async fn remove_reports_a_hostile_folder_name_escaped() {
    // A peer-authored folder name reaches the returned error, which callers
    // log: a right-to-left override or a control character in it arrives
    // escaped, never raw.
    let tmp = TempDir::new().expect("tempdir");
    let hostile = "Evil\u{202e}\u{1b}[2KAlbum";
    write_files(&tmp.path().join(hostile).join("01.flac"), &["squatter.txt"]);
    let server = MockServer::start().await;
    let remote_dir = format!(r"Music\{hostile}");
    mount_batch(
        &server,
        listing(
            &remote_dir,
            &[record(
                "f1",
                &format!(r"{remote_dir}\01.flac"),
                "Completed, Succeeded",
            )],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;

    let result = client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(&remote_dir), true)
        .await;

    let Err(DownloadError::Rejected { reason }) = result else {
        panic!("a directory where a batch file should be must surface, got {result:?}");
    };
    assert!(
        reason.contains(r"Evil\u{202e}\u{1b}[2KAlbum"),
        "the folder name arrives escaped: {reason:?}",
    );
    assert!(
        !reason.contains(['\u{202e}', '\u{1b}']),
        "no raw override or control character reaches the error: {reason:?}",
    );
}

#[tokio::test]
async fn remove_keeps_the_records_when_a_file_delete_fails_and_a_retry_clears_everything() {
    // The records are cider's only list of the batch's files, so they are
    // dropped only once the disk work is done: a failed delete keeps them, and
    // the retry that finds them finishes the job.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["02.flac"]);
    write_files(&album.join("01.flac"), &["squatter.txt"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\02.flac", "Completed, Succeeded"),
            ],
        ),
    )
    .await;
    expect_transfer_deletes(&server, &["f1", "f2"], "false", 2).await;
    expect_transfer_deletes(&server, &["f1", "f2"], "true", 1).await;
    let client = client_with_dir(&server, Some(tmp.path().to_path_buf()));

    let failed = client.remove(&batch_handle(r"Music\Album"), true).await;

    assert!(
        matches!(failed, Err(DownloadError::Rejected { .. })),
        "a failed file delete fails the removal: {failed:?}",
    );
    assert!(
        !album.join("02.flac").exists(),
        "every other file is still deleted"
    );
    let dropped = server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter(|request| request.url.query() == Some("remove=true"))
        .count();
    assert_eq!(
        0, dropped,
        "no record is dropped while a batch file is left undeleted"
    );

    std::fs::remove_dir_all(album.join("01.flac")).expect("clear the squatter");
    std::fs::write(album.join("01.flac"), AUDIO).expect("the real file lands");
    client
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("the retry finds the kept records and finishes");

    assert!(
        !album.exists(),
        "the retry deletes what was left and the emptied folder",
    );
}

#[tokio::test]
async fn remove_with_delete_files_but_no_downloads_dir_fails_and_keeps_the_records() {
    // A legacy row with no downloads directory cannot locate the batch's files,
    // so a removal asked to delete them must not report success for deleting
    // none.
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_cancels_keeping_records(&server, &["f1"]).await;

    let result = client_for(&server)
        .remove(&batch_handle(r"Music\Album"), true)
        .await;

    let Err(DownloadError::Rejected { reason }) = result else {
        panic!("deleting files with no downloads dir must fail, got {result:?}");
    };
    assert!(
        reason.contains("no configured downloads directory")
            && reason.contains("its transfer records were kept")
            && !reason.contains("retry"),
        "the error says why, and promises no retry could find the files: {reason}",
    );
}

#[tokio::test]
async fn remove_of_a_batch_with_no_records_on_a_client_without_a_downloads_dir_succeeds() {
    // With no records there is nothing to locate, so the missing downloads dir
    // is no reason to fail.
    let server = MockServer::start().await;
    mount_batch(&server, serde_json::json!([])).await;

    client_for(&server)
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("a batch with no records has nothing to delete");
}

#[test]
fn a_folder_left_behind_is_worded_as_the_only_thing_left() {
    // Only the folder stayed: every file went or was left on purpose, and the
    // kept records are good for removing that folder, nothing more.
    let failure = DiskReport {
        files: vec![FileOutcome::Gone],
        prune_failures: vec!["`/downloads/Album`: Device or resource busy".to_owned()],
    }
    .into_result()
    .expect_err("a folder that stayed is a failure");

    assert_eq!(
        "every batch file is deleted or deliberately left, but 1 batch folder(s) could not be removed; last: `/downloads/Album`: Device or resource busy",
        failure.describe(),
    );
    assert_eq!(
        "kept the batch's transfer records so a retry can remove the folder",
        failure.records_kept(),
    );
}

#[tokio::test]
async fn remove_unlinks_a_symlinked_batch_file_without_following_it() {
    // The size rule is for regular files: a link holds none of the batch's
    // bytes, and measuring its target would mean following it. So the link
    // goes whatever its target's size — here deliberately not the record's —
    // and the target is never touched.
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("downloads");
    let outside = tmp.path().join("elsewhere");
    write_files(&root.join("Album"), &[]);
    std::fs::create_dir_all(&outside).expect("create the outside dir");
    std::fs::write(outside.join("secret.flac"), b"not the recorded size")
        .expect("write the link target");
    std::os::unix::fs::symlink(outside.join("secret.flac"), root.join("Album/01.flac"))
        .expect("symlink the file");
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(root.clone()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("remove");

    assert!(
        !root.join("Album").exists(),
        "the batch's link is unlinked and its emptied folder removed",
    );
    assert_eq!(
        b"not the recorded size".to_vec(),
        std::fs::read(outside.join("secret.flac")).expect("the link's target survives"),
        "the link's target is never followed",
    );
}

#[tokio::test]
async fn remove_deletes_inside_a_downloads_dir_reached_through_a_symlink() {
    // The downloads dir is compared canonically, so a symlinked downloads dir
    // is legitimate; only a symlinked album folder is refused.
    let tmp = TempDir::new().expect("tempdir");
    let real = tmp.path().join("real");
    write_files(&real.join("Album"), &["01.flac"]);
    let link = tmp.path().join("downloads");
    std::os::unix::fs::symlink(&real, &link).expect("symlink the downloads dir");
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
        ),
    )
    .await;
    expect_removal(&server, &["f1"]).await;

    client_with_dir(&server, Some(link))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("remove");

    assert!(
        !real.join("Album").exists(),
        "the batch folder behind the symlinked downloads dir is cleaned",
    );
}

#[tokio::test]
async fn remove_with_the_records_gone_deletes_nothing() {
    // With no transfer records there is no file list; guessing from the folder
    // name alone could delete another grab's files, so nothing is touched.
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_batch(&server, serde_json::json!([])).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("nothing left to delete is not an error");

    assert!(album.join("01.flac").exists(), "no record, no delete");
}

#[tokio::test]
async fn remove_treats_an_already_missing_file_as_deleted() {
    let tmp = TempDir::new().expect("tempdir");
    let album = tmp.path().join("Album");
    write_files(&album, &["01.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\02.flac", "Completed, Succeeded"),
            ],
        ),
    )
    .await;
    expect_removal(&server, &["f1", "f2"]).await;

    client_with_dir(&server, Some(tmp.path().to_path_buf()))
        .remove(&batch_handle(r"Music\Album"), true)
        .await
        .expect("a file already gone is not a failure");

    assert!(
        !album.exists(),
        "the present file is deleted and the emptied folder removed",
    );
}

#[tokio::test]
async fn a_soulseek_item_from_a_disc_subfolder_is_removed_with_its_file() {
    let tmp = TempDir::new().expect("a temporary downloads directory");
    let host_root = tmp.path().join("dl");
    write_files(&host_root.join("Comp").join("Disc 2"), &["05 - Five.flac"]);
    let server = MockServer::start().await;
    mount_batch(
        &server,
        listing(
            r"Music\Comp\CD2",
            &[record(
                "f2",
                r"Music\Comp\CD2\05 - Five.flac",
                "Completed, Succeeded",
            )],
        ),
    )
    .await;
    expect_removal(&server, &["f2"]).await;
    let mappings = PathMappings::from_pairs([(
        "/downloads".to_owned(),
        host_root.to_str().expect("utf-8 tempdir").to_owned(),
    )]);

    client_full(&server, Some(PathBuf::from("/downloads")), mappings)
        .remove(&batch_handle(r"Music\Comp"), true)
        .await
        .expect("the item's record and file are deleted");

    assert!(
        !host_root.join("Comp").exists(),
        "the file goes, then its emptied disc folder and album folder",
    );
}

async fn mount_event_page(server: &MockServer, offset: &str, events: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path("/api/v0/events"))
        .and(query_param("offset", offset))
        .and(query_param("limit", "1000"))
        .respond_with(ResponseTemplate::new(200).set_body_json(events))
        .expect(1)
        .mount(server)
        .await;
}

fn full_page(timestamp: &str) -> Vec<Value> {
    (0..1000)
        .map(|n| {
            timed(
                completion(&format!("o{n}"), &format!("/downloads/Other/{n}.flac")),
                timestamp,
            )
        })
        .collect()
}

fn timed(mut event: Value, timestamp: &str) -> Value {
    event["timestamp"] = Value::from(timestamp);
    event
}

fn ended_record(id: &str, ended_at: &str) -> Value {
    let mut file = record(id, r"Music\Album\01.flac", "Completed, Succeeded");
    file["endedAt"] = Value::from(ended_at);
    file
}

async fn expect_record_drops(server: &MockServer, ids: &[&str]) {
    expect_transfer_deletes(server, ids, "true", 1).await;
    forbid_transfer_deletes(server, "false").await;
}

async fn expect_cancels_keeping_records(server: &MockServer, ids: &[&str]) {
    expect_transfer_deletes(server, ids, "false", 1).await;
    forbid_transfer_deletes(server, "true").await;
}

fn write_files(dir: &Path, names: &[&str]) {
    std::fs::create_dir_all(dir).expect("create the directory");
    for name in names {
        std::fs::write(dir.join(name), AUDIO).expect("write the file");
    }
}
