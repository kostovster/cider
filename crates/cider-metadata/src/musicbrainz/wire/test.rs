use cider_core::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, CreditedArtist, ReleaseType,
};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::musicbrainz::INC_RELEASE_GROUP_LOOKUP;
use crate::musicbrainz::test::{
    ARTIST_MBID, RELEASE_MBID, RELEASE_MBID_B, RG_MBID, RG_MBID_B, mbid, provider_fast_refill,
    provider_for,
};
use crate::{MetadataError, MusicMetadataProviderCore, ReleaseGroupLookup};

const ANASSA_RG_MBID: &str = "bdcdf1bc-b979-4489-8aa2-e01200ba358d";
const BILLA_QAUSE_MBID: &str = "a6c6350d-8502-4488-acd2-7695710e783b";
const DRIPS_ZACHEER_MBID: &str = "c451b649-9889-417b-a40b-4e1a107b78ff";
const MODERATOR_MBID: &str = "ca021a3e-be81-499b-b225-3c77cf944aea";
const MONONOME_MBID: &str = "02a2123f-b901-4bed-9b33-ee114ed79018";
const AMAZING_RG_MBID: &str = "53ba962d-e7f2-458a-a7fe-af3d9ae510ed";
const VOLTAGE_MBID: &str = "cabad801-2306-46e0-a01d-dc1fd030f1d9";
const SHY_FX_MBID: &str = "ee459bd7-9768-4cc2-9452-a09700c4aeaa";

fn artist_search_body() -> serde_json::Value {
    serde_json::json!({
        "created": "2024-01-01T00:00:00.000Z",
        "count": 2,
        "offset": 0,
        "artists": [
            {
                "id": ARTIST_MBID,
                "name": "Radiohead",
                "sort-name": "Radiohead",
                "disambiguation": "UK rock band",
                "country": "GB",
                "score": 100
            },
            {
                "id": "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d",
                "name": "Sparse Artist",
                "score": 50
            }
        ]
    })
}

fn artist_lookup_body() -> serde_json::Value {
    serde_json::json!({
        "id": ARTIST_MBID,
        "name": "Radiohead",
        "sort-name": "Radiohead",
        "disambiguation": "UK rock band",
        "country": "GB",
        "type": "Group",
        "genres": [
            { "name": "alternative rock", "count": 12 },
            { "name": "art rock", "count": 7 }
        ]
    })
}

#[tokio::test]
async fn search_artist_maps_candidates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/artist"))
        .and(query_param("fmt", "json"))
        .and(query_param("query", "radiohead"))
        .respond_with(ResponseTemplate::new(200).set_body_json(artist_search_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let results = provider.search_artist("radiohead").await.expect("search");
    assert_eq!(2, results.len());
    assert_eq!(ARTIST_MBID, results[0].mb_id.as_str());
    assert_eq!("Radiohead", results[0].name);
    assert_eq!(Some("GB".to_owned()), results[0].country);
    // The sparse row deserialises with only the mandatory fields present.
    assert_eq!("Sparse Artist", results[1].name);
    assert_eq!(None, results[1].country);
    assert_eq!(None, results[1].sort_name);
}

#[tokio::test]
async fn get_artist_by_mbid_maps_full_record() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
        .and(query_param("fmt", "json"))
        .and(query_param("inc", "genres+url-rels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(artist_lookup_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let artist = provider
        .get_artist_by_mbid(&mbid(ARTIST_MBID))
        .await
        .expect("lookup");
    assert_eq!(ARTIST_MBID, artist.mb_id.as_str());
    assert_eq!("Radiohead", artist.name);
    assert_eq!(Some("UK rock band".to_owned()), artist.disambiguation);
    assert_eq!(
        vec!["alternative rock".to_owned(), "art rock".to_owned()],
        artist.genres,
    );
}

#[tokio::test]
async fn release_group_lookup_maps_the_album() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release-group/{RG_MBID}")))
        .and(query_param("fmt", "json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": RG_MBID,
            "title": "OK Computer",
            "primary-type": "Album",
            "secondary-types": [],
            "first-release-date": "1997-05-21",
            "artist-credit": [{ "name": "Radiohead", "artist": { "id": ARTIST_MBID } }],
            "releases": [{ "id": RELEASE_MBID, "status": "Official" }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let lookup = provider_for(&server)
        .release_group(&mbid(RG_MBID))
        .await
        .expect("lookup");
    assert_eq!(
        ReleaseGroupLookup {
            album: AlbumMetadata {
                mb_id: mbid(RG_MBID),
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                year: Some(1997),
            },
            listed_for: vec![mbid(ARTIST_MBID)],
        },
        lookup,
        "the lookup maps the release group's id, title, type and first-release year, and names \
             the artist whose page lists it",
    );
}

#[tokio::test]
async fn a_looked_up_release_group_is_listed_only_as_the_artist_page_view_lists_it() {
    let bootleg = Some("Bootleg");
    let cases = [
        (vec![], true),
        (vec![Some("Official")], true),
        (vec![Some("Withdrawn")], true),
        (vec![bootleg, Some("Official")], true),
        (vec![bootleg], false),
        (vec![Some("Promotion")], false),
        (vec![Some("Pseudo-Release"), bootleg], false),
        (vec![Some("Cancelled")], false),
        (vec![None, None], true),
        (vec![None, bootleg], true),
        (vec![bootleg; 25], false),
    ];
    for (statuses, listed) in cases {
        let server = MockServer::start().await;
        let releases: Vec<serde_json::Value> = statuses
            .iter()
            .map(|status| serde_json::json!({ "id": RELEASE_MBID, "status": status }))
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{RG_MBID}")))
            .and(query_param("inc", INC_RELEASE_GROUP_LOOKUP))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": RG_MBID,
                "title": "OK Computer",
                "artist-credit": [{ "name": "Radiohead", "artist": { "id": ARTIST_MBID } }],
                "releases": releases,
            })))
            .expect(2)
            .mount(&server)
            .await;
        let provider = provider_fast_refill(&server);

        let by_id = provider
            .release_group(&mbid(RG_MBID))
            .await
            .expect("the lookup answers");
        let credited = provider
            .credited_release_group(&mbid(ARTIST_MBID), &mbid(RG_MBID))
            .await
            .expect("the lookup answers")
            .expect("the group credits the artist");

        assert_eq!(
            (listed, listed, false),
            (
                by_id.is_listed_for(&mbid(ARTIST_MBID)),
                credited.is_listed_for(&mbid(ARTIST_MBID)),
                by_id.is_listed_for(&mbid(VA_MBID)),
            ),
            "releases of status {statuses:?}, for the credited artist and for another",
        );
    }
}

#[tokio::test]
async fn a_release_group_lookup_without_its_releases_is_malformed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release-group/{RG_MBID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": RG_MBID,
            "title": "OK Computer"
        })))
        .mount(&server)
        .await;

    let answer = provider_for(&server).release_group(&mbid(RG_MBID)).await;

    assert!(
        matches!(answer, Err(MetadataError::Malformed { .. })),
        "a missing release list never reads as a group with no release, got {answer:?}",
    );
}

// Canonical MusicBrainz *Various Artists* entity id (the VA-compilation artist-credit target).
const VA_MBID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

fn release_group_search_body() -> serde_json::Value {
    serde_json::json!({
        "count": 3,
        "offset": 0,
        "release-groups": [
            {
                "id": RG_MBID,
                "title": "OK Computer",
                "primary-type": "Album",
                "first-release-date": "1997-05-21",
                "artist-credit": [
                    { "name": "Radiohead", "artist": { "id": ARTIST_MBID, "name": "Radiohead" } }
                ],
                "score": 100
            },
            {
                "id": "1b022e01-4da6-387b-8658-8678046e4cef",
                "title": "Now That's Music",
                "primary-type": "Album",
                "secondary-types": ["Compilation"],
                "first-release-date": "2001",
                "artist-credit": [
                    { "name": "Various Artists", "artist": { "id": VA_MBID, "name": "Various Artists" } }
                ],
                "score": 90
            },
            {
                "id": "c0d8e1a2-3b4c-5d6e-7f80-91a2b3c4d5e6",
                "title": "Creditless Row",
                "primary-type": "EP",
                "score": 10
            }
        ]
    })
}

#[tokio::test]
async fn search_release_group_maps_candidates_with_artist_credit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("fmt", "json"))
        .and(query_param("query", "ok computer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release_group_search_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let results = provider
        .search_release_group("ok computer")
        .await
        .expect("search");
    assert_eq!(
        vec![
            AlbumMetadataSearchResult {
                mb_id: mbid(RG_MBID),
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                year: Some(1997),
                credit: sole_credit(ARTIST_MBID, "Radiohead"),
            },
            // A VA compilation credits the canonical Various Artists entity,
            // and the Compilation secondary type overrides the Album primary.
            AlbumMetadataSearchResult {
                mb_id: mbid(RG_MBID_B),
                title: "Now That's Music".to_owned(),
                release_type: ReleaseType::Compilation,
                year: Some(2001),
                credit: sole_credit(VA_MBID, "Various Artists"),
            },
            // A creditless row maps with no credit rather than failing the
            // page.
            AlbumMetadataSearchResult {
                mb_id: mbid(RELEASE_MBID_B),
                title: "Creditless Row".to_owned(),
                release_type: ReleaseType::Ep,
                year: None,
                credit: None,
            },
        ],
        results,
        "each row maps with its release kind, year and credit",
    );
}

fn credited(mb_id: &str, name: &str) -> CreditedArtist {
    CreditedArtist {
        mb_id: mbid(mb_id),
        name: name.to_owned(),
    }
}

fn sole_credit(mb_id: &str, name: &str) -> Option<AlbumCredit> {
    AlbumCredit::new(name.to_owned(), vec![credited(mb_id, name)])
}

#[tokio::test]
async fn search_release_group_maps_every_artist_credit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 2,
            "offset": 0,
            "release-groups": [
                {
                    "id": ANASSA_RG_MBID,
                    "title": "Anassa",
                    "primary-type": "EP",
                    "first-release-date": "2023-08-18",
                    "artist-credit": [
                        { "name": "Billa Qause", "joinphrase": " • ", "artist": { "id": BILLA_QAUSE_MBID } },
                        { "name": "Drips Zacheer", "joinphrase": " • ", "artist": { "id": DRIPS_ZACHEER_MBID } },
                        { "name": "Moderator", "joinphrase": " • ", "artist": { "id": MODERATOR_MBID } },
                        { "name": "Mononome", "joinphrase": "", "artist": { "id": MONONOME_MBID } }
                    ]
                },
                {
                    "id": AMAZING_RG_MBID,
                    "title": "Amazing",
                    "primary-type": "Single",
                    "first-release-date": "2022-05-11",
                    "artist-credit": [
                        { "name": "Voltage", "joinphrase": " & ", "artist": { "id": VOLTAGE_MBID } },
                        { "name": "Shy FX", "joinphrase": " feat. ", "artist": { "id": SHY_FX_MBID } },
                        { "name": "Agent Sasco", "joinphrase": "", "artist": { "id": "not-an-mbid" } }
                    ]
                }
            ]
        })))
        .mount(&server)
        .await;
    let results = provider_for(&server)
        .search_release_group("anassa")
        .await
        .expect("search");
    assert_eq!(
        vec![
            AlbumCredit::new(
                "Billa Qause • Drips Zacheer • Moderator • Mononome".to_owned(),
                vec![
                    credited(BILLA_QAUSE_MBID, "Billa Qause"),
                    credited(DRIPS_ZACHEER_MBID, "Drips Zacheer"),
                    credited(MODERATOR_MBID, "Moderator"),
                    credited(MONONOME_MBID, "Mononome"),
                ],
            ),
            // The credit line keeps an entry whose id is not canonical; the
            // artists leave it out.
            AlbumCredit::new(
                "Voltage & Shy FX feat. Agent Sasco".to_owned(),
                vec![
                    credited(VOLTAGE_MBID, "Voltage"),
                    credited(SHY_FX_MBID, "Shy FX"),
                ],
            ),
        ],
        results
            .into_iter()
            .map(|row| row.credit)
            .collect::<Vec<_>>(),
        "each row credits every artist with a canonical id, in credit order",
    );
}
