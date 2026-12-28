use std::fs;
use std::sync::Arc;

use jiff::Timestamp;
use serde_json::Value;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_core::{
    AlbumEdition, AlbumMetadata, ArtistMetadata, EditionExtra, Genre, MbId, MediaType, PartialDate,
    QualityTier, ReleaseType, TrackMetadata, VARIOUS_ARTISTS_MBID, VotedGenre,
};
use cider_events::{LibraryChange, LibraryChangeAction, NoopLibraryPublisher};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    AlbumUpdate, ArtistUpdate, EditionTrack, NewAlbum, NewArtist, NewTrack, Storage,
};
use cider_test_support::fake_music_metadata::MusicCall;
use cider_test_support::{
    FakeFailure, FakeMusicMetadataProvider, clear_insert_fault, clear_tracks_refreshed,
    fail_inserts_matching, fail_updates,
};

use cider_common::base_url::BaseUrl;
use cider_metadata::MusicMetadataProviderCore;
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};

use super::{TickMetrics, refresh_artist_tracks, refresh_once};
use crate::library_publisher::test::RecordingLibrary;
use crate::music::test::{ALBUM_RG, ARTIST_MBID, music_quality_profile};

// A stored or expected track as `(disc, number, title, recording mb_id)`.
type Slot = (u16, u16, String, Option<String>);

fn failing_music(failure: &FakeFailure) -> FakeMusicMetadataProvider {
    [
        MusicCall::SearchArtist,
        MusicCall::SearchReleaseGroup,
        MusicCall::Artist,
        MusicCall::ArtistReleaseGroups,
        MusicCall::ReleaseGroup,
        MusicCall::AlbumTracks,
        MusicCall::Editions,
        MusicCall::EditionTracks,
    ]
    .into_iter()
    .fold(FakeMusicMetadataProvider::new(), |fake, call| {
        fake.failing(call, failure.clone())
    })
}

fn unreachable_provider() -> FakeMusicMetadataProvider {
    failing_music(&FakeFailure::RateLimited)
}

fn gone_provider() -> FakeMusicMetadataProvider {
    failing_music(&FakeFailure::NotFound)
}

fn filling_mid_adoption(
    inner: FakeMusicMetadataProvider,
    storage: &Storage,
    album_id: i64,
) -> FakeMusicMetadataProvider {
    let storage = storage.clone();
    inner.before_each_call(Arc::new(move |call| {
        let storage = storage.clone();
        Box::pin(async move {
            if call == MusicCall::Editions {
                storage
                    .tracks()
                    .create(&NewTrack {
                        album_id,
                        mb_id: None,
                        disc_number: 1,
                        track_number: 1,
                        title: "Sheep".to_owned(),
                        duration_ms: None,
                    })
                    .await
                    .expect("the refresh's track is inserted");
            }
        })
    }))
}

pub async fn seed_one_artist(storage: &Storage) -> i64 {
    seed_artist(storage, &[(ALBUM_RG, true)]).await;
    storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .find(|artist| artist.mb_id.as_ref().map(cider_core::MbId::as_str) == Some(ARTIST_MBID))
        .expect("seeded artist")
        .id
}

// Seed several never-checked monitored artists under one shared root + quality profile (avoiding the per-artist unique-path collision).
pub async fn seed_candidates(storage: &Storage, mbids: &[&str]) -> Vec<i64> {
    let placement = Placement::seed(storage, "/music", music_quality_profile()).await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let mut ids = Vec::new();
    for mb in mbids {
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mbid(mb)),
                added_at: at(2),
                ..test_util::new_artist(&format!("Artist {mb}"), placement, metadata)
            })
            .await
            .expect("artist");
        ids.push(artist.id);
    }
    ids
}

const ALBUM_RG_2: &str = "a1b2c3d4-0000-4000-8000-000000000002";
// MusicBrainz recording ids. `REC_*` recordings are ones a test stores on
// some album; `NEW_*` recordings are held by no album in the library.
const REC_1: &str = "11111111-1111-4111-8111-000000000001";
const REC_2: &str = "11111111-1111-4111-8111-000000000002";
const REC_3: &str = "11111111-1111-4111-8111-000000000003";
const REC_4: &str = "11111111-1111-4111-8111-000000000004";
const NEW_1: &str = "22222222-2222-4222-8222-000000000001";
const NEW_2: &str = "22222222-2222-4222-8222-000000000002";
const NEW_3: &str = "22222222-2222-4222-8222-000000000003";

const MISSED_AT: Timestamp = Timestamp::constant(1_794_600_000, 0);
const NEXT_TICK: Timestamp = Timestamp::constant(1_794_600_900, 0);
// The first second an artist checked at `MISSED_AT` is due again.
const NEXT_WEEK: Timestamp = Timestamp::constant(1_795_204_801, 0);

pub fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("mbid")
}

pub async fn seed_artist(storage: &Storage, albums: &[(&str, bool)]) -> Vec<i64> {
    let placement = Placement::seed(storage, "/music", music_quality_profile()).await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(ARTIST_MBID)),
            added_at: at(2),
            ..test_util::new_artist("Pink Floyd", placement, metadata)
        })
        .await
        .expect("artist");
    let mut ids = Vec::new();
    for (rg, monitored) in albums {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: Some(mbid(rg)),
                title: format!("Album {rg}"),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: *monitored,
            })
            .await
            .expect("album");
        ids.push(album.id);
    }
    ids
}

fn track(disc: u16, number: u16, title: &str) -> TrackMetadata {
    TrackMetadata {
        mb_id: None,
        disc_number: disc,
        track_number: number,
        title: title.to_owned(),
        artist_credit: "Pink Floyd".to_owned(),
        duration_ms: Some(200_000),
    }
}

fn provider_with_album_tracks(rg: &str, tracks: Vec<TrackMetadata>) -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new()
        .with_artist(ArtistMetadata {
            mb_id: mbid(ARTIST_MBID),
            name: "Pink Floyd".to_owned(),
            sort_name: Some("Pink Floyd".to_owned()),
            disambiguation: None,
            country: Some("GB".to_owned()),
            genres: Vec::new(),
            wikidata_qid: None,
        })
        .with_release_groups(
            &mbid(ARTIST_MBID),
            vec![AlbumMetadata {
                mb_id: mbid(rg),
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("1977"),
                genres: Vec::new(),
            }],
        )
        .with_tracks(&mbid(rg), tracks)
}

#[tokio::test]
async fn tick_populates_a_monitored_albums_tracks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let provider = provider_with_album_tracks(
        ALBUM_RG,
        vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
    );

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(1, metrics.considered, "one track-less monitored album");
    assert_eq!(1, metrics.populated, "the album was populated");
    assert_eq!(2, metrics.tracks_created, "two track rows created");
    assert_eq!(0, metrics.errored, "no errors");

    let tracks = storage
        .tracks()
        .by_album(album_ids[0])
        .await
        .expect("tracks");
    assert_eq!(2, tracks.len(), "two tracks persisted");
    assert_eq!(1, tracks[0].track_number);
    assert_eq!("Pigs on the Wing 1", tracks[0].title);
    assert_eq!(2, tracks[1].track_number);
}

#[tokio::test]
async fn an_artist_just_added_gets_its_albums_tracklists_for_its_first_search() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let artist_id = storage
        .albums()
        .by_id(album_ids[0])
        .await
        .expect("album read")
        .expect("album")
        .artist_id;
    let provider = provider_with_album_tracks(
        ALBUM_RG,
        vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
    );

    refresh_artist_tracks(&storage, &provider, artist_id, at(10_000))
        .await
        .expect("the tracklists fill");

    let wanted = storage
        .tracks()
        .wanted_by_album(album_ids[0])
        .await
        .expect("wanted tracks");
    assert_eq!(
        vec!["Pigs on the Wing 1".to_owned(), "Dogs".to_owned()],
        wanted
            .into_iter()
            .map(|track| track.title)
            .collect::<Vec<_>>(),
        "the album now wants both tracks, so a search finds something to look for",
    );
}

// An artist's discography is re-checked weekly: an album MusicBrainz
// lists for the artist since its add, released after it, joins the library
// monitored.
#[tokio::test]
async fn an_artists_new_album_joins_the_library_monitored() {
    const NEW_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000a9";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let artist_id = storage
        .albums()
        .by_id(album_ids[0])
        .await
        .expect("read the album")
        .expect("the album exists")
        .artist_id;
    let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")])
        .with_release_groups(
            &mbid(ARTIST_MBID),
            vec![
                AlbumMetadata {
                    mb_id: mbid(ALBUM_RG),
                    title: "Animals".to_owned(),
                    release_type: ReleaseType::Album,
                    first_release: PartialDate::parse("1977"),
                    genres: Vec::new(),
                },
                AlbumMetadata {
                    mb_id: mbid(NEW_RG),
                    title: "A New Album".to_owned(),
                    release_type: ReleaseType::Album,
                    first_release: PartialDate::parse("2026"),
                    genres: Vec::new(),
                },
            ],
        );

    let library = RecordingLibrary::default();
    refresh_once(&storage, &provider, &library, at(1_794_600_000)).await;

    assert_eq!(
        [LibraryChangeAction::Added, LibraryChangeAction::Changed]
            .map(|action| LibraryChange::new(MediaType::Music, action, artist_id))
            .to_vec(),
        library.told(),
        "open pages are told the artist gained an album, and again once its tracks are read",
    );
    let albums = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("the artist's albums");
    assert_eq!(
        vec![(Some(mbid(NEW_RG)), true)],
        albums
            .into_iter()
            .filter(|album| album.mb_id.as_ref() != Some(&mbid(ALBUM_RG)))
            .map(|album| (album.mb_id, album.monitored))
            .collect::<Vec<_>>(),
        "the new album is in the library, monitored",
    );
}

const NEW_ALBUM_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000c1";
const NEW_SINGLE_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000c2";

// The artist's held album, a new album and a new single, all released after
// the artist's add.
fn discography_with_new_releases() -> FakeMusicMetadataProvider {
    provider_with_album_tracks(NEW_ALBUM_RG, vec![track(1, 1, "New")]).with_release_groups(
        &mbid(ARTIST_MBID),
        vec![
            AlbumMetadata {
                mb_id: mbid(ALBUM_RG),
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("1977"),
                genres: Vec::new(),
            },
            AlbumMetadata {
                mb_id: mbid(NEW_ALBUM_RG),
                title: "A New Album".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("2026"),
                genres: Vec::new(),
            },
            AlbumMetadata {
                mb_id: mbid(NEW_SINGLE_RG),
                title: "A New Single".to_owned(),
                release_type: ReleaseType::Single,
                first_release: PartialDate::parse("2026"),
                genres: Vec::new(),
            },
        ],
    )
}

#[tokio::test]
async fn the_recheck_stores_the_genre_votes_of_the_albums_held_and_of_the_new_ones() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_artist(&storage, &[(ALBUM_RG, true)]).await[0];
    let artist_id = seeded_artist_id(&storage, album).await;
    let listed = [(ALBUM_RG, "progressive rock"), (NEW_ALBUM_RG, "art rock")].map(|(id, genre)| {
        AlbumMetadata {
            mb_id: mbid(id),
            title: "An Album".to_owned(),
            release_type: ReleaseType::Album,
            first_release: None,
            genres: vec![VotedGenre {
                genre: Genre::listed(genre).expect("a genre"),
                votes: 3,
            }],
        }
    });
    let votes = listed
        .iter()
        .map(|album| (album.mb_id.clone(), album.genres.clone()))
        .collect();
    let provider =
        FakeMusicMetadataProvider::new().with_release_groups(&mbid(ARTIST_MBID), listed.to_vec());

    super::discography::recheck_due(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;

    let albums = storage.albums();
    assert_eq!(
        (2, 0),
        (
            albums.by_artist(artist_id).await.expect("albums").len(),
            albums
                .note_genre_votes(artist_id, &votes)
                .await
                .expect("note the same votes"),
        ),
        "both albums hold the votes the list gave them",
    );
}

async fn put_on_profile(storage: &Storage, artist_id: i64, name: &str) {
    let profile = storage
        .metadata_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|profile| profile.name == name)
        .expect("the seeded profile")
        .id;
    storage
        .artists()
        .update(
            artist_id,
            &ArtistUpdate {
                metadata_profile_id: Some(profile),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("the artist takes the profile");
}

async fn new_releases(storage: &Storage, artist_id: i64) -> Vec<(Option<MbId>, bool)> {
    let mut added: Vec<(Option<MbId>, bool)> = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("the artist's albums")
        .into_iter()
        .filter(|album| album.mb_id.as_ref() != Some(&mbid(ALBUM_RG)))
        .map(|album| (album.mb_id, album.monitored))
        .collect();
    added.sort();
    added
}

#[tokio::test]
async fn the_recheck_covers_an_artist_with_no_monitored_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    put_on_profile(&storage, artist_id, "Albums only").await;

    super::discography::recheck_due(
        &storage,
        &discography_with_new_releases(),
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;

    assert_eq!(
        vec![
            (Some(mbid(NEW_ALBUM_RG)), true),
            (Some(mbid(NEW_SINGLE_RG)), false)
        ],
        new_releases(&storage, artist_id).await,
        "the artist with no monitored album is re-checked: its new album joins monitored \
             and its new single unmonitored",
    );
}

#[tokio::test]
async fn an_artist_on_none_is_rechecked_and_gets_its_new_releases_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    put_on_profile(&storage, artist_id, "None").await;

    super::discography::recheck_due(
        &storage,
        &discography_with_new_releases(),
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;

    assert_eq!(
        vec![
            (Some(mbid(NEW_ALBUM_RG)), false),
            (Some(mbid(NEW_SINGLE_RG)), false)
        ],
        new_releases(&storage, artist_id).await,
        "an artist on None still has its new releases listed, none monitored",
    );
}

const BOOTLEG_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000c3";

fn browsed(release_groups: &[(&str, &str)]) -> ResponseTemplate {
    let groups: Vec<Value> = release_groups
        .iter()
        .map(|(id, title)| {
            serde_json::json!({
                "id": id,
                "title": title,
                "primary-type": "Album",
                "first-release-date": "2026-03-01"
            })
        })
        .collect();
    ResponseTemplate::new(200).set_body_json(
        serde_json::json!({ "release-group-count": groups.len(), "release-groups": groups }),
    )
}

// The artist page lists the held album and a new one; a browse without its
// filter would also list a new album whose releases are all bootlegs.
async fn discography_beside_a_bootleg() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("artist", ARTIST_MBID))
        .and(query_param("release-group-status", "website-default"))
        .respond_with(browsed(&[
            (ALBUM_RG, "Animals"),
            (NEW_ALBUM_RG, "A New Album"),
        ]))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param_is_missing("release-group-status"))
        .respond_with(browsed(&[
            (ALBUM_RG, "Animals"),
            (NEW_ALBUM_RG, "A New Album"),
            (BOOTLEG_RG, "Live Bootleg"),
        ]))
        .expect(0)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn the_recheck_adds_no_release_group_the_artist_page_leaves_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    put_on_profile(&storage, artist_id, "Albums only").await;
    let musicbrainz = discography_beside_a_bootleg().await;

    super::discography::recheck_due(
        &storage,
        &musicbrainz_at(&musicbrainz),
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;

    assert_eq!(
        vec![(Some(mbid(NEW_ALBUM_RG)), true)],
        new_releases(&storage, artist_id).await,
        "the new album the artist page lists joins monitored; the bootleg-only one is \
             never added",
    );
}

const OTHER_ARTIST_MBID: &str = "83d91898-7763-47d7-b03b-b92132375c48";
const POSTPONED_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000d1";
const DATELESS_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000d2";
const NO_DATE_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000d3";
const ANOTHER_ARTISTS_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000d4";

fn day(date: &str) -> Timestamp {
    format!("{date}T00:00:00Z")
        .parse()
        .expect("the day's first instant")
}

// Its page lists the seeded artist's albums, and one another artist's album holds.
async fn dated_discography() -> MockServer {
    let groups: Vec<Value> = [
        (ALBUM_RG, serde_json::json!("2027-01-08")),
        (POSTPONED_RG, serde_json::json!("2027-03")),
        (DATELESS_RG, Value::Null),
        (NO_DATE_RG, serde_json::json!("????-05-01")),
        (ANOTHER_ARTISTS_RG, serde_json::json!("2027-02-02")),
    ]
    .into_iter()
    .map(|(id, date)| {
        serde_json::json!({
            "id": id,
            "title": "An Album",
            "primary-type": "Album",
            "first-release-date": date,
        })
    })
    .collect();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("artist", ARTIST_MBID))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({ "release-group-count": groups.len(), "release-groups": groups }),
        ))
        .mount(&server)
        .await;
    server
}

async fn seed_dated_album(
    storage: &Storage,
    artist_id: i64,
    release_group: Option<&str>,
    released: &str,
) -> i64 {
    storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: release_group.map(mbid),
            title: "An Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(day(released)),
            monitored: true,
        })
        .await
        .expect("album")
        .id
}

async fn release_days(storage: &Storage, album_ids: &[i64]) -> Vec<Option<Timestamp>> {
    let mut days = Vec::new();
    for &id in album_ids {
        days.push(
            storage
                .albums()
                .by_id(id)
                .await
                .expect("read the album")
                .expect("the album exists")
                .released_at,
        );
    }
    days
}

#[tokio::test]
async fn the_recheck_stores_the_dates_musicbrainz_knows_and_keeps_the_others() {
    const BEFORE: &str = "2027-01-01";
    let TestStorage { storage, dir: _dir } = storage().await;
    let artists = seed_candidates(&storage, &[ARTIST_MBID, OTHER_ARTIST_MBID]).await;
    let mut albums = Vec::new();
    for (artist_id, release_group, released) in [
        (artists[0], Some(ALBUM_RG), BEFORE),
        (artists[0], Some(POSTPONED_RG), "2026-12-18"),
        (artists[0], Some(DATELESS_RG), "2019-05-01"),
        (artists[0], Some(NO_DATE_RG), "2018-01-01"),
        (artists[0], None, BEFORE),
        (artists[1], Some(ANOTHER_ARTISTS_RG), BEFORE),
    ] {
        albums.push(seed_dated_album(&storage, artist_id, release_group, released).await);
    }
    // Only the first artist is due, so what happens to the other's album is its doing.
    storage
        .artists()
        .mark_discography_checked(artists[1], MISSED_AT)
        .await
        .expect("the other artist was just checked");
    let musicbrainz = dated_discography().await;

    super::discography::recheck_due(
        &storage,
        &musicbrainz_at(&musicbrainz),
        &NoopLibraryPublisher,
        MISSED_AT,
    )
    .await;

    assert_eq!(
        [
            "2027-01-08",
            "2027-03-01",
            "2019-05-01",
            "2018-01-01",
            BEFORE,
            BEFORE
        ]
        .map(|date| Some(day(date)))
        .to_vec(),
        release_days(&storage, &albums).await,
        "a stored year becomes the day MusicBrainz knows and a postponed album takes its new \
             month, into the next year; an album listed with no date, one with no release group \
             and another artist's keep theirs",
    );
}

#[tokio::test]
async fn a_recheck_that_moves_a_release_day_tells_open_pages_and_the_next_one_no_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_candidates(&storage, &[ARTIST_MBID]).await[0];
    for release_group in [
        ALBUM_RG,
        POSTPONED_RG,
        DATELESS_RG,
        NO_DATE_RG,
        ANOTHER_ARTISTS_RG,
    ] {
        seed_dated_album(&storage, artist_id, Some(release_group), "2027-01-01").await;
    }
    let server = dated_discography().await;
    let musicbrainz = musicbrainz_at(&server);
    let (moving, settled) = (RecordingLibrary::default(), RecordingLibrary::default());

    super::discography::recheck_due(&storage, &musicbrainz, &moving, MISSED_AT).await;
    super::discography::recheck_due(&storage, &musicbrainz, &settled, NEXT_WEEK).await;

    assert_eq!(
        (
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                artist_id
            )],
            Vec::<LibraryChange>::new(),
        ),
        (moving.told(), settled.told()),
        "the artist's pages read again once its albums' days moved, and not when a week later \
             MusicBrainz says the same",
    );
}

// The artist page lists the held album alone.
fn discography_without_the_bootleg() -> FakeMusicMetadataProvider {
    provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]).with_release_groups(
        &mbid(ARTIST_MBID),
        vec![AlbumMetadata {
            mb_id: mbid(ALBUM_RG),
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            first_release: PartialDate::parse("1977"),
            genres: Vec::new(),
        }],
    )
}

// An artist on Albums only holding the album its artist page lists,
// unmonitored, and a bootleg the operator monitored.
async fn seed_artist_beside_a_bootleg(storage: &Storage) -> i64 {
    let album_ids = seed_artist(storage, &[(ALBUM_RG, false), (BOOTLEG_RG, true)]).await;
    let artist_id = seeded_artist_id(storage, album_ids[0]).await;
    put_on_profile(storage, artist_id, "Albums only").await;
    artist_id
}

async fn album_flags(storage: &Storage, artist_id: i64) -> Vec<(Option<MbId>, bool)> {
    let mut flags: Vec<(Option<MbId>, bool)> = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("the artist's albums")
        .into_iter()
        .map(|album| (album.mb_id, album.monitored))
        .collect();
    flags.sort();
    flags
}

async fn switch_artist_off_and_on(storage: &Storage, artist_id: i64) {
    for monitored in [false, true] {
        storage
            .artists()
            .update(
                artist_id,
                &ArtistUpdate {
                    monitored: Some(monitored),
                    ..ArtistUpdate::default()
                },
            )
            .await
            .expect("the artist's switch is set");
    }
}

#[tokio::test]
async fn an_artist_switch_skips_an_album_its_discography_leaves_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_beside_a_bootleg(&storage).await;

    super::discography::recheck_due(
        &storage,
        &discography_without_the_bootleg(),
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;
    let after_recheck = album_flags(&storage, artist_id).await;
    switch_artist_off_and_on(&storage, artist_id).await;

    assert_eq!(
        (
            vec![
                (Some(mbid(BOOTLEG_RG)), true),
                (Some(mbid(ALBUM_RG)), false)
            ],
            vec![
                (Some(mbid(BOOTLEG_RG)), false),
                (Some(mbid(ALBUM_RG)), true)
            ],
        ),
        (after_recheck, album_flags(&storage, artist_id).await),
        "the re-check keeps the bootleg and its flag; the artist's switch then monitors \
             the album its page lists and not the bootleg it leaves out",
    );
}

async fn assert_a_refused_recheck_marks_nothing(failure: FakeFailure) {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_beside_a_bootleg(&storage).await;
    storage
        .albums()
        .note_discography(artist_id, &[mbid(BOOTLEG_RG)])
        .await
        .expect("an earlier re-check left the held album out");

    super::discography::recheck_due(
        &storage,
        &discography_without_the_bootleg().failing(MusicCall::ArtistReleaseGroups, failure),
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;
    switch_artist_off_and_on(&storage, artist_id).await;

    assert_eq!(
        vec![
            (Some(mbid(BOOTLEG_RG)), true),
            (Some(mbid(ALBUM_RG)), false)
        ],
        album_flags(&storage, artist_id).await,
        "a re-check the provider refuses keeps every mark: the album marked left out \
             stays out of the switch, the one marked listed is monitored by it",
    );
}

#[tokio::test]
async fn a_recheck_of_an_artist_listing_too_many_release_groups_marks_nothing() {
    assert_a_refused_recheck_marks_nothing(FakeFailure::TooManyReleaseGroups {
        listed: 1_200,
        limit: 1_000,
    })
    .await;
}

#[tokio::test]
async fn a_recheck_of_an_artist_musicbrainz_does_not_know_marks_nothing() {
    assert_a_refused_recheck_marks_nothing(FakeFailure::NotFound).await;
}

#[tokio::test]
async fn a_recheck_whose_marks_fail_leaves_the_artist_due() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_beside_a_bootleg(&storage).await;
    fail_updates(&storage, "albums").await;
    let now = at(1_794_600_000);

    let metrics = super::discography::recheck_due(
        &storage,
        &discography_without_the_bootleg(),
        &NoopLibraryPublisher,
        now,
    )
    .await;
    let due = storage
        .artists()
        .discography_due(now, 4)
        .await
        .expect("the artists due")
        .into_iter()
        .map(|artist| artist.id)
        .collect::<Vec<_>>();

    assert_eq!(
        (
            TickMetrics {
                recheck_errored: 1,
                ..TickMetrics::default()
            },
            vec![artist_id],
        ),
        (metrics, due),
        "a re-check that cannot mark the albums is a failure, and the artist stays \
             unchecked for a later tick",
    );
}

// The track refresh and the search loop read the monitored artists each tick,
// so the album the re-check adds monitored to an artist that had none gets its
// tracks on the next tick and is then wanted.
#[tokio::test]
async fn an_album_the_recheck_monitors_for_an_unmonitored_artist_gets_tracks_and_is_wanted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    put_on_profile(&storage, artist_id, "Albums only").await;
    let provider = discography_with_new_releases();

    refresh_once(
        &storage,
        &provider,
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;
    refresh_once(
        &storage,
        &provider,
        &NoopLibraryPublisher,
        at(1_794_600_900),
    )
    .await;

    let new_album = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("the artist's albums")
        .into_iter()
        .find(|album| album.mb_id.as_ref() == Some(&mbid(NEW_ALBUM_RG)))
        .expect("the re-check added the album");
    let searched_artists: Vec<i64> = storage
        .artists()
        .list_monitored()
        .await
        .expect("the monitored artists")
        .into_iter()
        .map(|artist| artist.id)
        .collect();
    let wanted: Vec<String> = storage
        .tracks()
        .wanted_without_file(new_album.id)
        .await
        .expect("the wanted tracks")
        .into_iter()
        .map(|track| track.title)
        .collect();
    assert_eq!(
        (true, vec![artist_id], vec!["New".to_owned()]),
        (new_album.monitored, searched_artists, wanted),
        "the new album is monitored, its artist is one the search loop walks, and its \
             track is filled and wanted",
    );
}

// An album the operator deleted stays deleted: the weekly re-check skips its
// release group although MusicBrainz still lists it for the artist.
#[tokio::test]
async fn the_recheck_never_adds_back_an_album_the_operator_deleted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let artist_id = storage
        .albums()
        .by_id(album_ids[0])
        .await
        .expect("read the album")
        .expect("the album exists")
        .artist_id;
    let _ = storage
        .albums()
        .delete_by_operator(album_ids[1])
        .await
        .expect("the operator deletes the second album");

    refresh_once(
        &storage,
        &two_album_discography(),
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;

    assert_eq!(
        vec![Some(mbid(ALBUM_RG))],
        release_groups_of(&storage, artist_id).await,
        "the deleted album is not added back",
    );
}

#[tokio::test]
async fn the_recheck_adds_back_an_album_the_scan_removed_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    let _ = storage
        .albums()
        .delete(album_ids[1])
        .await
        .expect("the scan removes the album its adoption added");

    refresh_once(
        &storage,
        &two_album_discography(),
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;

    assert_eq!(
        vec![Some(mbid(ALBUM_RG_2)), Some(mbid(ALBUM_RG))],
        release_groups_of(&storage, artist_id).await,
        "the album the scan removed again is added back",
    );
}

fn two_album_discography() -> FakeMusicMetadataProvider {
    provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]).with_release_groups(
        &mbid(ARTIST_MBID),
        vec![
            AlbumMetadata {
                mb_id: mbid(ALBUM_RG),
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("1977"),
                genres: Vec::new(),
            },
            AlbumMetadata {
                mb_id: mbid(ALBUM_RG_2),
                title: "Wish You Were Here".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("2026"),
                genres: Vec::new(),
            },
        ],
    )
}

async fn release_groups_of(storage: &Storage, artist_id: i64) -> Vec<Option<MbId>> {
    let mut groups = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("the artist's albums")
        .into_iter()
        .map(|album| album.mb_id)
        .collect::<Vec<_>>();
    groups.sort();
    groups
}

pub async fn seeded_artist_id(storage: &Storage, album_id: i64) -> i64 {
    storage
        .albums()
        .by_id(album_id)
        .await
        .expect("read the album")
        .expect("the album exists")
        .artist_id
}

async fn due_artists(storage: &Storage, now: Timestamp) -> Vec<i64> {
    storage
        .artists()
        .discography_due(now, 10)
        .await
        .expect("the artists due")
        .into_iter()
        .map(|artist| artist.id)
        .collect()
}

// An artist's new album from before the year it was added, or of a
// type its metadata profile does not allow, joins the library unmonitored.
#[tokio::test]
async fn an_artists_old_or_unwanted_new_album_joins_the_library_unmonitored() {
    const OLD_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000b1";
    const OTHER_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000b2";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")])
        .with_release_groups(
            &mbid(ARTIST_MBID),
            vec![
                AlbumMetadata {
                    mb_id: mbid(ALBUM_RG),
                    title: "Animals".to_owned(),
                    release_type: ReleaseType::Album,
                    first_release: PartialDate::parse("1977"),
                    genres: Vec::new(),
                },
                AlbumMetadata {
                    mb_id: mbid(OLD_RG),
                    title: "Before the Add".to_owned(),
                    release_type: ReleaseType::Album,
                    first_release: PartialDate::parse("1969"),
                    genres: Vec::new(),
                },
                AlbumMetadata {
                    mb_id: mbid(OTHER_RG),
                    title: "Not Wanted".to_owned(),
                    release_type: ReleaseType::Other,
                    first_release: PartialDate::parse("2026"),
                    genres: Vec::new(),
                },
            ],
        );

    refresh_once(
        &storage,
        &provider,
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;

    let added: Vec<(Option<MbId>, bool)> = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("the artist's albums")
        .into_iter()
        .filter(|album| album.mb_id.as_ref() != Some(&mbid(ALBUM_RG)))
        .map(|album| (album.mb_id, album.monitored))
        .collect();
    assert_eq!(
        vec![(Some(mbid(OLD_RG)), false), (Some(mbid(OTHER_RG)), false)],
        added,
        "an album from before the artist's add year and one of a type the profile \
             does not allow join unmonitored",
    );
}

#[tokio::test]
async fn an_album_from_earlier_in_the_year_its_artist_was_added_joins_monitored() {
    const EARLIER_THAT_YEAR_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000e1";
    const THE_YEAR_BEFORE_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000e2";
    let TestStorage { storage, dir: _dir } = storage().await;
    let placement = Placement::seed(&storage, "/music", music_quality_profile()).await;
    let profile = storage
        .metadata_profiles()
        .default_profile()
        .await
        .expect("the default profile")
        .id;
    let artist_id = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(ARTIST_MBID)),
            added_at: day("2026-09-10"),
            ..test_util::new_artist("Pink Floyd", placement, profile)
        })
        .await
        .expect("artist")
        .id;
    let listed = |rg: &str, date: &str| AlbumMetadata {
        mb_id: mbid(rg),
        title: "An Album".to_owned(),
        release_type: ReleaseType::Album,
        first_release: PartialDate::parse(date),
        genres: Vec::new(),
    };
    let provider = FakeMusicMetadataProvider::new().with_release_groups(
        &mbid(ARTIST_MBID),
        vec![
            listed(EARLIER_THAT_YEAR_RG, "2026-02-06"),
            listed(THE_YEAR_BEFORE_RG, "2025-12-31"),
        ],
    );

    super::discography::recheck_due(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;

    assert_eq!(
        vec![
            (Some(mbid(EARLIER_THAT_YEAR_RG)), true),
            (Some(mbid(THE_YEAR_BEFORE_RG)), false),
        ],
        new_releases(&storage, artist_id).await,
        "the year alone decides: an album seven months older than the artist's add is monitored, \
             one of the year before is not",
    );
}

// An artist MusicBrainz no longer knows is stamped checked with nothing
// added, so it is not due again for a week.
#[tokio::test]
async fn an_artist_musicbrainz_no_longer_knows_is_checked_with_nothing_added() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    let now = at(1_794_600_000);

    let library = RecordingLibrary::default();
    let metrics = refresh_once(&storage, &gone_provider(), &library, now).await;

    assert_eq!(
        Vec::<LibraryChange>::new(),
        library.told(),
        "a check adding nothing tells no one",
    );
    assert_eq!(
        ((1, 0, 0), vec![album_ids[0]], Vec::<i64>::new()),
        (
            (
                metrics.discographies_checked,
                metrics.albums_added,
                metrics.recheck_errored
            ),
            storage
                .albums()
                .by_artist(artist_id)
                .await
                .expect("the artist's albums")
                .into_iter()
                .map(|album| album.id)
                .collect::<Vec<_>>(),
            due_artists(&storage, now).await,
        ),
        "the check counts, adds nothing and stamps the artist",
    );
}

#[tokio::test]
async fn an_artist_over_the_release_group_limit_is_stamped_and_not_due_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    let now = at(1_794_600_000);
    let provider = gone_provider().failing(
        MusicCall::ArtistReleaseGroups,
        FakeFailure::TooManyReleaseGroups {
            listed: 1_500,
            limit: 1_000,
        },
    );

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, now).await;

    assert_eq!(
        ((1, 0, 0), vec![album_ids[0]], Vec::<i64>::new()),
        (
            (
                metrics.discographies_checked,
                metrics.albums_added,
                metrics.recheck_errored
            ),
            storage
                .albums()
                .by_artist(artist_id)
                .await
                .expect("the artist's albums")
                .into_iter()
                .map(|album| album.id)
                .collect::<Vec<_>>(),
            due_artists(&storage, now).await,
        ),
        "the check counts, adds nothing and stamps the artist",
    );
}

#[tokio::test]
async fn various_artists_is_stamped_without_asking_for_its_discography() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_candidates(&storage, &[VARIOUS_ARTISTS_MBID]).await;
    let now = at(1_794_600_000);
    let provider = gone_provider();

    super::discography::recheck_due(&storage, &provider, &NoopLibraryPublisher, now).await;

    assert_eq!(
        (0, Vec::<i64>::new()),
        (
            provider.calls(MusicCall::ArtistReleaseGroups),
            due_artists(&storage, now).await,
        ),
        "the provider is asked nothing and the artist is not due again this week",
    );
}

// A provider failure leaves the artist unchecked, so the next tick reads it
// again.
#[tokio::test]
async fn a_provider_failure_leaves_the_artist_due() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
    let now = at(1_794_600_000);

    let metrics = refresh_once(
        &storage,
        &unreachable_provider(),
        &NoopLibraryPublisher,
        now,
    )
    .await;

    assert_eq!(
        ((0, 1), vec![artist_id]),
        (
            (metrics.discographies_checked, metrics.recheck_errored),
            due_artists(&storage, now).await,
        ),
        "the failed check is counted and the artist stays due",
    );
}

#[tokio::test]
async fn a_release_group_another_artist_holds_stays_with_that_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let artist = storage
        .artists()
        .by_id(seeded_artist_id(&storage, album_ids[0]).await)
        .await
        .expect("read the artist")
        .expect("the artist exists");
    let other = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(OTHER_ARTIST_MBID)),
            sort_name: "Waters, Roger".to_owned(),
            added_at: at(2),
            ..test_util::new_artist(
                "Roger Waters",
                Placement {
                    root_folder_id: artist.root_folder_id,
                    quality_profile_id: artist.quality_profile_id,
                },
                artist.metadata_profile_id,
            )
        })
        .await
        .expect("the other artist");
    let shared = storage
        .albums()
        .create(&NewAlbum {
            artist_id: other.id,
            mb_id: Some(mbid(ALBUM_RG_2)),
            title: "The Wall".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(100)),
            monitored: false,
        })
        .await
        .expect("the other artist's album");
    let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")])
        .with_release_groups(
            &mbid(ARTIST_MBID),
            vec![AlbumMetadata {
                mb_id: mbid(ALBUM_RG_2),
                title: "The Wall".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("2026"),
                genres: Vec::new(),
            }],
        );

    let metrics = refresh_once(
        &storage,
        &provider,
        &NoopLibraryPublisher,
        at(1_794_600_000),
    )
    .await;

    assert_eq!(
        (0, Some(other.id)),
        (
            metrics.albums_added,
            storage
                .albums()
                .by_id(shared.id)
                .await
                .expect("read the shared album")
                .map(|album| album.artist_id),
        ),
        "the group stays the other artist's album and nothing is added",
    );
}

// Acceptance: a SECOND tick over an already-populated album is a no-op — only
// track-less albums are candidates, so no duplicate rows and nothing
// considered.
#[tokio::test]
async fn second_tick_does_not_repopulate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A"), track(1, 2, "B")]);

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    assert_eq!(2, first.tracks_created, "first tick populates");

    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    assert_eq!(
        0, second.considered,
        "the populated album is not reconsidered"
    );
    assert_eq!(0, second.tracks_created, "no duplicate tracks");
    assert_eq!(
        2,
        storage
            .tracks()
            .by_album(album_ids[0])
            .await
            .expect("tracks")
            .len(),
        "still exactly two tracks after the second tick",
    );
}

// Acceptance: an UNMONITORED album is never populated (the search loop's
// monitored gate carries to track population).
#[tokio::test]
async fn unmonitored_album_is_not_populated() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
    let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]);

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        0, metrics.considered,
        "an unmonitored album is not a candidate"
    );
    assert_eq!(0, metrics.tracks_created, "nothing populated");
    assert!(
        storage
            .tracks()
            .by_album(album_ids[0])
            .await
            .expect("tracks")
            .is_empty(),
        "the unmonitored album stays track-less",
    );
}

// Fail-closed: an empty provider track list is not an error and fabricates no
// tracks — the album is left track-less for a later tick to retry, never a
// partial/fabricated list, never an abort.
#[tokio::test]
async fn empty_provider_list_fabricates_no_tracks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    // An empty provider yields an empty `album_tracks` list for the album's
    // release group — the "provider knows nothing yet" path.
    let provider = FakeMusicMetadataProvider::new();

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(1, metrics.considered, "the album is still a candidate");
    assert_eq!(0, metrics.populated, "no tracks to populate");
    assert_eq!(0, metrics.tracks_created);
    assert_eq!(0, metrics.errored, "an empty list is not an error");
    assert_eq!(
        1, metrics.awaiting_tracklist,
        "the album is counted as awaiting its tracklist"
    );
    assert!(
        storage
            .tracks()
            .by_album(album_ids[0])
            .await
            .expect("tracks")
            .is_empty(),
        "no tracks fabricated from an empty provider list",
    );
}

// The walk never writes `last_search_at`: that stamp is the search loop's
// recheck throttle, and a refresh tick runs every `rss_sync_secs`, far
// inside the search loop's re-search floor.
#[tokio::test]
async fn tick_leaves_the_search_stamp_untouched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_one_artist(&storage).await;
    storage
        .artists()
        .mark_searched(artist_id, at(1_000))
        .await
        .expect("stamp a prior search");
    let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]);

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    assert_eq!(1, metrics.populated, "the tick walked the artist");

    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("query")
        .expect("the artist");
    assert_eq!(
        Some(at(1_000)),
        artist.last_search_at,
        "the artist keeps the stamp its last search wrote",
    );
}

// With no cursor of its own, the walk stays fair because one tick reaches
// every monitored artist: the search stamps order the walk, never bound it.
#[tokio::test]
async fn tick_populates_every_artist_whatever_their_search_stamps() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mbids = [
        ARTIST_MBID,
        "a74b1b7f-71a5-4011-9441-d0b5e4122711",
        "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d",
    ];
    let release_groups = [ALBUM_RG, ALBUM_RG_2, "a1b2c3d4-0000-4000-8000-000000000003"];
    let artist_ids = seed_candidates(&storage, &mbids).await;
    // Never searched, searched early, searched late: first, middle and last
    // in the walk order.
    for (artist_id, searched_at) in [(artist_ids[1], at(1_000)), (artist_ids[2], at(9_999))] {
        storage
            .artists()
            .mark_searched(artist_id, searched_at)
            .await
            .expect("stamp a search");
    }
    let mut provider = FakeMusicMetadataProvider::new();
    let mut album_ids = Vec::new();
    for (artist_id, rg) in artist_ids.iter().zip(release_groups) {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: *artist_id,
                mb_id: Some(mbid(rg)),
                title: format!("Album {rg}"),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("album");
        album_ids.push(album.id);
        provider = provider.with_tracks(&mbid(rg), vec![track(1, 1, "A")]);
    }

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    // The provider lists no release group for these artists, so each
    // re-check marks the artist's one album left out.
    assert_eq!(
        TickMetrics {
            considered: 3,
            populated: 3,
            tracks_created: 3,
            judged: 3,
            discographies_checked: 3,
            albums_noted: 3,
            ..TickMetrics::default()
        },
        metrics,
        "one tick populates the track-less album of every monitored artist",
    );
    for album_id in album_ids {
        assert_eq!(
            1,
            storage
                .tracks()
                .by_album(album_id)
                .await
                .expect("tracks")
                .len(),
            "every artist's album carries its track after the tick",
        );
    }
}

// An album with NO release-group mb_id cannot be populated (there is nothing
// to query MusicBrainz with) — skipped, not considered, not errored.
#[tokio::test]
async fn album_without_release_group_mbid_is_skipped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Seed an artist + an album with a NULL mb_id directly (the add path
    // always sets one, but a migrated/edited row may not).
    let placement = Placement::seed(&storage, "/music", music_quality_profile()).await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata")
        .first()
        .expect("seeded")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(ARTIST_MBID)),
            added_at: at(2),
            ..test_util::new_artist("Pink Floyd", placement, metadata)
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: "No RG".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let provider = provider_with_album_tracks(ALBUM_RG_2, vec![track(1, 1, "A")]);
    storage
        .artists()
        .mark_discography_checked(artist.id, at(10_000))
        .await
        .expect("the discography is current");

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        0, metrics.considered,
        "a mb_id-less album cannot be queried"
    );
    assert!(
        storage
            .tracks()
            .by_album(album.id)
            .await
            .expect("tracks")
            .is_empty(),
    );
}

// Two albums that share a MusicBrainz recording each hold their own track
// for it. Track identity is the album slot; a recording id already stored on
// one album must not keep it off another.
#[tokio::test]
async fn two_albums_sharing_a_recording_both_get_the_full_tracklist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(
            &mbid(ALBUM_RG),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        )
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Breathe", REC_2),
                recorded(1, 2, "Time", REC_3),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "Breathe", Some(REC_2)),
            ],
            vec![
                slot(1, 1, "Breathe", Some(REC_2)),
                slot(1, 2, "Time", Some(REC_3)),
            ],
        ),
        (
            tracklist(&storage, album_ids[0]).await,
            tracklist(&storage, album_ids[1]).await,
        ),
        "both albums hold the full provider tracklist, the shared recording included",
    );
}

// Repair: an album that lost a slot to the old recording UNIQUE (its
// recording already sat on another album) is refilled on one tick and then
// stamped, so the next tick does not revisit it.
#[tokio::test]
async fn a_gapped_album_is_refilled_once_then_left_alone() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await;
    store_tracks(
        &storage,
        album_ids[1],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
                recorded(1, 3, "Time", REC_3),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let refilled = tracklist(&storage, album_ids[1]).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "Breathe", Some(REC_2)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            0,
        ),
        (refilled, second.considered),
        "the first tick fills the missing slot; the second considers no album",
    );
}

// Agreement check: an album whose stored recordings conflict with the
// provider's (a different release was picked) is examined once, left
// untouched, and stamped so it is not re-fetched every tick.
#[tokio::test]
async fn refill_skips_an_album_whose_tracklist_disagrees_with_the_provider() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Other 1", NEW_1),
            recorded(1, 2, "Other 2", NEW_2),
            recorded(1, 3, "Other 3", NEW_3),
        ],
    );

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let after = tracklist(&storage, album_ids[0]).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            1,
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            0,
        ),
        (first.considered, after, second.considered),
        "a disagreeing album is examined once, gains no rows, and is not reconsidered",
    );
}

// Fill rule: a slot past the album's highest stored track whose recording
// no album holds is never added — only the inserts the old UNIQUE rejected,
// or internal holes, are filled.
#[tokio::test]
async fn refill_never_extends_an_album_with_unknown_recordings() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 2, "Breathe", REC_2)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "Breathe", REC_2),
            recorded(1, 3, "Bonus", NEW_3),
        ],
    );

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let after = tracklist(&storage, album_ids[0]).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            1,
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "Breathe", Some(REC_2)),
            ],
            0,
        ),
        (first.considered, after, second.considered),
        "the album is examined and stamped but never gains the never-held trailing track",
    );
}

// Fill rule: a hole below the disc's highest stored track is filled even
// when its recording is held by no album.
#[tokio::test]
async fn refill_fills_an_internal_hole_with_an_unknown_recording() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "On the Run", NEW_2),
            recorded(1, 3, "Time", REC_3),
        ],
    );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        vec![
            slot(1, 1, "Speak to Me", Some(REC_1)),
            slot(1, 2, "On the Run", Some(NEW_2)),
            slot(1, 3, "Time", Some(REC_3)),
        ],
        tracklist(&storage, album_ids[0]).await,
        "the internal hole is filled with the provider's track",
    );
}

// Re-link: a second album's file is recorded on the first album's track for
// the shared recording. Refilling the second album moves that surplus file
// (it sits in the second album's folder) onto the new track; the first
// album's own file stays.
#[tokio::test]
async fn refill_adopts_the_surplus_file_in_the_albums_folder() {
    const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
    const SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
    store_file(&storage, shared, OWN_FILE).await;
    store_file(&storage, shared, SURPLUS_FILE).await;
    let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
    store_file(
        &storage,
        intro,
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (vec![SURPLUS_FILE.to_owned()], vec![OWN_FILE.to_owned()]),
        (
            slot_file_paths(&storage, album_ids[1], 1, 2).await,
            file_paths(&storage, shared).await,
        ),
        "the refilled slot adopts the surplus file from its own folder and the \
             original track keeps its own file",
    );
}

// Re-link guard: when more than one surplus file for the recording sits in
// the album's folder, which one belongs to the new slot is ambiguous — the
// slot is still filled, but every file stays where it is.
#[tokio::test]
async fn refill_leaves_an_ambiguous_surplus_file_in_place() {
    const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
    const SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
    const SECOND_SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe (Alt).flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
    store_file(&storage, shared, OWN_FILE).await;
    store_file(&storage, shared, SURPLUS_FILE).await;
    store_file(&storage, shared, SECOND_SURPLUS_FILE).await;
    let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
    store_file(
        &storage,
        intro,
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "Breathe", Some(REC_2)),
            ],
            Vec::<String>::new(),
            vec![
                OWN_FILE.to_owned(),
                SURPLUS_FILE.to_owned(),
                SECOND_SURPLUS_FILE.to_owned(),
            ],
        ),
        (
            tracklist(&storage, album_ids[1]).await,
            slot_file_paths(&storage, album_ids[1], 1, 2).await,
            file_paths(&storage, shared).await,
        ),
        "the slot is filled but neither ambiguous surplus file moves",
    );
}

// The refill reaches an unmonitored album that already holds tracks (repair
// of existing data), while a track-less unmonitored album is still never
// populated. The walk covers monitored artists only, so a third, monitored
// album keeps this artist in it.
#[tokio::test]
async fn unmonitored_album_with_tracks_is_refilled_but_trackless_is_not() {
    const MONITORED_RG: &str = "a1b2c3d4-0000-4000-8000-000000000003";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(
        &storage,
        &[(ALBUM_RG, false), (ALBUM_RG_2, false), (MONITORED_RG, true)],
    )
    .await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(
            &mbid(ALBUM_RG),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "On the Run", NEW_2),
                recorded(1, 3, "Time", REC_3),
            ],
        )
        .with_tracks(&mbid(ALBUM_RG_2), vec![recorded(1, 1, "Money", REC_4)]);

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "On the Run", Some(NEW_2)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            Vec::<Slot>::new(),
        ),
        (
            tracklist(&storage, album_ids[0]).await,
            tracklist(&storage, album_ids[1]).await,
        ),
        "the unmonitored album with tracks is refilled; the track-less one stays empty",
    );
}

// Neither an empty provider tracklist nor a provider error stamps the album:
// it stays a candidate and is refilled once the provider answers.
#[tokio::test]
async fn empty_provider_list_and_provider_error_leave_the_album_unstamped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let answering = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "On the Run", NEW_2),
            recorded(1, 3, "Time", REC_3),
        ],
    );

    let empty = refresh_once(
        &storage,
        &FakeMusicMetadataProvider::new(),
        &NoopLibraryPublisher,
        at(10_000),
    )
    .await;
    let errored = refresh_once(
        &storage,
        &unreachable_provider(),
        &NoopLibraryPublisher,
        at(20_000),
    )
    .await;
    refresh_once(&storage, &answering, &NoopLibraryPublisher, at(30_000)).await;

    assert_eq!(
        (
            1,
            1,
            1,
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "On the Run", Some(NEW_2)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
        ),
        (
            empty.considered,
            empty.awaiting_tracklist,
            errored.considered,
            tracklist(&storage, album_ids[0]).await,
        ),
        "the album is reconsidered after an empty list and after an error, then refilled",
    );
}

// The fill is atomic: a write failing mid-album leaves no partial rows and no
// stamp, and the next tick completes it.
#[tokio::test]
async fn a_failed_fill_writes_nothing_and_retries_next_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 4, "Money", REC_4)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "On the Run", NEW_2),
            recorded(1, 3, "Time", NEW_3),
            recorded(1, 4, "Money", REC_4),
        ],
    );
    fail_inserts_matching(&storage, "tracks", "track_number", 3).await;

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let after_failure = tracklist(&storage, album_ids[0]).await;
    clear_insert_fault(&storage, "tracks").await;
    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 4, "Money", Some(REC_4)),
            ],
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "On the Run", Some(NEW_2)),
                slot(1, 3, "Time", Some(NEW_3)),
                slot(1, 4, "Money", Some(REC_4)),
            ],
        ),
        (after_failure, tracklist(&storage, album_ids[0]).await),
        "the failed fill writes no row, and the retry fills both holes",
    );
}

// A hole is never filled with a recording the album already holds as often
// as the provider lists it: the provider moved that recording, and a second
// copy would duplicate a track.
#[tokio::test]
async fn refill_never_duplicates_a_recording_the_album_already_holds() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            track(1, 1, "Speak to Me"),
            recorded(1, 2, "Speak to Me (Reprise)", REC_1),
            recorded(1, 3, "Time", REC_3),
        ],
    );

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let after = tracklist(&storage, album_ids[0]).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            0,
            0,
        ),
        (after, first.tracks_created, second.considered),
        "the hole stays open rather than take a second copy of a held recording, and \
             the examined album is stamped",
    );
}

// A release can carry one recording twice (a mixed and an unmixed disc): a
// hole the provider fills with a recording it lists more often than the
// album holds it is filled.
#[tokio::test]
async fn refill_fills_a_hole_with_a_recording_the_release_repeats() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "Speak to Me (Unmixed)", REC_1),
            recorded(1, 3, "Time", REC_3),
        ],
    );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        vec![
            slot(1, 1, "Speak to Me", Some(REC_1)),
            slot(1, 2, "Speak to Me (Unmixed)", Some(REC_1)),
            slot(1, 3, "Time", Some(REC_3)),
        ],
        tracklist(&storage, album_ids[0]).await,
        "the release's repeat of a recording fills its own slot",
    );
}

// Agreement also covers the disc layout: an album whose disc numbers differ
// from the provider's is a different release — stamped, never filled.
#[tokio::test]
async fn refill_skips_when_the_disc_layout_differs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "On the Run", NEW_2),
            recorded(1, 3, "Time", REC_3),
            recorded(2, 1, "Bonus", NEW_3),
        ],
    );

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            1,
            0,
        ),
        (
            tracklist(&storage, album_ids[0]).await,
            first.mismatched,
            second.considered,
        ),
        "a provider listing an extra disc leaves the album untouched and stamped",
    );
}

// Agreement also needs every disc the provider lists to reach the stored
// numbering: a shorter disc is a different release — stamped, never filled.
#[tokio::test]
async fn refill_skips_when_a_disc_is_shorter_than_the_stored_numbering() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Breathe", REC_2), (1, 4, "Money", REC_4)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Breathe", REC_2),
            recorded(1, 2, "Other 1", NEW_1),
            recorded(1, 3, "Other 2", NEW_2),
        ],
    );

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Breathe", Some(REC_2)),
                slot(1, 4, "Money", Some(REC_4)),
            ],
            1,
            0,
        ),
        (
            tracklist(&storage, album_ids[0]).await,
            first.mismatched,
            second.considered,
        ),
        "a provider disc shorter than the stored numbering leaves the album untouched \
             and stamped",
    );
}

// MusicBrainz merges duplicate recordings, so a stored recording id can be
// gone from the provider's tracklist. The same title (ignoring case) within
// three seconds is the same track, and the album is still refilled.
#[tokio::test]
async fn refill_accepts_a_merged_recording_by_title_and_duration() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            TrackMetadata {
                duration_ms: Some(202_500),
                ..recorded(1, 1, "SPEAK TO ME", NEW_1)
            },
            recorded(1, 2, "On the Run", NEW_2),
            recorded(1, 3, "Time", REC_3),
        ],
    );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        vec![
            slot(1, 1, "Speak to Me", Some(REC_1)),
            slot(1, 2, "On the Run", Some(NEW_2)),
            slot(1, 3, "Time", Some(REC_3)),
        ],
        tracklist(&storage, album_ids[0]).await,
        "a merged recording counts as agreement, the hole is filled and the stored \
             track is left as it is",
    );
}

// Extending an album past its highest stored track needs folder evidence
// even when another album holds the recording: the provider's release can
// be longer than the one the album's files came from.
#[tokio::test]
async fn refill_needs_folder_evidence_to_extend_an_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await;
    let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
    store_file(
        &storage,
        intro,
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (vec![slot(1, 1, "Speak to Me", Some(REC_1))], 0),
        (tracklist(&storage, album_ids[1]).await, second.considered),
        "a recording another album holds does not extend an album whose folder holds \
             no file of it; the album is stamped all the same",
    );
}

// Re-link guard: a surplus file whose name states another track number is
// neither evidence for the slot nor taken over by it.
#[tokio::test]
async fn refill_neither_extends_nor_adopts_on_a_file_named_for_another_track() {
    const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
    const MISNAMED_FILE: &str =
        "/music/Pink Floyd/Album B/Pink Floyd - Album B - 05 - Breathe.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
    store_file(&storage, shared, OWN_FILE).await;
    store_file(&storage, shared, MISNAMED_FILE).await;
    let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
    store_file(
        &storage,
        intro,
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        );

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            vec![slot(1, 1, "Speak to Me", Some(REC_1))],
            vec![OWN_FILE.to_owned(), MISNAMED_FILE.to_owned()],
            0,
        ),
        (
            tracklist(&storage, album_ids[1]).await,
            file_paths(&storage, shared).await,
            metrics.relinked,
        ),
        "a file named for track 5 proves nothing about track 2: the album is not \
             extended and the file stays where it is",
    );
}

// Re-link guard: a folder where another album owns a file is no album's
// exclusive home, so its surplus files prove nothing and move nowhere.
#[tokio::test]
async fn refill_ignores_surplus_files_in_a_folder_another_album_shares() {
    const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
    const SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
    const THIRD_RG: &str = "a1b2c3d4-0000-4000-8000-000000000003";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(
        &storage,
        &[(ALBUM_RG, true), (ALBUM_RG_2, true), (THIRD_RG, true)],
    )
    .await;
    let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
    store_file(&storage, shared, OWN_FILE).await;
    store_file(&storage, shared, SURPLUS_FILE).await;
    let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
    store_file(
        &storage,
        intro,
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
    )
    .await;
    let lodger = store_tracks(&storage, album_ids[2], &[(1, 1, "Money", REC_4)]).await[0];
    store_file(&storage, lodger, "/music/Pink Floyd/Album B/06 Money.flac").await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        )
        .with_tracks(&mbid(THIRD_RG), vec![recorded(1, 1, "Money", REC_4)]);

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            vec![slot(1, 1, "Speak to Me", Some(REC_1))],
            vec![OWN_FILE.to_owned(), SURPLUS_FILE.to_owned()],
        ),
        (
            tracklist(&storage, album_ids[1]).await,
            file_paths(&storage, shared).await,
        ),
        "a surplus file in a folder two albums share neither extends the album nor moves",
    );
}

// The repeated-recording release: one recording on both discs, and the
// files in the album's folder name the disc they belong to. A file
// named for disc 1, or naming no disc, is refused for the disc-2 slot.
#[tokio::test]
async fn refill_refuses_a_repeated_recordings_file_named_for_the_other_disc() {
    const OWN_FILE: &str = "/music/Pink Floyd/Album A/03 Centuries.flac";

    let mut outcomes = Vec::new();
    for stray in [
        "/music/Pink Floyd/Album B/1-03 Centuries (copy).flac",
        "/music/Pink Floyd/Album B/03 Centuries.flac",
    ] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let elsewhere =
            store_tracks(&storage, album_ids[0], &[(1, 1, "Centuries", REC_3)]).await[0];
        store_file(&storage, elsewhere, OWN_FILE).await;
        store_file(&storage, elsewhere, stray).await;
        store_repeated_recording_album::<0>(&storage, album_ids[1], None).await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Centuries", REC_3)])
            .with_tracks(&mbid(ALBUM_RG_2), repeated_recording_tracklist());

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        outcomes.push((
            slot_file_paths(&storage, album_ids[1], 2, 3).await,
            file_paths(&storage, elsewhere).await,
            metrics.relinked,
        ));
    }

    let kept = |stray: &str| (Vec::new(), vec![OWN_FILE.to_owned(), stray.to_owned()], 0);
    assert_eq!(
        vec![
            kept("/music/Pink Floyd/Album B/1-03 Centuries (copy).flac"),
            kept("/music/Pink Floyd/Album B/03 Centuries.flac"),
        ],
        outcomes,
        "the disc-2 hole is filled, but neither a file named for disc 1 nor one naming \
             no disc moves onto it",
    );
}

// The repeated-recording release with both files on the album's own disc-1
// track: the disc-2 file leaves it for the disc-2 slot, and the disc-1 file
// stays.
#[tokio::test]
async fn refill_moves_a_repeated_recordings_file_to_the_disc_its_name_states() {
    const DISC_TWO_FILE: &str = "/music/Pink Floyd/Album B/2-03 Centuries.flac";
    const DISC_ONE_FILE: &str = "/music/Pink Floyd/Album B/1-03 Centuries.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_repeated_recording_album(&storage, album_ids[0], Some([DISC_TWO_FILE, DISC_ONE_FILE]))
        .await;
    let provider = provider_with_recordings(ALBUM_RG, repeated_recording_tracklist());

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            vec![DISC_ONE_FILE.to_owned()],
            vec![DISC_TWO_FILE.to_owned()],
            1,
        ),
        (
            slot_file_paths(&storage, album_ids[0], 1, 3).await,
            slot_file_paths(&storage, album_ids[0], 2, 3).await,
            metrics.relinked,
        ),
        "the file named 2-03 moves to disc 2 while its track keeps the file named 1-03",
    );
}

// Re-link guard: a file whose name states no slot cannot name the missing
// one, so an internal hole is filled without it.
#[tokio::test]
async fn refill_does_not_adopt_a_file_whose_name_states_no_slot() {
    const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
    const UNNUMBERED_FILE: &str = "/music/Pink Floyd/Album B/Breathe.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
    store_file(&storage, shared, OWN_FILE).await;
    store_file(&storage, shared, UNNUMBERED_FILE).await;
    let tracks = store_tracks(
        &storage,
        album_ids[1],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    for (track_id, path) in tracks.iter().zip([
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        "/music/Pink Floyd/Album B/03 Time.flac",
    ]) {
        store_file(&storage, *track_id, path).await;
    }
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
                recorded(1, 3, "Time", REC_3),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            Vec::<String>::new(),
            vec![OWN_FILE.to_owned(), UNNUMBERED_FILE.to_owned()],
        ),
        (
            slot_file_paths(&storage, album_ids[1], 1, 2).await,
            file_paths(&storage, shared).await,
        ),
        "the hole is filled but a file naming no track number stays where it is",
    );
}

// A file naming the missing slot is not taken from one of the album's own
// tracks that has no other file: that track would be left empty.
#[tokio::test]
async fn refill_never_takes_the_only_file_of_the_albums_own_track() {
    const MISFILED: &str = "/music/Pink Floyd/Album B/2-03 Centuries.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_repeated_recording_album(&storage, album_ids[0], Some([MISFILED])).await;
    let provider = provider_with_recordings(ALBUM_RG, repeated_recording_tracklist());

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (vec![MISFILED.to_owned()], Vec::<String>::new(), 0),
        (
            slot_file_paths(&storage, album_ids[0], 1, 3).await,
            slot_file_paths(&storage, album_ids[0], 2, 3).await,
            metrics.relinked,
        ),
        "the disc-1 track keeps its only file even though the file names disc 2",
    );
}

// A multi-disc album that lists the recording once: the disc is implied, so
// a file naming only the track number is taken over.
#[tokio::test]
async fn refill_adopts_by_track_number_when_a_multi_disc_album_lists_the_recording_once() {
    const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
    const SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/Pink Floyd - Album B - 02 - Breathe.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
    store_file(&storage, shared, OWN_FILE).await;
    store_file(&storage, shared, SURPLUS_FILE).await;
    let tracks = store_tracks(
        &storage,
        album_ids[1],
        &[
            (1, 1, "Speak to Me", REC_1),
            (2, 1, "Time", REC_3),
            (2, 3, "Money", REC_4),
        ],
    )
    .await;
    for (track_id, path) in tracks.iter().zip([
        "/music/Pink Floyd/Album B/1-01 Speak to Me.flac",
        "/music/Pink Floyd/Album B/2-01 Time.flac",
        "/music/Pink Floyd/Album B/2-03 Money.flac",
    ]) {
        store_file(&storage, *track_id, path).await;
    }
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(2, 1, "Time", REC_3),
                recorded(2, 2, "Breathe", REC_2),
                recorded(2, 3, "Money", REC_4),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        vec![SURPLUS_FILE.to_owned()],
        slot_file_paths(&storage, album_ids[1], 2, 2).await,
        "the only disc listing the recording is the file's disc",
    );
}

// Repair of a foreign own file: this album's file is recorded as the only
// file of another album's track. The file sits in this album's folder and
// names the missing slot, and the other album's own home folder is
// elsewhere, so the new track takes it and the other album's track is left
// without a file — honestly wanted.
#[tokio::test]
async fn refill_takes_back_the_only_file_another_albums_track_borrowed() {
    const BORROWED_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let borrower_tracks = store_tracks(
        &storage,
        album_ids[0],
        &[
            (1, 1, "Breathe", REC_2),
            (1, 2, "Us and Them", NEW_1),
            (1, 3, "Any Colour You Like", NEW_2),
        ],
    )
    .await;
    for (track_id, path) in borrower_tracks.iter().zip([
        BORROWED_FILE,
        "/music/Pink Floyd/Album A/02 Us and Them.flac",
        "/music/Pink Floyd/Album A/03 Any Colour You Like.flac",
    ]) {
        store_file(&storage, *track_id, path).await;
    }
    let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
    store_file(
        &storage,
        intro,
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(
            &mbid(ALBUM_RG),
            vec![
                recorded(1, 1, "Breathe", REC_2),
                recorded(1, 2, "Us and Them", NEW_1),
                recorded(1, 3, "Any Colour You Like", NEW_2),
            ],
        )
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        );

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (vec![BORROWED_FILE.to_owned()], Vec::<String>::new(), 1),
        (
            slot_file_paths(&storage, album_ids[1], 1, 2).await,
            file_paths(&storage, borrower_tracks[0]).await,
            metrics.relinked,
        ),
        "the borrowed file returns to its album's new slot and the borrowing track is \
             left without a file",
    );
}

// This album's file is recorded on another album's track, and that file is
// the other album's only one: its claim to this folder rests on the very file
// being moved, so the file comes home and the other album's track is left
// without a file.
#[tokio::test]
async fn refill_takes_back_a_borrowed_file_that_is_its_albums_only_file() {
    const BORROWED_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let borrower_tracks = store_tracks(
        &storage,
        album_ids[0],
        &[
            (1, 1, "Breathe", REC_2),
            (1, 2, "Us and Them", NEW_1),
            (1, 3, "Any Colour You Like", NEW_2),
        ],
    )
    .await;
    store_file(&storage, borrower_tracks[0], BORROWED_FILE).await;
    let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
    store_file(
        &storage,
        intro,
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(
            &mbid(ALBUM_RG),
            vec![
                recorded(1, 1, "Breathe", REC_2),
                recorded(1, 2, "Us and Them", NEW_1),
                recorded(1, 3, "Any Colour You Like", NEW_2),
            ],
        )
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
            ],
        );

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (vec![BORROWED_FILE.to_owned()], Vec::<String>::new(), 1),
        (
            slot_file_paths(&storage, album_ids[1], 1, 2).await,
            file_paths(&storage, borrower_tracks[0]).await,
            metrics.relinked,
        ),
        "the other album's only file returns to this album's new slot and its track is \
             left without a file",
    );
}

// Every own file another album keeps in this folder names a slot this album
// is missing, so the plan moves them all: the other album's claim to the
// folder rests only on the files moved out of it. Each file comes home — the
// hole's and the extension's — and the other album's tracks are left
// without files.
#[tokio::test]
async fn refill_takes_back_every_file_when_their_album_keeps_nothing_else_there() {
    const BORROWED_BREATHE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
    const BORROWED_MONEY: &str = "/music/Pink Floyd/Album B/04 Money.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let borrower_tracks =
        store_ep_holding(&storage, album_ids[0], [BORROWED_BREATHE, BORROWED_MONEY]).await;
    store_album_missing_breathe_and_money(&storage, album_ids[1]).await;

    let metrics = refresh_once(
        &storage,
        &ep_and_album_provider(),
        &NoopLibraryPublisher,
        at(10_000),
    )
    .await;

    assert_eq!(
        (
            vec![BORROWED_BREATHE.to_owned()],
            vec![BORROWED_MONEY.to_owned()],
            (Vec::<String>::new(), Vec::<String>::new()),
            2,
        ),
        (
            slot_file_paths(&storage, album_ids[1], 1, 2).await,
            slot_file_paths(&storage, album_ids[1], 1, 4).await,
            (
                file_paths(&storage, borrower_tracks[0]).await,
                file_paths(&storage, borrower_tracks[1]).await,
            ),
            metrics.relinked,
        ),
        "both files come home and the EP is left without files",
    );
}

// An EP that keeps another own file in this album's folder — one no slot
// of this album takes — is at home there in its own right, so the folder
// is genuinely shared: none of the EP's files is taken, nor counted as
// evidence. The hole is filled without a file.
#[tokio::test]
async fn refill_never_takes_a_file_from_an_album_that_keeps_another_file_there() {
    const EP_BREATHE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
    const EP_MONEY: &str = "/music/Pink Floyd/Album B/Money.flac";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let ep_tracks = store_ep_holding(&storage, album_ids[0], [EP_BREATHE, EP_MONEY]).await;
    store_album_missing_breathe_and_money(&storage, album_ids[1]).await;

    let metrics = refresh_once(
        &storage,
        &ep_and_album_provider(),
        &NoopLibraryPublisher,
        at(10_000),
    )
    .await;

    assert_eq!(
        (
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "Breathe", Some(REC_2)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            Vec::<String>::new(),
            (vec![EP_BREATHE.to_owned()], vec![EP_MONEY.to_owned()]),
            0,
        ),
        (
            tracklist(&storage, album_ids[1]).await,
            slot_file_paths(&storage, album_ids[1], 1, 2).await,
            (
                file_paths(&storage, ep_tracks[0]).await,
                file_paths(&storage, ep_tracks[1]).await,
            ),
            metrics.relinked,
        ),
        "the EP keeps both files; the album's hole is filled without one and its slot \
             past the highest track is left out",
    );
}

// Every file naming the slot counts, even one the album may not take: here
// the album's own disc-1 track's only file and another album's file both
// name disc 2 track 3. Which belongs there is ambiguous, so the slot is
// filled and neither file moves.
#[tokio::test]
async fn refill_adopts_nothing_when_a_file_it_may_not_take_also_names_the_slot() {
    const OWN_ONLY_FILE: &str = "/music/Pink Floyd/Album B/2-03 Centuries.flac";
    const OTHER_ALBUMS_FILE: &str = "/music/Pink Floyd/Album B/2-03 Centuries (Album A).flac";
    const OTHER_REC: &str = "33333333-3333-4333-8333-000000000001";

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let other_tracks = store_tracks(
        &storage,
        album_ids[0],
        &[
            (1, 1, "Centuries", REC_3),
            (1, 2, "Intro", NEW_3),
            (1, 3, "Outro", OTHER_REC),
        ],
    )
    .await;
    for (track_id, path) in other_tracks.iter().zip([
        OTHER_ALBUMS_FILE,
        "/music/Pink Floyd/Album A/02 Intro.flac",
        "/music/Pink Floyd/Album A/03 Outro.flac",
    ]) {
        store_file(&storage, *track_id, path).await;
    }
    store_repeated_recording_album(&storage, album_ids[1], Some([OWN_ONLY_FILE])).await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(
            &mbid(ALBUM_RG),
            vec![
                recorded(1, 1, "Centuries", REC_3),
                recorded(1, 2, "Intro", NEW_3),
                recorded(1, 3, "Outro", OTHER_REC),
            ],
        )
        .with_tracks(&mbid(ALBUM_RG_2), repeated_recording_tracklist());

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            Vec::<String>::new(),
            vec![OWN_ONLY_FILE.to_owned()],
            vec![OTHER_ALBUMS_FILE.to_owned()],
            0,
        ),
        (
            slot_file_paths(&storage, album_ids[1], 2, 3).await,
            slot_file_paths(&storage, album_ids[1], 1, 3).await,
            file_paths(&storage, other_tracks[0]).await,
            metrics.relinked,
        ),
        "two files name the slot, so it is filled without either",
    );
}

#[tokio::test]
async fn an_album_holding_tracks_whose_release_group_is_gone_is_never_fetched_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(&storage, album_ids[0], &[(1, 1, "Speak to Me", REC_1)]).await;
    let provider = gone_provider();

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
    let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;
    let next_week = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_WEEK).await;

    assert_eq!(
        ((1, 0), 0, (1, 0)),
        (
            (first.not_found, first.errored),
            next_tick.considered,
            (next_week.discographies_checked, next_week.considered),
        ),
        "the album is stamped for good, whatever its artist's weekly re-check",
    );
}

#[tokio::test]
async fn a_track_less_album_that_is_not_found_is_not_fetched_on_the_next_tick() {
    const LOST_RG: &str = "5f0c1b7e-9d34-4a52-8e61-0d2f6b9a1435";
    let capture = crate::acquire::shared::test::capture();
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_artist(&storage, &[(LOST_RG, true)]).await;
    let provider = gone_provider();

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
    let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;

    let log = capture.text();
    let levels: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(LOST_RG))
        .filter_map(|line| {
            ["WARN", "INFO"]
                .into_iter()
                .find(|level| line.contains(level))
        })
        .collect();
    assert_eq!(
        ((1, 0), 0, 1, vec!["INFO"]),
        (
            (first.not_found, first.errored),
            next_tick.considered,
            provider.calls(MusicCall::AlbumTracks),
            levels,
        ),
        "one fetch, counted as not found and logged once",
    );
}

#[tokio::test]
async fn a_track_less_album_that_was_not_found_fills_after_the_weekly_recheck() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let provider = provider_with_album_tracks(
        ALBUM_RG,
        vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
    )
    .failing_first(MusicCall::AlbumTracks, FakeFailure::NotFound, 1);

    refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
    let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;
    refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_WEEK).await;

    assert_eq!(
        (
            0,
            vec![
                slot(1, 1, "Pigs on the Wing 1", None),
                slot(1, 2, "Dogs", None),
            ],
        ),
        (
            next_tick.considered,
            tracklist(&storage, album_ids[0]).await
        ),
        "the album waits for its artist's re-check, then fills from the restored entry",
    );
}

#[tokio::test]
async fn an_artist_over_the_release_group_limit_gets_its_lost_album_tried_once_a_week() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let provider = gone_provider().failing(
        MusicCall::ArtistReleaseGroups,
        FakeFailure::TooManyReleaseGroups {
            listed: 1_500,
            limit: 1_000,
        },
    );

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
    let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;
    let next_week = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_WEEK).await;

    assert_eq!(
        [1, 0, 1],
        [first, next_tick, next_week].map(|tick| tick.not_found),
        "the refused re-check is still the album's weekly turn",
    );
}

#[tokio::test]
async fn a_track_less_album_the_provider_could_not_answer_for_is_fetched_on_the_next_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "Dogs")]).failing_first(
        MusicCall::AlbumTracks,
        FakeFailure::Unreachable("bad gateway".to_owned()),
        1,
    );

    let failed = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
    refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;

    assert_eq!(
        ((0, 1), vec![slot(1, 1, "Dogs", None)]),
        (
            (failed.not_found, failed.errored),
            tracklist(&storage, album_ids[0]).await,
        ),
        "a transport error leaves the album for the next tick, which fills it",
    );
}

// The library scan's on-demand population stamps the album it fills, so the
// background tick does not fetch it again.
#[tokio::test]
async fn ensure_album_tracks_populates_a_track_less_album_and_stamps_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let provider = provider_with_album_tracks(
        ALBUM_RG,
        vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
    );
    let album = storage
        .albums()
        .by_id(album_ids[0])
        .await
        .expect("album lookup")
        .expect("the album");

    let filled = super::ensure_album_tracks(&storage, &provider, &album, &mbid(ALBUM_RG), &[])
        .await
        .expect("the album's tracks are read and written");
    let tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            Ok(super::Tracklist::Held),
            vec![
                slot(1, 1, "Pigs on the Wing 1", None),
                slot(1, 2, "Dogs", None),
            ],
            0,
        ),
        (
            filled,
            tracklist(&storage, album_ids[0]).await,
            tick.considered
        ),
        "the scan populates the album and stamps it out of the refresh candidates",
    );
}

fn credited(number: u16, title: &str, recording: &str, credit: &str) -> TrackMetadata {
    TrackMetadata {
        artist_credit: credit.to_owned(),
        ..recorded(1, number, title, recording)
    }
}

async fn stored_credits(storage: &Storage, album_id: i64) -> Vec<(u16, Option<String>)> {
    let mut credits = storage
        .tracks()
        .artist_credits(album_id)
        .await
        .expect("the credits read");
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")
        .into_iter()
        .map(|track| (track.track_number, credits.remove(&track.id)))
        .collect()
}

#[tokio::test]
async fn a_tick_stores_the_credit_of_each_track_it_adds() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    store_tracks(
        &storage,
        album_ids[1],
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(
            &mbid(ALBUM_RG),
            vec![
                credited(1, "Dogs", NEW_1, "Artist A feat. Artist B"),
                credited(2, "Sheep", NEW_2, " "),
            ],
        )
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                credited(1, "Speak to Me", REC_1, "Artist A"),
                credited(2, "Breathe", REC_2, "Artist B"),
                credited(3, "Time", REC_3, "Artist C"),
            ],
        );

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        (
            vec![(1, Some("Artist A feat. Artist B".to_owned())), (2, None)],
            vec![(1, None), (2, Some("Artist B".to_owned())), (3, None)],
        ),
        (
            stored_credits(&storage, album_ids[0]).await,
            stored_credits(&storage, album_ids[1]).await,
        ),
        "a filled album stores its tracks' credits, a blank one as none; a refill stores that \
         of the track it adds",
    );
}

#[tokio::test]
async fn an_adoption_stores_the_credits_of_the_edition_it_gives_an_album() {
    const RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
    let listing = vec![
        credited(1, "Devil", REC_1, "Artist A"),
        credited(2, "Showdown", REC_2, "Artist B"),
    ];
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), listing.clone())
        .with_tracks(&mbid(ALBUM_RG_2), listing);
    // The second album lists another release, so the adoption rewrites it to
    // the standard edition.
    storage
        .tracks()
        .populate_edition(
            album_ids[1],
            &AlbumEdition::Release(mbid(RELEASE)),
            &[EditionTrack {
                mb_id: Some(mbid(REC_1)),
                disc_number: 1,
                track_number: 1,
                title: "Devil".to_owned(),
                duration_ms: None,
                artist_credit: None,
                optional: false,
            }],
            at(5_000),
        )
        .await
        .expect("the scan fills the album from the release");

    let mut stored = Vec::new();
    for (album_id, release_group) in [(album_ids[0], ALBUM_RG), (album_ids[1], ALBUM_RG_2)] {
        let album = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album lookup")
            .expect("the album");
        super::ensure_album_tracks(&storage, &provider, &album, &mbid(release_group), &[])
            .await
            .expect("the album's tracks are read and written")
            .expect("the provider answers");
        stored.push(stored_credits(&storage, album_id).await);
    }

    assert_eq!(
        vec![
            vec![
                (1, Some("Artist A".to_owned())),
                (2, Some("Artist B".to_owned()))
            ];
            2
        ],
        stored,
        "a track-less album stores the edition's credits, and so does a rewritten one, on the \
         track it keeps as on the one it adds",
    );
}

// A track refresh that fills the album while a scan adoption lists its
// editions wins: the adoption writes nothing over it and stamps nothing.
#[tokio::test]
async fn an_adoption_leaves_an_album_the_refresh_filled_meanwhile_as_it_is() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let album = storage
        .albums()
        .by_id(album_ids[0])
        .await
        .expect("album lookup")
        .expect("the album");
    let provider = filling_mid_adoption(
        provider_with_album_tracks(
            ALBUM_RG,
            vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
        ),
        &storage,
        album_ids[0],
    );

    let filled = super::ensure_album_tracks(&storage, &provider, &album, &mbid(ALBUM_RG), &[])
        .await
        .expect("the album's tracks are read and written");
    let candidates: Vec<i64> = storage
        .albums()
        .track_refresh_candidates(album.artist_id)
        .await
        .expect("the refresh candidates read")
        .iter()
        .map(|candidate| candidate.id)
        .collect();

    assert_eq!(
        (
            Ok(super::Tracklist::Held),
            vec![slot(1, 1, "Sheep", None)],
            vec![album_ids[0]],
        ),
        (filled, tracklist(&storage, album_ids[0]).await, candidates),
        "the refresh's track stays the album's only one and the album stays unstamped",
    );
}

#[tokio::test]
async fn a_refresh_reads_an_album_from_the_release_the_scan_filled_it_from() {
    const RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    let listed = |number: u16, recording: &str, title: &str| TrackMetadata {
        mb_id: Some(mbid(recording)),
        ..track(1, number, title)
    };
    let release_tracks = vec![
        listed(1, REC_1, "Devil"),
        listed(2, REC_2, "Showdown"),
        listed(3, REC_3, "Free Yourself"),
    ];
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&mbid(ALBUM_RG), vec![listed(1, REC_1, "Devil")])
        .with_tracks(&mbid(RELEASE), release_tracks.clone());
    let stored: Vec<EditionTrack> = [&release_tracks[0], &release_tracks[2]]
        .into_iter()
        .map(|entry| EditionTrack {
            mb_id: entry.mb_id.clone(),
            disc_number: entry.disc_number,
            track_number: entry.track_number,
            title: entry.title.clone(),
            duration_ms: entry.duration_ms,
            artist_credit: None,
            optional: false,
        })
        .collect();
    storage
        .tracks()
        .populate_edition(
            album_ids[0],
            &AlbumEdition::Release(mbid(RELEASE)),
            &stored,
            at(5_000),
        )
        .await
        .expect("the scan fills the album from the release");
    clear_tracks_refreshed(&storage, album_ids[0]).await;

    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        vec![
            slot(1, 1, "Devil", Some(REC_1)),
            slot(1, 2, "Showdown", Some(REC_2)),
            slot(1, 3, "Free Yourself", Some(REC_3)),
        ],
        tracklist(&storage, album_ids[0]).await,
        "a refresh of the scan-filled album reads its own release and fills the hole at 2, \
             which the standard edition does not list",
    );
}

fn repeated_recording_tracklist() -> Vec<TrackMetadata> {
    vec![
        recorded(1, 1, "Sun Stars", REC_1),
        recorded(1, 2, "Object", REC_2),
        recorded(1, 3, "Centuries", REC_3),
        recorded(2, 1, "Sun Stars (Unmixed)", REC_4),
        recorded(2, 2, "Object (Unmixed)", NEW_1),
        recorded(2, 3, "Centuries", REC_3),
        recorded(2, 4, "Algebra (Unmixed)", NEW_2),
    ]
}

async fn store_repeated_recording_album<const FILES: usize>(
    storage: &Storage,
    album_id: i64,
    centuries_files: Option<[&str; FILES]>,
) {
    let tracks = store_tracks(
        storage,
        album_id,
        &[
            (1, 1, "Sun Stars", REC_1),
            (1, 2, "Object", REC_2),
            (1, 3, "Centuries", REC_3),
            (2, 1, "Sun Stars (Unmixed)", REC_4),
            (2, 2, "Object (Unmixed)", NEW_1),
            (2, 4, "Algebra (Unmixed)", NEW_2),
        ],
    )
    .await;
    for (track_id, name) in tracks.iter().zip([
        "1-01 Sun Stars.flac",
        "1-02 Object.flac",
        "1-03 Centuries.flac",
        "2-01 Sun Stars.flac",
        "2-02 Object.flac",
        "2-04 Algebra.flac",
    ]) {
        match (name.starts_with("1-03"), centuries_files) {
            (true, Some(files)) => {
                for path in files {
                    store_file(storage, *track_id, path).await;
                }
            }
            _ => {
                store_file(
                    storage,
                    *track_id,
                    &format!("/music/Pink Floyd/Album B/{name}"),
                )
                .await;
            }
        }
    }
}

async fn store_ep_holding(storage: &Storage, album_id: i64, paths: [&str; 2]) -> Vec<i64> {
    let tracks = store_tracks(
        storage,
        album_id,
        &[(1, 1, "Breathe", REC_2), (1, 2, "Money", REC_4)],
    )
    .await;
    for (track_id, path) in tracks.iter().zip(paths) {
        store_file(storage, *track_id, path).await;
    }
    tracks
}

// Breathe is a hole below Time, Money a slot past it.
async fn store_album_missing_breathe_and_money(storage: &Storage, album_id: i64) {
    let tracks = store_tracks(
        storage,
        album_id,
        &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
    )
    .await;
    for (track_id, path) in tracks.iter().zip([
        "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        "/music/Pink Floyd/Album B/03 Time.flac",
    ]) {
        store_file(storage, *track_id, path).await;
    }
}

fn ep_and_album_provider() -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new()
        .with_tracks(
            &mbid(ALBUM_RG),
            vec![
                recorded(1, 1, "Breathe", REC_2),
                recorded(1, 2, "Money", REC_4),
            ],
        )
        .with_tracks(
            &mbid(ALBUM_RG_2),
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
                recorded(1, 3, "Time", REC_3),
                recorded(1, 4, "Money", REC_4),
            ],
        )
}

async fn edition_marks(storage: &Storage, album_id: i64) -> Vec<(u16, u16, EditionExtra)> {
    let marks = storage
        .tracks()
        .edition_extras(album_id)
        .await
        .expect("edition marks");
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("album tracks")
        .into_iter()
        .filter_map(|track| {
            marks
                .get(&track.id)
                .map(|mark| (track.disc_number, track.track_number, *mark))
        })
        .collect()
}

// A legacy superset album the refresh stamped long ago: `1-1` and `1-4` filed, `1-2`, `1-3` and `1-5` file-less.
async fn seed_legacy_superset(storage: &Storage) -> (i64, Vec<i64>, FakeMusicMetadataProvider) {
    let album_ids = seed_artist(storage, &[(ALBUM_RG, true)]).await;
    let ids = store_tracks(
        storage,
        album_ids[0],
        &[
            (1, 1, "Speak to Me", REC_1),
            (1, 2, "Breathe", REC_2),
            (1, 3, "Breathe (Bonus Remix)", REC_3),
            (1, 4, "Demo", REC_4),
            (1, 5, "Time", NEW_3),
        ],
    )
    .await;
    store_file(storage, ids[0], "/music/Pink Floyd/Album/01.flac").await;
    store_file(storage, ids[3], "/music/Pink Floyd/Album/04.flac").await;
    storage
        .albums()
        .mark_tracks_refreshed(album_ids[0], at(0))
        .await
        .expect("legacy stamp");
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "Breathe", REC_2),
            recorded(1, 3, "Time", NEW_1),
            recorded(1, 4, "Money", NEW_2),
        ],
    );
    (album_ids[0], ids, provider)
}

// The operator's decision on legacy superset tracklists: a file-less track
// on no position of the standard edition becomes optional. A filed one, one
// whose title the edition lists under another recording, and the edition's
// own tracks are left alone; nothing is added, moved or deleted.
#[tokio::test]
async fn a_refreshed_albums_file_less_extras_become_optional_and_nothing_else_changes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album_id, _, provider) = seed_legacy_superset(&storage).await;
    let before = tracklist(&storage, album_id).await;

    let library = RecordingLibrary::default();
    let first = refresh_once(&storage, &provider, &library, at(10_000)).await;
    let second = refresh_once(&storage, &provider, &library, at(20_000)).await;

    let artist = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("read the album")
        .expect("the album exists")
        .artist_id;
    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Music,
            LibraryChangeAction::Changed,
            artist
        )],
        library.told(),
        "the artist's open page is told of the pass that changed an album, and only of it",
    );
    assert_eq!(
        (
            before,
            vec![(1, 3, EditionExtra::Optional)],
            (0, 1, 1),
            (0, 0),
        ),
        (
            tracklist(&storage, album_id).await,
            edition_marks(&storage, album_id).await,
            (first.considered, first.judged, first.made_optional),
            (second.judged, second.made_optional),
        ),
        "only the file-less bonus remix becomes optional; the canonical-only Money is \
             not added, no track moves, and the album is compared once",
    );
}

// The refresh's own path compares an album too, including one it stamps
// "mismatched" because its tracks and the edition are not the same release —
// the legacy superset case itself — with the one listing it fetched.
#[tokio::test]
async fn a_mismatched_album_still_gets_its_extras_made_optional() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[
            (1, 1, "Speak to Me", REC_1),
            (1, 2, "Time", REC_3),
            (2, 1, "Bonus", REC_4),
        ],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "Time", REC_3),
        ],
    );

    let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

    assert_eq!(
        ((1, 1, 1, 1), vec![(2, 1, EditionExtra::Optional)], 3, 1),
        (
            (
                metrics.considered,
                metrics.mismatched,
                metrics.judged,
                metrics.made_optional,
            ),
            edition_marks(&storage, album_ids[0]).await,
            tracklist(&storage, album_ids[0]).await.len(),
            provider.calls(MusicCall::AlbumTracks),
        ),
        "the second disc the edition lacks is optional, the album keeps every track, and \
             the comparison reuses the refresh's one listing",
    );
}

// An unmonitored album the refresh fills is not compared; once the operator
// monitors it, the next tick compares it. The artist's monitored,
// track-less album keeps the artist in the walk and is compared as it is
// populated.
#[tokio::test]
async fn an_unmonitored_album_is_compared_only_once_it_is_monitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, false), (ALBUM_RG_2, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[
            (1, 1, "Speak to Me", REC_1),
            (1, 2, "Time", REC_3),
            (2, 1, "Bonus", REC_4),
        ],
    )
    .await;
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Speak to Me", REC_1),
            recorded(1, 2, "Time", REC_3),
        ],
    )
    .with_tracks(&mbid(ALBUM_RG_2), vec![recorded(1, 1, "Money", NEW_1)]);

    let unmonitored = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let marks_while_unmonitored = edition_marks(&storage, album_ids[0]).await;
    storage
        .albums()
        .update(
            album_ids[0],
            &AlbumUpdate {
                monitored: Some(true),
                ..AlbumUpdate::default()
            },
        )
        .await
        .expect("monitor the album");
    let monitored = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        (
            (2, 1, 0),
            Vec::new(),
            (1, 1),
            vec![(2, 1, EditionExtra::Optional)],
        ),
        (
            (
                unmonitored.considered,
                unmonitored.judged,
                unmonitored.made_optional
            ),
            marks_while_unmonitored,
            (monitored.judged, monitored.made_optional),
            edition_marks(&storage, album_ids[0]).await,
        ),
        "the unmonitored album is refreshed but not compared; monitored, it is compared",
    );
}

// A track the operator wanted again stays wanted: no later refresh of the
// album — not even a second comparison of it — makes it optional again.
#[tokio::test]
async fn a_track_the_operator_wanted_again_stays_wanted_across_refreshes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album_id, ids, provider) = seed_legacy_superset(&storage).await;
    refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    assert!(
        storage
            .tracks()
            .set_edition_extra(album_id, ids[2], EditionExtra::Wanted)
            .await
            .expect("re-want"),
        "the optional track takes the operator's choice",
    );

    let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        ((0, 0), vec![(1, 3, EditionExtra::Wanted)]),
        (
            (next_tick.judged, next_tick.made_optional),
            edition_marks(&storage, album_id).await,
        ),
        "the next tick leaves the compared album alone: the re-wanted track stays wanted",
    );
}

// A stored tracklist that shares no track with the standard edition is a
// different release, not a larger edition: none of it is made optional, so
// the album is never left with nothing to want.
#[tokio::test]
async fn an_album_sharing_no_track_with_its_edition_makes_nothing_optional() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
    store_tracks(
        &storage,
        album_ids[0],
        &[(1, 1, "Alpha", REC_1), (1, 2, "Beta", REC_2)],
    )
    .await;
    storage
        .albums()
        .mark_tracks_refreshed(album_ids[0], at(0))
        .await
        .expect("legacy stamp");
    let provider = provider_with_recordings(
        ALBUM_RG,
        vec![
            recorded(1, 1, "Gamma", NEW_1),
            recorded(1, 2, "Delta", NEW_2),
        ],
    );

    let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        ((1, 0), 0, Vec::new()),
        (
            (first.judged, first.made_optional),
            second.judged,
            edition_marks(&storage, album_ids[0]).await,
        ),
        "the album is compared once and nothing is marked",
    );
}

// A release group the provider no longer knows leaves nothing to compare
// with: the album is stamped compared and nothing is marked.
#[tokio::test]
async fn an_album_whose_release_group_is_gone_is_compared_once_and_keeps_every_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album_id, _, _) = seed_legacy_superset(&storage).await;

    let first = refresh_once(
        &storage,
        &gone_provider(),
        &NoopLibraryPublisher,
        at(10_000),
    )
    .await;
    let second = refresh_once(
        &storage,
        &gone_provider(),
        &NoopLibraryPublisher,
        at(20_000),
    )
    .await;

    assert_eq!(
        (1, 0, Vec::new()),
        (
            first.judged,
            second.judged,
            edition_marks(&storage, album_id).await,
        ),
        "the album is compared once, on the first tick, and no track is marked",
    );
}

// An unreachable provider leaves the album uncompared for a later tick.
#[tokio::test]
async fn an_unreachable_provider_leaves_the_album_to_compare_next_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album_id, _, provider) = seed_legacy_superset(&storage).await;

    let failed = refresh_once(
        &storage,
        &unreachable_provider(),
        &NoopLibraryPublisher,
        at(10_000),
    )
    .await;
    let retried = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

    assert_eq!(
        ((1, 0), 1, vec![(1, 3, EditionExtra::Optional)]),
        (
            (failed.errored, failed.judged),
            retried.judged,
            edition_marks(&storage, album_id).await,
        ),
        "the unreachable tick counts a failure and compares nothing; the next tick \
             compares the album and marks its file-less extra",
    );
}

fn recorded(disc: u16, number: u16, title: &str, recording: &str) -> TrackMetadata {
    TrackMetadata {
        mb_id: Some(mbid(recording)),
        ..track(disc, number, title)
    }
}

fn slot(disc: u16, number: u16, title: &str, recording: Option<&str>) -> Slot {
    (disc, number, title.to_owned(), recording.map(str::to_owned))
}

fn provider_with_recordings(rg: &str, tracks: Vec<TrackMetadata>) -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new().with_tracks(&mbid(rg), tracks)
}

// A release group whose larger edition repeats a song of the standard
// edition under another recording, as MusicBrainz lists them (the release
// browse and both releases under cider-metadata's fixtures).
struct StandardRepeat {
    release_group: &'static str,
    fixture: &'static str,
    standard: &'static str,
    larger: &'static str,
}

// Copied from library_scan_pipeline.rs's test module, which serves the same fixtures.
const MUSICBRAINZ_USER_AGENT: &str =
    "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";

fn musicbrainz_fixture(name: &str) -> Value {
    let file = format!(
        "{}/../../crates/cider-metadata/tests/fixtures/musicbrainz/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = fs::read_to_string(&file).expect("the MusicBrainz fixture reads");
    serde_json::from_str(&text).expect("the MusicBrainz fixture parses")
}

async fn standard_repeat_musicbrainz(case: &StandardRepeat) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release"))
        .and(query_param("release-group", case.release_group))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                "release_browse_{}",
                case.fixture
            ))),
        )
        .mount(&server)
        .await;
    for release in [case.standard, case.larger] {
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release/{release}")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                    "release_{}_{}",
                    case.fixture,
                    &release[..8]
                ))),
            )
            .mount(&server)
            .await;
    }
    server
}

fn musicbrainz_at(server: &MockServer) -> MusicBrainzProvider {
    let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("the base url parses");
    let config = MusicBrainzConfig::new(MUSICBRAINZ_USER_AGENT.to_owned())
        .expect("the user agent is accepted")
        .with_base_url(base);
    MusicBrainzProvider::create(config).expect("the provider builds")
}

async fn judged_larger_edition(case: &StandardRepeat) -> Vec<(u16, u16, EditionExtra)> {
    let server = standard_repeat_musicbrainz(case).await;
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_ids = seed_artist(&storage, &[(case.release_group, true)]).await;
    let larger = musicbrainz_at(&server)
        .edition_tracks(&mbid(case.larger))
        .await
        .expect("the larger edition reads");
    let tracks: Vec<(u16, u16, &str, &str)> = larger
        .iter()
        .map(|track| {
            (
                track.disc_number,
                track.track_number,
                track.title.as_str(),
                track
                    .mb_id
                    .as_ref()
                    .expect("every listed track has a recording")
                    .as_str(),
            )
        })
        .collect();
    store_tracks(&storage, album_ids[0], &tracks).await;
    storage
        .albums()
        .mark_tracks_refreshed(album_ids[0], at(0))
        .await
        .expect("the album is refreshed");

    refresh_once(
        &storage,
        &musicbrainz_at(&server),
        &NoopLibraryPublisher,
        at(10_000),
    )
    .await;
    edition_marks(&storage, album_ids[0]).await
}

fn optional(slots: &[(u16, u16)]) -> Vec<(u16, u16, EditionExtra)> {
    slots
        .iter()
        .map(|&(disc, number)| (disc, number, EditionExtra::Optional))
        .collect()
}

// Electro Deluxe, Home: the collector's edition's disc 2 opens with Smoke
// (recording 6571f88e), which the standard edition lists once, at 1-7
// (5e5c35f7).
#[tokio::test]
async fn homes_second_smoke_on_the_bonus_disc_becomes_optional() {
    let marks = judged_larger_edition(&StandardRepeat {
        release_group: "44935620-1ebc-4988-8825-158f7cacb73e",
        fixture: "home",
        standard: "0f34c5c5-d445-4988-9ac6-5c4d9a3ca807",
        larger: "24036e7c-ef22-40db-a688-d30f2b9f4b44",
    })
    .await;

    assert_eq!(
        optional(&[(2, 1), (2, 2), (2, 3), (2, 4), (2, 5), (2, 6)]),
        marks,
        "the whole bonus disc is optional, its Smoke too: the standard Smoke is disc \
             1's by recording",
    );
}

// Gregory Porter, Liquid Spirit: the deluxe edition lists Water Under
// Bridges at 4 (4ad2ebe8) and again at 15 (aa49dd6a); the standard edition
// once (4ad2ebe8).
#[tokio::test]
async fn liquid_spirits_second_water_under_bridges_becomes_optional() {
    let marks = judged_larger_edition(&StandardRepeat {
        release_group: "eb676be9-13af-42b0-9ad2-b066d3313462",
        fixture: "liquid_spirit",
        standard: "5517ec30-b391-4141-bf6c-f8365f8934a7",
        larger: "34a597d4-2708-4e57-acb5-b3b0d0d880fa",
    })
    .await;

    assert_eq!(
        optional(&[(1, 15), (1, 16), (1, 17), (1, 18)]),
        marks,
        "the deluxe bonus tracks are optional, the second Water Under Bridges too",
    );
}

// Yael Naïm, Older: the deluxe edition's disc 2 repeats Coward twice and
// Trapped once under other recordings; the standard edition lists each
// once, on disc 1's recordings.
#[tokio::test]
async fn olders_disc_two_coward_and_trapped_repeats_become_optional() {
    let marks = judged_larger_edition(&StandardRepeat {
        release_group: "a970c07b-3b11-4162-980e-96017f5063be",
        fixture: "older",
        standard: "2132c646-cdb9-4860-bf3e-631b9f01599f",
        larger: "9fac9bdc-c2c6-4b69-8268-f3dd3af51408",
    })
    .await;

    assert_eq!(
        optional(&(1..=13).map(|number| (2, number)).collect::<Vec<_>>()),
        marks,
        "every track of disc 2 is optional, its Coward and Trapped repeats too",
    );
}

async fn store_tracks(
    storage: &Storage,
    album_id: i64,
    tracks: &[(u16, u16, &str, &str)],
) -> Vec<i64> {
    let mut ids = Vec::new();
    for (disc, number, title, recording) in tracks {
        let stored = storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: Some(mbid(recording)),
                disc_number: *disc,
                track_number: *number,
                title: (*title).to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("store a seeded track");
        ids.push(stored.id);
    }
    ids
}

async fn store_file(storage: &Storage, track_id: i64, path: &str) {
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track_id,
            path.to_owned(),
            1_000,
            Some(QualityTier::Flac),
            None,
            at(500),
        ))
        .await
        .expect("store a seeded track file");
}

async fn tracklist(storage: &Storage, album_id: i64) -> Vec<Slot> {
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("album tracks")
        .into_iter()
        .map(|track| {
            (
                track.disc_number,
                track.track_number,
                track.title,
                track.mb_id.map(|id| id.as_str().to_owned()),
            )
        })
        .collect()
}

async fn file_paths(storage: &Storage, track_id: i64) -> Vec<String> {
    storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("track files")
        .into_iter()
        .map(|file| file.path)
        .collect()
}

async fn slot_file_paths(storage: &Storage, album_id: i64, disc: u16, number: u16) -> Vec<String> {
    match storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("slot lookup")
        .into_iter()
        .find(|track| (track.disc_number, track.track_number) == (disc, number))
    {
        Some(track) => file_paths(storage, track.id).await,
        None => Vec::new(),
    }
}
