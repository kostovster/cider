use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cider_api::folder::FolderJudge;
use cider_api::music_routes::port::AlbumRefresh;
use cider_common::config::SecretString;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{MediaType, QualityTier, ReleaseType};
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::LibraryNotifier;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    LeftBy, LeftName, LibrarySettingsUpdate, NewAlbum, NewTrack, NewTrackFile, Relocation,
    SettledUnit, Storage,
};
use cider_test_support::media_files::{self, AudioTags};
use futures_util::FutureExt as _;
use lofty::file::TaggedFileExt as _;
use lofty::tag::Accessor;
use tempfile::TempDir;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::adapters;
use crate::config::PlexBlock;
use crate::stopping::StopSignal;

use super::Refresh;

const OLD_RIP: &str = "an old rip";
const GUARD: Duration = Duration::from_secs(30);
// Far past the guard, as a server that hangs.
const SILENCE: Duration = Duration::from_mins(10);
const REFRESH: &str = "/library/sections/7/refresh";

// Two albums of one artist, `First` and `Second`, each with its one song in
// an old folder of its own.
struct Library {
    storage: Storage,
    music: TempDir,
    first: i64,
    second: i64,
    adoptions: AdoptionLock,
    folder_judge: FolderJudge,
    stop: StopSignal,
    _database: TempDir,
}

impl Library {
    async fn new(tidy: bool) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let music = TempDir::new().expect("a music folder");
        let root = music.path().display().to_string();
        let placement = Placement::on_seeded_profile(&storage, MediaType::Music, &root).await;
        let profile = storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default metadata profile")
            .id;
        let artist = storage
            .artists()
            .create(&test_util::new_artist("Air", placement, profile))
            .await
            .expect("an artist")
            .id;
        let first = album(&storage, music.path(), artist, "First").await;
        let second = album(&storage, music.path(), artist, "Second").await;
        let library = Self {
            storage,
            music,
            first,
            second,
            adoptions: AdoptionLock::default(),
            folder_judge: FolderJudge::default(),
            stop: StopSignal::default(),
            _database: dir,
        };
        library.switch(tidy, false).await;
        library
    }

    async fn switch(&self, tidy_music_folders: bool, tag_music_files: bool) {
        let update = LibrarySettingsUpdate {
            tidy_music_folders,
            tag_music_files,
        };
        self.storage
            .library_settings()
            .put(&update, 1)
            .await
            .expect("the switch is stored");
    }

    async fn refresh(
        &self,
        album_id: i64,
        notifiers: &[Arc<dyn LibraryNotifier>],
    ) -> Result<AlbumRefresh, ImportError> {
        self.refreshing(notifiers).run(album_id).await
    }

    fn refreshing(&self, notifiers: &[Arc<dyn LibraryNotifier>]) -> Refresh {
        Refresh {
            storage: self.storage.clone(),
            adoptions: self.adoptions.clone(),
            folder_judge: self.folder_judge.clone(),
            notifiers: notifiers.to_vec(),
            stop: self.stop.clone(),
        }
    }

    // The first album's song with tags of its own, which name another album.
    fn old_rip(&self) {
        media_files::write_tagged_flac(
            &self.music.path().join("Air/old First/01 - Tune.flac"),
            Some(Duration::from_secs(200)),
            &AudioTags {
                album: Some(OLD_RIP),
                title: Some("Tune"),
                track: Some(1),
                ..AudioTags::default()
            },
        );
    }

    // The album the first album's song, at `path`, says it is of.
    fn album_said(&self, path: &str) -> String {
        lofty::read_from_path(self.music.path().join(path))
            .expect("a song")
            .primary_tag()
            .and_then(Accessor::album)
            .expect("an album")
            .into_owned()
    }

    // The first album's song under its new name on the disk and on record, the old name still there; answers both.
    async fn cut_off_after_the_record(&self, tags: bool) -> (PathBuf, PathBuf) {
        let file = self
            .storage
            .track_files()
            .by_album(self.first)
            .await
            .expect("the rows")
            .remove(0);
        let old = self.music.path().join("Air/First/Air - Tune.flac");
        let new = self.music.path().join("Air/First/01 - Tune.flac");
        fs::create_dir_all(old.parent().expect("a folder")).expect("mkdir");
        if tags {
            media_files::write_tagged_flac(
                &old,
                Some(Duration::from_secs(200)),
                &AudioTags {
                    artist: Some("Air"),
                    album: Some("First"),
                    title: Some("Tune"),
                    track: Some(1),
                    ..AudioTags::default()
                },
            );
        } else {
            fs::write(&old, "no tags").expect("a song");
        }
        fs::hard_link(&old, &new).expect("the new name");
        fs::remove_dir_all(self.music.path().join("Air/old First")).expect("one folder is left");
        let relocations = [Relocation {
            path: new.display().to_string(),
            size_bytes: fs::metadata(&new).expect("a size").len(),
            file,
        }];
        let unit = SettledUnit {
            album_id: self.first,
            landed: &[],
            replacements: &[],
            relocations: &relocations,
            reassignments: &[],
            removals: &[],
            settled: &[],
            monitors_album: false,
            at: at(3),
        };
        let left = [LeftName {
            name: old.clone(),
            stands: new.clone(),
            by: LeftBy::Move,
        }];
        let recorded = self
            .storage
            .track_files()
            .record_relocated(&unit, &left)
            .await
            .expect("the move is recorded");
        assert!(recorded, "the row was as it was read");
        (old, new)
    }

    // Where each album's song lies on record, checked to be there.
    async fn songs(&self) -> Vec<String> {
        let mut songs: Vec<String> = self
            .storage
            .track_files()
            .all_paths()
            .await
            .expect("the rows")
            .into_iter()
            .map(|(_, path)| {
                let path = Path::new(&path);
                assert!(path.is_file(), "a row names its song: {}", path.display());
                path.strip_prefix(self.music.path())
                    .expect("a song below the music folder")
                    .display()
                    .to_string()
            })
            .collect();
        songs.sort();
        songs
    }
}

async fn album(storage: &Storage, music: &Path, artist_id: i64, title: &str) -> i64 {
    let song = music.join(format!("Air/old {title}/01 - Tune.flac"));
    fs::create_dir_all(song.parent().expect("a folder")).expect("mkdir");
    fs::write(&song, title).expect("a song");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("an album")
        .id;
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Tune".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("a track")
        .id;
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: track,
            path: song.display().to_string(),
            size_bytes: 1,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(2),
            grab_id: None,
        })
        .await
        .expect("a recorded song");
    album
}

// It never answers, so a refresh that waited for it would not end, and it
// tells whether the turn was free as it was asked.
async fn silent_server(
    lock: &AdoptionLock,
) -> (
    MockServer,
    [Arc<dyn LibraryNotifier>; 1],
    UnboundedReceiver<bool>,
) {
    // Not a pooled one, which a client of an earlier server could ask again after its timeout.
    let server = MockServer::builder().start().await;
    let (asked, turn_was_free) = mpsc::unbounded_channel();
    let lock = lock.clone();
    Mock::given(method("GET"))
        .and(path(REFRESH))
        .respond_with(move |_request: &Request| {
            let free = lock.turn().now_or_never().is_some();
            asked.send(free).expect("the test listens");
            ResponseTemplate::new(200).set_delay(SILENCE)
        })
        .mount(&server)
        .await;
    let plex: Arc<dyn LibraryNotifier> = adapters::build_plex(
        &PlexBlock {
            url: Some(server.uri()),
            token: Some(SecretString::new("plex-token".to_owned())),
            music_section: Some("7".to_owned()),
            ..PlexBlock::default()
        },
        EgressPolicy::new(true),
    )
    .expect("the Plex block builds")
    .map(Arc::new)
    .expect("a Plex client");
    (server, [plex], turn_was_free)
}

#[tokio::test]
async fn a_refresh_tidies_up_its_own_album_and_only_while_the_switch_is_on() {
    let library = Library::new(false).await;

    let off = library.refresh(library.first, &[]).await;
    let untouched = library.songs().await;
    library.switch(true, false).await;
    let on = library.refresh(library.first, &[]).await;

    assert_eq!(
        (
            0,
            vec![
                "Air/old First/01 - Tune.flac",
                "Air/old Second/01 - Tune.flac"
            ],
            1,
            vec!["Air/First/01 - Tune.flac", "Air/old Second/01 - Tune.flac"],
        ),
        (
            off.expect("the refresh runs").tidied,
            untouched.iter().map(String::as_str).collect(),
            on.expect("the refresh runs").tidied,
            library.songs().await.iter().map(String::as_str).collect(),
        ),
    );
}

#[tokio::test]
async fn an_unknown_album_is_not_found_while_the_switch_is_on() {
    let library = Library::new(true).await;

    let missing = library.refresh(9_999, &[]).await;

    assert!(
        matches!(missing, Err(ImportError::AlbumNotFound { id: 9_999 })),
        "{missing:?}",
    );
}

#[tokio::test]
async fn the_media_servers_are_asked_after_the_turn_and_only_when_a_song_moved() {
    let library = Library::new(true).await;
    let (_server, servers, mut turn_was_free) = silent_server(&library.adoptions).await;
    let mut told = Vec::new();
    for (album, moves) in [
        (library.first, true),
        (library.first, false),
        (library.second, true),
    ] {
        let refreshed = tokio::time::timeout(GUARD, library.refresh(album, &servers))
            .await
            .expect("no refresh waits for the server")
            .expect("the refresh runs");
        assert_eq!(usize::from(moves), refreshed.tidied);
        if moves {
            told.push(
                tokio::time::timeout(GUARD, turn_was_free.recv())
                    .await
                    .expect("the server is asked"),
            );
        }
    }

    assert_eq!(
        (vec![Some(true), Some(true)], true),
        (told, turn_was_free.is_empty()),
        "each album that moved asks once, on a free turn, and one in place asks nothing",
    );
}

#[tokio::test]
async fn the_songs_get_their_names_after_the_answer_and_the_media_servers_are_asked_once() {
    for tidies in [false, true] {
        let library = Library::new(false).await;
        library.switch(tidies, true).await;
        library.old_rip();
        let song = if tidies {
            "Air/First/01 - Tune.flac"
        } else {
            "Air/old First/01 - Tune.flac"
        };
        let (_server, servers, mut turn_was_free) = silent_server(&library.adoptions).await;

        let refreshed = library
            .refresh(library.first, &servers)
            .await
            .expect("the refresh runs");
        // The task it started has not run yet, since this one did not wait since.
        let at_the_answer = library.album_said(song);
        let asked = tokio::time::timeout(GUARD, turn_was_free.recv())
            .await
            .expect("the server is asked");
        let then = library.album_said(song);
        library
            .refreshing(&servers)
            .after_the_answer(library.first, false)
            .await;

        assert_eq!(
            (
                usize::from(tidies),
                OLD_RIP.to_owned(),
                Some(true),
                "First".to_owned(),
                true,
            ),
            (
                refreshed.tidied,
                at_the_answer,
                asked,
                then,
                turn_was_free.is_empty(),
            ),
            "one that finds the names written asks nobody; tidied up too: {tidies}",
        );
    }
}

#[tokio::test]
async fn an_album_deleted_a_switch_turned_off_or_a_stop_after_the_answer_ends_it_quietly() {
    for (what, renamed) in [("deleted", false), ("off", false), ("stopped", true)] {
        let library = Library::new(false).await;
        library.switch(false, true).await;
        library.old_rip();
        let (_server, servers, turn_was_free) = silent_server(&library.adoptions).await;
        let refreshing = library.refreshing(&servers);

        match what {
            "deleted" => {
                let _no_downloads = library
                    .storage
                    .albums()
                    .delete_by_operator(library.first)
                    .await
                    .expect("the album goes");
            }
            "off" => library.switch(false, false).await,
            _ => library.stop.give(),
        }
        refreshing.after_the_answer(library.first, renamed).await;

        assert_eq!(
            (OLD_RIP.to_owned(), true),
            (
                library.album_said("Air/old First/01 - Tune.flac"),
                turn_was_free.is_empty(),
            ),
            "{what}: no song is written and no server asked",
        );
    }
}

// With tags the rescan would know the old name as a copy of the song.
#[tokio::test]
async fn an_old_name_a_stopped_refresh_left_goes_as_one_and_the_media_servers_are_asked() {
    for tags in [false, true] {
        let library = Library::new(true).await;
        let (old, new) = library.cut_off_after_the_record(tags).await;
        let (_server, servers, mut turn_was_free) = silent_server(&library.adoptions).await;

        let refreshed = library
            .refresh(library.first, &servers)
            .await
            .expect("the refresh runs");
        let asked = tokio::time::timeout(GUARD, turn_was_free.recv())
            .await
            .expect("the server is asked");

        assert_eq!(
            (0, 0, false, true, Some(true), true),
            (
                refreshed.rescan.removed,
                refreshed.tidied,
                old.exists(),
                new.is_file(),
                asked,
                turn_was_free.is_empty(),
            ),
            "with tags: {tags}",
        );
    }
}
