use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_common::base_url::BaseUrl;
use cider_common::path::sanitise_component;
use cider_core::SoulseekMatch;
use cider_http::egress::EgressGuard;
use cider_http::error::HttpError;
use cider_http::test_util;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use tempfile::TempDir;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{
    AlbumFolder, DiskReport, FILE_NOT_LISTED, FOLDER_NOT_LISTED, FileOutcome, FileState,
    PEER_SILENT, PeerFile, SlskAddress, SlskdFile, SoulseekClient, aggregate_state, is_audio,
    is_bare_name, is_soulseek_handle, last_component, map_file_state, parse_slskd_time,
};
use crate::client::{
    Connection, CopyFault, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FileSelection, NetworkSession as _, QueueItem, QueueState, ReleaseUrl,
    TransferFailures, TransferOutcome, WantedFiles, WrongService,
};
use crate::path_mapping::PathMappings;

const AUDIO: &[u8] = b"audio";
const RELEASE_TITLE: &str = "Some Artist - Some Album";
const BATCHES: &str = "/api/v0/transfers/downloads/batches";
const PEER_ENQUEUE: &str = "/api/v0/transfers/downloads/peer";
const SLSKD_MARK: &str = "MARK_SLSKD_ANSWER";

fn client_for(server: &MockServer) -> SoulseekClient {
    client_with_dir(server, None)
}

fn client_with_dir(server: &MockServer, downloads_dir: Option<PathBuf>) -> SoulseekClient {
    client_full(server, downloads_dir, PathMappings::default())
}

fn client_full(
    server: &MockServer,
    downloads_dir: Option<PathBuf>,
    path_mappings: PathMappings,
) -> SoulseekClient {
    SoulseekClient::create(
        DownloadClientId::new(1),
        "slskd".to_owned(),
        BaseUrl::parse(&server.uri()).expect("url"),
        Some("k".to_owned()),
        downloads_dir,
        path_mappings,
        test_util::open_egress(),
    )
    .expect("create")
}

fn file(state: &str, size: u64, transferred: u64) -> SlskdFile {
    SlskdFile {
        id: "id".to_owned(),
        filename: "a.flac".to_owned(),
        state: state.to_owned(),
        size: Some(size),
        bytes_transferred: transferred,
        average_speed: 0.0,
        requested_at: None,
        enqueued_at: None,
        started_at: None,
        ended_at: None,
    }
}

fn now() -> Timestamp {
    parse_slskd_time("2026-11-11T12:00:00Z").expect("fixture instant")
}

fn instant(text: &str) -> Timestamp {
    text.parse().expect("the instant parses")
}

fn slskd_time(ago: SignedDuration) -> String {
    (now() - ago).strftime("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

fn slskd_time_ago(ago: SignedDuration) -> String {
    (Timestamp::now() - ago)
        .strftime("%Y-%m-%dT%H:%M:%S%.6f")
        .to_string()
}

fn requested(file: SlskdFile, ago: SignedDuration) -> SlskdFile {
    SlskdFile {
        requested_at: Some(slskd_time(ago)),
        ..file
    }
}

fn ended(file: SlskdFile, ago: SignedDuration) -> SlskdFile {
    SlskdFile {
        ended_at: Some(slskd_time(ago)),
        ..file
    }
}

fn failures(outcomes: &[TransferOutcome]) -> TransferFailures {
    TransferFailures::of(outcomes.iter().copied()).expect("a failure among the outcomes")
}

fn batch_external_id(peer: &str, dir: &str) -> String {
    SlskAddress::folder(peer.to_owned(), dir).client_handle()
}

fn split_external_id(external_id: &str) -> Option<(String, String)> {
    SlskAddress::parse(external_id).map(|address| (address.peer, address.path))
}

fn matching(audio_files: u32, folders: &[&str]) -> SoulseekMatch {
    SoulseekMatch::of_folders(
        audio_files,
        folders.iter().map(|folder| (*folder).to_owned()).collect(),
    )
    .expect("a match names a folder")
}

fn peer_folder(peer: &str, dir: &str, audio_files: Option<u32>) -> EnqueueRequest {
    EnqueueRequest {
        release_url: ReleaseUrl::PeerFolder {
            peer: peer.to_owned(),
            remote_dir: dir.to_owned(),
        },
        title: RELEASE_TITLE.to_owned(),
        save_path: None,
        files: FileSelection::Whole,
        soulseek_match: audio_files.map(|count| matching(count, &[dir])),
    }
}

fn disc_split(dir: &str, audio_files: u32, folders: &[&str]) -> EnqueueRequest {
    EnqueueRequest {
        soulseek_match: Some(matching(audio_files, folders)),
        ..peer_folder("peer", dir, None)
    }
}

fn peer_file(peer: &str, dir: &str, file: &str) -> EnqueueRequest {
    EnqueueRequest {
        files: FileSelection::Only(WantedFiles::one(file.to_owned())),
        ..peer_folder(peer, dir, Some(1))
    }
}

#[test]
fn an_album_folder_is_named_by_its_last_component_its_disc_folders_by_the_album() {
    assert_eq!(
        [
            "Artist - Album",
            "Artist - Album",
            "Artist - Album",
            "Artist - Album"
        ],
        [
            AlbumFolder::of(r"@@share\Music\Artist - Album").name(),
            AlbumFolder::of("Share/Artist - Album/").name(),
            AlbumFolder::of(r"@@share\Artist - Album\CD2").name(),
            AlbumFolder::of("Artist - Album").name(),
        ],
        "a folder's name is its last component, a disc folder's its album folder's",
    );
}

#[test]
fn maps_each_slskd_file_state() {
    assert_eq!(FileState::Waiting, map_file_state("Requested"));
    assert_eq!(FileState::Waiting, map_file_state("Queued, Remotely"));
    assert_eq!(FileState::Waiting, map_file_state("Queued, Locally"));
    assert_eq!(FileState::Downloading, map_file_state("Initializing"));
    assert_eq!(FileState::Downloading, map_file_state("InProgress"));
    for (flags, outcome) in [
        ("Succeeded", TransferOutcome::Transferred),
        ("Errored", TransferOutcome::Failed),
        ("Rejected", TransferOutcome::Rejected),
        ("TimedOut", TransferOutcome::TimedOut),
        ("Cancelled", TransferOutcome::Cancelled),
        ("Aborted", TransferOutcome::Aborted),
    ] {
        assert_eq!(
            FileState::Ended(outcome),
            map_file_state(&format!("Completed, {flags}")),
            "Completed|{flags} ends as {outcome:?}",
        );
    }
}

#[test]
fn batch_completes_only_when_every_file_succeeds() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("Completed, Succeeded", 100, 100),
    ];
    assert_eq!(QueueState::Completed, aggregate_state(&files, now()));
}

#[test]
fn a_batch_whose_every_file_failed_is_undelivered_naming_each_failure() {
    let files = vec![
        file("Completed, Rejected", 100, 0),
        file("Completed, Rejected", 100, 0),
        file("Completed, Errored", 100, 20),
    ];
    assert_eq!(
        vec![Some(
            "no file transferred: 2 rejected by the peer, 1 failed".to_owned()
        )],
        undelivered(vec![aggregate_state(&files, now())]),
        "a batch whose every file ended failed is undelivered, counting why",
    );
}

#[test]
fn a_batch_that_ended_with_some_files_failed_is_partially_completed() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("Completed, Cancelled", 100, 20),
    ];
    assert_eq!(
        QueueState::PartiallyCompleted {
            failures: failures(&[TransferOutcome::Transferred, TransferOutcome::Cancelled]),
        },
        aggregate_state(&files, now()),
        "a batch that ended with one file succeeded and one failed is partially completed",
    );
}

#[test]
fn transfer_failures_read_as_one_sentence_counting_each_kind() {
    assert_eq!(
        vec![
            "2 of 4 files did not transfer: 1 rejected by the peer, 1 still waiting in the peer's queue"
                .to_owned(),
            "no file transferred: 2 timed out".to_owned(),
        ],
        vec![
            failures(&[
                TransferOutcome::Transferred,
                TransferOutcome::LeftWaiting,
                TransferOutcome::Rejected,
                TransferOutcome::Transferred,
            ])
            .to_string(),
            failures(&[TransferOutcome::TimedOut, TransferOutcome::TimedOut]).to_string(),
        ],
    );
    assert_eq!(
        None,
        TransferFailures::of([TransferOutcome::Transferred]),
        "a batch whose every file transferred has no failures",
    );
}

#[test]
fn a_failed_file_does_not_end_a_batch_whose_other_files_are_in_flight() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("Completed, Aborted", 100, 20),
        file("InProgress", 100, 40),
    ];
    assert_eq!(
        QueueState::Downloading,
        aggregate_state(&files, now()),
        "a batch with a file still in flight is downloading despite a failed file",
    );
}

#[test]
fn a_failed_file_and_one_the_peer_still_queues_wait_on_the_peer() {
    let files = vec![
        requested(
            file("Completed, Rejected", 100, 0),
            SignedDuration::from_hours(2),
        ),
        requested(
            file("Queued, Remotely", 100, 0),
            SignedDuration::from_hours(2),
        ),
    ];
    assert_eq!(
        QueueState::Queued,
        aggregate_state(&files, now()),
        "a batch whose peer still queues a file waits for it, never on the stall clock",
    );
}

#[test]
fn a_batch_the_peer_leaves_queued_for_a_day_keeps_what_arrived() {
    let day = SignedDuration::from_hours(24);
    let files = vec![
        ended(requested(file("Completed, Succeeded", 100, 100), day), day),
        requested(file("Queued, Remotely", 100, 0), day),
    ];
    assert_eq!(
        (
            QueueState::Queued,
            QueueState::PartiallyCompleted {
                failures: failures(&[TransferOutcome::Transferred, TransferOutcome::LeftWaiting,]),
            },
        ),
        (
            aggregate_state(&files, now() - SignedDuration::from_secs(1)),
            aggregate_state(&files, now()),
        ),
        "the queued file counts as not delivered once nothing moved for a day",
    );
}

#[test]
fn a_retry_re_request_does_not_restart_the_peer_queue_day() {
    let h = SignedDuration::from_hours;
    let arrived = SlskdFile {
        filename: "01.flac".to_owned(),
        enqueued_at: Some(slskd_time(h(30))),
        started_at: Some(slskd_time(h(30))),
        ..ended(
            requested(file("Completed, Succeeded", 100, 100), h(30)),
            h(29),
        )
    };
    let waiting = SlskdFile {
        filename: "03.flac".to_owned(),
        enqueued_at: Some(slskd_time(h(30))),
        ..requested(file("Queued, Remotely", 100, 0), h(30))
    };
    let asked_again = SlskdFile {
        filename: "02.flac".to_owned(),
        ..requested(file("Requested", 100, 0), SignedDuration::from_mins(1))
    };
    assert_eq!(
        QueueState::PartiallyCompleted {
            failures: failures(&[
                TransferOutcome::Transferred,
                TransferOutcome::LeftWaiting,
                TransferOutcome::LeftWaiting,
            ]),
        },
        aggregate_state(&[arrived, waiting, asked_again], now()),
        "a re-request ends the day its batch would have ended without it",
    );
}

#[test]
fn a_re_request_waits_out_its_day_once_no_file_of_the_first_request_waits() {
    let h = SignedDuration::from_hours;
    let files = |asked_ago| {
        vec![
            ended(
                requested(file("Completed, Succeeded", 100, 100), h(30)),
                h(29),
            ),
            requested(file("Requested", 100, 0), asked_ago),
        ]
    };
    assert_eq!(
        (
            QueueState::Queued,
            QueueState::PartiallyCompleted {
                failures: failures(&[TransferOutcome::Transferred, TransferOutcome::LeftWaiting,]),
            },
        ),
        (
            aggregate_state(&files(h(23)), now()),
            aggregate_state(&files(h(24)), now()),
        ),
        "the re-requested file waits a day from its request, then counts as not delivered",
    );
}

#[test]
fn a_timed_out_file_is_held_for_its_retry() {
    let files = |ago| {
        vec![
            file("Completed, Succeeded", 100, 100),
            ended(file("Completed, TimedOut", 100, 0), ago),
        ]
    };
    assert_eq!(
        (
            QueueState::Queued,
            QueueState::PartiallyCompleted {
                failures: failures(&[TransferOutcome::Transferred, TransferOutcome::TimedOut]),
            },
        ),
        (
            aggregate_state(&files(SignedDuration::from_mins(9)), now()),
            aggregate_state(&files(SignedDuration::from_mins(10)), now()),
        ),
        "a timed-out file waits ten minutes for its retry before the batch ends",
    );
}

#[test]
fn an_in_flight_batch_is_downloading_not_completed() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("InProgress", 100, 40),
    ];
    assert_eq!(QueueState::Downloading, aggregate_state(&files, now()));
}

#[test]
fn an_all_queued_batch_is_queued() {
    let files = vec![file("Queued, Remotely", 100, 0), file("Requested", 100, 0)];
    assert_eq!(QueueState::Queued, aggregate_state(&files, now()));
}

#[test]
fn slskd_timestamps_read_with_or_without_an_offset() {
    let utc = parse_slskd_time("2026-11-08T19:10:34.9865841Z").ok();
    assert_eq!(
        (true, utc, utc, None),
        (
            utc.is_some(),
            parse_slskd_time("2026-11-08T19:10:34.9865841").ok(),
            parse_slskd_time("2026-11-08T21:10:34.9865841+02:00").ok(),
            parse_slskd_time("yesterday").ok(),
        ),
        "an offset-less slskd time is UTC, and text that is no time reads as none",
    );
}

#[test]
fn an_slskd_time_reads_with_up_to_nine_fraction_digits() {
    assert_eq!(
        [
            Some("2026-11-08T19:10:34.9865841Z"),
            Some("2026-11-08T19:10:34Z"),
            Some("2026-11-08T19:10:34.9865841Z"),
            Some("2026-11-08T19:10:34.9865841Z"),
            None,
            None,
            None,
        ]
        .map(|expected| expected.map(instant)),
        [
            "2026-11-08T19:10:34.9865841",
            "2026-11-08T19:10:34",
            "2026-11-08T19:10:34.9865841Z",
            "2026-11-08T21:10:34.9865841+02:00",
            "2026-11-08T19:10:34.1234567891",
            "2026-11-08 19:10:34",
            "",
        ]
        .map(|text| parse_slskd_time(text).ok()),
    );
}

#[test]
fn is_audio_selects_audio_case_and_separator_insensitive() {
    assert!(is_audio(r"Music\Album\01.FLAC"));
    assert!(is_audio("Album/02.mp3"));
    assert!(!is_audio(r"Album\cover.jpg"));
    assert!(!is_audio("Album/notes.nfo"));
    assert!(!is_audio("no-extension"));
}

#[test]
fn safe_listing_name_accepts_bare_components_and_rejects_traversal_shapes() {
    // A legitimate directory-listing entry is a bare filename (the live
    // shape) — including leading-dot and drive-letter-looking names that carry
    // no separator.
    assert!(is_bare_name("01.flac"));
    assert!(is_bare_name("..flac"));
    assert!(is_bare_name("X: The Album.flac"));
    // Anything carrying a separator or a `.`/`..` traversal segment is refused.
    assert!(!is_bare_name(r"..\..\evil.flac"));
    assert!(!is_bare_name("../evil.flac"));
    assert!(!is_bare_name(r"Album\01.flac"));
    assert!(!is_bare_name("Album/01.flac"));
    assert!(!is_bare_name(r"\\server\share\x.flac"));
    assert!(!is_bare_name(r"C:\Windows\x.flac"));
    assert!(!is_bare_name(".."));
    assert!(!is_bare_name("."));
    assert!(!is_bare_name(""));
}

#[test]
fn external_id_round_trips_peer_and_dir() {
    let id = batch_external_id("Peer", r"Music\Album");
    assert_eq!(
        Some(("Peer".to_owned(), r"Music\Album".to_owned())),
        split_external_id(&id)
    );
    assert_eq!(None, split_external_id("magnet:?xt=x"));
}

#[test]
fn only_a_batch_external_id_is_a_soulseek_handle() {
    assert_eq!(
        (true, false),
        (
            is_soulseek_handle(&batch_external_id("Peer", r"Music\Album")),
            is_soulseek_handle("0123456789abcdef0123456789abcdef01234567"),
        )
    );
}

#[tokio::test]
async fn enqueue_lists_filters_audio_and_returns_a_batch_handle() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [
                    {"filename": "01.flac", "size": 100},
                    {"filename": "cover.jpg", "size": 5},
                ]
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(1)
        .mount(&server)
        .await;
    let handle = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect("enqueue");
    assert_eq!("slsk://peer/Album", handle.external_id);
}

#[tokio::test]
async fn enqueue_counts_a_file_slskd_already_holds_as_queued() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": [{"filename": r"Album\01.flac", "message": "Skipped: Already in progress"}],
        })))
        .expect(1)
        .mount(&server)
        .await;
    forbid_transfer_deletes(&server, "true").await;

    client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect("an album grabbed again finds its files queued");
}

#[tokio::test]
async fn enqueue_rejects_a_folder_with_no_audio() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [{"filename": "cover.jpg", "size": 5}]
            }])),
        )
        .mount(&server)
        .await;
    assert!(matches!(
        client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await,
        Err(DownloadError::CopyRefused {
            fault: CopyFault::Peer,
            ..
        })
    ));
}

#[tokio::test]
async fn enqueue_without_a_count_expectation_fails_closed() {
    // The folder listing + batch enqueue BOTH succeed here, so the only thing
    // that can fail this grab is the fail-closed gate refusing a `None`
    // expectation before any I/O. Without the gate this
    // enqueue would return Ok — that is exactly the regression this pins.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [{"filename": "01.flac", "size": 100}]
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .mount(&server)
        .await;
    assert!(matches!(
        client_for(&server)
            .enqueue(peer_folder("peer", "Album", None))
            .await,
        Err(DownloadError::Rejected { .. })
    ));
}

#[tokio::test]
async fn enqueue_rejects_a_folder_whose_audio_count_drifted() {
    // The peer now shares two audio files; the matcher recorded one. The
    // live count != the expectation, so the batch is refused (the folder was
    // re-shared since the match) and nothing is enqueued.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [
                    {"filename": "Album/01.flac", "size": 100},
                    {"filename": "Album/02.flac", "size": 100},
                ]
            }])),
        )
        .mount(&server)
        .await;
    let err = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect_err("a drifted folder must be refused");
    let DownloadError::CopyRefused {
        reason,
        fault: CopyFault::Peer,
    } = err
    else {
        panic!("expected CopyRefused (peer), got {err:?}");
    };
    // The returned reason must not echo either the live or the expected count:
    // doing so turns the gate into a two-request oracle for the value that
    // satisfies it. The numbers live on the debug log only.
    assert!(
        !reason.contains(|c: char| c.is_ascii_digit()),
        "drift rejection must not leak any count: {reason}"
    );
}

#[tokio::test]
async fn enqueue_rejects_a_non_peer_folder_release() {
    let server = MockServer::start().await;
    let req = EnqueueRequest {
        release_url: ReleaseUrl::Magnet("magnet:?xt=x".to_owned()),
        title: RELEASE_TITLE.to_owned(),
        save_path: None,
        files: FileSelection::Whole,
        soulseek_match: None,
    };
    assert!(matches!(
        client_for(&server).enqueue(req).await,
        Err(DownloadError::Rejected { .. })
    ));
}

#[tokio::test]
async fn enqueue_queues_each_disc_folder_as_a_batch_into_its_disc_folder() {
    let server = MockServer::start().await;
    mount_listing(&server, two_disc_listing()).await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(2)
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;

    let handle = client_for(&server)
        .enqueue(disc_split(
            r"Music\Album",
            3,
            &[r"Music\Album\CD1", r"Music\Album\CD2"],
        ))
        .await
        .expect("both discs are queued");

    assert_eq!(
        batch_external_id("peer", r"Music\Album"),
        handle.external_id,
        "the grab's handle names the album folder, not a disc folder",
    );
    assert_eq!(
        vec![
            serde_json::json!({
                "username": "peer",
                "files": [
                    {"filename": r"Music\Album\CD1\01.flac", "size": 100},
                    {"filename": r"Music\Album\CD1\02.flac", "size": 100}
                ],
                "options": {"destination": "Album/Disc 1"}
            }),
            serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Music\Album\CD2\01.flac", "size": 100}],
                "options": {"destination": "Album/Disc 2"}
            }),
        ],
        batch_bodies(&server).await,
        "one batch per disc, in disc order, each into `Disc N` under the album's folder; \
             no batch id, since slskd keeps every batch record and refuses a reused id",
    );
}

#[tokio::test]
async fn enqueue_lists_each_disc_folder_by_itself_when_the_peer_flattens_the_album_folder() {
    let server = MockServer::start().await;
    mount_listing_of(
        &server,
        r"Music\Album",
        serde_json::json!([{"name": r"Music\Album", "files": [
            {"filename": "01.flac", "size": 100},
            {"filename": "02.flac", "size": 100},
            {"filename": "01.flac", "size": 100}
        ]}]),
        0,
    )
    .await;
    mount_listing_of(
        &server,
        r"Music\Album\CD1",
        serde_json::json!([{"name": r"Music\Album\CD1", "files": [
            {"filename": "01.flac", "size": 100},
            {"filename": "02.flac", "size": 100}
        ]}]),
        1,
    )
    .await;
    mount_listing_of(
        &server,
        r"Music\Album\CD2",
        serde_json::json!([{"name": r"Music\Album\CD2", "files": [
            {"filename": "01.flac", "size": 100}
        ]}]),
        1,
    )
    .await;
    mount_slskd_batches(&server).await;
    forbid_peer_enqueue(&server).await;

    client_for(&server)
        .enqueue(disc_split(
            r"Music\Album",
            3,
            &[r"Music\Album\CD1", r"Music\Album\CD2"],
        ))
        .await
        .expect("each disc is queued from its own folder");

    server.verify().await;
    assert_eq!(
        vec![
            serde_json::json!({
                "username": "peer",
                "files": [
                    {"filename": r"Music\Album\CD1\01.flac", "size": 100},
                    {"filename": r"Music\Album\CD1\02.flac", "size": 100}
                ],
                "options": {"destination": "Album/Disc 1"}
            }),
            serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Music\Album\CD2\01.flac", "size": 100}],
                "options": {"destination": "Album/Disc 2"}
            }),
        ],
        batch_bodies(&server).await,
        "each disc folder listed by itself names where its files lie; the album folder, \
             whose answer flattens both discs, is never listed",
    );
}

#[tokio::test]
async fn enqueue_queues_only_the_files_of_the_folders_its_match_saw() {
    let server = MockServer::start().await;
    mount_listing_of(
        &server,
        r"Music\Album",
        serde_json::json!([
            {"name": r"Music\Album", "files": [{"filename": "01.flac", "size": 100}]},
            {"name": r"Music\Album\CD1", "files": [{"filename": "02.flac", "size": 100}]}
        ]),
        1,
    )
    .await;
    mount_slskd_batches(&server).await;
    forbid_peer_enqueue(&server).await;

    client_for(&server)
        .enqueue(peer_folder("peer", r"Music\Album", Some(1)))
        .await
        .expect("the folder the match saw is queued");

    assert_eq!(
        vec![serde_json::json!({
            "username": "peer",
            "files": [{"filename": r"Music\Album\01.flac", "size": 100}],
            "options": {"destination": "Album"}
        })],
        batch_bodies(&server).await,
        "a nested folder the match did not see is not taken from the answer",
    );
}

#[tokio::test]
async fn enqueue_refuses_a_matched_folder_the_peer_no_longer_lists_and_queues_nothing() {
    let server = MockServer::start().await;
    mount_listing_of(
        &server,
        r"Music\Album\CD1",
        serde_json::json!([{"name": r"Music\Album\CD1", "files": [
            {"filename": "01.flac", "size": 100}
        ]}]),
        1,
    )
    .await;
    mount_listing_of(
        &server,
        r"Music\Album\CD2",
        serde_json::json!([{"name": r"Music\Album\CD3", "files": [
            {"filename": "01.flac", "size": 100}
        ]}]),
        1,
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(0)
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;

    let err = client_for(&server)
        .enqueue(disc_split(
            r"Music\Album",
            2,
            &[r"Music\Album\CD1", r"Music\Album\CD2"],
        ))
        .await
        .expect_err("a matched folder the peer no longer lists refuses the copy");

    server.verify().await;
    assert!(
        matches!(
            &err,
            DownloadError::CopyRefused { reason, fault: CopyFault::Peer }
                if reason == FOLDER_NOT_LISTED
        ),
        "the copy is refused in cider's own words before any batch: {err:?}"
    );
}

#[tokio::test]
async fn enqueue_refuses_a_copy_whose_folder_listings_together_outlast_the_grab_s_bound() {
    let server = MockServer::start().await;
    mount_slow_listings(&server, Duration::from_millis(150)).await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(0)
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;
    let mut client = client_for(&server);
    client.listing_timeout = Duration::from_secs(10);
    client.grab_listings_timeout = Duration::from_millis(400);
    let folders: Vec<String> = (1..=20).map(|n| format!(r"Music\Album\CD{n}")).collect();
    let folders: Vec<&str> = folders.iter().map(String::as_str).collect();

    let result = client
        .enqueue(disc_split(r"Music\Album", 20, &folders))
        .await;

    server.verify().await;
    assert!(
        matches!(
            &result,
            Err(DownloadError::CopyRefused { reason, fault: CopyFault::Peer })
                if reason == PEER_SILENT
        ),
        "listings each far inside their own timeout but together past the grab's bound are \
             the peer staying silent, and nothing is queued: {result:?}"
    );
}

#[tokio::test]
async fn enqueue_queues_both_discs_when_their_listings_together_stay_inside_the_grab_s_bound() {
    let server = MockServer::start().await;
    for disc in [r"Music\Album\CD1", r"Music\Album\CD2"] {
        mount_listing_of(
            &server,
            disc,
            serde_json::json!([{"name": disc, "files": [{"filename": "01.flac", "size": 1}]}]),
            1,
        )
        .await;
    }
    mount_slskd_batches(&server).await;
    forbid_peer_enqueue(&server).await;

    client_for(&server)
        .enqueue(disc_split(
            r"Music\Album",
            2,
            &[r"Music\Album\CD1", r"Music\Album\CD2"],
        ))
        .await
        .expect("two listings inside the grab's bound queue the copy");

    assert_eq!(
        vec!["Album/Disc 1", "Album/Disc 2"],
        batch_bodies(&server)
            .await
            .iter()
            .map(|body| body["options"]["destination"]
                .as_str()
                .unwrap_or_default()
                .to_owned())
            .collect::<Vec<_>>(),
        "each disc is queued",
    );
}

#[tokio::test]
async fn enqueue_queues_a_single_folder_as_one_batch_into_its_own_folder() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [
            {"filename": "01.flac", "size": 100},
            {"filename": "cover.jpg", "size": 5}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(1)
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;

    client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect("the folder is queued");

    assert_eq!(
        vec![serde_json::json!({
            "username": "peer",
            "files": [{"filename": r"Album\01.flac", "size": 100}],
            "options": {"destination": "Album"}
        })],
        batch_bodies(&server).await,
        "one batch of the folder's audio files into a folder of its own name",
    );
}

#[tokio::test]
async fn enqueue_queues_only_the_files_the_import_lands() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [
            {"filename": "01.mp3", "size": 100},
            {"filename": "01.aiff", "size": 900},
            {"filename": "01.ape", "size": 900},
            {"filename": "01.wv", "size": 900},
            {"filename": "01.dsf", "size": 900},
            {"filename": "01.dff", "size": 900},
            {"filename": "01.aif", "size": 900}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;

    client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect("the folder's one importable file is queued");

    assert_eq!(
        vec![serde_json::json!({
            "username": "peer",
            "files": [{"filename": r"Album\01.mp3", "size": 100}],
            "options": {"destination": "Album"}
        })],
        batch_bodies(&server).await,
        "a file the import refuses is never downloaded",
    );
}

#[tokio::test]
async fn enqueue_leaves_out_a_listed_file_with_a_control_character_in_its_name() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [
            {"filename": "01 One.flac", "size": 100},
            {"filename": "02 Don\u{92}t.flac", "size": 100},
            {"filename": "03 Bonus\n.flac", "size": 100}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1", "t2"]))
        .mount(&server)
        .await;

    client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(2)))
        .await
        .expect("the folder's two other files are the ones its match counted");

    assert_eq!(
        vec![serde_json::json!({
            "username": "peer",
            "files": [
                {"filename": r"Album\01 One.flac", "size": 100},
                {"filename": "Album\\02 Don\u{92}t.flac", "size": 100}
            ],
            "options": {"destination": "Album"}
        })],
        batch_bodies(&server).await,
        "the file with the control character is not queued, a name in an older 8-bit encoding is",
    );
}

#[tokio::test]
async fn enqueue_queues_a_listed_file_whose_size_is_out_of_range_as_one_stating_none() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [
            {"filename": "01 One.flac", "size": 100},
            {"filename": "02 Two.flac", "size": -1},
            {"filename": "03 Three.flac"}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1", "t2", "t3"]))
        .mount(&server)
        .await;

    client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(3)))
        .await
        .expect("the folder is queued");

    assert_eq!(
        vec![serde_json::json!({
            "username": "peer",
            "files": [
                {"filename": r"Album\01 One.flac", "size": 100},
                {"filename": r"Album\02 Two.flac", "size": 0},
                {"filename": r"Album\03 Three.flac", "size": 0}
            ],
            "options": {"destination": "Album"}
        })],
        batch_bodies(&server).await,
        "every listed file is queued, a size out of range as a size not stated",
    );
}

#[tokio::test]
async fn enqueue_refuses_a_traversal_shaped_name_that_holds_a_control_character() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [
            {"filename": "01 One.flac", "size": 100},
            {"filename": "..\\evil\n.flac", "size": 100}
        ]}]),
    )
    .await;
    forbid_enqueue(&server).await;

    let refused = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await;

    assert!(
        matches!(
            refused,
            Err(DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                ..
            })
        ),
        "the whole copy is refused, not the one file left out: {refused:?}",
    );
}

#[tokio::test]
async fn enqueue_names_the_destination_only_by_a_sanitised_folder_name() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": r"Music\..", "files": [{"filename": "01.flac", "size": 100}]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .mount(&server)
        .await;

    client_for(&server)
        .enqueue(peer_folder("peer", r"Music\..", Some(1)))
        .await
        .expect("the folder is queued");

    let bodies = batch_bodies(&server).await;
    assert_eq!(
        vec!["-"],
        bodies
            .iter()
            .map(|body| body["options"]["destination"]
                .as_str()
                .expect("a destination"))
            .collect::<Vec<_>>(),
        "a peer's folder name never reaches the local path as a traversal token",
    );
}

#[tokio::test]
async fn enqueue_refuses_two_disc_folders_of_one_number() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([
            {"name": r"Music\Album", "files": []},
            {"name": r"Music\Album\CD1", "files": [{"filename": "01.flac", "size": 100}]},
            {"name": r"Music\Album\Disc 1", "files": [{"filename": "02.flac", "size": 100}]}
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(0)
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;

    let err = client_for(&server)
        .enqueue(disc_split(
            r"Music\Album",
            2,
            &[r"Music\Album\CD1", r"Music\Album\Disc 1"],
        ))
        .await
        .expect_err("both would land in one local disc folder");
    assert!(
        matches!(
            err,
            DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                ..
            }
        ),
        "two disc folders of one number are a rejection: {err:?}"
    );
}

#[tokio::test]
async fn enqueue_rejects_a_traversal_shaped_file_name_in_a_disc_folder() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([
            {"name": r"Music\Album", "files": []},
            {"name": r"Music\Album\CD1", "files": [{"filename": r"..\01.flac", "size": 100}]}
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(0)
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;

    let err = client_for(&server)
        .enqueue(disc_split(r"Music\Album", 1, &[r"Music\Album\CD1"]))
        .await
        .expect_err("a disc folder's names are held to the bare-component rule");
    assert!(
        matches!(
            err,
            DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                ..
            }
        ),
        "a traversal-shaped name in a disc folder is a rejection: {err:?}"
    );
}

#[tokio::test]
async fn enqueue_drops_what_it_queued_when_slskd_refuses_a_file_of_a_later_disc() {
    let server = MockServer::start().await;
    mount_two_disc_enqueue(
        &server,
        ResponseTemplate::new(207).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer",
                      "transfers": [{"id": "t2"}]},
            "failures": [{"filename": r"Music\Album\CD2\02.flac",
                          "message": "Transfer rejected: File not shared."}],
        })),
    )
    .await;
    expect_transfer_deletes(&server, &["t1", "t2"], "true", 1).await;

    let err = client_for(&server)
        .enqueue(disc_split(
            r"Music\Album",
            3,
            &[r"Music\Album\CD1", r"Music\Album\CD2"],
        ))
        .await
        .expect_err("a refused file fails the whole album");

    let DownloadError::CopyRefused {
        reason,
        fault: CopyFault::Peer,
    } = err
    else {
        panic!("a refused file is a rejection: {err:?}");
    };
    assert_eq!(
        "none of 3 files queued: slskd refused 1 (1 refused for another reason)", reason,
        "counted against the album's files by kind, never in slskd's words or the peer's \
             file name",
    );
}

#[tokio::test]
async fn enqueue_never_repeats_slskds_failure_text_in_its_reason() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [
            {"filename": "01.flac", "size": 100},
            {"filename": "02.flac", "size": 100},
            {"filename": "03.flac", "size": 100}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(ResponseTemplate::new(207).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer",
                      "transfers": [{"id": "t1"}]},
            "failures": [
                {"filename": r"Album\02.flac", "message": "Error: MARK_PEER_TEXT the peer said no"},
                {"filename": r"Album\03.flac", "message": "MARK_PEER_TEXT"}
            ],
        })))
        .mount(&server)
        .await;
    expect_transfer_deletes(&server, &["t1"], "true", 1).await;

    let err = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(3)))
        .await
        .expect_err("a folder with files slskd did not queue is not grabbed");

    let DownloadError::CopyRefused {
        reason,
        fault: CopyFault::Peer,
    } = err
    else {
        panic!("a file slskd did not queue is a rejection: {err:?}");
    };
    assert!(
        !reason.contains("MARK_PEER_TEXT"),
        "slskd's failure text never reaches the reason: {reason}"
    );
    assert_eq!(
        "none of 3 files queued: slskd refused 2 (1 failed to enqueue, 1 refused for another \
             reason)",
        reason,
        "each refused file counted by its kind",
    );
}

#[tokio::test]
async fn a_refused_batch_reason_never_repeats_slskds_message_text() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
    )
    .await;
    // slskd 0.26.2 answers an offline peer with 404 and the exception's
    // message, which names the peer, as the body.
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_string("User MARK_SLSKD_TEXT appears to be offline"),
        )
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect_err("a refused batch fails the grab");

    assert!(
        !err.to_string().contains("MARK_SLSKD_TEXT"),
        "the grab's reason never repeats slskd's message text: {err}"
    );
    assert_eq!(
        "download client rejected request: none of 1 file queued: slskd answered the batch \
             with a client error (404 Not Found)",
        err.to_string(),
        "the reason is the status in cider's words",
    );
}

#[tokio::test]
async fn enqueue_fails_when_slskd_refuses_every_file_of_a_folder() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": [{"filename": r"Album\01.flac", "message": "Failed to enqueue"}],
        })))
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect_err("an album none of whose files slskd queued is not grabbed");
    assert!(
        matches!(
            err,
            DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                ..
            }
        ),
        "an album slskd queued none of is a rejection: {err:?}"
    );
}

#[tokio::test]
async fn enqueue_fails_on_a_batch_answer_that_leaves_out_its_failures() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer",
                      "transfers": [{"id": "t1"}]},
        })))
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect_err("an answer slskd 0.26.2 never sends is not read as every file queued");
    assert_eq!(
        "download client error: slskd took the batch but its answer did not decode (line 1, \
             column 99)",
        err.to_string(),
        "an answer of another shape fails to decode, named in cider's words",
    );
}

#[tokio::test]
async fn enqueue_drops_the_discs_it_queued_on_each_refusal_status() {
    const REJECTED: &str = "download client rejected request: none of 3 files queued: slskd \
                                answered the batch with a client error";
    // 400: an slskd older than 0.26.0, which has no batch route; 404: the
    // peer is offline; 409: a batch id clash, never sent; 429: another
    // enqueue holds slskd's one enqueue slot; 500: slskd failed.
    for (status, expected) in [
        (400, format!("{REJECTED} (400 Bad Request)")),
        (
            401,
            "download client authentication failed: none of 3 files queued: slskd answered \
                 the batch with a client error (401 Unauthorized)"
                .to_owned(),
        ),
        (404, format!("{REJECTED} (404 Not Found)")),
        (409, format!("{REJECTED} (409 Conflict)")),
        (429, format!("{REJECTED} (429 Too Many Requests)")),
        (
            500,
            "download client unreachable: upstream 500 Internal Server Error: none of 3 files \
                 queued: slskd answered the batch with a server error (500 Internal Server Error)"
                .to_owned(),
        ),
        (
            302,
            "download client unreachable: upstream 302 Found: none of 3 files queued: slskd \
                 answered the batch with an unexpected status (302 Found)"
                .to_owned(),
        ),
    ] {
        let answer = ResponseTemplate::new(status).set_body_string(SLSKD_MARK);
        assert_eq!(
            expected,
            refused_two_disc_enqueue(answer).await,
            "{status}: the reason holds the status in cider's words, never slskd's answer",
        );
    }
}

#[tokio::test]
async fn enqueue_drops_the_discs_it_queued_on_an_undecodable_batch_answer() {
    let answer = ResponseTemplate::new(201).set_body_json(serde_json::json!(SLSKD_MARK));
    assert_eq!(
        "download client error: slskd took the batch but its answer did not decode (line 1, \
             column 19)",
        refused_two_disc_enqueue(answer).await,
        "an answer that does not decode is named in cider's words, never serde's quote of it",
    );
}

#[tokio::test]
async fn queue_aggregates_a_batch_and_reports_bytes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100, "bytesTransferred": 100},
                    {"id": "f2", "filename": "02.flac", "state": "InProgress", "size": 100, "bytesTransferred": 40}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("queue");
    assert_eq!(1, items.len());
    let item = &items[0];
    assert_eq!("slsk://peer/Album", item.handle.external_id);
    assert_eq!(QueueState::Downloading, item.state);
    assert_eq!(200, item.size_bytes);
    assert_eq!(140, item.downloaded_bytes);
    // content_path is the reconstructed host path; save_path is the dir.
    assert_eq!(PathBuf::from("/downloads/Album"), item.content_path);
    assert_eq!(PathBuf::from("/downloads"), item.save_path);
}

#[tokio::test]
async fn queue_reads_a_size_out_of_range_as_not_stated() {
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Odd", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": -1},
                    {"id": "f2", "filename": "02.flac", "state": "InProgress", "size": 200}
                ]},
                {"directory": "Album", "files": [
                    {"id": "f3", "filename": "01.flac", "state": "InProgress", "size": 100}
                ]}
            ]}
        ]),
    )
    .await;

    let sizes = client_with_dir(&server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("the queue reads")
        .into_iter()
        .map(|item| (item.handle.external_id, item.size_bytes))
        .collect::<Vec<_>>();

    assert_eq!(
        vec![
            ("slsk://peer/Odd".to_owned(), 200),
            ("slsk://peer/Album".to_owned(), 100),
        ],
        sizes,
        "a batch counts the sizes its files state",
    );
}

#[tokio::test]
async fn queue_reports_a_batch_whose_reported_sizes_sum_past_u64_max_as_errored() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Huge", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": u64::MAX, "bytesTransferred": u64::MAX},
                    {"id": "f2", "filename": "02.flac", "state": "InProgress", "size": 1, "bytesTransferred": 1}
                ]},
                {"directory": "Album", "files": [
                    {"id": "f3", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 40}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;

    let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("the queue reads");

    assert_eq!(
        vec![
            (
                "slsk://peer/Huge".to_owned(),
                QueueState::Errored {
                    reason: "slskd reported file sizes that sum past what cider counts".to_owned(),
                },
                0,
                0,
            ),
            (
                "slsk://peer/Album".to_owned(),
                QueueState::Downloading,
                100,
                40
            ),
        ],
        items
            .iter()
            .map(|item| (
                item.handle.external_id.clone(),
                item.state.clone(),
                item.size_bytes,
                item.downloaded_bytes,
            ))
            .collect::<Vec<_>>(),
        "the batch whose sizes overflow is reported errored with no sizes, the other one as \
             it stands",
    );
}

#[tokio::test]
async fn queue_reads_a_batch_a_peer_partly_refused_as_partially_completed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100, "bytesTransferred": 100},
                    {"id": "f2", "filename": "02.flac", "state": "Completed, Rejected", "size": 100, "bytesTransferred": 0}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("queue");
    assert_eq!(
        vec![(
            "slsk://peer/Album".to_owned(),
            QueueState::PartiallyCompleted {
                failures: TransferFailures::of([
                    TransferOutcome::Transferred,
                    TransferOutcome::Rejected,
                ])
                .expect("one refused file"),
            }
        )],
        items
            .into_iter()
            .map(|item| (item.handle.external_id, item.state))
            .collect::<Vec<_>>(),
        "a batch whose transfers all ended with one refused reads partially completed",
    );
}

async fn mount_album(server: &MockServer, files: Value) {
    mount_downloads(
        server,
        serde_json::json!([
            {"username": "peer", "directories": [{"directory": "Album", "files": files}]}
        ]),
    )
    .await;
}

fn undelivered(states: Vec<QueueState>) -> Vec<Option<String>> {
    states
        .into_iter()
        .map(|state| match state {
            QueueState::Undelivered { failures } => Some(failures.to_string()),
            _other => None,
        })
        .collect()
}

async fn album_state(server: &MockServer) -> Vec<QueueState> {
    client_with_dir(server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("queue")
        .into_iter()
        .map(|item| item.state)
        .collect()
}

#[tokio::test]
async fn queue_keeps_what_arrived_once_a_peer_left_the_rest_queued_for_a_day() {
    let day_ago = slskd_time_ago(SignedDuration::from_hours(25));
    let server = MockServer::start().await;
    mount_album(
        &server,
        serde_json::json!([
            {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100,
             "bytesTransferred": 100, "requestedAt": day_ago, "enqueuedAt": day_ago,
             "startedAt": day_ago, "endedAt": day_ago},
            {"id": "f2", "filename": "02.flac", "state": "Completed, Succeeded", "size": 100,
             "bytesTransferred": 100, "requestedAt": day_ago, "enqueuedAt": day_ago,
             "startedAt": day_ago, "endedAt": day_ago},
            {"id": "f3", "filename": "03.flac", "state": "Queued, Remotely", "size": 100,
             "bytesTransferred": 0, "requestedAt": day_ago, "enqueuedAt": day_ago}
        ]),
    )
    .await;
    assert_eq!(
        vec![QueueState::PartiallyCompleted {
            failures: TransferFailures::of([
                TransferOutcome::Transferred,
                TransferOutcome::Transferred,
                TransferOutcome::LeftWaiting,
            ])
            .expect("one file left waiting"),
        }],
        album_state(&server).await,
        "a batch nothing moved in for a day ends, its queued file not delivered",
    );
}

#[tokio::test]
async fn queue_ends_a_batch_no_peer_served_for_a_day_naming_why() {
    let day_ago = slskd_time_ago(SignedDuration::from_hours(25));
    let server = MockServer::start().await;
    mount_album(
        &server,
        serde_json::json!([
            {"id": "f1", "filename": "01.flac", "state": "Queued, Remotely", "size": 100,
             "bytesTransferred": 0, "requestedAt": day_ago, "enqueuedAt": day_ago},
            {"id": "f2", "filename": "02.flac", "state": "Queued, Remotely", "size": 100,
             "bytesTransferred": 0, "requestedAt": day_ago, "enqueuedAt": day_ago}
        ]),
    )
    .await;
    assert_eq!(
        vec![Some(
            "no file transferred: 2 still waiting in the peer's queue".to_owned()
        )],
        undelivered(album_state(&server).await),
        "a batch its peer never served for a day is undelivered, saying why",
    );
}

#[tokio::test]
async fn queue_counts_each_failure_of_a_batch_no_file_of_which_transferred() {
    let hour_ago = slskd_time_ago(SignedDuration::from_hours(1));
    let server = MockServer::start().await;
    mount_album(
        &server,
        serde_json::json!([
            {"id": "f1", "filename": "01.flac", "state": "Completed, Rejected", "size": 100,
             "bytesTransferred": 0, "requestedAt": hour_ago, "endedAt": hour_ago},
            {"id": "f2", "filename": "02.flac", "state": "Completed, Rejected", "size": 100,
             "bytesTransferred": 0, "requestedAt": hour_ago, "endedAt": hour_ago},
            {"id": "f3", "filename": "03.flac", "state": "Completed, TimedOut", "size": 100,
             "bytesTransferred": 0, "requestedAt": hour_ago, "endedAt": hour_ago}
        ]),
    )
    .await;
    assert_eq!(
        vec![Some(
            "no file transferred: 2 rejected by the peer, 1 timed out".to_owned()
        )],
        undelivered(album_state(&server).await),
        "the failure counts every file that failed, by why",
    );
}

#[tokio::test]
async fn queue_holds_a_batch_whose_file_just_timed_out_for_its_retry() {
    let minute_ago = slskd_time_ago(SignedDuration::from_mins(1));
    let server = MockServer::start().await;
    mount_album(
        &server,
        serde_json::json!([
            {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100,
             "bytesTransferred": 100, "requestedAt": minute_ago, "endedAt": minute_ago},
            {"id": "f2", "filename": "02.flac", "state": "Completed, TimedOut", "size": 100,
             "bytesTransferred": 0, "requestedAt": minute_ago, "endedAt": minute_ago}
        ]),
    )
    .await;
    assert_eq!(
        vec![QueueState::Queued],
        album_state(&server).await,
        "a file that timed out a minute ago still waits for its retry",
    );
}

#[tokio::test]
async fn resume_asks_the_peer_again_for_only_the_files_that_timed_out() {
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\02.flac", "Completed, TimedOut"),
                record("f3", r"Music\Album\03.flac", "Completed, Rejected"),
            ],
        ),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .and(wiremock::matchers::body_json(serde_json::json!({
            "username": "peer",
            "files": [{"filename": r"Music\Album\02.flac", "size": AUDIO.len()}],
            "options": {"destination": "Album"}
        })))
        .respond_with(batch_created(&["f4"]))
        .expect(1)
        .mount(&server)
        .await;

    client_for(&server)
        .resume(&batch_handle(r"Music\Album"))
        .await
        .expect("the timed-out file is requested again");
}

#[tokio::test]
async fn resume_of_a_batch_with_no_timed_out_file_requests_nothing() {
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        listing(
            r"Music\Album",
            &[
                record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                record("f2", r"Music\Album\02.flac", "Completed, Rejected"),
            ],
        ),
    )
    .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;

    client_for(&server)
        .resume(&batch_handle(r"Music\Album"))
        .await
        .expect("nothing to ask for is no failure");
}

#[tokio::test]
async fn resume_asks_again_for_a_timed_out_disc_file_into_its_disc_folder() {
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        two_disc_downloads("Completed, Succeeded", "Completed, TimedOut"),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .and(wiremock::matchers::body_json(serde_json::json!({
            "username": "peer",
            "files": [{"filename": r"Music\Album\CD2\01.flac", "size": AUDIO.len()}],
            "options": {"destination": "Album/Disc 2"}
        })))
        .respond_with(batch_created(&["f3"]))
        .expect(1)
        .mount(&server)
        .await;
    forbid_peer_enqueue(&server).await;

    client_for(&server)
        .resume(&batch_handle(r"Music\Album"))
        .await
        .expect("the timed-out disc file is requested again");
}

#[tokio::test]
async fn remove_drops_each_batch_transfer_record() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 40}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    expect_removal(&server, &["f1"]).await;
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: "slsk://peer/Album".to_owned(),
    };
    let downloads = TempDir::new().expect("tempdir");
    client_with_dir(&server, Some(downloads.path().to_path_buf()))
        .remove(&handle, true)
        .await
        .expect("remove");
}

// slskd 0.26's application state, cut to its `version` and `server` objects.
fn application(state: &str, connected: bool, logged_in: bool) -> serde_json::Value {
    serde_json::json!({
        "version": {"full": "0.26.2.0"},
        "server": {
            "address": "vps.slsknet.org",
            "ipEndPoint": "208.76.170.59:2271",
            "state": state,
            "isConnected": connected,
            "isConnecting": false,
            "isLoggedIn": logged_in,
            "isLoggingIn": false,
            "isTransitioning": !logged_in,
        },
    })
}

fn logged_in() -> serde_json::Value {
    application("Connected, LoggedIn", true, true)
}

async fn health_answering(body: serde_json::Value) -> Result<(), DownloadError> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    client_for(&server).health().await
}

#[tokio::test]
async fn health_passes_while_slskd_is_logged_in_to_soulseek() {
    health_answering(logged_in())
        .await
        .expect("a logged-in slskd is healthy");
}

#[tokio::test]
async fn health_fails_naming_the_state_while_slskd_is_off_the_soulseek_network() {
    for (state, connected) in [("Disconnecting", false), ("Connected", true)] {
        let err = health_answering(application(state, connected, false))
            .await
            .expect_err("an slskd not logged in to Soulseek is unhealthy");

        assert!(
            matches!(err, DownloadError::Offline { .. }),
            "slskd answered, so it is offline, not unreachable: {err:?}"
        );
        assert_eq!(
            format!(
                "download client error: slskd is not logged in to the Soulseek network \
                     (its server state is {state})"
            ),
            err.to_string(),
        );
    }
}

#[tokio::test]
async fn health_never_repeats_an_application_state_it_cannot_read() {
    for body in [
        serde_json::json!({"version": {"full": SLSKD_MARK}}),
        application(SLSKD_MARK, false, false),
    ] {
        let err = health_answering(body)
            .await
            .expect_err("an unreadable application state is unhealthy");

        assert!(
            err.to_string().starts_with(
                "download client error: slskd's answer to the health check did not decode"
            ) && !err.to_string().contains(SLSKD_MARK),
            "an unreadable state is worded in cider's words: {err}"
        );
    }
}

#[tokio::test]
async fn a_program_without_slskd_s_page_is_the_wrong_service() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let health = client_for(&server).health().await;
    assert!(
        matches!(&health, Err(DownloadError::Other { source }) if source.is::<WrongService>()),
        "a 404 on slskd's own page is another program's: {health:?}"
    );
}

#[tokio::test]
async fn health_auth_failed_on_401() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    assert!(matches!(
        client_for(&server).health().await,
        Err(DownloadError::AuthFailed { .. })
    ));
}

#[tokio::test]
async fn the_connection_reads_logged_in_disconnecting_and_every_other_state() {
    let mut read = Vec::new();
    for (state, connected, logged_in) in [
        ("Connected, LoggedIn", true, true),
        ("Disconnecting", false, false),
        ("Disconnected", false, false),
        ("Connected, LoggingIn", true, false),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(application(state, connected, logged_in)),
            )
            .mount(&server)
            .await;
        read.push(
            client_for(&server)
                .connection()
                .await
                .expect("the server state reads"),
        );
    }
    assert_eq!(
        vec![
            Connection::LoggedIn,
            Connection::Disconnecting,
            Connection::NotLoggedIn,
            Connection::NotLoggedIn,
        ],
        read,
    );
}

#[tokio::test]
async fn the_connection_read_needs_no_downloads_directory() {
    let dir = TempDir::new().expect("tempdir");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(application(
            "Disconnecting",
            false,
            false,
        )))
        .mount(&server)
        .await;
    let client = client_with_dir(&server, Some(dir.path().join("does-not-exist")));

    assert!(
        matches!(
            client.health().await,
            Err(DownloadError::FolderUnread { .. })
        ),
        "the probe fails on the missing downloads directory"
    );
    assert_eq!(
        Connection::Disconnecting,
        client
            .connection()
            .await
            .expect("the server state reads without the directory"),
    );
}

#[tokio::test]
async fn reconnect_puts_slskds_server_route_with_the_key_and_no_body() {
    for status in [200_u16, 205] {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v0/server"))
            .and(header("x-api-key", "k"))
            .and(|request: &Request| {
                request.body.is_empty() && !request.headers.contains_key("content-type")
            })
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&server)
            .await;

        client_for(&server)
            .reconnect()
            .await
            .unwrap_or_else(|err| panic!("slskd's {status} is a reconnect: {err}"));
    }
}

#[tokio::test]
async fn a_reconnect_slskd_forbids_is_an_auth_failure_in_ciders_words() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v0/server"))
        .respond_with(ResponseTemplate::new(403).set_body_string(SLSKD_MARK))
        .mount(&server)
        .await;

    let err = client_for(&server)
        .reconnect()
        .await
        .expect_err("slskd refused the reconnect");

    assert!(
        matches!(err, DownloadError::AuthFailed { .. }),
        "a 403 is the key's refusal: {err:?}"
    );
    assert_eq!(
        "download client authentication failed: slskd answered the reconnect with a client \
             error (403 Forbidden)",
        err.to_string(),
    );
}

#[tokio::test]
async fn every_slskd_call_carries_the_api_key_header() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listing(
            r"Album",
            &[record("t1", r"Album\01.flac", "Completed, Succeeded")],
        )))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v0/server"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: "slsk://peer/Album".to_owned(),
    };

    client
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect("the folder is queued");
    client.health().await.expect("the probe passes");
    client.queue().await.expect("the queue reads");
    client.resume(&handle).await.expect("the resume reads");
    client
        .remove(&handle, false)
        .await
        .expect("the records are dropped");
    client.connection().await.expect("the server state reads");
    client.reconnect().await.expect("the reconnect is taken");

    let sent: Vec<String> = server
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .map(|request| {
            let key = request
                .headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("<none>");
            let query = request
                .url
                .query()
                .map(|query| format!("?{query}"))
                .unwrap_or_default();
            format!(
                "{} {}{query} x-api-key: {key}",
                request.method,
                request.url.path()
            )
        })
        .collect();
    assert_eq!(
        vec![
            "POST /api/v0/users/peer/directory x-api-key: k",
            "POST /api/v0/transfers/downloads/batches x-api-key: k",
            "GET /api/v0/application x-api-key: k",
            "GET /api/v0/transfers/downloads x-api-key: k",
            "GET /api/v0/transfers/downloads x-api-key: k",
            "GET /api/v0/transfers/downloads x-api-key: k",
            "DELETE /api/v0/transfers/downloads/peer/t1?remove=true x-api-key: k",
            "GET /api/v0/application x-api-key: k",
            "PUT /api/v0/server x-api-key: k",
        ],
        sent
    );
}

#[tokio::test]
async fn a_redirect_is_never_followed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/elsewhere"))
        .mount(&server)
        .await;
    Mock::given(path("/elsewhere"))
        .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
        .expect(0)
        .mount(&server)
        .await;

    let err = client_for(&server)
        .health()
        .await
        .expect_err("the redirect is not followed");

    assert!(
        matches!(
            &err,
            DownloadError::Unreachable { source: HttpError::Upstream { status, .. } }
                if status.as_u16() == 302
        ),
        "the 3xx is returned as a failure: {err:?}"
    );
}

#[tokio::test]
async fn a_host_name_resolving_to_a_blocked_address_is_never_dialled() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
        .expect(0)
        .mount(&server)
        .await;
    let client = SoulseekClient::create(
        DownloadClientId::new(1),
        "slskd".to_owned(),
        BaseUrl::parse(&format!("http://localhost:{}", server.address().port())).expect("url"),
        None,
        None,
        PathMappings::default(),
        EgressGuard::new(|_| Some("the address is blocked".to_owned())),
    )
    .expect("create");

    let err = client.health().await.expect_err("the guard refuses slskd");

    assert_eq!(
        Some("the address is blocked"),
        err.egress_refusal(),
        "the egress guard's refusal is the failure: {err:?}"
    );
}

#[tokio::test]
async fn a_refused_queue_read_or_health_probe_never_repeats_slskds_answer() {
    for status in [400_u16, 500] {
        let server = MockServer::start().await;
        for route in ["/api/v0/transfers/downloads", "/api/v0/application"] {
            Mock::given(method("GET"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(status).set_body_string(SLSKD_MARK))
                .mount(&server)
                .await;
        }
        Mock::given(method("PUT"))
            .and(path("/api/v0/server"))
            .respond_with(ResponseTemplate::new(status).set_body_string(SLSKD_MARK))
            .mount(&server)
            .await;
        let client = client_for(&server);

        let queue = client.queue().await.expect_err("slskd refused the listing");
        let health = client.health().await.expect_err("slskd refused the probe");
        let reconnect = client
            .reconnect()
            .await
            .expect_err("slskd refused the reconnect");

        assert!(
            [&queue, &health, &reconnect]
                .iter()
                .all(|err| !err.to_string().contains(SLSKD_MARK)),
            "a {status} from slskd is worded in cider's words, never slskd's text: \
                 queue `{queue}`, health `{health}`, reconnect `{reconnect}`"
        );
    }
}

#[tokio::test]
async fn a_queue_listing_that_does_not_decode_never_repeats_its_text() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [{"directory": "Album", "files": [
                {"id": "f1", "filename": "Album\\01.flac", "state": "Completed, Succeeded",
                 "size": 1, "bytesTransferred": SLSKD_MARK}
            ]}]}
        ])))
        .mount(&server)
        .await;

    let err = client_for(&server)
        .queue()
        .await
        .expect_err("a listing of the wrong shape fails the read");

    assert!(
        !err.to_string().contains(SLSKD_MARK),
        "an undecodable listing is worded in cider's words, never the text it carried: {err}"
    );
}

#[tokio::test]
async fn health_passes_when_the_downloads_dir_is_readable() {
    let dir = TempDir::new().expect("tempdir");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
        .mount(&server)
        .await;
    client_with_dir(&server, Some(dir.path().to_path_buf()))
        .health()
        .await
        .expect("readable downloads dir + reachable slskd is healthy");
}

#[tokio::test]
async fn health_fails_before_the_network_when_the_downloads_dir_is_missing() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("does-not-exist");
    // No slskd mock is mounted: the readability check must fail first, so the
    // probe never reaches the network.
    let server = MockServer::start().await;
    assert!(matches!(
        client_with_dir(&server, Some(missing)).health().await,
        Err(DownloadError::FolderUnread { .. })
    ));
}

#[test]
fn external_id_is_unambiguous_across_the_peer_dir_split() {
    // A `/` in the peer must not let peer `a/b`+dir `c` collide with peer
    // `a`+dir `b/c` -- a collision would let remove() purge a different batch.
    assert_ne!(batch_external_id("a/b", "c"), batch_external_id("a", "b/c"));
    assert_eq!(
        Some(("a/b".to_owned(), "c".to_owned())),
        split_external_id(&batch_external_id("a/b", "c"))
    );
}

#[tokio::test]
async fn enqueue_percent_encodes_a_malicious_peer_in_the_path() {
    // A username carrying URL metacharacters must hit the ENCODED directory
    // endpoint, never split the path or redirect the request.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/ev%2Fil%3Fx%23y/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [{"filename": "01.flac", "size": 100}]
            }])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"username": "ev/il?x#y"}),
        ))
        .respond_with(batch_created(&["t1"]))
        .expect(1)
        .mount(&server)
        .await;
    client_for(&server)
        .enqueue(peer_folder("ev/il?x#y", "Album", Some(1)))
        .await
        .expect("enqueue");
}

#[test]
fn external_id_normalizes_a_trailing_separator() {
    assert_eq!(
        batch_external_id("p", "Album"),
        batch_external_id("p", "Album/")
    );
    assert_eq!(
        batch_external_id("p", "Album"),
        batch_external_id("p", r"Album\")
    );
}

// A stored handle must keep matching its live batch, byte for byte.
#[test]
fn a_batch_handle_spells_its_peer_and_folder_as_stored_grabs_do() {
    let handles: Vec<String> = [
        ("Peer", "Album"),
        ("MixedCase", "Album/"),
        ("a/b", r"Music\Album\"),
        ("ev/il?x#y", r"Music\.."),
        ("Ünï", "a.b"),
        ("Peer", "Déjà Vu"),
        ("Peer", ".."),
    ]
    .into_iter()
    .map(|(peer, dir)| batch_external_id(peer, dir))
    .collect();
    assert_eq!(
        vec![
            "slsk://Peer/Album",
            "slsk://MixedCase/Album",
            "slsk://a%2Fb/Music%5CAlbum",
            "slsk://ev%2Fil%3Fx%23y/Music%5C%2E%2E",
            "slsk://%C3%9Cn%C3%AF/a%2Eb",
            "slsk://Peer/D%C3%A9j%C3%A0%20Vu",
            "slsk://Peer/%2E%2E",
        ],
        handles,
    );
}

#[tokio::test]
async fn queue_parses_a_floating_point_average_speed() {
    // slskd reports averageSpeed as a computed float (bytes/sec); a u64 field
    // rejected it with "invalid type: floating point, expected u64", failing
    // the whole queue snapshot once the queue polls the soulseek client.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Music\\Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 50, "averageSpeed": 792_871.855_444_669_3_f64}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    let items = client_full(
        &server,
        Some(PathBuf::from("/downloads")),
        PathMappings::default(),
    )
    .queue()
    .await
    .expect("queue must parse a float averageSpeed");
    assert_eq!(1, items.len());
    assert_eq!(792_872, items[0].speed_bytes_per_sec);
}

#[tokio::test]
async fn queue_reconstructs_content_path_across_a_path_mapping() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Music\\Great Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    // slskd reports the downloads dir as /downloads (container); the host sees
    // it at /mnt/host/dl, and the folder name is the last path component.
    let mappings = PathMappings::from_pairs([("/downloads".to_owned(), "/mnt/host/dl".to_owned())]);
    let items = client_full(&server, Some(PathBuf::from("/downloads")), mappings)
        .queue()
        .await
        .expect("queue");
    assert_eq!(1, items.len());
    assert_eq!(
        PathBuf::from("/mnt/host/dl/Great Album"),
        items[0].content_path
    );
    assert_eq!(PathBuf::from("/mnt/host/dl"), items[0].save_path);
}

#[tokio::test]
async fn queue_sanitises_a_traversal_folder_name_into_the_content_path() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Music\\..", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("queue");
    assert_eq!(1, items.len());
    // The `..` folder name is neutralised so it cannot escape the downloads dir.
    assert_eq!(PathBuf::from("/downloads/-"), items[0].content_path);
}

#[tokio::test]
async fn queue_omits_a_folder_when_no_downloads_dir_is_configured() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    // A client with no configured downloads dir cannot reconstruct a path, so
    // the folder is omitted rather than emitted with a bare, unimportable name.
    let items = client_for(&server).queue().await.expect("queue");
    assert!(items.is_empty());
}

#[tokio::test]
async fn queue_reads_a_disc_split_album_as_one_batch_in_its_album_folder() {
    let server = MockServer::start().await;
    mount_downloads(
        &server,
        two_disc_downloads("Completed, Succeeded", "Completed, Succeeded"),
    )
    .await;

    let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("queue");

    let album_bytes =
        u64::try_from(2 * AUDIO.len()).expect("the two fixture files' bytes fit a u64");
    assert_eq!(
        vec![QueueItem {
            handle: batch_handle(r"Music\Album"),
            name: "Album".to_owned(),
            client: "slskd".to_owned(),
            category: String::new(),
            progress: 1.0,
            state: QueueState::Completed,
            size_bytes: album_bytes,
            downloaded_bytes: album_bytes,
            speed_bytes_per_sec: 0,
            eta: None,
            save_path: PathBuf::from("/downloads"),
            content_path: PathBuf::from("/downloads/Album"),
        }],
        items,
        "both discs read as one batch, keyed and placed by the album folder",
    );
}

#[tokio::test]
async fn queue_maps_an_empty_batch_as_non_terminal_not_completed() {
    // A directory node with an absent/empty files array must NOT read Completed
    // (0/0 bytes) -- that would fire the import on nothing.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [{"directory": "Album"}]}
        ])))
        .mount(&server)
        .await;
    let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
        .queue()
        .await
        .expect("queue");
    assert_eq!(1, items.len());
    assert_eq!(QueueState::Queued, items[0].state);
}

#[tokio::test]
async fn remove_attempts_every_delete_and_errors_when_one_fails() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 10},
                    {"id": "f2", "filename": "02.flac", "state": "InProgress", "size": 100, "bytesTransferred": 10}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    // f1's delete fails, f2's succeeds -- BOTH must be attempted (no leak), and
    // remove must surface an error.
    Mock::given(method("DELETE"))
        .and(path("/api/v0/transfers/downloads/peer/f1"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v0/transfers/downloads/peer/f2"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: "slsk://peer/Album".to_owned(),
    };
    assert!(matches!(
        client_for(&server).remove(&handle, false).await,
        Err(DownloadError::Rejected { .. })
    ));
}

#[tokio::test]
async fn a_transfer_delete_encodes_the_peer_and_id_as_one_segment_each() {
    const TRANSFER: &str = "0f8a2b1c-3d4e-4f50-8a6b-7c8d9e0f1a2b";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "a b/c", "directories": [
                {"directory": "Album", "files": [
                    {"id": TRANSFER, "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 10}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!(
            "/api/v0/transfers/downloads/a%20b%2Fc/{TRANSFER}"
        )))
        .and(query_param("remove", "true"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: "slsk://a%20b%2Fc/Album".to_owned(),
    };
    client_for(&server)
        .remove(&handle, false)
        .await
        .expect("the transfer delete reaches slskd");
}

#[tokio::test]
async fn remove_reports_each_transfer_delete_failure_in_cider_s_words() {
    const LAST: &str =
        "download client rejected request: 1 of 1 Soulseek transfer delete(s) failed; last:";
    for (status, expected) in [
        (
            400,
            format!(
                "{LAST} download client rejected request: slskd answered the transfer delete \
                     with a client error (400 Bad Request)"
            ),
        ),
        (
            401,
            format!(
                "{LAST} download client authentication failed: slskd answered the transfer \
                     delete with a client error (401 Unauthorized)"
            ),
        ),
        (
            404,
            format!(
                "{LAST} download client rejected request: slskd answered the transfer delete \
                     with a client error (404 Not Found)"
            ),
        ),
        (
            500,
            format!(
                "{LAST} download client unreachable: upstream 500 Internal Server Error: slskd \
                     answered the transfer delete with a server error (500 Internal Server Error)"
            ),
        ),
        (
            302,
            format!(
                "{LAST} download client unreachable: upstream 302 Found: slskd answered the \
                     transfer delete with an unexpected status (302 Found)"
            ),
        ),
    ] {
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                "Album",
                &[record("f1", r"Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v0/transfers/downloads/peer/f1"))
            .respond_with(ResponseTemplate::new(status).set_body_string(SLSKD_MARK))
            .mount(&server)
            .await;

        let err = client_for(&server)
            .remove(&batch_handle("Album"), false)
            .await
            .expect_err("a delete slskd refused fails the removal");
        assert_eq!(
            expected,
            err.to_string(),
            "{status}: the delete's failure in cider's words, never slskd's answer",
        );
    }
}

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
async fn enqueue_parses_the_live_array_shape_and_enqueues_full_remote_paths() {
    // The verbatim slskd 0.25.1 directory-listing shape: an ARRAY of
    // directory entries whose `files[*].filename` is RELATIVE to the entry's
    // full `name`.
    let remote_dir = r"@@wmdov\-   N E W   -\Brock Berrigan - Welcome Back";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "name": remote_dir,
                "fileCount": 2,
                "files": [
                    {"attributeCount": 0, "attributes": [], "code": 1, "extension": "",
                     "filename": "01 - Brock Berrigan - Welcome Back.flac", "size": 1_521_945},
                    {"attributeCount": 0, "attributes": [], "code": 1, "extension": "",
                     "filename": "cover.jpg", "size": 5}
                ]
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(1)
        .mount(&server)
        .await;
    client_for(&server)
        .enqueue(peer_folder("peer", remote_dir, Some(1)))
        .await
        .expect("the live array shape must parse and the one audio file must enqueue");
    // The audio file reached enqueue with its FULL remote path (the entry's
    // name joined to the relative filename by a backslash), not the bare
    // relative name slskd returned.
    let requests = server.received_requests().await.expect("recorded requests");
    let enqueue = requests
        .iter()
        .find(|r| r.url.path() == BATCHES)
        .expect("an enqueue request was sent");
    let payload: Value = serde_json::from_slice(&enqueue.body).expect("enqueue body is json");
    let files = payload["files"]
        .as_array()
        .expect("the batch carries its files");
    assert_eq!(1, files.len(), "only the audio file, not the cover art");
    assert_eq!(
        format!(r"{remote_dir}\01 - Brock Berrigan - Welcome Back.flac"),
        files[0]["filename"].as_str().expect("filename string"),
    );
}

#[tokio::test]
async fn enqueue_counts_only_the_requested_directory_not_nested_entries() {
    // slskd can return the requested folder AND nested subdirectory entries in
    // the same array. The count gate must weigh only the requested folder's
    // audio (one file here); flattening the nested entry's two files would push
    // the live count to three and wrongly reject the grab as drifted.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"name": "Album", "files": [{"filename": "01.flac", "size": 100}]},
            {"name": r"Album\Bonus", "files": [
                {"filename": "02.flac", "size": 100},
                {"filename": "03.flac", "size": 100}
            ]}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(1)
        .mount(&server)
        .await;
    client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect("only the requested folder's single audio file is counted and enqueued");
    let requests = server.received_requests().await.expect("recorded requests");
    let enqueue = requests
        .iter()
        .find(|r| r.url.path() == BATCHES)
        .expect("an enqueue request was sent");
    let payload: Value = serde_json::from_slice(&enqueue.body).expect("enqueue body is json");
    let files = payload["files"]
        .as_array()
        .expect("the batch carries its files");
    assert_eq!(
        1,
        files.len(),
        "nested-subdirectory files must not be enqueued"
    );
    assert_eq!(
        r"Album\01.flac",
        files[0]["filename"].as_str().expect("filename string"),
    );
}

#[tokio::test]
async fn enqueue_fails_closed_when_the_requested_directory_is_absent() {
    // The peer returns a listing that does not include the requested folder
    // (only an unrelated entry). With nothing to count against the match-time
    // expectation, the grab must be refused rather than guessing at an entry.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"name": r"Some\Other Folder", "files": [{"filename": "01.flac", "size": 100}]}
        ])))
        .mount(&server)
        .await;
    assert!(matches!(
        client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await,
        Err(DownloadError::CopyRefused {
            fault: CopyFault::Peer,
            ..
        })
    ));
}

#[tokio::test]
async fn enqueue_rejects_a_traversal_shaped_listing_filename() {
    // Defense-in-depth: slskd's directory listing returns each file's
    // name RELATIVE to the requested folder — a bare component with no
    // separator. A separator- or
    // traversal-bearing listing filename is a drifted or hostile peer response;
    // forwarding it verbatim would point the enqueue at an arbitrary remote
    // path, so the grab fails closed and no enqueue request is sent.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [{"filename": r"..\..\..\Windows\evil.flac", "size": 100}]
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    assert!(
        matches!(
            client_for(&server)
                .enqueue(peer_folder("peer", "Album", Some(1)))
                .await,
            Err(DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                ..
            })
        ),
        "a traversal-shaped listing filename must be rejected before enqueue",
    );
    assert!(
        !server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .any(|r| r.url.path() == BATCHES),
        "no enqueue request is sent for a rejected grab",
    );
}

async fn forbid_enqueue(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(server)
        .await;
}

#[tokio::test]
async fn enqueue_rejects_a_folder_listing_slskd_fails_on_the_peer() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string("Failed to establish a direct or indirect message connection"),
        )
        .mount(&server)
        .await;
    forbid_enqueue(&server).await;

    let err = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect_err("a peer that never answered cannot be grabbed");

    let DownloadError::CopyRefused {
        reason,
        fault: CopyFault::Peer,
    } = err
    else {
        panic!("a peer failure is not slskd being unreachable: {err:?}");
    };
    assert_eq!(
        PEER_SILENT, reason,
        "the fixed peer-silent reason, never slskd's own error text"
    );
}

#[tokio::test]
async fn enqueue_rejects_a_folder_listing_that_outlasts_its_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    forbid_enqueue(&server).await;
    let mut client = client_for(&server);
    client.listing_timeout = Duration::from_millis(100);

    let result = client.enqueue(peer_folder("peer", "Album", Some(1))).await;

    let Err(DownloadError::CopyRefused {
        reason,
        fault: CopyFault::Peer,
    }) = result
    else {
        panic!("slskd still waiting on the peer is not slskd being unreachable: {result:?}");
    };
    assert_eq!(
        PEER_SILENT, reason,
        "a listing slskd never answered in time is the peer staying silent"
    );
}

#[tokio::test]
async fn enqueue_is_unreachable_when_slskd_refuses_the_connection() {
    let client = SoulseekClient::create(
        DownloadClientId::new(1),
        "slskd".to_owned(),
        BaseUrl::parse("http://127.0.0.1:1").expect("url"),
        None,
        None,
        PathMappings::default(),
        test_util::open_egress(),
    )
    .expect("create");

    let result = client.enqueue(peer_folder("peer", "Album", Some(1))).await;

    assert!(
        matches!(result, Err(DownloadError::Unreachable { .. })),
        "a refused connection is slskd being unreachable: {result:?}"
    );
}

#[tokio::test]
async fn enqueue_is_unreachable_when_the_batch_enqueue_fails_server_side() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [{"filename": "01.flac", "size": 100}]
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let result = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await;

    assert!(
        matches!(result, Err(DownloadError::Unreachable { .. })),
        "a 5xx from any endpoint but the folder listing is slskd failing: {result:?}"
    );
}

#[tokio::test]
async fn enqueue_is_an_auth_failure_when_slskd_refuses_the_folder_listing_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    forbid_enqueue(&server).await;

    let result = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await;

    assert!(
        matches!(result, Err(DownloadError::AuthFailed { .. })),
        "a rejected api key on the folder listing is not a silent peer: {result:?}"
    );
}

#[tokio::test]
async fn enqueue_reports_each_folder_listing_failure_in_cider_s_words() {
    const REJECTED: &str =
        "download client rejected request: slskd answered the folder listing with a client error";
    for (answer, expected) in [
        (
            ResponseTemplate::new(400).set_body_string(SLSKD_MARK),
            format!("{REJECTED} (400 Bad Request)"),
        ),
        (
            ResponseTemplate::new(401).set_body_string(SLSKD_MARK),
            "download client authentication failed: slskd answered the folder listing with a \
                 client error (401 Unauthorized)"
                .to_owned(),
        ),
        (
            ResponseTemplate::new(404).set_body_string(SLSKD_MARK),
            format!("{REJECTED} (404 Not Found)"),
        ),
        (
            ResponseTemplate::new(500).set_body_string(SLSKD_MARK),
            format!("the release's copy was refused: {PEER_SILENT}"),
        ),
        (
            ResponseTemplate::new(302).set_body_string(SLSKD_MARK),
            "download client unreachable: upstream 302 Found: slskd answered the folder \
                 listing with an unexpected status (302 Found)"
                .to_owned(),
        ),
        (
            ResponseTemplate::new(200).set_body_json(serde_json::json!(SLSKD_MARK)),
            "download client error: slskd's answer to the folder listing did not decode \
                 (line 1, column 19)"
                .to_owned(),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(answer)
            .mount(&server)
            .await;
        forbid_enqueue(&server).await;

        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("a folder slskd did not list cannot be grabbed");
        assert_eq!(
            expected,
            err.to_string(),
            "the listing's failure in cider's words, never slskd's answer",
        );
    }
}

#[tokio::test]
async fn a_failed_enqueue_reason_never_repeats_slskds_listing_text() {
    let server = MockServer::start().await;
    // slskd 0.26.2 answers a listing of an offline peer with 404 and the
    // exception's message, which names the peer, as the body.
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_string("User MARK_SLSKD_TEXT appears to be offline"),
        )
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect_err("an offline peer fails the grab");

    assert!(
        !err.to_string().contains("MARK_SLSKD_TEXT"),
        "a failed enqueue's reason is cider's own words, never slskd's text: {err}"
    );
}

#[tokio::test]
async fn a_soulseek_item_enqueue_queues_only_the_named_file() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": r"Music\Comp", "files": [
            {"filename": "01 - One.flac", "size": 100},
            {"filename": "02 - Two.flac", "size": 200},
            {"filename": "cover.jpg", "size": 5}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(1)
        .mount(&server)
        .await;

    let handle = client_for(&server)
        .enqueue(peer_file("peer", r"Music\Comp", "02 - Two.flac"))
        .await
        .expect("the named file is queued");

    assert_eq!(
        batch_external_id("peer", r"Music\Comp"),
        handle.external_id,
        "the item's handle is its folder's batch handle",
    );
    assert_eq!(
        vec![serde_json::json!({
            "username": "peer",
            "files": [{"filename": r"Music\Comp\02 - Two.flac", "size": 200}],
            "options": {"destination": "Comp"}
        })],
        batch_bodies(&server).await,
        "only the named file is queued, into the folder's own destination",
    );
}

#[tokio::test]
async fn a_soulseek_item_enqueue_refuses_a_file_the_peer_no_longer_lists() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": r"Music\Comp", "files": [
            {"filename": "01 - One.flac", "size": 100}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(0)
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(peer_file("peer", r"Music\Comp", "02 - Two.flac"))
        .await
        .expect_err("a file the peer no longer lists is refused");

    assert!(
        matches!(
            &err,
            DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                reason,
            } if reason == FILE_NOT_LISTED
        ),
        "the peer's refusal for a file it no longer lists: {err:?}",
    );
}

#[tokio::test]
async fn a_soulseek_item_enqueue_refuses_a_folder_the_peer_no_longer_lists() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": r"Music\Other", "files": [
            {"filename": "02 - Two.flac", "size": 100}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["t1"]))
        .expect(0)
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(peer_file("peer", r"Music\Comp", "02 - Two.flac"))
        .await
        .expect_err("a folder the listing leaves out is refused");

    assert!(
        matches!(
            &err,
            DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                reason,
            } if reason == FOLDER_NOT_LISTED
        ),
        "the peer's refusal for a folder its listing leaves out: {err:?}",
    );
}

#[test]
fn a_peer_file_path_splits_at_its_last_separator_of_either_kind() {
    let split = |path| PeerFile::of(path).map(|file| (file.folder(), file.name()));
    assert_eq!(
        (
            Some((r"@@abc\Music\Comp", "05 - Five.flac")),
            Some(("Music/Comp", "05 - Five.flac")),
            None,
            None,
        ),
        (
            split(r"@@abc\Music\Comp\05 - Five.flac"),
            split("Music/Comp/05 - Five.flac"),
            split(r"Music\Comp\"),
            split(r"Music\Comp\.."),
        ),
        "the last separator of either kind splits folder from file; a folder or `..` names no file",
    );
}

#[tokio::test]
async fn a_soulseek_item_from_a_disc_subfolder_is_listed_under_its_album_folder_handle() {
    let server = MockServer::start().await;
    mount_listing(
        &server,
        serde_json::json!([{"name": r"Music\Comp\CD2", "files": [
            {"filename": "04 - Four.flac", "size": 100},
            {"filename": "05 - Five.flac", "size": 100}
        ]}]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(batch_created(&["f2"]))
        .expect(1)
        .mount(&server)
        .await;
    mount_downloads(
        &server,
        serde_json::json!([{"username": "peer", "directories": [{
            "directory": r"Music\Comp\CD2",
            "files": [record("f2", r"Music\Comp\CD2\05 - Five.flac", "Completed, Succeeded")]
        }]}]),
    )
    .await;
    let client = client_with_dir(&server, Some(PathBuf::from("/downloads")));

    let handle = client
        .enqueue(peer_file("peer", r"Music\Comp\CD2", "05 - Five.flac"))
        .await
        .expect("the disc folder's file is queued");
    let items = client.queue().await.expect("the queue reads");

    assert_eq!(
        "Comp/Disc 2",
        batch_bodies(&server).await[0]["options"]["destination"],
        "the file lands in the album folder's own disc folder",
    );
    assert_eq!(
        vec![(handle, PathBuf::from("/downloads/Comp"))],
        items
            .into_iter()
            .map(|item| (item.handle, item.content_path))
            .collect::<Vec<_>>(),
        "the queue lists the grab under the handle it returned, at the album folder",
    );
    assert_eq!(
        PathBuf::from("/downloads/Comp/Disc 2/05 - Five.flac"),
        PathBuf::from("/downloads/Comp").join(
            PeerFile::of(r"Music\Comp\CD2\05 - Five.flac")
                .expect("the link names a file in a disc folder")
                .content_file()
        ),
        "the content path joined with the file's content path is where the batch writes it",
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

async fn mount_downloads(server: &MockServer, users: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(users))
        .mount(server)
        .await;
}

async fn mount_batch(server: &MockServer, users: Value) {
    let completions: Vec<Value> = users
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|user| user["directories"].as_array().into_iter().flatten())
        .flat_map(|directory| {
            let destination =
                AlbumFolder::of(directory["directory"].as_str().expect("a directory"))
                    .destination();
            directory["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|file| file["state"] == "Completed, Succeeded")
                .map(|file| {
                    let name = sanitise_component(last_component(
                        file["filename"].as_str().expect("a name"),
                    ));
                    completion(
                        file["id"].as_str().expect("an id"),
                        &format!("/downloads/{destination}/{name}"),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    mount_downloads(server, users).await;
    mount_events(server, &completions).await;
}

async fn mount_events(server: &MockServer, events: &[Value]) {
    Mock::given(method("GET"))
        .and(path("/api/v0/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(events))
        .mount(server)
        .await;
}

fn completion(id: &str, local_filename: &str) -> Value {
    serde_json::json!({
        "timestamp": "2026-11-21T10:42:00.1234567",
        "type": "DownloadFileComplete",
        "data": serde_json::json!({
            "version": 0,
            "localFilename": local_filename,
            "remoteFilename": r"Music\Album\01.flac",
            "transfer": {"id": id, "size": AUDIO.len(), "state": "Completed, Succeeded"},
        })
        .to_string(),
        "id": "0e8ee5f2-d95f-43aa-8951-713d3013a232",
    })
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

async fn mount_listing(server: &MockServer, entries: Value) {
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(ResponseTemplate::new(200).set_body_json(entries))
        .mount(server)
        .await;
}

async fn mount_listing_of(server: &MockServer, directory: &str, entries: Value, times: u64) {
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .and(wiremock::matchers::body_json(
            serde_json::json!({"directory": directory}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(entries))
        .expect(times)
        .mount(server)
        .await;
}

async fn mount_slow_listings(server: &MockServer, delay: Duration) {
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(move |request: &Request| {
            let directory = serde_json::from_slice::<Value>(&request.body)
                .ok()
                .and_then(|body| body["directory"].as_str().map(str::to_owned))
                .unwrap_or_default();
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!([{
                    "name": directory,
                    "files": [{"filename": "01.flac", "size": 1}]
                }]))
                .set_delay(delay)
        })
        .mount(server)
        .await;
}

// slskd 0.26.2's batch route: it takes the peer, each file's name and size
// and the destination, and answers 400 when one request names a file twice.
async fn mount_slskd_batches(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .and(|request: &Request| batch_filenames(request).is_some())
        .respond_with(|request: &Request| {
            let filenames = batch_filenames(request).unwrap_or_default();
            let distinct: BTreeSet<&String> = filenames.iter().collect();
            if distinct.len() < filenames.len() {
                ResponseTemplate::new(400)
                    .set_body_string("Two or more files in the request are repeated")
            } else {
                let ids: Vec<String> = (0..filenames.len()).map(|n| format!("t{n}")).collect();
                batch_created(&ids.iter().map(String::as_str).collect::<Vec<_>>())
            }
        })
        .mount(server)
        .await;
}

fn batch_filenames(request: &Request) -> Option<Vec<String>> {
    let body: Value = serde_json::from_slice(&request.body).ok()?;
    body["username"].as_str()?;
    body["options"]["destination"].as_str()?;
    body["files"]
        .as_array()?
        .iter()
        .map(|file| {
            file["size"].as_u64()?;
            file["filename"].as_str().map(str::to_owned)
        })
        .collect()
}

fn batch_created(transfer_ids: &[&str]) -> ResponseTemplate {
    let transfers: Vec<Value> = transfer_ids
        .iter()
        .map(|id| serde_json::json!({"id": id, "username": "peer"}))
        .collect();
    ResponseTemplate::new(201).set_body_json(serde_json::json!({
        "batch": {
            "id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11",
            "username": "peer",
            "transfers": transfers,
        },
        "failures": [],
    }))
}

async fn batch_bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter(|request| request.url.path() == BATCHES)
        .map(|request| serde_json::from_slice(&request.body).expect("batch body is json"))
        .collect()
}

async fn forbid_peer_enqueue(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(PEER_ENQUEUE))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(server)
        .await;
}

fn two_disc_listing() -> Value {
    serde_json::json!([
        {"name": r"Music\Album", "files": [{"filename": "cover.jpg", "size": 5}]},
        {"name": r"Music\Album\CD1", "files": [
            {"filename": "01.flac", "size": 100},
            {"filename": "02.flac", "size": 100}
        ]},
        {"name": r"Music\Album\CD2", "files": [
            {"filename": "01.flac", "size": 100},
            {"filename": "booklet.pdf", "size": 5}
        ]},
        {"name": r"Music\Album\Scans", "files": [{"filename": "front.flac", "size": 100}]}
    ])
}

async fn mount_two_disc_enqueue(server: &MockServer, second: ResponseTemplate) {
    mount_listing(
        server,
        serde_json::json!([
            {"name": r"Music\Album", "files": []},
            {"name": r"Music\Album\CD1", "files": [{"filename": "01.flac", "size": 100}]},
            {"name": r"Music\Album\CD2", "files": [
                {"filename": "01.flac", "size": 100},
                {"filename": "02.flac", "size": 100}
            ]}
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"options": {"destination": "Album/Disc 1"}}),
        ))
        .respond_with(batch_created(&["t1"]))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"options": {"destination": "Album/Disc 2"}}),
        ))
        .respond_with(second)
        .mount(server)
        .await;
}

async fn refused_two_disc_enqueue(second: ResponseTemplate) -> String {
    let server = MockServer::start().await;
    mount_two_disc_enqueue(&server, second).await;
    expect_transfer_deletes(&server, &["t1"], "true", 1).await;
    let err = client_for(&server)
        .enqueue(disc_split(
            r"Music\Album",
            3,
            &[r"Music\Album\CD1", r"Music\Album\CD2"],
        ))
        .await
        .expect_err("a refused disc fails the whole album");
    server.verify().await;
    err.to_string()
}

fn two_disc_downloads(first: &str, second: &str) -> Value {
    serde_json::json!([{"username": "peer", "directories": [
        {"directory": r"Music\Album\CD1", "files": [record("f1", r"Music\Album\CD1\01.flac", first)]},
        {"directory": r"Music\Album\CD2", "files": [record("f2", r"Music\Album\CD2\01.flac", second)]}
    ]}])
}

async fn expect_removal(server: &MockServer, ids: &[&str]) {
    expect_transfer_deletes(server, ids, "false", 1).await;
    expect_transfer_deletes(server, ids, "true", 1).await;
}

async fn expect_record_drops(server: &MockServer, ids: &[&str]) {
    expect_transfer_deletes(server, ids, "true", 1).await;
    forbid_transfer_deletes(server, "false").await;
}

async fn expect_cancels_keeping_records(server: &MockServer, ids: &[&str]) {
    expect_transfer_deletes(server, ids, "false", 1).await;
    forbid_transfer_deletes(server, "true").await;
}

async fn expect_transfer_deletes(server: &MockServer, ids: &[&str], remove: &str, times: u64) {
    for id in ids {
        Mock::given(method("DELETE"))
            .and(path(format!("/api/v0/transfers/downloads/peer/{id}")))
            .and(query_param("remove", remove))
            .respond_with(ResponseTemplate::new(204))
            .expect(times)
            .mount(server)
            .await;
    }
}

async fn forbid_transfer_deletes(server: &MockServer, remove: &str) {
    Mock::given(method("DELETE"))
        .and(query_param("remove", remove))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(server)
        .await;
}

fn batch_handle(remote_dir: &str) -> DownloadHandle {
    DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: batch_external_id("peer", remote_dir),
    }
}

fn record(id: &str, filename: &str, state: &str) -> Value {
    serde_json::json!({
        "id": id, "filename": filename, "state": state,
        "size": AUDIO.len(), "bytesTransferred": AUDIO.len()
    })
}

fn listing(directory: &str, files: &[Value]) -> Value {
    serde_json::json!([
        {"username": "peer", "directories": [{"directory": directory, "files": files}]}
    ])
}

fn write_files(dir: &Path, names: &[&str]) {
    std::fs::create_dir_all(dir).expect("create the directory");
    for name in names {
        std::fs::write(dir.join(name), AUDIO).expect("write the file");
    }
}

fn echo(status: u16) -> impl Fn(&Request) -> ResponseTemplate {
    move |request: &Request| {
        ResponseTemplate::new(status).set_body_string(format!(
            "{}\n{} {}\n{:?}",
            String::from_utf8_lossy(&request.body),
            request.method,
            request.url,
            request.headers,
        ))
    }
}

const ECHOED_KEY: &str = "slskd-api-key-secret";

fn client_with_key(server: &MockServer) -> SoulseekClient {
    SoulseekClient::create(
        DownloadClientId::new(1),
        "slskd".to_owned(),
        BaseUrl::parse(&server.uri()).expect("url"),
        Some(ECHOED_KEY.to_owned()),
        None,
        PathMappings::default(),
        test_util::open_egress(),
    )
    .expect("create")
}

#[tokio::test]
async fn health_error_never_carries_the_echoed_api_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(echo(401))
        .mount(&server)
        .await;
    let err = client_with_key(&server)
        .health()
        .await
        .expect_err("a 401 fails");
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains(ECHOED_KEY),
        "error must not contain the api key: {rendered}"
    );
    assert!(
        rendered.contains("slskd answered the health check with a client error (401"),
        "the error is cider's own words: {rendered}"
    );
    assert!(
        matches!(err, DownloadError::AuthFailed { .. }),
        "the upstream error maps to AuthFailed: {err:?}"
    );
}

#[tokio::test]
async fn batch_enqueue_error_never_carries_the_echoed_api_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "files": [{"filename": "01.flac", "size": 100}]
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BATCHES))
        .respond_with(echo(400))
        .mount(&server)
        .await;
    let err = client_with_key(&server)
        .enqueue(peer_folder("peer", "Album", Some(1)))
        .await
        .expect_err("a 400 on the batch enqueue fails");
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains(ECHOED_KEY),
        "error must not contain the api key: {rendered}"
    );
    assert!(
        matches!(err, DownloadError::Rejected { .. }),
        "the upstream error maps to Rejected: {err:?}"
    );
}
