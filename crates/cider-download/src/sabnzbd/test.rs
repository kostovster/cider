#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_common::redact::redact_url_for_display;
use cider_common::settings_validation::{DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy};
use cider_http::egress::EgressGuard;
use cider_http::error::HttpError;
use cider_http::test_util;
use serde_json::Value;
use tempfile::TempDir;
use url::Url;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::client::{
    CIDER_CATEGORY, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FileSelection, JobName, QueueItem, QueueState, ReleaseUrl, WantedFiles,
};
use crate::factory::CategoryWrites;
use crate::finished_output::ProtectedPaths;
use crate::path_mapping::{PathMapping, PathMappings};

use super::{
    FAILED_WITHOUT_REASON, NO_JOB_ID, NOT_MEGABYTES, NOT_ONE_JOB, NOT_TIMELEFT, NZB_REFUSED,
    REQUEST_REFUSED, STILL_FINISHING, SabnzbdClient, UNRECOGNISED_STATUS,
};

// The key every captured fixture carries in place of the live one.
const KEY: &str = "SAB_TEST_KEY";
const NZB: &[u8] =
    b"<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\"></nzb>\n";
const PACK_NZB: &[u8] = b"<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n\
<file subject=\"[1/3] - &quot;a.mkv&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">a@news.example.invalid</segment></segments></file>\n\
<file subject=\"[2/3] - &quot;b.mkv&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">b@news.example.invalid</segment></segments></file>\n\
<file subject=\"[3/3] - &quot;pack.par2&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">p@news.example.invalid</segment></segments></file>\n\
</nzb>\n";
// `PACK_NZB` without `b.mkv` and the par2, each removed element's line end left.
const TRIMMED_PACK_NZB: &[u8] = b"<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n\
<file subject=\"[1/3] - &quot;a.mkv&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">a@news.example.invalid</segment></segments></file>\n\
\n\
\n\
</nzb>\n";
const TITLE: &str = "Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP";
// The job `addfile-ok.json` names.
const ADDED_JOB: &str = "979103e1-9d17-4126-8b44-743df2d49cf7";
const KEY_SENTENCE: &str = "download client authentication failed: SABnzbd rejected the API key. Copy the API key, not the NZB key, from Config → General in SABnzbd.";
const HOSTNAME_SENTENCE: &str = "download client rejected request: SABnzbd refused the address cider used. Connect by IP address, or add this host name to host_whitelist under Config → Special in SABnzbd.";

// A downloading slot's job, in `queue-downloading.json`.
const DOWNLOADING_JOB: &str = "0f059a5d-ad22-4a61-b7e3-2b7bee7ef4e8";
// `fullstatus.json`'s complete directory.
const COMPLETE_DIR: &str = "/config/Downloads/complete";

// `history.json`'s completed one-file job.
const ONE_FILE_JOB: &str = "c56be3b3-99a4-4e63-8c5d-fe6737978b06";
// `history.json`'s completed multi-file job.
const PACK_JOB: &str = "979103e1-9d17-4126-8b44-743df2d49cf7";
// `history.json`'s failed job.
const FAILED_JOB: &str = "01ddceb5-8866-4b6a-8ea5-fbb2d796aaae";

// The job `queue-delete-present.json` reports removed.
const JOB: &str = "9e42afd3-9e6e-4495-ac60-6aeeaa90f716";
// The job `history-running-after-delete.json` lists still running its post-processing script after its history delete.
const RUNNING_JOB: &str = "22fab543-eede-4460-ac69-ed6eadfc13ee";

#[derive(Debug, PartialEq)]
struct NamedState<'item> {
    name: &'item str,
    state: QueueState,
}

#[tokio::test]
async fn enqueue_posts_the_nzb_bytes_with_the_cider_category_and_the_release_name() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
    expect_upload(&server, TITLE).await;

    let handle = client_for(&server)
        .enqueue(request(release(Some(NZB)), TITLE))
        .await
        .expect("the NZB is added");

    assert_eq!(
        DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: ADDED_JOB.to_owned(),
        },
        handle,
        "the handle names SABnzbd's new job"
    );
    let upload = server
        .received_requests()
        .await
        .expect("requests are recorded")
        .into_iter()
        .find(|received| received.method.as_str() == "POST")
        .expect("the NZB was uploaded");
    let form = String::from_utf8_lossy(&upload.body);
    assert!(
        form.contains(&format!("name=\"name\"; filename=\"{TITLE}.nzb\"")),
        "the NZB rides the form field SABnzbd reads, named after the job: {form}"
    );
    assert!(
        upload.body.windows(NZB.len()).any(|window| window == NZB),
        "the uploaded part is the NZB's own bytes"
    );
    assert!(
        !upload.url.query_pairs().any(|(name, _)| name == "priority"),
        "an active grab sets no priority"
    );
}

#[tokio::test]
async fn enqueue_replaces_unsafe_characters_in_the_job_name() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
    expect_upload(&server, "Film_2024 __pw__ password_x _ Cut").await;

    client_for(&server)
        .enqueue(request(
            release(Some(NZB)),
            "Film/2024 {{pw}} password=x \\ Cut",
        ))
        .await
        .expect("the NZB is added under its safe name");
}

#[tokio::test]
async fn enqueue_creates_the_cider_category_with_unpack_when_sabnzbd_lacks_it() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-without-cider.json")).await;
    expect_category_creations(&server, 1).await;
    expect_upload(&server, TITLE).await;

    client_for(&server)
        .enqueue(request(release(Some(NZB)), TITLE))
        .await
        .expect("the category is created, then the NZB added");
}

#[tokio::test]
async fn enqueue_leaves_an_existing_cider_category_alone() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
    expect_category_creations(&server, 0).await;
    expect_upload(&server, TITLE).await;

    client_for(&server)
        .enqueue(request(release(Some(NZB)), TITLE))
        .await
        .expect("the NZB is added");
}

#[tokio::test]
async fn enqueue_maps_a_refused_nzb_to_rejected() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
    Mock::given(method("POST"))
        .and(query_param("mode", "addfile"))
        .respond_with(reply("addfile-refused.json"))
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(request(release(Some(NZB)), TITLE))
        .await
        .expect_err("SABnzbd refused the NZB");

    assert!(
        matches!(&err, DownloadError::CopyRefused { reason, fault: crate::CopyFault::Release } if reason == NZB_REFUSED),
        "the refusal names its causes: {err:?}"
    );
}

#[tokio::test]
async fn enqueue_refuses_an_nzb_without_content_and_never_sends_a_url() {
    let server = MockServer::builder().start().await;

    let err = client_for(&server)
        .enqueue(request(release(None), TITLE))
        .await
        .expect_err("an NZB address alone is refused");

    assert!(
        matches!(&err, DownloadError::Rejected { .. }),
        "refused for want of the file: {err:?}"
    );
    assert_eq!(
        0,
        requests_received(&server).await,
        "SABnzbd is never asked"
    );
}

#[tokio::test]
async fn enqueue_refuses_a_magnet_a_torrent_and_a_peer_folder() {
    let server = MockServer::builder().start().await;
    let client = client_for(&server);
    let releases = [
        ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned()),
        ReleaseUrl::TorrentFile {
            url: Url::parse("https://tracker.test/a.torrent").expect("url"),
            content: Some(Bytes::from_static(b"d4:infoe")),
        },
        ReleaseUrl::PeerFolder {
            peer: "peer".to_owned(),
            remote_dir: "Album".to_owned(),
        },
    ];

    for release_url in releases {
        let err = client
            .enqueue(request(release_url, TITLE))
            .await
            .expect_err("only an NZB is accepted");
        assert!(
            matches!(&err, DownloadError::Rejected { .. }),
            "refused as not an NZB: {err:?}"
        );
    }
    assert_eq!(
        0,
        requests_received(&server).await,
        "SABnzbd is never asked"
    );
}

#[tokio::test]
async fn an_upload_sabnzbd_names_no_job_for_is_refused() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
    // Assembled: an upload reply listing no job.
    Mock::given(method("POST"))
        .and(query_param("mode", "addfile"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"status": true, "nzo_ids": []})),
        )
        .mount(&server)
        .await;

    let err = client_for(&server)
        .enqueue(request(release(Some(NZB)), TITLE))
        .await
        .expect_err("no job was named");

    assert!(
        matches!(&err, DownloadError::Rejected { reason } if reason == NO_JOB_ID),
        "an upload with no job id is refused: {err:?}"
    );
}

#[tokio::test]
async fn health_makes_an_authenticated_call() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "queue"))
        .and(query_param("apikey", KEY))
        .respond_with(reply("queue-empty.json"))
        .expect(1)
        .mount(&server)
        .await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;

    client_for(&server)
        .health()
        .await
        .expect("the key reads the queue");
}

#[tokio::test]
async fn health_creates_the_category_when_it_may() {
    let server = MockServer::start().await;
    serve(&server, "queue", reply("queue-empty.json")).await;
    serve(&server, "get_cats", reply("get-cats-without-cider.json")).await;
    expect_category_creations(&server, 1).await;

    client_for(&server)
        .health()
        .await
        .expect("the probe passes and creates the category");
}

#[tokio::test]
async fn health_that_may_not_write_writes_no_category() {
    let server = MockServer::start().await;
    serve(&server, "queue", reply("queue-empty.json")).await;
    Mock::given(query_param("mode", "get_cats"))
        .respond_with(reply("get-cats-without-cider.json"))
        .expect(0)
        .mount(&server)
        .await;
    expect_category_creations(&server, 0).await;

    client_with(&server, CategoryWrites::Never, PathMappings::default())
        .health()
        .await
        .expect("the probe passes");
}

#[tokio::test]
async fn a_wrong_api_key_reads_as_the_exact_sentence() {
    for body in ["403-api-key-incorrect.txt", "403-api-key-required.txt"] {
        let server = MockServer::start().await;
        serve(
            &server,
            "queue",
            ResponseTemplate::new(403).set_body_raw(fixture(body), "text/html;charset=utf-8"),
        )
        .await;

        let err = client_for(&server)
            .health()
            .await
            .expect_err("the key is refused");

        assert!(
            matches!(err, DownloadError::AuthFailed { .. }),
            "{body}: an auth failure: {err:?}"
        );
        assert_eq!(
            KEY_SENTENCE,
            err.to_string(),
            "{body} reads as the key sentence"
        );
    }
}

#[tokio::test]
async fn a_hostname_refusal_reads_as_the_exact_sentence() {
    let server = MockServer::start().await;
    serve(
        &server,
        "queue",
        ResponseTemplate::new(403).set_body_raw(
            fixture("403-hostname-verification.txt"),
            "text/html;charset=utf-8",
        ),
    )
    .await;

    let err = client_for(&server)
        .health()
        .await
        .expect_err("the host name is refused");

    assert!(
        matches!(err, DownloadError::Rejected { .. }),
        "a refusal, not an auth failure: {err:?}"
    );
    assert_eq!(
        HOSTNAME_SENTENCE,
        err.to_string(),
        "the hostname refusal reads as its fixed sentence"
    );
}

#[tokio::test]
async fn each_status_maps_to_its_error_as_at_base() {
    for (status, body, verdict) in [
        (
            400,
            "refused".to_owned(),
            "download client rejected request: upstream 400 Bad Request: refused".to_owned(),
        ),
        (
            401,
            "refused".to_owned(),
            "download client authentication failed: upstream 401 Unauthorized: refused".to_owned(),
        ),
        (
            403,
            "refused".to_owned(),
            "download client authentication failed: upstream 403 Forbidden: refused".to_owned(),
        ),
        (
            403,
            fixture("403-api-key-incorrect.txt"),
            KEY_SENTENCE.to_owned(),
        ),
        (
            403,
            fixture("403-api-key-required.txt"),
            KEY_SENTENCE.to_owned(),
        ),
        (
            403,
            fixture("403-hostname-verification.txt"),
            HOSTNAME_SENTENCE.to_owned(),
        ),
        (
            404,
            "refused".to_owned(),
            "download client error: another program answers at this address".to_owned(),
        ),
        (
            500,
            "refused".to_owned(),
            "download client unreachable: upstream 500 Internal Server Error: refused".to_owned(),
        ),
    ] {
        let server = MockServer::start().await;
        serve(
            &server,
            "queue",
            ResponseTemplate::new(status).set_body_raw(body, "text/html;charset=utf-8"),
        )
        .await;

        let err = client_for(&server)
            .health()
            .await
            .expect_err("a non-success status fails the probe");

        assert_eq!(verdict, err.to_string(), "a {status} maps as at base");
    }
}

#[test]
fn the_test_sentences_survive_url_redaction() {
    for sentence in [KEY_SENTENCE, HOSTNAME_SENTENCE] {
        assert_eq!(
            sentence,
            redact_url_for_display(sentence),
            "the sentence carries nothing redaction would cut"
        );
    }
}

#[tokio::test]
async fn an_empty_queue_and_history_report_nothing() {
    let server = MockServer::start().await;
    serve(&server, "queue", reply("queue-empty.json")).await;
    serve(&server, "history", empty_history()).await;
    Mock::given(query_param("mode", "fullstatus"))
        .respond_with(reply("fullstatus.json"))
        .expect(0)
        .mount(&server)
        .await;

    assert_eq!(
        Vec::<QueueItem>::new(),
        queue_of(&server).await,
        "an empty queue and history report no job"
    );
}

#[tokio::test]
async fn a_downloading_slot_maps_progress_size_and_eta() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-downloading.json"), empty_history()).await;

    let items = queue_of(&server).await;

    assert_eq!(
        vec![downloading_item()],
        items,
        "the slot maps its size, progress and time left"
    );
}

#[tokio::test]
async fn a_whole_megabyte_figure_reads_as_its_bytes() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_fields("queue-downloading.json", &[("mb", "12"), ("mbleft", "12")]),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![QueueItem {
            progress: 0.0,
            size_bytes: 12 * 1_048_576,
            downloaded_bytes: 0,
            ..downloading_item()
        }],
        queue_of(&server).await,
        "a figure without a decimal point is that many megabytes"
    );
}

#[tokio::test]
async fn only_the_first_downloading_slot_is_downloading() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        reply("queue-downloading-multi.json"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![
            named(
                "Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP",
                QueueState::Downloading
            ),
            named(
                "Cider.Long.Show.S01E02.1080p.WEB-DL.x264-GRP",
                QueueState::Queued
            ),
            named(
                "Cider.Long.Show.S01E03.1080p.WEB-DL.x264-GRP",
                QueueState::Queued
            ),
        ],
        states(&queue_of(&server).await),
        "only the head slot is downloading"
    );
}

#[tokio::test]
async fn a_globally_paused_queue_reports_its_slots_paused() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        reply("queue-globally-paused.json"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![named(
            "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP",
            QueueState::Paused
        )],
        states(&queue_of(&server).await),
        "a paused queue's slot reads paused"
    );
}

#[tokio::test]
async fn a_quota_pause_is_never_stall_eligible() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-quota-paused.json"), empty_history()).await;

    assert_eq!(
        vec![named(
            "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP",
            QueueState::Paused
        )],
        states(&queue_of(&server).await),
        "a quota-paused slot reads paused"
    );
}

#[tokio::test]
async fn a_duplicate_labelled_slot_keeps_its_status() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-duplicate.json"), empty_history()).await;

    assert_eq!(
        vec![
            named("Cider Renamed Movie (2024)", QueueState::Downloading),
            named("Cider Renamed Movie (2024)", QueueState::Queued),
        ],
        states(&queue_of(&server).await),
        "a DUPLICATE label leaves each slot's status alone"
    );
}

#[tokio::test]
async fn queue_and_history_pass_explicit_limits() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("mode", "queue"))
        .and(query_param_is_missing("cat"))
        .and(query_param("limit", "200"))
        .respond_with(reply("queue-empty.json"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("mode", "history"))
        .and(query_param("cat", CIDER_CATEGORY))
        .and(query_param("limit", "200"))
        .respond_with(empty_history())
        .expect(1)
        .mount(&server)
        .await;

    queue_of(&server).await;
}

#[tokio::test]
async fn a_cider_slot_behind_a_foreign_downloading_slot_is_queued() {
    let server = MockServer::start().await;
    serve_whole_queue(&server, queue_behind_a_foreign_head("Downloading")).await;

    assert_eq!(
        vec![
            named(
                "Cider.Long.Show.S01E02.1080p.WEB-DL.x264-GRP",
                QueueState::Queued
            ),
            named(
                "Cider.Long.Show.S01E03.1080p.WEB-DL.x264-GRP",
                QueueState::Queued
            ),
        ],
        states(&queue_of(&server).await),
        "the foreign job holds the download; it is never reported"
    );
}

#[tokio::test]
async fn a_cider_slot_behind_a_foreign_paused_slot_is_downloading() {
    let server = MockServer::start().await;
    serve_whole_queue(&server, queue_behind_a_foreign_head("Paused")).await;

    assert_eq!(
        vec![
            named(
                "Cider.Long.Show.S01E02.1080p.WEB-DL.x264-GRP",
                QueueState::Downloading
            ),
            named(
                "Cider.Long.Show.S01E03.1080p.WEB-DL.x264-GRP",
                QueueState::Queued
            ),
        ],
        states(&queue_of(&server).await),
        "a paused foreign job holds nothing; it is never reported"
    );
}

#[tokio::test]
async fn queue_ignores_a_job_filed_under_another_category() {
    let server = MockServer::start().await;
    // Assembled from `queue-downloading.json`: its slot is filed under `tv`.
    let queue = fixture("queue-downloading.json").replace("\"cat\": \"cider\"", "\"cat\": \"tv\"");
    serve_lists(
        &server,
        ResponseTemplate::new(200).set_body_raw(queue, "application/json"),
        empty_history(),
    )
    .await;

    assert_eq!(
        Vec::<QueueItem>::new(),
        queue_of(&server).await,
        "a job of another category is not reported"
    );
}

#[tokio::test]
async fn a_pre_checking_slot_is_queued() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-checking.json"), empty_history()).await;

    assert_eq!(
        vec![named("Cider.Check.Probe.S01E01", QueueState::Queued)],
        states(&queue_of(&server).await),
        "a slot SABnzbd is still checking waits as queued"
    );
}

#[tokio::test]
async fn a_job_added_paused_reads_paused() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-job-paused.json"), empty_history()).await;

    assert_eq!(
        vec![named("Cider.Paused.Add", QueueState::Paused)],
        states(&queue_of(&server).await),
        "a job paused by its priority reads paused"
    );
}

#[tokio::test]
async fn a_propagating_slot_is_queued() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_status("queue-downloading.json", "Propagating"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![named(
            "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP",
            QueueState::Queued
        )],
        states(&queue_of(&server).await),
        "a slot waiting out its propagation delay is queued"
    );
}

#[tokio::test]
async fn a_slot_grabbing_its_nzb_is_queued() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_status("queue-downloading.json", "Grabbing"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![named(
            "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP",
            QueueState::Queued
        )],
        states(&queue_of(&server).await),
        "a slot still fetching its NZB from an address waits as queued"
    );
}

#[tokio::test]
async fn a_slot_grabbing_its_nzb_under_a_pause_is_paused() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_status("queue-globally-paused.json", "Grabbing"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![named(
            "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP",
            QueueState::Paused
        )],
        states(&queue_of(&server).await),
        "a paused queue's grabbing slot reads paused"
    );
}

#[tokio::test]
async fn a_slot_fetching_extra_blocks_holds_the_download() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_status("queue-downloading-multi.json", "Fetching"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![
            named(
                "Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP",
                QueueState::Downloading
            ),
            named(
                "Cider.Long.Show.S01E02.1080p.WEB-DL.x264-GRP",
                QueueState::Queued
            ),
            named(
                "Cider.Long.Show.S01E03.1080p.WEB-DL.x264-GRP",
                QueueState::Queued
            ),
        ],
        states(&queue_of(&server).await),
        "the fetching slot is the one downloading"
    );
}

#[tokio::test]
async fn an_unknown_queue_status_is_errored_naming_it() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_status("queue-downloading.json", "Bogus"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![named(
            "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP",
            QueueState::Errored {
                reason: format!("{UNRECOGNISED_STATUS} `Bogus`"),
            }
        )],
        states(&queue_of(&server).await),
        "a status this client does not know fails visibly"
    );
}

#[tokio::test]
async fn an_unknown_status_stays_errored_under_a_pause() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_status("queue-globally-paused.json", "Bogus"),
        empty_history(),
    )
    .await;

    assert_eq!(
        vec![named(
            "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP",
            QueueState::Errored {
                reason: format!("{UNRECOGNISED_STATUS} `Bogus`"),
            }
        )],
        states(&queue_of(&server).await),
        "a pause does not hide an unknown status"
    );
}

#[tokio::test]
async fn a_malformed_size_fails_the_queue_read() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_field("queue-downloading.json", "mb", "x.y"),
        empty_history(),
    )
    .await;

    let err = client_for(&server)
        .queue()
        .await
        .expect_err("the slot does not decode");

    assert!(
        matches!(&err, DownloadError::Other { .. }) && err.to_string().contains(NOT_MEGABYTES),
        "a size that is not a megabyte figure fails the read: {err}"
    );
}

#[tokio::test]
async fn a_malformed_time_left_fails_the_queue_read() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_field("queue-downloading.json", "timeleft", "soon"),
        empty_history(),
    )
    .await;

    let err = client_for(&server)
        .queue()
        .await
        .expect_err("the slot does not decode");

    assert!(
        matches!(&err, DownloadError::Other { .. }) && err.to_string().contains(NOT_TIMELEFT),
        "a time left that is not a time fails the read: {err}"
    );
}

#[tokio::test]
async fn a_time_left_of_more_than_four_fields_fails_the_queue_read() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        queue_with_slot_field("queue-downloading.json", "timeleft", "1:0:00:00:00"),
        empty_history(),
    )
    .await;

    let err = client_for(&server)
        .queue()
        .await
        .expect_err("the slot does not decode");

    assert!(
        matches!(&err, DownloadError::Other { .. }) && err.to_string().contains(NOT_TIMELEFT),
        "a time left past days fails the read: {err}"
    );
}

#[tokio::test]
async fn a_job_in_both_lists_is_reported_once_from_history() {
    let server = MockServer::start().await;
    // Assembled from `queue-downloading.json`: its slot carries the id of
    // `history.json`'s completed one-file job.
    let queue = fixture("queue-downloading.json").replace(DOWNLOADING_JOB, ONE_FILE_JOB);
    serve_lists(
        &server,
        ResponseTemplate::new(200).set_body_raw(queue, "application/json"),
        reply("history.json"),
    )
    .await;

    let items = queue_of(&server).await;

    let listed: Vec<&QueueItem> = items
        .iter()
        .filter(|item| item.handle.external_id == ONE_FILE_JOB)
        .collect();
    assert_eq!(
        vec![&one_file_job()],
        listed,
        "the job is listed once, from its history row"
    );
}

#[tokio::test]
async fn a_completed_one_file_job_reports_the_file_as_its_content_path() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-empty.json"), reply("history.json")).await;

    assert_eq!(
        &one_file_job(),
        item(&queue_of(&server).await, ONE_FILE_JOB),
        "the one-file job reports its file"
    );
}

#[tokio::test]
async fn a_completed_multi_file_job_reports_its_folder() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-empty.json"), reply("history.json")).await;

    assert_eq!(
        &history_item(
            ADDED_JOB,
            TITLE,
            QueueState::Completed,
            8_800,
            "/config/Downloads/complete/cider/Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP",
        ),
        item(&queue_of(&server).await, ADDED_JOB),
        "the multi-file job reports its folder"
    );
}

#[tokio::test]
async fn a_job_sabnzbd_fails_names_a_dead_post_by_its_link_in_any_language() {
    const FIXTURE_MESSAGE: &str =
        "Download failed - Not on your server(s) - https://sabnzbd.org/not-complete";

    for (message, dead_post) in [
        (
            "Aborted, cannot be completed - https://sabnzbd.org/not-complete",
            true,
        ),
        (
            "Download might fail, only 91.2% of required 100.2% available - https://sabnzbd.org/not-complete",
            true,
        ),
        (
            "Abgebrochen, kann nicht fertiggestellt werden - https://sabnzbd.org/not-complete",
            true,
        ),
        ("Aborted, cannot be completed", false),
        (
            "Unpacking failed, '../sabnzbd.org/not-complete' would be extracted to '/incomplete/sabnzbd.org/not-complete', which is outside the destination",
            false,
        ),
        ("Repair failed, not enough repair blocks (38 short)", false),
        ("Unpacking failed, archive requires a password", false),
        ("Post-processing was aborted", false),
    ] {
        let server = MockServer::start().await;
        let history = fixture("history.json").replace(
            &format!("\"fail_message\": \"{FIXTURE_MESSAGE}\""),
            &format!("\"fail_message\": \"{message}\""),
        );
        serve_lists(
            &server,
            reply("queue-empty.json"),
            ResponseTemplate::new(200).set_body_raw(history, "application/json"),
        )
        .await;

        let reason = message.to_owned();
        assert_eq!(
            if dead_post {
                QueueState::DeadPost { reason }
            } else {
                QueueState::Errored { reason }
            },
            item(&queue_of(&server).await, FAILED_JOB).state,
        );
    }
}

#[tokio::test]
async fn a_dead_post_is_reported_with_sabnzbds_message_and_no_progress() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-empty.json"), reply("history.json")).await;

    assert_eq!(
        &history_item(
            FAILED_JOB,
            "Cider.Missing.Movie.2024.1080p.WEB-DL.x264-GRP",
            QueueState::DeadPost {
                reason:
                    "Download failed - Not on your server(s) - https://sabnzbd.org/not-complete"
                        .to_owned(),
            },
            0,
            "",
        ),
        item(&queue_of(&server).await, FAILED_JOB),
        "the failed job reports SABnzbd's reason and no progress"
    );
}

#[tokio::test]
async fn a_failed_job_without_a_message_is_errored_with_a_fixed_reason() {
    let server = MockServer::start().await;
    // Assembled from `history.json`: the failed row carries no message.
    let history = fixture("history.json").replace(
        "\"fail_message\": \"Download failed - Not on your server(s) - https://sabnzbd.org/not-complete\"",
        "\"fail_message\": \"\"",
    );
    serve_lists(
        &server,
        reply("queue-empty.json"),
        ResponseTemplate::new(200).set_body_raw(history, "application/json"),
    )
    .await;

    assert_eq!(
        QueueState::Errored {
            reason: FAILED_WITHOUT_REASON.to_owned(),
        },
        item(&queue_of(&server).await, FAILED_JOB).state,
        "a failure SABnzbd gave no reason for still reads errored"
    );
}

#[tokio::test]
async fn post_processing_reads_as_relocating() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        reply("queue-empty.json"),
        reply("history-post-processing.json"),
    )
    .await;

    assert_eq!(
        vec![history_item(
            "e97512d1-8f11-47d8-95b3-1419eb6e77b9",
            "Cider.PostProc.Movie.2024.1080p.WEB-DL.x264-GRP",
            QueueState::Relocating,
            4_400,
            "",
        )],
        queue_of(&server).await,
        "a row running its script is relocating"
    );
}

#[tokio::test]
async fn a_history_row_awaiting_post_processing_is_relocating() {
    let server = MockServer::start().await;
    serve_lists(
        &server,
        reply("queue-empty.json"),
        reply("history-pp-queued.json"),
    )
    .await;

    assert_eq!(
        vec![history_item(
            "7f85a8ad-74c5-4929-9aff-adbae4ed70c9",
            "Cider.ScriptFail.Movie.2024",
            QueueState::Relocating,
            4_400,
            "",
        )],
        queue_of(&server).await,
        "a row waiting for the post-processor is relocating"
    );
}

#[tokio::test]
async fn save_and_content_paths_cross_the_path_mappings() {
    let server = MockServer::start().await;
    serve_lists(&server, reply("queue-empty.json"), reply("history.json")).await;
    let client = client_with(
        &server,
        CategoryWrites::CreateWhenMissing,
        PathMappings::new(vec![PathMapping::new(
            "/config/Downloads".to_owned(),
            "/mnt/sab".to_owned(),
        )]),
    );

    let items = client.queue().await.expect("the queue reads");

    assert_eq!(
        &QueueItem {
            save_path: PathBuf::from("/mnt/sab/complete"),
            content_path: PathBuf::from(
                "/mnt/sab/complete/cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv"
            ),
            ..one_file_job()
        },
        item(&items, ONE_FILE_JOB),
        "both paths cross the mapping"
    );
}

#[tokio::test]
async fn removing_a_queued_job_with_its_files_deletes_it_from_the_queue_alone() {
    let server = MockServer::start().await;
    expect_delete(&server, JOB, "queue", "1", "queue-delete-present.json", 1).await;
    expect_delete(&server, JOB, "history", "1", "history-delete.json", 0).await;
    serve_job_lists(&server, JOB, "queue-job-gone.json", "history-job-gone.json").await;

    client_for(&server)
        .remove(&job_handle(JOB), true)
        .await
        .expect("the queued job is deleted with its files");
}

#[tokio::test]
async fn removing_a_queued_job_without_its_files_keeps_them() {
    let server = MockServer::start().await;
    expect_delete(&server, JOB, "queue", "0", "queue-delete-present.json", 1).await;
    expect_delete(&server, JOB, "history", "0", "history-delete.json", 0).await;
    serve_job_lists(&server, JOB, "queue-job-gone.json", "history-job-gone.json").await;

    client_for(&server)
        .remove(&job_handle(JOB), false)
        .await
        .expect("the queued job is deleted, its files kept");
}

#[tokio::test]
async fn removing_a_finished_job_deletes_its_history_row() {
    let server = MockServer::start().await;
    expect_delete(&server, JOB, "queue", "1", "queue-delete-absent.json", 1).await;
    expect_delete(&server, JOB, "history", "1", "history-delete.json", 1).await;
    serve_job_lists(&server, JOB, "queue-job-gone.json", "history-job-gone.json").await;

    client_for(&server)
        .remove(&job_handle(JOB), true)
        .await
        .expect("the job the queue no longer holds is deleted from the history");
}

#[tokio::test]
async fn removing_a_finished_job_without_its_files_keeps_them() {
    let server = MockServer::start().await;
    expect_delete(&server, JOB, "queue", "0", "queue-delete-absent.json", 1).await;
    expect_delete(&server, JOB, "history", "0", "history-delete.json", 1).await;
    serve_job_lists(&server, JOB, "queue-job-gone.json", "history-job-gone.json").await;

    client_for(&server)
        .remove(&job_handle(JOB), false)
        .await
        .expect("the history row is deleted, its files kept");
}

#[tokio::test]
async fn a_job_sabnzbd_goes_on_finishing_after_its_delete_is_refused() {
    // SABnzbd answers a history delete of a job it is post-processing with
    // success and finishes the job.
    let server = MockServer::start().await;
    expect_delete(
        &server,
        RUNNING_JOB,
        "queue",
        "1",
        "queue-delete-absent.json",
        1,
    )
    .await;
    expect_delete(
        &server,
        RUNNING_JOB,
        "history",
        "1",
        "history-delete.json",
        1,
    )
    .await;
    serve_job_lists(
        &server,
        RUNNING_JOB,
        "queue-job-gone.json",
        "history-running-after-delete.json",
    )
    .await;

    let err = client_for(&server)
        .remove(&job_handle(RUNNING_JOB), true)
        .await
        .expect_err("SABnzbd still lists the job");

    assert!(
        matches!(&err, DownloadError::Rejected { reason } if reason == STILL_FINISHING),
        "refused: {err:?}"
    );
}

#[tokio::test]
async fn a_finished_job_s_completed_folder_is_deleted_inside_the_mapped_complete_dir() {
    // SABnzbd's history delete with `del_files=1` removes only the
    // incomplete work folder, so cider deletes the completed one itself.
    let downloads = TempDir::new().expect("downloads");
    let folder = completed_pack_folder(downloads.path());
    let server = MockServer::start().await;
    serve_whole_lists(&server).await;

    client_mapped_to(&server, downloads.path(), None)
        .finished_output(&job_handle(PACK_JOB))
        .await
        .expect("the lists read")
        .expect("the completed job lies under the client's mapping")
        .delete(ProtectedPaths::new(Vec::new()))
        .await
        .expect("the completed folder is deleted");

    assert!(!folder.exists(), "the completed folder is gone");
}

#[tokio::test]
async fn a_client_with_no_mapping_lists_no_output_to_delete() {
    let server = MockServer::start().await;
    serve_whole_lists(&server).await;

    let output = client_for(&server)
        .finished_output(&job_handle(PACK_JOB))
        .await
        .expect("the lists read");

    assert!(
        output.is_none(),
        "no mapping, nothing cider may delete: {output:?}"
    );
}

#[tokio::test]
async fn a_failed_or_unlisted_job_lists_no_output() {
    let downloads = TempDir::new().expect("downloads");
    let server = MockServer::start().await;
    serve_whole_lists(&server).await;
    let client = client_mapped_to(&server, downloads.path(), None);

    for job in [FAILED_JOB, JOB] {
        let output = client
            .finished_output(&job_handle(job))
            .await
            .expect("the lists read");
        assert!(output.is_none(), "{job}: {output:?}");
    }
}

#[tokio::test]
async fn a_completed_folder_mapped_outside_the_complete_dir_is_kept() {
    let downloads = TempDir::new().expect("downloads");
    let elsewhere = TempDir::new().expect("elsewhere");
    let folder = completed_pack_folder(elsewhere.path());
    let server = MockServer::start().await;
    serve_whole_lists(&server).await;

    let result = client_mapped_to(&server, downloads.path(), Some(elsewhere.path()))
        .finished_output(&job_handle(PACK_JOB))
        .await
        .expect("the lists read")
        .expect("a mapping translates the folder")
        .delete(ProtectedPaths::new(Vec::new()))
        .await;

    assert!(
        matches!(&result, Err(DownloadError::FilesKept { source }) if source.to_string().contains("outside its mapped folder")),
        "{result:?}"
    );
    assert!(
        folder.join("episode.mkv").exists(),
        "nothing outside is deleted"
    );
}

#[tokio::test]
async fn a_queue_delete_that_removed_nothing_but_succeeded_is_an_error() {
    for removed in [serde_json::json!([]), serde_json::json!([ADDED_JOB])] {
        let server = MockServer::start().await;
        // Assembled: a queue delete that answers success without naming the
        // job asked for.
        Mock::given(method("GET"))
            .and(query_param("mode", "queue"))
            .and(query_param("name", "delete"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"status": true, "nzo_ids": removed})),
            )
            .expect(1)
            .mount(&server)
            .await;
        expect_delete(&server, JOB, "history", "1", "history-delete.json", 0).await;

        let err = client_for(&server)
            .remove(&job_handle(JOB), true)
            .await
            .expect_err("SABnzbd did not say where the job was");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == REQUEST_REFUSED),
            "a delete that removed {removed} is refused and the history is left alone: {err:?}"
        );
    }
}

#[test]
fn the_client_reports_its_configured_id() {
    let client = SabnzbdClient::new(
        DownloadClientId::new(7),
        "sab".to_owned(),
        &BaseUrl::parse("http://sab.local:8080").expect("url"),
        SecretString::new(KEY),
        CategoryWrites::CreateWhenMissing,
        PathMappings::default(),
        test_util::open_egress(),
    )
    .expect("the client builds");

    assert_eq!(
        DownloadClientId::new(7),
        client.id(),
        "the client is the one it was configured as"
    );
}

#[tokio::test]
async fn a_handle_that_is_not_one_job_id_is_refused_without_a_request() {
    let server = MockServer::builder().start().await;
    let client = client_for(&server);
    let two_jobs = format!("{JOB},{JOB}");
    for selector in [
        "all",
        "ALL",
        "failed",
        "completed",
        two_jobs.as_str(),
        "a|b",
        "",
    ] {
        let handle = DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: selector.to_owned(),
        };
        let outcomes = [
            client.remove(&handle, true).await,
            client.pause(&handle).await,
            client.resume(&handle).await,
        ];
        for outcome in outcomes {
            assert!(
                matches!(&outcome, Err(DownloadError::Rejected { reason }) if reason == NOT_ONE_JOB),
                "{selector:?} is refused as not one job: {outcome:?}"
            );
        }
    }
    assert_eq!(
        0,
        requests_received(&server).await,
        "SABnzbd is never asked"
    );
}

#[tokio::test]
async fn a_job_id_from_an_older_sabnzbd_still_reaches_it() {
    let server = MockServer::start().await;
    // Assembled: SABnzbd's success reply to a queue action.
    Mock::given(method("GET"))
        .and(query_param("mode", "queue"))
        .and(query_param("name", "pause"))
        .and(query_param("value", "SABnzbd_nzo_x3k9qa"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"status": true, "nzo_ids": ["SABnzbd_nzo_x3k9qa"]}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: "SABnzbd_nzo_x3k9qa".to_owned(),
    };

    client_for(&server)
        .pause(&handle)
        .await
        .expect("a job id SABnzbd minted before it used UUIDs is addressed");
}

#[tokio::test]
async fn pause_and_resume_address_the_job() {
    let server = MockServer::start().await;
    for action in ["pause", "resume"] {
        // Assembled: SABnzbd's success reply to a queue action.
        Mock::given(method("GET"))
            .and(query_param("mode", "queue"))
            .and(query_param("name", action))
            .and(query_param("value", JOB))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"status": true, "nzo_ids": [JOB]})),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let client = client_for(&server);

    client
        .pause(&job_handle(JOB))
        .await
        .expect("the job pauses");
    client
        .resume(&job_handle(JOB))
        .await
        .expect("the job resumes");
}

#[tokio::test]
async fn an_only_enqueue_uploads_the_trimmed_nzb() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
    let only_a = only("a.mkv");
    let job = match &only_a.release_url {
        ReleaseUrl::NzbFile { url, .. } => JobName::for_upload(TITLE, url, &only_a.files),
        other => panic!("an NZB release: {other:?}"),
    };
    expect_upload(&server, job.as_str()).await;

    client_for(&server)
        .enqueue(only_a)
        .await
        .expect("the trimmed NZB is added");

    let upload = server
        .received_requests()
        .await
        .expect("requests are recorded")
        .into_iter()
        .find(|received| received.method.as_str() == "POST")
        .expect("the NZB was uploaded");
    assert_eq!(
        (true, false, false),
        (
            upload
                .body
                .windows(TRIMMED_PACK_NZB.len())
                .any(|window| window == TRIMMED_PACK_NZB),
            upload.body.windows(5).any(|window| window == b"b.mkv"),
            upload.body.windows(5).any(|window| window == b".par2"),
        ),
        "the uploaded part is the NZB holding the chosen file alone"
    );
}

#[tokio::test]
async fn two_only_enqueues_of_one_post_send_different_job_names() {
    let server = MockServer::start().await;
    serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(query_param("mode", "addfile"))
        .respond_with(reply("addfile-ok.json"))
        .expect(2)
        .mount(&server)
        .await;
    let client = client_for(&server);

    for file in ["a.mkv", "b.mkv"] {
        client
            .enqueue(only(file))
            .await
            .expect("each trimmed NZB is added");
    }

    let names: Vec<String> = server
        .received_requests()
        .await
        .expect("requests are recorded")
        .iter()
        .filter(|received| received.method.as_str() == "POST")
        .filter_map(|received| {
            received
                .url
                .query_pairs()
                .find(|(name, _)| name == "nzbname")
                .map(|(_, job)| job.into_owned())
        })
        .collect();
    let prefix = format!("{TITLE} [");
    assert_eq!(
        (2, true, true),
        (
            names.len(),
            names
                .iter()
                .all(|name| name.starts_with(&prefix) && name.ends_with(']')),
            names.first() != names.last(),
        ),
        "each selection's job carries its own name: {names:?}"
    );
}

#[tokio::test]
async fn an_only_enqueue_naming_a_file_the_nzb_lacks_is_refused_before_any_request() {
    let server = MockServer::builder().start().await;

    let err = client_for(&server)
        .enqueue(only("c.mkv"))
        .await
        .expect_err("the NZB lists no c.mkv");

    assert!(
        matches!(
            &err,
            DownloadError::CopyRefused {
                fault: crate::CopyFault::Release,
                ..
            }
        ),
        "the copy is refused: {err:?}"
    );
    assert_eq!(
        0,
        requests_received(&server).await,
        "SABnzbd is never asked"
    );
}

#[tokio::test]
async fn default_save_path_is_the_translated_complete_dir() {
    let server = MockServer::start().await;
    serve(&server, "fullstatus", reply("fullstatus.json")).await;
    let client = client_with(
        &server,
        CategoryWrites::CreateWhenMissing,
        PathMappings::new(vec![PathMapping::new(
            "/config/Downloads".to_owned(),
            "/mnt/sab".to_owned(),
        )]),
    );

    assert_eq!(
        PathBuf::from("/mnt/sab/complete"),
        client.default_save_path().await.expect("the path reads"),
        "the complete dir crosses the path mapping"
    );
}

#[tokio::test]
async fn a_status_false_error_reply_is_a_typed_error_on_every_mode() {
    const REFUSED: &str =
        "download client rejected request: SABnzbd refused the request: expects one parameter";
    for mode in ["addfile", "queue", "history", "get_cats", "delete"] {
        let server = MockServer::start().await;
        let refusal = ResponseTemplate::new(200)
            .set_body_raw(fixture("status-false-error.json"), "application/json");
        let refused_mode = if mode == "delete" { "queue" } else { mode };
        Mock::given(query_param("mode", refused_mode))
            .respond_with(refusal)
            .with_priority(1)
            .mount(&server)
            .await;
        serve(&server, "queue", reply("queue-empty.json")).await;
        serve(&server, "get_cats", reply("get-cats-with-cider.json")).await;
        let client = client_for(&server);

        let err = match mode {
            "addfile" => client
                .enqueue(request(release(Some(NZB)), TITLE))
                .await
                .map(drop),
            "get_cats" => client.health().await,
            "delete" => client.remove(&job_handle(JOB), false).await,
            _ => client.queue().await.map(drop),
        }
        .expect_err("SABnzbd refused");

        assert!(
            matches!(err, DownloadError::Rejected { .. }),
            "{mode}: a refusal: {err:?}"
        );
        assert_eq!(
            REFUSED,
            err.to_string(),
            "{mode} reports SABnzbd's own reason"
        );
    }
}

#[tokio::test]
async fn a_status_false_reply_without_an_error_is_still_refused() {
    let server = MockServer::start().await;
    // Assembled: a refusal carrying no `error`.
    serve(
        &server,
        "queue",
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"status": false})),
    )
    .await;

    let err = client_for(&server)
        .health()
        .await
        .expect_err("SABnzbd refused");

    assert!(
        matches!(&err, DownloadError::Rejected { reason } if reason == REQUEST_REFUSED),
        "refused without a reason: {err:?}"
    );
}

#[tokio::test]
async fn the_api_key_never_reaches_an_error() {
    let echoes = [
        ResponseTemplate::new(500).set_body_string(format!("crashed handling apikey={KEY}")),
        ResponseTemplate::new(403).set_body_string(format!("denied for {KEY}")),
        ResponseTemplate::new(400).set_body_string(format!("bad request {KEY}")),
        ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"status": false, "error": format!("unknown key {KEY}")}),
        ),
    ];
    let mut errors = Vec::new();
    for echo in echoes {
        let server = MockServer::start().await;
        serve(&server, "queue", echo).await;
        errors.push(
            client_for(&server)
                .health()
                .await
                .expect_err("the call fails"),
        );
    }
    let unreachable = SabnzbdClient::new(
        DownloadClientId::new(1),
        "sab".to_owned(),
        &BaseUrl::parse("http://127.0.0.1:1").expect("url"),
        SecretString::new(KEY),
        CategoryWrites::CreateWhenMissing,
        PathMappings::default(),
        test_util::open_egress(),
    )
    .expect("the client builds");
    errors.push(unreachable.health().await.expect_err("nothing listens"));

    for err in errors {
        let rendered = format!("{err} {err:?}");
        assert!(!rendered.contains(KEY), "the key is struck: {rendered}");
    }
}

#[tokio::test]
async fn the_client_debug_never_shows_the_api_key() {
    let server = MockServer::builder().start().await;

    let rendered = format!("{:?}", client_for(&server));

    assert!(!rendered.contains(KEY), "the key is hidden: {rendered}");
}

#[tokio::test]
async fn a_redirect_is_never_followed() {
    let server = MockServer::start().await;
    serve(
        &server,
        "queue",
        ResponseTemplate::new(302).insert_header("location", "/elsewhere"),
    )
    .await;
    Mock::given(path("/elsewhere"))
        .respond_with(reply("queue-empty.json"))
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
async fn a_redirect_to_the_metadata_address_is_refused_even_opted_in() {
    let server = MockServer::start().await;
    serve(
        &server,
        "queue",
        ResponseTemplate::new(302)
            .insert_header("location", "http://169.254.169.254/latest/meta-data"),
    )
    .await;
    let client = guarded_client(
        &server,
        CategoryWrites::CreateWhenMissing,
        PathMappings::default(),
        EgressGuard::for_policy(EgressPolicy::new(true), DOWNLOAD_CLIENT_URL_LABEL),
    );

    let err = client.health().await.expect_err("the hop is refused");

    assert!(
        matches!(
            &err,
            DownloadError::Unreachable { source: HttpError::Upstream { status, .. } }
                if status.as_u16() == 302
        ),
        "the metadata address is never dialled: {err:?}"
    );
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/sabnzbd/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("the fixture reads")
}

fn reply(name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(fixture(name), "application/json")
}

fn client_for(server: &MockServer) -> SabnzbdClient {
    client_with(
        server,
        CategoryWrites::CreateWhenMissing,
        PathMappings::default(),
    )
}

fn client_with(
    server: &MockServer,
    category_writes: CategoryWrites,
    path_mappings: PathMappings,
) -> SabnzbdClient {
    guarded_client(
        server,
        category_writes,
        path_mappings,
        test_util::open_egress(),
    )
}

fn guarded_client(
    server: &MockServer,
    category_writes: CategoryWrites,
    path_mappings: PathMappings,
    egress: EgressGuard,
) -> SabnzbdClient {
    SabnzbdClient::new(
        DownloadClientId::new(1),
        "sab".to_owned(),
        &BaseUrl::parse(&server.uri()).expect("server url"),
        SecretString::new(KEY),
        category_writes,
        path_mappings,
        egress,
    )
    .expect("the client builds")
}

fn release(content: Option<&'static [u8]>) -> ReleaseUrl {
    ReleaseUrl::NzbFile {
        url: Url::parse("https://indexer.test/getnzb/1.nzb").expect("url"),
        content: content.map(Bytes::from_static),
    }
}

fn request(release_url: ReleaseUrl, title: &str) -> EnqueueRequest {
    EnqueueRequest {
        release_url,
        title: title.to_owned(),
        save_path: None,
        files: FileSelection::Whole,
        soulseek_match: None,
    }
}

fn only(name: &str) -> EnqueueRequest {
    EnqueueRequest {
        files: FileSelection::Only(WantedFiles::one(name.to_owned())),
        ..request(release(Some(PACK_NZB)), TITLE)
    }
}

async fn serve(server: &MockServer, mode: &str, template: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", mode))
        .respond_with(template)
        .mount(server)
        .await;
}

async fn expect_upload(server: &MockServer, job: &str) {
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(query_param("mode", "addfile"))
        .and(query_param("cat", CIDER_CATEGORY))
        .and(query_param("nzbname", job))
        .and(query_param("output", "json"))
        .and(query_param("apikey", KEY))
        .respond_with(reply("addfile-ok.json"))
        .expect(1)
        .mount(server)
        .await;
}

async fn expect_category_creations(server: &MockServer, count: u64) {
    // Assembled: SABnzbd answers `set_config` with the section it wrote.
    let written = serde_json::json!({"config": {"categories": [{"name": CIDER_CATEGORY}]}});
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "set_config"))
        .and(query_param("section", "categories"))
        .and(query_param("name", CIDER_CATEGORY))
        .and(query_param("dir", CIDER_CATEGORY))
        .and(query_param("pp", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(written))
        .expect(count)
        .mount(server)
        .await;
}

async fn requests_received(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("requests are recorded")
        .len()
}

fn empty_history() -> ResponseTemplate {
    // Assembled: SABnzbd's history reply with no rows.
    ResponseTemplate::new(200)
        .set_body_json(serde_json::json!({"history": {"noofslots": 0, "slots": []}}))
}

async fn serve_lists(server: &MockServer, queue: ResponseTemplate, history: ResponseTemplate) {
    serve(server, "queue", queue).await;
    serve(server, "history", history).await;
    serve(server, "fullstatus", reply("fullstatus.json")).await;
}

async fn queue_of(server: &MockServer) -> Vec<QueueItem> {
    client_for(server).queue().await.expect("the queue reads")
}

fn states(items: &[QueueItem]) -> Vec<NamedState<'_>> {
    items
        .iter()
        .map(|item| named(item.name.as_str(), item.state.clone()))
        .collect()
}

fn named(name: &str, state: QueueState) -> NamedState<'_> {
    NamedState { name, state }
}

fn queue_behind_a_foreign_head(status: &str) -> ResponseTemplate {
    // Assembled from `queue-downloading-multi.json`: the head slot belongs
    // to another category.
    let mut queue: Value =
        serde_json::from_str(&fixture("queue-downloading-multi.json")).expect("json");
    queue["queue"]["slots"][0]["cat"] = serde_json::json!("tv");
    queue["queue"]["slots"][0]["status"] = serde_json::json!(status);
    ResponseTemplate::new(200).set_body_json(queue)
}

async fn serve_whole_queue(server: &MockServer, queue: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(query_param("mode", "queue"))
        .and(query_param_is_missing("cat"))
        .respond_with(queue)
        .mount(server)
        .await;
    serve(server, "history", empty_history()).await;
    serve(server, "fullstatus", reply("fullstatus.json")).await;
}

fn item<'items>(items: &'items [QueueItem], nzo_id: &str) -> &'items QueueItem {
    items
        .iter()
        .find(|item| item.handle.external_id == nzo_id)
        .unwrap_or_else(|| panic!("job {nzo_id} is listed in {items:?}"))
}

fn history_item(
    nzo_id: &str,
    name: &str,
    state: QueueState,
    bytes: u64,
    content_path: &str,
) -> QueueItem {
    let failed = matches!(
        state,
        QueueState::Errored { .. } | QueueState::DeadPost { .. }
    );
    QueueItem {
        handle: DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: nzo_id.to_owned(),
        },
        name: name.to_owned(),
        client: "sab".to_owned(),
        category: CIDER_CATEGORY.to_owned(),
        progress: if failed || bytes == 0 { 0.0 } else { 1.0 },
        state,
        size_bytes: bytes,
        downloaded_bytes: if failed { 0 } else { bytes },
        speed_bytes_per_sec: 0,
        eta: None,
        save_path: PathBuf::from(COMPLETE_DIR),
        content_path: PathBuf::from(content_path),
    }
}

fn job_handle(job: &str) -> DownloadHandle {
    DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: job.to_owned(),
    }
}

async fn expect_delete(
    server: &MockServer,
    job: &str,
    list: &str,
    files: &str,
    reply_with: &str,
    count: u64,
) {
    Mock::given(method("GET"))
        .and(query_param("mode", list))
        .and(query_param("name", "delete"))
        .and(query_param("value", job))
        .and(query_param("del_files", files))
        .respond_with(reply(reply_with))
        .expect(count)
        .mount(server)
        .await;
}

async fn serve_job_lists(server: &MockServer, job: &str, queue: &str, history: &str) {
    for (list, listing) in [("queue", queue), ("history", history)] {
        Mock::given(method("GET"))
            .and(query_param("mode", list))
            .and(query_param("nzo_ids", job))
            .and(query_param("limit", "200"))
            .respond_with(reply(listing))
            .mount(server)
            .await;
    }
}

// Cider's history and the complete directory, as SABnzbd reports a finished job's folder.
async fn serve_whole_lists(server: &MockServer) {
    Mock::given(method("GET"))
        .and(query_param("mode", "history"))
        .and(query_param_is_missing("name"))
        .and(query_param_is_missing("nzo_ids"))
        .respond_with(reply("history.json"))
        .mount(server)
        .await;
    serve(server, "fullstatus", reply("fullstatus.json")).await;
}

// `history.json`'s pack job's folder, under `complete` as `fullstatus.json` names it.
fn completed_pack_folder(complete: &Path) -> PathBuf {
    let folder = complete.join("cider/Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP");
    std::fs::create_dir_all(&folder).expect("pack folder");
    std::fs::write(folder.join("episode.mkv"), b"episode").expect("pack file");
    folder
}

// A client whose complete directory maps to `complete`, and the pack job's folder to `pack_elsewhere` when given.
fn client_mapped_to(
    server: &MockServer,
    complete: &Path,
    pack_elsewhere: Option<&Path>,
) -> SabnzbdClient {
    let host = |path: &Path| path.to_str().expect("utf-8 temp dir").to_owned();
    let mut mappings = vec![PathMapping::new(COMPLETE_DIR.to_owned(), host(complete))];
    if let Some(elsewhere) = pack_elsewhere {
        mappings.push(PathMapping::new(
            format!("{COMPLETE_DIR}/cider/Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP"),
            host(&elsewhere.join("cider/Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP")),
        ));
    }
    client_with(
        server,
        CategoryWrites::CreateWhenMissing,
        PathMappings::new(mappings),
    )
}

fn queue_with_slot_field(fixture_name: &str, field: &str, value: &str) -> ResponseTemplate {
    queue_with_slot_fields(fixture_name, &[(field, value)])
}

fn queue_with_slot_fields(fixture_name: &str, values: &[(&str, &str)]) -> ResponseTemplate {
    // Assembled from the named capture, slot fields changed.
    let mut queue: Value = serde_json::from_str(&fixture(fixture_name)).expect("json");
    for (field, value) in values {
        queue["queue"]["slots"][0][*field] = serde_json::json!(value);
    }
    ResponseTemplate::new(200).set_body_json(queue)
}

fn downloading_item() -> QueueItem {
    QueueItem {
        handle: DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: DOWNLOADING_JOB.to_owned(),
        },
        name: "Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP".to_owned(),
        client: "sab".to_owned(),
        category: CIDER_CATEGORY.to_owned(),
        progress: 0.666,
        state: QueueState::Downloading,
        size_bytes: 31_457,
        downloaded_bytes: 20_972,
        speed_bytes_per_sec: 0,
        eta: Some(Duration::from_secs(29)),
        save_path: PathBuf::from(COMPLETE_DIR),
        content_path: PathBuf::new(),
    }
}

fn queue_with_slot_status(fixture_name: &str, status: &str) -> ResponseTemplate {
    queue_with_slot_field(fixture_name, "status", status)
}

fn one_file_job() -> QueueItem {
    history_item(
        ONE_FILE_JOB,
        "Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP",
        QueueState::Completed,
        4_400,
        "/config/Downloads/complete/cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
    )
}
