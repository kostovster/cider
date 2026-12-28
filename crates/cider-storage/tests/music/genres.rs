use std::collections::BTreeMap;

use cider_core::{
    AlbumGenres, Genre, GenreSource, MbId, TrackFile, VARIOUS_ARTISTS_MBID, VotedGenre,
};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{DueGenres, NewArtist, Storage};

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ARTIST_MB, SECOND_ARTIST_MB, THIRD_ALBUM_MB, add_artist,
    artist_fixtures, mbid, new_artist, new_track, new_track_file_at, seed_album,
};

const SOME_AT_MOST: u32 = 100;

pub fn genre(name: &str) -> Genre {
    Genre::named_by_musicbrainz(name).expect("a genre")
}

pub fn voted(genres: &[(&str, u32)]) -> Vec<VotedGenre> {
    genres
        .iter()
        .map(|&(name, votes)| VotedGenre {
            genre: genre(name),
            votes,
        })
        .collect()
}

fn votes<const N: usize>(albums: [(&str, &[(&str, u32)]); N]) -> BTreeMap<MbId, Vec<VotedGenre>> {
    BTreeMap::from(albums.map(|(mb, genres)| (mbid(mb), voted(genres))))
}

pub async fn hold_song(
    storage: &Storage,
    album_id: i64,
    number: u16,
    imported_secs: i64,
) -> TrackFile {
    let track = storage
        .tracks()
        .create(&new_track(album_id, None, 1, number, "A Song"))
        .await
        .expect("track");
    hold_file(storage, track.id, album_id, number, imported_secs).await
}

async fn hold_file(
    storage: &Storage,
    track_id: i64,
    album_id: i64,
    number: u16,
    imported_secs: i64,
) -> TrackFile {
    let path = format!("/data/music/{album_id}/{number} {imported_secs}.flac");
    storage
        .track_files()
        .insert(&new_track_file_at(track_id, &path, None, 1, imported_secs))
        .await
        .expect("file")
}

async fn due(storage: &Storage) -> Vec<DueGenres> {
    storage
        .albums()
        .genres_due(0, SOME_AT_MOST)
        .await
        .expect("the albums due")
}

async fn due_ids(storage: &Storage) -> Vec<i64> {
    due(storage)
        .await
        .iter()
        .map(|album| album.album_id)
        .collect()
}

async fn pick_none_for_all(storage: &Storage) {
    for album in due(storage).await {
        storage
            .albums()
            .record_genres(&album, None)
            .await
            .expect("record");
    }
}

#[tokio::test]
async fn noted_votes_change_only_the_artists_own_albums_that_hold_others() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let other = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Modeselektor").await;
    for (owner, mb) in [
        (artist, ALBUM_MB),
        (artist, ALBUM_MB_2),
        (artist, ALBUM_MB_3),
        (other, THIRD_ALBUM_MB),
    ] {
        let album = seed_album(&storage, owner, mb, "An Album").await;
        hold_song(&storage, album, 1, 1_000).await;
    }
    let albums = storage.albums();
    let first: &[(&str, u32)] = &[("house", 3), ("deep house", 1)];
    let listed = votes([
        (ALBUM_MB, first),
        (ALBUM_MB_2, first),
        (THIRD_ALBUM_MB, first),
    ]);
    let later: &[(&str, u32)] = &[("house", 4)];
    let listed_later = votes([(ALBUM_MB, later), (ALBUM_MB_2, &[]), (ALBUM_MB_3, &[])]);

    let mut changed = Vec::new();
    for genres in [&listed, &listed, &listed_later] {
        changed.push(albums.note_genre_votes(artist, genres).await.expect("note"));
    }
    let stored: Vec<Vec<VotedGenre>> = due(&storage)
        .await
        .into_iter()
        .map(|album| album.musicbrainz)
        .collect();

    assert_eq!(
        (
            vec![2, 0, 1],
            vec![voted(later), voted(first), vec![], vec![]]
        ),
        (changed, stored),
        "the same votes change nothing, a list that names no genre erases none, and another \
         artist's album stays",
    );
}

#[tokio::test]
async fn an_albums_genres_are_due_until_picked_and_again_once_its_files_or_votes_change() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let revoted = seed_album(&storage, artist, ALBUM_MB, "Voted Anew").await;
    let replaced = seed_album(&storage, artist, ALBUM_MB_2, "Replaced").await;
    let moved = seed_album(&storage, artist, ALBUM_MB_3, "Moved").await;
    let empty = seed_album(&storage, artist, THIRD_ALBUM_MB, "Holding Nothing").await;
    hold_song(&storage, revoted, 1, 1_000).await;
    let old = hold_song(&storage, replaced, 1, 1_000).await;
    let song = hold_song(&storage, moved, 1, 1_000).await;
    hold_song(&storage, moved, 2, 1_000).await;
    let never_picked = due_ids(&storage).await;

    pick_none_for_all(&storage).await;
    let picked = due_ids(&storage).await;

    let files = storage.track_files();
    assert!(
        files
            .relocate(&song, "/data/music/elsewhere/1.flac", 2, None)
            .await
            .expect("move the song")
    );
    storage
        .albums()
        .note_genre_votes(artist, &votes([(ALBUM_MB, &[("house", 1)])]))
        .await
        .expect("note");
    sqlx::query("DELETE FROM track_files WHERE id = ?1")
        .bind(old.id)
        .execute(storage.pool().write())
        .await
        .expect("the old copy goes");
    hold_file(&storage, old.track_id, replaced, 1, 2_000).await;

    assert_eq!(
        (
            vec![revoted, replaced, moved],
            vec![],
            vec![revoted, replaced]
        ),
        (never_picked, picked, due_ids(&storage).await),
        "album {empty} holds no file, and a song that only moved is the same song",
    );
}

#[tokio::test]
async fn the_albums_due_go_on_past_an_album_and_come_round_to_the_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let mut ids = Vec::new();
    for mb in [ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3] {
        let album = seed_album(&storage, artist, mb, "An Album").await;
        hold_song(&storage, album, 1, 1_000).await;
        ids.push(album);
    }

    let mut read = Vec::new();
    for past in [0, ids[0], ids[2]] {
        let due = storage.albums().genres_due(past, 2).await.expect("due");
        read.push(due.iter().map(|album| album.album_id).collect::<Vec<_>>());
    }

    assert_eq!(
        vec![
            vec![ids[0], ids[1]],
            vec![ids[1], ids[2]],
            vec![ids[0], ids[1]],
        ],
        read
    );
}

#[tokio::test]
async fn a_pick_reads_back_with_its_source_and_none_as_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "The Warning").await;
    let song = hold_song(&storage, album, 1, 1_000).await;
    let albums = storage.albums();
    let pick = AlbumGenres {
        genres: vec![genre("synth-pop"), genre("Newer Than the List")],
        source: GenreSource::Songs,
    };

    let mut read = vec![albums.genres(album).await.expect("before the pick")];
    let first = due(&storage).await.remove(0);
    albums
        .record_genres(&first, Some(&pick))
        .await
        .expect("record");
    read.push(albums.genres(album).await.expect("after the pick"));
    hold_file(&storage, song.track_id, album, 2, 3_000).await;
    let again = due(&storage).await.remove(0);
    albums.record_genres(&again, None).await.expect("record");
    read.push(albums.genres(album).await.expect("after a pick of none"));

    assert_eq!(vec![None, Some(pick.clone()), None], read);
    assert_eq!((None, Some(pick)), (first.picked, again.picked));
}

#[tokio::test]
async fn an_album_is_picked_from_its_artists_genres_but_for_various_artists() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    for (mb, album_mb) in [(ARTIST_MB, ALBUM_MB), (VARIOUS_ARTISTS_MBID, ALBUM_MB_2)] {
        let artist = storage
            .artists()
            .create(&NewArtist {
                genres: vec!["Nu Jazz".to_owned(), "house".to_owned()],
                ..new_artist(mb, "An Artist", root, quality, metadata)
            })
            .await
            .expect("artist");
        let album = seed_album(&storage, artist.id, album_mb, "An Album").await;
        hold_song(&storage, album, 1, 1_000).await;
    }

    let artists: Vec<Vec<Genre>> = due(&storage)
        .await
        .into_iter()
        .map(|album| album.artist)
        .collect();

    assert_eq!(
        vec![vec![genre("nu jazz"), genre("house")], vec![]],
        artists
    );
}
