//! An album's Refresh & scan: its folders read again and, each while the switch
//! for it is on, the album tidied up and cider's names written into its songs.

use std::sync::Arc;

use cider_api::MusicFolders;
use cider_api::folder::FolderJudge;
use cider_api::music_routes::port::AlbumRefresh;
use cider_core::MediaType;
use cider_import::music::tagging::{Run, Step};
use cider_import::music::tidy::{self, Tidied};
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, LibraryNotifier};
use cider_storage::Storage;
use jiff::Timestamp;
use tracing::Instrument as _;

use crate::stopping::StopSignal;

use super::staying;

const REFRESH_SITE: &str = "album_refresh";

/// What the refresh of one album takes.
pub struct Refresh {
    pub storage: Storage,
    pub adoptions: AdoptionLock,
    pub folder_judge: FolderJudge,
    pub notifiers: Vec<Arc<dyn LibraryNotifier>>,
    pub stop: StopSignal,
}

impl Refresh {
    /// Reconcile the album's files with its folders and tidy it up, on one turn
    /// of the adoption lock. The answer waits for no more: on a task of its own
    /// the album's songs then get cider's names, and the media servers are asked
    /// once when a song got another name or other tags.
    ///
    /// # Errors
    /// [`ImportError`] as the rescan and the tidy-up answer it.
    pub async fn run(self, album_id: i64) -> Result<AlbumRefresh, ImportError> {
        let turn = self.adoptions.turn().await;
        let folders = self.folders_to_tidy().await?;
        // Before the rescan, which would take an old name a stopped run left for a copy of its song.
        let left = match &folders {
            Some(folders) => tidy::finish(&self.storage, &folders.library, album_id).await?,
            None => 0,
        };
        let rescan = cider_import::rescan_album(&self.storage, album_id, Timestamp::now()).await?;
        let tidied = match &folders {
            Some(folders) => self.tidy(album_id, folders).await?,
            None => Renamed::default(),
        };
        drop(turn);
        let renamed = 0 < left || tidied.any;
        tokio::spawn(self.after_the_answer(album_id, renamed).in_current_span());
        Ok(AlbumRefresh {
            rescan,
            tidied: tidied.songs,
        })
    }

    async fn after_the_answer(self, album_id: i64, renamed: bool) {
        let mut changed = renamed;
        let named = self.name_songs(album_id, &mut changed).await;
        if !self.stop.is_given() {
            if let Err(err) = named {
                tracing::warn!(
                    album_id,
                    error = %err,
                    "a refreshed album's songs did not all get cider's names; the next refresh or scan goes on",
                );
            }
            if changed {
                cider_mediaserver::refresh_all(
                    &self.notifiers,
                    MediaType::Music,
                    DEFAULT_REFRESH_TIMEOUT,
                    REFRESH_SITE,
                )
                .await;
            }
        }
    }

    // Sets `changed` with the first song written, so that a later failure leaves it told.
    async fn name_songs(&self, album_id: i64, changed: &mut bool) -> Result<(), ImportError> {
        if self.storage.library_settings().get().await?.tag_music_files {
            let folders = MusicFolders::judge(&self.storage, &self.folder_judge).await?;
            let mut run = Run::of_album(
                album_id,
                &self.storage,
                &folders.writable,
                &self.adoptions,
                self.stop.flag(),
            )
            .await?;
            while let Step::Turn(turn) = run.next_step().await? {
                *changed |= turn
                    .songs
                    .iter()
                    .any(|song| song.outcome.written().is_some());
            }
        }
        Ok(())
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
            MusicFolders::judge(&self.storage, &self.folder_judge)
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
        let tidied = tidy::album(&self.storage, &folders.library, &album, Timestamp::now()).await?;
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
mod test;
