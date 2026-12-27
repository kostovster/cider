use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::sync::atomic::AtomicBool;
use std::task::Poll;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{MediaType, QualityTier, ReleaseType};
use cider_import::music::tidy::{LibraryFolders, Run};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewAlbum, NewTrack, Storage};
use cider_test_support::media_files::{self, AudioTags};
use futures_util::poll;
use tempfile::TempDir;

use super::{AdoptionLock, Arc, DeleteFileOutcome, DeleteFileParams, EventHub};
use crate::music_routes::test_fake::FakeArtistLibrary;

const LENGTH_MS: u32 = 200_000;
// What a delete's query echoes for every song.
const SIZE: u64 = 5;

struct Song {
    file: i64,
    path: PathBuf,
}

// An album of 1970 on the shelf, and the lock its holders take turns on.
struct Shelf {
    storage: Storage,
    music: TempDir,
    album: i64,
    songs: Vec<Song>,
    adoptions: AdoptionLock,
    _db: TempDir,
}

impl Shelf {
    // Its songs, numbered from 1, each by its title and where it lies.
    async fn holding(songs: &[(&str, &str)]) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let music = TempDir::new().expect("a music folder");
        let placement = Placement::on_seeded_profile(
            &storage,
            MediaType::Music,
            &music.path().display().to_string(),
        )
        .await;
        let profile = storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default profile")
            .id;
        let artist = storage
            .artists()
            .create(&test_util::new_artist("Pink Floyd", placement, profile))
            .await
            .expect("an artist")
            .id;
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist,
                mb_id: None,
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("an album")
            .id;
        let mut shelf = Self {
            storage,
            music,
            album,
            songs: Vec::new(),
            adoptions: AdoptionLock::default(),
            _db: dir,
        };
        for (number, (title, below)) in (1..).zip(songs) {
            shelf.add(number, title, below).await;
        }
        shelf
    }

    async fn add(&mut self, number: u16, title: &str, below: &str) {
        let track = self
            .storage
            .tracks()
            .create(&NewTrack {
                album_id: self.album,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: title.to_owned(),
                duration_ms: Some(LENGTH_MS.into()),
            })
            .await
            .expect("a track")
            .id;
        let path = self.at(below);
        media_files::write_tagged_flac(
            &path,
            Some(Duration::from_millis(LENGTH_MS.into())),
            &AudioTags {
                track: Some(number.into()),
                title: Some(title),
                ..AudioTags::default()
            },
        );
        let file = self
            .storage
            .track_files()
            .insert(&test_util::track_file(
                track,
                path.display().to_string(),
                SIZE,
                Some(QualityTier::Flac),
                None,
                at(1_000),
            ))
            .await
            .expect("a row")
            .id;
        self.songs.push(Song { file, path });
    }

    fn at(&self, below: &str) -> PathBuf {
        self.music.path().join(below)
    }

    fn taking_the_file_of(&self, song: usize) -> AppQuery<DeleteFileParams> {
        DeleteFileParams::echoing(true, false, &self.songs[song].path.to_string_lossy())
    }

    async fn delete(
        &self,
        song: usize,
        params: AppQuery<DeleteFileParams>,
    ) -> Result<Json<DeleteFileOutcome>, CiderError> {
        super::delete_album_file(
            State(Some(Arc::new(FakeArtistLibrary::default()))),
            State(self.storage.clone()),
            State(EventHub::new()),
            State(self.adoptions.clone()),
            Path((self.album, self.songs[song].file)),
            params,
        )
        .await
    }

    async fn tidy(&self) {
        let folders = LibraryFolders::judge(&self.storage, &[self.music.path().to_path_buf()])
            .await
            .expect("the folders are judged");
        let stopping = AtomicBool::new(false);
        let mut run = Run::open(&self.storage, &folders, &self.adoptions, &stopping)
            .await
            .expect("the run opens");
        while let Some(turn) = run.next_album(at(2_000)).await.expect("the album reads") {
            turn.result.expect("the album is tidied");
        }
    }

    async fn rows(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .storage
            .track_files()
            .all_paths()
            .await
            .expect("the rows read")
            .into_iter()
            .map(|(_id, path)| path.into())
            .collect();
        paths.sort();
        paths
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.music.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).expect("the folder reads") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found.sort();
        found
    }
}

async fn appears(path: PathBuf) {
    std::future::poll_fn(|cx| {
        if path.exists() {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
}

// What `future` answered within `steps` of its steps, each begun once the one
// before let it go on.
async fn within<F>(mut future: Pin<&mut F>, steps: usize) -> Option<F::Output>
where
    F: Future,
{
    let mut left = steps;
    std::future::poll_fn(|cx| {
        if left == 0 {
            Poll::Ready(None)
        } else {
            left -= 1;
            future.as_mut().poll(cx).map(Some)
        }
    })
    .await
}

#[tokio::test]
async fn a_song_deleted_from_disk_while_its_album_is_tidied_keeps_its_row_and_its_file() {
    let shelf = Shelf::holding(&[
        ("Dogs", "Pink Floyd/animals rip/01 - Dogs.flac"),
        ("Pigs", "Pink Floyd/animals rip/02 - Pigs.flac"),
    ])
    .await;
    let mut tidying = pin!(shelf.tidy());
    tokio::select! {
        biased;
        () = appears(shelf.at("Pink Floyd/Animals (1970)/01 - Dogs.flac")) => {}
        () = &mut tidying => panic!("the tidy-up ended before it gave a new name"),
    }

    let (answer, ()) = tokio::join!(shelf.delete(0, shelf.taking_the_file_of(0)), tidying);

    let tidied = vec![
        shelf.at("Pink Floyd/Animals (1970)/01 - Dogs.flac"),
        shelf.at("Pink Floyd/Animals (1970)/02 - Pigs.flac"),
    ];
    assert_eq!(
        (Err(StatusCode::NOT_FOUND), tidied.clone(), tidied),
        (
            answer.map(|outcome| outcome.0).map_err(|err| err.status()),
            shelf.rows().await,
            shelf.files(),
        ),
        "the song no longer lies where the page listed it, so nothing of it is deleted",
    );
}

// The two songs trade names, so the path the delete was asked for is the other
// song's a moment later.
#[tokio::test]
async fn a_song_deleted_from_disk_never_takes_the_song_that_got_its_name() {
    let mut lost = Vec::new();
    for steps in 0.. {
        let shelf = Shelf::holding(&[
            ("Loop", "Pink Floyd/Animals (1970)/02 - Loop.flac"),
            ("Loop", "Pink Floyd/Animals (1970)/01 - Loop.flac"),
        ])
        .await;
        let mut deleting = pin!(shelf.delete(0, shelf.taking_the_file_of(0)));

        let ended = within(deleting.as_mut(), steps).await;
        // Once its own file went the delete can take no other.
        let unlinked = !shelf.songs[0].path.exists();
        if !unlinked {
            shelf.tidy().await;
        }
        if ended.is_none() {
            let _answer = deleting.await;
        }

        let gone: Vec<PathBuf> = shelf
            .rows()
            .await
            .into_iter()
            .filter(|path| !path.exists())
            .collect();
        if !gone.is_empty() {
            lost.push((steps, gone));
        }
        if unlinked {
            break;
        }
    }

    assert_eq!(
        Vec::<(usize, Vec<PathBuf>)>::new(),
        lost,
        "every row still names its file, whenever the tidy-up met the delete",
    );
}

#[tokio::test]
async fn a_delete_from_disk_whose_request_is_dropped_while_it_waits_for_the_turn_still_ends() {
    let mut left = Vec::new();
    for gets_another in [false, true] {
        let shelf = Shelf::holding(&[("Dogs", "Pink Floyd/Animals (1970)/01 - Dogs.flac")]).await;
        let params = if gets_another {
            DeleteFileParams::getting_another(&shelf.songs[0].path.to_string_lossy(), SIZE)
        } else {
            shelf.taking_the_file_of(0)
        };
        let turn = shelf.adoptions.turn().await;
        {
            let mut deleting = pin!(shelf.delete(0, params));
            assert!(
                poll!(deleting.as_mut()).is_pending(),
                "the delete waits for the turn",
            );
            // The delete's own task asks for the turn now.
            tokio::task::yield_now().await;
        }
        let kept_meanwhile = shelf.files().len();

        drop(turn);
        // The lock is fair: this turn comes once the delete gave its own back.
        let _turn = shelf.adoptions.turn().await;
        left.push((kept_meanwhile, shelf.files(), shelf.rows().await));
    }

    assert_eq!(
        vec![(1, Vec::<PathBuf>::new(), Vec::<PathBuf>::new()); 2],
        left,
        "nothing goes before the turn, and then the file and its row both do",
    );
}

#[tokio::test]
async fn a_delete_that_keeps_the_file_waits_for_no_turn() {
    let shelf = Shelf::holding(&[("Dogs", "Pink Floyd/Animals (1970)/01 - Dogs.flac")]).await;
    let _turn = shelf.adoptions.turn().await;
    let listed = &shelf.songs[0].path;

    let answer = tokio::time::timeout(
        Duration::from_secs(10),
        shelf.delete(
            0,
            DeleteFileParams::echoing(false, false, &listed.to_string_lossy()),
        ),
    )
    .await;

    assert_eq!(
        (Ok(true), vec![listed.clone()], Vec::<PathBuf>::new()),
        (
            answer.map(|deleted| deleted.is_ok()),
            shelf.files(),
            shelf.rows().await
        ),
        "the row goes while another pass holds the turn, and the file stays",
    );
}
