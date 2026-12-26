// The merge of two albums that are one work, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{
    MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType, TrackHistoryKind,
};
use cider_import::music::{self, WorkMerge};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    ActivitySubject, LeftDownloads, NewAlbum, NewArtist, NewQualityProfile, NewRootFolder,
    NewTrack, NewTrackFile, NewTrackHistory, OneWorkPair, Storage,
};
use cider_test_support::activity_events::activity_events;
use cider_test_support::media_files;
use jiff::Timestamp;
use lofty::config::WriteOptions;
use lofty::file::TaggedFileExt as _;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;

const ARTIST_MB: &str = "4f0a5ad8-7b1c-4c9e-9d1a-6b0f3c2e1a01";
const KEPT_RG: &str = "7af1d45b-0000-4000-8000-000000000001";
const REMOVED_RG: &str = "56822b79-0000-4000-8000-000000000002";
const RECORDINGS: [&str; 4] = [
    "0a1b2c3d-0000-4000-8000-000000000011",
    "0a1b2c3d-0000-4000-8000-000000000012",
    "0a1b2c3d-0000-4000-8000-000000000013",
    "0a1b2c3d-0000-4000-8000-000000000014",
];
const TITLES: [&str; 4] = ["Find Your Rhythm", "Sundown", "Night Drive", "Outro"];
const LONG_MS: u64 = 200_000;
// As long as the three-frame MP3 fixture.
const SHORT_MS: u64 = 78;

fn mbid(id: &str) -> MbId {
    MbId::try_from(id).expect("valid mbid")
}

struct Library {
    root: TempDir,
    storage: Storage,
    artist: i64,
}

struct Listed {
    id: i64,
    tracks: Vec<i64>,
    folder: PathBuf,
    title: &'static str,
}

struct RecordedFile {
    id: i64,
    path: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
struct HistoryRow {
    kind: TrackHistoryKind,
    at: Timestamp,
}

#[derive(Debug, PartialEq, Eq)]
struct AlbumFlag {
    id: i64,
    monitored: bool,
}

#[derive(Clone, Copy)]
enum Audio {
    Flac(u64),
    Mp3,
}

impl Audio {
    const fn extension(self) -> &'static str {
        match self {
            Self::Flac(_) => "flac",
            Self::Mp3 => "mp3",
        }
    }

    const fn tier(self) -> QualityTier {
        match self {
            Self::Flac(_) => QualityTier::Flac,
            Self::Mp3 => QualityTier::Mp3_320,
        }
    }

    fn write(self, path: &Path, number: u32, index: usize, album: &str) {
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        let (bytes, tag_type) = match self {
            Self::Flac(length_ms) => (
                media_files::flac(Duration::from_millis(length_ms), 16, 44_100)
                    .expect("a FLAC stream"),
                TagType::VorbisComments,
            ),
            Self::Mp3 => (media_files::bare_mp3(), TagType::Id3v2),
        };
        std::fs::write(path, bytes).expect("write the stream");
        let mut tag = Tag::new(tag_type);
        tag.set_track(number);
        tag.set_title(TITLES[index].to_owned());
        tag.set_album(album.to_owned());
        tag.insert_text(ItemKey::AlbumArtist, "6th Borough Project".to_owned());
        tag.insert_text(
            ItemKey::MusicBrainzRecordingId,
            RECORDINGS[index].to_owned(),
        );
        tag.save_to_path(path, WriteOptions::default())
            .expect("save the tags");
    }
}

fn album_tag(path: &Path) -> Option<String> {
    let tagged = lofty::read_from_path(path).expect("the file reads");
    tagged
        .primary_tag()
        .and_then(|tag| tag.album().map(std::borrow::Cow::into_owned))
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
        }
    }

    async fn album(&self, rg: &str, title: &'static str, monitored: bool, count: usize) -> Listed {
        let album = self
            .storage
            .albums()
            .create(&NewAlbum {
                artist_id: self.artist,
                mb_id: Some(mbid(rg)),
                title: title.to_owned(),
                release_type: ReleaseType::Single,
                released_at: None,
                monitored,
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
                        duration_ms: Some(i64::try_from(LONG_MS).expect("fits")),
                    })
                    .await
                    .expect("track")
                    .id,
            );
        }
        Listed {
            id: album.id,
            tracks,
            folder: self.root.path().join("6th Borough Project").join(title),
            title,
        }
    }

    async fn holds(&self, album: &Listed, index: usize, audio: Audio) -> RecordedFile {
        let number = u32::try_from(index + 1).expect("fits");
        let path = album
            .folder
            .join(format!("0{number} {}.{}", TITLES[index], audio.extension()));
        audio.write(&path, number, index, album.title);
        let id = self
            .storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: album.tracks[index],
                path: path.display().to_string(),
                size_bytes: std::fs::metadata(&path).map_or(0, |meta| meta.len()),
                quality: Some(audio.tier()),
                parsed: None,
                imported_at: at(100),
                grab_id: None,
            })
            .await
            .expect("the file is recorded")
            .id;
        self.storage
            .track_history()
            .insert(&NewTrackHistory {
                track_id: album.tracks[index],
                kind: TrackHistoryKind::Imported,
                release_title: Some(path.display().to_string()),
                created_at: at(100),
            })
            .await
            .expect("the import is recorded");
        RecordedFile { id, path }
    }

    async fn merge(&self, lower: &Listed, higher: &Listed) -> WorkMerge {
        music::merge_one_work(
            &self.storage,
            OneWorkPair {
                lower: lower.id,
                higher: higher.id,
            },
            at(5_000),
        )
        .await
        .expect("the merge runs")
    }

    async fn history(&self, track_id: i64) -> Vec<HistoryRow> {
        self.storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("history")
            .into_iter()
            .map(|row| HistoryRow {
                kind: row.kind,
                at: row.created_at,
            })
            .collect()
    }

    async fn files(&self, track_id: i64) -> Vec<RecordedFile> {
        self.storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files")
            .into_iter()
            .map(|file| RecordedFile {
                id: file.id,
                path: PathBuf::from(file.path),
            })
            .collect()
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

    async fn events(&self, album_id: i64) -> Vec<String> {
        activity_events(&self.storage, ActivitySubject::Album(album_id))
            .await
            .into_iter()
            .filter(|event| event.kind == "copy_settled")
            .map(|event| event.reason)
            .collect()
    }
}

fn ids(files: &[RecordedFile]) -> Vec<i64> {
    files.iter().map(|file| file.id).collect()
}

#[tokio::test]
async fn a_merged_file_keeps_its_history_on_the_kept_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let kept = library.album(KEPT_RG, "Find Your Rhythm", true, 2).await;
    let removed = library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", true, 2)
        .await;
    library.holds(&kept, 0, Audio::Flac(LONG_MS)).await;
    let moved = library.holds(&removed, 1, Audio::Flac(LONG_MS)).await;

    let merge = library.merge(&kept, &removed).await;

    assert_eq!(
        (
            WorkMerge::Merged {
                kept: kept.id,
                removed: removed.id,
                moved: 1,
                deleted: 0,
                replaced: 0,
                downloads: LeftDownloads::default(),
            },
            vec![moved.id],
            vec![HistoryRow {
                kind: TrackHistoryKind::Imported,
                at: at(100),
            }],
            false,
        ),
        (
            merge,
            ids(&library.files(kept.tracks[1]).await),
            library.history(kept.tracks[1]).await,
            moved.path.exists(),
        ),
        "the file that moves onto the kept album's empty track takes its import history \
         with it, at its own time",
    );
}

#[tokio::test]
async fn two_albums_listing_the_same_recordings_become_one() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let kept = library.album(KEPT_RG, "Find Your Rhythm", false, 4).await;
    let removed = library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", true, 4)
        .await;
    library.holds(&kept, 0, Audio::Flac(LONG_MS)).await;
    let worse = library.holds(&kept, 1, Audio::Mp3).await;
    library.holds(&kept, 3, Audio::Flac(LONG_MS)).await;
    let better = library.holds(&removed, 1, Audio::Flac(SHORT_MS)).await;
    let moving = library.holds(&removed, 2, Audio::Flac(LONG_MS)).await;

    let merge = library.merge(&kept, &removed).await;

    let replaced = library.files(kept.tracks[1]).await;
    let moved = library.files(kept.tracks[2]).await;
    let in_kept_folder = |files: &[RecordedFile]| {
        files
            .iter()
            .map(|file| {
                (
                    file.path.parent() == Some(kept.folder.as_path()),
                    album_tag(&file.path),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (
            WorkMerge::Merged {
                kept: kept.id,
                removed: removed.id,
                moved: 1,
                deleted: 0,
                replaced: 1,
                downloads: LeftDownloads::default(),
            },
            vec![AlbumFlag {
                id: kept.id,
                monitored: true,
            }],
            vec![(true, Some("Find Your Rhythm".to_owned()))],
            vec![(true, Some("Find Your Rhythm".to_owned()))],
            vec![moving.id],
            (false, false, false, false),
            ["moved", "replaced", "moved"].map(str::to_owned).to_vec(),
            Some(kept.id),
            vec![mbid(REMOVED_RG)],
        ),
        (
            merge,
            library.albums().await,
            in_kept_folder(&replaced),
            in_kept_folder(&moved),
            ids(&moved),
            (
                worse.path.exists(),
                better.path.exists(),
                moving.path.exists(),
                removed.folder.exists()
            ),
            library.events(kept.id).await,
            library
                .storage
                .albums()
                .holding(&mbid(REMOVED_RG))
                .await
                .expect("holding")
                .map(|album| album.id),
            library
                .storage
                .albums()
                .deleted_release_groups(library.artist)
                .await
                .expect("deleted groups"),
        ),
        "the album holding more files stays, monitored as the other was; the other's \
         better copy replaces its MP3 and its file of an empty track moves onto it, both \
         into its folder under its tags, and the other album, its folder and the MP3 go, \
         its release group recorded as held by the album kept",
    );
}

#[tokio::test]
async fn a_merge_meeting_a_file_of_another_length_is_not_made() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let kept = library.album(KEPT_RG, "Find Your Rhythm", true, 2).await;
    let other = library
        .album(REMOVED_RG, "Find Your Rhythm (Remixes)", false, 2)
        .await;
    let held = library.holds(&kept, 0, Audio::Flac(LONG_MS)).await;
    let longer = library
        .holds(&other, 0, Audio::Flac(LONG_MS + 30_000))
        .await;

    let merge = library.merge(&kept, &other).await;

    assert_eq!(
        (
            WorkMerge::Distinct {
                kept: kept.id,
                removed: other.id,
                path: longer.path.display().to_string(),
            },
            vec![
                AlbumFlag {
                    id: kept.id,
                    monitored: true,
                },
                AlbumFlag {
                    id: other.id,
                    monitored: false,
                },
            ],
            (vec![held.id], vec![longer.id]),
            (true, true),
        ),
        (
            merge,
            library.albums().await,
            (
                ids(&library.files(kept.tracks[0]).await),
                ids(&library.files(other.tracks[0]).await),
            ),
            (held.path.exists(), longer.path.exists()),
        ),
        "a file 30 s longer than its counterpart's is other content, so both albums and \
         both files stay as they were",
    );
}

#[tokio::test]
async fn a_merge_where_both_albums_hold_files_keeps_the_best_copy_of_each_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = Library::new(storage).await;
    let lossy = library
        .album(
            REMOVED_RG,
            "Never Come Back (Four Tet and Morgan Geist Remixes)",
            true,
            2,
        )
        .await;
    let lossless = library
        .album(KEPT_RG, "Never Come Back (Four Tet remix)", false, 2)
        .await;
    let flac = [
        library.holds(&lossless, 0, Audio::Flac(SHORT_MS)).await,
        library.holds(&lossless, 1, Audio::Flac(SHORT_MS)).await,
    ];
    let mp3 = [
        library.holds(&lossy, 0, Audio::Mp3).await,
        library.holds(&lossy, 1, Audio::Mp3).await,
    ];

    let merge = library.merge(&lossy, &lossless).await;

    assert_eq!(
        (
            WorkMerge::Merged {
                kept: lossless.id,
                removed: lossy.id,
                moved: 0,
                deleted: 2,
                replaced: 0,
                downloads: LeftDownloads::default(),
            },
            vec![AlbumFlag {
                id: lossless.id,
                monitored: true,
            }],
            (vec![flac[0].id], vec![flac[1].id]),
            (false, false, false),
            ["removed_copy", "removed_copy"].map(str::to_owned).to_vec(),
        ),
        (
            merge,
            library.albums().await,
            (
                ids(&library.files(lossless.tracks[0]).await),
                ids(&library.files(lossless.tracks[1]).await),
            ),
            (
                mp3[0].path.exists(),
                mp3[1].path.exists(),
                lossy.folder.exists()
            ),
            library.events(lossless.id).await,
        ),
        "of two albums holding two files each, the FLAC album stays, monitored as the \
         MP3 album was, and the MP3 copies go with their folder",
    );
}
