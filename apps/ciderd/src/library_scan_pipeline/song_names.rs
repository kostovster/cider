use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use jiff::Timestamp;

use cider_api::{LeftOutReason, MusicFolders, NamingView, ScanLive};
use cider_core::MediaType;
use cider_import::ImportError;
use cider_import::music::tagging::{Ended, Outcome, Run, Song, Step, Turn};

use crate::library_publisher;
use crate::library_scan::{RunEnd, ScanError};

use super::CiderScanPipeline;

const NO_PLAIN_FILE: &str = "it is no plain file";

pub struct Naming {
    pub end: Result<RunEnd, ScanError>,
    /// Whether a song was written, also by a step that then failed.
    pub wrote: bool,
}

#[derive(Default)]
struct Tally {
    due: usize,
    left_out: usize,
    written: usize,
    bytes: u64,
    already_right: usize,
    naming_another: usize,
    failed: usize,
    // How many songs of a format cannot take the names, and why.
    unwritable: BTreeMap<String, usize>,
    artists: BTreeSet<i64>,
}

impl Tally {
    fn count_written(&mut self, Turn { album, songs }: &Turn) -> u32 {
        let mut written = 0_u32;
        for song in songs {
            if let Some(bytes) = song.outcome.written() {
                written = written.strict_add(1);
                self.written += 1;
                self.bytes = self.bytes.saturating_add(bytes);
                self.artists.insert(album.artist_id);
            }
            match &song.outcome {
                Outcome::Written { .. } => {}
                Outcome::AlreadyRight => self.already_right += 1,
                Outcome::NamesAnother { .. } => self.naming_another += 1,
                Outcome::Unwritable(reason) => self.refuse(song, &reason.to_string()),
                Outcome::NoPlainFile => self.refuse(song, NO_PLAIN_FILE),
                Outcome::Failed(_) => self.failed += 1,
            }
        }
        written
    }

    fn refuse(&mut self, song: &Song, reason: &str) {
        let format = Path::new(&song.path)
            .extension()
            .map(|extension| extension.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        *self
            .unwritable
            .entry(format!("{format}: {reason}"))
            .or_default() += 1;
    }

    fn log(&self, end: &Result<RunEnd, ScanError>, took: Duration) {
        let ended = match end {
            Ok(RunEnd::Finished) => "ended",
            Ok(RunEnd::Stopped) => "stopped, and the next start goes on with it",
            Err(_reason) => "failed, and the next scan goes on with it",
        };
        let unwritable: Vec<String> = self
            .unwritable
            .iter()
            .map(|(reason, songs)| format!("{songs} {reason}"))
            .collect();
        tracing::info!(
            due = self.due,
            written = self.written,
            already_right = self.already_right,
            unwritable = unwritable.join("; "),
            naming_another = self.naming_another,
            failed = self.failed,
            left_out = self.left_out,
            bytes = self.bytes,
            took_ms = took.as_millis(),
            "[scan] the writing of names into songs {ended}",
        );
    }
}

impl CiderScanPipeline {
    // cider's names into every song not looked at since they changed, while the switch for it is on.
    pub(super) async fn name_songs(&self, live: &ScanLive) -> Naming {
        match self.storage.library_settings().get().await {
            Ok(settings) if settings.tag_music_files => self.name_all(live).await,
            Ok(_off) => Naming {
                end: Ok(RunEnd::Finished),
                wrote: false,
            },
            Err(err) => Naming {
                end: Err(ScanError::Storage(err)),
                wrote: false,
            },
        }
    }

    async fn name_all(&self, live: &ScanLive) -> Naming {
        let started = Instant::now();
        tracing::info!("[scan] the writing of names into songs starts");
        let mut tally = Tally::default();
        let named = self.name_due_songs(live, &mut tally).await;
        live.set_naming(None);
        let end = match named {
            Ok(Ended::DiskFull) => Err(self.disk_full().await),
            Ok(Ended::Finished | Ended::SwitchedOff | Ended::Stopped) => {
                // A stop that comes as the run opens ends it as one with nothing due.
                Ok(if self.stop.is_given() {
                    RunEnd::Stopped
                } else {
                    RunEnd::Finished
                })
            }
            Err(err) => Err(err),
        };
        // Whatever ended the step, these songs have another size.
        library_publisher::publish_changed(self.library.as_ref(), MediaType::Music, &tally.artists);
        tally.log(&end, started.elapsed());
        Naming {
            end,
            wrote: 0 < tally.written,
        }
    }

    async fn name_due_songs(&self, live: &ScanLive, tally: &mut Tally) -> Result<Ended, ScanError> {
        let folders = MusicFolders::judge(&self.storage, &self.folder_judge)
            .await
            .map_err(ended_by)?;
        for folder in folders
            .left_out
            .iter()
            .filter(|folder| !matches!(folder.reason, LeftOutReason::CaseBlind))
        {
            tracing::warn!(
                folder = folder.path.as_str(),
                reason = ?folder.reason,
                "[scan] the songs of a music folder are left without cider's names",
            );
        }
        let mut run = Run::open(
            &self.storage,
            &folders.writable,
            &self.adoptions,
            self.stop.flag(),
        )
        .await
        .map_err(ended_by)?;
        tally.due = run.total();
        tally.left_out = run.left_out();
        loop {
            live.set_naming(Some(NamingView {
                done: run.done(),
                total: run.total(),
            }));
            match run.next_step().await.map_err(ended_by)? {
                Step::Turn(turn) => {
                    let written = tally.count_written(&turn);
                    if 0 < written {
                        self.storage
                            .scan_run()
                            .add_named_songs(written, Timestamp::now().as_second())
                            .await?;
                    }
                }
                Step::Ended(ended) => break Ok(ended),
            }
        }
    }

    async fn disk_full(&self) -> ScanError {
        match self.storage.scan_run().get().await {
            Ok(run) => ScanError::MusicDiskFull {
                named: run.named_songs,
            },
            Err(err) => ScanError::Storage(err),
        }
    }
}

fn ended_by(err: ImportError) -> ScanError {
    match err {
        ImportError::Storage(err) => ScanError::Storage(err),
        err => ScanError::NameSongs(err),
    }
}

#[cfg(test)]
mod test {
    use cider_import::ImportError;
    use cider_import::fs::FileOpError;
    use cider_storage::StorageError;

    use crate::library_scan::ScanError;

    use super::ended_by;

    #[test]
    fn a_run_the_step_ended_names_storage_or_the_folder_that_did_not_read() {
        assert_eq!(
            [
                "malformed stored data: a row".to_owned(),
                "the names could not be written into the songs: file operation: permission denied: /music"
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

    #[test]
    fn a_full_disk_is_told_with_how_many_songs_the_scan_named() {
        let told = |songs: &str| {
            format!(
                "the disk with your music is full: this scan wrote names into {songs}, and the next scan goes on"
            )
        };
        assert_eq!(
            [
                (0, "0 songs"),
                (1, "1 song"),
                (999, "999 songs"),
                (1_204, "1,204 songs"),
                (1_234_567, "1,234,567 songs"),
            ]
            .map(|(_, songs)| told(songs)),
            [0, 1, 999, 1_204, 1_234_567]
                .map(|named| ScanError::MusicDiskFull { named }.to_string()),
        );
    }
}
