use super::*;

// The real folders' MP3 and M4A files are staged as FLAC under their own
// stems, each with a disc tag.

const WATER_4_THE_SOUL: EditionAlbum = EditionAlbum {
    artist: "9b62a8a3-fcd5-4b51-a970-0f08a440ed6d",
    artist_name: "Gramatik",
    release_group: "41339d38-1a6b-474e-b5e5-359798551c34",
    title: "Water 4 the Soul",
    first_release: "2009-07-29",
    fixture: "water_4_the_soul",
};
const WATER_4_THE_SOUL_CD: &str = "fff6387a-2359-498c-8da3-82ba43c27f45";
const WATER_4_THE_SOUL_DIGITAL: &str = "e735aeec-3772-4ab8-b33a-dc2933625272";
const WATER_4_THE_SOUL_HELD: Held = Held {
    folder: "Water 4 the Soul (2009)",
    lengths_ms: &[
        227_647, 275_541, 246_315, 260_000, 255_978, 431_351, 273_036, 275_000,
    ],
};
const GUITAR_MADNESS: EditionFile = EditionFile {
    name: "09 Guitar Madness.flac",
    disc: 1,
    track: 9,
    title: "Guitar Madness",
    length_ms: 308_387,
    album: "Water For The Soul",
    album_artist: "Gramatik",
    release: None,
    release_group: None,
    recording: None,
};

const LEFTISM: EditionAlbum = EditionAlbum {
    artist: "369fbad4-6fa4-4dae-9842-a69826cd359d",
    artist_name: "Leftfield",
    release_group: "9345480c-e2d2-3cb9-9205-88c8a70e911d",
    title: "Leftism",
    first_release: "1995-01-30",
    fixture: "leftism",
};
const LEFTISM_CD: &str = "b1d94363-3005-4728-a409-990ae362bb32";
const LEFTISM_VINYL: &str = "59b3cf63-88ec-34c2-b736-a596a0ba4610";
const LEFTISM_TWO_CD: &str = "cabcb5a9-4379-3ee6-99c9-7b9de165b7be";
const LEFTISM_HELD: Held = Held {
    folder: "Leftism",
    lengths_ms: &[
        459_755, 453_224, 314_358, 423_079, 382_746, 226_482, 434_286, 390_792, 344_163, 411_507,
        345_809,
    ],
};
const LEFTISM_DISC_2: [EditionFile; 7] = [
    leftism_remixed(
        "02 - 01 - Afro-Ride.flac",
        1,
        "Afro-Ride",
        552_307,
        "b55933b1-05dd-4ec2-96aa-00262cfade09",
    ),
    leftism_remixed(
        "02 - 02 - Release the Pressure (Release One).flac",
        2,
        "Release the Pressure (Release One)",
        441_025,
        "73065ac0-f973-49aa-bdb7-96d428ba2972",
    ),
    leftism_remixed(
        "02 - 03 - Original (live dub).flac",
        3,
        "Original (live dub)",
        451_422,
        "727bd765-2207-4cfd-b633-3dd658a78f42",
    ),
    leftism_remixed(
        "02 - 04 - Filter Fish.flac",
        4,
        "Filter Fish",
        461_479,
        "b095513c-8ddd-462e-b489-b6a9f61b28fa",
    ),
    leftism_remixed(
        "02 - 05 - Afro-Central.flac",
        5,
        "Afro-Central",
        463_987,
        "cf21bed6-0a29-4e67-9334-1fad274dde53",
    ),
    leftism_remixed(
        "02 - 06 - Release the Pressure (Release Four).flac",
        6,
        "Release the Pressure (Release Four)",
        301_949,
        "9b58dace-9cc2-4a42-98cf-b45b7738971a",
    ),
    leftism_remixed(
        "02 - 07 - Cut for Life.flac",
        7,
        "Cut for Life",
        427_180,
        "6507cfb1-1e05-43c3-90c1-03ac6802134d",
    ),
];

const HE_KEEPS_ME_ALIVE: EditionAlbum = EditionAlbum {
    artist: "076b616f-399d-41d6-881e-fcb47505912b",
    artist_name: "Sally Shapiro",
    release_group: "a4e851b2-7fd6-4324-a843-495726ff5d86",
    title: "He Keeps Me Alive",
    first_release: "2008-05-02",
    fixture: "he_keeps_me_alive",
};
const HE_KEEPS_ME_ALIVE_DIGITAL: &str = "cdb90fbb-0829-4419-b2f8-e03603454bcf";
const HE_KEEPS_ME_ALIVE_VINYL: &str = "5b8d1487-dcc5-4ea5-a3ab-d2c0bc9a38ab";
const HE_KEEPS_ME_ALIVE_HELD: Held = Held {
    folder: "He Keeps Me Alive (2008)",
    lengths_ms: &[311_520],
};
const HE_KEEPS_ME_ALIVE_DISC_2: [EditionFile; 2] = [
    EditionFile {
        name: "02 - 02 - I Know You're My Love (Juan MacLean Remix).flac",
        disc: 2,
        track: 2,
        title: "I Know You're My Love (Juan MacLean Remix)",
        length_ms: 478_145,
        album: "He Keeps Me Alive  (disc 2: Dancing)",
        album_artist: "Sally Shapiro",
        release: Some("4e621a8c-eefb-4473-82cd-ea9c3165521a"),
        release_group: Some(HE_KEEPS_ME_ALIVE.release_group),
        recording: Some("4c3c30ac-0ee1-423f-bfed-85d448bac21a"),
    },
    EditionFile {
        name: "02 - 03 - Time To Let Go (Lindstrom Remix).flac",
        disc: 2,
        track: 3,
        title: "Time To Let Go (Lindstrøm Remix)",
        length_ms: 654_054,
        album: "He Keeps Me Alive  (disc 2: Dancing)",
        album_artist: "Sally Shapiro",
        release: Some(HE_KEEPS_ME_ALIVE_VINYL),
        release_group: Some(HE_KEEPS_ME_ALIVE.release_group),
        recording: Some("5688346f-0392-496c-8b7a-ca5740f4f809"),
    },
];

const ART_AND_CASH: EditionAlbum = EditionAlbum {
    artist: "8a7a4e72-a099-425f-8238-80706fc1c746",
    artist_name: "Modeselektor",
    release_group: "6d5fc96f-57d1-4885-a701-93949b93632e",
    title: "Art & Cash",
    first_release: "2009-11-11",
    fixture: "art_and_cash",
};
const ART_AND_CASH_VINYL: &str = "692672fc-73a3-4157-9d66-9228f38397cd";
const ART_AND_CASH_REMIXES: &str = "9c3a4ee4-21c0-4018-a237-2a71f62e983f";
const ART_AND_CASH_HELD: Held = Held {
    folder: "Art & Cash",
    lengths_ms: &[111_665, 325_753],
};
const ART_AND_CASH_REMIX_FILES: [EditionFile; 3] = [
    art_and_cash_remix(
        "Modeselektor - Art & Cash - 01 - Art & Cash (Bok Bok remix).flac",
        1,
        "Art & Cash (Bok Bok Remix)",
        308_709,
        "283ae539-0095-4b26-85c7-a9452d4be055",
    ),
    art_and_cash_remix(
        "Modeselektor - Art & Cash - 02 - Art & Cash (Roska remix).flac",
        2,
        "Art & Cash (Roska Remix)",
        320_459,
        "c46beab1-56e7-4274-baeb-6029621b8f9d",
    ),
    art_and_cash_remix(
        "Modeselektor - Art & Cash - 03 - Art & Cash (SBTRKT remix).flac",
        3,
        "Art & Cash (SBTRKT Remix)",
        249_615,
        "8d8c8e53-0b10-42b8-9f4e-fd5462fe9a67",
    ),
];

struct Held {
    folder: &'static str,
    lengths_ms: &'static [u64],
}

const fn leftism_remixed(
    name: &'static str,
    track: u32,
    title: &'static str,
    length_ms: u64,
    recording: &'static str,
) -> EditionFile {
    EditionFile {
        name,
        disc: 2,
        track,
        title,
        length_ms,
        album: "Leftism  (disc 2: Remixed)",
        album_artist: "Leftfield",
        release: Some(LEFTISM_TWO_CD),
        release_group: Some(LEFTISM.release_group),
        recording: Some(recording),
    }
}

const fn art_and_cash_remix(
    name: &'static str,
    track: u32,
    title: &'static str,
    length_ms: u64,
    recording: &'static str,
) -> EditionFile {
    EditionFile {
        name,
        disc: 1,
        track,
        title,
        length_ms,
        album: "Art & Cash",
        album_artist: "Modeselektor",
        release: Some(ART_AND_CASH_REMIXES),
        release_group: Some(ART_AND_CASH.release_group),
        recording: Some(recording),
    }
}

async fn store_album(
    storage: &Storage,
    dir: &TempDir,
    album: &EditionAlbum,
    (release, edition): (&str, AlbumEdition),
    held: &Held,
) -> (Album, Vec<PathBuf>) {
    let artist = seed_artist(storage, album.artist, album.artist_name).await;
    let stored = seed_album(storage, artist.id, album.release_group, album.title).await;
    let listing = musicbrainz_fixture(&format!("release_{}_{}", album.fixture, &release[..8]));
    let mut tracks = Vec::new();
    for (disc_number, medium) in (1..).zip(
        listing["media"]
            .as_array()
            .expect("the release lists its media"),
    ) {
        for (track_number, listed) in (1..).zip(
            medium["tracks"]
                .as_array()
                .expect("each medium lists its tracks"),
        ) {
            tracks.push(cider_storage::EditionTrack {
                mb_id: listed["recording"]["id"].as_str().map(mbid),
                disc_number,
                track_number,
                title: listed["title"].as_str().expect("a title").to_owned(),
                duration_ms: listed["length"].as_i64(),
                artist_credit: None,
                optional: false,
            });
        }
    }
    assert!(
        storage
            .tracks()
            .populate_edition(stored.id, &edition, &tracks, Timestamp::now())
            .await
            .expect("the stored tracklist is written"),
        "the album held no track before",
    );
    let recorded = record_held(storage, dir, album, &stored, held).await;
    (stored, recorded)
}

async fn record_held(
    storage: &Storage,
    dir: &TempDir,
    album: &EditionAlbum,
    stored: &Album,
    held: &Held,
) -> Vec<PathBuf> {
    let tracks = storage
        .tracks()
        .by_album(stored.id)
        .await
        .expect("the album's tracks read");
    let mut recorded = Vec::with_capacity(held.lengths_ms.len());
    for (track, length_ms) in tracks.iter().zip(held.lengths_ms) {
        let path = dir
            .path()
            .join("music")
            .join(album.artist_name)
            .join(held.folder)
            .join(format!("{:02} {}.flac", track.track_number, track.title));
        media_files::write_tagged_flac(
            &path,
            Some(Duration::from_millis(*length_ms)),
            &AudioTags {
                disc: Some(1),
                track: Some(u32::from(track.track_number)),
                title: Some(&track.title),
                artist: Some(album.artist_name),
                album: Some(album.title),
                release_group: Some(album.release_group),
                ..AudioTags::default()
            },
        );
        storage
            .track_files()
            .insert(&cider_storage::NewTrackFile {
                track_id: track.id,
                path: path.to_string_lossy().into_owned(),
                size_bytes: 42,
                quality: None,
                parsed: None,
                imported_at: Timestamp::now(),
                grab_id: None,
            })
            .await
            .expect("the held file is recorded");
        recorded.push(path);
    }
    recorded
}

async fn pending_folder(
    storage: &Storage,
    dir: &TempDir,
    album: &EditionAlbum,
    folder: &str,
    files: &[EditionFile],
) -> (i64, Vec<PathBuf>) {
    let unit = stage_edition_folder(dir, album, folder, files);
    let path = unit
        .first()
        .and_then(|file| file.parent())
        .expect("the unit has a folder")
        .to_string_lossy()
        .into_owned();
    let row = review_row(
        storage,
        ReviewMedia::Music,
        path,
        serde_json::json!([{
            "id": edition_candidate(album),
            "title": album.title,
            "artist": album.artist_name,
            "score": 0.9,
        }])
        .to_string(),
        1_000,
    )
    .await
    .id;
    cider_storage::test_util::forget_scan_judgements(storage).await;
    (row, unit)
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    state: ReviewStatus,
    edition: Option<String>,
    tracks: usize,
    slots: Vec<Option<(u16, u16)>>,
    held_on: Vec<Option<i64>>,
}

async fn outcome(
    storage: &Storage,
    row: i64,
    album: &Album,
    unit: &[PathBuf],
    held: &[PathBuf],
) -> Outcome {
    let mut slots = Vec::with_capacity(unit.len());
    for file in unit {
        slots.push(recorded_slot(storage, file).await);
    }
    Outcome {
        state: review_state_of(storage, row).await,
        edition: album_release(storage, album.id).await,
        tracks: storage
            .tracks()
            .by_album(album.id)
            .await
            .expect("the album's tracks read")
            .len(),
        slots,
        held_on: held_tracks(storage, held).await,
    }
}

async fn held_tracks(storage: &Storage, held: &[PathBuf]) -> Vec<Option<i64>> {
    let mut tracks = Vec::with_capacity(held.len());
    for file in held {
        tracks.push(recorded_track(storage, file).await);
    }
    tracks
}

const ADOPTED_ONE: Rejudged = Rejudged {
    settled: 0,
    adopted: 1,
    kept: 0,
    unjudged: 0,
};
const KEPT_ONE: Rejudged = Rejudged {
    settled: 0,
    adopted: 0,
    kept: 1,
    unjudged: 0,
};

#[tokio::test]
async fn a_folder_the_stored_tracklist_leaves_out_is_adopted_onto_the_edition_that_holds_it() {
    let server = edition_musicbrainz(
        &WATER_4_THE_SOUL,
        &[(WATER_4_THE_SOUL_CD, 1), (WATER_4_THE_SOUL_DIGITAL, 1)],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let (album, held) = store_album(
        &storage,
        &dir,
        &WATER_4_THE_SOUL,
        (WATER_4_THE_SOUL_CD, AlbumEdition::Standard),
        &WATER_4_THE_SOUL_HELD,
    )
    .await;
    let kept = held_tracks(&storage, &held).await;
    let (row, unit) = pending_folder(
        &storage,
        &dir,
        &WATER_4_THE_SOUL,
        "Water For The Soul",
        &[GUITAR_MADNESS],
    )
    .await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            ADOPTED_ONE,
            Outcome {
                state: ReviewStatus::Adopted,
                edition: Some(WATER_4_THE_SOUL_DIGITAL.to_owned()),
                tracks: 9,
                slots: vec![Some((1, 9))],
                held_on: kept,
            },
        ),
        (tally, outcome(&storage, row, &album, &unit, &held).await),
        "the 8-track CD edition the album lists has no track 9; the digital edition lists \
         Guitar Madness there and every held track, so the pass proves it, the album takes \
         its 9 tracks and each held file keeps its track",
    );
}

#[tokio::test]
async fn a_second_disc_folder_is_adopted_onto_the_two_disc_edition_its_files_are_tagged_with() {
    let server = edition_musicbrainz(&LEFTISM, &[(LEFTISM_TWO_CD, 1), (LEFTISM_CD, 1)]).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let (album, held) = store_album(
        &storage,
        &dir,
        &LEFTISM,
        (LEFTISM_CD, AlbumEdition::Release(mbid(LEFTISM_VINYL))),
        &LEFTISM_HELD,
    )
    .await;
    let kept = held_tracks(&storage, &held).await;
    let (row, unit) = pending_folder(
        &storage,
        &dir,
        &LEFTISM,
        "Leftism (disc 2 Remixed)",
        &LEFTISM_DISC_2,
    )
    .await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            ADOPTED_ONE,
            Outcome {
                state: ReviewStatus::Adopted,
                edition: Some(LEFTISM_TWO_CD.to_owned()),
                tracks: 18,
                slots: (1..=7).map(|number| Some((2, number))).collect(),
                held_on: kept,
            },
        ),
        (tally, outcome(&storage, row, &album, &unit, &held).await),
        "the album lists the one-disc vinyl tracklist, so the pass tries the 2-CD edition the \
         files are tagged with, which lists the seven remixes and the eleven held tracks: the \
         album takes its 18 tracks and each held file keeps its track",
    );
}

#[tokio::test]
async fn a_second_disc_folder_the_stored_tracklist_takes_in_part_is_adopted_onto_the_edition_taking_both()
 {
    let server = edition_musicbrainz(
        &HE_KEEPS_ME_ALIVE,
        &[(HE_KEEPS_ME_ALIVE_DIGITAL, 1), (HE_KEEPS_ME_ALIVE_VINYL, 1)],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let (album, held) = store_album(
        &storage,
        &dir,
        &HE_KEEPS_ME_ALIVE,
        (HE_KEEPS_ME_ALIVE_DIGITAL, AlbumEdition::Standard),
        &HE_KEEPS_ME_ALIVE_HELD,
    )
    .await;
    let kept = held_tracks(&storage, &held).await;
    let (row, unit) = pending_folder(
        &storage,
        &dir,
        &HE_KEEPS_ME_ALIVE,
        "He Keeps Me Alive (disc 2 Dancing)",
        &HE_KEEPS_ME_ALIVE_DISC_2,
    )
    .await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            ADOPTED_ONE,
            Outcome {
                state: ReviewStatus::Adopted,
                edition: Some(HE_KEEPS_ME_ALIVE_VINYL.to_owned()),
                tracks: 6,
                slots: vec![Some((2, 2)), Some((2, 3))],
                held_on: kept,
            },
        ),
        (tally, outcome(&storage, row, &album, &unit, &held).await),
        "the digital tracklist takes only the Lindstrøm remix, by its title; the two-disc \
         vinyl edition takes both files and keeps the held Extended Mix, so the album takes \
         its six tracks",
    );
}

#[tokio::test]
async fn an_edition_that_takes_the_folder_but_drops_a_recorded_file_proves_nothing() {
    let server = edition_musicbrainz(
        &ART_AND_CASH,
        &[(ART_AND_CASH_REMIXES, 1), (ART_AND_CASH_VINYL, 0)],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let (album, held) = store_album(
        &storage,
        &dir,
        &ART_AND_CASH,
        (
            ART_AND_CASH_VINYL,
            AlbumEdition::Release(mbid(ART_AND_CASH_VINYL)),
        ),
        &ART_AND_CASH_HELD,
    )
    .await;
    let kept = held_tracks(&storage, &held).await;
    let (row, unit) = pending_folder(
        &storage,
        &dir,
        &ART_AND_CASH,
        "Art & Cash (2009)",
        &ART_AND_CASH_REMIX_FILES,
    )
    .await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            KEPT_ONE,
            Outcome {
                state: ReviewStatus::Pending,
                edition: Some(ART_AND_CASH_VINYL.to_owned()),
                tracks: 2,
                slots: vec![None, None, None],
                held_on: kept,
            },
        ),
        (tally, outcome(&storage, row, &album, &unit, &held).await),
        "the remix edition takes the three remixes but lists neither held Art nor Cash, so \
         nothing is proven and the album keeps its two tracks and files",
    );
}

#[tokio::test]
async fn a_folder_is_adopted_onto_the_main_edition_that_lists_its_song_since() {
    let server = MockServer::start().await;
    let mut browse = musicbrainz_fixture("release_browse_water_4_the_soul");
    let releases = browse["releases"].as_array_mut().expect("the releases");
    releases.retain(|release| release["id"] == WATER_4_THE_SOUL_CD);
    releases[0]["media"][0]["track-count"] = serde_json::json!(9);
    let mut relisted = musicbrainz_fixture(&format!(
        "release_water_4_the_soul_{}",
        &WATER_4_THE_SOUL_DIGITAL[..8]
    ));
    relisted["id"] = serde_json::json!(WATER_4_THE_SOUL_CD);
    Mock::given(method("GET"))
        .and(path("/ws/2/release"))
        .and(query_param("release-group", WATER_4_THE_SOUL.release_group))
        .respond_with(ResponseTemplate::new(200).set_body_json(browse))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release/{WATER_4_THE_SOUL_CD}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(relisted))
        .mount(&server)
        .await;
    search_finds_nothing(&server).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let (album, held) = store_album(
        &storage,
        &dir,
        &WATER_4_THE_SOUL,
        (WATER_4_THE_SOUL_CD, AlbumEdition::Standard),
        &WATER_4_THE_SOUL_HELD,
    )
    .await;
    let kept = held_tracks(&storage, &held).await;
    let (row, unit) = pending_folder(
        &storage,
        &dir,
        &WATER_4_THE_SOUL,
        "Water For The Soul",
        &[GUITAR_MADNESS],
    )
    .await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            ADOPTED_ONE,
            Outcome {
                state: ReviewStatus::Adopted,
                edition: None,
                tracks: 9,
                slots: vec![Some((1, 9))],
                held_on: kept,
            },
        ),
        (tally, outcome(&storage, row, &album, &unit, &held).await),
        "the CD edition the album follows lists Guitar Madness by now, so the album takes its 9 \
         tracks and each held file keeps its track",
    );
}

#[tokio::test]
async fn an_album_on_record_with_a_release_of_its_own_keeps_the_list_it_took_from_it() {
    let server = edition_musicbrainz(
        &WATER_4_THE_SOUL,
        &[(WATER_4_THE_SOUL_CD, 1), (WATER_4_THE_SOUL_DIGITAL, 1)],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let (album, held) = store_album(
        &storage,
        &dir,
        &WATER_4_THE_SOUL,
        (
            WATER_4_THE_SOUL_CD,
            AlbumEdition::Release(mbid(WATER_4_THE_SOUL_DIGITAL)),
        ),
        &WATER_4_THE_SOUL_HELD,
    )
    .await;
    let kept = held_tracks(&storage, &held).await;
    let (row, unit) = pending_folder(
        &storage,
        &dir,
        &WATER_4_THE_SOUL,
        "Water For The Soul",
        &[GUITAR_MADNESS],
    )
    .await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            KEPT_ONE,
            Outcome {
                state: ReviewStatus::Pending,
                edition: Some(WATER_4_THE_SOUL_DIGITAL.to_owned()),
                tracks: 8,
                slots: vec![None],
                held_on: kept,
            },
        ),
        (tally, outcome(&storage, row, &album, &unit, &held).await),
        "the digital edition lists Guitar Madness by now, but it is the release on record, so \
         nothing is proven",
    );
}
