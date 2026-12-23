//! The passes each start runs once over the library, which a shutdown waits for.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use cider_events::LibraryPublisher;
use cider_import::settle::fingerprint::Program;
use jiff::Timestamp;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::music::MusicCollaborators;
use crate::tv::TvCollaborators;

/// The boot passes of this start, each on a task of its own.
#[must_use = "a shutdown that does not finish the passes may cut one between a record and its rename"]
pub struct BootPasses {
    stopping: Arc<AtomicBool>,
    running: Vec<BootPass>,
}

impl BootPasses {
    /// Start the passes of each library that is configured. The re-judge of
    /// recorded album files reads audio through `program`, when given. It and
    /// the recording of unrecorded ones tell `library` about each artist whose
    /// album gained or lost a file; the other passes tell it nothing.
    pub fn start(
        tv: Option<&Arc<TvCollaborators>>,
        music: Option<&Arc<MusicCollaborators>>,
        program: Option<&Program>,
        library: &Arc<dyn LibraryPublisher>,
    ) -> Self {
        let stopping = Arc::new(AtomicBool::new(false));
        let mut running = Vec::new();
        if let Some(tv) = tv {
            running.push(BootPass::spawn(
                "episode re-file",
                refile_episodes(Arc::clone(tv)),
            ));
        }
        if let Some(music) = music {
            let (splitting, split_ended) = oneshot::channel();
            running.push(BootPass::spawn(
                "album folder split",
                split_album_folders(Arc::clone(music), splitting),
            ));
            running.push(BootPass::spawn(
                "re-judge of recorded and recording of unrecorded album files",
                judge_album_files(
                    split_ended,
                    Arc::clone(music),
                    Arc::clone(library),
                    program.cloned(),
                    Arc::clone(&stopping),
                ),
            ));
        }
        Self { stopping, running }
    }

    /// Tell the passes that cider stops. The re-judge of recorded files then
    /// ends before its next set of files; the others run to their end.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    /// Wait for each pass to end, in the order they were started, until
    /// `deadline`; one still running then is left behind.
    pub async fn finish(self, deadline: Instant) {
        for pass in self.running {
            pass.finish(deadline).await;
        }
    }
}

struct BootPass {
    label: &'static str,
    task: JoinHandle<()>,
}

impl BootPass {
    fn spawn<F>(label: &'static str, pass: F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        Self {
            label,
            task: tokio::spawn(pass),
        }
    }

    async fn finish(self, deadline: Instant) {
        let Self { label, task } = self;
        if !task.is_finished() {
            tracing::info!(pass = label, "waiting for a boot pass to finish");
        }
        match tokio::time::timeout_at(deadline.into(), task).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(pass = label, error = %err, "a boot pass task failed"),
            Err(_elapsed) => {
                tracing::warn!(
                    pass = label,
                    "a boot pass was still running at the shutdown deadline"
                );
            }
        }
    }
}

async fn refile_episodes(tv: Arc<TvCollaborators>) {
    cider_import::tv::refile::run(
        tv.storage(),
        tv.notifiers(),
        tv.adoptions(),
        Timestamp::now(),
    )
    .await;
}

// `_splitting` drops however the split ends, a panic included, and so starts
// `judge_album_files`.
async fn split_album_folders(music: Arc<MusicCollaborators>, _splitting: oneshot::Sender<()>) {
    cider_import::music::folder_split::run(
        music.storage(),
        music.notifiers(),
        &music.adoptions(),
        Timestamp::now(),
    )
    .await;
}

// The split first, so a file is judged in the folder it ends in; the recorded
// files next, so a file lying unrecorded may take a track they emptied.
async fn judge_album_files(
    split_ended: oneshot::Receiver<()>,
    music: Arc<MusicCollaborators>,
    library: Arc<dyn LibraryPublisher>,
    program: Option<Program>,
    stopping: Arc<AtomicBool>,
) {
    split_ended.await.ok();
    music
        .rejudge_recorded_files(
            library.as_ref(),
            program.as_ref(),
            &stopping,
            Timestamp::now(),
        )
        .await;
    music
        .record_unrecorded_files(library.as_ref(), Timestamp::now())
        .await;
}

#[cfg(test)]
mod test;
