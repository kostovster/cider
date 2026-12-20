// First-run library-scan end-to-end proof.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use jiff::Timestamp;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use cider_core::{
    ApiKeyCredential, IndexerAuth, MediaType, ProfileLanguage, QualityProfile, QualityTier, TmdbId,
    TrackerKind,
};
use cider_storage::{
    MetadataSettingsUpdate, NewIndexer, NewMovie, NewQualityProfile, NewRootFolder, Storage,
};
use cider_test_support::scan_fixture::{
    self, AMBIGUOUS_SERIES_TVDB_A, CONFIDENT_ARTIST_MBID, CONFIDENT_MOVIE_TMDB,
    CONFIDENT_MUSIC_ARTIST, CONFIDENT_SERIES_TVDB, OUTSIDE_MOVIE_TITLE, StagedScanLibrary,
};
use cider_test_support::{ApiClient, Harness};

const HMAC_KEY: &str = "e2e-library-scan-hmac-key";
const SCAN_COMPLETED: &str = "completed";
const SCAN_FAILED: &str = "failed";

#[tokio::test]
async fn first_run_scan_adopts_confident_reviews_uncertain_and_touches_no_file() {
    // External boundaries: the wiremock provider packs the scan's three legs key
    // on. Point the binary's `[metadata.*]` base_urls at these.
    let tmdb = scan_fixture::tmdb_scan_mock().await;
    let musicbrainz = scan_fixture::musicbrainz_scan_mock().await;

    // The harness tempdir is allocated before the binary boots so the DB can be
    // seeded and the fixture library staged where the binary reads it.
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let staged = scan_fixture::stage_scan_library(builder.dir());

    // Fingerprint the whole tree BEFORE the scan — the zero-mutation baseline.
    let roots = [
        staged.movies_root.as_path(),
        staged.tv_root.as_path(),
        staged.music_root.as_path(),
        staged.outside_root.as_path(),
    ];
    let fingerprint_before = scan_fixture::fingerprint_tree(&roots);

    // Seed an admin operator + api-key the binary authenticates against, then
    // close the pool so the binary can open the file.
    let api_key = seed_operator(
        builder.db_path(),
        HMAC_KEY,
        &boot_inputs::tmdb_and_musicbrainz(),
    )
    .await;

    // Boot the real binary with every provider configured against the
    // wiremock packs.
    let harness = builder
        .config(&binary_config(&tmdb.uri(), &musicbrainz.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), api_key);

    // Register the three root folders per media type — the walk confines itself
    // to these (the outside_root sibling is deliberately NOT registered).
    register_root(&client, &staged.movies_root, "movies").await;
    register_root(&client, &staged.tv_root, "tv").await;
    register_root(&client, &staged.music_root, "music").await;

    start_scan(&client).await;
    await_scan_complete(&client).await;

    assert_confident_movie_available_and_monitored(&client).await;
    assert_confident_series_available_with_monitored_children(&client).await;
    assert_confident_music_artist_and_album_added(&client).await;
    assert_only_the_confident_movie_adopted(&client).await;

    let review = list_review(&client).await;
    assert_no_match_movie_has_empty_candidates(&review, &staged);
    assert_no_match_music_has_empty_candidates(&review, &staged);
    assert_walk_stayed_inside_roots(&client, &review, &staged).await;

    let adopted_item = adopt_ambiguous_series_via_review(&client, &review).await;
    let after_decision = list_review(&client).await;
    assert!(
        !is_listed(&after_decision, adopted_item),
        "the decided series left the review queue: {after_decision:?}",
    );

    assert_unlisted_candidate_is_400(&client, &review).await;
    assert_stray_path_field_is_400(&client, &review).await;

    // Everything already decided stays terminal and costs no provider call: the
    // confidently-adopted units latch on the provider-id arm, and an operator
    // decision latches on the review-row arm. Every pending row, with candidates
    // or without, is searched again, so a better search reaches the operator.
    let pending = list_review(&client).await;
    let movie_rescans = pending_count(&pending, "movie");
    let music_rescans = pending_count(&pending, "music");
    let tmdb_searches_before = tmdb_search_count(&tmdb).await;
    let mb_searches_before = mb_search_count(&musicbrainz).await;
    let movies_before = list_movies(&client).await.len();
    start_scan(&client).await;
    await_scan_complete(&client).await;
    assert_eq!(
        tmdb_searches_before + movie_rescans,
        tmdb_search_count(&tmdb).await,
        "a re-run searches every pending movie unit again and the adopted one not at all",
    );
    assert_eq!(
        mb_searches_before + music_rescans,
        mb_search_count(&musicbrainz).await,
        "same for music — the confident album adopted a file on the first pass, so the \
         resume guard latches it while every pending unit is re-searched",
    );
    assert!(
        0 < movie_rescans && 0 < music_rescans,
        "the fixture really does stage a pending unit per leg, so the deltas above are \
         asserting the re-search rather than passing vacuously",
    );
    assert_eq!(
        movies_before,
        list_movies(&client).await.len(),
        "a re-run adopts no new movie rows (dedup on path + upsert by provider id)",
    );
    let after_rescan = list_review(&client).await;
    assert!(
        !is_listed(&after_rescan, adopted_item),
        "a rescan never puts a decided row back on the review queue: {after_rescan:?}",
    );

    let fingerprint_after = scan_fixture::fingerprint_tree(&roots);
    assert_eq!(
        fingerprint_before, fingerprint_after,
        "the scan moved/renamed/copied/hardlinked nothing — every file is byte-for-byte in place",
    );

    let mut harness = harness;
    harness.shutdown().await.expect("shutdown");
}

// Two folders holding one album's same recording: the scan adopts one and
// deletes the other copy with its folder, so the album lives in one folder and
// nothing waits on the review screen.
#[tokio::test]
async fn a_scan_of_two_copies_of_an_album_keeps_one_and_deletes_the_other_with_its_folder() {
    let tmdb = scan_fixture::tmdb_scan_mock().await;
    let musicbrainz = scan_fixture::musicbrainz_scan_mock().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let music_root = builder.dir().join("music");
    let copies = scan_fixture::stage_album_copies(&music_root);
    let api_key = seed_operator(
        builder.db_path(),
        HMAC_KEY,
        &boot_inputs::tmdb_and_musicbrainz(),
    )
    .await;
    let harness = builder
        .config(&binary_config(&tmdb.uri(), &musicbrainz.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), api_key);
    register_root(&client, &music_root, "music").await;

    start_scan(&client).await;
    await_scan_complete(&client).await;

    let files_left = copies.iter().filter(|copy| copy.exists()).count();
    let folders_left = copies
        .iter()
        .filter(|copy| copy.parent().is_some_and(Path::exists))
        .count();
    assert_eq!(
        (1, 1, 0),
        (
            files_left,
            folders_left,
            pending_count(&list_review(&client).await, "music"),
        ),
        "one copy is adopted, the other is deleted with its folder, and no row waits",
    );

    let mut harness = harness;
    harness.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn a_scan_of_two_copies_of_a_movie_keeps_one_and_deletes_the_other_with_its_folder() {
    let tmdb = scan_fixture::tmdb_scan_mock().await;
    let musicbrainz = scan_fixture::musicbrainz_scan_mock().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let movies_root = builder.dir().join("movies");
    let copies = scan_fixture::stage_movie_copies(&movies_root);
    let api_key = seed_operator(
        builder.db_path(),
        HMAC_KEY,
        &boot_inputs::tmdb_and_musicbrainz(),
    )
    .await;
    let harness = builder
        .config(&binary_config(&tmdb.uri(), &musicbrainz.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), api_key);
    register_root(&client, &movies_root, "movies").await;

    start_scan(&client).await;
    await_scan_complete(&client).await;

    let left: Vec<(bool, bool)> = copies
        .iter()
        .map(|copy| (copy.exists(), copy.parent().is_some_and(Path::exists)))
        .collect();
    assert_eq!(
        (vec![(true, true), (false, false)], 0),
        (left, pending_count(&list_review(&client).await, "movies")),
        "the first copy is adopted, the other is deleted with its folder, and no row waits",
    );

    let mut harness = harness;
    harness.shutdown().await.expect("shutdown");
}

// The first-run wizard's order, harshest first: a fresh instance with no
// provider credential starts a scan, then the operator saves the metadata keys
// mid-run. The save restarts cider; the restarted process serves every library
// and resumes the running scan from its durable cursor to completion, and the
// scan decided nothing while the providers were dark.
#[tokio::test]
async fn metadata_keys_saved_mid_scan_restart_cider_and_the_scan_completes() {
    let tmdb = scan_fixture::tmdb_scan_mock().await;
    let musicbrainz = scan_fixture::musicbrainz_scan_mock().await;

    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let staged = scan_fixture::stage_scan_library(builder.dir());
    let api_key = seed_operator(builder.db_path(), HMAC_KEY, &boot_inputs::keyless()).await;
    let mut harness = builder
        .config(&binary_config(&tmdb.uri(), &musicbrainz.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health even with no provider credentials");
    let client = ApiClient::new(harness.addr(), api_key.clone());

    // Every library surface fails closed, and they all agree on the verdict: an
    // unconfigured surface is unavailable, not an upstream failure, and it names
    // the setting that enables it.
    for (path, message) in [
        (
            "/api/movies",
            "movie library disabled: set a TMDB API key in Settings → Media servers",
        ),
        (
            "/api/series",
            "tv library disabled: set a TMDB API key in Settings → Media servers",
        ),
        (
            "/api/artists",
            "music library disabled: set a MusicBrainz contact email in Settings → Media servers",
        ),
    ] {
        assert_eq!(
            json!({ "code": "unavailable", "message": message }),
            client
                .get_json(path, reqwest::StatusCode::SERVICE_UNAVAILABLE)
                .await,
            "{path} fails closed while its provider is unconfigured, naming its setting",
        );
    }

    register_root(&client, &staged.movies_root, "movies").await;
    register_root(&client, &staged.tv_root, "tv").await;
    register_root(&client, &staged.music_root, "music").await;
    start_scan(&client).await;
    await_scan_waiting_on_a_provider(&client).await;
    assert_eq!(
        0,
        list_review(&client).await.len(),
        "a scan running against dark providers decides nothing — every unit stays \
         re-classifiable instead of landing a terminal no-match row",
    );
    assert_each_root_waits_on_its_setting(&client, &staged).await;

    let before = harness.boot_id().await.expect("the first boot's id");
    client
        .put_json(
            "/api/metadata-settings",
            &json!({
                "tmdb_api_key": "test-key",
                "tmdb_region": "US",
                "musicbrainz_user_agent": "cider-e2e/0.0 (+https://example.test; e2e@example.test)",
            }),
            reqwest::StatusCode::OK,
        )
        .await;
    harness
        .await_restart(&before)
        .await
        .expect("the metadata save restarts cider");
    let client = ApiClient::new(harness.addr(), api_key.clone());

    for path in ["/api/movies", "/api/series", "/api/artists"] {
        assert_eq!(
            reqwest::StatusCode::OK,
            client.get_status(path).await,
            "{path} serves its library after the restart",
        );
    }

    await_scan_complete(&client).await;
    assert_confident_movie_available_and_monitored(&client).await;
    assert_confident_series_available_with_monitored_children(&client).await;

    harness.shutdown().await.expect("shutdown");
}

// The acquisition tail of the same journey: an instance that booted with a
// monitored, file-less movie and a live indexer but no metadata credential runs
// no acquisition loop. A metadata save restarts cider, and the restarted
// process's search loop reaches the indexer and stamps the movie's search,
// effects only that loop produces.
#[tokio::test]
async fn a_library_a_metadata_save_configures_acquires_after_the_restart() {
    let tmdb = scan_fixture::tmdb_scan_mock().await;
    let indexer = empty_indexer_mock().await;

    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let library_root = builder.dir().join("movies");
    std::fs::create_dir_all(&library_root).expect("create library root");

    let api_key = {
        cider_storage::test_util::seed_at(builder.db_path());
        let storage = Storage::open(builder.db_path())
            .await
            .expect("open seed db");
        let key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
        boot_inputs::seed_boot_inputs(
            &storage,
            builder.db_path(),
            HMAC_KEY,
            &boot_inputs::keyless(),
        )
        .await;
        seed_acquisition_library(&storage, &library_root.to_string_lossy(), &indexer.uri()).await;
        storage.close().await;
        key
    };

    let mut harness = builder
        .config(&tmdb_keyless_config(&tmdb.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health with no provider credentials");
    let client = ApiClient::new(harness.addr(), api_key.clone());

    assert_eq!(
        reqwest::StatusCode::SERVICE_UNAVAILABLE,
        client.get_status("/api/movies").await,
        "/api/movies fails closed while TMDB is unconfigured",
    );
    assert_eq!(
        0,
        indexer_search_count(&indexer).await,
        "a dark leg runs no acquisition loop, so nothing has searched the indexer",
    );

    let before = harness.boot_id().await.expect("the first boot's id");
    client
        .put_json(
            "/api/metadata-settings",
            &json!({
                "tmdb_api_key": "test-key",
                "tmdb_region": "US",
                "musicbrainz_user_agent": null,
            }),
            reqwest::StatusCode::OK,
        )
        .await;
    harness
        .await_restart(&before)
        .await
        .expect("the metadata save restarts cider");
    let client = ApiClient::new(harness.addr(), api_key.clone());

    await_indexer_searched(&indexer).await;
    await_movie_search_stamp(&client).await;

    harness.shutdown().await.expect("shutdown");
}

async fn await_indexer_searched(indexer: &wiremock::MockServer) {
    daemon::eventually(
        Duration::from_secs(30),
        Duration::from_millis(100),
        async || {
            if 0 < indexer_search_count(indexer).await {
                Ok(())
            } else {
                Err(
                    "the movie leg never searched after the restart: its acquisition loop is \
                     not running"
                        .to_owned(),
                )
            }
        },
    )
    .await;
}

// Read through the public surface rather than an internal flag.
async fn await_movie_search_stamp(client: &ApiClient) {
    daemon::eventually(
        Duration::from_secs(30),
        Duration::from_millis(100),
        async || {
            let movies = list_movies(client).await;
            let movie = movies.first().expect("the seeded movie is served");
            if movie["last_search_at"].is_string() {
                Ok(())
            } else {
                Err(format!(
                    "the acquisition tick never stamped last_search_at: {movie}"
                ))
            }
        },
    )
    .await;
}

// The background health re-probe issues `t=caps`, which this deliberately excludes.
async fn indexer_search_count(indexer: &wiremock::MockServer) -> usize {
    indexer
        .received_requests()
        .await
        .expect("request recording is enabled on the indexer mock")
        .iter()
        .filter(|req| {
            req.url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "search")
        })
        .count()
}

// `t=caps` keeps the health re-probe passing, so no failed probe starts a run the default fan-out skips.
async fn empty_indexer_mock() -> wiremock::MockServer {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<?xml version="1.0"?><rss><channel></channel></rss>"#),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<?xml version="1.0"?><caps><server title="mock"/></caps>"#),
        )
        .mount(&server)
        .await;
    server
}

async fn seed_operator(db_path: &Path, hmac: &str, metadata: &MetadataSettingsUpdate) -> String {
    cider_storage::test_util::seed_at(db_path);
    let storage = Storage::open(db_path).await.expect("open seed db");
    let key = boot_inputs::seed_api_key(&storage, hmac).await;
    boot_inputs::seed_boot_inputs(&storage, db_path, hmac, metadata).await;
    storage.close().await;
    key
}

// The settings row carries `allow_private` (the indexer is a loopback wiremock, which the egress guard refuses otherwise) and a **zero** re-search floor.
async fn seed_acquisition_library(storage: &Storage, root_path: &str, indexer_uri: &str) {
    const SEED_UNIX: i64 = 1_700_000_000;

    let now = Timestamp::from_second(SEED_UNIX).expect("valid seed time");
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root_path.to_owned(),
            media_type: MediaType::Movies,
            created_at: now,
        })
        .await
        .expect("create root folder");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "HD".to_owned(),
                media_type: MediaType::Movies,
                allowed: std::collections::BTreeSet::from([QualityTier::WebDl1080p]),
                preferred_order: vec![QualityTier::WebDl1080p],
                upgrade_allowed: true,
                cutoff: QualityTier::WebDl1080p,
                language: ProfileLanguage::Any,
            },
            created_at: now,
        })
        .await
        .expect("create profile");
    storage
        .indexers()
        .create(&NewIndexer {
            name: "primary".to_owned(),
            kind: TrackerKind::Newznab,
            url: format!("{indexer_uri}/api"),
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("test-key".to_owned())),
            categories: cider_storage::test_util::categories(&[2040]),
            enabled: true,
            priority: 0,
            timeout_secs: None,
            created_at: SEED_UNIX,
        })
        .await
        .expect("create indexer");
    boot_inputs::allow_private_egress(storage, SEED_UNIX, |row| row.rss_min_recheck_secs = 0).await;
    storage
        .movies()
        .create(&NewMovie {
            tmdb_id: TmdbId::try_from(550_u32).expect("valid tmdb id"),
            imdb_id: None,
            title: "Fight Club".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(1999),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id: root.id,
            quality_profile_id: profile.id,
            // Out in cinemas, so the release gate is open: the gate runs inside
            // the fan-out, and this test is about whether the fan-out runs at all.
            in_cinemas_at: Some(now - jiff::SignedDuration::from_hours(24 * 365)),
            digital_release_at: None,
            physical_release_at: None,
            added_at: now,
        })
        .await
        .expect("create the monitored, file-less movie");
}

// The TMDB base URL points at the wiremock pack so the key entered later probes
// against it; with no key seeded the movie leg boots dark.
fn tmdb_keyless_config(tmdb_uri: &str) -> String {
    format!(
        "[metadata.tmdb]\n\
         base_url = \"{tmdb_uri}/3/\"\n\
         image_base_url = \"{tmdb_uri}/img/\"\n",
    )
}

// Failing on a run that completed or failed instead — either would mean units were decided without one.
async fn await_scan_waiting_on_a_provider(client: &ApiClient) {
    let waiting_on = daemon::eventually(
        Duration::from_secs(30),
        Duration::from_millis(100),
        async || {
            let status = client
                .get_json("/api/library/scan", reqwest::StatusCode::OK)
                .await;
            let state = status["state"].as_str().expect("scan state");
            assert_eq!(
                "running", state,
                "the run neither fails nor completes while it waits: {status}",
            );
            status["waiting_on"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| {
                    format!(
                        "the scan never reported what it was waiting on (last status: {status})"
                    )
                })
        },
    )
    .await;
    assert_eq!(
        "movie library disabled: set a TMDB API key in Settings → Media servers; \
         tv library disabled: set a TMDB API key in Settings → Media servers; \
         music library disabled: set a MusicBrainz contact email in Settings → Media servers. \
         Every root folder is waiting on a missing setting.",
        waiting_on,
        "the status names every missing setting and that nothing else is scanning",
    );
}

// While every root waits on a missing setting, the scan status lists each root
// with its two units, none of them walked, and the setting it waits for; Home's
// scan row holds and names both settings.
async fn assert_each_root_waits_on_its_setting(client: &ApiClient, staged: &StagedScanLibrary) {
    let root = |path: &Path, media_type: &str, setting: &str| {
        json!({
            "path": path.to_string_lossy(),
            "media_type": media_type,
            "walk": { "phase": "waiting", "waiting_for": setting },
            "done": 0,
            "total": 2,
        })
    };
    let roots = json!([
        root(&staged.movies_root, "movies", "tmdb_api_key"),
        root(&staged.tv_root, "tv", "tmdb_api_key"),
        root(&staged.music_root, "music", "musicbrainz_user_agent"),
    ]);
    let status = client
        .get_json("/api/library/scan", reqwest::StatusCode::OK)
        .await;
    assert_eq!(
        roots, status["roots"],
        "the status names each root, its progress and what it waits for",
    );

    let home = client.get_json("/api/home", reqwest::StatusCode::OK).await;
    assert_eq!(
        json!({
            "waiting_for": ["tmdb_api_key", "musicbrainz_user_agent"],
            "roots": roots,
            "sent_to_review": 0,
        }),
        home["attention"]["scan_waiting"],
        "Home's scan row holds because the scan needs the owner, and names both settings",
    );
}

fn binary_config(tmdb_uri: &str, mb_uri: &str) -> String {
    format!(
        "[metadata.tmdb]\n\
         base_url = \"{tmdb_uri}/3/\"\n\
         image_base_url = \"{tmdb_uri}/img/\"\n\n\
         [metadata.music]\n\
         base_url = \"{mb_uri}/ws/2/\"\n",
    )
}

async fn register_root(client: &ApiClient, path: &Path, media_type: &str) {
    client
        .post_json(
            "/api/root-folders",
            &json!({ "path": path.to_string_lossy(), "media_type": media_type }),
            reqwest::StatusCode::CREATED,
        )
        .await;
}

async fn start_scan(client: &ApiClient) {
    let status = client
        .post_json("/api/library/scan", &json!({}), reqwest::StatusCode::OK)
        .await;
    assert!(
        status["state"].as_str().is_some(),
        "start returns the scan status view: {status}",
    );
}

async fn await_scan_complete(client: &ApiClient) {
    daemon::eventually(
        Duration::from_secs(45),
        Duration::from_millis(200),
        async || {
            let status = client
                .get_json("/api/library/scan", reqwest::StatusCode::OK)
                .await;
            let state = status["state"].as_str().expect("scan state");
            assert_ne!(SCAN_FAILED, state, "the scan run failed: {status}");
            if state == SCAN_COMPLETED {
                Ok(())
            } else {
                Err(format!(
                    "the scan did not complete within 45s (last status: {status})"
                ))
            }
        },
    )
    .await;
}

async fn assert_confident_movie_available_and_monitored(client: &ApiClient) {
    let movies = list_movies(client).await;
    let movie = movies
        .iter()
        .find(|m| m["tmdb_id"].as_u64() == Some(u64::from(CONFIDENT_MOVIE_TMDB)))
        .expect("the confident movie was adopted");
    assert_eq!(
        "available",
        movie["state"].as_str().expect("movie state"),
        "a confident movie with its adopted file lands available",
    );
    assert_eq!(
        Some(true),
        movie["monitored"].as_bool(),
        "an adopted movie is monitored on",
    );
}

// The season/series rollup reads available only when every monitored child has files.
async fn assert_confident_series_available_with_monitored_children(client: &ApiClient) {
    let series_list = client
        .get_json("/api/series", reqwest::StatusCode::OK)
        .await;
    let series = series_list
        .as_array()
        .expect("series array")
        .iter()
        .find(|s| s["tvdb_id"].as_i64() == Some(CONFIDENT_SERIES_TVDB))
        .expect("the confident series was adopted");
    assert_eq!(
        "available",
        series["state"].as_str().expect("series state"),
        "a confident series whose episode files adopted rolls up to available",
    );
    assert_eq!(
        Some(true),
        series["monitored"].as_bool(),
        "the derived series monitored reads on once its children are seeded monitored",
    );
    let series_id = series["id"].as_i64().expect("series id");
    let episodes = client
        .get_json(
            &format!("/api/series/{series_id}/episodes"),
            reqwest::StatusCode::OK,
        )
        .await;
    assert!(
        episodes
            .as_array()
            .expect("episodes array")
            .iter()
            .any(|ep| ep["has_file"].as_bool() == Some(true)
                && ep["monitored"].as_bool() == Some(true)),
        "at least one adopted episode is monitored and carries a file: {episodes}",
    );
}

async fn assert_confident_music_artist_and_album_added(client: &ApiClient) {
    let artists = client
        .get_json("/api/artists", reqwest::StatusCode::OK)
        .await;
    let artist = artists
        .as_array()
        .expect("artists array")
        .iter()
        .find(|a| a["mb_id"].as_str() == Some(CONFIDENT_ARTIST_MBID))
        .unwrap_or_else(|| {
            panic!("the confident artist {CONFIDENT_ARTIST_MBID} was added: {artists}")
        });
    assert_eq!(
        CONFIDENT_MUSIC_ARTIST,
        artist["name"].as_str().expect("artist name"),
    );
    assert_eq!(
        Some(1),
        artist["album_count"].as_u64(),
        "the scan added the confident release group as the artist's only album: {artist}",
    );
}

async fn assert_only_the_confident_movie_adopted(client: &ApiClient) {
    let movies = list_movies(client).await;
    assert_eq!(
        1,
        movies.len(),
        "only the confident movie adopts; the unmatchable + non-UTF-8 leaves do not: {movies:?}",
    );
}

fn assert_no_match_movie_has_empty_candidates(review: &[Value], staged: &StagedScanLibrary) {
    let path = staged.unmatchable_movie_file.to_string_lossy();
    let row = review
        .iter()
        .find(|r| r["path"].as_str() == Some(path.as_ref()))
        .unwrap_or_else(|| panic!("the unmatchable movie is on the review queue: {review:?}"));
    assert_eq!("movie", row["media_type"].as_str().expect("media_type"));
    assert_eq!(
        Some(0),
        row["candidates"].as_array().map(Vec::len),
        "a no-match row carries an empty candidate list: {row}",
    );
}

fn assert_no_match_music_has_empty_candidates(review: &[Value], staged: &StagedScanLibrary) {
    let path = staged.unmatchable_album_dir.to_string_lossy();
    let row = review
        .iter()
        .find(|r| r["path"].as_str() == Some(path.as_ref()))
        .unwrap_or_else(|| panic!("the unmatchable album is on the review queue: {review:?}"));
    assert_eq!("music", row["media_type"].as_str().expect("media_type"));
    assert_eq!(
        Some(0),
        row["candidates"].as_array().map(Vec::len),
        "a no-match music row is text-only with no candidates: {row}",
    );
}

async fn assert_walk_stayed_inside_roots(
    client: &ApiClient,
    review: &[Value],
    staged: &StagedScanLibrary,
) {
    let movies = list_movies(client).await;
    assert!(
        !movies
            .iter()
            .any(|m| m["title"].as_str() == Some(OUTSIDE_MOVIE_TITLE)),
        "the out-of-roots decoy movie was never adopted",
    );
    let outside = staged.outside_root.to_string_lossy();
    assert!(
        !review.iter().any(|r| r["path"]
            .as_str()
            .is_some_and(|p| p.starts_with(outside.as_ref()))),
        "no review row points inside the unregistered sibling directory: {review:?}",
    );
}

async fn adopt_ambiguous_series_via_review(client: &ApiClient, review: &[Value]) -> i64 {
    let picked_id = format!("tvdb:{AMBIGUOUS_SERIES_TVDB_A}");
    let row = review
        .iter()
        .find(|r| {
            r["media_type"].as_str() == Some("series")
                && r["candidates"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|cand| cand["id"].as_str() == Some(&picked_id)))
        })
        .unwrap_or_else(|| {
            panic!(
                "the ambiguous series is on the review queue with candidate {picked_id}: {review:?}"
            )
        });
    let item_id = row["id"].as_i64().expect("review row id");
    assert_eq!(
        2,
        row["candidates"].as_array().map_or(0, Vec::len),
        "the ambiguous series surfaced two near-tied candidates: {row}",
    );
    client
        .post_json(
            "/api/library/scan/review",
            &json!({ "item_id": item_id, "action": "adopt", "candidate_id": picked_id }),
            reqwest::StatusCode::OK,
        )
        .await;
    let series_list = client
        .get_json("/api/series", reqwest::StatusCode::OK)
        .await;
    assert!(
        series_list
            .as_array()
            .expect("series array")
            .iter()
            .any(|s| s["tvdb_id"].as_i64() == Some(AMBIGUOUS_SERIES_TVDB_A)),
        "adopting the picked candidate added its series: {series_list}",
    );
    item_id
}

// An operator can only adopt a candidate the scan surfaced.
async fn assert_unlisted_candidate_is_400(client: &ApiClient, review: &[Value]) {
    let item_id = pending_movie_no_match_id(review);
    client
        .post_json(
            "/api/library/scan/review",
            &json!({ "item_id": item_id, "action": "adopt", "candidate_id": "tmdb:99999999" }),
            reqwest::StatusCode::BAD_REQUEST,
        )
        .await;
}

// No filesystem path crosses the scan API.
async fn assert_stray_path_field_is_400(client: &ApiClient, review: &[Value]) {
    let item_id = pending_movie_no_match_id(review);
    client
        .post_json(
            "/api/library/scan/review",
            &json!({ "item_id": item_id, "action": "skip", "path": "/etc/passwd" }),
            reqwest::StatusCode::BAD_REQUEST,
        )
        .await;
}

// A stable target for the two rejection assertions, which must not resolve it.
fn pending_movie_no_match_id(review: &[Value]) -> i64 {
    review
        .iter()
        .find(|r| {
            r["media_type"].as_str() == Some("movie")
                && r["candidates"].as_array().map(Vec::len) == Some(0)
        })
        .and_then(|r| r["id"].as_i64())
        .expect("a pending movie no-match review row")
}

async fn list_movies(client: &ApiClient) -> Vec<Value> {
    client
        .get_json("/api/movies", reqwest::StatusCode::OK)
        .await
        .as_array()
        .expect("movies array")
        .clone()
}

async fn list_review(client: &ApiClient) -> Vec<Value> {
    let page = client
        .get_json(
            "/api/library/scan/review?limit=200&offset=0",
            reqwest::StatusCode::OK,
        )
        .await;
    page["items"]
        .as_array()
        .expect("review items array")
        .clone()
}

fn is_listed(review: &[Value], item_id: i64) -> bool {
    review
        .iter()
        .any(|item| item["id"].as_i64() == Some(item_id))
}

fn pending_count(review: &[Value], media_type: &str) -> usize {
    review
        .iter()
        .filter(|item| item["media_type"].as_str() == Some(media_type))
        .count()
}

async fn tmdb_search_count(tmdb: &wiremock::MockServer) -> usize {
    tmdb.received_requests()
        .await
        .expect("request recording is enabled on the tmdb mock")
        .iter()
        .filter(|req| req.url.path() == "/3/search/movie")
        .count()
}

async fn mb_search_count(musicbrainz: &wiremock::MockServer) -> usize {
    musicbrainz
        .received_requests()
        .await
        .expect("request recording is enabled on the musicbrainz mock")
        .iter()
        .filter(|req| {
            req.url.path() == "/ws/2/release-group"
                && req.url.query_pairs().any(|(k, _)| k == "query")
        })
        .count()
}

#[tokio::test]
async fn a_review_row_serves_its_folder_files_and_searches_another_title() {
    let tmdb = scan_fixture::tmdb_scan_mock().await;
    let musicbrainz = scan_fixture::musicbrainz_scan_mock().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let staged = scan_fixture::stage_scan_library(builder.dir());
    let api_key = seed_operator(
        builder.db_path(),
        HMAC_KEY,
        &boot_inputs::tmdb_and_musicbrainz(),
    )
    .await;
    let harness = builder
        .config(&binary_config(&tmdb.uri(), &musicbrainz.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), api_key);
    register_root(&client, &staged.movies_root, "movies").await;
    register_root(&client, &staged.tv_root, "tv").await;
    register_root(&client, &staged.music_root, "music").await;
    start_scan(&client).await;
    await_scan_complete(&client).await;

    let review = list_review(&client).await;
    assert_a_row_serves_its_folder_and_files(&client, &review, &staged).await;
    assert_a_search_keeps_its_candidates_on_the_row(&client, &review, &staged).await;

    let mut harness = harness;
    harness.shutdown().await.expect("shutdown");
}

async fn assert_a_row_serves_its_folder_and_files(
    client: &ApiClient,
    review: &[Value],
    staged: &StagedScanLibrary,
) {
    let album_dir = staged.unmatchable_album_dir.to_string_lossy();
    let album = review
        .iter()
        .find(|row| row["path"].as_str() == Some(album_dir.as_ref()))
        .unwrap_or_else(|| panic!("the unmatchable album is on the review queue: {review:?}"));
    let track = staged.unmatchable_album_dir.join("01 - Track.flac");
    let track_bytes = std::fs::metadata(&track).expect("the staged track").len();
    assert_eq!(
        json!({ "file_count": 1, "size_bytes": track_bytes, "formats": ["FLAC"] }),
        album["folder"],
        "a review row carries its folder's file count, total size and formats: {album}",
    );

    let album_id = album["id"].as_i64().expect("review row id");
    let evidence = client
        .get_json(
            &format!("/api/library/scan/review/{album_id}/files"),
            reqwest::StatusCode::OK,
        )
        .await;
    let file = &evidence["files"][0];
    // The file's format, disc and length are left out: the format is its extension and the other
    // two are what lofty reads from a minimal FLAC, neither of them this fixture's.
    assert_eq!(
        (
            json!("01 - Track.flac"),
            json!(track_bytes),
            json!(scan_fixture::UNMATCHABLE_MUSIC_ALBUM),
            json!(scan_fixture::UNMATCHABLE_MUSIC_ARTIST),
            json!(1),
            json!(0),
        ),
        (
            file["name"].clone(),
            file["size_bytes"].clone(),
            file["tags"]["album"].clone(),
            file["tags"]["artist"].clone(),
            file["tags"]["track"].clone(),
            evidence["more"].clone(),
        ),
        "the row's files are listed by their path in the unit folder, never an absolute one, \
         with their size and the tags read: {evidence}",
    );
}

async fn assert_a_search_keeps_its_candidates_on_the_row(
    client: &ApiClient,
    review: &[Value],
    staged: &StagedScanLibrary,
) {
    let movie_file = staged.unmatchable_movie_file.to_string_lossy();
    let movie_id = review
        .iter()
        .find(|row| row["path"].as_str() == Some(movie_file.as_ref()))
        .and_then(|row| row["id"].as_i64())
        .unwrap_or_else(|| panic!("the unmatchable movie is on the review queue: {review:?}"));
    let searched = client
        .post_json(
            &format!("/api/library/scan/review/{movie_id}/search"),
            &json!({ "query": scan_fixture::CONFIDENT_MOVIE_TITLE }),
            reqwest::StatusCode::OK,
        )
        .await;
    let found = format!("tmdb:{CONFIDENT_MOVIE_TMDB}");
    let candidate = searched["candidates"]
        .as_array()
        .and_then(|candidates| {
            candidates
                .iter()
                .find(|candidate| candidate["id"].as_str() == Some(found.as_str()))
        })
        .unwrap_or_else(|| panic!("the search found {found}: {searched}"));
    // The rest of the candidate is the TMDB fixture's movie; the score is what the search decides.
    assert_eq!(
        json!(1.0),
        candidate["score"],
        "the searched candidate is scored against the operator's title: {searched}",
    );
    let listed = list_review(client).await;
    assert!(
        listed.iter().any(|row| {
            row["id"].as_i64() == Some(movie_id)
                && row["candidates"].as_array().is_some_and(|candidates| {
                    candidates
                        .iter()
                        .any(|candidate| candidate["id"].as_str() == Some(found.as_str()))
                })
        }),
        "the search's candidates are the row's candidates now, so an Adopt may pick one: {listed:?}",
    );
}
