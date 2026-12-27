use super::*;

const COMPILED: &str = "Compiled";
const COMPILED_RG: &str = "7d1f0c52-6a0b-4c1e-8f3a-2b9d5e6c7a01";
const MAIN_TODAY: &str = "7d1f0c52-6a0b-4c1e-8f3a-2b9d5e6c7a02";
const CASSETTE: &str = "7d1f0c52-6a0b-4c1e-8f3a-2b9d5e6c7a03";
const ARRIVING: &str = "Mike";
const ITS_SLOT: (u16, u16) = (1, 13);
const ONE_FILED: &str = "Alfa";
const LAST_FILED: &str = "Zulu";

// The main edition the album was filled from lacked `ARRIVING`.
const SONGS: [&str; 26] = [
    ONE_FILED, "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India", "Juliett",
    "Kilo", "Lima", ARRIVING, "November", "Oscar", "Papa", "Quebec", "Romeo", "Sierra", "Tango",
    "Uniform", "Victor", "Whiskey", "Xray", "Yankee", LAST_FILED,
];

struct Compiled {
    pipeline: Arc<CiderScanPipeline>,
    storage: Storage,
    dir: TempDir,
    album: Album,
    held: Vec<PathBuf>,
    held_on: Vec<Option<i64>>,
    // Dropped last, it checks how often each edition was read.
    _musicbrainz: MockServer,
}

#[derive(Debug, PartialEq, Eq)]
struct Listed {
    edition: Option<String>,
    songs: Vec<String>,
    held_on: Vec<Option<i64>>,
    arrived_on: Option<(u16, u16)>,
}

#[tokio::test]
async fn a_scan_takes_in_a_folder_that_fits_the_main_edition_as_it_is_today() {
    let compiled = compiled_from(&songs_before(), &SONGS).await;
    let (unit, arrived) = compiled.arriving_folder();

    let verdict = compiled.process(&unit).await;
    let listed = compiled.listed(&arrived).await;
    let tracks = compiled.tracks().await;
    let again = compiled.process(&unit).await;

    assert_eq!(
        (
            UnitVerdict::Confident,
            compiled.with_every_song(),
            (UnitVerdict::Confident, tracks),
            true,
        ),
        (
            verdict,
            listed,
            (again, compiled.tracks().await),
            compiled.held.iter().all(|file| file.is_file()),
        ),
        "the album follows today's main edition with its 26 songs, each of the 25 files keeps \
         its track and its place, and a second look writes nothing",
    );
}

#[tokio::test]
async fn the_review_pass_takes_in_a_folder_that_fits_the_main_edition_as_it_is_today() {
    let compiled = compiled_from(&songs_before(), &SONGS).await;
    let (unit, arrived) = compiled.arriving_folder();
    let row = compiled.on_review(&unit).await;
    cider_storage::test_util::forget_scan_judgements(&compiled.storage).await;

    Arc::clone(&compiled.pipeline)
        .rejudge_pending_reviews()
        .await
        .expect("the pass runs");

    assert_eq!(
        (ReviewStatus::Adopted, compiled.with_every_song()),
        (
            review_state_of(&compiled.storage, row.id).await,
            compiled.listed(&arrived).await,
        ),
        "today's main edition proves the candidate, so the folder leaves the review on its own",
    );
}

#[tokio::test]
async fn a_pick_on_the_review_screen_takes_in_a_folder_that_fits_todays_main_edition() {
    let compiled = compiled_from(&songs_before(), &SONGS).await;
    let (unit, arrived) = compiled.arriving_folder();
    let row = compiled.on_review(&unit).await;

    let adopted = compiled
        .pipeline
        .adopt(&row, &compiled_candidate(), Timestamp::now())
        .await
        .map(|_| ())
        .map_err(|refused| format!("{refused:?}"));

    assert_eq!(
        (Ok(()), compiled.with_every_song()),
        (adopted, compiled.listed(&arrived).await),
        "the album has a track for the song once its list follows today's main edition",
    );
}

// The first file on record is 20 s longer than its track: no tracklist counts
// it as a file it takes.
#[tokio::test]
async fn a_song_put_into_the_albums_own_folder_is_taken_in_beside_the_files_on_record() {
    let compiled = compiled_from(&songs_before(), &SONGS).await;
    write_song(&compiled.held[0], 1, ONE_FILED, 20_000);
    let folder = compiled.held[0].parent().expect("the album's folder");
    let arrived = folder.join("13 - Mike.flac");
    write_song(&arrived, 13, ARRIVING, 0);
    let unit = ScanUnit {
        media_type: MediaType::Music,
        key: utf8(folder),
        files: compiled
            .held
            .iter()
            .chain([&arrived])
            .map(|file| utf8(file))
            .collect(),
    };

    let verdict = compiled.process(&unit).await;

    assert_eq!(
        (UnitVerdict::Confident, compiled.with_every_song()),
        (verdict, compiled.listed(&arrived).await),
        "only the song not on record yet has to fit",
    );
}

#[tokio::test]
async fn a_list_that_takes_the_folder_stays_though_the_main_edition_was_reordered() {
    let reordered: Vec<&str> = songs_before().into_iter().chain([ARRIVING]).collect();
    let compiled = compiled_from(&SONGS, &reordered).await;
    let (unit, arrived) = compiled.arriving_folder();
    let before = compiled.tracks().await;

    let verdict = compiled.process(&unit).await;

    assert_eq!(
        (UnitVerdict::Confident, before, compiled.with_every_song()),
        (
            verdict,
            compiled.tracks().await,
            compiled.listed(&arrived).await,
        ),
        "the album lists the song already, so it lands there and no track moves",
    );
}

#[tokio::test]
async fn a_main_edition_without_a_song_that_has_a_file_changes_nothing() {
    let without_the_last: Vec<&str> = SONGS
        .into_iter()
        .filter(|title| *title != LAST_FILED)
        .collect();
    let compiled = compiled_from(&songs_before(), &without_the_last).await;
    let (unit, arrived) = compiled.arriving_folder();
    let before = compiled.tracks().await;

    let verdict = compiled.process(&unit).await;

    assert_eq!(
        (
            UnitVerdict::NeedsReview,
            before,
            Listed {
                edition: None,
                songs: titled(&songs_before()),
                held_on: compiled.held_on.clone(),
                arrived_on: None,
            },
        ),
        (
            verdict,
            compiled.tracks().await,
            compiled.listed(&arrived).await,
        ),
        "today's main edition lacks Zulu, which has a file, so the list stays and the folder \
         waits on the review screen",
    );
}

impl Compiled {
    async fn process(&self, unit: &ScanUnit) -> UnitVerdict {
        self.pipeline
            .process(unit, 1_000)
            .await
            .expect("the scan judges the folder")
    }

    fn arriving_folder(&self) -> (ScanUnit, PathBuf) {
        let folder = music_folder(&self.dir, COMPILED);
        let arrived = folder.join("13 - Mike.flac");
        write_song(&arrived, 13, ARRIVING, 0);
        let unit = ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&folder),
            files: vec![utf8(&arrived)],
        };
        (unit, arrived)
    }

    async fn on_review(&self, unit: &ScanUnit) -> ScanReviewItem {
        review_row(
            &self.storage,
            ReviewMedia::Music,
            &unit.key,
            stored_listing(&[compiled_candidate().to_string()]),
            1_000,
        )
        .await
    }

    fn with_every_song(&self) -> Listed {
        Listed {
            edition: None,
            songs: titled(&SONGS),
            held_on: self.held_on.clone(),
            arrived_on: Some(ITS_SLOT),
        }
    }

    async fn listed(&self, arrived: &Path) -> Listed {
        Listed {
            edition: album_release(&self.storage, self.album.id).await,
            songs: self
                .tracks()
                .await
                .into_iter()
                .map(|track| track.title)
                .collect(),
            held_on: tracks_of(&self.storage, &self.held).await,
            arrived_on: recorded_slot(&self.storage, arrived).await,
        }
    }

    async fn tracks(&self) -> Vec<Track> {
        let mut tracks = self
            .storage
            .tracks()
            .by_album(self.album.id)
            .await
            .expect("the album's tracks read");
        tracks.sort_by_key(|track| (track.disc_number, track.track_number));
        tracks
    }
}

// An album following its main edition that lists `listed`, each song but
// `ARRIVING` with a file, while MusicBrainz's main edition lists `today`.
async fn compiled_from(listed: &[&str], today: &[&str]) -> Compiled {
    let musicbrainz = listing_today(today).await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&musicbrainz)).await;
    let album = seed_artist_with_album(&storage, ARTIST_MB, COMPILED_RG, COMPILED).await;
    let tracks: Vec<cider_storage::EditionTrack> = (1..)
        .zip(listed)
        .map(|(track_number, title)| cider_storage::EditionTrack {
            mb_id: Some(mbid(&recording_of(title))),
            disc_number: 1,
            track_number,
            title: (*title).to_owned(),
            duration_ms: i64::try_from(length_of(title)).ok(),
            artist_credit: None,
            optional: false,
        })
        .collect();
    storage
        .tracks()
        .populate_edition(album.id, &AlbumEdition::Standard, &tracks, Timestamp::now())
        .await
        .expect("the stored tracklist is written");
    let folder = music_folder(&dir, "Compiled (2019)");
    let mut held = Vec::new();
    for track in storage
        .tracks()
        .by_album(album.id)
        .await
        .expect("the album's tracks read")
        .iter()
        .filter(|track| track.title != ARRIVING)
    {
        let path = folder.join(format!("{:02} - {}.flac", track.track_number, track.title));
        write_song(&path, u32::from(track.track_number), &track.title, 0);
        record_on(&storage, track, &path).await;
        held.push(path);
    }
    let held_on = tracks_of(&storage, &held).await;
    Compiled {
        pipeline: Arc::new(pipeline),
        storage,
        dir,
        album,
        held,
        held_on,
        _musicbrainz: musicbrainz,
    }
}

// The browse and the main edition are read once each, whatever is asked for
// the folder; the cassette, too short to hold the song, is never read.
async fn listing_today(today: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 1,
            "offset": 0,
            "release-groups": [{
                "id": COMPILED_RG,
                "title": COMPILED,
                "primary-type": "Album",
                "artist-credit": [{ "name": MUSIC_ARTIST, "artist": { "id": ARTIST_MB } }]
            }]
        })))
        .mount(&server)
        .await;
    let edition = |id: &str, format: &str, tracks: usize| {
        serde_json::json!({
            "id": id,
            "title": COMPILED,
            "status": "Official",
            "media": [{ "format": format, "track-count": tracks }],
        })
    };
    Mock::given(method("GET"))
        .and(path("/ws/2/release"))
        .and(query_param("release-group", COMPILED_RG))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "release-count": 2,
            "releases": [
                edition(CASSETTE, "Cassette", 9),
                edition(MAIN_TODAY, "CD", today.len()),
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let tracks: Vec<serde_json::Value> = today
        .iter()
        .zip(1_u16..)
        .map(|(title, position)| {
            serde_json::json!({
                "number": position.to_string(),
                "position": position,
                "title": title,
                "length": length_of(title),
                "recording": { "id": recording_of(title) },
                "artist-credit": [{ "name": MUSIC_ARTIST }]
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release/{MAIN_TODAY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": MAIN_TODAY,
            "media": [{ "position": 1, "tracks": tracks }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    server
}

fn compiled_candidate() -> CandidateRef {
    candidate_ref(&format!("mbid:{ARTIST_MB}:{COMPILED_RG}"))
}

fn songs_before() -> Vec<&'static str> {
    SONGS
        .into_iter()
        .filter(|title| *title != ARRIVING)
        .collect()
}

fn titled(songs: &[&str]) -> Vec<String> {
    songs.iter().map(|title| (*title).to_owned()).collect()
}

fn place_of(title: &str) -> u64 {
    (0..)
        .zip(SONGS)
        .find(|(_, song)| *song == title)
        .map(|(place, _)| place)
        .expect("one of the songs")
}

fn recording_of(title: &str) -> String {
    format!("33333333-3333-4333-8333-0000000000{:02}", place_of(title))
}

// Far enough apart that no song passes for a copy of another.
fn length_of(title: &str) -> u64 {
    120_000 + 10_000 * place_of(title)
}

fn write_song(file: &Path, number: u32, title: &str, longer_ms: u64) {
    media_files::write_tagged_flac(
        file,
        Some(Duration::from_millis(length_of(title) + longer_ms)),
        &AudioTags {
            disc: Some(1),
            release: Some(MAIN_TODAY),
            recording: Some(&recording_of(title)),
            ..music_tags(number, title, COMPILED, COMPILED_RG)
        },
    );
}

async fn tracks_of(storage: &Storage, files: &[PathBuf]) -> Vec<Option<i64>> {
    let mut tracks = Vec::with_capacity(files.len());
    for file in files {
        tracks.push(recorded_track(storage, file).await);
    }
    tracks
}
