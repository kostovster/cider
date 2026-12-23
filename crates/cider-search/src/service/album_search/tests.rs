use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

use cider_core::{
    MediaType, QualityProfile, QualityTier, ReleaseProtocol, ReleaseType, SourceSignals,
    TitledAlbum, TrackerKind,
};
use cider_indexers::IndexerCategory;
use cider_storage::Storage;
use cider_storage::test_util::{self, TestStorage, storage};
use jiff::Timestamp;
use jiff::fmt::rfc2822;
use jiff::tz::TimeZone;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::album_match::ExpectedAlbum;
use crate::fixtures::{
    credited, dialling_cache, mount_torrent_file, nzb_naming, pack_torrent_bytes, profile,
    seed_album_two_tracks, seed_soulseek_indexer_with, settled_slskd_mock, verified_at,
};
use crate::orchestrator::SearchTarget;
use crate::service::{ReleaseView, ScoreView, SearchService};

use super::{AlbumRequest, CandidatesFor, JudgedReleases, merge_folders};

const ANIMALS_QUERY: &str = "Pink Floyd Animals";
const PINK_FLOYD_QUERY: &str = "Pink Floyd";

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

// The loop grabs the first candidate, so a torrent-only result keeps the
// order the verify pass gave it: a verified copy stays ahead of a judged
// one scoring higher until a free folder joins the list.
#[test]
fn the_album_candidates_are_reordered_only_once_a_free_folder_joins_them() {
    let verified = view("verified", "magnet:?xt=urn:btih:verified", 900, None);
    let judged = view("judged", "magnet:?xt=urn:btih:judged", 1000, None);
    let folder = ReleaseView {
        protocol: ReleaseProtocol::Soulseek,
        ..view(
            "folder",
            "slsk://peer/Music%5CAlbum",
            950,
            Some(SourceSignals {
                free_slot: true,
                avg_speed_bps: 1,
                queue_len: 0,
            }),
        )
    };
    let mut alone = vec![verified.clone(), judged.clone()];
    let mut merged = vec![verified, judged];

    merge_folders(&mut alone, Vec::new(), &HashSet::new());
    merge_folders(&mut merged, vec![folder], &HashSet::new());

    assert_eq!(
        (
            vec!["verified", "judged"],
            vec!["judged", "folder", "verified"]
        ),
        (ids(&alone), ids(&merged)),
        "no free folder leaves the torrents' order; a free folder orders the whole list",
    );
}

#[test]
fn a_soulseek_flac_folder_outranks_a_usenet_mp3_post_and_a_usenet_flac_post_outranks_it() {
    let ranked =
        |id: &str, url: &str, protocol, quality: &str, tier: i32, total: i32| ReleaseView {
            protocol,
            quality: quality.to_owned(),
            score: ScoreView {
                total,
                components: BTreeMap::from([("tier".to_owned(), tier)]),
            },
            ..view(id, url, total, None)
        };
    let usenet_mp3 = ranked(
        "usenet-mp3",
        "https://indexer.invalid/1.nzb",
        ReleaseProtocol::Usenet,
        "Mp3_320",
        990,
        1010,
    );
    let usenet_flac = ranked(
        "usenet-flac",
        "https://indexer.invalid/2.nzb",
        ReleaseProtocol::Usenet,
        "Flac",
        1000,
        1020,
    );
    let folder = ReleaseView {
        source_signals: Some(SourceSignals {
            free_slot: true,
            avg_speed_bps: 1,
            queue_len: 0,
        }),
        ..ranked(
            "folder-flac",
            "slsk://peer/Music%5CAlbum",
            ReleaseProtocol::Soulseek,
            "Flac",
            1000,
            1000,
        )
    };
    let mut kept = vec![usenet_mp3, usenet_flac];

    merge_folders(&mut kept, vec![folder], &HashSet::new());

    assert_eq!(
        vec!["usenet-flac", "folder-flac", "usenet-mp3"],
        ids(&kept),
        "the better audio tier always wins; within it the higher total, so Usenet's \
         availability leads the folder",
    );
}

fn view(id: &str, url: &str, total: i32, signals: Option<SourceSignals>) -> ReleaseView {
    ReleaseView {
        release_id: id.to_owned(),
        title: format!("Artist - Album {id}"),
        download_url: url.to_owned(),
        protocol: ReleaseProtocol::Torrent,
        size_bytes: 100,
        seeders: None,
        leechers: None,
        quality: "flac".to_owned(),
        published_at: 0,
        categories: vec![3040],
        served_by: "primary".to_owned(),
        indexers: vec!["primary".to_owned()],
        score: ScoreView {
            total,
            components: BTreeMap::new(),
        },
        source_signals: signals,
        imdb_id: None,
        source: None,
        languages: None,
        expected_audio_count: None,
        soulseek_match: None,
        pack_files: None,
        track_file: None,
        nzb: None,
        audio_extensions: None,
        pack: false,
        blocklisted: false,
    }
}

fn ids(views: &[ReleaseView]) -> Vec<&str> {
    views.iter().map(|view| view.release_id.as_str()).collect()
}
