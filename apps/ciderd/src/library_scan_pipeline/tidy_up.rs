use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use jiff::Timestamp;

use cider_api::MusicFolders;
use cider_core::{Album, MediaType};
use cider_import::ImportError;
use cider_import::music::tidy::{AlbumTurn, Run, Staying, Tidied};

use crate::library_publisher;
use crate::library_scan::{RunEnd, ScanError};
use crate::music;

use super::{CiderScanPipeline, sanitized};

// What the step did so far; the staying albums are named only once it is over, since an album still to come can free one.
#[derive(Default)]
struct Tally {
    tidied: usize,
    in_place: usize,
    left_out: usize,
    failed: usize,
    staying: Vec<(Album, Staying)>,
    artists: BTreeSet<i64>,
}

impl Tally {
    // Answers whether the album moved.
    fn count(&mut self, AlbumTurn { album, result }: AlbumTurn) -> bool {
        let moved = matches!(&result, Ok(turn) if matches!(turn.outcome, Tidied::Moved { .. }));
        match result.map(|turn| turn.outcome) {
            Ok(Tidied::Moved { .. }) => {
                self.tidied += 1;
                self.artists.insert(album.artist_id);
            }
            Ok(Tidied::InPlace) => self.in_place += 1,
            Ok(Tidied::LeftOut) => self.left_out += 1,
            Ok(Tidied::Stays(staying)) => self.staying.push((album, staying)),
            Err(err) => {
                self.failed += 1;
                tracing::warn!(
                    album_id = album.id,
                    album = %sanitized(&album.title),
                    error = %err,
                    "[scan] an album could not be tidied up; the scan goes on with the next one",
                );
            }
        }
        moved
    }

    fn log(&self, end: &Result<RunEnd, ScanError>, took: Duration) {
        let ended = match end {
            Ok(RunEnd::Finished) => "ended",
            Ok(RunEnd::Stopped) => "stopped, and the next start goes on with it",
            Err(_reason) => "failed, and the next scan goes on with it",
        };
        tracing::info!(
            tidied = self.tidied,
            in_place = self.in_place,
            staying = self.staying.len(),
            left_out = self.left_out,
            failed = self.failed,
            took_ms = took.as_millis(),
            "[scan] the tidy-up of the music folders {ended}",
        );
    }
}

impl CiderScanPipeline {
    // Every recorded song into the folder and under the name a new download gets, while the switch for it is on.
    pub(super) async fn tidy_music_folders(&self) -> Result<RunEnd, ScanError> {
        if !self
            .storage
            .library_settings()
            .get()
            .await?
            .tidy_music_folders
        {
            return Ok(RunEnd::Finished);
        }
        let started = Instant::now();
        tracing::info!("[scan] the tidy-up of the music folders starts");
        let mut tally = Tally::default();
        let done = self.tidy_albums(&mut tally).await;
        // Whatever ended the step, these albums moved.
        library_publisher::publish_changed(self.library.as_ref(), MediaType::Music, &tally.artists);
        let end = done.map(|()| {
            if self.stop.is_given() {
                RunEnd::Stopped
            } else {
                RunEnd::Finished
            }
        });
        if matches!(end, Ok(RunEnd::Finished)) {
            for (album, staying) in &tally.staying {
                music::log_staying(album, staying);
            }
        }
        tally.log(&end, started.elapsed());
        end
    }

    async fn tidy_albums(&self, tally: &mut Tally) -> Result<(), ScanError> {
        let folders = MusicFolders::judge(&self.storage, &self.folder_judge)
            .await
            .map_err(ended_by)?;
        for folder in &folders.left_out {
            tracing::warn!(
                folder = folder.path.as_str(),
                reason = ?folder.reason,
                "[scan] a music folder is left out of the tidy-up",
            );
        }
        let mut run = Run::open(
            &self.storage,
            &folders.library,
            &self.adoptions,
            self.stop.flag(),
        )
        .await
        .map_err(ended_by)?;
        while let Some(turn) = run.next_album(Timestamp::now()).await.map_err(ended_by)? {
            if tally.count(turn) {
                self.storage
                    .scan_run()
                    .add_tidied_album(Timestamp::now().as_second())
                    .await?;
            }
        }
        Ok(())
    }
}

fn ended_by(err: ImportError) -> ScanError {
    match err {
        ImportError::Storage(err) => ScanError::Storage(err),
        err => ScanError::TidyUp(err),
    }
}

#[cfg(test)]
mod test {
    use cider_import::ImportError;
    use cider_import::fs::FileOpError;
    use cider_storage::StorageError;

    use super::ended_by;

    #[test]
    fn a_run_the_step_ended_names_storage_or_the_folder_that_did_not_read() {
        assert_eq!(
            [
                "malformed stored data: a row".to_owned(),
                "the music folders could not be tidied up: file operation: permission denied: /music"
                    .to_owned(),
            ],
            [
                ImportError::Storage(StorageError::MalformedData("a row".to_owned())),
                ImportError::File(FileOpError::PermissionDenied {
                    path: "/music".to_owned(),
                }),
            ]
            .map(|err| ended_by(err).to_string()),
        );
    }
}
