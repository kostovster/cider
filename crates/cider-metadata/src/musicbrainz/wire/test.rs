use cider_core::{
    AlbumCredit, AlbumMetadata, AlbumMetadataSearchResult, CreditedArtist, Genre, PartialDate,
    ReleaseType, VotedGenre,
};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::musicbrainz::INC_RELEASE_GROUP_LOOKUP;
use crate::musicbrainz::test::{
    ARTIST_MBID, RECORDING_MBID, RELEASE_MBID, RELEASE_MBID_B, RG_MBID, RG_MBID_B, mbid,
    mount_browse_page, mount_release_detail, provider_fast_refill, provider_for,
    single_artist_release_body,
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
        .and(query_param("inc", "artist-credits+releases+genres"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": RG_MBID,
            "title": "OK Computer",
            "primary-type": "Album",
            "secondary-types": [],
            "first-release-date": "1997-05-21",
            "genres": [{ "name": "art rock", "count": 4 }],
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
                first_release: PartialDate::parse("1997-05-21"),
                genres: vec![VotedGenre {
                    genre: Genre::listed("art rock").expect("a genre"),
                    votes: 4,
                }],
            },
            listed_for: vec![mbid(ARTIST_MBID)],
        },
        lookup,
        "the lookup maps the release group's id, title, type, first release and genres, and names the \
             artist whose page lists it",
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

fn release_group_releases_body() -> serde_json::Value {
    let row = |id: &str, status: &str, date: &str| {
        serde_json::json!({
            "id": id,
            "title": "OK Computer",
            "status": status,
            "date": date,
            "disambiguation": "",
            "media": [{ "position": 1, "format": "CD", "track-count": 12 }],
            "release-group": { "id": RG_MBID, "title": "OK Computer" }
        })
    };
    serde_json::json!({
        "release-count": 2,
        "release-offset": 0,
        "releases": [
            row(RELEASE_MBID_B, "Promotion", "1996-01-01"),
            row(RELEASE_MBID, "Official", "1997-05-21")
        ]
    })
}

async fn mount_album_tracks(server: &MockServer, release_body: serde_json::Value) {
    mount_browse_page(server, 0, release_group_releases_body()).await;
    mount_release_detail(server, RELEASE_MBID, release_body, 1).await;
}

#[tokio::test]
async fn album_tracks_single_artist_album() {
    let server = MockServer::start().await;
    mount_album_tracks(&server, single_artist_release_body()).await;
    let provider = provider_for(&server);
    let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
    assert_eq!(2, tracks.len());
    assert_eq!(1, tracks[0].disc_number);
    assert_eq!(1, tracks[0].track_number);
    assert_eq!("Airbag", tracks[0].title);
    assert_eq!("Radiohead", tracks[0].artist_credit);
    assert_eq!(
        Some(RECORDING_MBID.to_owned()),
        tracks[0].mb_id.as_ref().map(|id| id.as_str().to_owned())
    );
    assert_eq!(Some(284_000), tracks[0].duration_ms);
    // Every track on a single-artist album carries the same credit.
    assert_eq!("Radiohead", tracks[1].artist_credit);
}

#[tokio::test]
async fn album_tracks_various_artists_compilation_keeps_per_track_credit() {
    let compilation = serde_json::json!({
        "id": RELEASE_MBID,
        "title": "A Compilation",
        "media": [
            {
                "position": 1,
                "tracks": [
                    {
                        "number": "1",
                        "position": 1,
                        "title": "Track One",
                        "artist-credit": [{ "name": "Artist Alpha", "joinphrase": "" }]
                    },
                    {
                        "number": "2",
                        "position": 2,
                        "title": "Track Two",
                        "artist-credit": [
                            { "name": "Artist Beta", "joinphrase": " feat. " },
                            { "name": "Artist Gamma", "joinphrase": "" }
                        ]
                    }
                ]
            }
        ]
    });
    let server = MockServer::start().await;
    mount_album_tracks(&server, compilation).await;
    let provider = provider_for(&server);
    let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
    assert_eq!(2, tracks.len());
    // Per-track credit differs across the compilation — not inherited.
    assert_eq!("Artist Alpha", tracks[0].artist_credit);
    assert_eq!("Artist Beta feat. Artist Gamma", tracks[1].artist_credit);
    assert_ne!(tracks[0].artist_credit, tracks[1].artist_credit);
}

#[tokio::test]
async fn album_tracks_clamps_a_pathological_artist_credit() {
    // A hostile release pads one track's artist-credit with a huge name; the
    // joined credit must be clamped (like every other provider string field)
    // so a 16 MiB body cannot land a multi-MB credit into a stored row.
    let huge_name = "A".repeat(5_000);
    let release = serde_json::json!({
        "id": RELEASE_MBID,
        "title": "Hostile Release",
        "media": [
            {
                "position": 1,
                "tracks": [
                    {
                        "number": "1",
                        "position": 1,
                        "title": "Track",
                        "artist-credit": [{ "name": huge_name, "joinphrase": "" }]
                    }
                ]
            }
        ]
    });
    let server = MockServer::start().await;
    mount_album_tracks(&server, release).await;
    let provider = provider_for(&server);
    let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
    assert_eq!(1, tracks.len());
    assert!(
        tracks[0].artist_credit.chars().count() <= 1024,
        "artist_credit must be clamped to the title bound, got {} chars",
        tracks[0].artist_credit.chars().count(),
    );
}

#[tokio::test]
async fn album_tracks_clamps_pathological_durations() {
    // `track.length` is an untrusted i64 from the MB JSON. A negative value
    // and an absurdly large one (here ~115 days, far past the 24 h bound)
    // must both clamp to `None` ("unknown duration"); a real in-bounds length
    // passes through unchanged.
    let release = serde_json::json!({
        "id": RELEASE_MBID,
        "title": "Hostile Durations",
        "media": [
            {
                "position": 1,
                "tracks": [
                    {
                        "number": "1", "position": 1, "title": "Negative",
                        "length": -1,
                        "artist-credit": [{ "name": "X", "joinphrase": "" }]
                    },
                    {
                        "number": "2", "position": 2, "title": "Absurd",
                        "length": 9_999_999_999_i64,
                        "artist-credit": [{ "name": "X", "joinphrase": "" }]
                    },
                    {
                        "number": "3", "position": 3, "title": "Sane",
                        "length": 240_000,
                        "artist-credit": [{ "name": "X", "joinphrase": "" }]
                    }
                ]
            }
        ]
    });
    let server = MockServer::start().await;
    mount_album_tracks(&server, release).await;
    let provider = provider_for(&server);
    let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
    assert_eq!(3, tracks.len());
    assert_eq!(
        None, tracks[0].duration_ms,
        "negative length clamps to None"
    );
    assert_eq!(
        None, tracks[1].duration_ms,
        "above-24h length clamps to None"
    );
    assert_eq!(
        Some(240_000),
        tracks[2].duration_ms,
        "an in-bounds length passes through unchanged"
    );
}

#[tokio::test]
async fn album_tracks_two_disc_preserves_disc_boundaries() {
    let two_disc = serde_json::json!({
        "id": RELEASE_MBID,
        "title": "A Double Album",
        "media": [
            {
                "position": 1,
                "tracks": [
                    { "number": "1", "position": 1, "title": "D1T1", "artist-credit": [{ "name": "X", "joinphrase": "" }] },
                    { "number": "2", "position": 2, "title": "D1T2", "artist-credit": [{ "name": "X", "joinphrase": "" }] }
                ]
            },
            {
                "position": 2,
                "tracks": [
                    { "number": "1", "position": 1, "title": "D2T1", "artist-credit": [{ "name": "X", "joinphrase": "" }] },
                    { "number": "2", "position": 2, "title": "D2T2", "artist-credit": [{ "name": "X", "joinphrase": "" }] }
                ]
            }
        ]
    });
    let server = MockServer::start().await;
    mount_album_tracks(&server, two_disc).await;
    let provider = provider_for(&server);
    let tracks = provider.album_tracks(&mbid(RG_MBID)).await.expect("tracks");
    assert_eq!(4, tracks.len());
    assert_eq!((1, 1), (tracks[0].disc_number, tracks[0].track_number));
    assert_eq!((1, 2), (tracks[1].disc_number, tracks[1].track_number));
    // Disc 2 — numbering restarts per disc.
    assert_eq!((2, 1), (tracks[2].disc_number, tracks[2].track_number));
    assert_eq!((2, 2), (tracks[3].disc_number, tracks[3].track_number));
}

#[tokio::test]
async fn sparse_artist_record_deserializes_ok() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": ARTIST_MBID,
            "name": "Minimal"
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let artist = provider
        .get_artist_by_mbid(&mbid(ARTIST_MBID))
        .await
        .expect("sparse record is Ok, not Malformed");
    assert_eq!("Minimal", artist.name);
    assert_eq!(None, artist.country);
    assert_eq!(None, artist.disambiguation);
    assert!(artist.genres.is_empty());
}

#[tokio::test]
async fn a_listed_release_group_keeps_its_date_as_far_as_it_is_known() {
    let body = serde_json::json!({
        "release-group-count": 4,
        "release-groups": [
            { "id": RG_MBID, "title": "Bare Year", "first-release-date": "1969" },
            { "id": RG_MBID_B, "title": "Year Month", "first-release-date": "1969-08" },
            { "id": ANASSA_RG_MBID, "title": "Undated", "first-release-date": "" },
            { "id": AMAZING_RG_MBID, "title": "No Date", "first-release-date": "2001-13-40" }
        ]
    });
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("release-group-status", "website-default"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let albums = provider
        .artist_release_groups(&mbid(ARTIST_MBID))
        .await
        .expect("browse");
    assert_eq!(
        vec![
            PartialDate::parse("1969"),
            PartialDate::parse("1969-08"),
            None,
            None,
        ],
        albums
            .into_iter()
            .map(|album| album.first_release)
            .collect::<Vec<_>>(),
        "a year and a month are kept, and what is no date is none",
    );
}
