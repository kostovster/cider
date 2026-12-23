use std::collections::{BTreeSet, HashMap};

use cider_core::{QualityTier, ReleaseProtocol};
use cider_download::{ReleaseUrl, WantedFiles};
use cider_indexers::{IndexerId, Release};
use cider_storage::test_util::{TestStorage, storage};
use jiff::Timestamp;
use url::Url;

use crate::orchestrator::RankedRelease;
use crate::scoring::MatchScore;
use crate::service::fixtures::album_candidate;

// The album matcher's pinned folder links: their grabs and blocklist rows
// key on these release ids.
#[test]
fn a_folder_link_keeps_the_release_id_its_blocklist_rows_carry() {
    let ids: Vec<String> = [
        "slsk://Peer/Album",
        "slsk://MixedCase/Album%2F",
        "slsk://a%2Fb/Music%5CAlbum%5C",
        "slsk://ev%2Fil%3Fx%23y/Music%5C..",
        "slsk://%C3%9Cn%C3%AF/a.b",
        "slsk://Peer/D%C3%A9j%C3%A0%20Vu",
        "slsk://Peer/",
        "slsk://x.y/Album",
    ]
    .into_iter()
    .map(super::release_id_of_url)
    .collect();
    assert_eq!(
        vec![
            "32c0d664221761674a1cb0384476a27af4d16c0f841eedb736511d017d4f61ec",
            "15549ef3b617eaa68c2df627105cb3e1fbb5dabb2260c5226d24bc8ebfceb255",
            "ff42af09e4446c6fe543cc125c86c256726e721efc48f6bbb7da5d15efc15f18",
            "5282ba13dda87122b1721bb8f3892cfaf57c1142e9ba1abf7f963cd434e81b66",
            "acabe5cd60a611fa207ecee66a35d2012e561275e8ba83c4d5921186786c8bc1",
            "1e5f027afdaa7bc70f2ab91f461f0308116640073bc8a5f456381b1b8fb67b50",
            "875a5a5c5ea7b29cf5b4af41bf1b648c732ddcee268045526413b45e30b2a384",
            "fa9086b0617512b0a82405287d414750a57c9218855711c9578c328ae446d866",
        ],
        ids,
    );
}

#[test]
fn rank_releases_keeps_the_first_copy_then_orders_by_score_and_protocol() {
    let scored = |id: &str, protocol: ReleaseProtocol, total: i32| super::ReleaseView {
        protocol,
        score: super::ScoreView {
            total,
            components: std::collections::BTreeMap::new(),
        },
        ..album_candidate(id, &format!("magnet:?xt=urn:btih:{id}"))
    };
    let mut views = vec![
        scored("twice", ReleaseProtocol::Torrent, 100),
        scored("torrent", ReleaseProtocol::Torrent, 200),
        scored("twice", ReleaseProtocol::Torrent, 300),
        scored("usenet", ReleaseProtocol::Usenet, 200),
    ];

    super::rank_releases(&mut views);

    assert_eq!(
        vec![("usenet", 200), ("torrent", 200), ("twice", 100)],
        views
            .iter()
            .map(|view| (view.release_id.as_str(), view.score.total))
            .collect::<Vec<_>>(),
        "the later copy of `twice` is dropped, then Usenet wins the tie at 200",
    );
}

#[tokio::test]
async fn rank_releases_puts_a_clean_copy_before_a_multi_one_of_equal_score() {
    const MULTI: &str = "Dune.2021.MULTi.2160p.WEB-DL.DDP5.1-DDD";
    const CLEAN: &str = "Dune.2021.2160p.WEB-DL.DDP5.1-CCC";
    let TestStorage { storage, dir: _dir } = storage().await;
    let blocklist = storage
        .blocklist()
        .release_ids()
        .await
        .expect("the blocklist reads");
    let names = HashMap::new();
    let view = |title: &str| {
        super::ReleaseView::from_ranked(
            &usenet_4k(title),
            &names,
            &blocklist,
            super::Barred::AnyEntry,
        )
    };
    let mut views = vec![view(MULTI), view(CLEAN)];

    super::rank_releases(&mut views);

    assert_eq!(
        vec![CLEAN, MULTI],
        views
            .iter()
            .map(|view| view.title.as_str())
            .collect::<Vec<_>>(),
        "a picker lists a clean copy before a MULTi one of equal score and quality",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_release_is_served_with_its_wire_fields_alone() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let blocklist = storage
        .blocklist()
        .release_ids()
        .await
        .expect("the blocklist reads");
    let view = super::ReleaseView::from_ranked(
        &usenet_4k("Dune.2021.2160p.WEB-DL.DDP5.1-CCC"),
        &HashMap::from([(IndexerId::new(1), "primary".to_owned())]),
        &blocklist,
        super::Barred::AnyEntry,
    );

    assert_eq!(
        concat!(
            r#"{"release_id":"584920d807af1de23c1c0f56f6c0b17132d7f17493ce3d903577d625da7a3953","#,
            r#""title":"Dune.2021.2160p.WEB-DL.DDP5.1-CCC","#,
            r#""download_url":"https://indexer.invalid/Dune.2021.2160p.WEB-DL.DDP5.1-CCC.nzb","#,
            r#""size_bytes":1,"quality":"WebDl2160p","published_at":0,"categories":[],"#,
            r#""served_by":"primary","indexers":["primary"],"#,
            r#""score":{"total":1040,"components":{"availability":20,"source":20,"tier":1000}},"#,
            r#""pack":false,"blocklisted":false}"#,
        ),
        serde_json::to_string(&view).expect("the view serialises"),
        "the served text holds the wire fields in their order and nothing of the grab's own",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_release_is_served_with_the_word_of_the_tier_it_ranked_on() {
    const WORDS: [(Option<QualityTier>, &str); 20] = [
        (None, "Unknown"),
        (Some(QualityTier::Unknown), "Unknown"),
        (Some(QualityTier::Sdtv), "Sdtv"),
        (Some(QualityTier::WebDl480p), "WebDl480p"),
        (Some(QualityTier::BluRay480p), "BluRay480p"),
        (Some(QualityTier::UnknownSource720p), "UnknownSource720p"),
        (Some(QualityTier::WebDl720p), "WebDl720p"),
        (Some(QualityTier::BluRay720p), "BluRay720p"),
        (Some(QualityTier::UnknownSource1080p), "UnknownSource1080p"),
        (Some(QualityTier::WebDl1080p), "WebDl1080p"),
        (Some(QualityTier::BluRay1080p), "BluRay1080p"),
        (Some(QualityTier::UnknownSource2160p), "UnknownSource2160p"),
        (Some(QualityTier::WebDl2160p), "WebDl2160p"),
        (Some(QualityTier::BluRay2160p), "BluRay2160p"),
        (Some(QualityTier::Flac), "Flac"),
        (Some(QualityTier::Mp3_320), "Mp3_320"),
        (Some(QualityTier::Mp3_V0), "Mp3_V0"),
        (Some(QualityTier::Vorbis_High), "Vorbis_High"),
        (Some(QualityTier::Aac_256), "Aac_256"),
        (Some(QualityTier::AudioOther), "AudioOther"),
    ];
    let TestStorage { storage, dir: _dir } = storage().await;
    let blocklist = storage
        .blocklist()
        .release_ids()
        .await
        .expect("the blocklist reads");

    let served = WORDS.map(|(tier, _word)| {
        let ranked = RankedRelease {
            tier,
            ..usenet_4k("Dune.2021.2160p.WEB-DL.DDP5.1-CCC")
        };
        serde_json::to_value(super::ReleaseView::from_ranked(
            &ranked,
            &HashMap::new(),
            &blocklist,
            super::Barred::AnyEntry,
        ))
        .expect("the view serialises")["quality"]
            .take()
    });

    assert_eq!(
        WORDS.map(|(_tier, word)| serde_json::Value::from(word)),
        served
    );
    storage.close().await;
}

#[test]
fn only_a_pack_fallback_candidate_is_served_as_a_pack() {
    let served = |view: super::ReleaseView| {
        serde_json::to_value(view).expect("the view serialises")["pack"].take()
    };
    let candidate = || album_candidate("one", "magnet:?xt=urn:btih:one");
    let wanted = WantedFiles::one("Animals/01 - Track 1.flac".to_owned());

    assert_eq!(
        [false, false, false, true, true].map(serde_json::Value::from),
        [
            candidate(),
            super::ReleaseView {
                audio_extensions: Some(BTreeSet::from(["flac".to_owned()])),
                ..candidate()
            },
            super::ReleaseView {
                track_file: Some("02 - Pigs.flac".to_owned()),
                ..candidate()
            },
            super::ReleaseView {
                pack: true,
                ..candidate()
            },
            super::ReleaseView {
                pack: true,
                pack_files: Some(wanted),
                ..candidate()
            },
        ]
        .map(served),
        "a whole release, an album folder and a track copy are no pack; a pack is one \
         whether it is taken whole or in part",
    );
}

fn usenet_4k(title: &str) -> RankedRelease {
    RankedRelease {
        release: Release {
            title: title.to_owned(),
            download_url: Url::parse(&format!("https://indexer.invalid/{title}.nzb"))
                .expect("the fixture link parses"),
            protocol: ReleaseProtocol::Usenet,
            size_bytes: 1,
            seeders: None,
            leechers: None,
            published_at: Timestamp::UNIX_EPOCH,
            categories: BTreeSet::new(),
            source_signals: None,
            audio: None,
            imdb_id: None,
        },
        parsed: cider_parser::parse(title),
        score: MatchScore {
            total: 1040,
            components: std::collections::BTreeMap::from([
                ("availability", 20),
                ("source", 20),
                ("tier", 1000),
            ]),
        },
        tier: Some(QualityTier::WebDl2160p),
        served_by: IndexerId::new(1),
        indexers: BTreeSet::from([IndexerId::new(1)]),
        unmatched_reason: None,
    }
}

#[test]
fn a_release_link_reads_as_its_grab_sends_it() {
    let link = "http://indexer.example/get/1";
    let of = |url: &str, protocol: ReleaseProtocol| {
        super::ReleaseView {
            protocol,
            ..album_candidate("one", url)
        }
        .release_url()
        .expect("the link parses")
    };

    assert!(
        matches!(
            (
                of(link, ReleaseProtocol::Usenet),
                of(link, ReleaseProtocol::Torrent),
                of("magnet:?xt=urn:btih:one", ReleaseProtocol::Usenet),
            ),
            (
                ReleaseUrl::NzbFile { url: nzb, content: None },
                ReleaseUrl::TorrentFile { url: torrent, content: None },
                ReleaseUrl::Magnet(_),
            ) if nzb.as_str() == link && torrent.as_str() == link
        ),
        "a Usenet release's http link is its NZB; any other link reads as it parses",
    );
}

fn release_view_with_count(expected_audio_count: Option<u32>) -> super::ReleaseView {
    super::ReleaseView {
        release_id: "rid".to_owned(),
        title: "Some Artist - Some Album".to_owned(),
        download_url: "slsk://peer/Album".to_owned(),
        protocol: ReleaseProtocol::Soulseek,
        size_bytes: 100,
        seeders: None,
        leechers: None,
        quality: "flac".to_owned(),
        published_at: 0,
        categories: Vec::new(),
        served_by: "slskd".to_owned(),
        indexers: vec!["slskd".to_owned()],
        score: super::ScoreView {
            total: 0,
            components: std::collections::BTreeMap::new(),
        },
        source_signals: None,
        imdb_id: None,
        source: None,
        languages: None,
        expected_audio_count,
        soulseek_match: None,
        pack_files: None,
        track_file: None,
        nzb: None,
        audio_extensions: None,
        pack: false,
        blocklisted: false,
    }
}

#[test]
fn release_view_puts_expected_audio_count_on_the_wire() {
    // The count stays visible as informational search output (a matched
    // folder's expected audio-file count); it is no longer a grab trust input
    // — the grab gate reads the server-persisted expectation.
    let json = serde_json::to_value(release_view_with_count(Some(9))).expect("serialize");
    assert_eq!(Some(9), json["expected_audio_count"].as_u64());
    // A torrent view (None) omits the key entirely (skip_serializing_if).
    let torrent = serde_json::to_value(release_view_with_count(None)).expect("serialize");
    assert!(torrent.get("expected_audio_count").is_none());
}
