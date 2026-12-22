use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use cider_core::{GrabStatus, GrabTargetKind};
use cider_storage::{GrabTarget, Storage};
use cider_test_support::{FakeDownloadClient, media_files};
use jiff::Timestamp;
use proptest::prelude::*;
use tempfile::TempDir;

use crate::acquire::shared_download::{self, HANDLE, World};
use crate::music::MusicCollaborators;
use crate::music::import::ZeroProgressTracker;
use crate::music::test::{collaborators, insert_album_grab, seed_populated_album};

use super::{another_wanted_album, cover_track_with};

const FIRST_TRACK: usize = 0;
const SECOND_TRACK: usize = 1;
const WHOLE_ALBUM: usize = 2;
const TITLES: usize = 4;

const FILES: [(&str, u32, &str); 3] = [
    ("01 - Pigs on the Wing 1.flac", 1, "Pigs on the Wing 1"),
    ("02 - Dogs.flac", 2, "Dogs"),
    ("03 - Echoes.flac", 1, "Echoes"),
];

// A folder with both songs of one album, grabbed whole or for one of them, and
// the one song of another album.
struct SharedFolder {
    storage: Storage,
    collaborators: Arc<MusicCollaborators>,
    client: FakeDownloadClient,
    carry: ZeroProgressTracker,
    albums: [i64; 2],
    tracks: Vec<i64>,
    _dirs: (TempDir, TempDir, TempDir),
}

impl SharedFolder {
    async fn staged() -> Self {
        let (storage, album, _tracks, provider, (library, database)) = seed_populated_album().await;
        let other = another_wanted_album(&storage, album).await;
        let mut tracks = Vec::new();
        for of in [album, other] {
            let listed = storage.tracks().by_album(of).await.expect("tracks");
            tracks.extend(listed.iter().map(|track| track.id));
        }
        let downloads = TempDir::new().expect("download dir");
        for (file, number, title) in FILES {
            write_song(&downloads.path().join(file), number, title);
        }
        let client = FakeDownloadClient::new();
        client.add_completed(
            HANDLE,
            "Pink Floyd - Two albums",
            downloads.path().to_owned(),
        );
        Self {
            collaborators: collaborators(&storage, provider),
            storage,
            client,
            carry: ZeroProgressTracker::default(),
            albums: [album, other],
            tracks,
            _dirs: (library, database, downloads),
        }
    }

    fn tracks_of(&self, title: usize) -> &[i64] {
        match title {
            FIRST_TRACK => &self.tracks[..1],
            SECOND_TRACK => &self.tracks[1..2],
            WHOLE_ALBUM => &self.tracks[..2],
            _ => &self.tracks[2..],
        }
    }
}

fn write_song(path: &Path, number: u32, title: &str) {
    use lofty::config::WriteOptions;
    use lofty::prelude::{Accessor as _, TagExt as _};
    use lofty::tag::{Tag, TagType};
    let stream = media_files::flac(Duration::from_secs(200), 16, 44_100).expect("a stream");
    std::fs::write(path, stream).expect("write the stream");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_track(number);
    tag.set_title(title.to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

#[async_trait]
impl World for SharedFolder {
    const TITLES: usize = TITLES;
    const REFUSAL_REMOVES: bool = true;

    fn storage(&self) -> &Storage {
        &self.storage
    }

    fn client(&self) -> &FakeDownloadClient {
        &self.client
    }

    async fn grab(&self, title: usize) -> i64 {
        let album = self.albums[usize::from(WHOLE_ALBUM < title)];
        insert_album_grab(&self.storage, album, HANDLE, GrabStatus::Grabbed).await;
        if title < WHOLE_ALBUM {
            cover_track_with(&self.storage, HANDLE, self.tracks[title], FILES[title].0).await;
        }
        self.storage
            .grab_history()
            .newest_id()
            .await
            .expect("its id")
    }

    async fn import_tick(&mut self) {
        super::super::import_completed_with_client(
            &self.collaborators,
            &self.client,
            &mut self.carry,
        )
        .await
        .expect("import tick");
    }

    // The first song's grab ends with its track, any other with its album: an
    // album left without tracks waits for them, and its grab with it.
    async fn delete(&self, title: usize) {
        if title == FIRST_TRACK {
            self.storage
                .tracks()
                .delete(self.tracks[title], Timestamp::now())
                .await
                .expect("the track's delete");
        } else {
            self.storage
                .albums()
                .delete(self.albums[usize::from(WHOLE_ALBUM < title)])
                .await
                .expect("the album's delete");
        }
    }

    async fn holds_its_file(&self, title: usize) -> bool {
        let tracks = self.tracks_of(title);
        let held = self
            .storage
            .track_files()
            .track_ids_with_files(tracks)
            .await
            .expect("its files");
        tracks.iter().all(|track| held.contains(track))
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn a_folder_serves_every_album_and_song_grabbed_from_it(
        titles in shared_download::grabbed(TITLES),
        steps in shared_download::steps(),
    ) {
        shared_download::on_a_runtime(async {
            let mut folder = SharedFolder::staged().await;

            let came_to = shared_download::play(&mut folder, &titles, &steps).await;

            // A deleted track or album takes its files' rows along, whichever
            // grab brought them.
            let deleted = |title: usize| {
                came_to.iter().any(|ended| {
                    ended.title_deleted
                        && (ended.title == title
                            || (ended.title <= WHOLE_ALBUM && title <= WHOLE_ALBUM))
                })
            };
            for ended in &came_to {
                assert!(
                    ended.by_a_step
                        || deleted(ended.title)
                        || (ended.grab.status == GrabStatus::Imported && ended.holds_its_file),
                    "a grab nothing else ended has its songs: {ended:?} of {came_to:?}",
                );
            }
        });
    }
}

#[tokio::test]
async fn a_folder_kept_for_another_loops_grab_leaves_its_client_once_that_grab_ends() {
    for title in [FIRST_TRACK, WHOLE_ALBUM] {
        for is_deleted in [false, true] {
            let mut folder = SharedFolder::staged().await;
            let movie = GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 900,
            };

            let on_client =
                shared_download::held_up_by_another_loop(&mut folder, title, (movie, is_deleted))
                    .await;

            assert_eq!(
                [true, false],
                on_client,
                "title {title}, the other deleted: {is_deleted}",
            );
        }
    }
}
