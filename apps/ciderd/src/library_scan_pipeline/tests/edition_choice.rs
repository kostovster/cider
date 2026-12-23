use super::*;

#[tokio::test]
async fn review_adopt_of_a_bonus_disc_file_adopts_onto_the_edition_that_holds_it() {
    let server = edition_musicbrainz(&HOME, &[(HOME_COLLECTOR, 1), (HOME_STANDARD, 1)]).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);

    let adoption = review_adopt_edition(&pipeline, &storage, &HOME, &unit).await;
    let album = edition_album(&storage, &HOME).await;

    assert_eq!(
        (
            (1, true, false),
            18,
            Some(HOME_COLLECTOR.to_owned()),
            Some((2, 2)),
            (1..=12).map(|number| (1, number)).collect::<Vec<_>>(),
        ),
        (
            adoption_summary(&adoption),
            storage
                .tracks()
                .by_album(album.id)
                .await
                .expect("the album's tracks read")
                .len(),
            album_release(&storage, album.id).await,
            recorded_slot(&storage, &unit[0]).await,
            wanted_slots(&storage, album.id).await,
        ),
        "the Edition Collector's 18 tracks are stored, the remix lands at 2-2, the album \
             stays unmonitored, and only the 12 tracks of the standard edition are wanted",
    );
}

#[tokio::test]
async fn review_adopt_of_a_reissue_unit_adopts_onto_the_reissue_and_monitors_it() {
    let server = edition_musicbrainz(
        &MUSHROOM_JAZZ,
        &[(MUSHROOM_JAZZ_REISSUE, 1), (MUSHROOM_JAZZ_STANDARD, 1)],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_edition_unit(&dir, &MUSHROOM_JAZZ, &MUSHROOM_JAZZ_FILES);

    let adoption = review_adopt_edition(&pipeline, &storage, &MUSHROOM_JAZZ, &unit).await;
    let album = edition_album(&storage, &MUSHROOM_JAZZ).await;

    assert_eq!(
        (
            (12, true, true),
            Some(MUSHROOM_JAZZ_REISSUE.to_owned()),
            vec![1, 3, 5, 7],
        ),
        (
            adoption_summary(&adoption),
            album_release(&storage, album.id).await,
            optional_numbers(&storage, album.id).await,
        ),
        "all 12 files land on the reissue, which is monitored; its four tracks the 1996 \
             edition lacks are optional",
    );
}

#[tokio::test]
async fn review_adopt_of_a_deluxe_second_disc_file_adopts_onto_the_deluxe_edition() {
    let server = edition_musicbrainz(&OLDER, &[(OLDER_DELUXE, 1), (OLDER_STANDARD, 1)]).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_edition_unit(&dir, &OLDER, &[OLDER_REMIX_FILE]);

    let adoption = review_adopt_edition(&pipeline, &storage, &OLDER, &unit).await;
    let album = edition_album(&storage, &OLDER).await;

    assert_eq!(
        (
            (1, true, false),
            Some(OLDER_DELUXE.to_owned()),
            Some((2, 3)),
            (1..=11).map(|number| (1, number)).collect::<Vec<_>>(),
        ),
        (
            adoption_summary(&adoption),
            album_release(&storage, album.id).await,
            recorded_slot(&storage, &unit[0]).await,
            wanted_slots(&storage, album.id).await,
        ),
        "the remix lands at 2-3 of the Deluxe Edition; the second disc's \"Coward\" and \
             \"Trapped\" are not the first disc's recordings and stay optional with the rest",
    );
}

#[tokio::test]
async fn the_chosen_editions_extra_tracks_never_make_the_album_wanted() {
    let server = edition_musicbrainz(
        &LIQUID_SPIRIT,
        &[(LIQUID_SPIRIT_DELUXE, 1), (LIQUID_SPIRIT_STANDARD, 1)],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_edition_unit(&dir, &LIQUID_SPIRIT, &liquid_spirit_deluxe_files());

    let adoption = review_adopt_edition(&pipeline, &storage, &LIQUID_SPIRIT, &unit).await;
    let album = edition_album(&storage, &LIQUID_SPIRIT).await;
    let wanted = storage
        .tracks()
        .wanted_by_album(album.id)
        .await
        .expect("the wanted tracks read");
    let filed = storage
        .track_files()
        .track_ids_with_files(&wanted.iter().map(|track| track.id).collect::<Vec<_>>())
        .await
        .expect("the filed tracks read");

    assert_eq!(
        ((15, true, true), vec![15, 16, 17, 18], 14, 14),
        (
            adoption_summary(&adoption),
            optional_numbers(&storage, album.id).await,
            wanted.len(),
            filed.len(),
        ),
        "the 15 files land on the deluxe edition and the album is monitored; its four \
             tracks past the standard 14, the second Water Under Bridges included, are \
             optional, and every wanted track holds a file",
    );
}

#[tokio::test]
async fn review_adopt_of_an_untagged_remix_tries_the_editions_that_can_hold_it() {
    let server = edition_musicbrainz(
        &LIQUID_SPIRIT,
        &[(LIQUID_SPIRIT_STANDARD, 1), (LIQUID_SPIRIT_DIGITAL, 1)],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let untagged = EditionFile {
        release: None,
        ..LIQUID_SPIRIT_REMIX_FILE
    };
    let unit = stage_edition_unit(&dir, &LIQUID_SPIRIT, &[untagged]);

    let adoption = review_adopt_edition(&pipeline, &storage, &LIQUID_SPIRIT, &unit).await;
    let album = edition_album(&storage, &LIQUID_SPIRIT).await;

    assert_eq!(
        (
            (1, true, false),
            Some(LIQUID_SPIRIT_DIGITAL.to_owned()),
            Some((1, 23)),
        ),
        (
            adoption_summary(&adoption),
            album_release(&storage, album.id).await,
            recorded_slot(&storage, &unit[0]).await,
        ),
        "the standard edition holds no slot for the remix, so the 23-track digital \
             edition, the first that can hold track 18, is read and the remix lands at 23 by \
             its title",
    );
}

#[tokio::test]
async fn an_adoption_reads_at_most_three_editions() {
    let server = edition_musicbrainz(
        &LIQUID_SPIRIT,
        &[
            (LIQUID_SPIRIT_STANDARD, 1),
            (LIQUID_SPIRIT_DIGITAL, 1),
            ("149f85bd-5c0c-4b67-a6fb-11f2341a7b64", 1),
            (LIQUID_SPIRIT_DELUXE, 0),
        ],
    )
    .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unlisted = EditionFile {
        title: "Liquid Spirit (Unlisted Remix)",
        release: None,
        ..LIQUID_SPIRIT_REMIX_FILE
    };
    let unit = stage_edition_unit(&dir, &LIQUID_SPIRIT, &[unlisted]);
    let item = enqueue_edition_review(&storage, &LIQUID_SPIRIT, &unit).await;

    let refused = pipeline
        .adopt(&item, &edition_candidate(&LIQUID_SPIRIT), Timestamp::now())
        .await;

    assert!(
        matches!(
            refused,
            Err(cider_api::ScanReviewError::NoFileMatched { .. })
        ),
        "no edition lists the remix: the standard edition and the two next ones that can \
             hold track 18 are read, the deluxe one is not, and the Adopt refuses",
    );
}

#[tokio::test]
async fn review_adopt_of_a_file_tagged_without_the_albums_qualifier_records_it() {
    let server = edition_musicbrainz(&CREME, &[(CREME_STANDARD, 1)]).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_edition_unit(&dir, &CREME, &[CREME_REMIX_FILE]);

    let adoption = review_adopt_edition(&pipeline, &storage, &CREME, &unit).await;
    let album = edition_album(&storage, &CREME).await;

    assert_eq!(
        ((1, true, false), None, Some((1, 23))),
        (
            adoption_summary(&adoption),
            album_release(&storage, album.id).await,
            recorded_slot(&storage, &unit[0]).await,
        ),
        "the file tagged \"Crème 2 la crème\" lands at 23 of the standard edition of \
             \"Crème 2 la crème (Summertape)\"",
    );
}

#[tokio::test]
async fn a_unit_the_standard_edition_holds_makes_no_extra_provider_call() {
    let server = edition_musicbrainz(&CREME, &[(CREME_STANDARD, 1)]).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_edition_unit(&dir, &CREME, &[CREME_REMIX_FILE]);

    review_adopt_edition(&pipeline, &storage, &CREME, &unit).await;
    let requests: Vec<String> = server
        .received_requests()
        .await
        .expect("the mock records its requests")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();

    assert_eq!(
        vec![
            format!("/ws/2/artist/{}", CREME.artist),
            format!("/ws/2/release-group/{}", CREME.release_group),
            "/ws/2/release".to_owned(),
            format!("/ws/2/release/{CREME_STANDARD}"),
        ],
        requests,
        "the adoption reads the artist, the release group, one browse and the standard \
             edition, as it did before editions were compared",
    );
}

#[tokio::test]
async fn an_adoption_onto_an_album_with_a_tracklist_chooses_the_edition_again() {
    let server = home_editions_served(home_vinyl_listing(&[])).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let album = seed_artist_with_album(&storage, HOME.artist, HOME.release_group, HOME.title).await;
    let devil = store_home_standard(&storage, album.id)
        .await
        .into_iter()
        .next()
        .expect("the standard edition opens with Devil");
    let recorded = record_home_file(&storage, &dir, &devil, "01 - Devil.flac").await;
    let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);
    let item = enqueue_edition_review(&storage, &HOME, &unit).await;

    let adopted = pipeline
        .adopt(&item, &edition_candidate(&HOME), Timestamp::now())
        .await
        .as_ref()
        .map(adoption_summary)
        .map_err(|refused| format!("{refused:?}"));

    assert_eq!(
        (
            Ok((1, true, false)),
            Some(HOME_COLLECTOR.to_owned()),
            18,
            Some((2, 2)),
            Some((1, 1)),
            Some(devil.id),
        ),
        (
            adopted,
            album_release(&storage, album.id).await,
            storage
                .tracks()
                .by_album(album.id)
                .await
                .expect("the album's tracks read")
                .len(),
            recorded_slot(&storage, &unit[0]).await,
            recorded_slot(&storage, &recorded).await,
            recorded_track(&storage, &recorded).await,
        ),
        "the Edition Collector holds the remix, so the album takes its 18 tracks, the \
             remix lands at 2-2 and Devil's recorded file keeps its track",
    );
}

#[tokio::test]
async fn an_edition_that_would_orphan_a_recorded_file_leaves_the_tracklist_as_it_is() {
    let server = home_editions_served(home_vinyl_listing(&[])).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let album = seed_artist_with_album(&storage, HOME.artist, HOME.release_group, HOME.title).await;
    store_home_standard(&storage, album.id).await;
    let outro = storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 13,
            title: "Hidden Outro".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("the track no edition lists is stored");
    let recorded = record_home_file(&storage, &dir, &outro, "13 - Hidden Outro.flac").await;
    let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);
    let item = enqueue_edition_review(&storage, &HOME, &unit).await;

    let refused = pipeline
        .adopt(&item, &edition_candidate(&HOME), Timestamp::now())
        .await;

    assert_eq!(
        (true, 13, None, Some((1, 13))),
        (
            matches!(
                refused,
                Err(cider_api::ScanReviewError::NoFileMatched { .. })
            ),
            storage
                .tracks()
                .by_album(album.id)
                .await
                .expect("the album's tracks read")
                .len(),
            album_release(&storage, album.id).await,
            recorded_slot(&storage, &recorded).await,
        ),
        "no edition lists the recorded Hidden Outro, so the album keeps its 13 tracks: the \
             remix of disc 2 finds no slot and the Adopt refuses",
    );
}

#[tokio::test]
async fn an_adoption_tries_further_editions_until_one_keeps_every_recorded_file() {
    let server = home_editions_served(home_vinyl_listing(&["Hidden Outro"])).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let album = seed_artist_with_album(&storage, HOME.artist, HOME.release_group, HOME.title).await;
    store_home_standard(&storage, album.id).await;
    let outro = storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 13,
            title: "Hidden Outro".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("the track only the vinyl edition lists is stored");
    let recorded = record_home_file(&storage, &dir, &outro, "13 - Hidden Outro.flac").await;
    let unit = stage_edition_unit(&dir, &HOME, &[HOME_REMIX_FILE]);
    let item = enqueue_edition_review(&storage, &HOME, &unit).await;

    let adopted = pipeline
        .adopt(&item, &edition_candidate(&HOME), Timestamp::now())
        .await
        .as_ref()
        .map(adoption_summary)
        .map_err(|refused| format!("{refused:?}"));

    assert_eq!(
        (
            Ok((1, true, false)),
            Some(HOME_VINYL.to_owned()),
            Some((2, 2)),
            Some((1, 13)),
            Some(outro.id),
        ),
        (
            adopted,
            album_release(&storage, album.id).await,
            recorded_slot(&storage, &unit[0]).await,
            recorded_slot(&storage, &recorded).await,
            recorded_track(&storage, &recorded).await,
        ),
        "the tagged Edition Collector lands the remix but lacks the recorded Hidden \
             Outro, so the choice goes on to the vinyl edition, which lists both",
    );
}

const HOME: EditionAlbum = EditionAlbum {
    artist: "1b6e8f0c-3f1a-4a52-9d1e-6c0a5b7d2e41",
    artist_name: "Electro Deluxe",
    release_group: "44935620-1ebc-4988-8825-158f7cacb73e",
    title: "Home",
    first_release: "2013-09-30",
    fixture: "home",
};
const HOME_STANDARD: &str = "0f34c5c5-d445-4988-9ac6-5c4d9a3ca807";
const HOME_COLLECTOR: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
const HOME_VINYL: &str = "35b74978-7991-45f4-945f-8c94c2114f05";
const HOME_REMIX_FILE: EditionFile = EditionFile {
    name: "Electro Deluxe - Devil (20Syl Remix) [Bonus Track].flac",
    disc: 2,
    track: 2,
    title: "Devil (20Syl Remix) [Bonus Track]",
    length_ms: 236_669,
    album: "Home",
    album_artist: "20syl",
    release: Some(HOME_COLLECTOR),
    release_group: None,
    recording: None,
};

const MUSHROOM_JAZZ: EditionAlbum = EditionAlbum {
    artist: "723644fe-d2b7-4b9c-a8e8-9ed7d5cdb476",
    artist_name: "Mark Farina",
    release_group: "9fd99ada-766e-3b8d-8b39-68748ed5acd6",
    title: "Mushroom Jazz",
    first_release: "1996-10-22",
    fixture: "mushroom_jazz",
};
const MUSHROOM_JAZZ_STANDARD: &str = "2e6203fe-3143-43a8-bd82-a48c235092ca";
const MUSHROOM_JAZZ_REISSUE: &str = "fa87e3c9-fb29-4eeb-a0e9-e680ce9e176f";
const MUSHROOM_JAZZ_FILES: [EditionFile; 12] = [
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 01 - Bosha Nova.flac",
        1,
        "Bosha Nova",
        309_373,
        "110320bf-2590-467a-9f2b-7c069079df3b",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 02 - Remember Me.flac",
        2,
        "Remember Me",
        253_827,
        "f2602347-7986-4251-9c9d-378e63c4ad1a",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 03 - Get This.flac",
        3,
        "Get This",
        351_733,
        "629eb46f-082e-4778-bfcb-514d72e5f325",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 04 - Pick Me Up.flac",
        4,
        "Pick Me Up",
        271_787,
        "46280d8f-236d-4741-ae3e-41a2be985d22",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 05 - Gibby Music.flac",
        5,
        "Gibby Music",
        486_253,
        "a905fb80-d052-4df5-a467-2918c7eb4f1b",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 06 - Midnight Calling.flac",
        6,
        "Midnight Calling",
        315_800,
        "1d4c6025-a75e-43ba-82bc-630724e49d9a",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 07 - Midnight Calling (Fly Amanita mix).flac",
        7,
        "Midnight Calling (Fly Amanita mix)",
        210_147,
        "37386c8e-5af5-4acb-a738-61e474274dd4",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 08 - If We Lose Our Way.flac",
        8,
        "If We Lose Our Way",
        451_480,
        "344885dc-a58f-449a-9a3d-f184b29ac347",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 09 - In Hale.flac",
        9,
        "In Hale",
        577_720,
        "a23cbbe8-1cff-456c-a605-935f3bc98a5b",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 10 - Warm Chill.flac",
        10,
        "Warm Chill",
        393_827,
        "21f2fc5b-9b99-4c8b-b23d-e1e7e2b69253",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 11 - Music Use It.flac",
        11,
        "Music Use It",
        346_387,
        "b038fd31-c4f1-4ed2-bcad-57f44e34652c",
    ),
    mushroom_jazz_file(
        "Mark Farina - Mushroom Jazz - 12 - Longevity.flac",
        12,
        "Longevity",
        310_253,
        "f0c01d59-4ee6-4dbb-8b47-654eb15b13b1",
    ),
];

const LIQUID_SPIRIT: EditionAlbum = EditionAlbum {
    artist: "7ac1e33f-0cdf-4e81-b914-41830700d746",
    artist_name: "Gregory Porter",
    release_group: "eb676be9-13af-42b0-9ad2-b066d3313462",
    title: "Liquid Spirit",
    first_release: "2013-03-28",
    fixture: "liquid_spirit",
};
const LIQUID_SPIRIT_STANDARD: &str = "5517ec30-b391-4141-bf6c-f8365f8934a7";
const LIQUID_SPIRIT_DELUXE: &str = "34a597d4-2708-4e57-acb5-b3b0d0d880fa";
const LIQUID_SPIRIT_DIGITAL: &str = "e32c3790-bed4-4222-833c-1692cdee8e96";
const LIQUID_SPIRIT_REMIX_FILE: EditionFile = EditionFile {
    name: "Gregory Porter - Liquid Spirit (20syl Remix).flac",
    disc: 1,
    track: 18,
    title: "Liquid Spirit (20syl Remix)",
    length_ms: 207_830,
    album: "Liquid Spirit",
    album_artist: "Gregory Porter",
    release: Some(LIQUID_SPIRIT_DELUXE),
    release_group: None,
    recording: None,
};
const LIQUID_SPIRIT_STANDARD_TRACKS: [(&str, u64, &str); 14] = [
    ("01 - No Love Dying.flac", 236_320, "No Love Dying"),
    ("02 - Liquid Spirit.flac", 216_186, "Liquid Spirit"),
    ("03 - Lonesome Lover.flac", 191_133, "Lonesome Lover"),
    (
        "04 - Water Under Bridges.flac",
        212_560,
        "Water Under Bridges",
    ),
    ("05 - Hey Laura.flac", 199_426, "Hey Laura"),
    ("06 - Musical Genocide.flac", 225_280, "Musical Genocide"),
    ("07 - Wolfcry.flac", 250_066, "Wolfcry"),
    ("08 - Free.flac", 301_346, "Free"),
    ("09 - Brown Grass.flac", 257_493, "Brown Grass"),
    ("10 - Wind Song.flac", 203_840, "Wind Song"),
    ("11 - The In Crowd.flac", 217_133, "The In Crowd"),
    ("12 - Movin.flac", 289_733, "Movin’"),
    (
        "13 - When Love Was King.flac",
        412_906,
        "When Love Was King",
    ),
    (
        "14 - I Fall in Love Too Easily.flac",
        469_000,
        "I Fall in Love Too Easily",
    ),
];

const OLDER: EditionAlbum = EditionAlbum {
    artist: "def226b0-7990-4b38-ab1a-7740461844dc",
    artist_name: "Yael Naïm",
    release_group: "a970c07b-3b11-4162-980e-96017f5063be",
    title: "Older",
    first_release: "2015-03-16",
    fixture: "older",
};
const OLDER_STANDARD: &str = "2132c646-cdb9-4860-bf3e-631b9f01599f";
const OLDER_DELUXE: &str = "9fac9bdc-c2c6-4b69-8268-f3dd3af51408";
const OLDER_REMIX_FILE: EditionFile = EditionFile {
    name: "Yael Naim - Walk Walk (20syl Remix).flac",
    disc: 2,
    track: 3,
    title: "Walk Walk (20syl Remix)",
    length_ms: 176_901,
    album: "Older",
    album_artist: "Yael Naim",
    release: Some(OLDER_DELUXE),
    release_group: None,
    recording: None,
};

const CREME: EditionAlbum = EditionAlbum {
    artist: "4bbdf42c-4fb0-45a4-a9c6-fa11f168fa98",
    artist_name: "Grödash",
    release_group: "3a8586b8-ec39-4af1-b8bc-43ecac208bb6",
    title: "Crème 2 la crème (Summertape)",
    first_release: "2013-08-26",
    fixture: "creme",
};
const CREME_STANDARD: &str = "4a54119d-5a8d-450c-a2ca-81a81067ef0a";
const CREME_REMIX_FILE: EditionFile = EditionFile {
    name: "Grödash - Sucre pimenté (feat. Oxmo Puccino, Orelsan, Greg Frite, Busta Flex, \
               Youssoupha, Dabaaz, 3010, 20Syl) (Remix).flac",
    disc: 1,
    track: 23,
    title: "Sucre pimenté (feat. Oxmo Puccino, Orelsan, Greg Frite, Busta Flex, Youssoupha, \
                Dabaaz, 3010, 20Syl) (Remix)",
    length_ms: 241_110,
    album: "Crème 2 la crème",
    album_artist: "Grödash",
    release: None,
    release_group: None,
    recording: None,
};

const fn mushroom_jazz_file(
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
        album: "Mushroom Jazz",
        album_artist: "Mark Farina",
        release: Some(MUSHROOM_JAZZ_REISSUE),
        release_group: Some(MUSHROOM_JAZZ.release_group),
        recording: Some(recording),
    }
}

fn liquid_spirit_deluxe_files() -> Vec<EditionFile> {
    (1..)
        .zip(LIQUID_SPIRIT_STANDARD_TRACKS)
        .map(|(track, (name, length_ms, title))| EditionFile {
            name,
            track,
            title,
            length_ms,
            ..LIQUID_SPIRIT_REMIX_FILE
        })
        .chain([LIQUID_SPIRIT_REMIX_FILE])
        .collect()
}

fn stage_edition_unit(dir: &TempDir, album: &EditionAlbum, files: &[EditionFile]) -> Vec<PathBuf> {
    stage_edition_folder(dir, album, album.title, files)
}

async fn enqueue_edition_review(
    storage: &Storage,
    album: &EditionAlbum,
    unit: &[PathBuf],
) -> ScanReviewItem {
    let folder = unit
        .first()
        .and_then(|file| file.parent())
        .expect("the unit has a folder");
    review_row(
        storage,
        ReviewMedia::Music,
        folder.to_string_lossy(),
        stored_listing(&[edition_candidate(album).to_string()]),
        1_000,
    )
    .await
}

async fn review_adopt_edition(
    pipeline: &CiderScanPipeline,
    storage: &Storage,
    album: &EditionAlbum,
    unit: &[PathBuf],
) -> AdoptionOutcome {
    let item = enqueue_edition_review(storage, album, unit).await;
    pipeline
        .adopt(&item, &edition_candidate(album), Timestamp::now())
        .await
        .expect("the review Adopt records the unit")
}

fn adoption_summary(outcome: &AdoptionOutcome) -> (usize, bool, bool) {
    match outcome {
        AdoptionOutcome::Album(album) => {
            (album.recorded, album.unrecorded.is_empty(), album.monitored)
        }
        AdoptionOutcome::Recorded => panic!("a music Adopt answers its album"),
    }
}

async fn edition_album(storage: &Storage, album: &EditionAlbum) -> Album {
    storage
        .albums()
        .by_mb_id(&mbid(album.release_group))
        .await
        .expect("the album lookup succeeds")
        .expect("the Adopt added the album")
}

// Serves HOME's artist, release group and release browse, its standard and
// Edition Collector tracklists, and `vinyl` as the vinyl edition's, the one
// other edition whose discs can hold a disc-2 file.
async fn home_editions_served(vinyl: serde_json::Value) -> MockServer {
    let server = edition_musicbrainz(&HOME, &[]).await;
    for release in [HOME_STANDARD, HOME_COLLECTOR] {
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release/{release}")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                    "release_{}_{}",
                    HOME.fixture,
                    &release[..8]
                ))),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release/{HOME_VINYL}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(vinyl))
        .mount(&server)
        .await;
    server
}

// The vinyl edition listed as the Edition Collector's tracks, plus `extra`
// titles after disc 1's last track.
fn home_vinyl_listing(extra: &[&str]) -> serde_json::Value {
    let mut vinyl = musicbrainz_fixture(&format!(
        "release_{}_{}",
        HOME.fixture,
        &HOME_COLLECTOR[..8]
    ));
    vinyl["id"] = serde_json::json!(HOME_VINYL);
    let first = vinyl["media"][0]["tracks"]
        .as_array_mut()
        .expect("the first disc lists its tracks");
    for title in extra {
        let position = first.len() + 1;
        first.push(serde_json::json!({
            "number": position.to_string(),
            "position": position,
            "title": title,
            "length": 180_000,
            "recording": { "id": "6f0b8e4c-2b44-4f4e-9f36-3f4d6a1f3b13" },
            "artist-credit": []
        }));
    }
    vinyl
}

async fn store_home_standard(storage: &Storage, album_id: i64) -> Vec<cider_core::Track> {
    let standard =
        musicbrainz_fixture(&format!("release_{}_{}", HOME.fixture, &HOME_STANDARD[..8]));
    let mut stored = Vec::new();
    for listed in standard["media"][0]["tracks"]
        .as_array()
        .expect("the standard edition lists its tracks")
    {
        stored.push(
            storage
                .tracks()
                .create(&cider_storage::NewTrack {
                    album_id,
                    mb_id: Some(mbid(
                        listed["recording"]["id"].as_str().expect("a recording id"),
                    )),
                    disc_number: 1,
                    track_number: listed["position"]
                        .as_u64()
                        .and_then(|position| u16::try_from(position).ok())
                        .expect("a position"),
                    title: listed["title"].as_str().expect("a title").to_owned(),
                    duration_ms: listed["length"].as_i64(),
                })
                .await
                .expect("the standard edition's track is stored"),
        );
    }
    stored
}

async fn record_home_file(
    storage: &Storage,
    dir: &TempDir,
    track: &cider_core::Track,
    name: &str,
) -> PathBuf {
    let recorded = dir
        .path()
        .join("music")
        .join(HOME.artist_name)
        .join("Home (2013)")
        .join(name);
    fs::create_dir_all(recorded.parent().expect("a folder")).expect("the folder is created");
    let stream =
        media_files::flac(Duration::from_millis(202_853), 16, 44_100).expect("a FLAC stream");
    fs::write(&recorded, stream).expect("the file is written");
    storage
        .track_files()
        .insert(&cider_storage::NewTrackFile {
            track_id: track.id,
            path: recorded.to_string_lossy().into_owned(),
            size_bytes: 42,
            quality: None,
            parsed: None,
            imported_at: Timestamp::now(),
            grab_id: None,
        })
        .await
        .expect("the file is recorded");
    recorded
}

async fn wanted_slots(storage: &Storage, album_id: i64) -> Vec<(u16, u16)> {
    let mut slots: Vec<(u16, u16)> = storage
        .tracks()
        .wanted_by_album(album_id)
        .await
        .expect("the wanted tracks read")
        .iter()
        .map(|track| (track.disc_number, track.track_number))
        .collect();
    slots.sort_unstable();
    slots
}

async fn optional_numbers(storage: &Storage, album_id: i64) -> Vec<u16> {
    let marked = storage
        .tracks()
        .edition_extras(album_id)
        .await
        .expect("the edition marks read");
    let mut numbers: Vec<u16> = storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the album's tracks read")
        .iter()
        .filter(|track| marked.contains_key(&track.id))
        .map(|track| track.track_number)
        .collect();
    numbers.sort_unstable();
    numbers
}
