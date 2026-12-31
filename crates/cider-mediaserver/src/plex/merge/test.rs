use std::path::PathBuf;
use std::time::Duration;

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_http::retry::RetryPolicy;
use cider_http::test_util;
use serde_json::{Value, json};
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::{PlexClient, PlexConfig, PlexSections};

use super::HeldAlbum;

const TOKEN: &str = "plex-token-xyz";
const SITE: &str = "merge_test";
const MUSIC_SECTION: &str = "7";
const LISTING: &str = "/library/sections/7/all";
const TITLE: &str = "Animals";
// The album's folder as the files Plex lists hold it.
const FOLDER: &str = "/Pink Floyd/Animals/";
const CIDER_ROOT: &str = "/music";
const PLEX_LOCATION: &str = "/Music";
const TIMEOUT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn two_plex_entries_whose_tracks_are_all_the_album_s_files_are_merged_into_the_larger() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listed(&server, &["101", "102"]).await;
    holding(&server, "101", &[&plex_file("03 Sheep.flac")]).await;
    holding(
        &server,
        "102",
        &[&plex_file("01 Dogs.flac"), &plex_file("02 Pigs.flac")],
    )
    .await;
    merges(&server, 200).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    assert_eq!(
        vec![
            "GET /library/sections".to_owned(),
            format!("GET /library/sections/{MUSIC_SECTION}/all?file={FOLDER}&type=9"),
            "GET /library/metadata/101/children".to_owned(),
            "GET /library/metadata/102/children".to_owned(),
            "GET /library/metadata/101".to_owned(),
            "GET /library/metadata/102".to_owned(),
            "PUT /library/metadata/102/merge?ids=101".to_owned(),
        ],
        received(&server).await,
        "the entry with the most tracks keeps the other merged into it",
    );
}

#[tokio::test]
async fn the_entry_kept_has_a_locked_field_if_one_does_and_the_most_tracks_among_those() {
    let songs = ["01 A.flac", "02 B.flac", "03 C.flac", "04 D.flac"];
    for (locked, merge) in [
        (&[][..], "102/merge?ids=101,103"),
        (&["101"], "101/merge?ids=102,103"),
        (&["103", "101"], "101/merge?ids=103,102"),
        (&["103", "102"], "102/merge?ids=103,101"),
    ] {
        let server = plex_with_locations(&[PLEX_LOCATION]).await;
        listed(&server, &["101", "102", "103"]).await;
        // The first mock of a path answers.
        for key in locked {
            fields(&server, key, json!([{ "name": "summary", "locked": true }])).await;
        }
        let files = songs.map(plex_file);
        for (key, held) in [
            ("101", &files[..1]),
            ("102", &files[1..3]),
            ("103", &files[3..]),
        ] {
            let held: Vec<&str> = held.iter().map(String::as_str).collect();
            holding(&server, key, &held).await;
        }
        merges(&server, 200).await;

        client(&server)
            .merge_split_albums(&[held(&songs.map(cider_file))], TIMEOUT, SITE)
            .await;

        assert_eq!(
            Some(&format!("PUT /library/metadata/{merge}")),
            received(&server).await.last(),
            "{locked:?} locked",
        );
    }
}

#[tokio::test]
async fn a_plex_entry_holding_a_file_of_another_album_is_never_merged() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listed(&server, &["101", "102", "103"]).await;
    holding(
        &server,
        "101",
        &[&plex_file("01 Dogs.flac"), &plex_file("02 Pigs.flac")],
    )
    .await;
    holding(&server, "102", &[&plex_file("03 Sheep.flac")]).await;
    holding(
        &server,
        "103",
        &[
            &plex_file("03 Sheep.flac"),
            &format!("{PLEX_LOCATION}/Pink Floyd/Animals (Deluxe)/04 Bonus.flac"),
        ],
    )
    .await;
    merges(&server, 200).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    assert_eq!(
        Some(&"PUT /library/metadata/101/merge?ids=102".to_owned()),
        received(&server).await.last(),
        "the entry holding a file cider records on no track of the album stays apart",
    );
}

#[tokio::test]
async fn a_single_plex_entry_sends_no_merge() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listed(&server, &["101"]).await;
    holding(
        &server,
        "101",
        &[
            &plex_file("01 Dogs.flac"),
            &plex_file("02 Pigs.flac"),
            &plex_file("03 Sheep.flac"),
        ],
    )
    .await;
    merges(&server, 200).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    assert_eq!(
        vec![
            "GET /library/sections".to_owned(),
            format!("GET /library/sections/{MUSIC_SECTION}/all?file={FOLDER}&type=9"),
            "GET /library/metadata/101/children".to_owned(),
        ],
        received(&server).await,
        "an album Plex shows once is read and left as it is",
    );
}

#[tokio::test]
async fn plex_paths_map_to_cider_paths_through_the_section_locations() {
    let server = plex_with_locations(&["/srv/other", "/data/Music"]).await;
    listed(&server, &["101", "102", "103"]).await;
    holding(
        &server,
        "101",
        &["/data/Music/Pink Floyd/Animals/01 Dogs.flac"],
    )
    .await;
    holding(
        &server,
        "102",
        &[
            "/data/Music/Pink Floyd/Animals/02 Pigs.flac",
            "/data/Music/Pink Floyd/Animals/03 Sheep.flac",
        ],
    )
    .await;
    holding(
        &server,
        "103",
        &["/elsewhere/Pink Floyd/Animals/01 Dogs.flac"],
    )
    .await;
    merges(&server, 200).await;
    let album = HeldAlbum::new(
        TITLE.to_owned(),
        &[
            "/mnt/library/music/Pink Floyd/Animals/01 Dogs.flac",
            "/mnt/library/music/Pink Floyd/Animals/02 Pigs.flac",
            "/mnt/library/music/Pink Floyd/Animals/03 Sheep.flac",
        ],
        &[
            PathBuf::from("/mnt/library"),
            PathBuf::from("/mnt/library/music"),
        ],
    );

    client(&server)
        .merge_split_albums(&[album], TIMEOUT, SITE)
        .await;

    assert_eq!(
        Some(&"PUT /library/metadata/102/merge?ids=101".to_owned()),
        received(&server).await.last(),
        "a Plex file maps to cider's when its path under a section location is the file's \
             path under its deepest root folder; a file under no location maps to none",
    );
}

#[tokio::test]
async fn each_folder_of_an_album_is_asked_for_and_an_entry_in_two_is_looked_into_once() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    let (first, second) = (format!("{FOLDER}CD 1/"), format!("{FOLDER}CD 2/"));
    listed_for(&server, &first, &["101"]).await;
    listed_for(&server, &second, &["101", "102"]).await;
    let files = [
        "CD 1/01 Dogs.flac",
        "CD 2/01 Pigs.flac",
        "CD 2/02 Sheep.flac",
    ];
    holding(
        &server,
        "101",
        &[&plex_file(files[0]), &plex_file(files[1])],
    )
    .await;
    holding(&server, "102", &[&plex_file(files[2])]).await;
    merges(&server, 200).await;

    client(&server)
        .merge_split_albums(&[held(&files.map(cider_file))], TIMEOUT, SITE)
        .await;

    assert_eq!(
        vec![
            "GET /library/sections".to_owned(),
            format!("GET /library/sections/{MUSIC_SECTION}/all?file={first}&type=9"),
            format!("GET /library/sections/{MUSIC_SECTION}/all?file={second}&type=9"),
            "GET /library/metadata/101/children".to_owned(),
            "GET /library/metadata/102/children".to_owned(),
            "GET /library/metadata/101".to_owned(),
            "GET /library/metadata/102".to_owned(),
            "PUT /library/metadata/101/merge?ids=102".to_owned(),
        ],
        received(&server).await,
    );
}

#[tokio::test]
async fn a_folder_with_commas_is_asked_for_by_its_longest_piece_between_them() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    let folder = "Crosby, Stills, Nash & Young/4 Way Street, Vol. 1";

    client(&server)
        .merge_split_albums(
            &[held(&[format!("{CIDER_ROOT}/{folder}/01 Triad.flac")])],
            TIMEOUT,
            SITE,
        )
        .await;

    assert_eq!(
        Some(&format!(
            "GET /library/sections/{MUSIC_SECTION}/all?file= Nash & Young/4 Way Street&type=9"
        )),
        received(&server).await.last(),
        "a comma means \"or\" to Plex, so a text holding one would find other albums",
    );
}

#[tokio::test]
async fn an_album_s_entries_are_read_page_by_page_until_every_one_is_there() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listing_by(&server, |request| {
        let start = number_in(request, "X-Plex-Container-Start");
        // It gives two at a time, however many it is asked for.
        let page: Vec<Value> = entries(3).into_iter().skip(start).take(2).collect();
        container(&json!({ "size": page.len(), "totalSize": 3, "Metadata": page }))
    })
    .await;
    holding(&server, "1", &[&plex_file("01 Dogs.flac")]).await;
    holding(&server, "3", &[&plex_file("02 Pigs.flac")]).await;
    of_no_songs(&server).await;
    merges(&server, 200).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    assert_eq!(
        vec![paging("0", "100"), paging("2", "100")],
        pages_asked_for(&server).await,
    );
    assert_eq!(
        Some(&"PUT /library/metadata/1/merge?ids=3".to_owned()),
        received(&server).await.last(),
        "the first entry of the first page and the only one of the second",
    );
}

#[tokio::test]
async fn a_server_that_lists_every_entry_at_once_is_asked_once() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listing_by(&server, |_request| {
        container(&json!({ "size": 3, "Metadata": entries(3) }))
    })
    .await;
    of_no_songs(&server).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    assert_eq!(
        vec![paging("0", "100")],
        pages_asked_for(&server).await,
        "an answer that names no total holds all there is",
    );
}

#[tokio::test]
async fn a_page_without_an_entry_ends_the_reading_whatever_total_it_names() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listing_by(&server, |request| {
        let is_first = number_in(request, "X-Plex-Container-Start") == 0;
        let page = if is_first { entries(1) } else { vec![] };
        container(&json!({ "size": page.len(), "totalSize": 5, "Metadata": page }))
    })
    .await;
    of_no_songs(&server).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    assert_eq!(
        vec![paging("0", "100"), paging("1", "100")],
        pages_asked_for(&server).await,
    );
}

#[tokio::test]
async fn a_server_that_answers_the_same_page_each_time_is_asked_twice_and_its_entries_count_once() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listing_by(&server, |_request| {
        container(&json!({ "size": 2, "totalSize": 5_000, "Metadata": entries(2) }))
    })
    .await;
    holding(&server, "1", &[&plex_file("01 Dogs.flac")]).await;
    holding(&server, "2", &[&plex_file("02 Pigs.flac")]).await;
    merges(&server, 200).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    let listing = format!("GET {LISTING}?file={FOLDER}&type=9");
    assert_eq!(
        vec![
            "GET /library/sections".to_owned(),
            listing.clone(),
            listing,
            "GET /library/metadata/1/children".to_owned(),
            "GET /library/metadata/2/children".to_owned(),
            "GET /library/metadata/1".to_owned(),
            "GET /library/metadata/2".to_owned(),
            "PUT /library/metadata/1/merge?ids=2".to_owned(),
        ],
        received(&server).await,
    );
}

#[tokio::test]
async fn a_server_that_brings_new_entries_for_ever_is_asked_ten_times() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listing_by(&server, |request| {
        let key = number_in(request, "X-Plex-Container-Start").to_string();
        container(&json!({
            "size": 1, "totalSize": 1_000_000, "Metadata": [{ "ratingKey": key }]
        }))
    })
    .await;
    of_no_songs(&server).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    let ten: Vec<_> = (0..10)
        .map(|start| paging(&start.to_string(), "100"))
        .collect();
    assert_eq!(ten, pages_asked_for(&server).await);
}

#[tokio::test]
async fn a_plex_entry_whose_track_lists_no_file_is_never_merged() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    listed(&server, &["101", "102", "103", "104"]).await;
    holding(
        &server,
        "101",
        &[&plex_file("01 Dogs.flac"), &plex_file("02 Pigs.flac")],
    )
    .await;
    holding(&server, "102", &[&plex_file("03 Sheep.flac")]).await;
    listing(&server, "103", vec![json!({ "Media": [{ "Part": [{}] }] })]).await;
    listing(&server, "104", vec![json!({ "type": "track" })]).await;
    merges(&server, 200).await;

    client(&server)
        .merge_split_albums(&[animals()], TIMEOUT, SITE)
        .await;

    assert_eq!(
        Some(&"PUT /library/metadata/101/merge?ids=102".to_owned()),
        received(&server).await.last(),
        "an entry with a track that names no file cannot be shown to hold the album's files",
    );
}

#[tokio::test]
async fn a_plex_client_with_no_music_section_sends_nothing() {
    let server = plex_with_locations(&[PLEX_LOCATION]).await;
    let plex = PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(&server.uri()).expect("server uri"),
            SecretString::new(TOKEN),
            PlexSections::default(),
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        RetryPolicy::default(),
    )
    .expect("client build");

    plex.merge_split_albums(&[animals()], TIMEOUT, SITE).await;

    assert_eq!(
        Vec::<String>::new(),
        received(&server).await,
        "with no music section there is nothing to look in",
    );
}

fn animals() -> HeldAlbum {
    held(&["01 Dogs.flac", "02 Pigs.flac", "03 Sheep.flac"].map(cider_file))
}

fn held(files: &[String]) -> HeldAlbum {
    HeldAlbum::new(TITLE.to_owned(), files, &[PathBuf::from(CIDER_ROOT)])
}

fn cider_file(name: &str) -> String {
    format!("{CIDER_ROOT}/Pink Floyd/{TITLE}/{name}")
}

fn plex_file(name: &str) -> String {
    format!("{PLEX_LOCATION}/Pink Floyd/{TITLE}/{name}")
}

fn client(server: &MockServer) -> PlexClient {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(&server.uri()).expect("server uri"),
            SecretString::new(TOKEN),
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
    .expect("client build")
}

async fn plex_with_locations(locations: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    let locations: Vec<_> = locations
        .iter()
        .enumerate()
        .map(|(id, location)| json!({ "id": id, "path": location }))
        .collect();
    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": {
                "size": 2,
                "Directory": [
                    { "key": "1", "title": "Movies", "type": "movie",
                      "Location": [{ "id": 9, "path": "/Movies" }] },
                    { "key": MUSIC_SECTION, "title": "Music", "type": "artist",
                      "Location": locations }
                ]
            }
        })))
        .mount(&server)
        .await;
    server
}

async fn listed(server: &MockServer, keys: &[&str]) {
    listed_for(server, FOLDER, keys).await;
}

// The entries with a file whose path holds `text`, titled and credited as Plex likes.
async fn listed_for(server: &MockServer, text: &str, keys: &[&str]) {
    let entries: Vec<_> = keys
        .iter()
        .map(|key| {
            json!({ "ratingKey": key, "type": "album",
                    "title": "Animals EP", "parentTitle": "The Pink Floyd" })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("/library/sections/{MUSIC_SECTION}/all")))
        .and(query_param("type", "9"))
        .and(query_param("file", text))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": { "size": entries.len(), "Metadata": entries }
        })))
        .mount(server)
        .await;
}

// The entries with a file in any folder, as `answer` tells them.
async fn listing_by(
    server: &MockServer,
    answer: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
) {
    Mock::given(method("GET"))
        .and(path(LISTING))
        .respond_with(answer)
        .mount(server)
        .await;
}

fn number_in(request: &Request, header: &str) -> usize {
    let sent = request.headers.get(header).expect("a paging header");
    let sent = sent.to_str().expect("a text");
    sent.parse().expect("a number")
}

fn container(container: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "MediaContainer": container }))
}

fn entries(count: u32) -> Vec<Value> {
    (1..=count)
        .map(|key| json!({ "ratingKey": key.to_string() }))
        .collect()
}

// Of every entry no mock mounted before this one answers for.
async fn of_no_songs(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path_regex("^/library/metadata/[0-9]+/children$"))
        .respond_with(container(&json!({ "size": 0 })))
        .mount(server)
        .await;
}

// Where a page starts and how many entries it may hold, as the headers say it.
fn paging(start: &str, size: &str) -> [Option<String>; 2] {
    [Some(start.to_owned()), Some(size.to_owned())]
}

async fn pages_asked_for(server: &MockServer) -> Vec<[Option<String>; 2]> {
    let requests = server.received_requests().await;
    requests
        .expect("request recording is on")
        .iter()
        .filter(|request| request.url.path() == LISTING)
        .map(|request| {
            ["X-Plex-Container-Start", "X-Plex-Container-Size"].map(|name| {
                let sent = request.headers.get(name)?;
                sent.to_str().ok().map(ToOwned::to_owned)
            })
        })
        .collect()
}

async fn holding(server: &MockServer, key: &str, files: &[&str]) {
    let tracks: Vec<_> = files
        .iter()
        .map(|file| json!({ "type": "track", "Media": [{ "Part": [{ "file": file }] }] }))
        .collect();
    listing(server, key, tracks).await;
}

async fn listing(server: &MockServer, key: &str, tracks: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{key}/children")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": { "size": tracks.len(), "Metadata": tracks }
        })))
        .mount(server)
        .await;
    fields(server, key, json!([{ "name": "genre", "locked": false }])).await;
}

async fn fields(server: &MockServer, key: &str, fields: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{key}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": { "size": 1, "Metadata": [{ "ratingKey": key, "Field": fields }] }
        })))
        .mount(server)
        .await;
}

async fn merges(server: &MockServer, status: u16) {
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(status))
        .mount(server)
        .await;
}

// Each request as `METHOD path?query`, its query pairs sorted, the token left out.
async fn received(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .map(|request| {
            let mut pairs: Vec<String> = request
                .url
                .query_pairs()
                .filter(|(name, value)| {
                    assert!(name != "X-Plex-Token" || value == TOKEN, "the token rides");
                    name != "X-Plex-Token"
                })
                .map(|(name, value)| format!("{name}={value}"))
                .collect();
            pairs.sort();
            let query = if pairs.is_empty() {
                String::new()
            } else {
                format!("?{}", pairs.join("&"))
            };
            format!("{} {}{query}", request.method, request.url.path())
        })
        .collect()
}
