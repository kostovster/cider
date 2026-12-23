use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use cider_common::settings_validation::EgressPolicy;
use cider_core::{
    ApiKeyCredential, IndexerAuth, Language, LanguageCode, MediaType, ProfileLanguage,
    QualityProfile, QualityTier, ReleaseProtocol, ReleaseType, TitledAlbum, TrackerKind,
};
use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
use cider_indexers::{IndexerCategory, TvSearch};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{
    IndexerRecord, Judge, NewBlocklistEntry, NewIndexer, ProbeReport, ProbeVerdict, Prober,
    SearchOutcomeKind, SourceCause, SourceNames, Storage,
};
use cider_test_support::mocks::{self, FeedItem};
use jiff::Timestamp;
use jiff::fmt::rfc2822;
use jiff::tz::TimeZone;
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::album_match::{ExpectedAlbum, WantedTrack};
use crate::error::SearchServiceError;
use crate::fixtures::{
    INDEXER_KEY, create_indexer_in, create_indexer_of_kind, credited, dial_of, dialling_cache,
    failure, mount_counted_nzb, mount_torrent_file, newznab_search_mock, nzb_naming,
    pack_torrent_bytes, profile, recorded_outcomes, seed_album_two_tracks,
    seed_soulseek_indexer_with, settled_slskd_mock, some_album, someone, throttle, verified_at,
};
use crate::orchestrator::SearchTarget;
use crate::scoring::UnmatchedReason;

use super::{
    AlbumRequest, CandidatesFor, JudgedReleases, ReleaseSearchView, ReleaseView, SearchService,
    SourceCauseView, TrackRequest,
};

const BASTILLE_ITALIAN: &str =
    "Bastille Day - Il colpo del secolo (2016) WEBRip 1080p x264 EAC3 ITA-Lullozzo";
// Music names the parser reads a language or the original marker in, or once did.
const MUSIC_NAMES_WITH_LANGUAGE_WORDS: [&str; 5] = [
    "Little Feat - Chinese Work Songs [2000] [FLAC]",
    "Dread a Dub",
    "Enter Shikari - The Mindsweep (2015) [Japanese Edition]",
    "Orchestral Manoeuvres in the Dark - 1981 - Architecture and Morality {Virgin – CDID12} (1983 German Reissue) [FLAC]",
    "Blu - Album - 2021 - The Original Color Blue Demos",
];
const ANIMALS_QUERY: &str = "Pink Floyd Animals";
const PINK_FLOYD_QUERY: &str = "Pink Floyd";
const ERROR_REPLY_REASON: &str =
    "indexer error: the indexer answered error 100: Incorrect user credentials";

// A newznab mock returning a kept HD release alongside an unparseable one, so a diagnosed search can be asserted to keep the good release and report the unparseable one as "seen but unmatched".
async fn newznab_mixed_mock() -> MockServer {
    let server = MockServer::start().await;
    let body = mocks::feed(&[
        FeedItem {
            length: 1000,
            seeders: Some(42),
            ..mocks::torznab_item(
                "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
                "magnet:?xt=urn:btih:good",
                2040,
            )
        },
        FeedItem {
            length: 2000,
            seeders: Some(7),
            ..mocks::torznab_item(
                "untitled bootleg no quality tokens",
                "magnet:?xt=urn:btih:bad",
                2040,
            )
        },
    ]);
    mocks::mount_search(&server, None, &body, None).await;
    server
}

#[tokio::test]
async fn diagnosed_search_keeps_hd_and_reports_the_unparseable_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_mixed_mock().await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("create indexer");
    let service = SearchService::new(&storage, dialling_cache());

    let found = service
        .search_targeted_diagnosed(
            "the matrix",
            &BTreeSet::from([IndexerCategory::MoviesHD]),
            &[],
            profile(),
            SearchTarget::free_text(),
        )
        .await
        .expect("diagnosed search");

    // The HD release is the grab candidate; the unparseable one is surfaced
    // as unmatched rather than silently dropped.
    assert_eq!(1, found.kept.len(), "only the HD release is a candidate");
    assert_eq!(
        "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
        found.kept[0].title
    );
    assert_eq!(
        1,
        found.unmatched.len(),
        "the unparseable release is reported"
    );
    assert_eq!(
        "untitled bootleg no quality tokens",
        found.unmatched[0].title
    );
    assert_eq!(UnmatchedReason::Unparsed, found.unmatched[0].reason);
    storage.close().await;
}

#[tokio::test]
async fn a_refused_language_release_is_dropped_and_reported_unmatched() {
    const ENGLISH_RELEASE: &str = "Bastille.Day.2016.ENG.1080p.WEBRip.x264-GRP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_titles_mock(&[BASTILLE_ITALIAN, ENGLISH_RELEASE], 2040).await;
    create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;

    let found = SearchService::new(&storage, dialling_cache())
        .search_targeted_diagnosed(
            "bastille day",
            &BTreeSet::from([IndexerCategory::MoviesHD]),
            &[],
            english_profile(),
            SearchTarget::for_library(["Bastille Day".to_owned()])
                .with_original_language(LanguageCode::parse("en")),
        )
        .await
        .expect("diagnosed search");

    assert_eq!(
        vec![ENGLISH_RELEASE],
        found
            .kept
            .iter()
            .map(|r| r.title.as_str())
            .collect::<Vec<_>>(),
        "only the English release stays a candidate",
    );
    assert_eq!(
        vec![(BASTILLE_ITALIAN, UnmatchedReason::WrongLanguage)],
        found
            .unmatched
            .iter()
            .map(|r| (r.title.as_str(), r.reason))
            .collect::<Vec<_>>(),
        "the Italian-only release is reported as wrong_language",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_disc_image_or_3d_copy_is_dropped_and_reported_while_a_remux_stays() {
    const DISC_IMAGE: &str = "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BD25.3D.Blu-ray.Re-Encoded.MVC.DTS-HD.MA.5.1-LEGiON-Rakuvfinhel";
    const REMUX: &str =
        "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BluRay.remux.AVC.TrueHD.7.1-GRP";
    const ENCODE: &str = "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BluRay.x264-SPARKS";
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_titles_mock(&[DISC_IMAGE, REMUX, ENCODE], 2040).await;
    create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;
    let blu_ray = QualityProfile {
        allowed: BTreeSet::from([QualityTier::BluRay1080p]),
        preferred_order: vec![QualityTier::BluRay1080p],
        cutoff: QualityTier::BluRay1080p,
        ..profile()
    };

    let found = SearchService::new(&storage, dialling_cache())
        .search_targeted_diagnosed(
            "fantastic beasts and where to find them",
            &BTreeSet::from([IndexerCategory::MoviesHD]),
            &[],
            blu_ray,
            SearchTarget::for_library(["Fantastic Beasts and Where to Find Them".to_owned()]),
        )
        .await
        .expect("diagnosed search");

    let mut kept: Vec<&str> = found.kept.iter().map(|r| r.title.as_str()).collect();
    kept.sort_unstable();
    assert_eq!(
        vec![REMUX, ENCODE],
        kept,
        "the remux and the encode stay candidates"
    );
    assert_eq!(
        vec![(DISC_IMAGE, UnmatchedReason::DiscImageOr3d)],
        found
            .unmatched
            .iter()
            .map(|r| (r.title.as_str(), r.reason))
            .collect::<Vec<_>>(),
        "the disc image is reported as disc_image_or_3d",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_target_carries_its_original_language_into_scoring() {
    // A Korean-original title admits its KOREAN release under an English
    // profile; with the original unknown the same release is refused.
    const KOREAN: &str = "Parasite.2019.KOREAN.1080p.WEB-DL.x264-GRP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_titles_mock(&[KOREAN], 2040).await;
    create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;
    let service = SearchService::new(&storage, dialling_cache());
    let kept_for = |original: Option<&str>| {
        let target = SearchTarget::for_library(["Parasite".to_owned()])
            .with_original_language(original.and_then(LanguageCode::parse));
        let service = &service;
        async move {
            service
                .search_targeted_diagnosed(
                    "parasite",
                    &BTreeSet::from([IndexerCategory::MoviesHD]),
                    &[],
                    english_profile(),
                    target,
                )
                .await
                .expect("diagnosed search")
                .kept
                .len()
        }
    };

    assert_eq!(
        1,
        kept_for(Some("ko")).await,
        "a Korean original keeps its KOREAN release"
    );
    assert_eq!(0, kept_for(None).await, "an unknown original refuses it");
    storage.close().await;
}

#[tokio::test]
async fn free_text_search_keeps_every_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_titles_mock(&[BASTILLE_ITALIAN], 2040).await;
    create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 2040).await;

    let results = SearchService::new(&storage, dialling_cache())
        .search(
            "bastille day",
            &BTreeSet::new(),
            &[],
            super::default_profile(),
        )
        .await
        .expect("search")
        .releases;

    assert_eq!(
        vec![BASTILLE_ITALIAN],
        results.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
        "the free-text search ranks the Italian-only release",
    );
    assert_eq!(
        Some(&0),
        results[0].score.components.get("language"),
        "the free-text profile never fires the language cliff",
    );
    assert!(
        0 < results[0].score.total,
        "the free-text profile keeps the Italian-only release a candidate",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_under_the_music_profile_keeps_names_that_read_like_languages() {
    // Music is safe because its profiles are `any`; three of
    // these names do read a language or the original marker.
    const SEEDED_MUSIC_PROFILE: i64 = 3;
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_titles_mock(&MUSIC_NAMES_WITH_LANGUAGE_WORDS, 3040).await;
    create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 3040).await;
    let music = storage
        .quality_profiles()
        .by_id(SEEDED_MUSIC_PROFILE)
        .await
        .expect("profile read")
        .expect("the seeded music profile")
        .profile;
    assert_eq!(
        ProfileLanguage::Any,
        music.language,
        "the seeded music profile admits any language",
    );

    let found = SearchService::new(&storage, dialling_cache())
        .search_targeted_diagnosed(
            "music",
            &BTreeSet::from([IndexerCategory::MusicLossless]),
            &[],
            music,
            SearchTarget::free_text(),
        )
        .await
        .expect("diagnosed search");

    let kept: BTreeSet<&str> = found.kept.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(
        BTreeSet::from(MUSIC_NAMES_WITH_LANGUAGE_WORDS),
        kept,
        "every music name stays a candidate",
    );
    assert!(
        found.unmatched.is_empty(),
        "no music name is reported unmatched",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_codec_less_music_release_shows_the_tier_its_lossless_category_scored_it_on() {
    const SEEDED_MUSIC_PROFILE: i64 = 3;
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_titles_mock(&["Nine Inch Nails - Ghosts I-IV (2008)"], 3040).await;
    create_indexer_in(&storage, "primary", format!("{}/api", server.uri()), 3040).await;
    let music = storage
        .quality_profiles()
        .by_id(SEEDED_MUSIC_PROFILE)
        .await
        .expect("profile read")
        .expect("the seeded music profile")
        .profile;

    let found = SearchService::new(&storage, dialling_cache())
        .search_targeted_diagnosed(
            "music",
            &BTreeSet::from([IndexerCategory::MusicLossless]),
            &[],
            music,
            SearchTarget::free_text(),
        )
        .await
        .expect("diagnosed search");

    assert_eq!(
        vec!["Flac"],
        found
            .kept
            .iter()
            .map(|release| release.quality.as_str())
            .collect::<Vec<_>>(),
        "the picker names the tier the release was ranked on, never Unknown",
    );
    storage.close().await;
}

fn english_profile() -> QualityProfile {
    QualityProfile {
        language: ProfileLanguage::Only(Language::English),
        ..profile()
    }
}

async fn newznab_titles_mock(titles: &[&str], category: u16) -> MockServer {
    let server = MockServer::start().await;
    let links: Vec<String> = (0..titles.len())
        .map(|index| format!("magnet:?xt=urn:btih:{index:040x}"))
        .collect();
    let items: Vec<FeedItem<'_>> = titles
        .iter()
        .zip(&links)
        .map(|(title, link)| FeedItem {
            length: 1000,
            seeders: Some(42),
            ..mocks::torznab_item(title, link, category)
        })
        .collect();
    mocks::mount_search(&server, None, &mocks::feed(&items), None).await;
    server
}

#[tokio::test]
async fn search_fans_out_and_returns_ranked_with_breakdown() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_search_mock(None).await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("create indexer");

    let service = SearchService::new(&storage, dialling_cache());
    let results = service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search")
        .releases;
    assert_eq!(1, results.len());
    let release = &results[0];
    assert_eq!("The.Matrix.1999.1080p.WEB-DL-FLUX", release.title);
    assert!(!release.release_id.is_empty());
    assert!(release.score.components.contains_key("tier"));
    assert!(release.indexers.contains(&"primary".to_owned()));
    storage.close().await;
}

async fn one_matrix_release(link: &str, published: Timestamp, seeders: Option<u32>) -> MockServer {
    let seeders = seeders.map_or_else(String::new, |count| {
        format!(r#"<torznab:attr name="seeders" value="{count}"/>"#)
    });
    let body = format!(
        r#"<?xml version="1.0"?><rss><channel><item>
                <title>The.Matrix.1999.1080p.WEB-DL.x264-FLUX</title>
                <enclosure url="{link}" length="1000"/>
                <pubDate>{}</pubDate>
                {seeders}
                <torznab:attr name="category" value="2040"/>
            </item></channel></rss>"#,
        rfc2822::to_string(&published.to_zoned(TimeZone::UTC)).expect("an rfc 2822 date"),
    );
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    server
}

// A torznab indexer `torrents` and a newznab indexer `usenet` each offering one copy of a release, scoring equal; returns the servers and the `.nzb` link.
async fn a_torrent_and_a_usenet_copy(storage: &Storage) -> (MockServer, MockServer, String) {
    let torrents = one_matrix_release(
        "magnet:?xt=urn:btih:matrixcopy",
        Timestamp::now(),
        Some(150),
    )
    .await;
    create_indexer_of_kind(
        storage,
        "torrents",
        TrackerKind::Torznab,
        format!("{}/api", torrents.uri()),
    )
    .await;
    let usenet = MockServer::start().await;
    let nzb = format!("{}/getnzb/1.nzb", usenet.uri());
    let feed = one_matrix_release(
        &nzb,
        Timestamp::from_second(1_700_000_000).expect("valid timestamp"),
        None,
    )
    .await;
    create_indexer_of_kind(
        storage,
        "usenet",
        TrackerKind::Newznab,
        format!("{}/api", feed.uri()),
    )
    .await;
    (torrents, feed, nzb)
}

fn targets(views: &[ReleaseView]) -> Vec<(String, Vec<String>)> {
    views
        .iter()
        .map(|view| (view.download_url.clone(), view.indexers.clone()))
        .collect()
}

#[tokio::test]
async fn both_copies_of_a_release_stay_candidates() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_torrents, _usenet, nzb) = a_torrent_and_a_usenet_copy(&storage).await;
    let service = SearchService::new(&storage, dialling_cache());

    let kept = service
        .search_targeted_diagnosed(
            "the matrix",
            &BTreeSet::from([IndexerCategory::MoviesHD]),
            &[],
            profile(),
            SearchTarget::for_library(["The Matrix".to_owned()]),
        )
        .await
        .expect("search")
        .kept;

    assert_eq!(
        vec![
            (nzb, vec!["usenet".to_owned()]),
            (
                "magnet:?xt=urn:btih:matrixcopy".to_owned(),
                vec!["torrents".to_owned()],
            ),
        ],
        targets(&kept),
        "the torrent and the Usenet copy both stay candidates, the Usenet copy first",
    );
    storage.close().await;
}

#[tokio::test]
async fn free_text_search_orders_the_same_way() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_torrents, _usenet, nzb) = a_torrent_and_a_usenet_copy(&storage).await;
    let service = SearchService::new(&storage, dialling_cache());

    let results = service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search")
        .releases;

    assert_eq!(
        vec![
            (nzb, vec!["usenet".to_owned()]),
            (
                "magnet:?xt=urn:btih:matrixcopy".to_owned(),
                vec!["torrents".to_owned()],
            ),
        ],
        targets(&results),
        "a free-text search lists the Usenet copy first on a tie too",
    );
    storage.close().await;
}

// Different download URLs derive different `release_id`s, so a blocklist entry can flag exactly one of them.
async fn newznab_two_release_mock() -> MockServer {
    let server = MockServer::start().await;
    let body = mocks::feed(&[
        FeedItem {
            length: 1000,
            seeders: Some(42),
            ..mocks::torznab_item(
                "The.Matrix.1999.1080p.WEB-DL-FLUX",
                "magnet:?xt=urn:btih:aaaa",
                2040,
            )
        },
        FeedItem {
            length: 900,
            seeders: Some(20),
            ..mocks::torznab_item(
                "The.Matrix.1999.720p.WEB-DL-FLUX",
                "magnet:?xt=urn:btih:bbbb",
                2040,
            )
        },
    ]);
    mocks::mount_search(&server, None, &body, None).await;
    server
}

#[tokio::test]
async fn search_flags_only_the_blocklisted_release() {
    const BLOCKLISTED_TITLE: &str = "The.Matrix.1999.720p.WEB-DL-FLUX";
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_two_release_mock().await;
    create_indexer(&storage, "primary", format!("{}/api", server.uri())).await;
    let service = SearchService::new(&storage, dialling_cache());

    // First pass, empty blocklist: nothing is flagged, and we learn the
    // release's content-derived id to blocklist by.
    let clean = service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search")
        .releases;
    assert_eq!(2, clean.len());
    assert!(
        clean.iter().all(|release| !release.blocklisted),
        "nothing is flagged before any release is blocklisted",
    );
    let target = clean
        .iter()
        .find(|release| release.title == BLOCKLISTED_TITLE)
        .expect("the 720p release is present");
    storage
        .blocklist()
        .insert(&NewBlocklistEntry {
            release_id: target.release_id.clone(),
            title: Some(target.title.clone()),
            target: None,
            reason: "retired by the reconciler".to_owned(),
            indexer: None,
            blocklisted_at: 1,
        })
        .await
        .expect("blocklist insert");

    // Second pass: exactly the blocklisted release carries the flag, the
    // other stays clean, and the candidate set is unchanged — the flag is
    // display-only, it never filters or re-sorts.
    let flagged = service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search")
        .releases;
    assert_eq!(
        2,
        flagged.len(),
        "the blocklisted release is flagged, not filtered out",
    );
    for release in &flagged {
        assert_eq!(
            release.title == BLOCKLISTED_TITLE,
            release.blocklisted,
            "only the blocklisted release is flagged: {}",
            release.title,
        );
    }
    storage.close().await;
}

async fn create_indexer(storage: &Storage, name: &str, url: String) -> i64 {
    create_indexer_in(storage, name, url, 2040).await
}

async fn mark_unhealthy(storage: &Storage, id: i64) {
    storage
        .sit_outs()
        .note_probe(&ProbeReport {
            indexer_id: id,
            probed_at: 1,
            by: Prober::Loop,
            judge: Judge::Probe,
            duration: Duration::from_secs(1),
            verdict: ProbeVerdict::Failed {
                cause: SourceCause::Unreachable,
                reason: "connection refused".to_owned(),
            },
        })
        .await
        .expect("a failed probe");
}

#[tokio::test]
async fn default_search_skips_stored_unhealthy_but_queries_healthy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // The unhealthy indexer's endpoint must receive zero requests.
    let dead = newznab_search_mock(Some(0)).await;
    let healthy = newznab_search_mock(Some(1)).await;
    let dead_id = create_indexer(&storage, "dead", format!("{}/api", dead.uri())).await;
    mark_unhealthy(&storage, dead_id).await;
    create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;

    let results = SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search")
        .releases;

    // Only the healthy indexer contributed; the dead one was never queried.
    assert_eq!(1, results.len());
    assert_eq!(vec!["healthy".to_owned()], results[0].indexers);
    dead.verify().await;
    healthy.verify().await;
    storage.close().await;
}

// A stored session that no longer reads is that indexer's own unusable
// row: the fan-out skips it like an unbuildable one and keeps the others.
#[tokio::test]
async fn an_indexer_whose_stored_session_cannot_be_read_is_skipped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let broken = newznab_search_mock(Some(0)).await;
    let healthy = newznab_search_mock(Some(1)).await;
    let broken_id = create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;
    storage
        .tracker_sessions()
        .upsert(broken_id, b"not a session", None, 100)
        .await
        .expect("store an unreadable session");
    create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;

    let results = SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("the search succeeds without the broken indexer")
        .releases;

    assert_eq!(
        vec![vec!["healthy".to_owned()]],
        results
            .iter()
            .map(|release| release.indexers.clone())
            .collect::<Vec<_>>(),
    );
    broken.verify().await;
    healthy.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn an_indexer_that_timed_out_three_searches_in_a_row_sits_out_the_default_search() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let slow = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(3)))
        .mount(&slow)
        .await;
    let healthy = newznab_search_mock(Some(2)).await;
    let slow_id = create_indexer(&storage, "slow", format!("{}/api", slow.uri())).await;
    sqlx::query("UPDATE indexers SET timeout_secs = 1 WHERE id = ?1")
        .bind(slow_id)
        .execute(storage.pool().write())
        .await
        .expect("give the slow indexer a 1 s request timeout");
    create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
    let now = Timestamp::now().as_second();
    for searched_at in [now - 200, now - 100] {
        storage
            .sit_outs()
            .note_search(
                searched_at,
                &[dial_of(slow_id, SearchOutcomeKind::TimedOut, None)],
            )
            .await
            .expect("record a timed-out search");
    }
    let (hook, cache, dispatcher) = failure_hook().await;
    let service = SearchService::new(&storage, cache);

    service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("the third search");
    let dialled_by_three = slow.received_requests().await.expect("recording").len();
    let fourth = service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("the fourth search")
        .releases;

    assert_eq!(
        (vec![vec!["healthy".to_owned()]], dialled_by_three),
        (
            fourth
                .into_iter()
                .map(|release| release.indexers)
                .collect::<Vec<_>>(),
            slow.received_requests().await.expect("recording").len()
        ),
        "after its third timeout in a row the slow indexer is not dialled",
    );
    drop(service);
    assert_eq!(
        vec!["indexer/slow".to_owned()],
        failures_published(&hook, dispatcher).await,
        "the third timeout publishes the failure once",
    );
    healthy.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn unbuildable_indexer_row_is_skipped_not_search_aborting() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let healthy = newznab_search_mock(Some(1)).await;
    // A row no adapter can build — created straight through the repo, since
    // the API write boundary would reject its URL.
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::None,
            ..test_util::new_indexer("leftover", TrackerKind::Torznab, "not a url", &[2040])
        })
        .await
        .expect("create leftover row");
    create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;

    let results = SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("an unbuildable row must not abort the search")
        .releases;

    assert_eq!(1, results.len());
    assert_eq!(vec!["healthy".to_owned()], results[0].indexers);
    healthy.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn a_stored_indexer_of_an_unknown_kind_fails_the_search() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query(
        "INSERT INTO indexers (name, kind, url, auth_kind, auth_secret_enc, categories, \
             enabled, priority, timeout_secs, created_at) \
             VALUES ('leftover', 'cardigann', 'https://indexer.example/api', 'none', NULL, \
             '[\"2040\"]', 1, 0, NULL, 1)",
    )
    .execute(storage.pool().write())
    .await
    .expect("the row holds a leftover kind");

    let searched = SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await;

    assert!(
        matches!(
            searched,
            Err(SearchServiceError::Storage(
                cider_storage::StorageError::MalformedData(_)
            ))
        ),
        "{:?}",
        searched.err()
    );
    storage.close().await;
}

#[tokio::test]
async fn explicitly_named_unhealthy_indexer_is_still_queried() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Named explicitly, the unhealthy indexer MUST be tried (a manual search
    // can revive it — the re-probe then flips its health back).
    let dead = newznab_search_mock(Some(1)).await;
    let dead_id = create_indexer(&storage, "dead", format!("{}/api", dead.uri())).await;
    mark_unhealthy(&storage, dead_id).await;

    let results = SearchService::new(&storage, dialling_cache())
        .search(
            "the matrix",
            &BTreeSet::new(),
            &["dead".to_owned()],
            profile(),
        )
        .await
        .expect("search")
        .releases;

    assert_eq!(1, results.len());
    dead.verify().await;
    storage.close().await;
}

async fn rate_limiting(retry_after: Option<&str>) -> MockServer {
    let answer = retry_after.map_or_else(
        || ResponseTemplate::new(429),
        |wait| ResponseTemplate::new(429).insert_header("Retry-After", wait),
    );
    answering_mock(answer).await
}

async fn stored_indexer(storage: &Storage, id: i64) -> IndexerRecord {
    storage
        .indexers()
        .by_id(id)
        .await
        .expect("read indexer")
        .expect("indexer row")
}

#[tokio::test]
async fn a_rate_limited_indexer_is_neither_stored_unhealthy_nor_announced() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let limited = rate_limiting(None).await;
    let id = create_indexer(&storage, "limited", format!("{}/api", limited.uri())).await;
    let (hook, cache, dispatcher) = failure_hook().await;
    let service = SearchService::new(&storage, cache);

    service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search");
    drop(service);

    let record = stored_indexer(&storage, id).await;
    assert_eq!(
        Some(SourceCause::RateLimited),
        record.sit_out.map(|run| run.cause()),
        "a rate limit sits the indexer out as a rate limit",
    );
    assert!(
        failures_published(&hook, dispatcher).await.is_empty(),
        "a rate limit publishes no indexer failure",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_rate_limit_throttles_the_indexer_for_the_wait_its_site_named() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let limited = rate_limiting(Some("600")).await;
    let id = create_indexer(&storage, "limited", format!("{}/api", limited.uri())).await;
    let service = SearchService::new(&storage, dialling_cache());

    let before = Timestamp::now().as_second();
    service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("first search");
    let after = Timestamp::now().as_second();
    let dialled = limited.received_requests().await.expect("recording").len();
    service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("second search");

    assert_eq!(1, dialled, "the 429 is asked once");
    assert_eq!(
        dialled,
        limited.received_requests().await.expect("recording").len(),
        "the throttle keeps the indexer out of the next default fan-out",
    );
    let throttle = stored_indexer(&storage, id)
        .await
        .sit_out
        .expect("the rate limit starts a run");
    assert!(
        (before..=after).contains(&throttle.since())
            && (before + 600..=after + 600).contains(&throttle.until()),
        "the run starts at the search and lasts the site's wait: {throttle:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_throttled_indexer_is_dialled_again_once_its_wait_is_over_and_an_answer_ends_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_search_mock(Some(1)).await;
    let id = create_indexer(&storage, "slowed", format!("{}/api", server.uri())).await;
    let now = Timestamp::now().as_second();
    throttle(&storage, id, now - 3_600, now - 1).await;

    let results = SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search")
        .releases;

    assert_eq!(1, results.len(), "the default fan-out dials it again");
    assert_eq!(
        None,
        stored_indexer(&storage, id).await.sit_out,
        "its answer ends the run",
    );
    server.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn a_throttle_holding_still_leaves_the_indexer_to_an_explicit_search_only() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = newznab_search_mock(Some(1)).await;
    let id = create_indexer(&storage, "slowed", format!("{}/api", server.uri())).await;
    let now = Timestamp::now().as_second();
    throttle(&storage, id, now, now + 3_600).await;
    let service = SearchService::new(&storage, dialling_cache());

    let default = service
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("default search")
        .releases;
    let named = service
        .search(
            "the matrix",
            &BTreeSet::new(),
            &["slowed".to_owned()],
            profile(),
        )
        .await
        .expect("named search")
        .releases;

    assert_eq!((0, 1), (default.len(), named.len()));
    server.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn each_rate_limit_of_a_run_without_a_wait_backs_off_longer() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let limited = rate_limiting(None).await;
    let id = create_indexer(&storage, "limited", format!("{}/api", limited.uri())).await;
    let service = SearchService::new(&storage, dialling_cache());
    let mut runs = Vec::new();
    for _ in 0..3 {
        let before = Timestamp::now().as_second();
        service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("search");
        let run = stored_indexer(&storage, id)
            .await
            .sit_out
            .expect("throttled");
        runs.push((run.since(), run.until() - before));
        // Its wait passes, so the next default search dials it again.
        sqlx::query("UPDATE indexers SET sit_out_until = sit_out_since WHERE id = ?1")
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("the wait passes");
    }

    let start = runs[0].0;
    assert!(
        runs.iter().all(|(since, _)| *since == start),
        "one run keeps its start: {runs:?}"
    );
    let waits: Vec<i64> = runs.iter().map(|(_, wait)| *wait).collect();
    assert!(
        (120..=121).contains(&waits[0])
            && (240..=241).contains(&waits[1])
            && (480..=481).contains(&waits[2]),
        "2, 4 then 8 minutes: {waits:?}",
    );
    storage.close().await;
}

async fn failure_hook() -> (MockServer, crate::AdapterCache, tokio::task::JoinHandle<()>) {
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&hook)
        .await;
    let subscriber = Subscriber::new(
        "ops",
        SafeWebhookUrl::from_url_trusted(
            Url::parse(&format!("{}/hook", hook.uri())).expect("the hook url parses"),
        ),
        None,
        vec!["cider.indexer.*".to_owned()],
    );
    let (bus, dispatcher) =
        EventBus::start(BusConfig::default(), vec![subscriber]).expect("the webhook bus starts");
    (
        hook,
        crate::AdapterCache::new(EgressPolicy::new(true), Arc::new(bus)),
        dispatcher,
    )
}

// The subjects of the indexer failures `hook` received, once every handle of
// its bus is dropped.
async fn failures_published(
    hook: &MockServer,
    dispatcher: tokio::task::JoinHandle<()>,
) -> Vec<String> {
    dispatcher.await.expect("the bus delivers its events");
    hook.received_requests()
        .await
        .expect("recording")
        .iter()
        .map(|request| {
            let event: serde_json::Value =
                serde_json::from_slice(&request.body).expect("a CloudEvent body");
            assert_eq!(
                "cider.indexer.failed.v1", event["type"],
                "an indexer failure"
            );
            event["subject"].as_str().expect("a subject").to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_search_names_the_indexer_that_failed_beside_the_releases_of_the_others() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let healthy = newznab_search_mock(Some(1)).await;
    let broken = mocks::newznab_error_mock().await;
    create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
    create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;

    let found = SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("a failing indexer does not fail the search");

    assert_eq!(
        (
            vec!["The.Matrix.1999.1080p.WEB-DL-FLUX"],
            vec![failure("broken", ERROR_REPLY_REASON)],
        ),
        (
            found
                .releases
                .iter()
                .map(|release| release.title.as_str())
                .collect::<Vec<_>>(),
            found.failures,
        ),
        "the healthy indexer's release is listed and the broken indexer is named with its reason",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_records_each_dialled_indexers_outcome() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let healthy = newznab_search_mock(Some(1)).await;
    let broken = mocks::newznab_error_mock().await;
    create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
    create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;

    SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("a failing indexer does not fail the search");
    let recorded: Vec<(String, String)> = sqlx::query_as(
        "SELECT i.name, o.outcome FROM indexer_search_outcome o
               JOIN indexers i ON i.id = o.indexer_id ORDER BY i.name",
    )
    .fetch_all(storage.pool().read())
    .await
    .expect("the indexer search outcomes read");

    assert_eq!(
        vec![
            ("broken".to_owned(), "failed".to_owned()),
            ("healthy".to_owned(), "answered".to_owned()),
        ],
        recorded,
        "one outcome is stored per indexer the search dialled",
    );
    storage.close().await;
}

async fn answering_mock(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_search_records_why_each_failed_indexer_failed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mut servers = Vec::new();
    for (name, response) in [
        ("auth", ResponseTemplate::new(401)),
        (
            "challenged",
            ResponseTemplate::new(403).insert_header("cf-mitigated", "challenge"),
        ),
        ("limited", ResponseTemplate::new(429)),
        (
            "malformed",
            ResponseTemplate::new(200).set_body_string("<rss><item></wrong></rss>"),
        ),
        (
            "other",
            ResponseTemplate::new(200).set_body_string(
                r#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#,
            ),
        ),
        ("unreachable", ResponseTemplate::new(500)),
    ] {
        servers.push((name, answering_mock(response).await));
    }
    for (name, server) in &servers {
        create_indexer(&storage, name, format!("{}/api", server.uri())).await;
    }

    SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("failing indexers do not fail the search");

    let failed = |name: &str, outcome: &str| (name.to_owned(), outcome.to_owned(), None);
    assert_eq!(
        vec![
            failed("auth", "auth_refused"),
            failed("challenged", "challenged"),
            failed("limited", "rate_limited"),
            failed("malformed", "malformed"),
            failed("other", "failed"),
            failed("unreachable", "unreachable"),
        ],
        recorded_outcomes(&storage).await,
        "each failed search is recorded with why it failed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_answer_a_cache_served_is_recorded_as_a_cache_hit() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/q.php"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("cf-cache-status", "HIT")
                .set_body_string("[]"),
        )
        .mount(&server)
        .await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::None,
            ..test_util::new_indexer(
                "The Pirate Bay",
                TrackerKind::ThePirateBay,
                &format!("{}/", server.uri()),
                &[2040],
            )
        })
        .await
        .expect("create the tracker");

    SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("search");

    assert_eq!(
        vec![(
            "The Pirate Bay".to_owned(),
            "answered".to_owned(),
            Some("hit".to_owned())
        )],
        recorded_outcomes(&storage).await,
        "the answer is recorded with the cache status it carried",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_the_budget_cut_is_recorded_cut_and_three_bench_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let slow = answering_mock(ResponseTemplate::new(200).set_delay(Duration::from_secs(3))).await;
    let slow_id = create_indexer(&storage, "slow", format!("{}/api", slow.uri())).await;
    let service = SearchService::new(&storage, dialling_cache())
        .with_budget(Some(Duration::from_millis(200)));

    for _ in 0..3 {
        service
            .search("the matrix", &BTreeSet::new(), &[], profile())
            .await
            .expect("a cut search");
    }
    let record = stored_indexer(&storage, slow_id).await;

    assert_eq!(
        (
            vec![
                ("slow".to_owned(), "cut".to_owned(), None),
                ("slow".to_owned(), "cut".to_owned(), None),
                ("slow".to_owned(), "cut".to_owned(), None),
            ],
            None,
            false,
        ),
        (
            recorded_outcomes(&storage).await,
            record.sit_out.clone(),
            record.sits_out_default_search(Timestamp::now().as_second()),
        ),
        "a search the caller's budget ended is recorded cut, never a timeout, so three \
             of them leave the indexer in the default searches",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_whose_every_indexer_failed_says_so() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let broken = mocks::newznab_error_mock().await;
    create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;

    let found = SearchService::new(&storage, dialling_cache())
        .search_targeted_diagnosed(
            "the matrix",
            &BTreeSet::new(),
            &[],
            profile(),
            SearchTarget::free_text(),
        )
        .await
        .expect("a failing indexer does not fail the search");

    assert!(
        found.failures.every_indexer_failed(),
        "the only indexer the search asked failed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_indexer_answering_with_nothing_is_not_a_failure() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let broken = mocks::newznab_error_mock().await;
    let empty = answering_mock(ResponseTemplate::new(200).set_body_string(mocks::EMPTY_FEED)).await;
    create_indexer(&storage, "broken", format!("{}/api", broken.uri())).await;
    create_indexer(&storage, "empty", format!("{}/api", empty.uri())).await;

    let found = SearchService::new(&storage, dialling_cache())
        .search_targeted_diagnosed(
            "the matrix",
            &BTreeSet::new(),
            &[],
            profile(),
            SearchTarget::free_text(),
        )
        .await
        .expect("a failing indexer does not fail the search");

    assert_eq!(
        (false, vec![failure("broken", ERROR_REPLY_REASON)]),
        (
            found.failures.every_indexer_failed(),
            ReleaseSearchView::new(Vec::new(), found.failures).failures,
        ),
        "the empty indexer answered, so only the broken one failed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_default_search_lists_the_routed_sources_that_sat_out_but_a_parked_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let healthy = newznab_search_mock(Some(1)).await;
    let unasked = newznab_search_mock(Some(0)).await;
    create_indexer(&storage, "healthy", format!("{}/api", healthy.uri())).await;
    let now = Timestamp::now().as_second();
    let tpb = create_indexer(&storage, "The Pirate Bay", format!("{}/api", unasked.uri())).await;
    throttle(&storage, tpb, now - 60, now + 600).await;
    let dead = create_indexer(&storage, "Dead", format!("{}/api", unasked.uri())).await;
    mark_unhealthy(&storage, dead).await;
    let parked = create_indexer(&storage, "RuTracker", format!("{}/api", unasked.uri())).await;
    storage
        .sit_outs()
        .note_probe(&cider_storage::ProbeReport {
            indexer_id: parked,
            probed_at: 1,
            by: cider_storage::Prober::Loop,
            judge: cider_storage::Judge::Probe,
            duration: Duration::from_secs(1),
            verdict: cider_storage::ProbeVerdict::Failed {
                cause: SourceCause::Challenged,
                reason: "Cloudflare bot challenge".to_owned(),
            },
        })
        .await
        .expect("a challenged probe");
    let music = create_indexer_in(
        &storage,
        "Music Only",
        format!("{}/api", unasked.uri()),
        3040,
    )
    .await;
    throttle(&storage, music, now - 60, now + 600).await;

    let view = SearchService::new(&storage, dialling_cache())
        .search(
            "the matrix",
            &BTreeSet::from([IndexerCategory::MoviesHD]),
            &[],
            profile(),
        )
        .await
        .expect("the search");

    assert_eq!(
        (
            vec![
                (
                    "The Pirate Bay".to_owned(),
                    SourceCauseView::RateLimited,
                    Some(now + 600)
                ),
                ("Dead".to_owned(), SourceCauseView::Unreachable, None),
            ],
            0,
        ),
        (
            view.skipped
                .iter()
                .map(|skipped| (
                    skipped.indexer.clone(),
                    skipped.cause,
                    (skipped.cause == SourceCauseView::RateLimited).then_some(skipped.until),
                ))
                .collect::<Vec<_>>(),
            unasked.received_requests().await.expect("recording").len(),
        ),
        "the search lists each source it would have asked that sat out, with its cause and \
             until, but a parked one and one that carries none of its categories, and dials none",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_picker_lists_a_source_sitting_out_because_its_address_is_not_allowed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let lan = storage
        .indexers()
        .create(&test_util::new_indexer(
            "LAN Tracker",
            TrackerKind::Newznab,
            "http://192.168.1.50:9117/api",
            &[2040],
        ))
        .await
        .expect("create indexer")
        .id;
    storage
        .sit_outs()
        .note_blocked(
            lan,
            1,
            "the indexer URL points to a private network address",
        )
        .await
        .expect("a blocked run");

    let view = SearchService::new(
        &storage,
        crate::AdapterCache::with_policy(EgressPolicy::new(false)),
    )
    .search(
        "the matrix",
        &BTreeSet::from([IndexerCategory::MoviesHD]),
        &[],
        profile(),
    )
    .await
    .expect("the search");

    assert_eq!(
        vec![("LAN Tracker".to_owned(), SourceCauseView::Blocked)],
        view.skipped
            .iter()
            .map(|skipped| (skipped.indexer.clone(), skipped.cause))
            .collect::<Vec<_>>(),
        "a source sitting out for a refused address is listed in the picker's skipped sources",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_sitting_out_slskd_is_missed_by_an_album_search_and_not_by_a_movie_search() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = settled_slskd_mock().await;
    let slskd = seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
    let now = Timestamp::now().as_second();
    throttle(&storage, slskd, now - 60, now + 600).await;
    let service = SearchService::new(&storage, dialling_cache());
    let expected = ExpectedAlbum {
        track_titles: vec!["Track 1".to_owned()],
    };
    let target = SearchTarget::for_library(["Some Album".to_owned()]);

    let album = service
        .search_soulseek_albums(
            &some_album(),
            &expected,
            &someone(),
            &profile(),
            &target,
            None,
        )
        .await
        .expect("the soulseek leg");
    let movie = service
        .search_targeted_diagnosed(
            "the matrix",
            &BTreeSet::from([IndexerCategory::MoviesHD]),
            &[],
            profile(),
            SearchTarget::free_text(),
        )
        .await
        .expect("the movie search");

    assert_eq!(
        (
            (
                SourceNames::new(["slskd"]),
                Some(SourceNames::new(["slskd"]))
            ),
            (SourceNames::default(), None),
        ),
        (
            (
                album.failures.missed_sources(),
                album.failures.unavailable_sources()
            ),
            (
                movie.failures.missed_sources(),
                movie.failures.unavailable_sources()
            ),
        ),
        "a rate-limited slskd is a source the album search missed, and no source a movie \
             search would have asked",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_sources_sitting_out_a_search_are_the_ones_its_categories_route() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let unasked = newznab_search_mock(Some(0)).await;
    let slskd_server = MockServer::start().await;
    let now = Timestamp::now().as_second();
    let tv = create_indexer_in(&storage, "TV", format!("{}/api", unasked.uri()), 5040).await;
    let movies =
        create_indexer_in(&storage, "Movies", format!("{}/api", unasked.uri()), 2040).await;
    let slskd = seed_soulseek_indexer_with(&storage, &slskd_server, Vec::new()).await;
    for id in [tv, movies, slskd] {
        throttle(&storage, id, now - 60, now + 600).await;
    }

    let sat_out = SearchService::new(&storage, dialling_cache())
        .sitting_out(&BTreeSet::from([IndexerCategory::TVHD]))
        .await
        .expect("the sitting-out read");

    assert_eq!(
        Some(SourceNames::new(["TV"])),
        sat_out.unavailable_sources(),
        "a TV search's sources sitting out are the rows its categories route, never slskd",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_track_search_carries_its_legs_sources_that_sat_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let unasked = newznab_search_mock(Some(0)).await;
    let slskd_server = MockServer::start().await;
    let now = Timestamp::now().as_second();
    let torrents =
        create_indexer_in(&storage, "Torrents", format!("{}/api", unasked.uri()), 3040).await;
    let slskd = seed_soulseek_indexer_with(&storage, &slskd_server, Vec::new()).await;
    for id in [torrents, slskd] {
        throttle(&storage, id, now - 60, now + 600).await;
    }
    let target = SearchTarget::for_library(["Some Album".to_owned()]);

    let found = SearchService::new(&storage, dialling_cache())
        .search_track(&TrackRequest {
            query: "artist track 1",
            categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
            wanted: &WantedTrack {
                title: "Track 1".to_owned(),
                album: "Some Album".to_owned(),
                artist: "Artist".to_owned(),
                credit: credited("Artist"),
                length: None,
            },
            profile: &profile(),
            target: &target,
            judged: &HashSet::new(),
            deadline: None,
        })
        .await
        .expect("the track search");

    assert_eq!(
        Some(SourceNames::new(["Torrents", "slskd"])),
        found.failures.unavailable_sources(),
        "the item search's torrent and Soulseek legs both carry the sources that sat out",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_item_search_keeps_a_usenet_copy_naming_the_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    let link = format!("{}/getnzb/3.nzb?apikey={INDEXER_KEY}", indexer.uri());
    let feed = format!(
        r#"<?xml version="1.0"?><rss><channel><item>
                <title>Pink Floyd - Animals [FLAC]</title>
                <enclosure url="{}" length="1000" type="application/x-nzb"/>
                <pubDate>{}</pubDate>
                <newznab:attr name="category" value="3040"/>
            </item></channel></rss>"#,
        link.replace('&', "&amp;"),
        jiff::fmt::rfc2822::to_string(&Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC))
            .expect("an rfc 2822 date"),
    );
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed))
        .mount(&indexer)
        .await;
    let body = nzb_naming(&[
        "01 - Pigs on the Wing.flac",
        "02 - Pigs.flac",
        "Animals.par2",
    ]);
    mount_counted_nzb(&indexer, "/getnzb/3.nzb", body.clone(), 1).await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new(INDEXER_KEY.to_owned())),
            ..test_util::new_indexer(
                "usenet",
                TrackerKind::Newznab,
                &format!("{}/api", indexer.uri()),
                &[3040],
            )
        })
        .await
        .expect("create indexer");
    let target = SearchTarget::for_library(["Animals".to_owned()]);
    let music = QualityProfile {
        upgrade_allowed: false,
        ..test_util::quality_profile(
            "music",
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        )
    };

    let found = SearchService::new(&storage, dialling_cache())
        .search_track(&TrackRequest {
            query: "pink floyd pigs",
            categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
            wanted: &WantedTrack {
                title: "Pigs".to_owned(),
                album: "Animals".to_owned(),
                artist: "Pink Floyd".to_owned(),
                credit: credited("Pink Floyd"),
                length: None,
            },
            profile: &music,
            target: &target,
            judged: &HashSet::new(),
            deadline: None,
        })
        .await
        .expect("the track search");

    assert_eq!(
        vec![(
            ReleaseProtocol::Usenet,
            Some("02 - Pigs.flac".to_owned()),
            Some(bytes::Bytes::from(body)),
        )],
        found
            .kept
            .iter()
            .map(|view| (view.protocol, view.track_file.clone(), view.nzb.clone()))
            .collect::<Vec<_>>(),
        "the Usenet post naming the track's file is kept with that file and the NZB its \
             check read",
    );
    storage.close().await;
}

// Indexer names are not unique: two indexers sharing a name that both fail
// are two failures, each under that name.
#[tokio::test]
async fn two_failed_indexers_sharing_a_name_are_two_failures() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let first = mocks::newznab_error_mock().await;
    let second = mocks::newznab_error_mock().await;
    create_indexer(&storage, "broken", format!("{}/api", first.uri())).await;
    create_indexer(&storage, "broken", format!("{}/api", second.uri())).await;

    let found = SearchService::new(&storage, dialling_cache())
        .search("the matrix", &BTreeSet::new(), &[], profile())
        .await
        .expect("failing indexers do not fail the search");

    assert_eq!(
        vec![
            failure("broken", ERROR_REPLY_REASON),
            failure("broken", ERROR_REPLY_REASON),
        ],
        found.failures,
        "each failed indexer has its own entry",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_explicitly_named_blocked_indexer_is_not_dialled() {
    // The `indexers=` filter deliberately bypasses the sit-out skip
    // so a manual search can revive a dead row. It does NOT bypass the egress
    // guard: the guard sits inside `build_indexer`, below the health
    // check, so a named private row is never dialled. The fan-out isolates
    // every build failure uniformly, so the observable result is an empty
    // result set — the row is left out, not the request rejected.
    let TestStorage { storage, dir: _dir } = storage().await;
    let blocked = newznab_search_mock(Some(0)).await;
    create_indexer(&storage, "private", format!("{}/api", blocked.uri())).await;

    let results = SearchService::new(&storage, crate::AdapterCache::default())
        .search(
            "the matrix",
            &BTreeSet::new(),
            &["private".to_owned()],
            profile(),
        )
        .await
        .expect("a blocked row is isolated, not fatal to the search")
        .releases;

    assert_eq!(
        0,
        results.len(),
        "a blocked indexer contributes nothing; naming it explicitly does not dial it",
    );
    blocked.verify().await;
    storage.close().await;
}

// The mock REQUIRES `t=search` and the exact `q=`, so a dropped or misrouted term fails the request rather than passing silently.
#[tokio::test]
async fn free_text_search_forwards_the_term_to_the_indexer() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let body = r#"<?xml version="1.0"?><rss><channel></channel></rss>"#;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "unique-marker-167"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(1)
        .mount(&server)
        .await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Newznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("create indexer");
    SearchService::new(&storage, dialling_cache())
        .search("unique-marker-167", &BTreeSet::new(), &[], profile())
        .await
        .expect("search");
    server.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn targeted_tv_search_issues_tvsearch_to_the_indexer() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let body = r#"<?xml version="1.0"?><rss><channel></channel></rss>"#;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("q", "Some Show"))
        .and(query_param("season", "2"))
        .and(query_param("ep", "8"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(1)
        .mount(&server)
        .await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Newznab,
            &format!("{}/api", server.uri()),
            &[5040],
        ))
        .await
        .expect("create indexer");
    SearchService::new(&storage, dialling_cache())
        .search_targeted_diagnosed(
            "Some Show S02E08",
            &BTreeSet::from([IndexerCategory::TVHD]),
            &[],
            profile(),
            SearchTarget::for_library(["Some Show".to_owned()]).with_tv(TvSearch {
                title: "Some Show".to_owned(),
                season: 2,
                episode: Some(8),
            }),
        )
        .await
        .expect("tv search");
    server.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn an_albums_wanted_titles_leave_out_its_optional_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let bonus = storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 3,
            title: "Bonus".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("bonus track")
        .id;
    storage
        .tracks()
        .mark_edition_extras(
            album_id,
            &[bonus],
            Timestamp::from_second(50).expect("timestamp"),
        )
        .await
        .expect("the bonus track is marked optional");

    let wanted = ExpectedAlbum::wanted(&storage, album_id)
        .await
        .expect("the wanted titles read");

    assert_eq!(
        ExpectedAlbum {
            track_titles: vec!["Track 1".to_owned(), "Track 2".to_owned()],
        },
        wanted,
        "the album's own tracks are wanted, its optional bonus track is not",
    );
    storage.close().await;
}

// Both indexers answer the artist query: the Usenet one with another album
// of the artist, which ranks first.
#[tokio::test]
async fn the_artist_pack_fallback_reads_no_nzb_and_asks_no_usenet_indexer() {
    const PACK: &str = "Pink Floyd - Discography [FLAC]";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let usenet = MockServer::start().await;
    let tracker = MockServer::start().await;
    // Two indexers on one host have no single owner of a link, so nothing would be fetched.
    let tracker_url = format!("http://localhost:{}", tracker.address().port());
    for (kind, server, url, title, file) in [
        (
            TrackerKind::Newznab,
            &usenet,
            usenet.uri(),
            "Pink Floyd - Meddle [FLAC]",
            "meddle.nzb",
        ),
        (
            TrackerKind::Torznab,
            &tracker,
            tracker_url,
            PACK,
            "pack.torrent",
        ),
    ] {
        let item = music_item(title, &format!("{url}/{file}"));
        artist_only_indexer(&storage, kind, server, &url, &item).await;
    }
    Mock::given(method("GET"))
        .and(path("/meddle.nzb"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(nzb_naming(&["01 - Echoes.flac"]), "application/x-nzb"),
        )
        .mount(&usenet)
        .await;
    mount_torrent_file(
        &tracker,
        "/pack.torrent",
        pack_torrent_bytes(
            "Pink Floyd Discography",
            &[
                (&["Animals", "01 - Track 1.flac"], 10),
                (&["Animals", "02 - Track 2.flac"], 10),
                (&["Meddle", "01 - Echoes.flac"], 10),
            ],
        ),
        Duration::ZERO,
    )
    .await;
    let judged = JudgedReleases::new(Vec::new());

    let mut kept = Vec::new();
    for purpose in [
        CandidatesFor::Grab {
            judged: &judged,
            deadline: None,
        },
        CandidatesFor::Picker {
            budget: Duration::from_secs(20),
            grace: Duration::from_secs(2),
        },
    ] {
        kept.push(animals_found(&storage, album_id, purpose).await);
    }

    let the_pack = vec![(PACK.to_owned(), true)];
    let the_album_asked = format!("/api {ANIMALS_QUERY}");
    assert_eq!(
        (
            vec![the_pack.clone(), the_pack],
            vec![the_album_asked.clone(), the_album_asked],
        ),
        (kept, requests_with_query(&usenet).await),
        "the loop and the picker each keep the torrent pack; the Usenet indexer is asked for \
             the album alone and none of its NZBs is fetched",
    );
    storage.close().await;
}

// An indexer at `url` that finds nothing for the album and `item` for its artist.
async fn artist_only_indexer(
    storage: &Storage,
    kind: TrackerKind,
    server: &MockServer,
    url: &str,
    item: &str,
) {
    for (query, items) in [(ANIMALS_QUERY, ""), (PINK_FLOYD_QUERY, item)] {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("q", query))
            .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                r#"<?xml version="1.0"?><rss><channel>{items}</channel></rss>"#
            )))
            .mount(server)
            .await;
    }
    storage
        .indexers()
        .create(&test_util::new_indexer(
            &kind.to_string(),
            kind,
            &format!("{url}/api"),
            &[3040],
        ))
        .await
        .expect("create indexer");
}

// The title and pack mark of each candidate kept for Pink Floyd's *Animals*.
async fn animals_found(
    storage: &Storage,
    album_id: i64,
    purpose: CandidatesFor<'_>,
) -> Vec<(String, bool)> {
    let target = SearchTarget::for_library(["Pink Floyd".to_owned(), "Animals".to_owned()]);
    SearchService::new(storage, dialling_cache())
        .album_candidates(
            &AlbumRequest {
                album: TitledAlbum {
                    artist: "Pink Floyd",
                    title: "Animals",
                    release_type: ReleaseType::Album,
                },
                album_id,
                credit: &credited("Pink Floyd"),
                album_query: ANIMALS_QUERY,
                album_target: &target,
                artist_query: PINK_FLOYD_QUERY,
                artist_target: &target,
                categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                profile: &QualityProfile {
                    upgrade_allowed: false,
                    ..test_util::quality_profile(
                        "music",
                        MediaType::Music,
                        &[QualityTier::Flac],
                        QualityTier::Flac,
                    )
                },
                held: &HashSet::new(),
                purpose,
            },
            verified_at(),
        )
        .await
        .expect("the album search")
        .kept
        .into_iter()
        .map(|release| (release.title, release.pack))
        .collect()
}

fn music_item(title: &str, link: &str) -> String {
    format!(
        r#"<item>
                <title>{title}</title>
                <enclosure url="{link}" length="1000"/>
                <pubDate>{}</pubDate>
                <newznab:attr name="category" value="3040"/>
            </item>"#,
        rfc2822::to_string(&Timestamp::now().to_zoned(TimeZone::UTC)).expect("an rfc 2822 date"),
    )
}

// Each request's path, followed by its `q` when it carries one.
async fn requests_with_query(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .map(|request| {
            request
                .url
                .query_pairs()
                .find(|(name, _value)| name == "q")
                .map_or_else(
                    || request.url.path().to_owned(),
                    |(_name, query)| format!("{} {query}", request.url.path()),
                )
        })
        .collect()
}

#[tokio::test]
async fn the_album_search_sends_soulseek_its_own_spelling_and_torrents_the_scene_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let slskd = settled_slskd_mock().await;
    seed_soulseek_indexer_with(&storage, &slskd, Vec::new()).await;
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<?xml version="1.0"?><rss><channel></channel></rss>"#),
        )
        .mount(&torznab)
        .await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "torznab",
            TrackerKind::Torznab,
            &format!("{}/api", torznab.uri()),
            &[3040],
        ))
        .await
        .expect("create the torznab indexer");
    let target =
        SearchTarget::for_library(["Brock Berrigan".to_owned(), "April's Neck Brace".to_owned()]);

    SearchService::new(&storage, dialling_cache())
        .album_candidates(
            &AlbumRequest {
                album: TitledAlbum {
                    artist: "Brock Berrigan",
                    title: "April's Neck Brace",
                    release_type: ReleaseType::Album,
                },
                album_id,
                credit: &credited("Brock Berrigan"),
                album_query: "Brock Berrigan Aprils Neck Brace",
                album_target: &target,
                artist_query: "Brock Berrigan",
                artist_target: &target,
                categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                profile: &profile(),
                held: &HashSet::new(),
                purpose: CandidatesFor::Grab {
                    judged: &JudgedReleases::new(Vec::new()),
                    deadline: None,
                },
            },
            verified_at(),
        )
        .await
        .expect("the album search");

    let soulseek_texts: Vec<String> = slskd
        .received_requests()
        .await
        .expect("the slskd mock records requests")
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .filter_map(|request| {
            serde_json::from_slice::<serde_json::Value>(&request.body)
                .ok()
                .and_then(|body| body["searchText"].as_str().map(str::to_owned))
        })
        .collect();
    let torrent_queries: Vec<String> = torznab
        .received_requests()
        .await
        .expect("the torznab mock records requests")
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(name, _value)| name == "q")
                .map(|(_name, query)| query.into_owned())
        })
        .collect();
    assert_eq!(
        (
            vec!["Brock Berrigan Neck Brace".to_owned()],
            vec![
                "Brock Berrigan Aprils Neck Brace".to_owned(),
                "Brock Berrigan".to_owned(),
            ],
        ),
        (soulseek_texts, torrent_queries),
        "slskd is asked without the word holding an apostrophe; the torrent search keeps \
             the scene spelling, then falls back to the artist",
    );
    storage.close().await;
}

#[test]
fn a_soulseek_row_is_searched_only_for_music() {
    let searched = |media| {
        [
            TrackerKind::Soulseek,
            TrackerKind::Torznab,
            TrackerKind::Newznab,
        ]
        .map(|kind| super::searched_for(media, kind))
    };
    assert_eq!(
        [[false, true, true], [false, true, true], [true, true, true]],
        [MediaType::Movies, MediaType::Tv, MediaType::Music].map(searched),
    );
}

// The torrent fan-out (`run_search`) MUST NOT query a soulseek-kind
// indexer — its raw per-file hits only make sense through the album matcher,
// and here they would outrank the folder candidate with an unenqueueable
// per-file URL. A music-category soulseek row (creatable by a direct API
// write) would otherwise be pulled into the torrent path; the kind exclusion
// drops it. `expect(0)` on the slskd search endpoint verifies it is never hit.
#[tokio::test]
async fn run_search_excludes_a_soulseek_indexer_from_the_torrent_fan_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    // Music categories — absent the exclusion this row matches the query and
    // is fanned out on the torrent path.
    seed_soulseek_indexer_with(&storage, &server, test_util::categories(&[3040])).await;
    let service = SearchService::new(&storage, crate::AdapterCache::default());

    let found = service
        .search_targeted_diagnosed(
            "some album",
            &BTreeSet::from([IndexerCategory::MusicLossless]),
            &[],
            profile(),
            SearchTarget::free_text(),
        )
        .await
        .expect("diagnosed search");

    assert!(
        found.kept.is_empty(),
        "a soulseek indexer yields zero torrent-path candidates",
    );
    // MockServer's expect(0) verifies on drop: the torrent fan-out never
    // reached the soulseek /searches endpoint.
    storage.close().await;
}
