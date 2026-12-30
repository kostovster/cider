//! One look at a video: what subtitles it has, in its file and beside it.

use std::path::Path;

use cider_core::{Stamp, SubtitlesBeside, SubtitlesInFile};
use cider_import::subtitles::{self, MediaError, MediaTools};
use cider_import::{FileOpError, drop_orphaned_subtitles, drop_own_subtitles};
use cider_storage::{LookedVideo, StorageError, Video};

use super::{SubtitleMaker, excerpt};

/// What the look before this one was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookBefore {
    None,
    Failed,
    Saw(Stamp),
}

// Why a look tells nothing of its video.
#[derive(Debug, thiserror::Error)]
enum Missed {
    #[error("the file is gone")]
    Gone,
    #[error("the file changed while it was looked at")]
    Changed,
    #[error(transparent)]
    File(#[from] FileOpError),
    #[error(transparent)]
    Media(#[from] MediaError),
}

struct Looked {
    seen: Stamp,
    in_file: SubtitlesInFile,
    beside: SubtitlesBeside,
}

impl SubtitleMaker {
    /// Look at what lies beside a video, and at the video itself when its file
    /// is not the one last seen.
    pub async fn look_again(
        &self,
        tools: &MediaTools,
        looked: &LookedVideo,
    ) -> Result<(), StorageError> {
        let path = Path::new(&looked.video.path);
        let Some(seen) = looked.seen else {
            return self.look_at(tools, &looked.video, LookBefore::Failed).await;
        };
        if !matches!(subtitles::stamp(path).await, Ok(Some(present)) if present == seen) {
            return self
                .look_at(tools, &looked.video, LookBefore::Saw(seen))
                .await;
        }
        match subtitles::beside(path).await {
            Ok(beside) => self
                .storage
                .subtitle_work()
                .record_beside(looked.id, &beside)
                .await
                .map(|_is_there| ()),
            Err(err) => {
                self.record_missed(&looked.video, LookBefore::Saw(seen), &err.into())
                    .await
            }
        }
    }

    /// Look at a video and record what was found, or that the look failed. The
    /// subtitles cider made of a file that is gone, or another by now, go first.
    pub async fn look_at(
        &self,
        tools: &MediaTools,
        video: &Video,
        before: LookBefore,
    ) -> Result<(), StorageError> {
        let path = Path::new(&video.path);
        // Up to a minute on a slow disk, so without a turn.
        let read = read(tools, path).await;
        // An import holds the turn until its last rename, so on it the file is the one the row means.
        let _turn = self.adoptions.turn().await;
        let present = subtitles::stamp(path).await;
        self.drop_outdated(video, before, &present).await?;
        match judged(path, read, present).await {
            Ok(looked) => self.record(video, &looked).await,
            Err(missed) => self.record_missed(video, before, &missed).await,
        }
    }

    // Whatever else the look finds: a failed one forgets which file was seen before it.
    async fn drop_outdated(
        &self,
        video: &Video,
        before: LookBefore,
        present: &Result<Option<Stamp>, FileOpError>,
    ) -> Result<(), StorageError> {
        let roots = self
            .storage
            .root_folders()
            .paths_for(video.file.media_type())
            .await?;
        let videos = vec![video.path.clone().into()];
        let dropped = match (present, before) {
            (Ok(None), _) => match drop_orphaned_subtitles(roots, videos).await {
                // The disk is not mounted, so nothing of it stands.
                Err(FileOpError::OutsideLibrary { .. }) => Ok(()),
                dropped => dropped,
            },
            (Ok(Some(present)), LookBefore::Saw(seen)) if seen.is_of_another_size(*present) => {
                drop_own_subtitles(roots, videos).await
            }
            (Ok(Some(_)) | Err(_), _) => Ok(()),
        };
        if let Err(err) = dropped
            && !matches!(before, LookBefore::Failed)
        {
            tracing::warn!(path = video.path, error = %err, "a subtitle cider made of a video that is gone or replaced stays");
        }
        Ok(())
    }

    async fn record(&self, video: &Video, looked: &Looked) -> Result<(), StorageError> {
        let Looked {
            seen,
            in_file,
            beside,
        } = looked;
        let is_recorded = self
            .storage
            .subtitle_work()
            .record_look(video, *seen, in_file, beside)
            .await?;
        if is_recorded && in_file.english().is_none() && !beside.others_english_text() {
            tracing::info!(
                path = video.path,
                "a video gets no subtitles: no English was found in it or beside it",
            );
        }
        Ok(())
    }

    async fn record_missed(
        &self,
        video: &Video,
        before: LookBefore,
        missed: &Missed,
    ) -> Result<(), StorageError> {
        let is_recorded = self.storage.subtitle_work().record_unread(video).await?;
        // The file reconcile tells of a file that is gone.
        let is_news = !matches!(before, LookBefore::Failed) && !matches!(missed, Missed::Gone);
        if is_recorded && is_news {
            tracing::warn!(
                path = video.path,
                error = excerpt(missed),
                "a video could not be looked at for subtitles; it is looked at again within the hour",
            );
        }
        Ok(())
    }
}

async fn read(tools: &MediaTools, video: &Path) -> Result<(Stamp, SubtitlesInFile), Missed> {
    let seen = subtitles::stamp(video).await?.ok_or(Missed::Gone)?;
    let in_file = subtitles::look_into(tools, video).await?;
    Ok((seen, in_file))
}

async fn judged(
    video: &Path,
    read: Result<(Stamp, SubtitlesInFile), Missed>,
    present: Result<Option<Stamp>, FileOpError>,
) -> Result<Looked, Missed> {
    let present = present?.ok_or(Missed::Gone)?;
    let (seen, in_file) = read?;
    if seen == present {
        Ok(Looked {
            seen,
            in_file,
            beside: subtitles::beside(video).await?,
        })
    } else {
        Err(Missed::Changed)
    }
}
