use std::collections::{BTreeSet, HashSet};

use cider_core::{
    ApiKeyCredential, IndexerAuth, MediaType, QualityProfile, QualityTier, ReleaseProtocol,
    TrackerKind,
};
use cider_indexers::IndexerCategory;
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{NewIndexer, SourceNames};
use jiff::Timestamp;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::album_match::WantedTrack;
use crate::fixtures::{
    INDEXER_KEY, create_indexer_in, credited, dialling_cache, mount_counted_nzb,
    newznab_search_mock, nzb_naming, profile, seed_soulseek_indexer_with, throttle,
};
use crate::orchestrator::SearchTarget;
use crate::service::{GrabFiles, SearchService};

use super::TrackRequest;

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
            GrabFiles::Track("02 - Pigs.flac".to_owned()),
            Some(bytes::Bytes::from(body)),
        )],
        found
            .kept
            .iter()
            .map(|view| (view.protocol, view.files.clone(), view.nzb.clone()))
            .collect::<Vec<_>>(),
        "the Usenet post naming the track's file is kept with that file and the NZB its \
             check read",
    );
    storage.close().await;
}
