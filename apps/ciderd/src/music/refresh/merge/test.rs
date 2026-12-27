use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use cider_core::{
    AlbumMetadata, GrabTargetKind, MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    ReleaseType,
};
use cider_events::NoopLibraryPublisher;
use cider_import::AdoptionLock;
use cider_mediaserver::{LibraryNotifier, RefreshError, RefreshOutcome};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    GrabTarget, NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, NewTrackFile,
    Storage,
};
use cider_test_support::FakeMusicMetadataProvider;
use cider_test_support::media_files;
use jiff::Timestamp;
use lofty::config::WriteOptions;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;
use wiremock::ResponseTemplate;

use super::{LibraryChange, LibraryChangeAction, merge_monitored};
use crate::acquire::test_support::{TorrentUnderWay, dialling_cache};
use crate::library_publisher::test::RecordingLibrary;

const ARTIST_MB: &str = "4f0a5ad8-7b1c-4c9e-9d1a-6b0f3c2e1a01";
const KEPT_RG: &str = "7af1d45b-0000-4000-8000-000000000001";
const REMOVED_RG: &str = "56822b79-0000-4000-8000-000000000002";
const RECORDINGS: [&str; 2] = [
    "0a1b2c3d-0000-4000-8000-000000000011",
    "0a1b2c3d-0000-4000-8000-000000000012",
];
const TITLES: [&str; 2] = ["Find Your Rhythm", "Sundown"];
const LENGTH_MS: u64 = 200_000;

fn mbid(id: &str) -> MbId {
    MbId::try_from(id).expect("valid mbid")
}

struct Library {
    root: TempDir,
    storage: Storage,
    artist: i64,
    open_pages: RecordingLibrary,
}

struct Listed {
    id: i64,
    tracks: Vec<i64>,
    title: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
struct AlbumFlag {
    id: i64,
    monitored: bool,
}

#[derive(Default)]
struct CountingServer(AtomicUsize);

#[async_trait]
impl LibraryNotifier for CountingServer {
    fn provider(&self) -> &'static str {
        "Plex"
    }

    async fn refresh(&self, media: MediaType) -> Result<RefreshOutcome, RefreshError> {
        assert_eq!(
            MediaType::Music,
            media,
            "only the music library is refreshed"
        );
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(RefreshOutcome::Refreshed)
    }
}

impl Library {
    async fn new(storage: Storage) -> Self {
        let root = TempDir::new().expect("music root");
        let folder = storage
            .root_folders()
            .create(&NewRootFolder {
                path: root.path().to_string_lossy().into_owned(),
                media_type: MediaType::Music,
                created_at: at(1),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Any".to_owned(),
                    media_type: MediaType::Music,
                    allowed: BTreeSet::from([QualityTier::Flac, QualityTier::Mp3_320]),
                    preferred_order: vec![QualityTier::Flac, QualityTier::Mp3_320],
                    upgrade_allowed: false,
                    cutoff: QualityTier::Flac,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")[0]
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mbid(ARTIST_MB)),
                name: "6th Borough Project".to_owned(),
                sort_name: "6th Borough Project".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id: metadata,
                quality_profile_id: profile.id,
                root_folder_id: folder.id,
                path: None,
                added_at: at(2),
            })
            .await
            .expect("artist")
            .id;
        Self {
            root,
            storage,
            artist,
            open_pages: RecordingLibrary::default(),
        }
    }

    async fn album(&self, rg: &str, title: &'static str, count: usize) -> Listed {
        let album = self
            .storage
            .albums()
            .create(&NewAlbum {
                artist_id: self.artist,
                mb_id: Some(mbid(rg)),
                title: title.to_owned(),
                release_type: ReleaseType::Single,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
        let mut tracks = Vec::new();
        for ((number, recording), name) in (1..).zip(&RECORDINGS[..count]).zip(TITLES) {
            tracks.push(
                self.storage
                    .tracks()
                    .create(&NewTrack {
                        album_id: album.id,
                        mb_id: Some(mbid(recording)),
                        disc_number: 1,
                        track_number: number,
                        title: name.to_owned(),
                        duration_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
                    })
                    .await
                    .expect("track")
                    .id,
            );
        }
        Listed {
            id: album.id,
            tracks,
            title,
        }
    }

    async fn holds(&self, album: &Listed, index: usize) {
        let number = u32::try_from(index + 1).expect("fits");
        let path = self
            .root
            .path()
            .join("6th Borough Project")
            .join(album.title)
            .join(format!("0{number} {}.flac", TITLES[index]));
        write_flac(&path, number, TITLES[index], RECORDINGS[index], album.title);
        self.storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: album.tracks[index],
                path: path.display().to_string(),
                size_bytes: std::fs::metadata(&path).map_or(0, |meta| meta.len()),
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(100),
                grab_id: None,
            })
            .await
            .expect("the file is recorded");
    }

    async fn albums(&self) -> Vec<AlbumFlag> {
        self.storage
            .albums()
            .by_artist(self.artist)
            .await
            .expect("albums")
            .into_iter()
            .map(|album| AlbumFlag {
                id: album.id,
                monitored: album.monitored,
            })
            .collect()
    }

    async fn merge(&self) -> usize {
        let server = Arc::new(CountingServer::default());
        let notifiers: Vec<Arc<dyn LibraryNotifier>> = vec![server.clone()];
        merge_monitored(
            &self.storage,
            &dialling_cache(),
            &AdoptionLock::default(),
            &notifiers,
            &self.open_pages,
        )
        .await;
        server.0.load(Ordering::SeqCst)
    }
}

fn write_flac(path: &Path, number: u32, title: &str, recording: &str, album: &str) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    let stream =
        media_files::flac(Duration::from_millis(LENGTH_MS), 16, 44_100).expect("a FLAC stream");
    std::fs::write(path, stream).expect("write the stream");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_track(number);
    tag.set_title(title.to_owned());
    tag.set_album(album.to_owned());
    tag.insert_text(ItemKey::AlbumArtist, "6th Borough Project".to_owned());
    tag.insert_text(ItemKey::MusicBrainzRecordingId, recording.to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

#[tokio::test]
async fn the_album_that_goes_takes_its_download_from_the_client() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    library.album(KEPT_RG, "Find Your Rhythm", 1).await;
    let removed = library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", 1)
        .await;
    let removed = GrabTarget {
        kind: GrabTargetKind::Album,
        id: removed.id,
    };
    let torrent =
        TorrentUnderWay::grabbed_for(&library.storage, removed, ResponseTemplate::new(200)).await;

    library.merge().await;

    torrent.is_removed_with_its_files().await;
}

#[tokio::test]
async fn the_removed_group_is_recorded_so_the_weekly_refresh_skips_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let kept = library.album(KEPT_RG, "Find Your Rhythm", 1).await;
    library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", 1)
        .await;
    let listed = |rg: &str, title: &str| AlbumMetadata {
        mb_id: mbid(rg),
        title: title.to_owned(),
        release_type: ReleaseType::Single,
        first_release: None,
        genres: Vec::new(),
    };
    let provider = FakeMusicMetadataProvider::new().with_release_groups(
        &mbid(ARTIST_MB),
        vec![
            listed(KEPT_RG, "Find Your Rhythm"),
            listed(REMOVED_RG, "Find Your Rhythm (Remixes)"),
        ],
    );

    library.merge().await;
    super::super::refresh_once(
        &library.storage,
        &provider,
        &NoopLibraryPublisher,
        at(6_000),
    )
    .await;

    assert_eq!(
        vec![AlbumFlag {
            id: kept.id,
            monitored: true,
        }],
        library.albums().await,
        "the merged release group stays out of the library when the artist's release \
             groups are read again",
    );
}

#[tokio::test]
async fn an_ep_inside_its_album_is_never_merged() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let album = library.album(KEPT_RG, "Find Your Rhythm", 2).await;
    let ep = library.album(REMOVED_RG, "Find Your Rhythm EP", 1).await;
    library.holds(&album, 0).await;
    library.holds(&ep, 0).await;

    let refreshes = library.merge().await;

    assert_eq!(
        (
            vec![
                AlbumFlag {
                    id: album.id,
                    monitored: true,
                },
                AlbumFlag {
                    id: ep.id,
                    monitored: true,
                },
            ],
            0,
            Vec::new(),
        ),
        (library.albums().await, refreshes, library.open_pages.told(),),
        "an EP whose recordings are a part of the album's is another work: both stay, \
             and a tick that merged nothing refreshes no library and tells no open page",
    );
}

#[tokio::test]
async fn a_merge_that_settled_a_file_refreshes_the_music_libraries_once() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let kept = library.album(KEPT_RG, "Find Your Rhythm", 2).await;
    let removed = library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", 2)
        .await;
    library.holds(&kept, 0).await;
    library.holds(&kept, 1).await;
    library.holds(&removed, 0).await;

    let refreshes = library.merge().await;

    assert_eq!(
        (
            vec![AlbumFlag {
                id: kept.id,
                monitored: true,
            }],
            1,
        ),
        (library.albums().await, refreshes),
        "the merge deletes the other album's copy and the tick asks the music library to \
             refresh once",
    );
}

#[tokio::test]
async fn a_moved_file_s_event_is_dated_when_the_file_moves() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let kept = library.album(KEPT_RG, "Find Your Rhythm", 2).await;
    let removed = library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", 2)
        .await;
    library.holds(&kept, 0).await;
    library.holds(&removed, 1).await;
    let before = Timestamp::now();

    library.merge().await;

    assert_eq!(
        vec![kept.id],
        library
            .storage
            .activity_events()
            .albums_last_moved_between(before, Timestamp::now())
            .await
            .expect("the moves read"),
        "Plex is asked about the album from its move on, however long the tick had run",
    );
}

#[tokio::test]
async fn a_merge_that_settled_no_file_refreshes_no_library() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let kept = library.album(KEPT_RG, "Find Your Rhythm", 2).await;
    library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", 2)
        .await;

    let refreshes = library.merge().await;

    assert_eq!(
        (
            vec![AlbumFlag {
                id: kept.id,
                monitored: true,
            }],
            0,
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                library.artist,
            )],
        ),
        (library.albums().await, refreshes, library.open_pages.told(),),
        "a merge of two albums holding no file removes one and touches no file, so no \
             library is refreshed, and the artist's open page is told",
    );
}
