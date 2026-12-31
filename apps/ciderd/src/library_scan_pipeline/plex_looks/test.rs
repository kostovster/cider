use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_core::{AlbumGenres, Genre, GenreSource, MbId, MediaType, ReleaseType, VotedGenre};
use cider_events::NoopLibraryPublisher;
use cider_mediaserver::PlexClient;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewAlbum, NewTrack, NewTrackFile, PlexSettingsUpdate, Storage};
use jiff::{SignedDuration, Timestamp};

use self::stand_in::{Entry, Picture, Plex};
use super::AlbumLooks;
use crate::acquire::test_support::quiet_bus;
use crate::library_scan_pipeline::{CiderScanPipeline, ScanCollaborators, plex_merge, rejudge};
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
const PHOTO: &str = "/library/metadata/90/thumb/1";
const DISCOGS: &str = "https://covers.example/discogs.jpg";
const LASTFM: &str = "metadata://posters/lastfm";
// The archive's front picture of the first release group.
const FRONT: &str =
    "https://coverartarchive.org/release-group/f22942a1-6f70-4f48-866e-238cb2308fb1/front-1200";

struct Home {
    storage: Storage,
    plex: Plex,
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
            artist_id,
            stop: StopSignal::default(),
            _dir: dir,
        };
        home.switch(true).await;
        home
    }

    async fn switch(&self, genres_and_covers: bool) {
        self.save(None, genres_and_covers).await;
    }

    async fn save(&self, url: Option<&str>, genres_and_covers: bool) {
        self.storage
            .plex_settings()
            .put(
                &PlexSettingsUpdate {
                    url: url.map(ToOwned::to_owned),
                    token: None,
                    movies_section: None,
                    series_section: None,
                    music_section: None,
                    genres_and_covers,
                },
                1,
            )
            .await
            .expect("Plex's settings are saved");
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

    async fn pass(&self, now: i64) {
        self.pass_with(self.plex.client(), now).await;
    }

    async fn pass_with(&self, plex: Arc<PlexClient>, now: i64) {
        let looks = AlbumLooks {
            covers_come_in: Duration::from_millis(5),
            ..AlbumLooks::new(Some(plex), self.stop.clone())
        };
        looks
            .pass(&self.storage, at(now))
            .await
            .expect("the pass reads and records");
    }

    // Its first album's entry shows a cover `width` wide, or none, that no one
    // locked, and lists `known` besides, some seconds after the first ask.
    async fn small_cover(&self, width: Option<u32>, known: &[(&str, Picture)]) {
        self.album(0, "The Warning", LONG_AGO, &["house"]).await;
        self.plex.with(|shown| {
            shown.lists_covers_late = true;
            for (cover, picture) in width
                .map(|width| (SMALL, same(width)))
                .into_iter()
                .chain(known.iter().copied())
            {
                shown.pictures.insert(cover.to_owned(), picture);
            }
        });
        self.plex.change("101", |entry| {
            entry.locked.clear();
            entry.cover = width.map(|_| SMALL.to_owned());
            entry.covers = entry
                .cover
                .iter()
                .cloned()
                .chain(known.iter().map(|&(cover, _)| cover.to_owned()))
                .collect();
        });
    }

    // Its first album's entry has no cover, so that Plex shows the artist's
    // photo, the picture of the small cover `width` wide.
    fn shows_its_artist(&self, width: u32) {
        self.plex
            .with(|shown| shown.pictures.insert(PHOTO.to_owned(), same(width)));
        self.plex.change("101", |entry| {
            entry.cover = None;
            entry.artist_s = Some(PHOTO.to_owned());
        });
    }

    fn archive_has(&self, picture: Picture) {
        self.plex
            .with(|shown| shown.pictures.insert(FRONT.to_owned(), picture));
    }

    fn asked_the_archive(&self) -> usize {
        self.plex.with(|shown| {
            let handed_over = shown.handed_over.iter();
            handed_over.filter(|address| *address == FRONT).count()
        })
    }

    // The cover the first entry shows, and whether it is locked.
    fn cover(&self) -> (Option<String>, bool) {
        self.cover_of("101")
    }

    fn cover_of(&self, key: &str) -> (Option<String>, bool) {
        let entry = self.plex.entry(key);
        (entry.cover, entry.locked.contains("thumb"))
    }

    // A pass that cider is stopped in while it waits for Plex to answer `line`.
    async fn cut_off_at(&self, line: &str, now: i64) {
        let is_asked = || {
            self.plex
                .with(|shown| shown.asked.iter().any(|asked| asked == line))
        };
        self.plex
            .with(|shown| shown.stalls_at = Some(line.to_owned()));
        tokio::select! {
            () = self.pass(now) => panic!("the pass ends without an answer to {line}"),
            () = async {
                while !is_asked() {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
        self.plex.with(|shown| shown.stalls_at = None);
    }

    // The first album has the songs 2 to `songs` besides, which Plex shows as entry 103.
    async fn split_off(&self, album_id: i64, songs: u16) {
        for number in 2..=songs {
            self.song(album_id, "The Warning", number, LONG_AGO).await;
        }
        self.pick(0, &["house"]).await;
        let other = Entry {
            files: (2..=songs)
                .map(|number| format!("The Warning/{number}.flac"))
                .collect(),
            ..self.plex.entry("101")
        };
        self.plex
            .with(|shown| shown.entries.insert("103".to_owned(), other));
    }

    fn entries(&self) -> Vec<String> {
        self.plex
            .with(|shown| shown.entries.keys().cloned().collect())
    }
}

// The picture of the small cover shown, this wide.
const fn same(width: u32) -> Picture {
    alike(width, 0)
}

// One alike to it by 1 less a 128th of `turned`.
const fn alike(width: u32, turned: usize) -> Picture {
    Picture {
        turned,
        ..greys(width, 200, 40)
    }
}

// The same picture with these greys in place of its 200 and 40.
const fn greys(width: u32, light: u8, dark: u8) -> Picture {
    coloured(width, [light; 3], [dark; 3])
}

const fn coloured(width: u32, light: [u8; 3], dark: [u8; 3]) -> Picture {
    Picture {
        width,
        turned: 0,
        light,
        dark,
    }
}

// The greys of the small cover shown, to two of 255, with colours 30 away from it.
const fn vivid(width: u32) -> Picture {
    coloured(width, [240, 190, 160], [80, 30, 0])
}

fn chosen(cover: &str) -> (Option<String>, bool) {
    (Some(cover.to_owned()), true)
}

fn left_as_it_was() -> (Option<String>, bool) {
    (Some(SMALL.to_owned()), false)
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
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
async fn names_someone_locked_stay_when_cider_picked_the_same_and_picks_others() {
    for (locked, style) in [(&["genre", "style"][..], "House"), (&["genre"], "Techno")] {
        let home = Home::new().await;
        home.album(0, "The Warning", LONG_AGO, &["house"]).await;
        home.plex.change("101", |entry| {
            entry.genre = names(&["House"]);
            entry.style = names(&["House"]);
            entry.locked.extend(names(locked));
        });
        home.pass(NOW).await;

        home.pick(0, &["techno"]).await;
        home.pass(NOW + HOUR).await;

        let entry = home.plex.entry("101");
        assert_eq!(
            [names(&["House"]), names(&[style])],
            [entry.genre, entry.style],
            "{locked:?} locked",
        );
    }
}

#[tokio::test]
async fn genres_whose_record_was_lost_stay_like_someone_s() {
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &["house"]).await;
    home.pass(NOW).await;
    // Another address, and the first one again.
    home.save(Some("http://other.example:32400"), true).await;
    home.save(None, true).await;
    home.pass(NOW + HOUR).await;

    home.pick(0, &["techno"]).await;
    home.pass(NOW + 2 * HOUR).await;

    let entry = home.plex.entry("101");
    assert_eq!(
        [names(&["House"]), names(&["House"])],
        [entry.genre, entry.style]
    );
}

#[tokio::test]
async fn genres_written_before_cider_is_cut_off_at_the_cover_are_known_for_cider_s() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[]).await;
    home.cut_off_at("GET /library/metadata/101/posters", NOW)
        .await;
    let after_the_cut = home.plex.entry("101").genre;

    home.pick(0, &["techno"]).await;
    home.pass(NOW + 60).await;

    assert_eq!(
        [names(&["House"]), names(&["Techno"])],
        [after_the_cut, home.plex.entry("101").genre],
    );
}

#[tokio::test]
async fn a_look_cut_off_at_the_cover_is_taken_up_again_within_the_hour() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[(DISCOGS, same(900))]).await;
    home.cut_off_at("GET /library/metadata/101/posters", NOW)
        .await;

    home.pass(NOW + HOUR).await;

    assert_eq!(chosen(DISCOGS), home.cover());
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
    home.split_off(album, 2).await;

    home.pass(NOW).await;

    assert_eq!(names(&["101"]), home.entries());
    assert_eq!(names(&["House"]), home.plex.entry("101").genre);
}

#[tokio::test]
async fn a_field_given_back_to_plex_stays_so_when_split_entries_are_joined_into_its_entry() {
    let home = Home::new().await;
    let album = home.album(0, "The Warning", LONG_AGO, &["house"]).await;
    home.pass(NOW).await;
    home.plex.change("101", |entry| {
        entry.locked.remove("style");
        entry.style = names(&["Dance"]);
    });
    home.split_off(album, 2).await;

    home.pass(NOW + MONTH).await;

    let entry = home.plex.entry("101");
    assert_eq!(
        (names(&["101"]), names(&["Dance"]), false),
        (home.entries(), entry.style, entry.locked.contains("style")),
    );
}

#[tokio::test]
async fn genres_someone_locked_on_the_smaller_of_two_split_entries_stay() {
    for looks_are_on in [true, false] {
        let home = Home::new().await;
        let album = home.album(0, "The Warning", LONG_AGO, &["house"]).await;
        home.split_off(album, 3).await;
        home.plex.change("101", |entry| {
            entry.genre = names(&["My Own"]);
            entry.locked = ["genre".to_owned()].into();
        });
        home.plex.change("103", |entry| entry.locked.clear());

        if looks_are_on {
            home.pass(NOW).await;
        } else {
            let held = plex_merge::held_albums(&home.storage, &[album])
                .await
                .expect("the album reads");
            home.plex
                .client()
                .merge_split_albums(&held, Duration::from_mins(1), "a_test")
                .await;
        }

        assert_eq!(names(&["101"]), home.entries(), "looks on: {looks_are_on}");
        assert_eq!(names(&["My Own"]), home.plex.entry("101").genre);
    }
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
async fn a_small_cover_gives_way_to_the_nearest_in_colour_of_the_sharper_ones_then_to_the_widest() {
    for (known, archived, now_shown) in [
        (
            vec![(DISCOGS, greys(600, 205, 45))],
            greys(2_000, 212, 52),
            DISCOGS,
        ),
        // Between ten and twenty away both, so the widest.
        (
            vec![(DISCOGS, greys(600, 211, 51))],
            greys(1_200, 219, 59),
            FRONT,
        ),
        // Of two less than ten away the widest, though less alike than the other.
        (
            vec![(DISCOGS, same(600)), (LASTFM, alike(1_000, 14))],
            same(900),
            LASTFM,
        ),
        // Of two as near and as wide one Plex lists.
        (vec![(DISCOGS, same(1_200))], same(1_200), DISCOGS),
        // Plex cannot hand over one it lists.
        (
            vec![(DISCOGS, same(600)), (LASTFM, same(0))],
            same(450),
            DISCOGS,
        ),
    ] {
        let home = Home::new().await;
        home.small_cover(Some(300), &known).await;
        home.archive_has(archived);
        home.plex
            .with(|shown| shown.pictures.retain(|_, picture| 0 < picture.width));

        home.pass(NOW).await;

        assert_eq!(
            chosen(now_shown),
            home.cover(),
            "{known:?} known, {archived:?} archived",
        );
    }
}

#[tokio::test]
async fn a_sharper_cover_that_is_another_picture_is_never_taken() {
    // The likeness of the first is 0.703, of the second 0.688.
    for (turned, now) in [(38, chosen(DISCOGS)), (40, left_as_it_was())] {
        let home = Home::new().await;
        home.small_cover(Some(300), &[(DISCOGS, alike(600, turned))])
            .await;
        home.archive_has(alike(1_200, 128));

        home.pass(NOW).await;

        assert_eq!(now, home.cover(), "with {turned} points turned round");
    }
}

#[tokio::test]
async fn a_duller_copy_of_the_picture_never_takes_the_place_of_a_small_cover() {
    for (kind, shown, offered) in [
        // Its greys are those of the cover, to a fifth of one.
        (
            "a colour cast",
            same(300),
            coloured(900, [255, 161, 255], [120, 7, 0]),
        ),
        ("a paler one", same(300), greys(900, 184, 56)),
        ("a darker one", same(300), greys(900, 160, 20)),
        ("one of its greys alone", vivid(300), same(900)),
        ("one lighter by 36", same(300), greys(900, 236, 76)),
        ("one of a plain cover", greys(300, 90, 90), same(900)),
    ] {
        let home = Home::new().await;
        home.small_cover(Some(300), &[(DISCOGS, offered)]).await;
        home.plex
            .with(|plex| plex.pictures.insert(SMALL.to_owned(), shown));

        home.pass(NOW).await;

        assert_eq!(left_as_it_was(), home.cover(), "{kind}");
    }
}

#[tokio::test]
async fn a_copy_in_other_colours_that_is_no_duller_takes_the_place_of_a_small_cover() {
    for (kind, offered) in [
        ("a more vivid one, 30 away", vivid(900)),
        ("one lighter by 35", greys(900, 235, 75)),
        (
            "one 15 away with eight tenths of the strength",
            greys(900, 185, 55),
        ),
        (
            "one 16 away with more than nine tenths of it",
            greys(900, 210, 62),
        ),
    ] {
        let home = Home::new().await;
        home.small_cover(Some(300), &[(DISCOGS, offered)]).await;

        home.pass(NOW).await;

        assert_eq!(chosen(DISCOGS), home.cover(), "{kind}");
    }
}

#[tokio::test]
async fn an_album_that_shows_no_cover_gets_the_archive_s_else_the_first_wide_one_plex_lists() {
    let known = [
        ("https://covers.example/small.jpg", same(499)),
        (DISCOGS, alike(500, 64)),
        (LASTFM, same(1_000)),
    ];
    for (archived, now_shown) in [
        (Some(same(500)), FRONT),
        (Some(same(499)), DISCOGS),
        (None, DISCOGS),
    ] {
        let home = Home::new().await;
        home.small_cover(None, &known).await;
        if let Some(archived) = archived {
            home.archive_has(archived);
        }

        home.pass(NOW).await;

        assert_eq!(chosen(now_shown), home.cover(), "{archived:?} archived");
    }
}

#[tokio::test]
async fn an_album_that_shows_its_artist_s_photo_gets_a_cover_like_one_that_shows_none() {
    // None is a copy of the photo.
    let known = [(DISCOGS, alike(500, 128)), (LASTFM, alike(1_000, 128))];
    for photo in [300, 1_000] {
        for (archived, now_shown) in [(Some(alike(1_200, 128)), FRONT), (None, DISCOGS)] {
            let home = Home::new().await;
            home.small_cover(None, &known).await;
            home.shows_its_artist(photo);
            if let Some(archived) = archived {
                home.archive_has(archived);
            }

            home.pass(NOW).await;

            assert_eq!(
                chosen(now_shown),
                home.cover(),
                "a photo {photo} wide, {archived:?} archived",
            );
        }
    }
}

#[tokio::test]
async fn an_artist_s_photo_someone_locked_or_got_for_a_cover_given_back_stays() {
    let (locked, given_back) = (Home::new().await, Home::new().await);
    for home in [&locked, &given_back] {
        home.small_cover(Some(300), &[(DISCOGS, same(900))]).await;
    }
    locked.shows_its_artist(300);
    locked.plex.change("101", |entry| {
        entry.locked.insert("thumb".to_owned());
    });
    given_back.pass(NOW).await;
    let put_up = given_back.cover();
    given_back.shows_its_artist(300);
    given_back.plex.change("101", |entry| {
        entry.locked.remove("thumb");
    });

    for home in [&locked, &given_back] {
        home.pass(NOW + MONTH).await;
    }

    assert_eq!(
        [chosen(DISCOGS), (None, true), (None, false)],
        [put_up, locked.cover(), given_back.cover()],
    );
}

#[tokio::test]
async fn a_cover_plex_stores_is_chosen_like_one_from_the_web() {
    for cover in [LASTFM, "upload://posters/sent", DISCOGS] {
        let home = Home::new().await;
        home.small_cover(Some(300), &[(cover, same(600))]).await;

        home.pass(NOW).await;

        assert_eq!(chosen(cover), home.cover());
    }
}

#[tokio::test]
async fn a_wide_or_locked_cover_is_left_and_no_other_is_looked_for() {
    for (width, locked) in [(500, false), (300, true)] {
        let home = Home::new().await;
        home.small_cover(Some(width), &[(DISCOGS, same(2_000))])
            .await;
        if locked {
            home.plex.change("101", |entry| {
                entry.locked.insert("thumb".to_owned());
            });
        }

        home.pass(NOW).await;

        assert_eq!((Some(SMALL.to_owned()), locked), home.cover());
        assert_eq!(0, home.asked_the_archive());
    }
}

#[tokio::test]
async fn a_cover_given_back_to_plex_stays_plex_s_own_until_plex_makes_a_new_entry() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[(DISCOGS, same(900))]).await;
    home.pass(NOW).await;
    let at_first = home.cover();
    // Unlocked and refreshed, so that Plex shows its own again.
    home.plex.change("101", |entry| {
        entry.locked.remove("thumb");
        entry.cover = Some(SMALL.to_owned());
    });
    home.pass(NOW + MONTH).await;
    let given_back = home.cover();
    let anew = home.plex.entry("101");
    home.plex
        .with(|shown| shown.entries = [("201".to_owned(), anew)].into());
    home.pass(NOW + 2 * MONTH).await;

    assert_eq!(
        [chosen(DISCOGS), left_as_it_was(), chosen(DISCOGS)],
        [at_first, given_back, home.cover_of("201")],
    );
}

#[tokio::test]
async fn a_listed_cover_plex_gets_no_answer_for_is_asked_for_again_within_the_day() {
    for (status, an_hour_later) in [
        (500, chosen(DISCOGS)),
        (401, chosen(DISCOGS)),
        // No such picture is an answer, so the month begins.
        (404, left_as_it_was()),
    ] {
        let home = Home::new().await;
        home.small_cover(Some(300), &[(DISCOGS, same(900))]).await;
        home.plex
            .with(|shown| shown.unread.insert(DISCOGS.to_owned(), status));

        home.pass(NOW).await;
        let at_first = home.cover();
        home.plex.with(|shown| shown.unread.clear());
        home.pass(NOW + HOUR).await;

        assert_eq!(
            (left_as_it_was(), an_hour_later),
            (at_first, home.cover()),
            "a {status}",
        );
    }
}

#[tokio::test]
async fn an_answer_that_holds_for_every_cover_ends_their_measuring_and_not_the_pass() {
    const OTHER: &str = "https://covers.example/other.jpg";
    for (status, asked_for) in [(500, vec![DISCOGS, OTHER]), (401, vec![DISCOGS])] {
        let home = Home::new().await;
        home.small_cover(Some(300), &[(DISCOGS, same(900)), (OTHER, same(900))])
            .await;
        home.album(1, "Coming on Strong", LONG_AGO, &["house"])
            .await;
        home.plex.with(|shown| {
            shown.unread = [DISCOGS, OTHER]
                .map(|cover| (cover.to_owned(), status))
                .into();
        });

        home.pass(NOW).await;

        let listed: Vec<String> = home.plex.with(|shown| {
            let handed_over = shown.handed_over.iter();
            handed_over
                .filter(|cover| [DISCOGS, OTHER].contains(&cover.as_str()))
                .cloned()
                .collect()
        });
        assert_eq!(asked_for, listed, "a {status}");
        assert_eq!(names(&["House"]), home.plex.entry("102").genre);
    }
}

#[tokio::test]
async fn a_cover_no_source_beats_by_a_third_stays_and_is_sought_again_in_a_month() {
    let home = Home::new().await;
    home.small_cover(Some(420), &[(DISCOGS, same(559))]).await;
    home.archive_has(same(499));

    home.pass(NOW).await;
    // Other genres bring the album back long before its month is over.
    home.pick(0, &["techno"]).await;
    home.pass(NOW + DAY).await;
    let within_the_month = (home.cover(), home.asked_the_archive());
    home.archive_has(same(560));
    home.pass(NOW + DAY + MONTH).await;

    assert_eq!((left_as_it_was(), 1), within_the_month);
    assert_eq!(chosen(FRONT), home.cover());
}

#[tokio::test]
async fn an_archive_plex_gets_no_answer_from_is_asked_again_within_the_day() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[]).await;
    home.archive_has(same(900));
    home.plex
        .with(|shown| shown.unread.insert(FRONT.to_owned(), 500));

    home.pass(NOW).await;
    let at_first = home.cover();
    home.plex.with(|shown| shown.unread.clear());
    home.pass(NOW + HOUR).await;

    assert_eq!(left_as_it_was(), at_first);
    assert_eq!(chosen(FRONT), home.cover());
}

#[tokio::test]
async fn an_archive_lost_between_the_look_and_the_choice_is_asked_again_within_the_day() {
    let home = Home::new().await;
    home.small_cover(Some(300), &[]).await;
    home.archive_has(same(900));
    home.plex.with(|shown| {
        shown
            .fails
            .push(("POST /library/metadata/101/posters".to_owned(), 500));
    });

    home.pass(NOW).await;
    home.plex.with(|shown| shown.fails.clear());
    home.pass(NOW + HOUR).await;

    assert_eq!(chosen(FRONT), home.cover());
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
async fn the_line_of_a_pass_names_its_first_failure_whether_or_not_plex_ended_it() {
    let capture = crate::acquire::shared::test::capture();
    for (second, level) in [(404, "INFO"), (401, "WARN")] {
        let home = Home::new().await;
        for (place, title) in ["The Warning", "Coming on Strong"].into_iter().enumerate() {
            home.album(place, title, LONG_AGO, &["house"]).await;
        }
        // Keys no other test's line names.
        let (one, other) = (format!("{second}01"), format!("{second}02"));
        home.plex.with(|shown| {
            shown.entries = [one.clone(), other.clone()]
                .into_iter()
                .zip(std::mem::take(&mut shown.entries).into_values())
                .collect();
            shown.fails = vec![
                (format!("/library/metadata/{one}/children"), 404),
                (format!("/library/metadata/{other}/children"), second),
            ];
        });

        home.pass(NOW).await;

        let first_error =
            format!("first_error=plex answered not found for `/library/metadata/{one}/children`");
        assert!(
            capture.has_line_with(&[level, "looked_at=2", "failed=2", &first_error]),
            "with a {second} for the second album; log:\n{}",
            capture.text(),
        );
    }
}

#[tokio::test]
async fn a_pass_without_a_failure_names_none() {
    let capture = crate::acquire::shared::test::capture();
    let home = Home::new().await;
    home.album(0, "The Warning", LONG_AGO, &["house"]).await;

    home.pass(NOW).await;

    // Every test's lines, this one's among them.
    let text = capture.text();
    let without: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("looked at the albums' genres") && line.contains("failed=0"))
        .collect();
    assert!(!without.is_empty(), "the pass writes its line");
    assert!(without.iter().all(|line| !line.contains("first_error")));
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
    home.small_cover(Some(300), &[(DISCOGS, same(900))]).await;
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
    );

    let repeating = tokio::spawn(rejudge::run_review_rejudge(
        Arc::new(pipeline),
        Some(home.plex.client()),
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
