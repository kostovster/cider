use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cider_api::ArtworkCache;
use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType};
use cider_events::NoopLibraryPublisher;
use cider_http::test_util;
use cider_mediaserver::{PlexClient, PlexConfig, PlexSections};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    CopySettled, NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, NewTrackFile,
    SettledUnit, Storage,
};
use cider_test_support::fault;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::{collection, option};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::test_support::quiet_bus;
use crate::shared_parts::SharedParts;
use crate::stopping::StopSignal;

use super::super::plex_looks::CoverSources;
use super::super::rejudge::{self, REJUDGE_REPEAT};
use super::super::{CiderScanPipeline, ScanCollaborators};
use super::SplitAlbumMerges;

const ROOT: &str = "/music";
const MUSIC_SECTION: &str = "7";
const ALBUM: &str = "Animals";
// What Plex is asked for the album by.
const FOLDER: &str = "/Pink Floyd/Animals/";
const DEADLOCK_GUARD: Duration = Duration::from_mins(1);
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
const DUE_SECONDS_AFTER_THE_MOVE: [i64; 5] = [10 * 60, HOUR, 6 * HOUR, DAY, 7 * DAY];
const CASES: u32 = 48;

#[tokio::test]
async fn an_album_moved_two_hours_ago_is_not_asked_about_between_two_of_its_times() {
    let TestStorage { storage, dir: _db } = storage().await;
    let now = at(1_000_000);
    one_moved(&storage, now - SignedDuration::from_hours(2)).await;
    let server = plex().await;

    SplitAlbumMerges::new(Some(client(&server)), now)
        .pass(&storage, now)
        .await
        .expect("the moved albums read");

    assert_eq!(
        Vec::<String>::new(),
        asked_folders(&server).await,
        "Plex was asked an hour after the move and is asked again after six",
    );
}

#[tokio::test]
async fn an_album_is_asked_about_once_at_each_of_its_times_whatever_the_time_between_two_passes() {
    for (between, asked) in [
        (vec![15], vec![15, 60, 360, 1_440, 10_080]),
        (vec![7, 31], vec![38, 76, 380, 1_444, 10_108]),
        // One pass that comes to two of the times asks once.
        (vec![180], vec![180, 360, 1_440, 10_080]),
    ] {
        assert_eq!(
            asked,
            minutes_asked_at(&between).await,
            "with passes {between:?} minutes apart",
        );
    }
}

#[tokio::test]
async fn a_time_that_came_while_the_albums_could_not_be_read_is_asked_about_on_the_next_pass() {
    let TestStorage { storage, dir: _db } = storage().await;
    let now = at(1_000_000);
    one_moved(&storage, now - SignedDuration::from_mins(20)).await;
    let server = plex().await;
    let mut merges = SplitAlbumMerges::new(Some(client(&server)), now);

    fault::rename_column(&storage, "activity_event", "reason", "gone").await;
    let failed = merges.pass(&storage, now).await;
    fault::rename_column(&storage, "activity_event", "gone", "reason").await;
    merges
        .pass(&storage, now + REJUDGE_REPEAT)
        .await
        .expect("the moved albums read");

    assert_eq!(
        (true, vec![FOLDER.to_owned()]),
        (failed.is_err(), asked_folders(&server).await),
        "the pass that could not read counts as not made",
    );
}

#[tokio::test]
async fn the_review_loop_starts_with_the_times_of_the_hour_before_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let artist = artist(&storage).await;
    let now = Timestamp::now();
    for (title, minutes_ago) in [("Meddle", 60 + 65), (ALBUM, 60 + 55)] {
        let album = album(&storage, artist, title).await;
        let moved_at = now - SignedDuration::from_mins(minutes_ago);
        moved(&storage, album, title, moved_at).await;
    }
    let server = plex().await;
    let pipeline = CiderScanPipeline::new(
        &SharedParts::for_tests(storage.clone(), Arc::new(quiet_bus().0)),
        Arc::new(NoopLibraryPublisher),
        ScanCollaborators {
            movie: None,
            tv: None,
            music: None,
            fingerprints: None,
        },
        ReviewDecisionLock::default(),
        StopSignal::default(),
    );

    let repeating = tokio::spawn(rejudge::run_review_rejudge(
        Arc::new(pipeline),
        Some(client(&server)),
        CoverSources::new(ArtworkCache::new(PathBuf::new())),
    ));
    let asked = tokio::time::timeout(DEADLOCK_GUARD, async {
        loop {
            let asked = asked_folders(&server).await;
            if asked.iter().any(|folder| folder == FOLDER) {
                break asked;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    repeating.abort();

    assert_eq!(
        Ok(vec![FOLDER.to_owned()]),
        asked,
        "the first album came to its hour more than an hour before the start, \
         so its next time is six hours after its move",
    );
}

#[tokio::test]
async fn a_restart_loses_no_time_that_came_since_the_last_pass() {
    for (due, stop, down) in [
        // The last pass was at 0:00, the next was due at 15:00.
        (5, 14 * 60 + 50, 20),
        // The pass due at 15:00 still judged its rows at the stop.
        (5 * 60, 24 * 60, 10),
    ] {
        let TestStorage { storage, dir: _db } = storage().await;
        let last_pass = at(1_000_000);
        let after = |seconds| last_pass + SignedDuration::from_secs(seconds);
        one_moved(&storage, after(due) - SignedDuration::from_mins(10)).await;
        let server = plex().await;
        let started = after(stop + down);

        SplitAlbumMerges::new(Some(client(&server)), after(-HOUR))
            .pass(&storage, last_pass)
            .await
            .expect("the last pass before the stop");
        SplitAlbumMerges::new(Some(client(&server)), started)
            .pass(&storage, started)
            .await
            .expect("the first pass after the start");

        assert_eq!(
            vec![FOLDER.to_owned()],
            asked_folders(&server).await,
            "due {due} s after the last pass, stopped after {stop} s for {down} s",
        );
    }
}

#[tokio::test]
async fn no_plex_client_means_no_merge_pass_work() {
    let TestStorage { storage, dir: _db } = storage().await;
    fault::drop_table(&storage, "activity_event").await;
    let server = plex().await;
    let now = Timestamp::now();

    let without_plex = SplitAlbumMerges::new(None, now).pass(&storage, now).await;
    let with_plex = SplitAlbumMerges::new(Some(client(&server)), now)
        .pass(&storage, now)
        .await;

    assert_eq!(
        (true, true),
        (without_plex.is_ok(), with_plex.is_err()),
        "with no Plex client the pass reads nothing, so the broken store goes unread; \
         with one it reads and fails",
    );
}

#[tokio::test]
async fn a_failed_read_of_the_moved_albums_is_one_warn() {
    let capture = crate::acquire::shared::test::capture();
    let TestStorage { storage, dir: _db } = storage().await;
    fault::drop_table(&storage, "activity_event").await;
    let server = plex().await;
    let mut merges = SplitAlbumMerges::new(Some(client(&server)), Timestamp::now());

    rejudge::merge_split_plex_albums(&storage, &mut merges).await;

    assert!(
        capture.has_line_with(&[
            "WARN",
            "could not be read to merge their Plex entries",
            "error=",
        ]),
        "the review loop logs the failed read and goes on; log:\n{}",
        capture.text(),
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn each_time_within_reach_is_asked_about_and_again_only_after_a_start(
        steps in collection::vec((5 * 60..5 * HOUR, option::of(0..2 * HOUR)), 1..12),
    ) {
        let passes = eight_days_of_passes(&steps);
        let asked = on_this_thread(seconds_asked_at(&passes));

        prop_assert!(asked.is_sorted_by(|one, next| one < next), "twice in one pass: {asked:?}");
        for due in DUE_SECONDS_AFTER_THE_MOVE {
            let next = passes.iter().find(|pass| due <= pass.at);
            if let Some(next) = next.filter(|next| next.reaches(due)) {
                prop_assert!(asked.contains(&next.at), "{due} s after the move: {asked:?}");
            }
        }
        let mut before = 0;
        for pass in &passes {
            let starts = pass.first_after_start_at.is_some();
            let explained = DUE_SECONDS_AFTER_THE_MOVE.iter().any(|due| {
                *due <= pass.at && (before < *due || (starts && pass.reaches(*due)))
            });
            prop_assert!(explained || !asked.contains(&pass.at), "{pass:?} after {before} s");
            before = pass.at;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Pass {
    at: i64,
    first_after_start_at: Option<i64>,
}

impl Pass {
    fn reaches(self, due: i64) -> bool {
        self.first_after_start_at
            .is_none_or(|started| started - HOUR < due)
    }
}

fn eight_days_of_passes(steps: &[(i64, Option<i64>)]) -> Vec<Pass> {
    let mut passes = Vec::new();
    let mut before = 0;
    for (gap, judging) in steps.iter().cycle() {
        let at = before + gap;
        if 8 * DAY < at {
            break;
        }
        passes.push(Pass {
            at,
            first_after_start_at: judging.map(|judging| (at - judging).max(before)),
        });
        before = at;
    }
    passes
}

async fn seconds_asked_at(passes: &[Pass]) -> Vec<i64> {
    let TestStorage { storage, dir: _db } = storage().await;
    // The event keeps whole seconds, a pass its fraction.
    let moved_at = at(1_000_000) + SignedDuration::from_millis(700);
    let after = |seconds| moved_at + SignedDuration::from_secs(seconds);
    one_moved(&storage, moved_at).await;
    let server = plex().await;
    let mut merges = SplitAlbumMerges::new(Some(client(&server)), moved_at);
    let mut asked = Vec::new();
    for Pass {
        at,
        first_after_start_at,
    } in passes
    {
        if let Some(started) = first_after_start_at {
            merges = SplitAlbumMerges::new(Some(client(&server)), after(*started));
        }
        merges
            .pass(&storage, after(*at))
            .await
            .expect("the moved albums read");
        asked.resize(asked_folders(&server).await.len(), *at);
    }
    asked
}

async fn minutes_asked_at(between: &[i64]) -> Vec<i64> {
    let steps: Vec<_> = between.iter().map(|minutes| (minutes * 60, None)).collect();
    seconds_asked_at(&eight_days_of_passes(&steps))
        .await
        .into_iter()
        .map(|second| second / 60)
        .collect()
}

fn on_this_thread<F>(future: F) -> F::Output
where
    F: Future,
{
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

async fn one_moved(storage: &Storage, at: Timestamp) {
    let artist = artist(storage).await;
    let album = album(storage, artist, ALBUM).await;
    moved(storage, album, ALBUM, at).await;
}

async fn artist(storage: &Storage) -> i64 {
    let folder = storage
        .root_folders()
        .create(&NewRootFolder {
            path: ROOT.to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root folder");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "Lossless".to_owned(),
                media_type: MediaType::Music,
                allowed: BTreeSet::from([QualityTier::Flac]),
                preferred_order: vec![QualityTier::Flac],
                upgrade_allowed: false,
                cutoff: QualityTier::Flac,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")[0]
        .id;
    storage
        .artists()
        .create(&NewArtist {
            mb_id: None,
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: metadata,
            quality_profile_id: profile.id,
            root_folder_id: folder.id,
            path: None,
            added_at: at(2),
        })
        .await
        .expect("artist")
        .id
}

async fn album(storage: &Storage, artist_id: i64, title: &str) -> i64 {
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album")
        .id;
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "One".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track")
        .id;
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: track,
            path: file_of(title),
            size_bytes: 1,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(3),
            grab_id: None,
        })
        .await
        .expect("the file is recorded");
    album
}

async fn moved(storage: &Storage, album_id: i64, title: &str, at: Timestamp) {
    let settled = [CopySettled::Moved {
        from: format!("{ROOT}/Pink Floyd/{title} (1)/01 One.flac"),
        to: file_of(title),
    }];
    let recorded = storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id,
            landed: &[],
            replacements: &[],
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &settled,
            monitors_album: false,
            at,
        })
        .await
        .expect("the move is recorded");
    assert!(recorded, "the move's event is written");
}

fn file_of(title: &str) -> String {
    format!("{ROOT}/Pink Floyd/{title}/01 One.flac")
}

// A Plex whose music section finds no album, so a pass only reads.
async fn plex() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "Directory": [
                { "key": MUSIC_SECTION, "type": "artist",
                  "Location": [{ "id": 1, "path": "/Music" }] }
            ] }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/library/sections/{MUSIC_SECTION}/all")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "MediaContainer": { "size": 0 } })),
        )
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer) -> Arc<PlexClient> {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(&server.uri()).expect("server uri"),
            SecretString::new("plex-token"),
            PlexSections {
                movies: None,
                series: None,
                music: Some(MUSIC_SECTION.to_owned()),
            },
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(1),
    )
    .map(Arc::new)
    .expect("plex client builds")
}

async fn asked_folders(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(name, _)| name == "file")
                .map(|(_, folder)| folder.into_owned())
        })
        .collect()
}
