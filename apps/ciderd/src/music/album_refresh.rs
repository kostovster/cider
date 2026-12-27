//! An album's Refresh & scan: its folders read again and, while the switch for
//! it is on, the album tidied up.

use std::sync::Arc;

use cider_api::MusicFolders;
use cider_api::folder::FolderJudge;
use cider_api::music_routes::port::AlbumRefresh;
use cider_core::MediaType;
use cider_import::music::tidy::{self, Tidied};
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, LibraryNotifier};
use cider_storage::Storage;
use jiff::Timestamp;
use tracing::Instrument as _;

use super::staying;

const REFRESH_SITE: &str = "album_refresh";

/// What the refresh of one album takes.
pub struct Refresh<'library> {
    pub storage: &'library Storage,
    pub adoptions: &'library AdoptionLock,
    pub folder_judge: &'library FolderJudge,
    pub notifiers: &'library [Arc<dyn LibraryNotifier>],
}

impl Refresh<'_> {
    /// Reconcile the album's files with its folders and tidy it up, on one turn
    /// of the adoption lock. When a name of it changed the media servers are
    /// asked to refresh, on a task of its own that starts once the turn is given
    /// back.
    ///
    /// # Errors
    /// [`ImportError`] as the rescan and the tidy-up answer it.
    pub async fn run(self, album_id: i64) -> Result<AlbumRefresh, ImportError> {
        let turn = self.adoptions.turn().await;
        let folders = self.folders_to_tidy().await?;
        // Before the rescan, which would take an old name a stopped run left for a copy of its song.
        let left = match &folders {
            Some(folders) => tidy::finish(self.storage, &folders.library, album_id).await?,
            None => 0,
        };
        let rescan = cider_import::rescan_album(self.storage, album_id, Timestamp::now()).await?;
        let tidied = match &folders {
            Some(folders) => self.tidy(album_id, folders).await?,
            None => Renamed::default(),
        };
        drop(turn);
        if 0 < left || tidied.any {
            let notifiers = self.notifiers.to_vec();
            tokio::spawn(
                async move {
                    cider_mediaserver::refresh_all(
                        &notifiers,
                        MediaType::Music,
                        DEFAULT_REFRESH_TIMEOUT,
                        REFRESH_SITE,
                    )
                    .await;
                }
                .in_current_span(),
            );
        }
        Ok(AlbumRefresh {
            rescan,
            tidied: tidied.songs,
        })
    }

    // `None` while the switch is off.
    async fn folders_to_tidy(&self) -> Result<Option<MusicFolders>, ImportError> {
        if self
            .storage
            .library_settings()
            .get()
            .await?
            .tidy_music_folders
        {
            MusicFolders::judge(self.storage, self.folder_judge)
                .await
                .map(Some)
        } else {
            Ok(None)
        }
    }

    // The caller holds the turn.
    async fn tidy(&self, album_id: i64, folders: &MusicFolders) -> Result<Renamed, ImportError> {
        let album = self
            .storage
            .albums()
            .by_id(album_id)
            .await?
            .ok_or(ImportError::AlbumNotFound { id: album_id })?;
        let tidied = tidy::album(self.storage, &folders.library, &album, Timestamp::now()).await?;
        let left = 0 < tidied.leftovers;
        Ok(match tidied.outcome {
            Tidied::Moved { songs, .. } => Renamed { any: true, songs },
            Tidied::Stays(staying) => {
                staying::log(&album, &staying);
                Renamed {
                    any: left,
                    songs: 0,
                }
            }
            Tidied::InPlace | Tidied::LeftOut => Renamed {
                any: left,
                songs: 0,
            },
        })
    }
}

#[derive(Default)]
struct Renamed {
    // Whether a name on the disk changed or went, an old one a stopped run had left included.
    any: bool,
    songs: usize,
}

#[cfg(test)]
mod test {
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
    use tempfile::TempDir;
    use tokio::sync::mpsc::{self, UnboundedReceiver};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use crate::adapters;
    use crate::config::PlexBlock;

    use super::Refresh;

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
                _database: dir,
            };
            library.switch(tidy).await;
            library
        }

        async fn switch(&self, tidy_music_folders: bool) {
            let update = LibrarySettingsUpdate {
                tidy_music_folders,
                tag_music_files: false,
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
            Refresh {
                storage: &self.storage,
                adoptions: &self.adoptions,
                folder_judge: &self.folder_judge,
                notifiers,
            }
            .run(album_id)
            .await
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
            fs::remove_dir_all(self.music.path().join("Air/old First"))
                .expect("one folder is left");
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
        library.switch(true).await;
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
}
