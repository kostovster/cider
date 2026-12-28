use std::collections::BTreeMap;

use cider_core::{AlbumGenres, GenreSource, VARIOUS_ARTISTS_MBID};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{DueLook, LooksDue, PlexLook, PlexSettingsUpdate, Storage};

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ALBUM_MB_4, ARTIST_MB, SECOND_ARTIST_MB, add_artist,
    artist_fixtures, mbid, new_album, seed_album,
};
use crate::genres::{genre, hold_song, voted};

const VOTES_KEPT_SINCE: i64 = 1_000_000;
const NOW: i64 = 1_100_000;
const IMPORTED: i64 = 900_000;

// Ten minutes to settle, and votes waited for since the second before.
fn while_votes_come() -> LooksDue {
    LooksDue {
        now: at(NOW),
        settled_before: at(NOW - 600),
        unvoted_since: at(VOTES_KEPT_SINCE - 1),
    }
}

async fn votes_kept_since(storage: &Storage, second: i64) {
    sqlx::query(
        "UPDATE _sqlx_migrations SET installed_on = datetime(?1, 'unixepoch') WHERE version = 141",
    )
    .bind(second)
    .execute(storage.pool().write())
    .await
    .expect("the day votes came in");
}

async fn vote(storage: &Storage, artist: i64, release_group: &str, name: &str) {
    storage
        .albums()
        .note_genre_votes(
            artist,
            &BTreeMap::from([(mbid(release_group), voted(&[(name, 1)]))]),
        )
        .await
        .expect("votes");
}

// Each album takes the genre it has a vote for, or none.
async fn pick_all(storage: &Storage) {
    let albums = storage.albums();
    for due in albums.genres_due(0, 100).await.expect("albums due") {
        let genres: Vec<_> = due
            .musicbrainz
            .iter()
            .map(|vote| vote.genre.clone())
            .collect();
        let picked = (!genres.is_empty()).then_some(AlbumGenres {
            genres,
            source: GenreSource::MusicBrainz,
        });
        albums
            .record_genres(&due, picked.as_ref())
            .await
            .expect("record the pick");
    }
}

async fn due(storage: &Storage, when: LooksDue) -> Vec<DueLook> {
    storage
        .plex_looks()
        .due(when, 100)
        .await
        .expect("the due albums")
}

async fn due_ids(storage: &Storage, when: LooksDue) -> Vec<i64> {
    due(storage, when)
        .await
        .iter()
        .map(|look| look.album_id)
        .collect()
}

// Look at every due album; each is due again a day later.
async fn look_at_all(storage: &Storage, look: &PlexLook) {
    for album in due(storage, while_votes_come()).await {
        storage
            .plex_looks()
            .record(&album, look, at(NOW + 86_400))
            .await
            .expect("record the look");
    }
}

fn written(name: &str) -> PlexLook {
    PlexLook {
        entry: Some("101".to_owned()),
        genre: Some(vec![genre(name)]),
        style: None,
        cover_put_up: false,
        covers_sought_at: Some(at(NOW)),
    }
}

#[tokio::test]
async fn what_cider_did_to_an_entry_is_kept_for_each_part_of_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    votes_kept_since(&storage, VOTES_KEPT_SINCE).await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "An Album").await;
    hold_song(&storage, album, 1, IMPORTED).await;
    vote(&storage, artist, ALBUM_MB, "house").await;
    pick_all(&storage).await;
    let looks = [
        PlexLook::default(),
        written("house"),
        PlexLook {
            style: Some(vec![genre("techno"), genre("house")]),
            cover_put_up: true,
            covers_sought_at: None,
            ..written("electro")
        },
        PlexLook {
            genre: None,
            ..written("house")
        },
    ];

    let mut kept = Vec::new();
    for look in &looks {
        let album = due(&storage, while_votes_come()).await.remove(0);
        storage
            .plex_looks()
            .record(&album, look, at(NOW))
            .await
            .expect("record the look");
        kept.push(due(&storage, while_votes_come()).await.remove(0).last);
    }

    assert_eq!(looks.map(Some).to_vec(), kept);
}

#[tokio::test]
async fn an_album_is_due_again_at_its_time_or_once_its_files_place_or_genres_change() {
    let TestStorage { storage, dir: _dir } = storage().await;
    votes_kept_since(&storage, VOTES_KEPT_SINCE).await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let mut albums = Vec::new();
    for release_group in [ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ALBUM_MB_4] {
        let album = seed_album(&storage, artist, release_group, "An Album").await;
        hold_song(&storage, album, 1, IMPORTED).await;
        vote(&storage, artist, release_group, "house").await;
        albums.push(album);
    }
    pick_all(&storage).await;
    let at_first = due(&storage, while_votes_come()).await;
    look_at_all(&storage, &written("house")).await;
    let after_the_look = due_ids(&storage, while_votes_come()).await;

    hold_song(&storage, albums[0], 2, IMPORTED + 1).await;
    sqlx::query(
        "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
         VALUES (?1, 'album', ?2, 'copy_settled', 'moved', '{}')",
    )
    .bind(IMPORTED)
    .bind(albums[1])
    .execute(storage.pool().write())
    .await
    .expect("a move");
    vote(&storage, artist, ALBUM_MB_3, "techno").await;
    let before_the_pick = due_ids(&storage, while_votes_come()).await;
    pick_all(&storage).await;
    let changed = due(&storage, while_votes_come()).await;
    let a_day_later = LooksDue {
        now: at(NOW + 86_400),
        ..while_votes_come()
    };

    assert_eq!(
        vec![(None, 0); 4],
        at_first
            .iter()
            .map(|album| (album.last.clone(), album.asked))
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        (vec![], albums[..2].to_vec()),
        (after_the_look, before_the_pick),
        "an album whose genres are to be picked over newer votes waits for the pick",
    );
    assert_eq!(
        albums[..3]
            .iter()
            .map(|album| (*album, Some(written("house")), 0))
            .collect::<Vec<_>>(),
        changed
            .into_iter()
            .map(|album| (album.album_id, album.last, album.asked))
            .collect::<Vec<_>>(),
        "a song, a move and other genres each start the count anew",
    );
    let unchanged = due(&storage, a_day_later).await.into_iter().last();
    assert_eq!(
        Some((albums[3], 1)),
        unchanged.map(|album| (album.album_id, album.asked)),
        "one that did not change is due at its time, counted",
    );
}

#[tokio::test]
async fn an_album_no_list_has_named_yet_waits_a_week_or_for_its_artists_list() {
    let TestStorage { storage, dir: _dir } = storage().await;
    votes_kept_since(&storage, VOTES_KEPT_SINCE).await;
    let fixtures = artist_fixtures(&storage).await;
    let read = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let unread = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Modeselektor").await;
    let various = add_artist(&storage, fixtures, VARIOUS_ARTISTS_MBID, "Various Artists").await;
    let listed = seed_album(&storage, read, ALBUM_MB, "Listed").await;
    let hidden = storage
        .albums()
        .create_left_out(&new_album(read, ALBUM_MB_2, "Hidden"))
        .await
        .expect("a hidden album")
        .id;
    let waiting = seed_album(&storage, unread, ALBUM_MB_3, "Waiting").await;
    let compilation = seed_album(&storage, various, ALBUM_MB_4, "Compilation").await;
    let all = vec![listed, hidden, waiting, compilation];
    for album in &all {
        hold_song(&storage, *album, 1, IMPORTED).await;
    }
    for artist in [read, various] {
        storage
            .artists()
            .mark_discography_checked(artist, at(VOTES_KEPT_SINCE))
            .await
            .expect("the check");
    }
    pick_all(&storage).await;
    let after_the_wait = LooksDue {
        unvoted_since: at(VOTES_KEPT_SINCE),
        ..while_votes_come()
    };

    let while_votes_come = due_ids(&storage, while_votes_come()).await;
    let later = due_ids(&storage, after_the_wait).await;

    assert_eq!((vec![listed], all), (while_votes_come, later));
}

#[tokio::test]
async fn an_album_waits_until_its_newest_song_is_old_enough_and_new_ones_go_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    votes_kept_since(&storage, VOTES_KEPT_SINCE).await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let mut albums = Vec::new();
    for (release_group, imported) in [
        (ALBUM_MB, IMPORTED),
        (ALBUM_MB_2, NOW - 599),
        (ALBUM_MB_3, NOW - 600),
    ] {
        let album = seed_album(&storage, artist, release_group, "An Album").await;
        vote(&storage, artist, release_group, "house").await;
        albums.push((album, imported));
    }
    hold_song(&storage, albums[0].0, 1, albums[0].1).await;
    pick_all(&storage).await;
    for album in due(&storage, while_votes_come()).await {
        storage
            .plex_looks()
            .record(&album, &PlexLook::default(), at(NOW - 1))
            .await
            .expect("record the look");
    }
    for (album, imported) in &albums[1..] {
        hold_song(&storage, *album, 1, *imported).await;
    }
    pick_all(&storage).await;

    assert_eq!(
        vec![albums[2].0, albums[0].0],
        due_ids(&storage, while_votes_come()).await,
    );
}

#[tokio::test]
async fn another_server_or_music_section_starts_every_album_anew() {
    let TestStorage { storage, dir: _dir } = storage().await;
    votes_kept_since(&storage, VOTES_KEPT_SINCE).await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Hot Chip").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "An Album").await;
    hold_song(&storage, album, 1, IMPORTED).await;
    vote(&storage, artist, ALBUM_MB, "house").await;
    pick_all(&storage).await;
    let saved = PlexSettingsUpdate {
        url: Some("http://192.0.2.10:32400".to_owned()),
        token: None,
        movies_section: None,
        series_section: None,
        music_section: Some("7".to_owned()),
        genres_and_covers: true,
    };
    storage.plex_settings().put(&saved, 1).await.expect("save");

    let mut looked_at = Vec::new();
    for settings in [
        PlexSettingsUpdate {
            movies_section: Some("1".to_owned()),
            genres_and_covers: false,
            ..saved.clone()
        },
        PlexSettingsUpdate {
            music_section: Some("8".to_owned()),
            ..saved.clone()
        },
        PlexSettingsUpdate {
            url: Some("http://192.0.2.11:32400".to_owned()),
            music_section: Some("8".to_owned()),
            ..saved
        },
    ] {
        look_at_all(&storage, &written("house")).await;
        storage
            .plex_settings()
            .put(&settings, 2)
            .await
            .expect("save");
        looked_at.push(due(&storage, while_votes_come()).await.is_empty());
    }

    assert_eq!(vec![true, false, false], looked_at);
}
