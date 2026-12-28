use cider_core::QualityTier;
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{LibrarySettingsUpdate, NewTrackFile, ScanRun};
use jiff::civil::date;
use jiff::tz::TimeZone;

use super::*;

pub const TIDY: LibrarySettingsUpdate = LibrarySettingsUpdate {
    tidy_music_folders: true,
    tag_music_files: false,
};
pub const NAMES: LibrarySettingsUpdate = LibrarySettingsUpdate {
    tidy_music_folders: false,
    tag_music_files: true,
};
pub const BOTH: LibrarySettingsUpdate = LibrarySettingsUpdate {
    tidy_music_folders: true,
    tag_music_files: true,
};
pub const OFF: LibrarySettingsUpdate = LibrarySettingsUpdate {
    tidy_music_folders: false,
    tag_music_files: false,
};

// A music folder on a real disk and the library that records it; every path is
// given and answered below that folder.
pub struct Shelf {
    pub shared: SharedParts,
    pub root: PathBuf,
    pub placement: Placement,
    pub told: Arc<RecordingLibrary>,
    pub live: ScanLive,
    metadata_profile: i64,
    _database: TempDir,
    _music: TempDir,
}

impl Shelf {
    pub async fn new(switches: LibrarySettingsUpdate) -> Self {
        let TestStorage {
            storage,
            dir: database,
        } = storage().await;
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let music = TempDir::new().expect("a music folder");
        let root = music.path().to_path_buf();
        let placement =
            Placement::on_seeded_profile(&storage, MediaType::Music, &utf8(&root)).await;
        let metadata_profile = storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default metadata profile")
            .id;
        let shelf = Self {
            shared: SharedParts::for_tests(storage, Arc::new(bus)),
            root,
            placement,
            told: Arc::default(),
            live: ScanLive::default(),
            metadata_profile,
            _database: database,
            _music: music,
        };
        shelf.switch(switches).await;
        shelf
    }

    pub async fn switch(&self, switches: LibrarySettingsUpdate) {
        self.shared
            .storage
            .library_settings()
            .put(&switches, 1)
            .await
            .expect("the switches are stored");
    }

    pub async fn artist(&self, name: &str, placement: Placement) -> i64 {
        self.shared
            .storage
            .artists()
            .create(&test_util::new_artist(
                name,
                placement,
                self.metadata_profile,
            ))
            .await
            .expect("an artist")
            .id
    }

    // An album of 2010 holding no track.
    pub async fn bare_album(&self, artist_id: i64, title: &str) -> i64 {
        let released_at = date(2010, 1, 1)
            .to_zoned(TimeZone::UTC)
            .expect("a day")
            .timestamp();
        self.shared
            .storage
            .albums()
            .create(&cider_storage::NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(released_at),
                monitored: true,
            })
            .await
            .expect("an album")
            .id
    }

    // The album's next track, whose file at `path` is on record whatever lies there; answers the
    // file's row.
    pub async fn record(&self, album_id: i64, number: u16, title: &str, path: &Path) -> i64 {
        let storage = &self.shared.storage;
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: title.to_owned(),
                duration_ms: None,
            })
            .await
            .expect("a track");
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: utf8(path),
                size_bytes: 1,
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(2),
                grab_id: None,
            })
            .await
            .expect("a recorded song")
            .id
    }

    // An album of 2010 whose one song, `Tune`, lies at `path`; answers the
    // song's file row.
    pub async fn album(&self, artist_id: i64, title: &str, path: &Path) -> i64 {
        fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        fs::write(path, title).expect("a song");
        let album = self.bare_album(artist_id, title).await;
        self.record(album, 1, "Tune", path).await
    }

    // `count` albums of one artist, each in an old folder of its own.
    pub async fn old_albums(&self, count: usize) -> i64 {
        let artist = self.artist("Caribou", self.placement).await;
        for number in 0..count {
            let path = self
                .root
                .join(format!("Caribou/old {number}/01 - Tune.flac"));
            self.album(artist, &format!("Swim {number}"), &path).await;
        }
        artist
    }

    pub fn pipeline(&self) -> CiderScanPipeline {
        CiderScanPipeline::new(
            &self.shared,
            self.told.clone(),
            scan_collaborators(None, None, None),
            ReviewDecisionLock::default(),
        )
    }

    // One that asks `plex` to refresh its music.
    pub fn pipeline_refreshing(&mut self, plex: &MockServer) -> CiderScanPipeline {
        let config = boot_config(plex);
        self.shared.plex = crate::adapters::build_plex(
            &config.plex,
            cider_common::settings_validation::EgressPolicy::new(true),
        )
        .expect("the Plex block builds")
        .map(Arc::new);
        let music = crate::music::build_collaborators(&self.shared, &config)
            .expect("the music bundle builds")
            .map(Arc::new);
        CiderScanPipeline::new(
            &self.shared,
            self.told.clone(),
            scan_collaborators(None, None, music),
            ReviewDecisionLock::default(),
        )
    }

    pub async fn finalize(&self) -> Result<RunEnd, ScanError> {
        self.pipeline().finalize(&self.live).await
    }

    pub async fn run(&self) -> ScanRun {
        self.shared.storage.scan_run().get().await.expect("the run")
    }

    // Where the recorded songs lie, each checked to be there.
    pub async fn songs(&self) -> Vec<String> {
        let mut songs: Vec<String> = self
            .shared
            .storage
            .track_files()
            .all_paths()
            .await
            .expect("the rows")
            .into_iter()
            .map(|(_, path)| {
                assert!(Path::new(&path).is_file(), "a row names its song: {path}");
                Path::new(&path)
                    .strip_prefix(&self.root)
                    .map_or_else(|_| path.clone(), utf8)
            })
            .collect();
        songs.sort();
        songs
    }
}
