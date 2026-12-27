use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde_json::json;

use cider_api::music_routes::port::{AddArtist, ArtistLibrary as _};
use cider_common::base_url::BaseUrl;
use cider_core::{AlbumMetadata, Genre, MbId, MetadataProfileKind, ReleaseType, VotedGenre};
use cider_http::retry::RetryPolicy;
use cider_import::ImportError;
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
use cider_search::AdapterCache;
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{NewAlbum, NewArtist, Storage, StorageError};
use cider_test_support::FakeMusicMetadataProvider;

use super::{
    ARTIST_MBID, add_request, album_meta, albums_of, collaborators_with, custom_profile,
    default_profile, fake_provider, held_album, monitored_release_types, quiet_bus, seeded_storage,
    standard_profile, the_providers_artist,
};
use crate::music::{self, MusicCollaborators};

#[tokio::test]
async fn add_with_album_ep_profile_monitors_only_album_and_ep() {
    // A profile allowing Album + EP (the "Standard → Album+EP, not Singles"
    // intent, expressed via the allowed set the policy reads). The Single +
    // Compilation albums are persisted but UNMONITORED.
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = custom_profile(
        &storage,
        MetadataProfileKind::Standard,
        vec![ReleaseType::Album, ReleaseType::Ep],
    )
    .await;
    let (collaborators, request) = add_request(&storage, root_id, quality_id, profile_id);
    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");
    assert_eq!(
        Some("GB".to_owned()),
        artist.country,
        "the add pipeline persists the provider's country",
    );
    assert_eq!(
        vec!["progressive rock".to_owned(), "psychedelic rock".to_owned()],
        artist.genres,
        "the add pipeline persists the provider's genres",
    );

    let albums = storage.albums().by_artist(artist.id).await.expect("albums");
    assert_eq!(4, albums.len(), "every release group is persisted");
    let monitored: BTreeSet<ReleaseType> = albums
        .iter()
        .filter(|a| a.monitored)
        .map(|a| a.release_type)
        .collect();
    assert_eq!(
        BTreeSet::from([ReleaseType::Album, ReleaseType::Ep]),
        monitored,
        "only Album + EP are monitored under the Album+EP profile",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_added_artists_albums_keep_the_genre_votes_its_discography_gives() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let listed =
        [("01", "progressive rock"), ("02", "art rock")].map(|(suffix, genre)| AlbumMetadata {
            genres: vec![VotedGenre {
                genre: Genre::listed(genre).expect("a genre"),
                votes: 3,
            }],
            ..album_meta(suffix, "An Album", ReleaseType::Album)
        });
    let votes = listed
        .iter()
        .map(|album| (album.mb_id.clone(), album.genres.clone()))
        .collect();
    let mb_id = MbId::try_from(ARTIST_MBID).expect("mbid");
    let (bus, _disp) = quiet_bus();
    let provider = fake_provider().with_release_groups(&mb_id, listed.to_vec());
    let collaborators = collaborators_with(&storage, provider, bus, AdapterCache::default());
    let request = AddArtist {
        mb_id,
        root_folder_id: root_id,
        quality_profile_id: quality_id,
        metadata_profile_id: profile_id,
        monitored: true,
        release_group: None,
    };

    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");

    let changed = storage
        .albums()
        .note_genre_votes(artist.id, &votes)
        .await
        .expect("note the same votes");
    assert_eq!(0, changed, "both albums hold the votes already");
    storage.close().await;
}

// An explicit `monitored: false` on add overrides the profile: even under an
// Album+EP profile no album is monitored.
#[tokio::test]
async fn add_with_monitored_false_leaves_every_album_unmonitored() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = custom_profile(
        &storage,
        MetadataProfileKind::Standard,
        vec![ReleaseType::Album, ReleaseType::Ep],
    )
    .await;
    let (collaborators, mut request) = add_request(&storage, root_id, quality_id, profile_id);
    request.monitored = false;
    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");

    let albums = storage.albums().by_artist(artist.id).await.expect("albums");
    assert_eq!(4, albums.len(), "every release group is still persisted");
    assert!(
        albums.iter().all(|a| !a.monitored),
        "monitored:false monitors zero albums despite the permissive profile",
    );
    assert!(
        !artist.monitored,
        "an artist with zero monitored albums is derived-unmonitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_with_compilations_profile_additionally_monitors_compilation() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = custom_profile(
        &storage,
        MetadataProfileKind::Compilations,
        vec![
            ReleaseType::Album,
            ReleaseType::Ep,
            ReleaseType::Compilation,
        ],
    )
    .await;
    let (collaborators, request) = add_request(&storage, root_id, quality_id, profile_id);
    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");

    let albums = storage.albums().by_artist(artist.id).await.expect("albums");
    let monitored: BTreeSet<ReleaseType> = albums
        .iter()
        .filter(|a| a.monitored)
        .map(|a| a.release_type)
        .collect();
    assert!(
        monitored.contains(&ReleaseType::Compilation),
        "the Compilations profile monitors compilation releases",
    );
    assert!(
        !monitored.contains(&ReleaseType::Single),
        "Single is not in the allowed set, so it stays unmonitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_on_the_default_profile_monitors_only_albums() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let default = default_profile(&storage).await;
    let (collaborators, request) = add_request(&storage, root_id, quality_id, default);

    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");

    assert_eq!(
        (default, BTreeSet::from([ReleaseType::Album])),
        (
            artist.metadata_profile_id,
            monitored_release_types(&storage, artist.id).await
        ),
        "an add on the default profile monitors the artist's albums alone",
    );
    storage.close().await;
}

async fn monitoring_by_release_group(storage: &Storage, artist_id: i64) -> BTreeMap<String, bool> {
    albums_of(storage, artist_id)
        .await
        .into_iter()
        .filter_map(|album| {
            album
                .mb_id
                .map(|mb_id| (mb_id.as_str().to_owned(), album.monitored))
        })
        .collect()
}

#[tokio::test]
async fn add_with_a_picked_release_monitors_only_it() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let default = default_profile(&storage).await;
    let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
    request.release_group = Some(album_meta("02", "An EP", ReleaseType::Ep).mb_id);

    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");

    assert_eq!(
        BTreeMap::from([
            ("00000000-0000-0000-0000-000000000001".to_owned(), false),
            ("00000000-0000-0000-0000-000000000002".to_owned(), true),
            ("00000000-0000-0000-0000-000000000003".to_owned(), false),
            ("00000000-0000-0000-0000-000000000004".to_owned(), false),
        ]),
        monitoring_by_release_group(&storage, artist.id).await,
        "the picked EP alone is monitored; the album the profile allows is stored beside \
             it, unmonitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_with_a_picked_release_and_monitored_false_monitors_nothing() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let default = default_profile(&storage).await;
    let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
    request.release_group = Some(album_meta("02", "An EP", ReleaseType::Ep).mb_id);
    request.monitored = false;

    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");

    assert_eq!(
        (4, BTreeSet::new()),
        (
            albums_of(&storage, artist.id).await.len(),
            monitored_release_types(&storage, artist.id).await,
        ),
        "the whole discography is stored and nothing of it monitored, the pick included",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_naming_a_release_group_the_artist_does_not_list_adds_nothing() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let default = default_profile(&storage).await;
    let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
    request.release_group = Some(album_meta("99", "Not listed", ReleaseType::Ep).mb_id);

    let err = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect_err("a release group the artist does not list is refused");

    assert!(
        matches!(err, ImportError::ReleaseGroupNotListed { .. }),
        "the add answers the release group is not listed, got {err:?}",
    );
    assert!(
        storage.artists().list().await.expect("artists").is_empty(),
        "nothing is added",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_whose_picked_release_another_artist_holds_is_refused_and_adds_nothing() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let default = default_profile(&storage).await;
    let ep = album_meta("02", "An EP", ReleaseType::Ep);
    let other = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(MbId::try_from("a0000000-0000-4000-8000-0000000000ff").expect("mbid")),
            ..test_util::new_artist(
                "Another Artist",
                Placement {
                    root_folder_id: root_id,
                    quality_profile_id: quality_id,
                },
                default,
            )
        })
        .await
        .expect("the other artist")
        .id;
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: other,
            mb_id: Some(ep.mb_id.clone()),
            title: ep.title.clone(),
            release_type: ReleaseType::Ep,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("the other artist's EP");
    let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
    request.release_group = Some(ep.mb_id.clone());

    let refusal = collaborators.add(&request, Timestamp::now()).await;

    let artists: Vec<i64> = storage
        .artists()
        .list()
        .await
        .expect("artists")
        .into_iter()
        .map(|artist| artist.id)
        .collect();
    assert_eq!(
        (
            true,
            vec![other],
            BTreeMap::from([(ep.mb_id.as_str().to_owned(), false)]),
        ),
        (
            matches!(
                refusal,
                Err(ImportError::ReleaseGroupHeldByAnotherArtist { ref release_group })
                    if release_group == ep.mb_id.as_str()
            ),
            artists,
            monitoring_by_release_group(&storage, other).await,
        ),
        "the add names the pick another artist holds and adds no artist; that artist's EP \
             stays as it was, got {refusal:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_with_seeded_none_profile_monitors_zero_albums() {
    // The seeded "None" profile (id 2) has an empty allowed set → the artist
    // row lands with every album UNMONITORED.
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let none_profile_id = 2;
    // Confirm the seed is the empty-allowed None profile.
    let seeded = storage
        .metadata_profiles()
        .by_id(none_profile_id)
        .await
        .expect("by_id")
        .expect("seeded none profile");
    assert_eq!(MetadataProfileKind::None, seeded.kind);
    assert!(seeded.allowed_release_types.is_empty());

    let (collaborators, request) = add_request(&storage, root_id, quality_id, none_profile_id);
    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");

    let albums = storage.albums().by_artist(artist.id).await.expect("albums");
    assert_eq!(4, albums.len(), "the artist row + albums still land");
    assert!(
        albums.iter().all(|a| !a.monitored),
        "the None profile monitors zero albums (manual-only)",
    );
    // An artist's monitored flag derives from its albums: the add asked for
    // monitored, but the None profile monitors none, so the artist reads
    // unmonitored.
    assert!(
        !artist.monitored,
        "an artist with zero monitored albums is derived-unmonitored",
    );
    for album in &albums {
        let tracks = storage.tracks().by_album(album.id).await.expect("tracks");
        assert!(
            tracks.is_empty(),
            "tracks are NOT populated at add time (lazy); a backlog fan-out never ran",
        );
    }
    storage.close().await;
}

#[tokio::test]
async fn add_with_unconfigured_root_folder_is_invalid_reference() {
    let (storage, _root_id, quality_id, _dir) = seeded_storage().await;
    let (collaborators, mut request) = add_request(&storage, 999, quality_id, 1);
    request.root_folder_id = 999;
    let err = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect_err("a missing root folder is rejected");
    assert!(matches!(err, ImportError::InvalidReference { .. }));
    storage.close().await;
}

#[tokio::test]
async fn add_with_unknown_artist_mbid_is_metadata_not_found() {
    // The fake returns NotFound for an unseeded artist; the orchestration
    // classifies it to MetadataNotFound (→ 404 at the API).
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(
        &storage,
        FakeMusicMetadataProvider::new(),
        bus,
        cider_search::AdapterCache::default(),
    );
    let request = AddArtist {
        mb_id: MbId::try_from(ARTIST_MBID).expect("mbid"),
        root_folder_id: root_id,
        quality_profile_id: quality_id,
        metadata_profile_id: 1,
        monitored: true,
        release_group: None,
    };
    let err = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect_err("unknown artist");
    assert!(matches!(err, ImportError::MetadataNotFound { .. }));
    storage.close().await;
}

async fn album_release_groups(storage: &Storage, artist_id: i64) -> BTreeSet<String> {
    storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("albums")
        .into_iter()
        .filter_map(|album| album.mb_id.map(|mb_id| mb_id.as_str().to_owned()))
        .collect()
}

// MusicBrainz lists a release group under every artist it credits. An add
// whose discography lists one another artist's album already holds adds
// every other release group and leaves that album with its artist.
#[tokio::test]
async fn add_skips_a_release_group_another_artist_already_holds() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let holder = storage
        .artists()
        .create(&test_util::new_artist(
            "20syl",
            Placement {
                root_folder_id: root_id,
                quality_profile_id: quality_id,
            },
            profile_id,
        ))
        .await
        .expect("the artist holding the shared album")
        .id;
    let shared = album_meta("04", "A Comp", ReleaseType::Compilation);
    let held = storage
        .albums()
        .create(&music::new_album(holder, shared.clone(), false))
        .await
        .expect("the shared album");
    let (collaborators, request) = add_request(&storage, root_id, quality_id, profile_id);

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("an add listing a release group another artist holds succeeds");

    assert_eq!(
        BTreeSet::from([
            "00000000-0000-0000-0000-000000000001".to_owned(),
            "00000000-0000-0000-0000-000000000002".to_owned(),
            "00000000-0000-0000-0000-000000000003".to_owned(),
        ]),
        album_release_groups(&storage, artist.id).await,
        "the add brings every release group but the one another artist holds",
    );
    assert_eq!(
        Some(held),
        storage
            .albums()
            .by_mb_id(&shared.mb_id)
            .await
            .expect("read the shared album"),
        "the shared album stays with the artist that brought it first, unchanged",
    );
    storage.close().await;
}

// In browse order.
const BROWSED_RELEASE_GROUPS: [&str; 3] = [
    "00000000-0000-0000-0000-0000000000b1",
    "00000000-0000-0000-0000-0000000000b2",
    "00000000-0000-0000-0000-0000000000b3",
];

// Each test mounts the release-group browse it needs.
async fn musicbrainz_artist() -> wiremock::MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": ARTIST_MBID,
            "name": "Pink Floyd",
            "sort-name": "Pink Floyd"
        })))
        .expect(1)
        .mount(&server)
        .await;
    server
}

async fn mount_first_release_group_page(
    server: &wiremock::MockServer,
    response: wiremock::ResponseTemplate,
) {
    use wiremock::Mock;
    use wiremock::matchers::{method, path, query_param};
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("artist", ARTIST_MBID))
        .and(query_param("release-group-status", "website-default"))
        .respond_with(response)
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_release_group_page_at(
    server: &wiremock::MockServer,
    offset: &str,
    response: wiremock::ResponseTemplate,
) {
    use wiremock::Mock;
    use wiremock::matchers::{method, path, query_param};
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("artist", ARTIST_MBID))
        .and(query_param("release-group-status", "website-default"))
        .and(query_param("offset", offset))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

fn release_group_page(count: usize, ids: &[&str]) -> wiremock::ResponseTemplate {
    let groups: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| serde_json::json!({ "id": id, "title": "Animals", "primary-type": "Album" }))
        .collect();
    wiremock::ResponseTemplate::new(200).set_body_json(
        serde_json::json!({ "release-group-count": count, "release-groups": groups }),
    )
}

// MusicBrainz is read once per request, never retried.
fn musicbrainz_add_request(
    storage: &Storage,
    musicbrainz: &wiremock::MockServer,
    root_id: i64,
    quality_id: i64,
    metadata_profile_id: i64,
) -> (MusicCollaborators, AddArtist) {
    let base = BaseUrl::parse(&format!("{}/ws/2/", musicbrainz.uri())).expect("base url");
    let config = MusicBrainzConfig::new("cider-test/0.0 ( test@example.com )".to_owned())
        .expect("musicbrainz config")
        .with_base_url(base);
    let no_retry = RetryPolicy {
        max_attempts: 1,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
    };
    let provider =
        MusicBrainzProvider::create_with_retry(config, no_retry).expect("musicbrainz provider");
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(storage, provider, bus, AdapterCache::default());
    let request = AddArtist {
        mb_id: MbId::try_from(ARTIST_MBID).expect("mbid"),
        root_folder_id: root_id,
        quality_profile_id: quality_id,
        metadata_profile_id,
        monitored: true,
        release_group: None,
    };
    (collaborators, request)
}

// A discography longer than one browse page is read page by page, and the
// add brings the release groups of every page.
#[tokio::test]
async fn add_brings_every_release_group_of_a_paged_browse() {
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        release_group_page(3, &BROWSED_RELEASE_GROUPS[..2]),
    )
    .await;
    mount_release_group_page_at(
        &musicbrainz,
        "2",
        release_group_page(3, &BROWSED_RELEASE_GROUPS[2..]),
    )
    .await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let (collaborators, request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("an artist whose browse spans two pages is added");

    assert_eq!(
        BTreeSet::from(BROWSED_RELEASE_GROUPS.map(str::to_owned)),
        album_release_groups(&storage, artist.id).await,
        "the add brings the release groups of both browse pages",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_added_artists_albums_are_dated_the_first_day_they_can_have_come_out() {
    let listed = [
        ("2027-01-08", Some("2027-01-08")),
        ("2009-07", Some("2009-07-01")),
        ("2001", Some("2001-01-01")),
        ("????", None),
        ("2001-13-40", None),
        ("0000", None),
        ("", None),
    ];
    let groups: Vec<serde_json::Value> = listed
        .iter()
        .zip(0..)
        .map(|((date, _), number)| {
            json!({
                "id": format!("00000000-0000-0000-0000-0000000000d{number}"),
                "title": date,
                "first-release-date": date,
            })
        })
        .collect();
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        wiremock::ResponseTemplate::new(200).set_body_json(
            json!({ "release-group-count": groups.len(), "release-groups": groups }),
        ),
    )
    .await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let (collaborators, request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("the artist is added");

    let stored: BTreeMap<String, Option<Timestamp>> = albums_of(&storage, artist.id)
        .await
        .into_iter()
        .map(|album| (album.title, album.released_at))
        .collect();
    let first_days = listed.map(|(date, first_day)| {
        let first_day = first_day.map(|day| {
            format!("{day}T00:00:00Z")
                .parse()
                .expect("the day's first instant")
        });
        (date.to_owned(), first_day)
    });
    assert_eq!(
        BTreeMap::from(first_days),
        stored,
        "the day where MusicBrainz knows it, the first of the month or of the year where it \
             knows no more, and none for what is no date",
    );
    storage.close().await;
}

// An artist listing more release groups than cider adds is refused whole:
// the add fails with the listed count and the bound, and leaves no artist
// (and so no album) behind.
#[tokio::test]
async fn add_of_an_artist_listing_more_release_groups_than_cider_adds_is_refused() {
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        release_group_page(1_001, &BROWSED_RELEASE_GROUPS),
    )
    .await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let (collaborators, request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);

    let err = collaborators
        .add(&request, at(5_000))
        .await
        .expect_err("an artist listing more than 1000 release groups is refused");

    assert!(
        matches!(
            err,
            ImportError::TooManyReleaseGroups {
                listed: 1_001,
                limit: 1_000
            }
        ),
        "the refusal carries the listed count and the bound, got {err:?}",
    );
    assert!(
        storage.artists().list().await.expect("artists").is_empty(),
        "a refused add leaves no artist behind",
    );
    storage.close().await;
}

async fn mount_every_release_group(server: &wiremock::MockServer) {
    use wiremock::Mock;
    use wiremock::matchers::{method, path, query_param_is_missing};
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param_is_missing("release-group-status"))
        .respond_with(release_group_page(
            2,
            &[BROWSED_RELEASE_GROUPS[0], LEFT_OUT_RELEASE_GROUP],
        ))
        .expect(0)
        .mount(server)
        .await;
}

#[tokio::test]
async fn add_on_albums_only_monitors_no_release_group_the_artist_page_leaves_out() {
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
    )
    .await;
    mount_every_release_group(&musicbrainz).await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = default_profile(&storage).await;
    let (collaborators, request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("the artist is added");

    let listed = BTreeSet::from([BROWSED_RELEASE_GROUPS[0].to_owned()]);
    assert_eq!(
        (listed.clone(), listed),
        (
            album_release_groups(&storage, artist.id).await,
            monitored_release_groups(&storage, artist.id).await,
        ),
        "the album the artist page lists is added and monitored; the bootleg-only album \
             it leaves out is not added at all",
    );
    storage.close().await;
}

// Shaped as MusicBrainz answers `release-group/<id>?inc=artist-credits+releases+genres`.
fn credited_lookup_answer(answered: &str, credited_artist: &str) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(200).set_body_json(json!({
        "id": answered,
        "title": "Pulse Bootleg",
        "primary-type": "Album",
        "secondary-types": ["Live"],
        "first-release-date": "1995",
        "artist-credit": [{
            "name": "Pink Floyd",
            "joinphrase": "",
            "artist": { "id": credited_artist, "name": "Pink Floyd" }
        }],
        "releases": [{ "title": "Pulse Bootleg", "status": "Bootleg" }]
    }))
}

async fn mount_credited_lookup(
    server: &wiremock::MockServer,
    requested: &str,
    response: wiremock::ResponseTemplate,
) {
    use wiremock::Mock;
    use wiremock::matchers::{method, path, query_param};
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release-group/{requested}")))
        .and(query_param("inc", "artist-credits+releases+genres"))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

async fn monitored_release_groups(storage: &Storage, artist_id: i64) -> BTreeSet<String> {
    storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("albums")
        .into_iter()
        .filter(|album| album.monitored)
        .filter_map(|album| album.mb_id.map(|mb_id| mb_id.as_str().to_owned()))
        .collect()
}

const LEFT_OUT_RELEASE_GROUP: &str = "00000000-0000-0000-0000-0000000000c1";

#[tokio::test]
async fn add_picking_a_release_group_the_browse_leaves_out_adds_it_monitored() {
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
    )
    .await;
    mount_credited_lookup(
        &musicbrainz,
        LEFT_OUT_RELEASE_GROUP,
        credited_lookup_answer(LEFT_OUT_RELEASE_GROUP, ARTIST_MBID),
    )
    .await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = default_profile(&storage).await;
    let (collaborators, mut request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
    request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("a pick MusicBrainz credits the artist with is added");

    assert_eq!(
        BTreeMap::from([
            (BROWSED_RELEASE_GROUPS[0].to_owned(), false),
            (LEFT_OUT_RELEASE_GROUP.to_owned(), true),
        ]),
        monitoring_by_release_group(&storage, artist.id).await,
        "the live pick the browse leaves out joins the listed album and alone is monitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_picking_a_merged_release_group_another_artist_holds_adds_nothing() {
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
    )
    .await;
    mount_credited_lookup(
        &musicbrainz,
        LEFT_OUT_RELEASE_GROUP,
        credited_lookup_answer(BROWSED_RELEASE_GROUPS[0], ARTIST_MBID),
    )
    .await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = default_profile(&storage).await;
    let holder = storage
        .artists()
        .create(&test_util::new_artist(
            "20syl",
            Placement {
                root_folder_id: root_id,
                quality_profile_id: quality_id,
            },
            profile_id,
        ))
        .await
        .expect("the artist holding the survivor")
        .id;
    let survivor = AlbumMetadata {
        mb_id: MbId::try_from(BROWSED_RELEASE_GROUPS[0]).expect("mbid"),
        ..album_meta("01", "Animals", ReleaseType::Album)
    };
    held_album(&storage, holder, survivor).await;
    let (collaborators, mut request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
    request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

    let refusal = collaborators.add(&request, at(5_000)).await;

    assert_eq!(
        (true, 1),
        (
            matches!(
                refusal,
                Err(ImportError::ReleaseGroupHeldByAnotherArtist { ref release_group })
                    if release_group == LEFT_OUT_RELEASE_GROUP
            ),
            storage.artists().list().await.expect("artists").len(),
        ),
        "the group the pick survives as is another artist's album, so nothing is added, \
             got {refusal:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_picking_a_merged_release_group_takes_the_group_it_survives_as() {
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
    )
    .await;
    mount_credited_lookup(
        &musicbrainz,
        LEFT_OUT_RELEASE_GROUP,
        credited_lookup_answer(BROWSED_RELEASE_GROUPS[0], ARTIST_MBID),
    )
    .await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = custom_profile(&storage, MetadataProfileKind::None, Vec::new()).await;
    let (collaborators, mut request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
    request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("a merged pick is added as the group it survives as");

    let survivor = BTreeSet::from([BROWSED_RELEASE_GROUPS[0].to_owned()]);
    assert_eq!(
        (survivor.clone(), survivor),
        (
            album_release_groups(&storage, artist.id).await,
            monitored_release_groups(&storage, artist.id).await,
        ),
        "the pick is the listed group MusicBrainz answered with, stored once and \
             monitored as the pick on a profile that allows nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn adding_a_tracked_artist_again_with_an_album_it_holds_says_the_artist_is_tracked() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let animals = album_meta("01", "Animals", ReleaseType::Album);
    let held = held_album(&storage, artist_id, animals.clone()).await;
    let default = default_profile(&storage).await;
    let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
    request.release_group = Some(animals.mb_id);

    let refusal = collaborators.add(&request, at(5_000)).await;

    assert_eq!(
        (true, vec![held]),
        (
            matches!(
                refusal,
                Err(ImportError::Storage(StorageError::AlreadyExists(_)))
            ),
            albums_of(&storage, artist_id).await,
        ),
        "the refusal names the artist, not another artist's album, got {refusal:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_picking_a_release_group_crediting_another_artist_adds_nothing() {
    let musicbrainz = musicbrainz_artist().await;
    mount_first_release_group_page(
        &musicbrainz,
        release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
    )
    .await;
    mount_credited_lookup(
        &musicbrainz,
        LEFT_OUT_RELEASE_GROUP,
        credited_lookup_answer(
            LEFT_OUT_RELEASE_GROUP,
            "00000000-0000-4000-8000-0000000000ff",
        ),
    )
    .await;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = default_profile(&storage).await;
    let (collaborators, mut request) =
        musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
    request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

    let err = collaborators
        .add(&request, at(5_000))
        .await
        .expect_err("a pick crediting only another artist is refused");

    assert!(
        matches!(err, ImportError::ReleaseGroupNotListed { .. }),
        "the add answers the release group is not the artist's, got {err:?}",
    );
    assert!(
        storage.artists().list().await.expect("artists").is_empty(),
        "nothing is added",
    );
    storage.close().await;
}
