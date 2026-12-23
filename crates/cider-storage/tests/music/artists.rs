use cider_core::{Artist, MediaType, QualityProfile, QualityTier, ReleaseType};
use cider_storage::Storage;
use cider_storage::repo::{ArtistUpdate, ArtistWrite, NewAlbum, NewArtist};
use cider_storage::test_util::{self, TestStorage, at, storage};

use crate::common::{
    ALBUM_MB, ARTIST_MB, artist_fixtures, mbid, new_album, new_artist, seed_artist,
};

#[tokio::test]
async fn artist_create_round_trips_every_field_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let created = repo
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("Radiohead", loaded.name);
    assert_eq!(Some(mbid(ARTIST_MB)), loaded.mb_id);
    assert_eq!(metadata, loaded.metadata_profile_id);
    assert_eq!(quality, loaded.quality_profile_id);
    assert_eq!(root, loaded.root_folder_id);
    assert_eq!(None, loaded.last_search_at);
    assert_eq!(
        None, loaded.country,
        "no country supplied round-trips as NULL"
    );
    // derived-monitored: an artist is monitored iff any album is; seed one and re-load.
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: created.id,
            mb_id: None,
            title: "Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let reloaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert!(reloaded.monitored);
}

#[tokio::test]
async fn artist_create_persists_country_round_trip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let created = repo
        .create(&NewArtist {
            country: Some("GB".to_owned()),
            ..new_artist(ARTIST_MB, "Radiohead", root, quality, metadata)
        })
        .await
        .expect("create");
    assert_eq!(Some("GB".to_owned()), created.country);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some("GB".to_owned()), loaded.country);
}

#[tokio::test]
async fn artist_create_persists_genres_round_trip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let genres = vec!["alternative rock".to_owned(), "art rock".to_owned()];
    let created = repo
        .create(&NewArtist {
            genres: genres.clone(),
            ..new_artist(ARTIST_MB, "Radiohead", root, quality, metadata)
        })
        .await
        .expect("create");
    assert_eq!(genres, created.genres);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(
        genres, loaded.genres,
        "genres round-trip through the JSON column"
    );
}

#[tokio::test]
async fn artist_create_defaults_absent_genres_to_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let created = repo
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("create");
    assert!(
        created.genres.is_empty(),
        "no genres supplied round-trips as []"
    );
}

#[tokio::test]
async fn artist_by_mb_id_finds_the_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.artists();
    let loaded = repo
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("some");
    assert_eq!(id, loaded.id);
    assert_eq!(
        None,
        repo.by_mb_id(&mbid("00000000-0000-4000-8000-000000000000"))
            .await
            .expect("absent"),
    );
}

#[tokio::test]
async fn artist_duplicate_mb_id_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    repo.create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("first");
    let err = repo
        .create(&new_artist(ARTIST_MB, "Dup", root, quality, metadata))
        .await;
    assert!(err.is_err(), "UNIQUE mb_id must reject a duplicate artist");
}

#[tokio::test]
async fn artist_create_with_unknown_root_folder_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_root, quality, metadata) = artist_fixtures(&storage).await;
    let err = storage
        .artists()
        .create(&new_artist(ARTIST_MB, "Orphan", 9_999, quality, metadata))
        .await;
    assert!(err.is_err(), "unknown root_folder_id must violate the FK");
}

#[tokio::test]
async fn artist_list_monitored_excludes_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let watched = repo
        .create(&new_artist(ARTIST_MB, "Watched", root, quality, metadata))
        .await
        .expect("watched");
    // derived-monitored: "Watched" gets a monitored album; "Unwatched" gets none,
    // so only the former counts as monitored.
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: watched.id,
            mb_id: None,
            title: "Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    repo.create(&new_artist(ALBUM_MB, "Unwatched", root, quality, metadata))
        .await
        .expect("unwatched");
    let monitored = repo.list_monitored().await.expect("list_monitored");
    assert_eq!(
        1,
        monitored.len(),
        "only the monitored artist is a candidate"
    );
    assert_eq!("Watched", monitored[0].name);
}

#[tokio::test]
async fn artist_list_returns_every_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    repo.create(&new_artist(ARTIST_MB, "A", root, quality, metadata))
        .await
        .expect("a");
    repo.create(&new_artist(ALBUM_MB, "B", root, quality, metadata))
        .await
        .expect("b");
    assert_eq!(2, repo.list().await.expect("list").len());
}

#[tokio::test]
async fn discography_due_lists_every_artist_unchecked_then_longest_unchecked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let mut ids = Vec::new();
    for (index, (mb, name)) in [
        (ARTIST_MB, "Never"),
        ("a0000000-0000-4000-8000-0000000000a2", "Recent"),
        ("a0000000-0000-4000-8000-0000000000a3", "Old"),
        ("a0000000-0000-4000-8000-0000000000a4", "No monitored album"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = repo
            .create(&new_artist(mb, name, root, quality, metadata))
            .await
            .expect("artist")
            .id;
        storage
            .albums()
            .create(&NewAlbum {
                monitored: index < 3,
                ..new_album(
                    id,
                    &format!("b0000000-0000-4000-8000-00000000000{index}"),
                    name,
                )
            })
            .await
            .expect("album");
        ids.push(id);
    }
    repo.mark_discography_checked(ids[1], at(5_000))
        .await
        .expect("stamp recent");
    repo.mark_discography_checked(ids[2], at(1_000))
        .await
        .expect("stamp old");

    let due = |limit| {
        let repo = storage.artists();
        async move {
            repo.discography_due(at(3_000), limit)
                .await
                .expect("due")
                .into_iter()
                .map(|artist| artist.id)
                .collect::<Vec<_>>()
        }
    };

    assert_eq!(
        (vec![ids[0], ids[3], ids[2]], vec![ids[0]]),
        (due(5).await, due(1).await),
        "the never-checked artists first, the one with no monitored album among them, then \
         the one checked before the cutoff; never past the limit",
    );
}

#[tokio::test]
async fn an_artist_on_none_with_no_monitored_album_is_due() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "None").await;

    let due: Vec<(i64, i64)> = storage
        .artists()
        .discography_due(at(3_000), 10)
        .await
        .expect("due")
        .into_iter()
        .map(|artist| (artist.id, artist.metadata_profile_id))
        .collect();

    assert_eq!(
        vec![(artist_id, profile_id(&storage, "None").await)],
        due,
        "an artist on None, none of whose albums is monitored, is re-checked",
    );
}

#[tokio::test]
async fn artist_update_patches_monitored_and_profiles() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let other_quality = test_util::seed_quality_profile(
        &storage,
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "MP3",
                MediaType::Music,
                &[QualityTier::Mp3_320],
                QualityTier::Mp3_320,
            )
        },
    )
    .await;
    let repo = storage.artists();
    let created = repo
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("create");
    // derived-monitored: seed a monitored album so the artist starts monitored and
    // the later flip to false is observable.
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: created.id,
            mb_id: None,
            title: "Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let updated = repo
        .update(
            created.id,
            &ArtistUpdate {
                quality_profile_id: Some(other_quality),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("update");
    let updated = applied(updated);
    assert_eq!(other_quality, updated.quality_profile_id);
    // Untouched fields preserved.
    assert_eq!(created.mb_id, updated.mb_id);
    assert_eq!(created.root_folder_id, updated.root_folder_id);
    // monitored is now derived; drive it through the album fan-out and confirm.
    let unmonitored = storage
        .artists()
        .update(created.id, &monitoring(false))
        .await
        .expect("unmonitor");
    assert!(!applied(unmonitored).monitored);
}

fn applied(write: Option<ArtistWrite>) -> Artist {
    match write {
        Some(ArtistWrite::Applied(artist)) => *artist,
        other => panic!("the artist write was applied, got {other:?}"),
    }
}

fn monitoring(monitored: bool) -> ArtistUpdate {
    ArtistUpdate {
        monitored: Some(monitored),
        ..ArtistUpdate::default()
    }
}

async fn profile_id(storage: &Storage, name: &str) -> i64 {
    storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .into_iter()
        .find(|profile| profile.name == name)
        .expect("the seeded profile")
        .id
}

async fn seed_artist_on(storage: &Storage, profile: &str) -> i64 {
    let (root, quality, _) = artist_fixtures(storage).await;
    let artist_id = storage
        .artists()
        .create(&new_artist(
            ARTIST_MB,
            "Radiohead",
            root,
            quality,
            profile_id(storage, profile).await,
        ))
        .await
        .expect("artist")
        .id;
    for (index, release_type) in ReleaseType::ALL.into_iter().enumerate() {
        storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: format!("Release {index}"),
                release_type,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("album");
    }
    artist_id
}

async fn monitored_types(storage: &Storage, artist_id: i64) -> Vec<ReleaseType> {
    let mut types: Vec<ReleaseType> = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("albums")
        .into_iter()
        .filter(|album| album.monitored)
        .map(|album| album.release_type)
        .collect();
    types.sort();
    types
}

#[tokio::test]
async fn monitoring_an_artist_monitors_only_the_types_its_profile_allows() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "Standard").await;

    let on = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (
            true,
            vec![
                ReleaseType::Album,
                ReleaseType::Ep,
                ReleaseType::Live,
                ReleaseType::Soundtrack,
            ],
        ),
        (
            applied(on).monitored,
            monitored_types(&storage, artist_id).await
        ),
        "monitoring an artist on Standard monitors its albums, EPs, live records and \
         soundtracks, and leaves its singles, compilations and other releases unmonitored",
    );
}

#[tokio::test]
async fn unmonitoring_an_artist_unmonitors_every_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "Albums only").await;
    for album in storage.albums().by_artist(artist_id).await.expect("albums") {
        storage
            .albums()
            .set_monitored(album.id, true)
            .await
            .expect("monitor the album by hand");
    }

    let off = storage
        .artists()
        .update(artist_id, &monitoring(false))
        .await
        .expect("unmonitor");

    assert_eq!(
        (false, Vec::<ReleaseType>::new()),
        (
            applied(off).monitored,
            monitored_types(&storage, artist_id).await
        ),
        "unmonitoring an artist unmonitors every album, whatever its type",
    );
}

#[tokio::test]
async fn monitoring_an_artist_whose_profile_allows_none_of_its_albums_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "None").await;

    let refused = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (
            Some(ArtistWrite::ProfileAllowsNone("None".to_owned())),
            Vec::<ReleaseType>::new()
        ),
        (refused, monitored_types(&storage, artist_id).await),
        "an artist on None is refused, naming its profile, and no album is monitored",
    );
}

const LISTED_RG: &str = "c0000000-0000-4000-8000-000000000001";
const LEFT_OUT_RG: &str = "c0000000-0000-4000-8000-000000000002";

// An artist on Albums only holding two unmonitored albums.
async fn seed_artist_with_two_albums(storage: &Storage) -> i64 {
    let (root, quality, _) = artist_fixtures(storage).await;
    let artist_id = storage
        .artists()
        .create(&new_artist(
            ARTIST_MB,
            "Linkin Park",
            root,
            quality,
            profile_id(storage, "Albums only").await,
        ))
        .await
        .expect("artist")
        .id;
    for (mb, title) in [(LISTED_RG, "Meteora"), (LEFT_OUT_RG, "Reliving Things")] {
        storage
            .albums()
            .create(&NewAlbum {
                monitored: false,
                ..new_album(artist_id, mb, title)
            })
            .await
            .expect("album");
    }
    artist_id
}

async fn monitored_release_groups(storage: &Storage, artist_id: i64) -> Vec<String> {
    let mut groups: Vec<String> = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("albums")
        .into_iter()
        .filter(|album| album.monitored)
        .filter_map(|album| album.mb_id.map(|mb_id| mb_id.as_str().to_owned()))
        .collect();
    groups.sort();
    groups
}

#[tokio::test]
async fn monitoring_an_artist_skips_an_album_its_discography_leaves_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_with_two_albums(&storage).await;
    let albums = storage.albums();
    let noted = albums
        .note_discography(artist_id, &[mbid(LISTED_RG)])
        .await
        .expect("note the discography");
    let noted_again = albums
        .note_discography(artist_id, &[mbid(LISTED_RG)])
        .await
        .expect("note the discography again");

    let on = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (1, 0, true, vec![LISTED_RG.to_owned()]),
        (
            noted,
            noted_again,
            applied(on).monitored,
            monitored_release_groups(&storage, artist_id).await
        ),
        "the note changes the one album the discography leaves out, a second note changes \
         nothing, and monitoring the artist monitors the listed album alone",
    );
}

#[tokio::test]
async fn an_album_the_discography_lists_again_is_monitored_with_its_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_with_two_albums(&storage).await;
    let albums = storage.albums();
    albums
        .note_discography(artist_id, &[mbid(LISTED_RG)])
        .await
        .expect("note the discography");
    let listed_again = albums
        .note_discography(artist_id, &[mbid(LISTED_RG), mbid(LEFT_OUT_RG)])
        .await
        .expect("note the discography again");

    storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (1, vec![LISTED_RG.to_owned(), LEFT_OUT_RG.to_owned()]),
        (
            listed_again,
            monitored_release_groups(&storage, artist_id).await
        ),
        "an album the discography lists again is marked listed and monitored with its artist",
    );
}

#[tokio::test]
async fn monitoring_an_artist_whose_allowed_albums_are_all_left_out_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_with_two_albums(&storage).await;
    storage
        .albums()
        .note_discography(artist_id, &[])
        .await
        .expect("note an empty discography");

    let refused = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (
            Some(ArtistWrite::ProfileAllowsNone("Albums only".to_owned())),
            Vec::<String>::new()
        ),
        (refused, monitored_release_groups(&storage, artist_id).await),
        "an artist whose every album its profile allows is left out is refused, naming its \
         profile, and no album is monitored",
    );
}

#[tokio::test]
async fn an_update_naming_a_profile_and_monitoring_applies_the_profile_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "None").await;
    let albums_only = profile_id(&storage, "Albums only").await;

    let write = storage
        .artists()
        .update(
            artist_id,
            &ArtistUpdate {
                monitored: Some(true),
                metadata_profile_id: Some(albums_only),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("update");

    let artist = applied(write);
    assert_eq!(
        (albums_only, true, vec![ReleaseType::Album]),
        (
            artist.metadata_profile_id,
            artist.monitored,
            monitored_types(&storage, artist_id).await
        ),
        "the artist moves to Albums only and then monitors its album alone",
    );
}

#[tokio::test]
async fn a_refused_update_writes_neither_the_profile_nor_the_albums() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "Albums only").await;
    let none = profile_id(&storage, "None").await;
    let albums_only = profile_id(&storage, "Albums only").await;

    let write = storage
        .artists()
        .update(
            artist_id,
            &ArtistUpdate {
                monitored: Some(true),
                metadata_profile_id: Some(none),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("update");
    let stored = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("the artist");

    assert_eq!(
        (
            Some(ArtistWrite::ProfileAllowsNone("None".to_owned())),
            albums_only,
            Vec::<ReleaseType>::new(),
        ),
        (
            write,
            stored.metadata_profile_id,
            monitored_types(&storage, artist_id).await
        ),
        "the refusal names the profile asked for and rolls the profile change back with it",
    );
}

#[tokio::test]
async fn artist_update_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let result = storage
        .artists()
        .update(9_999, &ArtistUpdate::default())
        .await
        .expect("update");
    assert_eq!(None, result);
}

#[tokio::test]
async fn artist_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.artists();
    repo.delete(id).await.expect("delete");
    assert_eq!(None, repo.by_id(id).await.expect("by_id"));
}

// Mirrors `set_series_monitored_missing_row_returns_none`: setting monitored on a
// non-existent artist is `None` (the route maps it to 404), not an error.
#[tokio::test]
async fn monitoring_a_missing_artist_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert_eq!(
        None,
        storage
            .artists()
            .update(9_999, &monitoring(true))
            .await
            .expect("set"),
    );
}

// Mirrors `set_series_monitored_true_on_a_childless_show_stays_unmonitored`: an
// artist with no albums cannot be monitored — there is nothing to flip, so the
// derived flag stays false after a `true` request.
#[tokio::test]
async fn monitoring_a_childless_artist_leaves_it_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let after = storage
        .artists()
        .update(id, &monitoring(true))
        .await
        .expect("set");
    assert!(
        !applied(after).monitored,
        "an artist with no albums cannot be monitored — nothing to flip",
    );
}

#[tokio::test]
async fn the_artist_count_covers_the_whole_library() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert_eq!(0, storage.artists().count().await.expect("artist count"));

    seed_artist(&storage, ARTIST_MB, "Counted").await;

    assert_eq!(1, storage.artists().count().await.expect("artist count"));
}
