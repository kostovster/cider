//! The passes each start runs once over the library, which a shutdown waits for.

use std::sync::Arc;

use cider_events::LibraryPublisher;
use cider_import::settle::fingerprint::Program;
use jiff::Timestamp;
use tokio::sync::oneshot;

use crate::music::MusicCollaborators;
use crate::stopping::{AwaitedTasks, StopSignal};
use crate::tv::TvCollaborators;

/// Start the passes of each library that is configured, each on a task of
/// `awaited`. Once cider stops the re-judge of recorded album files ends before
/// its next set of files; the others run to their end. The re-judge reads audio
/// through `program`, when given. It and the recording of unrecorded files tell
/// `library` about each artist whose album gained or lost a file; the other
/// passes tell it nothing.
pub fn start(
    awaited: &mut AwaitedTasks,
    tv: Option<&Arc<TvCollaborators>>,
    music: Option<&Arc<MusicCollaborators>>,
    program: Option<&Program>,
    library: &Arc<dyn LibraryPublisher>,
) {
    if let Some(tv) = tv {
        awaited.spawn("episode re-file", refile_episodes(Arc::clone(tv)));
    }
    if let Some(music) = music {
        let (splitting, split_ended) = oneshot::channel();
        awaited.spawn(
            "album folder split",
            split_album_folders(Arc::clone(music), splitting),
        );
        awaited.spawn(
            "re-judge of recorded and recording of unrecorded album files",
            judge_album_files(
                split_ended,
                Arc::clone(music),
                Arc::clone(library),
                program.cloned(),
                awaited.stop_signal(),
            ),
        );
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
    stop: StopSignal,
) {
    split_ended.await.ok();
    music
        .rejudge_recorded_files(
            library.as_ref(),
            program.as_ref(),
            stop.flag(),
            Timestamp::now(),
        )
        .await;
    music
        .record_unrecorded_files(library.as_ref(), Timestamp::now())
        .await;
}

#[cfg(test)]
mod test;
