use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use cider_core::{Album, MbId, MediaType, QualityTier, ReleaseType, VARIOUS_ARTISTS_MBID};
use cider_storage::test_util::{self, Placement, TestStorage, at};
use cider_storage::{LeftBy, NewAlbum, NewArtist, NewTrack, NewTrackFile, Storage};
use jiff::civil::date;
use jiff::tz::TimeZone;
use tempfile::TempDir;

use super::super::{LibraryFolders, Run, StayReason, Staying, Tidied, TidiedAlbum};
use crate::AdoptionLock;

// A music folder on a real disk and the library that records it; every path is
// given and answered below that folder.
pub struct Shelf {
    pub storage: Storage,
    pub root: PathBuf,
    placement: Placement,
    metadata_profile: i64,
    _database: TempDir,
    _music: TempDir,
}

impl Shelf {
    pub async fn new() -> Self {
        let TestStorage {
            storage,
            dir: database,
        } = test_util::storage().await;
        let music = TempDir::new().expect("a music folder");
        let root = music.path().to_path_buf();
        let placement =
            Placement::on_seeded_profile(&storage, MediaType::Music, &root.display().to_string())
                .await;
        let metadata_profile = storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default metadata profile")
            .id;
        Self {
            storage,
            root,
            placement,
            metadata_profile,
            _database: database,
            _music: music,
        }
    }

    pub fn path(&self, below: &str) -> PathBuf {
        self.root.join(below)
    }

    pub async fn artist(&self, name: &str) -> i64 {
        self.add_artist(test_util::new_artist(
            name,
            self.placement,
            self.metadata_profile,
        ))
        .await
    }

    pub async fn various_artists(&self) -> i64 {
        self.add_artist(NewArtist {
            mb_id: Some(MbId::try_from(VARIOUS_ARTISTS_MBID).expect("an id")),
            ..test_util::new_artist("Various Artists", self.placement, self.metadata_profile)
        })
        .await
    }

    async fn add_artist(&self, artist: NewArtist) -> i64 {
        self.storage
            .artists()
            .create(&artist)
            .await
            .expect("an artist")
            .id
    }

    pub async fn album(&self, artist_id: i64, title: &str, year: i16) -> Album {
        self.release(artist_id, title, year, ReleaseType::Album, None)
            .await
    }

    pub async fn release(
        &self,
        artist_id: i64,
        title: &str,
        year: i16,
        release_type: ReleaseType,
        mb_id: Option<&str>,
    ) -> Album {
        let released_at = date(year, 1, 1)
            .to_zoned(TimeZone::UTC)
            .expect("a day")
            .timestamp();
        self.storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: mb_id.map(|id| MbId::try_from(id).expect("an id")),
                title: title.to_owned(),
                release_type,
                released_at: Some(released_at),
                monitored: true,
            })
            .await
            .expect("an album")
    }

    pub async fn track(&self, album: &Album, disc_number: u16, number: u16, title: &str) -> i64 {
        self.storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number,
                track_number: number,
                title: title.to_owned(),
                duration_ms: None,
            })
            .await
            .expect("a track")
            .id
    }

    pub async fn credit(&self, album: &Album, track_id: i64, artists: &str) {
        let filled = self
            .storage
            .tracks()
            .fill_artist_credits(album.id, &HashMap::from([(track_id, artists.to_owned())]))
            .await
            .expect("a stored credit");
        assert_eq!(1, filled, "the track had no credit");
    }

    pub async fn record(&self, track_id: i64, below: &str) {
        let path = self.path(below);
        self.storage
            .track_files()
            .insert(&NewTrackFile {
                track_id,
                path: path.display().to_string(),
                size_bytes: std::fs::metadata(&path).map_or(0, |meta| meta.len()),
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(2),
                grab_id: None,
            })
            .await
            .expect("a recorded file");
    }

    // A song on disk 1, its bytes naming the place it was first written to.
    pub async fn song(&self, album: &Album, number: u16, title: &str, below: &str) -> i64 {
        self.file(below, format!("song {below}").as_bytes());
        let track = self.track(album, 1, number, title).await;
        self.record(track, below).await;
        track
    }

    pub fn file(&self, below: &str, bytes: &[u8]) {
        let path = self.path(below);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        std::fs::write(path, bytes).expect("a file");
    }

    // Whether a file can take the name `below`: nothing holds it, and no file
    // stands where one of its folders would.
    pub fn free(&self, below: &str) -> bool {
        let path = self.path(below);
        path.symlink_metadata().is_err()
            && path
                .ancestors()
                .skip(1)
                .find(|folder| folder.symlink_metadata().is_ok())
                .is_some_and(Path::is_dir)
    }

    // Puts another music folder on record, inside the shelf's own.
    pub async fn library_folder(&self, below: &str) -> PathBuf {
        let path = self.path(below);
        let recorded = path.display().to_string();
        test_util::seed_root_folder(&self.storage, &recorded, MediaType::Music).await;
        path
    }

    pub async fn folders(&self) -> LibraryFolders {
        LibraryFolders::judge(&self.storage, std::slice::from_ref(&self.root))
            .await
            .expect("the library folders")
    }

    pub async fn tidy(&self, album: &Album) -> TidiedAlbum {
        super::super::album(&self.storage, &self.folders().await, album, at(9_000))
            .await
            .expect("the album is tidied")
    }

    pub async fn run(&self) -> Vec<(i64, TidiedAlbum)> {
        let (folders, adoptions) = (self.folders().await, AdoptionLock::default());
        let stopping = AtomicBool::new(false);
        let mut run = Run::open(&self.storage, &folders, &adoptions, &stopping)
            .await
            .expect("the albums read");
        let mut ended = Vec::new();
        while let Some(turn) = run.next_album(at(9_000)).await.expect("the album reads") {
            ended.push((turn.album.id, turn.result.expect("the album is tidied")));
        }
        ended
    }

    // The bytes of each recorded song by its row, where the row says it lies.
    pub async fn audio(&self) -> BTreeMap<i64, Option<Vec<u8>>> {
        self.storage
            .track_files()
            .all_paths()
            .await
            .expect("the rows")
            .into_iter()
            .map(|(id, path)| (id, std::fs::read(path).ok()))
            .collect()
    }

    pub async fn rows(&self) -> BTreeMap<i64, String> {
        self.storage
            .track_files()
            .all_paths()
            .await
            .expect("the rows")
            .into_iter()
            .map(|(id, path)| (id, self.below(Path::new(&path))))
            .collect()
    }

    pub async fn state(&self) -> State {
        State {
            files: self
                .files()
                .into_iter()
                .map(|(name, bytes)| (name, String::from_utf8_lossy(&bytes).into_owned()))
                .collect(),
            folders: self.subfolders(),
            rows: self.rows().await,
        }
    }

    pub async fn recorded(&self, album: &Album) -> Vec<String> {
        self.storage
            .track_files()
            .by_album(album.id)
            .await
            .expect("the files")
            .iter()
            .map(|file| self.below(Path::new(&file.path)))
            .collect()
    }

    // The old and the new name of each `moved` and `removed_copy` event.
    pub async fn left_names(&self, album: &Album) -> Vec<(LeftBy, String, String)> {
        sqlx::query_as::<_, (bool, String, String)>(
            "SELECT reason = 'moved', detail ->> '$.from',
                    coalesce(detail ->> '$.to', detail ->> '$.kept')
               FROM activity_event
              WHERE subject_kind = 'album' AND subject_id = ?1
                AND reason IN ('moved', 'removed_copy')
              ORDER BY id",
        )
        .bind(album.id)
        .fetch_all(self.storage.pool().read())
        .await
        .expect("the events")
        .iter()
        .map(|(moved, old, new)| {
            (
                if *moved { LeftBy::Move } else { LeftBy::Copy },
                self.below(Path::new(old)),
                self.below(Path::new(new)),
            )
        })
        .collect()
    }

    pub fn below(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .expect("a path below the music folder")
            .display()
            .to_string()
    }

    // Every file with its bytes; a symbolic link reads as where it leads.
    pub fn files(&self) -> BTreeMap<String, Vec<u8>> {
        self.walk()
            .into_iter()
            .filter(|path| !path.is_dir() || path.is_symlink())
            .map(|path| {
                let bytes = std::fs::read_link(&path).map_or_else(
                    |_| std::fs::read(&path).expect("a file reads"),
                    |to| to.display().to_string().into_bytes(),
                );
                (self.below(&path), bytes)
            })
            .collect()
    }

    pub fn names(&self) -> BTreeSet<String> {
        self.files().into_keys().collect()
    }

    pub fn subfolders(&self) -> BTreeSet<String> {
        self.walk()
            .iter()
            .filter(|path| path.is_dir() && !path.is_symlink())
            .map(|path| self.below(path))
            .collect()
    }

    fn walk(&self) -> Vec<PathBuf> {
        let (mut found, mut folders) = (Vec::new(), vec![self.root.clone()]);
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).expect("a folder reads") {
                let entry = entry.expect("an entry");
                if entry.file_type().expect("a type").is_dir() {
                    folders.push(entry.path());
                }
                found.push(entry.path());
            }
        }
        found
    }

    pub fn stays(&self, folder: &str, reason: StayReason) -> TidiedAlbum {
        TidiedAlbum {
            leftovers: 0,
            outcome: Tidied::Stays(Staying {
                folder: self.path(folder),
                reason,
            }),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct State {
    // Their bytes as text, to be read in a failure.
    pub files: BTreeMap<String, String>,
    pub folders: BTreeSet<String>,
    pub rows: BTreeMap<i64, String>,
}

pub fn moved(songs: usize, files: usize) -> TidiedAlbum {
    TidiedAlbum {
        leftovers: 0,
        outcome: Tidied::Moved { songs, files },
    }
}

pub const IN_PLACE: TidiedAlbum = TidiedAlbum {
    leftovers: 0,
    outcome: Tidied::InPlace,
};

pub fn named(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}
