use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_test_support::FakeDownloadClient;

use crate::acquire::test_support::no_throttle;

use super::super::music_search_once;
use super::{
    Enqueued, MusicFixture, MusicTorrent, QUEEN_JAZZ_TRACKS, RELEASE_TITLE, enqueued_slugs,
    grabbed_once, numbered_flacs, owned_titles, qbit_router, quiet_collaborators,
    seed_album_with_titles, seed_download_client, seed_indexer, serve_music_torrents,
};

// Release identity (music). An indexer answers the `"{artist} {album}"`
// query with every release whose name carries the searched words: the
// top-ranked torrent can be another album by the artist, another artist's
// album, or a release whose files cannot hold the wanted tracklist, and the
// album loop, search-missing and the ranked picker must keep only the album's
// own releases. Every torrent below is an http `.torrent` served with a real
// file list, so these tests hold both layers the identity check has — the
// name and the file list.

const LED_ZEPPELIN_II_TRACKS: [&str; 9] = [
    "Whole Lotta Love",
    "What Is and What Should Never Be",
    "The Lemon Song",
    "Thank You",
    "Heartbreaker",
    "Living Loving Maid (She's Just a Woman)",
    "Ramble On",
    "Moby Dick",
    "Bring It On Home",
];
// A different tracklist — only the titles tell the two albums apart.
const LED_ZEPPELIN_I_TRACKS: [&str; 9] = [
    "Good Times Bad Times",
    "Babe I'm Gonna Leave You",
    "You Shook Me",
    "Dazed and Confused",
    "Your Time Is Gonna Come",
    "Black Mountain Side",
    "Communication Breakdown",
    "I Can't Quit You Baby",
    "How Many More Times",
];
const LED_ZEPPELIN_II_RELEASE: &str = "Led Zeppelin - Led Zeppelin II (1969) [FLAC]";
const LED_ZEPPELIN_I_RELEASE: &str = "Led Zeppelin - Led Zeppelin (1969) [FLAC]";

// Another artist's thirteen-track album whose release name carries both searched words, `Queen` and `Jazz`.
const TRAVLIN_LIGHT_TRACKS: [&str; 13] = [
    "Trav'lin' Light",
    "Poetry Man",
    "I'm Gonna Live Till I Die",
    "Georgia Rose",
    "Gee Baby Ain't I Good to You",
    "Don't Cry Baby",
    "Quiet Nights of Quiet Stars (Corcovado)",
    "I Want a Little Boy",
    "Moody's Mood for Love",
    "Simply Beautiful",
    "How Long Has This Been Going On",
    "What Love Has Joined Together",
    "Hard Times",
];

const GENESIS_DUKE_TRACKS: [&str; 12] = [
    "Behind the Lines",
    "Duchess",
    "Guide Vocal",
    "Man of Our Times",
    "Misunderstanding",
    "Heathaze",
    "Turn It On Again",
    "Alone Tonight",
    "Cul-de-sac",
    "Please Don't Ask",
    "Duke's Travels",
    "Duke's End",
];
// The album's four singles — tracks of the album, far too few to be it.
const DUKE_SINGLES_TRACKS: [&str; 4] = [
    "Turn It On Again",
    "Behind the Lines",
    "Misunderstanding",
    "Duchess",
];

const NOTHING_ENQUEUED: Enqueued = Enqueued {
    count: 0,
    last: None,
};

#[tokio::test]
async fn the_loop_grabs_the_wanted_album_when_another_album_by_the_artist_outranks_it() {
    let enqueued = loop_enqueued(
        "Led Zeppelin",
        "Led Zeppelin II",
        &LED_ZEPPELIN_II_TRACKS,
        &[
            MusicTorrent {
                slug: "led-zeppelin-i",
                title: LED_ZEPPELIN_I_RELEASE,
                seeders: 150,
                files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
            },
            MusicTorrent {
                slug: "led-zeppelin-ii",
                title: LED_ZEPPELIN_II_RELEASE,
                seeders: 5,
                files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
            },
        ],
    )
    .await;
    assert_eq!(
        grabbed_once("led-zeppelin-ii"),
        enqueued,
        "the wanted album's own torrent is grabbed, not the artist's other album ranked above it",
    );
}

#[tokio::test]
async fn the_loop_does_not_grab_another_album_by_the_artist() {
    let enqueued = loop_enqueued(
        "Led Zeppelin",
        "Led Zeppelin II",
        &LED_ZEPPELIN_II_TRACKS,
        &[MusicTorrent {
            slug: "led-zeppelin-i",
            title: LED_ZEPPELIN_I_RELEASE,
            seeders: 150,
            files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
        }],
    )
    .await;
    assert_eq!(
        NOTHING_ENQUEUED, enqueued,
        "another album by the artist must not be grabbed for Led Zeppelin II",
    );
}

#[tokio::test]
async fn the_loop_does_not_grab_another_artists_album_sharing_the_searched_words() {
    let enqueued = loop_enqueued(
        "Queen",
        "Jazz",
        &QUEEN_JAZZ_TRACKS,
        &[MusicTorrent {
            slug: "travlin-light",
            title: "Queen Latifah - Trav'lin' Light (2007) [Jazz] [FLAC]",
            seeders: 150,
            files: numbered_flacs(&TRAVLIN_LIGHT_TRACKS),
        }],
    )
    .await;
    assert_eq!(
        NOTHING_ENQUEUED, enqueued,
        "another artist's album must not be grabbed for Queen - Jazz",
    );
}

#[tokio::test]
async fn the_loop_does_not_grab_a_torrent_too_small_to_hold_the_album_even_when_its_name_matches() {
    let enqueued = loop_enqueued(
        "Genesis",
        "Duke",
        &GENESIS_DUKE_TRACKS,
        &[MusicTorrent {
            slug: "duke-singles",
            title: "Genesis - Duke (1980) [FLAC]",
            seeders: 150,
            files: numbered_flacs(&DUKE_SINGLES_TRACKS),
        }],
    )
    .await;
    assert_eq!(
        NOTHING_ENQUEUED, enqueued,
        "a four-file torrent cannot be the twelve-track album, whatever its name says",
    );
}

#[tokio::test]
async fn search_missing_grabs_the_wanted_album_when_another_album_by_the_artist_outranks_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_album_with_titles(
        &storage,
        "Led Zeppelin",
        "Led Zeppelin II",
        &owned_titles(&LED_ZEPPELIN_II_TRACKS),
        Some(at(100)),
    )
    .await;
    seed_download_client(&storage).await;
    let fixture = serve_music_torrents(&[
        MusicTorrent {
            slug: "led-zeppelin-i",
            title: LED_ZEPPELIN_I_RELEASE,
            seeders: 150,
            files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
        },
        MusicTorrent {
            slug: "led-zeppelin-ii",
            title: LED_ZEPPELIN_II_RELEASE,
            seeders: 5,
            files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
        },
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");

    let routed = qbit_router(&client);
    let _summary = super::super::search_artist_missing_now(
        collaborators.as_ref(),
        &routed,
        &artist,
        at(10_000),
    )
    .await;

    assert_eq!(
        grabbed_once("led-zeppelin-ii"),
        enqueued_slugs(&client, &fixture.tracker),
        "search-missing grabs the wanted album's own torrent, not the artist's other album ranked above it",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_picker_does_not_offer_another_album_by_the_artist() {
    use cider_api::music_routes::port::ArtistLibrary;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_album_with_titles(
        &storage,
        "Led Zeppelin",
        "Led Zeppelin II",
        &owned_titles(&LED_ZEPPELIN_II_TRACKS),
        Some(at(100)),
    )
    .await;
    let fixture = serve_music_torrents(&[
        MusicTorrent {
            slug: "led-zeppelin-i",
            title: LED_ZEPPELIN_I_RELEASE,
            seeders: 150,
            files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
        },
        MusicTorrent {
            slug: "led-zeppelin-ii",
            title: LED_ZEPPELIN_II_RELEASE,
            seeders: 5,
            files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
        },
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let offered: Vec<String> =
        ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
            .await
            .expect("the picker search succeeds")
            .releases
            .into_iter()
            .map(|release| release.title)
            .collect();

    assert_eq!(
        vec![LED_ZEPPELIN_II_RELEASE.to_owned()],
        offered,
        "the picker offers only the wanted album's torrent, not the artist's other album",
    );
    storage.close().await;
}

async fn seed_led_zeppelin_ii_with_an_optional_bonus(
    storage: &Storage,
) -> (i64, i64, MusicFixture) {
    let mut titles = owned_titles(&LED_ZEPPELIN_II_TRACKS);
    titles.push("La La".to_owned());
    let (artist_id, album_id, track_ids) = seed_album_with_titles(
        storage,
        "Led Zeppelin",
        "Led Zeppelin II",
        &titles,
        Some(at(100)),
    )
    .await;
    storage
        .tracks()
        .mark_edition_extras(
            album_id,
            &track_ids[LED_ZEPPELIN_II_TRACKS.len()..],
            at(200),
        )
        .await
        .expect("the bonus track is marked optional");
    let fixture = serve_music_torrents(&[MusicTorrent {
        slug: "led-zeppelin-ii",
        title: LED_ZEPPELIN_II_RELEASE,
        seeders: 5,
        files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
    }])
    .await;
    seed_indexer(storage, "primary", &fixture.indexer).await;
    (artist_id, album_id, fixture)
}

#[tokio::test]
async fn the_loop_grabs_the_standard_edition_of_an_album_whose_bonus_track_is_optional() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, _album_id, fixture) =
        seed_led_zeppelin_ii_with_an_optional_bonus(&storage).await;
    seed_download_client(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let _metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(
        grabbed_once("led-zeppelin-ii"),
        enqueued_slugs(&client, &fixture.tracker),
        "a torrent holding the standard edition holds every wanted track: the optional \
             bonus is not looked for",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_picker_offers_the_standard_edition_of_an_album_whose_bonus_track_is_optional() {
    use cider_api::music_routes::port::ArtistLibrary;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _fixture) =
        seed_led_zeppelin_ii_with_an_optional_bonus(&storage).await;
    let collaborators = quiet_collaborators(&storage);

    let offered: Vec<String> =
        ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
            .await
            .expect("the picker search succeeds")
            .releases
            .into_iter()
            .map(|release| release.title)
            .collect();

    assert_eq!(
        vec![LED_ZEPPELIN_II_RELEASE.to_owned()],
        offered,
        "the picker offers the standard edition's torrent: the optional bonus is not \
             looked for",
    );
    storage.close().await;
}

// An album with no tracklist yet has nothing to check a file list against,
// so the picker judges its releases by name alone: the correctly named one
// is offered whatever its files hold, without a fetch, and another album's
// release is not offered.
#[tokio::test]
async fn the_picker_judges_a_track_less_albums_releases_by_name_alone() {
    use cider_api::music_routes::port::ArtistLibrary;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) =
        seed_album_with_titles(&storage, "Pink Floyd", "Animals", &[], Some(at(100))).await;
    let fixture = serve_music_torrents(&[
        MusicTorrent {
            slug: "animals",
            title: RELEASE_TITLE,
            seeders: 80,
            files: numbered_flacs(&["Pigs"]),
        },
        MusicTorrent {
            slug: "meddle",
            title: "Pink Floyd - Meddle (1971) [FLAC]",
            seeders: 150,
            files: numbered_flacs(&["Echoes"]),
        },
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let offered: Vec<String> =
        ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
            .await
            .expect("the picker search succeeds")
            .releases
            .into_iter()
            .map(|release| release.title)
            .collect();

    assert_eq!(
        vec![RELEASE_TITLE.to_owned()],
        offered,
        "the release named for the album is offered and the other album's is not",
    );
    let fetched = fixture
        .tracker
        .received_requests()
        .await
        .expect("the tracker mock records its requests");
    assert!(
        fetched.is_empty(),
        "no .torrent is fetched without a tracklist to check it against: {fetched:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_loop_grabs_a_correctly_named_torrent_whose_files_are_the_album() {
    let enqueued = loop_enqueued(
        "Queen",
        "Jazz",
        &QUEEN_JAZZ_TRACKS,
        &[MusicTorrent {
            slug: "queen-jazz",
            title: "Queen - Jazz (1978) [FLAC]",
            seeders: 40,
            files: numbered_flacs(&QUEEN_JAZZ_TRACKS),
        }],
    )
    .await;
    assert_eq!(
        grabbed_once("queen-jazz"),
        enqueued,
        "the album's own correctly named torrent is grabbed",
    );
}

#[tokio::test]
async fn the_loop_grabs_a_scene_named_torrent_whose_files_are_the_album() {
    let files = (1..)
        .zip(QUEEN_JAZZ_TRACKS)
        .map(|(number, title): (u8, &str)| {
            format!(
                "{number:02}-queen-{}.flac",
                title.to_lowercase().replace('\'', "").replace(' ', "_")
            )
        })
        .chain(["00-queen-jazz-web-2011.nfo".to_owned()])
        .collect();
    let enqueued = loop_enqueued(
        "Queen",
        "Jazz",
        &QUEEN_JAZZ_TRACKS,
        &[MusicTorrent {
            slug: "queen-jazz-web",
            title: "Queen-Jazz-WEB-2011-ENRiCH",
            seeders: 40,
            files,
        }],
    )
    .await;
    assert_eq!(
        grabbed_once("queen-jazz-web"),
        enqueued,
        "the album's own scene-named torrent is grabbed",
    );
}

async fn loop_enqueued(
    artist: &str,
    album: &str,
    tracks: &[&str],
    torrents: &[MusicTorrent<'_>],
) -> Enqueued {
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_album_with_titles(
        &storage,
        artist,
        album,
        &owned_titles(tracks),
        Some(at(100)),
    )
    .await;
    seed_download_client(&storage).await;
    let fixture = serve_music_torrents(torrents).await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let _metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    let enqueued = enqueued_slugs(&client, &fixture.tracker);
    storage.close().await;
    enqueued
}
