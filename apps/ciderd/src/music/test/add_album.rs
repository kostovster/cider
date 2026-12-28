use std::collections::BTreeMap;

use jiff::Timestamp;
use wiremock::MockServer;

use cider_api::music_routes::port::{AlbumAddition, ArtistLibrary as _};
use cider_core::{
    Album, AlbumMetadata, Genre, LibraryState, MbId, PartialDate, ReleaseType, TrackerKind,
    VotedGenre,
};
use cider_import::ImportError;
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{NewAlbum, NewArtist, Storage};
use cider_test_support::fake_music_metadata::MusicCall;

use super::{
    ALBUM_RG, ARTIST_MBID, adding, album_meta, albums_of, default_profile, fake_provider,
    held_album, loopback_collaborators, provider_with_tracks, qbit_row, seeded_storage,
    the_providers_artist, track_meta,
};
use crate::music::MusicCollaborators;

const MERGED_AWAY: &str = "00000000-0000-0000-0000-0000000000f1";

#[tokio::test]
async fn an_album_added_to_a_held_artist_is_stored_monitored() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let animals = album_meta("01", "Animals", ReleaseType::Album);
    let collaborators = adding(
        &storage,
        fake_provider().with_release_group(&animals.mb_id, animals.clone()),
    );

    let added = collaborators
        .add_to_artist(artist_id, &animals.mb_id)
        .await
        .expect("an album MusicBrainz credits the artist with is added");

    let stored = storage.albums().by_artist(artist_id).await.expect("albums");
    assert_eq!(
        (
            stored.first().cloned().map(AlbumAddition::Added),
            vec![(Some(animals.mb_id), true)],
        ),
        (
            added,
            stored
                .into_iter()
                .map(|album| (album.mb_id, album.monitored))
                .collect::<Vec<_>>(),
        ),
        "the album is stored once under the artist, monitored, and answered as added",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_added_album_keeps_the_genre_votes_its_lookup_gives() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let animals = AlbumMetadata {
        genres: vec![VotedGenre {
            genre: Genre::listed("progressive rock").expect("a genre"),
            votes: 3,
        }],
        ..album_meta("01", "Animals", ReleaseType::Album)
    };
    let votes = BTreeMap::from([(animals.mb_id.clone(), animals.genres.clone())]);

    adding(
        &storage,
        fake_provider().with_release_group(&animals.mb_id, animals.clone()),
    )
    .add_to_artist(artist_id, &animals.mb_id)
    .await
    .expect("an album MusicBrainz credits the artist with is added");

    let albums = storage.albums();
    assert_eq!(
        (1, 0),
        (
            albums.by_artist(artist_id).await.expect("albums").len(),
            albums
                .note_genre_votes(artist_id, &votes)
                .await
                .expect("note the same votes"),
        ),
    );
    storage.close().await;
}

#[tokio::test]
async fn adding_an_album_the_artist_holds_monitors_that_one_row_and_asks_musicbrainz_nothing() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let animals = album_meta("01", "Animals", ReleaseType::Album);
    let held = held_album(&storage, artist_id, animals.clone()).await;
    let provider = fake_provider();
    let asked = provider.clone();
    let collaborators = adding(&storage, provider);

    let added = collaborators
        .add_to_artist(artist_id, &animals.mb_id)
        .await
        .expect("the held album is monitored");

    let monitored = Album {
        monitored: true,
        ..held
    };
    assert_eq!(
        (
            Some(AlbumAddition::Monitored(monitored.clone())),
            vec![monitored],
            0,
        ),
        (
            added,
            storage.albums().by_artist(artist_id).await.expect("albums"),
            asked.calls(MusicCall::CreditedReleaseGroup),
        ),
        "the artist's album is monitored in place, with no MusicBrainz request",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_the_operator_deleted_can_be_added_back() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let animals = album_meta("01", "Animals", ReleaseType::Album);
    let held = held_album(&storage, artist_id, animals.clone()).await;
    let _ = storage
        .albums()
        .delete_by_operator(held.id)
        .await
        .expect("the operator's delete");
    let collaborators = adding(
        &storage,
        fake_provider().with_release_group(&animals.mb_id, animals.clone()),
    );

    let added = collaborators
        .add_to_artist(artist_id, &animals.mb_id)
        .await
        .expect("the deleted album is added back");

    assert_eq!(
        (true, false),
        (
            matches!(added, Some(AlbumAddition::Added(_))),
            storage
                .albums()
                .is_removed(&MbId::try_from(ARTIST_MBID).expect("mbid"), &animals.mb_id)
                .await
                .expect("is removed"),
        ),
        "the album is created again and no longer reads as removed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_merged_release_group_lands_on_the_album_it_survives_as() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let animals = album_meta("01", "Animals", ReleaseType::Album);
    let held = held_album(&storage, artist_id, animals.clone()).await;
    let merged_away = MbId::try_from(MERGED_AWAY).expect("mbid");
    let collaborators = adding(
        &storage,
        fake_provider().with_release_group(&merged_away, animals),
    );

    let added = collaborators
        .add_to_artist(artist_id, &merged_away)
        .await
        .expect("a merged id lands on its survivor");

    let monitored = Album {
        monitored: true,
        ..held
    };
    assert_eq!(
        (
            Some(AlbumAddition::Monitored(monitored.clone())),
            vec![monitored],
        ),
        (
            added,
            storage.albums().by_artist(artist_id).await.expect("albums"),
        ),
        "the survivor the artist holds is monitored, with no second row",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_another_artist_holds_or_musicbrainz_does_not_credit_adds_nothing() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let placement = Placement {
        root_folder_id: root_id,
        quality_profile_id: quality_id,
    };
    let profile = default_profile(&storage).await;
    let other = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(MbId::try_from("a0000000-0000-4000-8000-0000000000ff").expect("mbid")),
            ..test_util::new_artist("Another Artist", placement, profile)
        })
        .await
        .expect("the other artist")
        .id;
    let without_id = storage
        .artists()
        .create(&test_util::new_artist(
            "No MusicBrainz id",
            placement,
            profile,
        ))
        .await
        .expect("an artist with no MusicBrainz id")
        .id;
    let ep = album_meta("02", "An EP", ReleaseType::Ep);
    held_album(&storage, other, ep.clone()).await;
    let uncredited = album_meta("98", "Not theirs", ReleaseType::Album);
    let survives_as_the_ep = MbId::try_from(MERGED_AWAY).expect("mbid");
    let unknown = album_meta("97", "Unknown", ReleaseType::Album).mb_id;
    let animals = album_meta("01", "Animals", ReleaseType::Album);
    let collaborators = adding(
        &storage,
        fake_provider()
            .with_release_group(&uncredited.mb_id, uncredited.clone())
            .with_release_group(&survives_as_the_ep, ep.clone())
            .with_release_group(&animals.mb_id, animals.clone()),
    );
    let before = (
        albums_of(&storage, artist_id).await,
        albums_of(&storage, other).await,
    );

    let mut outcomes = Vec::new();
    for (artist, group) in [
        (artist_id, &ep.mb_id),
        (artist_id, &survives_as_the_ep),
        (artist_id, &uncredited.mb_id),
        (artist_id, &unknown),
        (without_id, &animals.mb_id),
    ] {
        outcomes.push(match collaborators.add_to_artist(artist, group).await {
            Err(ImportError::ReleaseGroupHeldByAnotherArtist { .. }) => "another artist's",
            Err(ImportError::ReleaseGroupNotListed { .. }) => "not credited",
            other => panic!("an add that must add nothing answered {other:?}"),
        });
    }

    assert_eq!(
        (
            vec![
                "another artist's",
                "another artist's",
                "not credited",
                "not credited",
                "not credited",
            ],
            before,
        ),
        (
            outcomes,
            (
                albums_of(&storage, artist_id).await,
                albums_of(&storage, other).await,
            ),
        ),
        "a group another artist's album holds, by id or as the group it survives as, is \
             refused; an uncredited or unknown group, or an artist with no id, is not listed; \
             no album changes",
    );
    storage.close().await;
}

#[tokio::test]
async fn adding_an_album_to_no_artist_answers_none() {
    let (storage, _root_id, _quality_id, _dir) = seeded_storage().await;
    let collaborators = adding(&storage, fake_provider());

    let added = collaborators
        .add_to_artist(404, &album_meta("01", "Animals", ReleaseType::Album).mb_id)
        .await
        .expect("no artist is no error");

    assert_eq!(None, added, "an artist id the library lacks answers none");
    storage.close().await;
}

#[tokio::test]
async fn getting_an_album_dated_ahead_searches_nothing_before_its_day() {
    const ITS_DAY: i64 = 20_000;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(MbId::try_from(ALBUM_RG).expect("rg mbid")),
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(ITS_DAY)),
            monitored: false,
        })
        .await
        .expect("the album dated ahead");
    let _indexer = seed_a_source(&storage).await;
    let collaborators = loopback_collaborators(
        &storage,
        provider_with_tracks(vec![track_meta(1, 1, "Dogs")]),
    );

    let got = collaborators
        .add_to_artist(artist_id, &MbId::try_from(ALBUM_RG).expect("rg mbid"))
        .await
        .expect("the held album is monitored");
    collaborators
        .fill_tracklists(artist_id, at(10_000))
        .await
        .expect("the tracklist is filled");
    let searches = searches_on(&collaborators, album.id, [at(10_000), at(ITS_DAY)]).await;

    assert_eq!(
        (
            Some(AlbumAddition::Monitored(Album {
                monitored: true,
                ..album
            })),
            [0, 1],
        ),
        (got, searches),
        "the album is monitored at once, and searched only from its day on",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_that_comes_out_next_week_is_not_out_and_not_searched_until_then() {
    let the_week_before: Timestamp = "2027-01-02T12:00:00Z".parse().expect("the week before");
    let its_day: Timestamp = "2027-01-08T00:00:00Z"
        .parse()
        .expect("the day it comes out");
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    let release_group = MbId::try_from(ALBUM_RG).expect("rg mbid");
    let _indexer = seed_a_source(&storage).await;
    let collaborators = loopback_collaborators(
        &storage,
        provider_with_tracks(vec![track_meta(1, 1, "Dogs")]).with_release_group(
            &release_group,
            AlbumMetadata {
                mb_id: release_group.clone(),
                first_release: PartialDate::parse("2027-01-08"),
                genres: Vec::new(),
                ..album_meta("01", "Animals", ReleaseType::Album)
            },
        ),
    );

    let added = collaborators
        .add_to_artist(artist_id, &release_group)
        .await
        .expect("an album MusicBrainz credits the artist with is added");
    let Some(AlbumAddition::Added(album)) = added else {
        panic!("a new album is added, got {added:?}");
    };
    collaborators
        .fill_tracklists(artist_id, the_week_before)
        .await
        .expect("the tracklist is filled");
    let states = [the_week_before, its_day]
        .map(|now| cider_core::album_state(album.released_at, now, true, false, false));

    assert_eq!(
        ([LibraryState::Upcoming, LibraryState::Missing], [0, 1]),
        (
            states,
            searches_on(&collaborators, album.id, [the_week_before, its_day]).await,
        ),
        "the album waits for the 8th, not for New Year's Day: it stands as not out and is \
             searched for on no day before",
    );
    storage.close().await;
}

// The indexer answers a release of another title.
async fn seed_a_source(storage: &Storage) -> MockServer {
    qbit_row(storage, "qbit", "http://127.0.0.1:8080", true).await;
    let indexer =
        cider_test_support::mocks::tv_newznab_mock("Another Release", "magnet:?xt=x").await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Torznab,
            &format!("{}/api", indexer.uri()),
            &[3040],
        ))
        .await
        .expect("indexer");
    indexer
}

async fn searches_on(
    collaborators: &MusicCollaborators,
    album_id: i64,
    [first, second]: [Timestamp; 2],
) -> [u32; 2] {
    let considered = async |now| {
        collaborators
            .search_album_missing(album_id, now)
            .await
            .expect("the album search runs")
            .expect("the album is stored")
            .considered
    };
    [considered(first).await, considered(second).await]
}
