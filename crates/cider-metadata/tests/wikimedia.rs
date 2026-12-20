// `Ok` with every field `None` is a completed lookup that found nothing; `Err` is a failure the caller retries.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::base_url::BaseUrl;
use cider_http::test_util;
use url::Url;
use wiremock::matchers::{header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_metadata::MetadataError;
use cider_metadata::wikimedia::{WikimediaClient, WikimediaConfig};

const QID: &str = "Q11649";
// Carries a space so the FilePath construction must percent-encode it (`%20`).
const P18_FILENAME: &str = "Radiohead logo.png";
const ENWIKI_TITLE: &str = "Radiohead";
// A User-Agent carrying a contact, per the Wikimedia UA policy.
const UA: &str = "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";

// Commons is left as the real default — the client never issues an HTTP request there, it only constructs the FilePath URL against that host.
fn config_for(server: &MockServer) -> WikimediaConfig {
    let base = BaseUrl::parse(&format!("{}/", server.uri())).expect("base url");
    WikimediaConfig::new(UA.to_owned())
        .expect("config")
        .with_wikidata_base_url(base.clone())
        .with_wikipedia_base_url(base)
}

fn client_for(server: &MockServer) -> WikimediaClient {
    WikimediaClient::create_with_retry(config_for(server), test_util::fast_retry(3))
        .expect("client builds")
}

fn wikidata_body(p18: Option<&str>, enwiki_title: Option<&str>) -> serde_json::Value {
    let mut claims = serde_json::Map::new();
    if let Some(filename) = p18 {
        claims.insert(
            "P18".to_owned(),
            serde_json::json!([{
                "mainsnak": {
                    "snaktype": "value",
                    "property": "P18",
                    "datavalue": { "value": filename, "type": "string" }
                }
            }]),
        );
    }
    let mut sitelinks = serde_json::Map::new();
    if let Some(title) = enwiki_title {
        sitelinks.insert(
            "enwiki".to_owned(),
            serde_json::json!({ "site": "enwiki", "title": title, "badges": [] }),
        );
    }
    serde_json::json!({
        "entities": {
            QID: {
                "type": "item",
                "id": QID,
                "claims": serde_json::Value::Object(claims),
                "sitelinks": serde_json::Value::Object(sitelinks),
            }
        }
    })
}

fn summary_body(summary_type: &str, extract: &str) -> serde_json::Value {
    serde_json::json!({
        "type": summary_type,
        "title": ENWIKI_TITLE,
        "extract": extract,
    })
}

async fn mount_wikidata(server: &MockServer, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/w/api.php"))
        .and(query_param("action", "wbgetentities"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn mount_summary(server: &MockServer, title_segment: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(format!("/api/rest_v1/page/summary/{title_segment}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[test]
fn empty_user_agent_is_rejected() {
    let err = WikimediaConfig::new("   ".to_owned()).expect_err("blank UA rejected");
    assert!(
        matches!(err, MetadataError::AuthFailed { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn configured_user_agent_carries_contact_on_the_wire() {
    let server = MockServer::start().await;
    // The Wikidata request must carry the configured contact UA, not the default
    // `cider/<version>` the builder stamps (Wikimedia UA policy).
    Mock::given(method("GET"))
        .and(path("/w/api.php"))
        .and(header("user-agent", UA))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(wikidata_body(Some(P18_FILENAME), Some(ENWIKI_TITLE))),
        )
        .expect(1)
        .mount(&server)
        .await;
    mount_summary(
        &server,
        ENWIKI_TITLE,
        summary_body("standard", "An English rock band."),
    )
    .await;

    let client = client_for(&server);
    client.fetch_artist(QID).await.expect("fetch");
    // The `.expect(1)` header matcher asserts the UA; the server verifies on drop.
}

#[tokio::test]
async fn constructs_commons_filepath_url_with_encoded_filename() {
    let server = MockServer::start().await;
    mount_wikidata(
        &server,
        wikidata_body(Some(P18_FILENAME), Some(ENWIKI_TITLE)),
    )
    .await;
    mount_summary(&server, ENWIKI_TITLE, summary_body("standard", "Bio.")).await;

    let client = client_for(&server);
    let enrichment = client.fetch_artist(QID).await.expect("fetch");

    let raw = enrichment.image_url.expect("image_url present");
    let url = Url::parse(&raw).expect("image_url is a valid URL");
    assert_eq!(
        Some("commons.wikimedia.org"),
        url.host_str(),
        "the image is served from Commons"
    );
    assert_eq!(
        "/wiki/Special:FilePath/Radiohead%20logo.png",
        url.path(),
        "the P18 filename is percent-encoded into the FilePath path (space -> %20)",
    );
    let width = url
        .query_pairs()
        .find(|(key, _)| key == "width")
        .and_then(|(_, value)| value.parse::<u32>().ok());
    assert!(
        matches!(width, Some(w) if w > 0),
        "a positive browser-thumbnail width is requested, got {:?}",
        url.query(),
    );
}

#[tokio::test]
async fn constructs_bio_source_url_from_the_enwiki_title() {
    let server = MockServer::start().await;
    mount_wikidata(
        &server,
        wikidata_body(Some(P18_FILENAME), Some(ENWIKI_TITLE)),
    )
    .await;
    mount_summary(&server, ENWIKI_TITLE, summary_body("standard", "Bio.")).await;

    let client = client_for(&server);
    let enrichment = client.fetch_artist(QID).await.expect("fetch");

    assert_eq!(
        Some("https://en.wikipedia.org/wiki/Radiohead".to_owned()),
        enrichment.bio_source_url,
        "the attribution URL is constructed by us from the title, never taken from the response",
    );
}

#[tokio::test]
async fn bio_is_the_wikipedia_summary_extract() {
    let server = MockServer::start().await;
    mount_wikidata(
        &server,
        wikidata_body(Some(P18_FILENAME), Some(ENWIKI_TITLE)),
    )
    .await;
    mount_summary(
        &server,
        ENWIKI_TITLE,
        summary_body(
            "standard",
            "Radiohead are an English rock band from Abingdon.",
        ),
    )
    .await;

    let client = client_for(&server);
    let enrichment = client.fetch_artist(QID).await.expect("fetch");

    assert_eq!(
        Some("Radiohead are an English rock band from Abingdon.".to_owned()),
        enrichment.bio,
    );
}

#[tokio::test]
async fn acdc_title_slash_is_encoded_as_one_path_segment() {
    // The enwiki title "AC/DC" must be percent-encoded as a SINGLE path segment
    // — the inner slash becomes %2F rather than a path separator — both in the
    // Wikipedia summary request and in the constructed attribution URL.
    let server = MockServer::start().await;
    mount_wikidata(&server, wikidata_body(Some("ACDC logo.svg"), Some("AC/DC"))).await;
    // The summary responder is mounted ONLY at the encoded path; the client
    // reaching it (and returning the bio) proves the slash was encoded.
    mount_summary(
        &server,
        "AC%2FDC",
        summary_body("standard", "Australian rock band."),
    )
    .await;

    let client = client_for(&server);
    let enrichment = client.fetch_artist(QID).await.expect("fetch");

    assert_eq!(
        Some("https://en.wikipedia.org/wiki/AC%2FDC".to_owned()),
        enrichment.bio_source_url,
        "the inner slash is encoded (%2F), not left as a path separator",
    );
    assert_eq!(
        Some("Australian rock band.".to_owned()),
        enrichment.bio,
        "the summary was fetched at the encoded single-segment path",
    );
}

#[tokio::test]
async fn a_title_and_a_file_name_are_joined_as_written() {
    let server = MockServer::start().await;
    mount_wikidata(
        &server,
        wikidata_body(Some("Guns N' Roses (2012).jpg"), Some("Guns N' Roses")),
    )
    .await;
    mount_summary(
        &server,
        "Guns%20N'%20Roses",
        summary_body("standard", "American hard rock band."),
    )
    .await;

    let enrichment = client_for(&server).fetch_artist(QID).await.expect("fetch");

    assert_eq!(
        Some("American hard rock band.".to_owned()),
        enrichment.bio,
        "the summary is fetched at the title's path with its quote as written"
    );
    let image = enrichment.image_url.expect("image_url present");
    assert_eq!(
        "/wiki/Special:FilePath/Guns%20N'%20Roses%20(2012).jpg",
        Url::parse(&image).expect("image_url is a valid URL").path(),
        "the quote and parentheses stay as written, the spaces are encoded"
    );
}

#[tokio::test]
async fn the_bio_source_url_keeps_every_reserved_character_encoded() {
    let server = MockServer::start().await;
    mount_wikidata(&server, wikidata_body(None, Some("Guns N' Roses"))).await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/rest_v1/page/summary/Guns"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(summary_body("standard", "American hard rock band.")),
        )
        .mount(&server)
        .await;

    let enrichment = client_for(&server).fetch_artist(QID).await.expect("fetch");

    assert_eq!(
        Some("https://en.wikipedia.org/wiki/Guns%20N%27%20Roses".to_owned()),
        enrichment.bio_source_url,
        "the stored attribution link keeps the quote percent-encoded"
    );
}

#[tokio::test]
async fn disambiguation_summary_is_skipped_as_a_bio_absence() {
    // A disambiguation page is treated as "no bio" — absence, not an error — and
    // must not clobber a present image.
    let server = MockServer::start().await;
    mount_wikidata(
        &server,
        wikidata_body(Some(P18_FILENAME), Some(ENWIKI_TITLE)),
    )
    .await;
    mount_summary(
        &server,
        ENWIKI_TITLE,
        summary_body("disambiguation", "Radiohead may refer to:"),
    )
    .await;

    let client = client_for(&server);
    let enrichment = client
        .fetch_artist(QID)
        .await
        .expect("fetch is Ok, not Err");

    assert_eq!(
        None, enrichment.bio,
        "a disambiguation summary yields no bio"
    );
    assert!(
        enrichment.image_url.is_some(),
        "the image is still present — disambiguation only suppresses the bio",
    );
}

#[tokio::test]
async fn no_image_and_no_sitelink_is_absence_not_error() {
    // An entity with neither a P18 image nor an enwiki sitelink is the ABSENCE
    // outcome: Ok with every field None, so the caller stamps metadata_checked_at
    // and never retries.
    let server = MockServer::start().await;
    mount_wikidata(&server, wikidata_body(None, None)).await;

    let client = client_for(&server);
    let enrichment = client
        .fetch_artist(QID)
        .await
        .expect("absence is Ok, not Err");

    assert_eq!(None, enrichment.image_url);
    assert_eq!(None, enrichment.bio);
    assert_eq!(None, enrichment.bio_source_url);
}

#[tokio::test]
async fn image_without_sitelink_yields_image_but_no_bio() {
    // P18 present, no enwiki sitelink: the image is populated, but with no title
    // there is neither a bio nor an attribution URL. Still Ok (checked).
    let server = MockServer::start().await;
    mount_wikidata(&server, wikidata_body(Some(P18_FILENAME), None)).await;

    let client = client_for(&server);
    let enrichment = client.fetch_artist(QID).await.expect("fetch");

    assert!(enrichment.image_url.is_some(), "the image is present");
    assert_eq!(None, enrichment.bio, "no sitelink title -> no bio");
    assert_eq!(
        None, enrichment.bio_source_url,
        "no sitelink title -> no attribution URL"
    );
}

#[tokio::test]
async fn overlong_bio_is_clamped_to_the_overview_bound() {
    // The summary extract is clamped via the crate's clamp_overview
    // (MAX_OVERVIEW_LEN = 8192 chars) so a pathological body cannot flood the
    // stored bio column.
    const MAX_OVERVIEW_LEN: usize = 8192;
    let server = MockServer::start().await;
    mount_wikidata(
        &server,
        wikidata_body(Some(P18_FILENAME), Some(ENWIKI_TITLE)),
    )
    .await;
    let overlong = "a".repeat(MAX_OVERVIEW_LEN + 500);
    mount_summary(&server, ENWIKI_TITLE, summary_body("standard", &overlong)).await;

    let client = client_for(&server);
    let enrichment = client.fetch_artist(QID).await.expect("fetch");

    let bio = enrichment.bio.expect("bio present");
    assert!(
        bio.chars().count() <= MAX_OVERVIEW_LEN,
        "bio must be clamped to the overview bound, got {} chars",
        bio.chars().count(),
    );
}

#[tokio::test]
async fn wikidata_transport_failure_is_err_not_absence() {
    // A persistent 5xx on the Wikidata lookup is a TRANSPORT ERROR (Err), not
    // absence — the caller must leave the columns NULL and retry a later cycle.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/w/api.php"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let client = client_for(&server);
    let err = client
        .fetch_artist(QID)
        .await
        .expect_err("a transport failure must be Err");
    assert!(
        matches!(
            err,
            MetadataError::Unreachable { .. } | MetadataError::RateLimited
        ),
        "got {err:?}",
    );
}

#[tokio::test]
async fn wikipedia_summary_transport_failure_is_err() {
    // Wikidata succeeds but the Wikipedia summary fetch fails with a persistent
    // 5xx: the whole enrichment is a transport error (Err), so nothing is
    // stamped and the artist is retried — never a half-persisted record.
    let server = MockServer::start().await;
    mount_wikidata(
        &server,
        wikidata_body(Some(P18_FILENAME), Some(ENWIKI_TITLE)),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/rest_v1/page/summary/{ENWIKI_TITLE}")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let client = client_for(&server);
    let err = client
        .fetch_artist(QID)
        .await
        .expect_err("a summary transport failure must be Err");
    assert!(
        matches!(
            err,
            MetadataError::Unreachable { .. } | MetadataError::RateLimited
        ),
        "got {err:?}",
    );
}
