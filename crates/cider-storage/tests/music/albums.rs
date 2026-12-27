use cider_core::{Album, ReleaseType};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{AlbumTitle, AlbumUpdate, NewAlbum, StorageError};
use std::collections::{BTreeMap, HashMap};

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ARTIST_MB, SECOND_ALBUM_MB, SECOND_ARTIST_MB, THIRD_ALBUM_MB,
    TRACK_MB, add_artist, artist_fixtures, listed_album, mbid, monitored_album, new_album,
    new_artist, new_track, refresh_candidate_ids, seed_album, seed_artist,
};

#[tokio::test]
async fn album_create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("OK Computer", loaded.title);
    assert_eq!(ReleaseType::Album, loaded.release_type);
    assert_eq!(Some(mbid(ALBUM_MB)), loaded.mb_id);
}

#[tokio::test]
async fn album_mark_searched_stamps_only_that_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let searched = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let other = seed_album(&storage, artist_id, ALBUM_MB_2, "Kid A").await;
    let repo = storage.albums();

    repo.mark_searched(searched, at(5_000))
        .await
        .expect("mark searched");

    assert_eq!(
        (
            HashMap::from([(searched, at(5_000))]),
            Some(at(5_000)),
            None,
        ),
        (
            repo.last_searched(artist_id).await.expect("last searched"),
            repo.last_search_at(searched).await.expect("searched album"),
            repo.last_search_at(other).await.expect("other album"),
        ),
    );
}

#[tokio::test]
async fn album_by_mb_id_finds_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    let loaded = repo
        .by_mb_id(&mbid(ALBUM_MB))
        .await
        .expect("by_mb_id")
        .expect("some");
    assert_eq!(created.id, loaded.id);
}

#[tokio::test]
async fn album_duplicate_mb_id_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    repo.create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("first");
    let err = repo.create(&new_album(artist_id, ALBUM_MB, "Kid A")).await;
    assert!(err.is_err(), "UNIQUE mb_id must reject a duplicate album");
}

#[tokio::test]
async fn album_by_artist_lists_the_artists_albums() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    repo.create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("ok computer");
    repo.create(&new_album(artist_id, TRACK_MB, "Kid A"))
        .await
        .expect("kid a");
    let listed = repo.by_artist(artist_id).await.expect("by_artist");
    assert_eq!(2, listed.len());
}

#[tokio::test]
async fn album_create_with_unknown_artist_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .albums()
        .create(&new_album(9_999, ALBUM_MB, "Orphan"))
        .await;
    assert!(err.is_err(), "unknown artist_id must violate the FK");
}

#[tokio::test]
async fn album_update_patches_monitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &AlbumUpdate {
                monitored: Some(false),
                ..AlbumUpdate::default()
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert!(!updated.monitored);
    assert_eq!(created.title, updated.title);
}

#[tokio::test]
async fn album_set_monitored_flips_only_the_flag() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");

    let found = repo.set_monitored(created.id, false).await.expect("set");

    let expected = Album {
        monitored: false,
        ..created.clone()
    };
    assert_eq!(
        (true, Some(expected)),
        (found, repo.by_id(created.id).await.expect("by_id")),
    );
}

#[tokio::test]
async fn album_set_monitored_to_the_stored_value_reports_no_flip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");

    assert!(
        !repo
            .set_monitored(created.id, created.monitored)
            .await
            .expect("set"),
        "writing the flag the album already holds is not a flip",
    );
}

#[tokio::test]
async fn album_set_monitored_on_a_missing_row_reports_no_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        !storage
            .albums()
            .set_monitored(9_999, false)
            .await
            .expect("set"),
    );
}

#[tokio::test]
async fn album_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    let _ = repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn album_create_derives_cover_art_url_from_mb_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let created = storage
        .albums()
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    assert_eq!(
        Some(cider_core::release_group_cover_art_url(&mbid(ALBUM_MB))),
        created.cover_art_url,
    );
    let loaded = storage
        .albums()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(created.cover_art_url, loaded.cover_art_url);
}

#[tokio::test]
async fn album_create_without_mb_id_leaves_cover_art_null() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let created = storage
        .albums()
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist_id, ALBUM_MB, "Untitled")
        })
        .await
        .expect("create");
    assert_eq!(None, created.cover_art_url);
}

#[tokio::test]
async fn album_titles_for_names_only_the_albums_asked_for() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let mut ids = Vec::new();
    for title in ["OK Computer", "Kid A", "Amnesiac"] {
        let album = NewAlbum {
            mb_id: None,
            ..new_album(artist_id, ALBUM_MB, title)
        };
        ids.push(repo.create(&album).await.expect("album").id);
    }

    let titles = repo
        .titles_for(&[ids[2], ids[0], 9_999])
        .await
        .expect("titles_for");

    let by_radiohead = |title: &str| AlbumTitle {
        title: title.to_owned(),
        artist: "Radiohead".to_owned(),
    };
    assert_eq!(
        HashMap::from([
            (ids[0], by_radiohead("OK Computer")),
            (ids[2], by_radiohead("Amnesiac")),
        ]),
        titles,
        "an album not asked for and an id of no album have no entry",
    );
}

#[tokio::test]
async fn album_covers_for_returns_only_albums_with_a_cover() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let with_cover = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("with cover");
    let bare = repo
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist_id, TRACK_MB, "Kid A")
        })
        .await
        .expect("no cover");

    let covers = repo
        .covers_for(&[with_cover.id, bare.id, 9_999])
        .await
        .expect("covers_for");
    assert_eq!(
        Some(&cider_core::release_group_cover_art_url(&mbid(ALBUM_MB))),
        covers.get(&with_cover.id),
    );
    assert!(
        !covers.contains_key(&bare.id),
        "an album with no derived cover is absent from the map",
    );
    assert!(!covers.contains_key(&9_999), "an absent album id is absent");
    assert_eq!(1, covers.len());
}

#[tokio::test]
async fn album_covers_for_empty_slice_touches_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        storage
            .albums()
            .covers_for(&[])
            .await
            .expect("covers_for")
            .is_empty()
    );
}

#[tokio::test]
async fn album_set_cover_art_url_updates_the_stored_value() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist_id, ALBUM_MB, "OK Computer")
        })
        .await
        .expect("create");
    assert_eq!(None, created.cover_art_url);

    let url = cider_core::release_group_cover_art_url(&mbid(ALBUM_MB));
    repo.set_cover_art_url(created.id, Some(&url))
        .await
        .expect("set cover");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(url), loaded.cover_art_url);
}

#[tokio::test]
async fn the_monitored_albums_are_listed_by_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Monitored").await;
    for (title, monitored) in [("Meddle", true), ("Obscured", false), ("Animals", true)] {
        storage
            .albums()
            .create(&monitored_album(artist, title, monitored))
            .await
            .expect("album");
    }

    let titles: Vec<String> = storage
        .albums()
        .monitored()
        .await
        .expect("monitored albums")
        .into_iter()
        .map(|album| album.title)
        .collect();

    assert_eq!(vec!["Animals".to_owned(), "Meddle".to_owned()], titles);
}

#[tokio::test]
async fn cover_fallbacks_returns_the_newest_covered_album_per_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let with_covers = artists
        .create(&new_artist(ARTIST_MB, "Covered", root, quality, metadata))
        .await
        .expect("covered")
        .id;
    let without = artists
        .create(&new_artist(ALBUM_MB, "Bare", root, quality, metadata))
        .await
        .expect("bare")
        .id;

    // Two dated albums; the newer one's cover must win.
    let older_mb = "b2b2b2b2-1111-2222-3333-555555555555";
    let newer_mb = "c3c3c3c3-1111-2222-3333-666666666666";
    let mut older = new_album(with_covers, older_mb, "Older");
    older.released_at = Some(at(1_000));
    let mut newer = new_album(with_covers, newer_mb, "Newer");
    newer.released_at = Some(at(9_000));
    storage.albums().create(&older).await.expect("older");
    storage.albums().create(&newer).await.expect("newer");

    let covers = storage
        .albums()
        .cover_fallbacks_for_artists(&[with_covers, without, 9_999])
        .await
        .expect("cover_fallbacks_for_artists");

    assert_eq!(
        Some(&cider_core::release_group_cover_art_url(&mbid(newer_mb))),
        covers.get(&with_covers),
        "the newest album's cover is the fallback",
    );
    assert!(
        !covers.contains_key(&without),
        "an artist with no album has no fallback"
    );
    assert!(
        !covers.contains_key(&9_999),
        "an unknown artist has no fallback"
    );
}

#[tokio::test]
async fn cover_fallbacks_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let covers = storage
        .albums()
        .cover_fallbacks_for_artists(&[])
        .await
        .expect("cover_fallbacks_for_artists");
    assert!(covers.is_empty());
}

#[tokio::test]
async fn album_artists_for_maps_each_album_to_its_owning_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let artist_a = artists
        .create(&new_artist(ARTIST_MB, "Artist A", root, quality, metadata))
        .await
        .expect("artist a")
        .id;
    let artist_b = artists
        .create(&new_artist(ALBUM_MB, "Artist B", root, quality, metadata))
        .await
        .expect("artist b")
        .id;
    let albums = storage.albums();
    let album_a = albums
        .create(&new_album(artist_a, ALBUM_MB_2, "Album A"))
        .await
        .expect("album a")
        .id;
    let album_b = albums
        .create(&new_album(artist_b, ALBUM_MB_3, "Album B"))
        .await
        .expect("album b")
        .id;

    let owners = storage
        .albums()
        .artists_for(&[album_a, album_b, 9_999])
        .await
        .expect("artists_for");

    assert_eq!(Some(&artist_a), owners.get(&album_a));
    assert_eq!(Some(&artist_b), owners.get(&album_b));
    assert!(
        !owners.contains_key(&9_999),
        "an album id with no row has no owner entry"
    );
    assert_eq!(2, owners.len());
}

#[tokio::test]
async fn album_artists_for_takes_a_list_past_the_number_of_values_one_statement_binds() {
    // SQLite's `SQLITE_MAX_VARIABLE_NUMBER` as sqlx builds it.
    const BOUND_VALUES: i64 = 32_766;
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "OK Computer").await;
    let ids: Vec<i64> = (album..=album + BOUND_VALUES).collect();

    let owners = storage.albums().artists_for(&ids).await;

    assert_eq!(
        HashMap::from([(album, artist)]),
        owners.expect("a list of any length is read"),
    );
}

#[tokio::test]
async fn album_artists_for_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let owners = storage
        .albums()
        .artists_for(&[])
        .await
        .expect("artists_for");
    assert!(owners.is_empty());
}

#[tokio::test]
async fn album_list_all_with_artist_joins_the_name_and_orders_by_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Two artists share one root / quality / metadata fixture (a second
    // `artist_fixtures` call would re-create the fixed-path root folder).
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let floyd = repo
        .create(&new_artist(
            ARTIST_MB,
            "Pink Floyd",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("floyd")
        .id;
    let radiohead = repo
        .create(&new_artist(ALBUM_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("radiohead")
        .id;
    seed_album(&storage, floyd, TRACK_MB, "The Wall").await;
    seed_album(&storage, floyd, ALBUM_MB_2, "Animals").await;
    seed_album(&storage, radiohead, ALBUM_MB_3, "OK Computer").await;

    let listed = storage
        .albums()
        .list_all_with_artist()
        .await
        .expect("list_all_with_artist");

    let titles: Vec<&str> = listed
        .iter()
        .map(|entry| entry.album.title.as_str())
        .collect();
    assert_eq!(
        vec!["Animals", "OK Computer", "The Wall"],
        titles,
        "every album across the library, ordered by title",
    );
    let ok_computer = listed
        .iter()
        .find(|entry| entry.album.title == "OK Computer")
        .expect("OK Computer present");
    assert_eq!("Radiohead", ok_computer.artist_name);
    assert_eq!(radiohead, ok_computer.album.artist_id);
    let animals = listed
        .iter()
        .find(|entry| entry.album.title == "Animals")
        .expect("Animals present");
    assert_eq!("Pink Floyd", animals.artist_name);
}

#[tokio::test]
async fn album_list_all_with_artist_empty_library_is_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let listed = storage
        .albums()
        .list_all_with_artist()
        .await
        .expect("list_all_with_artist");
    assert!(listed.is_empty());
}

#[tokio::test]
async fn an_album_title_that_is_not_utf8_fails_the_list_not_the_task() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "OK Computer").await;
    sqlx::query("UPDATE albums SET title = CAST(X'FF' AS TEXT) WHERE id = ?1")
        .bind(album)
        .execute(storage.pool().write())
        .await
        .expect("store a title that is not UTF-8");

    let read = storage.albums().list_all_with_artist().await;

    assert!(
        matches!(
            read,
            Err(StorageError::Query {
                source: sqlx::Error::ColumnDecode { .. }
            })
        ),
        "a stored album title that is not UTF-8 fails the list with a decode error, got {read:?}",
    );
}

#[tokio::test]
async fn album_releases_between_lists_the_window_with_the_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Axel Boman").await;
    let albums = storage.albums();
    for (mb, title, released, monitored) in [
        (ALBUM_MB, "Before", 99, true),
        (ALBUM_MB_2, "Low Season", 150, true),
        (ALBUM_MB_3, "Quiet", 100, false),
        (TRACK_MB, "Window end", 200, true),
    ] {
        albums
            .create(&NewAlbum {
                released_at: Some(at(released)),
                monitored,
                ..new_album(artist, mb, title)
            })
            .await
            .expect("album");
    }

    let releases = albums
        .releases_between(at(100), at(200))
        .await
        .expect("releases");

    assert_eq!(
        vec![
            ("Quiet".to_owned(), "Axel Boman".to_owned()),
            ("Low Season".to_owned(), "Axel Boman".to_owned()),
        ],
        releases
            .into_iter()
            .map(|release| (release.album.title, release.artist_name))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn noted_release_dates_change_only_the_artists_own_albums_that_hold_another() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let other = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Modeselektor").await;
    let albums = storage.albums();
    let released_on = |artist_id, mb, released: Option<i64>| NewAlbum {
        released_at: released.map(at),
        ..new_album(artist_id, mb, "An Album")
    };
    let mut ids = Vec::new();
    for album in [
        released_on(artist, ALBUM_MB, Some(1_000)),
        released_on(artist, ALBUM_MB_2, Some(2_000)),
        released_on(artist, ALBUM_MB_3, None),
        released_on(artist, TRACK_MB, Some(1_000)),
        NewAlbum {
            mb_id: None,
            ..released_on(artist, ALBUM_MB, Some(1_000))
        },
        released_on(other, THIRD_ALBUM_MB, Some(1_000)),
    ] {
        ids.push(albums.create(&album).await.expect("album").id);
    }
    let dates = BTreeMap::from(
        [
            (ALBUM_MB, 5_000),
            (ALBUM_MB_2, 2_000),
            (ALBUM_MB_3, 3_000),
            (THIRD_ALBUM_MB, 9_000),
            (SECOND_ALBUM_MB, 9_000),
        ]
        .map(|(mb, released)| (mbid(mb), at(released))),
    );

    let changed = albums
        .note_release_dates(artist, &dates)
        .await
        .expect("note the dates");
    let changed_again = albums
        .note_release_dates(artist, &dates)
        .await
        .expect("note the dates again");
    let mut stored = Vec::new();
    for id in ids {
        let album = albums.by_id(id).await.expect("read").expect("the album");
        stored.push(album.released_at);
    }

    assert_eq!(
        (
            (2, 0),
            vec![
                Some(at(5_000)),
                Some(at(2_000)),
                Some(at(3_000)),
                Some(at(1_000)),
                Some(at(1_000)),
                Some(at(1_000)),
            ],
        ),
        ((changed, changed_again), stored),
        "the album with another date and the undated one take theirs, once; the same date, a \
         group no date names, an album with no group and another artist's album stay",
    );
}

#[tokio::test]
async fn album_track_refresh_candidates_are_the_unstamped_linked_albums_worth_filling() {
    const ALBUM_MB_4: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    const OTHER_ARTIST_MB: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let artist_id = artists
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("artist")
        .id;
    let other_artist = artists
        .create(&new_artist(
            OTHER_ARTIST_MB,
            "Portishead",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("other artist")
        .id;
    let albums = storage.albums();
    let create = async |album: NewAlbum| albums.create(&album).await.expect("album").id;
    let monitored_trackless = create(new_album(artist_id, ALBUM_MB, "A Monitored")).await;
    let unmonitored_with_track = create(NewAlbum {
        monitored: false,
        ..new_album(artist_id, ALBUM_MB_2, "B Unmonitored With A Track")
    })
    .await;
    create(NewAlbum {
        monitored: false,
        ..new_album(artist_id, ALBUM_MB_3, "C Unmonitored Track-less")
    })
    .await;
    let stamped = create(new_album(artist_id, ALBUM_MB_4, "D Stamped")).await;
    create(NewAlbum {
        mb_id: None,
        ..new_album(artist_id, ALBUM_MB, "E Unlinked")
    })
    .await;
    create(new_album(
        other_artist,
        "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
        "F Other Artist",
    ))
    .await;
    storage
        .tracks()
        .create(&new_track(unmonitored_with_track, None, 1, 1, "Track"))
        .await
        .expect("track");
    albums
        .mark_tracks_refreshed(stamped, at(5_000))
        .await
        .expect("stamp");

    assert_eq!(
        vec![monitored_trackless, unmonitored_with_track],
        refresh_candidate_ids(&storage, artist_id).await,
        "an unstamped, release-group-linked album of the artist is a candidate when \
         it is monitored or already holds a track",
    );
}

#[tokio::test]
async fn a_stamped_track_less_album_is_a_refresh_candidate_again_once_its_artist_was_checked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let trackless = seed_album(&storage, artist_id, ALBUM_MB, "A Track-less").await;
    let with_track = seed_album(&storage, artist_id, ALBUM_MB_2, "B With A Track").await;
    storage
        .tracks()
        .create(&new_track(with_track, None, 1, 1, "Track"))
        .await
        .expect("track");
    let unmonitored = storage
        .albums()
        .create(&NewAlbum {
            monitored: false,
            ..new_album(artist_id, ALBUM_MB_3, "C Unmonitored Track-less")
        })
        .await
        .expect("album")
        .id;
    for album in [trackless, with_track, unmonitored] {
        storage
            .albums()
            .mark_tracks_refreshed(album, at(5_000))
            .await
            .expect("stamp");
    }
    let candidates_checked_at = async |checked: i64| {
        storage
            .artists()
            .mark_discography_checked(artist_id, at(checked))
            .await
            .expect("discography check");
        refresh_candidate_ids(&storage, artist_id).await
    };

    let never_checked = refresh_candidate_ids(&storage, artist_id).await;
    let checked_with_the_stamp = candidates_checked_at(5_000).await;
    let checked_after_the_stamp = candidates_checked_at(5_001).await;

    assert_eq!(
        (Vec::new(), Vec::new(), vec![trackless]),
        (
            never_checked,
            checked_with_the_stamp,
            checked_after_the_stamp
        ),
        "only the monitored track-less album comes back, and only after a check later than \
         its stamp",
    );
}

#[tokio::test]
async fn album_mark_tracks_refreshed_on_a_missing_album_is_a_no_op() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        storage
            .albums()
            .mark_tracks_refreshed(9_999, at(5_000))
            .await
            .is_ok(),
        "stamping an album that does not exist writes nothing and is not an error",
    );
}

#[tokio::test]
async fn an_album_s_empty_search_count_counts_resets_and_reads_none_for_an_absent_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let albums = storage.albums();
    let mut counts = vec![
        albums
            .empty_search_cycles(album.id)
            .await
            .expect("the count reads"),
    ];
    for _ in 0..2 {
        albums
            .count_empty_search_cycle(album.id)
            .await
            .expect("an empty search is counted");
    }
    counts.push(
        albums
            .empty_search_cycles(album.id)
            .await
            .expect("the count reads"),
    );
    albums
        .reset_empty_search_cycles(album.id)
        .await
        .expect("the count starts again");
    counts.push(
        albums
            .empty_search_cycles(album.id)
            .await
            .expect("the count reads"),
    );
    counts.push(
        albums
            .empty_search_cycles(album.id + 1)
            .await
            .expect("the count reads"),
    );

    assert_eq!(
        vec![Some(0), Some(2), Some(0), None],
        counts,
        "an album starts at no empty search, counts each, starts again at 0, and an album \
         the table does not hold reads as none",
    );
}
