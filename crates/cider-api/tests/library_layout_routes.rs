//! `GET /api/library/layout` route tests, over music folders on a real disk.

#![allow(clippy::expect_used)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use cider_api::RouterDeps;
use cider_api::test_util::{AdminApi, send};
use cider_core::{Album, MediaType, ReleaseType};
use cider_storage::test_util::{Placement, at, new_artist, seed_root_folder, track_file};
use cider_storage::{NewAlbum, NewTrack};
use cider_test_support::as_plain_user;
use jiff::civil::date;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tempfile::TempDir;

const LAYOUT: &str = "/api/library/layout";

const OPEN: u32 = 0o755;

struct Library {
    api: AdminApi,
    metadata_profile: i64,
    disk: TempDir,
}

impl Library {
    async fn new() -> Self {
        let api = AdminApi::over(RouterDeps::for_tests).await;
        let metadata_profile = api
            .storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default metadata profile")
            .id;
        Self {
            api,
            metadata_profile,
            disk: TempDir::new().expect("a disk"),
        }
    }

    async fn folder(&self, name: &str, there: bool) -> MusicFolder<'_> {
        let path = self.disk.path().join(name);
        if there {
            std::fs::create_dir(&path).expect("a music folder");
        }
        let placement = Placement::on_seeded_profile(
            &self.api.storage,
            MediaType::Music,
            &path.display().to_string(),
        )
        .await;
        MusicFolder {
            library: self,
            path,
            placement,
        }
    }

    async fn layout(&self) -> Value {
        let (status, body) = self.api.send("GET", LAYOUT, None).await;
        assert_eq!(StatusCode::OK, status, "the layout answers: {body}");
        body
    }
}

struct MusicFolder<'library> {
    library: &'library Library,
    path: PathBuf,
    placement: Placement,
}

impl MusicFolder<'_> {
    async fn artist(&self, name: &str) -> i64 {
        self.library
            .api
            .storage
            .artists()
            .create(&new_artist(
                name,
                self.placement,
                self.library.metadata_profile,
            ))
            .await
            .expect("an artist")
            .id
    }

    async fn album(&self, artist: &str, title: &str, year: i16, songs: &[(&str, &str)]) -> Album {
        let storage = &self.library.api.storage;
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: self.artist(artist).await,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(
                    date(year, 1, 1)
                        .to_zoned(TimeZone::UTC)
                        .expect("a day")
                        .timestamp(),
                ),
                monitored: true,
            })
            .await
            .expect("an album");
        for (track_number, (title, below)) in (1..).zip(songs) {
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number,
                    title: (*title).to_owned(),
                    duration_ms: None,
                })
                .await
                .expect("a track");
            self.file(below);
            storage
                .track_files()
                .insert(&track_file(
                    track.id,
                    self.path.join(below).display().to_string(),
                    1,
                    None,
                    None,
                    at(2),
                ))
                .await
                .expect("a recorded song");
        }
        album
    }

    fn file(&self, below: &str) {
        if self.path.is_dir() {
            let path = self.path.join(below);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
            std::fs::write(path, below).expect("a file");
        }
    }

    fn set_mode(&self, mode: u32) {
        std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(mode))
            .expect("the folder's mode is set");
    }
}

struct Untidy {
    deadmau5: i64,
    zoo: i64,
    motifs: i64,
    zed: i64,
    swamp: i64,
}

impl Untidy {
    async fn fill(music: &MusicFolder<'_>) -> Self {
        music
            .album(
                "Caribou",
                "Swim",
                2010,
                &[("Odessa", "Caribou/Swim (2010)/01 - Odessa.flac")],
            )
            .await;
        // Added in an order that is neither the folders' nor the disk's.
        let zed = music
            .album(
                "Zed",
                "Alpha",
                1999,
                &[("One", "Zed/Alpha (1999)/Zed - One.flac")],
            )
            .await;
        let deadmau5 = music
            .album(
                "deadmau5",
                "Random",
                2008,
                &[
                    ("Faxing", "deadmau5/Random CD1/01 Faxing.flac"),
                    ("Slip", "deadmau5/Random CD2/02 Slip.flac"),
                ],
            )
            .await;
        let motifs = music
            .album(
                "20syl",
                "Motifs",
                2014,
                &[
                    (
                        "Voices",
                        "20syl/Motifs (2014)/20syl - Motifs - 01 - Voices.m4a",
                    ),
                    ("Ongoing", "20syl/Motifs (2014)/02 - Ongoing.m4a"),
                ],
            )
            .await;
        let zoo = music
            .album("Zoo", "Ark", 2001, &[("Lion", "Zoo/Ark/01 Lion.flac")])
            .await;
        let swamp = music
            .album(
                "Justin Martin",
                "Swamp Thang",
                2004,
                &[("Kemistry", "Justin Martin/Swamp Thang/01 Kemistry.mp3")],
            )
            .await;
        for unknown in ["02 Swamp Rat.mp3", "03 Fever.mp3"] {
            music.file(&format!("Justin Martin/Swamp Thang/{unknown}"));
        }
        Self {
            deadmau5: deadmau5.id,
            zoo: zoo.id,
            motifs: motifs.id,
            zed: zed.id,
            swamp: swamp.id,
        }
    }
}

fn files_below(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).expect("a folder lists") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            found.extend(files_below(&path));
        } else {
            found.push(path);
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn the_layout_lists_what_a_tidy_up_would_change_and_changes_nothing() {
    let library = Library::new().await;
    let music = library.folder("music", true).await;
    let albums = Untidy::fill(&music).await;
    let before = files_below(library.disk.path());

    let layout = library.layout().await;

    assert_eq!(
        json!({
            "albums": 4,
            "songs": 5,
            "folders": [
                {
                    "album_id": albums.deadmau5,
                    "old_folders": ["deadmau5/Random CD1", "deadmau5/Random CD2"],
                    "folder": "deadmau5/Random (2008)",
                    "songs": 2,
                },
                {
                    "album_id": albums.zoo,
                    "old_folders": ["Zoo/Ark"],
                    "folder": "Zoo/Ark (2001)",
                    "songs": 1,
                },
            ],
            "song_names": [
                {
                    "album_id": albums.motifs,
                    "folder": "20syl/Motifs (2014)",
                    "songs": 1,
                    "old_name": "20syl - Motifs - 01 - Voices.m4a",
                    "new_name": "01 - Voices.m4a",
                },
                {
                    "album_id": albums.zed,
                    "folder": "Zed/Alpha (1999)",
                    "songs": 1,
                    "old_name": "Zed - One.flac",
                    "new_name": "01 - One.flac",
                },
            ],
            "staying": [{
                "album_id": albums.swamp,
                "folder": "Justin Martin/Swamp Thang",
                "reason": {"kind": "unknown_songs", "first": "02 Swamp Rat.mp3", "more": 1},
            }],
            "left_out": {"albums": 0, "folders": []},
        }),
        layout,
        "each album in the list it belongs in, by artist and album whatever their case, and \
         one that is in place in none",
    );
    assert_eq!(
        before,
        files_below(library.disk.path()),
        "nothing on the disk moved",
    );
    library.api.storage.close().await;
}

#[tokio::test]
async fn albums_of_two_library_folders_stand_in_one_order() {
    let library = Library::new().await;
    let (first, second) = (
        library.folder("a", true).await,
        library.folder("b", true).await,
    );
    first
        .album("Zoo", "Ark", 2001, &[("Lion", "Zoo/Ark/01 Lion.flac")])
        .await;
    second
        .album("Air", "Moon", 1998, &[("Sexy", "Air/Moon/01 Sexy.flac")])
        .await;

    let layout = library.layout().await;

    assert_eq!(
        (json!("Air/Moon (1998)"), json!("Zoo/Ark (2001)")),
        (
            layout["folders"][0]["folder"].clone(),
            layout["folders"][1]["folder"].clone(),
        ),
        "a folder is named below its own library folder",
    );
    library.api.storage.close().await;
}

#[tokio::test]
async fn the_albums_that_stay_go_by_the_folder_they_lie_in_a_whole_path_outside_the_library() {
    let library = Library::new().await;
    let music = library.folder("music", true).await;
    let mut unknown_beside = Vec::new();
    for (artist, title, folder) in [
        ("Air", "Moon", "French/Moon"),
        ("Zoo", "Ark", "best of 2001/Ark"),
    ] {
        let song = format!("{folder}/01 One.flac");
        let album = music.album(artist, title, 2001, &[("One", &song)]).await;
        music.file(&format!("{folder}/02 Two.flac"));
        unknown_beside.push(json!({
            "album_id": album.id,
            "folder": folder,
            "reason": {"kind": "unknown_songs", "first": "02 Two.flac", "more": 0},
        }));
    }
    let elsewhere = library.disk.path().join("elsewhere/Moby/Play");
    let song = elsewhere.join("01 Honey.flac").display().to_string();
    let outside = music.album("Moby", "Play", 1999, &[("Honey", &song)]).await;

    let layout = library.layout().await;

    let [air, zoo] = <[Value; 2]>::try_from(unknown_beside).expect("two albums");
    assert_eq!(
        json!([
            {
                "album_id": outside.id,
                "folder": elsewhere,
                "reason": {"kind": "outside_library", "path": song},
            },
            zoo,
            air,
        ]),
        layout["staying"],
        "whoever their artists are",
    );
    library.api.storage.close().await;
}

#[tokio::test]
async fn an_album_is_left_out_too_when_its_new_folder_would_lie_in_a_folder_that_is() {
    let library = Library::new().await;
    let music = library.folder("music", true).await;
    let gone = library.folder("music/Caribou", false).await;
    music
        .album(
            "Caribou",
            "Swim",
            2010,
            &[("Odessa", "dan/Swim/01 Odessa.flac")],
        )
        .await;

    let layout = library.layout().await;

    assert_eq!(
        json!({
            "albums": 0,
            "songs": 0,
            "folders": [],
            "song_names": [],
            "staying": [],
            "left_out": {
                "albums": 1,
                "folders": [{"path": gone.path, "reason": "missing"}],
            },
        }),
        layout,
    );
    library.api.storage.close().await;
}

#[test]
fn a_library_folder_cider_cannot_use_is_left_out_and_says_why() {
    const READ_ONLY: u32 = 0o555;
    const SHUT: u32 = 0o000;

    let (layout, folders) = as_plain_user(|| async {
        let library = Library::new().await;
        let open = library.folder("open", true).await;
        let gone = library.folder("gone", false).await;
        let unmounted = library.folder("unmounted", true).await;
        let shut = library.folder("shut", true).await;
        let read_only = library.folder("read-only", true).await;
        for (folder, artist) in [
            (&open, "Air"),
            (&gone, "Bonobo"),
            (&shut, "Caribou"),
            (&read_only, "Daedelus"),
            (&unmounted, "Efterklang"),
        ] {
            folder
                .album(
                    artist,
                    "First",
                    2000,
                    &[("One", &format!("{artist}/First/01 One.flac"))],
                )
                .await;
        }
        let films = library.disk.path().join("films").display().to_string();
        seed_root_folder(&library.api.storage, &films, MediaType::Movies).await;
        std::fs::remove_dir_all(unmounted.path.join("Efterklang")).expect("the disk goes away");
        shut.set_mode(SHUT);
        read_only.set_mode(READ_ONLY);
        let layout = library.layout().await;
        shut.set_mode(OPEN);
        read_only.set_mode(OPEN);
        let folders = [&gone, &unmounted, &shut, &read_only].map(|folder| folder.path.clone());
        library.api.storage.close().await;
        (layout, folders)
    });

    let [gone, unmounted, shut, read_only] = folders;
    assert_eq!(
        (
            json!(1),
            json!([]),
            json!({
                "albums": 4,
                "folders": [
                    {"path": gone, "reason": "missing"},
                    {"path": unmounted, "reason": "missing"},
                    {"path": shut, "reason": "no_access"},
                    {"path": read_only, "reason": "read_only"},
                ],
            }),
        ),
        (
            layout["albums"].clone(),
            layout["staying"].clone(),
            layout["left_out"].clone(),
        ),
        "only the open folder's album would change, the others are counted, not explained, and a \
         film folder that is gone is no matter of the music's",
    );
}

#[tokio::test]
async fn only_a_signed_in_operator_reads_the_layout() {
    let library = Library::new().await;

    let (status, _) = send(&library.api.router, "GET", LAYOUT, &[], None).await;

    assert_eq!(StatusCode::UNAUTHORIZED, status);
    library.api.storage.close().await;
}
