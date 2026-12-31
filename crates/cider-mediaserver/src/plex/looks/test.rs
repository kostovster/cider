use std::path::PathBuf;

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_http::test_util;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::{HeldAlbum, PlexClient, PlexConfig, PlexSections};

use super::{AlbumEntry, KnownCover, MusicSection, TagField, Tags};

const TOKEN: &str = "plex-token-xyz";

fn client(server: &MockServer) -> PlexClient {
    client_at(&server.uri())
}

fn client_at(url: &str) -> PlexClient {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(url).expect("server uri"),
            SecretString::new(TOKEN),
            PlexSections {
                movies: None,
                series: None,
                music: Some("7".to_owned()),
            },
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(1),
    )
    .expect("client build")
}

async fn answers(server: &MockServer, asked: &str, rows: &str, body: Value) {
    let mut container = serde_json::Map::new();
    container.insert(rows.to_owned(), body);
    Mock::given(method("GET"))
        .and(path(asked))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "MediaContainer": container })),
        )
        .mount(server)
        .await;
}

async fn accepts(server: &MockServer, verb: &str) {
    Mock::given(method(verb))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

fn section() -> MusicSection {
    MusicSection {
        id: "7".to_owned(),
        locations: vec![PathBuf::from("/Music")],
    }
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn entry(genre: &[&str], style: &[&str]) -> AlbumEntry {
    AlbumEntry {
        key: "101".to_owned(),
        genre: Tags {
            names: names(genre),
            locked: false,
        },
        style: Tags {
            names: names(style),
            locked: false,
        },
        cover: None,
        cover_locked: false,
    }
}

// The query of the one request `server` got, its token left out, in the order sent.
async fn only_request(server: &MockServer) -> (String, Vec<(String, String)>) {
    let requests = server.received_requests().await.expect("recording is on");
    assert_eq!(1, requests.len());
    let request = &requests[0];
    let query = request
        .url
        .query_pairs()
        .filter(|(name, _)| name != "X-Plex-Token")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let line = format!("{} {}", request.method, request.url.path());
    (line, query)
}

fn known(picture: &str, identity: &str) -> KnownCover {
    KnownCover {
        picture: picture.to_owned(),
        identity: identity.to_owned(),
    }
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

// A Plex whose one album is of one song, `01.flac`, and shown as `row`.
async fn showing(row: Value) -> MockServer {
    let server = MockServer::start().await;
    answers(
        &server,
        "/library/sections",
        "Directory",
        json!([{ "key": "7", "type": "artist", "Location": [{ "path": "/Music" }] }]),
    )
    .await;
    answers(
        &server,
        "/library/sections/7/all",
        "Metadata",
        json!([{ "ratingKey": "101", "title": "Animals EP" }]),
    )
    .await;
    answers(
        &server,
        "/library/metadata/101/children",
        "Metadata",
        json!([{ "Media": [{ "Part": [{ "file": "/Music/Animals/01.flac" }] }] }]),
    )
    .await;
    answers(&server, "/library/metadata/101", "Metadata", json!([row])).await;
    server
}

fn album(file: &str) -> HeldAlbum {
    HeldAlbum::new(
        "Animals".to_owned(),
        &[format!("/music/Animals/{file}")],
        &[PathBuf::from("/music")],
    )
}

#[tokio::test]
async fn an_album_s_entry_says_what_it_shows_and_what_is_locked() {
    let server = showing(json!({
        "ratingKey": "101",
        "thumb": "/library/metadata/101/thumb/17",
        "Genre": [{ "id": 1, "tag": "Rock" }, { "id": 2, "tag": "Pop/Rock" }],
        "Field": [{ "locked": true, "name": "thumb" }, { "locked": true, "name": "genre" }],
    }))
    .await;
    let plex = client(&server);

    let read = plex.music_section().await.expect("the section reads");
    let shown = plex
        .album_entry(&section(), &album("01.flac"))
        .await
        .expect("the entry reads");
    let of_other_files = plex
        .album_entry(&section(), &album("02.flac"))
        .await
        .expect("the search reads");

    assert_eq!(Some(section()), read);
    assert_eq!(
        Some(AlbumEntry {
            genre: Tags {
                names: names(&["Rock", "Pop/Rock"]),
                locked: true,
            },
            cover: Some("/library/metadata/101/thumb/17".to_owned()),
            cover_locked: true,
            ..entry(&[], &[])
        }),
        shown,
    );
    assert_eq!(
        None, of_other_files,
        "an entry of other files is not the album's"
    );
}

#[tokio::test]
async fn an_entry_that_shows_its_artist_s_picture_has_no_cover_of_its_own() {
    const ITS_OWN: &str = "/library/metadata/101/thumb/17";
    const THE_ARTIST_S: &str = "/library/metadata/90/thumb/5";
    for (row, cover) in [
        (
            json!({ "thumb": THE_ARTIST_S, "parentThumb": THE_ARTIST_S }),
            None,
        ),
        (
            json!({ "thumb": ITS_OWN, "parentThumb": THE_ARTIST_S }),
            Some(ITS_OWN),
        ),
        (json!({ "thumb": ITS_OWN }), Some(ITS_OWN)),
        (json!({ "parentThumb": THE_ARTIST_S }), None),
    ] {
        let server = showing(row.clone()).await;

        let shown = client(&server)
            .album_entry(&section(), &album("01.flac"))
            .await
            .expect("the entry reads");

        assert_eq!(
            Some(AlbumEntry {
                cover: cover.map(ToOwned::to_owned),
                ..entry(&[], &[])
            }),
            shown,
            "{row}",
        );
    }
}

#[tokio::test]
async fn new_names_take_the_place_of_the_old_ones_and_are_locked() {
    let server = MockServer::start().await;
    accepts(&server, "PUT").await;

    client(&server)
        .write_tags(
            &section(),
            &entry(&["Rock", "Folk, World, & Country", "trip hop"], &[]),
            &TagField::ALL,
            &names(&["Trip Hop", "Drum & Bass"]),
        )
        .await
        .expect("the write is taken");

    let (line, query) = only_request(&server).await;
    assert_eq!("PUT /library/sections/7/all", line);
    assert_eq!(
        pairs(&[
            ("type", "9"),
            ("id", "101"),
            ("genre[0].tag.tag", "Trip Hop"),
            ("genre[1].tag.tag", "Drum & Bass"),
            ("genre[].tag.tag-", "Rock,Folk%2C World%2C & Country"),
            ("genre.locked", "1"),
            ("style[0].tag.tag", "Trip Hop"),
            ("style[1].tag.tag", "Drum & Bass"),
            ("style.locked", "1"),
        ]),
        query,
        "a name that stays in another case is not taken out, one with commas is one name",
    );
}

#[tokio::test]
async fn a_picture_is_asked_of_plex_itself_in_its_own_size_or_small() {
    const ADDRESS: &str = "https://covers.example/a b.jpg?x=1&y=2";
    let (whole, small) = (MockServer::start().await, MockServer::start().await);
    for server in [&whole, &small] {
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"picture".as_slice()))
            .mount(server)
            .await;
    }

    let pictures = [
        client(&whole).picture(ADDRESS).await,
        client(&small).small_picture(ADDRESS).await,
    ];

    for picture in pictures {
        assert_eq!(b"picture".as_slice(), picture.expect("the picture reads"));
    }
    let (line, query) = only_request(&whole).await;
    assert_eq!("GET /photo/:/transcode", line);
    assert_eq!(
        pairs(&[
            ("url", ADDRESS),
            ("width", "2000"),
            ("height", "2000"),
            ("minSize", "1"),
            ("upscale", "0"),
        ]),
        query,
    );
    let (line, query) = only_request(&small).await;
    assert_eq!("GET /photo/:/transcode", line);
    assert_eq!(
        pairs(&[
            ("url", ADDRESS),
            ("width", "32"),
            ("height", "32"),
            ("minSize", "0"),
            ("upscale", "1"),
            ("format", "ppm"),
        ]),
        query,
    );
}

#[tokio::test]
async fn the_other_covers_leave_out_the_one_shown() {
    let server = MockServer::start().await;
    answers(
        &server,
        "/library/metadata/101/posters",
        "Metadata",
        json!([
            { "key": "/library/metadata/101/file?url=0", "ratingKey": "upload://posters/0",
              "selected": true },
            { "key": "https://covers.example/1.jpg", "ratingKey": "https://covers.example/1.jpg",
              "provider": "discogs", "selected": false },
            { "ratingKey": "https://covers.example/2.jpg" },
            { "key": "https://covers.example/3.jpg" },
            { "key": "/library/metadata/101/file?url=4", "ratingKey": "metadata://posters/4" },
        ]),
    )
    .await;

    let covers = client(&server)
        .other_covers(&entry(&[], &[]))
        .await
        .expect("the covers read");

    assert_eq!(
        vec![
            known(
                "https://covers.example/1.jpg",
                "https://covers.example/1.jpg"
            ),
            known("/library/metadata/101/file?url=4", "metadata://posters/4"),
        ],
        covers,
    );
}

#[test]
fn a_cover_s_origin_names_its_host_or_its_kind_and_nothing_secret() {
    assert_eq!(
        [
            "https://covers.example/<redacted>",
            "metadata://posters/<redacted>",
        ],
        [
            known("a", "https://covers.example/1.jpg?key=secret").origin(),
            known("b", "metadata://posters/4").origin(),
        ],
    );
}

#[tokio::test]
async fn a_cover_is_chosen_by_its_identity_or_fetched_from_its_address() {
    let (chosen, fetched) = (MockServer::start().await, MockServer::start().await);
    accepts(&chosen, "PUT").await;
    accepts(&fetched, "POST").await;

    client(&chosen)
        .choose_cover(
            &entry(&[], &[]),
            &known("/library/metadata/101/file?url=1", "metadata://posters/1"),
        )
        .await
        .expect("the choice is taken");
    client(&fetched)
        .fetch_cover(&entry(&[], &[]), "https://covers.example/1.jpg?a=1&b=2")
        .await
        .expect("the address is taken");

    let (line, query) = only_request(&chosen).await;
    assert_eq!("PUT /library/metadata/101/poster", line);
    assert_eq!(pairs(&[("url", "metadata://posters/1")]), query);
    let (line, query) = only_request(&fetched).await;
    assert_eq!("POST /library/metadata/101/posters", line);
    assert_eq!(
        pairs(&[("url", "https://covers.example/1.jpg?a=1&b=2")]),
        query
    );
}

#[tokio::test]
async fn an_answer_about_the_server_holds_for_every_request() {
    let mut told = Vec::new();
    for status in [401, 302, 404, 400, 500] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let failed = client(&server)
            .other_covers(&entry(&[], &[]))
            .await
            .expect_err("the request fails");
        told.push((status, failed.holds_for_every_request()));
    }
    // Nothing listens there.
    let unanswered = client_at("http://127.0.0.1:1")
        .other_covers(&entry(&[], &[]))
        .await
        .expect_err("no server answers");

    assert_eq!(
        vec![
            (401, true),
            (302, true),
            (404, false),
            (400, false),
            (500, false),
        ],
        told,
    );
    assert!(unanswered.holds_for_every_request());
}
