#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::base_url::BaseUrl;
use cider_core::MbId;
use cider_http::test_util;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_metadata::MusicMetadataProviderCore;
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};

const ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const UA: &str = "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("fixture mbid")
}

fn provider_for(server: &MockServer) -> MusicBrainzProvider {
    let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("base url");
    let config = MusicBrainzConfig::new(UA.to_owned())
        .expect("config")
        .with_base_url(base);
    MusicBrainzProvider::create_with_retry(config, test_util::fast_retry(3))
        .expect("provider builds")
}

fn artist_lookup_body(relations: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": ARTIST_MBID,
        "name": "Radiohead",
        "sort-name": "Radiohead",
        "country": "GB",
        "type": "Group",
        "genres": [ { "name": "alternative rock", "count": 12 } ],
        "relations": relations,
    })
}

#[tokio::test]
async fn extracts_the_wikidata_qid_from_relations() {
    let server = MockServer::start().await;
    let relations = serde_json::json!([
        {
            "type": "streaming",
            "url": { "resource": "https://open.spotify.com/artist/abc" }
        },
        {
            "type": "wikidata",
            "url": { "resource": "https://www.wikidata.org/wiki/Q11649" }
        }
    ]);
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(artist_lookup_body(&relations)))
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let artist = provider
        .get_artist_by_mbid(&mbid(ARTIST_MBID))
        .await
        .expect("lookup");

    assert_eq!(
        Some("Q11649".to_owned()),
        artist.wikidata_qid,
        "the bare QID is parsed from the wikidata relation's resource URL",
    );
}

#[tokio::test]
async fn absent_wikidata_relation_yields_no_qid() {
    // No wikidata relation among the url-rels -> QID is None, NOT an error.
    let server = MockServer::start().await;
    let relations = serde_json::json!([
        {
            "type": "official homepage",
            "url": { "resource": "https://www.radiohead.com" }
        }
    ]);
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(artist_lookup_body(&relations)))
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let artist = provider
        .get_artist_by_mbid(&mbid(ARTIST_MBID))
        .await
        .expect("lookup succeeds even with no wikidata relation");

    assert_eq!(
        None, artist.wikidata_qid,
        "an absent wikidata relation is None, not a failure"
    );
}
