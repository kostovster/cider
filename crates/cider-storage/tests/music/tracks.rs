use cider_core::{Track, VARIOUS_ARTISTS_MBID};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{NewAlbum, NewTrack, Storage, TrackUpdate};
use std::collections::HashMap;

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ALBUM_MB_4, ARTIST_MB, RECORDING_2, SECOND_ALBUM_MB,
    TRACK_MB, add_artist, album_with_tracks, artist_fixtures, listed_album, mbid, new_album,
    new_track, seed_album, seed_album_for_tracks, seed_artist, seed_two_albums, store_file,
};

#[tokio::test]
async fn track_create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    let created = repo
        .create(&new_track(album_id, Some(TRACK_MB), 1, 5, "Karma Police"))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("Karma Police", loaded.title);
    assert_eq!(Some(261_000), loaded.duration_ms);
}

#[tokio::test]
async fn track_duplicate_disc_track_within_album_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    repo.create(&new_track(album_id, None, 1, 5, "Karma Police"))
        .await
        .expect("first");
    let err = repo
        .create(&new_track(album_id, None, 1, 5, "Different"))
        .await;
    assert!(
        err.is_err(),
        "UNIQUE (album_id, disc_number, track_number) must reject a duplicate",
    );
}

#[tokio::test]
async fn track_create_accepts_a_recording_already_on_another_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let first_album = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let second_album = seed_album(&storage, artist_id, ALBUM_MB_2, "Airbag EP").await;
    let repo = storage.tracks();
    repo.create(&new_track(
        first_album,
        Some(TRACK_MB),
        1,
        5,
        "Karma Police",
    ))
    .await
    .expect("the recording's first album");

    let second = repo
        .create(&new_track(
            second_album,
            Some(TRACK_MB),
            1,
            1,
            "Karma Police",
        ))
        .await
        .map(|track| Track { id: 0, ..track });

    assert_eq!(
        Ok(Track {
            id: 0,
            album_id: second_album,
            mb_id: Some(mbid(TRACK_MB)),
            disc_number: 1,
            track_number: 1,
            title: "Karma Police".to_owned(),
            duration_ms: Some(261_000),
        }),
        second.map_err(|err| err.to_string()),
        "a recording already on one album must be storable on another album — track \
         identity is the album slot, not the recording (surrogate id masked)",
    );
}

#[tokio::test]
async fn track_by_album_lists_the_albums_tracks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    repo.create(&new_track(album_id, None, 1, 1, "Airbag"))
        .await
        .expect("t1");
    repo.create(&new_track(album_id, None, 1, 2, "Paranoid Android"))
        .await
        .expect("t2");
    let listed = repo.by_album(album_id).await.expect("by_album");
    assert_eq!(2, listed.len());
}

#[tokio::test]
async fn track_by_recording_lists_each_albums_track_of_the_recording() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let compilation = seed_album(
        &storage,
        artist_id,
        "1e477f68-c407-4eae-ad01-518528cedc2c",
        "The Best Of",
    )
    .await;
    let repo = storage.tracks();
    let mut ids = Vec::new();
    for (album_id, recording, number) in [
        (album, Some(TRACK_MB), 6),
        (album, None, 7),
        (compilation, Some(RECORDING_2), 1),
        (compilation, Some(TRACK_MB), 4),
    ] {
        ids.push(
            repo.create(&new_track(album_id, recording, 1, number, "Karma Police"))
                .await
                .expect("create")
                .id,
        );
    }

    let listed: Vec<(i64, i64)> = repo
        .by_recording(&mbid(TRACK_MB))
        .await
        .expect("by_recording")
        .into_iter()
        .map(|track| (track.album_id, track.id))
        .collect();

    assert_eq!(
        vec![(album, ids[0]), (compilation, ids[3])],
        listed,
        "the album's and the compilation's tracks of the recording, never another recording's \
         or one with none",
    );
}

#[tokio::test]
async fn track_create_with_unknown_album_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .tracks()
        .create(&new_track(9_999, None, 1, 1, "Orphan"))
        .await;
    assert!(err.is_err(), "unknown album_id must violate the FK");
}

#[tokio::test]
async fn track_update_patches_title_and_duration() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    let created = repo
        .create(&new_track(album_id, None, 1, 5, "Karma Police"))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &TrackUpdate {
                title: Some("Karma Police (Remaster)".to_owned()),
                duration_ms: Some(Some(262_000)),
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!("Karma Police (Remaster)", updated.title);
    assert_eq!(Some(262_000), updated.duration_ms);
    assert_eq!(created.track_number, updated.track_number);
}

async fn tracks_without_length(storage: &Storage) -> (i64, i64) {
    const RECORDING_3: &str = "c5e2f0e7-7e2a-4b1e-9f1a-000000000003";
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    let monitored = seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await;
    let unmonitored = storage
        .albums()
        .create(&NewAlbum {
            monitored: false,
            ..new_album(artist_id, SECOND_ALBUM_MB, "Kid A")
        })
        .await
        .expect("create the unmonitored album")
        .id;
    let lengthless = |album_id, recording, number, title| NewTrack {
        duration_ms: None,
        ..new_track(album_id, Some(recording), 1, number, title)
    };
    for track in [
        lengthless(monitored, RECORDING_2, 1, "Airbag"),
        lengthless(monitored, TRACK_MB, 2, "Paranoid Android"),
        lengthless(unmonitored, RECORDING_3, 1, "Everything in Its Right Place"),
        new_track(unmonitored, Some(TRACK_MB), 1, 2, "Paranoid Android"),
    ] {
        storage
            .tracks()
            .create(&track)
            .await
            .expect("create a track");
    }
    (monitored, unmonitored)
}

#[tokio::test]
async fn recordings_without_length_are_those_of_monitored_albums_newest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    tracks_without_length(&storage).await;

    let recordings = storage
        .tracks()
        .recordings_without_length()
        .await
        .expect("the recordings read");

    assert_eq!(
        vec![mbid(TRACK_MB), mbid(RECORDING_2)],
        recordings,
        "the monitored album's two lengthless recordings, the newer track's first; the \
         unmonitored album's is left out",
    );
}

#[tokio::test]
async fn a_recording_length_fills_only_the_tracks_storing_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (monitored, unmonitored) = tracks_without_length(&storage).await;

    let filled = storage
        .tracks()
        .fill_recording_length(&mbid(TRACK_MB), 300_000)
        .await
        .expect("the length is written");
    let lengths = |album_id| {
        let storage = storage.clone();
        async move {
            storage
                .tracks()
                .by_album(album_id)
                .await
                .expect("the tracks read")
                .into_iter()
                .map(|track| (track.title, track.duration_ms))
                .collect::<Vec<_>>()
        }
    };

    assert_eq!(
        (
            1,
            vec![
                ("Airbag".to_owned(), None),
                ("Paranoid Android".to_owned(), Some(300_000)),
            ],
            vec![
                ("Everything in Its Right Place".to_owned(), None),
                ("Paranoid Android".to_owned(), Some(261_000)),
            ],
        ),
        (filled, lengths(monitored).await, lengths(unmonitored).await),
        "the recording's track with no length takes it; its track with a length keeps its own",
    );
}

#[tokio::test]
async fn the_uncredited_compilation_tracks_are_the_ones_holding_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let various = add_artist(&storage, fixtures, VARIOUS_ARTISTS_MBID, "Various Artists").await;
    let radiohead = add_artist(&storage, fixtures, ARTIST_MB, "Radiohead").await;
    let uncredited = album_with_tracks(&storage, various, ALBUM_MB, 2).await;
    let credited = album_with_tracks(&storage, various, ALBUM_MB_2, 2).await;
    album_with_tracks(&storage, various, ALBUM_MB_3, 1).await;
    let single_artist = album_with_tracks(&storage, radiohead, ALBUM_MB_4, 1).await;
    for (track, path) in [
        (uncredited.1[0], "/data/music/a/01.flac"),
        (uncredited.1[1], "/data/music/a/02.flac"),
        (credited.1[0], "/data/music/b/01.flac"),
        (single_artist.1[0], "/data/music/c/01.flac"),
    ] {
        store_file(&storage, track, path).await;
    }
    let repo = storage.tracks();
    repo.fill_artist_credits(
        credited.0,
        &HashMap::from([(credited.1[0], "Thom Yorke".to_owned())]),
    )
    .await
    .expect("the credit is stored");

    assert_eq!(
        uncredited.1,
        repo.uncredited_compilation_tracks()
            .await
            .expect("the tracks read")
            .into_iter()
            .map(|track| track.id)
            .collect::<Vec<_>>(),
        "neither a credited track, nor a compilation's track holding no file, nor one of an \
         artist's own album",
    );
}

#[tokio::test]
async fn a_recording_s_credit_fills_only_the_tracks_storing_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let repo = storage.tracks();
    let mut ids = Vec::new();
    for (album_id, number, recording) in [
        (albums.first, 1, TRACK_MB),
        (albums.first, 2, RECORDING_2),
        (albums.second, 1, TRACK_MB),
    ] {
        ids.push(
            repo.create(&new_track(album_id, Some(recording), 1, number, "Airbag"))
                .await
                .expect("the track is created")
                .id,
        );
    }
    let first = HashMap::from([(ids[0], "Thom Yorke".to_owned())]);
    repo.fill_artist_credits(albums.first, &first)
        .await
        .expect("the first credit is stored");

    let filled = repo
        .fill_recording_credit(&mbid(TRACK_MB), "Radiohead")
        .await
        .expect("the recording's credit is stored");

    assert_eq!(
        (
            1,
            first,
            HashMap::from([(ids[2], "Radiohead".to_owned())]),
            true,
        ),
        (
            filled,
            repo.artist_credits(albums.first)
                .await
                .expect("the credits read"),
            repo.artist_credits(albums.second)
                .await
                .expect("the credits read"),
            repo.fill_recording_credit(&mbid(RECORDING_2), "")
                .await
                .is_err(),
        ),
        "the recording's track with no credit takes it, one with a credit and another \
         recording's keep theirs, and an empty credit is refused",
    );
}

#[tokio::test]
async fn an_artist_credit_fills_only_a_track_of_the_album_storing_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let repo = storage.tracks();
    let mut ids = Vec::new();
    for (album_id, number) in [(albums.first, 1), (albums.first, 2), (albums.second, 1)] {
        ids.push(
            repo.create(&new_track(album_id, None, 1, number, "Airbag"))
                .await
                .expect("the track is created")
                .id,
        );
    }
    let credits = |credit: &str| ids.iter().map(|id| (*id, credit.to_owned())).collect();
    let first = HashMap::from([(ids[0], "Thom Yorke".to_owned())]);
    repo.fill_artist_credits(albums.first, &first)
        .await
        .expect("the first credit is stored");

    let filled = repo
        .fill_artist_credits(albums.first, &credits("Björk feat. Thom Yorke"))
        .await
        .expect("the credits are stored");
    let refused = repo
        .fill_artist_credits(albums.second, &credits(""))
        .await
        .is_err();

    assert_eq!(
        (
            1,
            true,
            HashMap::from([
                (ids[0], "Thom Yorke".to_owned()),
                (ids[1], "Björk feat. Thom Yorke".to_owned()),
            ]),
            HashMap::new(),
        ),
        (
            filled,
            refused,
            repo.artist_credits(albums.first)
                .await
                .expect("the credits read"),
            repo.artist_credits(albums.second)
                .await
                .expect("the credits read"),
        ),
        "a stored credit stays, another album's track is not touched, and an empty credit is \
         refused",
    );
}

#[tokio::test]
async fn track_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    let created = repo
        .create(&new_track(album_id, None, 1, 5, "Karma Police"))
        .await
        .expect("create");
    repo.delete(created.id, at(5_000)).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn a_track_s_own_search_stamp_reads_back() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_searched(album.paranoid, at(7_000))
        .await
        .expect("the track is stamped");

    assert_eq!(
        HashMap::from([(album.paranoid, at(7_000))]),
        tracks
            .last_searched(album.id)
            .await
            .expect("the stamps read"),
        "only the stamped track has a stamp",
    );
}
