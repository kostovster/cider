// An NZB link carries the indexer's key, so the file-list check's lines name it by its origin alone.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeSet, HashSet};

use cider_common::log_capture::LogCapture;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{
    ApiKeyCredential, Artist, IndexerAuth, IndexerCategory, MediaType, QualityProfile, QualityTier,
    TrackerKind,
};
use cider_search::{AdapterCache, Credit, SearchService, SearchTarget, TrackRequest, WantedTrack};
use cider_storage::NewIndexer;
use cider_storage::test_util::{self, TestStorage, storage};
use jiff::Timestamp;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn pink_floyd() -> Artist {
    Artist {
        id: 1,
        mb_id: None,
        name: "Pink Floyd".to_owned(),
        sort_name: "Pink Floyd".to_owned(),
        country: None,
        genres: Vec::new(),
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: Timestamp::UNIX_EPOCH,
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    }
}

#[tokio::test]
async fn an_nzb_check_failure_logs_the_link_by_its_origin_only() {
    const PATH_KEY: &str = "MARK_nzb_check_path_key";
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    let link = format!(
        "{}/getnzb/{PATH_KEY}/4.nzb?apikey={PATH_KEY}",
        indexer.uri()
    );
    let feed = format!(
        r#"<?xml version="1.0"?><rss><channel><item>
            <title>MARK_nzb_check Pink Floyd - Animals [FLAC]</title>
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
    Mock::given(method("GET"))
        .and(path(format!("/getnzb/{PATH_KEY}/4.nzb")))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&indexer)
        .await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new(PATH_KEY.to_owned())),
            ..test_util::new_indexer(
                "usenet",
                TrackerKind::Newznab,
                &format!("{}/api", indexer.uri()),
                &[3040],
            )
        })
        .await
        .expect("create indexer");
    let music = QualityProfile {
        upgrade_allowed: false,
        ..test_util::quality_profile(
            "music",
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        )
    };

    let found = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)))
        .search_track(&TrackRequest {
            query: "pink floyd pigs",
            categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
            wanted: &WantedTrack {
                title: "Pigs".to_owned(),
                album: "Animals".to_owned(),
                artist: "Pink Floyd".to_owned(),
                credit: Credit::of(&pink_floyd()),
                length: None,
            },
            profile: &music,
            target: &SearchTarget::for_library(["Animals".to_owned()]),
            judged: &HashSet::new(),
            deadline: None,
        })
        .await
        .expect("the track search");

    assert!(
        found.kept.is_empty(),
        "an NZB that could not be read is no copy of the track"
    );
    assert!(
        capture.has_line_with(&[
            "NZB file-list check",
            "unread=1",
            &format!("indexers={}", indexer.uri()),
        ]),
        "one INFO line counts the pass's NZB checks and names the indexer by its origin; \
         captured:\n{}",
        capture.text(),
    );
    assert!(
        !capture.text().contains(PATH_KEY),
        "no captured line carries the link's path or query; captured:\n{}",
        capture.text(),
    );
    storage.close().await;
}
