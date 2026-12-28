use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cider_api::ArtworkCache;
use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_core::{AlbumGenres, Genre, GenreSource, MbId, MediaType, ReleaseType, VotedGenre};
use cider_events::NoopLibraryPublisher;
use cider_mediaserver::PlexClient;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewAlbum, NewTrack, NewTrackFile, PlexSettingsUpdate, Storage};
use jiff::{SignedDuration, Timestamp};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use self::stand_in::{Entry, Plex};
use super::{AlbumLooks, CoverSources};
use crate::acquire::test_support::quiet_bus;
use crate::library_scan_pipeline::{CiderScanPipeline, ScanCollaborators, rejudge};
use crate::shared_parts::SharedParts;
use crate::stopping::StopSignal;

mod stand_in;

const NOW: i64 = 100_000_000;
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
const MONTH: i64 = 30 * DAY;
const LONG_AGO: i64 = NOW - 30 * DAY;
const RELEASE_GROUPS: [&str; 2] = [
    "f22942a1-6f70-4f48-866e-238cb2308fb1",
    "f22942a1-6f70-4f48-866e-238cb2308fb2",
];
const SMALL: &str = "/library/metadata/101/thumb/1";
const DISCOGS: &str = "https://covers.example/discogs.jpg";
const LASTFM: &str = "metadata://posters/lastfm";

struct Home {
    storage: Storage,
    plex: Plex,
    archive: MockServer,
    artist_id: i64,
    stop: StopSignal,
    _dir: tempfile::TempDir,
}

impl Home {
    async fn new() -> Self {
        let TestStorage { storage, dir } = storage().await;
        let profile = test_util::quality_profile(
            "Music",
            MediaType::Music,
            &[cider_core::QualityTier::Flac],
            cider_core::QualityTier::Flac,
        );
        let placement = Placement::seed(&storage, "/music", profile).await;
        let metadata = storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default profile")
            .id;
        let artist_id = storage
            .artists()
            .create(&test_util::new_artist("Hot Chip", placement, metadata))
            .await
            .expect("artist")
            .id;
        let home = Self {
            storage,
            plex: Plex::new().await,
            archive: MockServer::start().await,
            artist_id,
            stop: StopSignal::default(),
            _dir: dir,
        };
        home.switch(true).await;
        home
    }

    async fn switch(&self, genres_and_covers: bool) {
        self.storage
            .plex_settings()
            .put(
                &PlexSettingsUpdate {
                    url: None,
                    token: None,
                    movies_section: None,
                    series_section: None,
                    music_section: None,
                    genres_and_covers,
                },
                1,
            )
            .await
            .expect("the switch is saved");
    }

    // An album of one song, imported at `imported`, which Plex shows as entry `key`.
    async fn album(&self, place: usize, title: &str, imported: i64, genres: &[&str]) -> i64 {
        let album = self
            .storage
            .albums()
            .create(&NewAlbum {
                artist_id: self.artist_id,
                mb_id: MbId::try_from(RELEASE_GROUPS[place]).ok(),
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("album");
        self.song(album.id, title, 1, imported).await;
        self.pick(place, genres).await;
        let entry = Entry {
            artist: "Hot Chip".to_owned(),
            title: title.to_owned(),
            files: vec![format!("{title}/1.flac")],
            genre: names(&["Electronic", "Pop/Rock"]),
            locked: ["thumb".to_owned()].into(),
            ..Entry::default()
        };
        self.plex
            .with(|shown| shown.entries.insert(format!("10{}", place + 1), entry));
        album.id
    }

    async fn song(&self, album_id: i64, title: &str, number: u16, imported: i64) {
        let track = self
            .storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: "A Song".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        self.storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: format!("/music/{title}/{number}.flac"),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(imported),
                grab_id: None,
            })
            .await
            .expect("file");
    }

    // The album's genres become `genres`, over a vote that changes with them.
    async fn pick(&self, place: usize, genres: &[&str]) {
        let genres: Vec<Genre> = genres
            .iter()
            .map(|name| Genre::listed(name).expect("a genre"))
            .collect();
        let vote = VotedGenre {
            genre: genres
                .first()
                .cloned()
                .unwrap_or_else(|| Genre::listed("zydeco").expect("a genre")),
            votes: u32::try_from(genres.len()).expect("a few") + 1,
        };
        let release_group = MbId::try_from(RELEASE_GROUPS[place]).expect("mbid");
        let albums = self.storage.albums();
        albums
            .note_genre_votes(
                self.artist_id,
                &BTreeMap::from([(release_group, vec![vote])]),
            )
            .await
            .expect("votes");
        let picked = (!genres.is_empty()).then_some(AlbumGenres {
            genres,
            source: GenreSource::MusicBrainz,
        });
        for due in albums.genres_due(0, 10).await.expect("due") {
            albums
                .record_genres(&due, picked.as_ref())
                .await
                .expect("the pick");
        }
    }

    fn sources(&self) -> CoverSources {
        CoverSources::for_tests(
            ArtworkCache::new(PathBuf::new()).admitting_any_upstream(),
            self.archive.uri(),
        )
    }

    async fn pass(&self, now: i64) {
        self.pass_with(self.plex.client(), now).await;
    }

    async fn pass_with(&self, plex: Arc<PlexClient>, now: i64) {
        AlbumLooks::new(Some(plex), self.sources(), self.stop.clone())
            .pass(&self.storage, at(now))
            .await
            .expect("the pass reads and records");
    }

    // Its first album's entry shows a cover `width` wide, or none, that no one locked.
    async fn small_cover(&self, width: Option<u32>, covers: &[(&str, u32)]) {
        self.album(0, "The Warning", LONG_AGO, &["house"]).await;
        let widths = covers
            .iter()
            .copied()
            .chain(width.map(|width| (SMALL, width)));
        self.plex.with(|shown| {
            shown.lists_covers_late = true;
            shown
                .widths
                .extend(widths.map(|(cover, width)| (cover.to_owned(), width)));
        });
        self.plex.change("101", |entry| {
            entry.locked.clear();
            entry.cover = width.map(|_| SMALL.to_owned());
            entry.covers = entry
                .cover
                .iter()
                .cloned()
                .chain(covers.iter().map(|&(cover, _)| cover.to_owned()))
                .collect();
        });
    }

    async fn archive_answers(&self, answer: ResponseTemplate) {
        self.archive.reset().await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/release-group/{}/front-1200",
                RELEASE_GROUPS[0]
            )))
            .respond_with(answer)
            .mount(&self.archive)
            .await;
    }

    async fn asked_the_archive(&self) -> usize {
        self.archive
            .received_requests()
            .await
            .expect("recording is on")
            .len()
    }

    // The width of the cover the first entry shows, and whether it is locked.
    fn cover(&self) -> (Option<u32>, bool) {
        let entry = self.plex.entry("101");
        let width = entry
            .cover
            .and_then(|cover| self.plex.with(|shown| shown.widths.get(&cover).copied()));
        (width, entry.locked.contains("thumb"))
    }
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn archived(width: u32) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_bytes(stand_in::picture(width))
}

fn writes(asked: &[String]) -> Vec<&str> {
    asked
        .iter()
        .map(String::as_str)
        .filter(|line| !line.starts_with("GET"))
        .collect()
}

#[tokio::test]
async fn an_album_s_genres_take_the_place_of_plex_s_own_in_both_fields_once() {
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &["synth-pop", "uk garage"])
        .await;

    home.pass(NOW).await;
    let entry = home.plex.entry("101");
    let first = home.plex.take_asked();
    home.pass(NOW + DAY).await;
    let next_day = home.plex.take_asked();
    home.pass(NOW + MONTH).await;

    let genres = names(&["Synth-Pop", "UK Garage"]);
    assert_eq!(
        (&genres, &genres, vec!["genre", "style", "thumb"]),
        (
            &entry.genre,
            &entry.style,
            entry.locked.iter().map(String::as_str).collect()
        ),
    );
    assert_eq!(vec!["PUT /library/sections/7/all"], writes(&first));
    assert_eq!(
        Vec::<String>::new(),
        next_day,
        "nothing is asked of a done album"
    );
    assert_eq!(
        Vec::<&str>::new(),
        writes(&home.plex.take_asked()),
        "a month later it is looked at, and stands as it was written",
    );
}

#[tokio::test]
async fn new_genres_replace_the_ones_cider_wrote_and_never_a_person_s() {
    let home = Home::new().await;
    for (place, title) in ["The Warning", "Coming on Strong"].into_iter().enumerate() {
        home.album(place, title, LONG_AGO, &["house"]).await;
    }
    home.pass(NOW).await;
    home.plex
        .change("102", |entry| entry.genre = names(&["My Own"]));

    for place in [0, 1] {
        home.pick(place, &["techno", "electro"]).await;
    }
    home.pass(NOW + HOUR).await;

    let (ours, theirs) = (home.plex.entry("101"), home.plex.entry("102"));
    let genres = names(&["Techno", "Electro"]);
    assert_eq!(
        [&genres, &genres, &names(&["My Own"]), &genres],
        [&ours.genre, &ours.style, &theirs.genre, &theirs.style],
    );
}

#[tokio::test]
async fn a_field_someone_locked_or_gave_back_to_plex_stays_as_it_is() {
    let home = Home::new().await;
    for (place, title) in ["The Warning", "Coming on Strong"].into_iter().enumerate() {
        home.album(place, title, LONG_AGO, &["house"]).await;
    }
    home.plex.change("101", |entry| {
        entry.locked.insert("genre".to_owned());
    });
    home.pass(NOW).await;
    home.plex.change("102", |entry| {
        entry.locked.remove("style");
        entry.style = names(&["Dance"]);
    });
    home.pass(NOW + MONTH).await;

    let (locked, given_back) = (home.plex.entry("101"), home.plex.entry("102"));
    assert_eq!(
        [
            names(&["Electronic", "Pop/Rock"]),
            names(&["House"]),
            names(&["House"]),
            names(&["Dance"]),
        ],
        [
            locked.genre,
            locked.style,
            given_back.genre,
            given_back.style
        ],
    );
}

#[tokio::test]
async fn an_album_without_genres_keeps_plex_s_own() {
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &[]).await;

    home.pass(NOW).await;

    assert_eq!(
        names(&["Electronic", "Pop/Rock"]),
        home.plex.entry("101").genre
    );
    assert_eq!(Vec::<&str>::new(), writes(&home.plex.take_asked()));
}

#[tokio::test]
async fn nothing_is_asked_while_the_switch_is_off_or_cider_stops() {
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &["house"]).await;

    home.switch(false).await;
    home.pass(NOW).await;
    let switched_off = home.plex.take_asked();
    home.switch(true).await;
    home.stop.give();
    home.pass(NOW).await;

    assert_eq!(Vec::<String>::new(), switched_off);
    assert_eq!(
        vec!["GET /library/sections".to_owned()],
        home.plex.take_asked(),
        "no album is begun once cider stops",
    );
}

#[tokio::test]
async fn an_album_plex_titles_and_credits_otherwise_gets_its_genres_like_any() {
    let home = Home::new().await;
    home.album(0, "Rhythm, Truth & Soul, Vol. 8", LONG_AGO, &["house"])
        .await;
    // Of a folder a piece of the first one's name stands in, too.
    home.album(1, " Truth & Soul", LONG_AGO, &["techno"]).await;
    home.plex.change("101", |entry| {
        entry.title = "Rhythm And Truth EP".to_owned();
        entry.artist = "Various Artists".to_owned();
    });

    home.pass(NOW).await;

    assert_eq!(
        [names(&["House"]), names(&["Techno"])],
        ["101", "102"].map(|key| home.plex.entry(key).genre),
    );
}

#[tokio::test]
async fn split_entries_are_joined_before_the_one_left_is_written() {
    let home = Home::new().await;
    let album = home.album(0, "The Warning", LONG_AGO, &["house"]).await;
    home.song(album, "The Warning", 2, LONG_AGO).await;
    home.pick(0, &["house"]).await;
    let other = Entry {
        files: names(&["The Warning/2.flac"]),
        ..home.plex.entry("101")
    };
    home.plex
        .with(|shown| shown.entries.insert("103".to_owned(), other));

    home.pass(NOW).await;

    let left: Vec<String> = home
        .plex
        .with(|shown| shown.entries.keys().cloned().collect());
    assert_eq!(names(&["101"]), left);
    assert_eq!(names(&["House"]), home.plex.entry("101").genre);
}

#[tokio::test]
async fn a_new_entry_of_an_album_is_written_like_the_first() {
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &["house"]).await;
    home.pass(NOW).await;
    let anew = Entry {
        genre: names(&["Electronic"]),
        style: vec![],
        locked: ["thumb".to_owned()].into(),
        ..home.plex.entry("101")
    };
    home.plex
        .with(|shown| shown.entries = [("201".to_owned(), anew)].into());

    home.pass(NOW + MONTH).await;

    assert_eq!(names(&["House"]), home.plex.entry("201").genre);
}

#[tokio::test]
async fn an_album_plex_does_not_show_is_asked_for_ever_more_rarely() {
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &["house"]).await;
    home.plex.with(|shown| shown.entries.clear());
    let mut asked_after = Vec::new();

    for hour in 0..(45 * 24) {
        home.pass(NOW + hour * HOUR).await;
        if !home.plex.take_asked().is_empty() {
            asked_after.push(hour);
        }
    }

    assert_eq!(vec![0, 1, 7, 31, 199, 919], asked_after);
}

#[tokio::test]
async fn an_album_that_changed_this_week_is_looked_at_again_within_it() {
    let home = Home::new().await;
    home.album(0, "The Warning", NOW - HOUR, &["house"]).await;
    let mut asked_after = Vec::new();

    for hour in 0..(9 * 24) {
        home.pass(NOW + hour * HOUR).await;
        if !home.plex.take_asked().is_empty() {
            asked_after.push(hour);
        }
    }

    assert_eq!(vec![0, 1, 7, 31, 199], asked_after);
}

#[tokio::test]
async fn a_small_cover_gives_way_to_the_widest_one_plex_knows_or_the_archive_has() {
    for (shown, known, archive, now_shown) in [
        // One of Plex's own, listed only some seconds after the first ask.
        (
            Some(300),
            vec![(DISCOGS, 600), (LASTFM, 1_000)],
            Some(900),
            1_000,
        ),
        (Some(300), vec![(DISCOGS, 600)], Some(1_200), 1_200),
        (None, vec![], Some(500), 500),
        // Of two as wide Plex's own.
        (Some(300), vec![(DISCOGS, 1_200)], Some(1_200), 1_200),
        // Plex cannot fetch one it lists.
        (
            Some(300),
            vec![(DISCOGS, 600), ("https://gone.example", 0)],
            None,
            600,
        ),
    ] {
        let home = Home::new().await;
        home.small_cover(shown, &known).await;
        home.plex
            .with(|shown| shown.widths.retain(|_, width| 0 < *width));
        home.archive_answers(archive.map_or_else(|| ResponseTemplate::new(404), archived))
            .await;

        home.pass(NOW).await;

        assert_eq!(
            (Some(now_shown), true),
            home.cover(),
            "{shown:?} shown, {known:?} known, {archive:?} archived",
        );
    }
}

#[tokio::test]
async fn of_two_covers_as_wide_plex_s_own_needs_no_upload() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[(DISCOGS, 1_200)]).await;
    home.archive_answers(archived(1_200)).await;

    home.pass(NOW).await;

    assert_eq!(Some(DISCOGS), home.plex.entry("101").cover.as_deref());
}

#[tokio::test]
async fn a_wide_or_locked_cover_is_left_and_no_other_is_looked_for() {
    for (width, locked) in [(500, false), (300, true)] {
        let home = Home::new().await;
        home.small_cover(Some(width), &[(DISCOGS, 2_000)]).await;
        if locked {
            home.plex.change("101", |entry| {
                entry.locked.insert("thumb".to_owned());
            });
        }

        home.pass(NOW).await;

        assert_eq!((Some(width), locked), home.cover());
        assert_eq!(0, home.asked_the_archive().await);
    }
}

#[tokio::test]
async fn a_cover_no_source_beats_by_a_third_stays_and_is_sought_again_in_a_month() {
    let home = Home::new().await;
    home.small_cover(Some(420), &[(DISCOGS, 559)]).await;
    home.archive_answers(archived(499)).await;

    home.pass(NOW).await;
    // Other genres bring the album back long before its month is over.
    home.pick(0, &["techno"]).await;
    home.pass(NOW + DAY).await;
    let within_the_month = (home.cover(), home.asked_the_archive().await);
    home.archive_answers(archived(560)).await;
    home.pass(NOW + DAY + MONTH).await;

    assert_eq!(((Some(420), false), 1), within_the_month);
    assert_eq!((Some(560), true), home.cover());
}

#[tokio::test]
async fn an_archive_that_does_not_answer_is_asked_again_within_the_day() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[]).await;
    home.archive_answers(ResponseTemplate::new(503)).await;

    home.pass(NOW).await;
    home.archive_answers(archived(900)).await;
    home.pass(NOW + HOUR).await;

    assert_eq!((Some(900), true), home.cover());
}

#[tokio::test]
async fn a_failure_of_one_album_holds_up_no_other_and_one_of_plex_ends_the_pass() {
    for (status, written) in [(401, false), (404, true), (500, true)] {
        let home = Home::new().await;
        for (place, title) in ["The Warning", "Coming on Strong"].into_iter().enumerate() {
            home.album(place, title, LONG_AGO, &["house"]).await;
        }
        home.plex.with(|shown| {
            shown
                .fails
                .push(("/library/metadata/101/children".to_owned(), status));
        });

        home.pass(NOW).await;
        let at_first = home.plex.entry("102").genre == names(&["House"]);
        home.plex.with(|shown| shown.fails.clear());
        // The one that failed is passed over until its hour is up.
        home.pass(NOW + 60).await;
        let soon = home.plex.entry("101").genre == names(&["House"]);
        home.pass(NOW + HOUR).await;

        assert_eq!(
            (written, false, names(&["House"]), names(&["House"])),
            (
                at_first,
                soon,
                home.plex.entry("101").genre,
                home.plex.entry("102").genre
            ),
            "a {status}",
        );
    }
}

#[tokio::test]
async fn a_plex_that_is_away_costs_one_try_and_no_album() {
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &["house"]).await;

    // Nothing listens there.
    home.pass_with(stand_in::client_at("http://127.0.0.1:1"), NOW)
        .await;
    home.pass(NOW + 60).await;

    assert_eq!(names(&["House"]), home.plex.entry("101").genre);
}

#[tokio::test]
async fn a_cover_that_fails_leaves_the_genres_written_and_recorded() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[(DISCOGS, 900)]).await;
    home.plex.with(|shown| {
        shown
            .fails
            .push(("PUT /library/metadata/101/poster".to_owned(), 500));
    });
    home.pass(NOW).await;
    let first = home.plex.take_asked();
    home.plex.with(|shown| shown.fails.clear());
    home.pass(NOW + HOUR).await;

    assert_eq!(
        vec![
            "PUT /library/sections/7/all",
            "PUT /library/metadata/101/poster",
        ],
        writes(&first),
    );
    assert_eq!(
        vec!["PUT /library/metadata/101/poster"],
        writes(&home.plex.take_asked()),
        "the next look writes the cover alone",
    );
}

#[tokio::test]
async fn the_review_loop_looks_at_the_albums_after_its_first_pass() {
    let home = Home::new().await;
    let long_ago = (Timestamp::now() - SignedDuration::from_hours(24 * 30)).as_second();
    home.album(0, "The Warning", long_ago, &["house"]).await;
    let pipeline = CiderScanPipeline::new(
        &SharedParts::for_tests(home.storage.clone(), Arc::new(quiet_bus().0)),
        Arc::new(NoopLibraryPublisher),
        ScanCollaborators {
            movie: None,
            tv: None,
            music: None,
            fingerprints: None,
        },
        ReviewDecisionLock::default(),
        StopSignal::default(),
    );

    let repeating = tokio::spawn(rejudge::run_review_rejudge(
        Arc::new(pipeline),
        Some(home.plex.client()),
        home.sources(),
    ));
    let written = tokio::time::timeout(Duration::from_mins(1), async {
        while home.plex.entry("101").genre != names(&["House"]) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    repeating.abort();

    assert!(written.is_ok(), "the boot pass writes the album's genres");
}
