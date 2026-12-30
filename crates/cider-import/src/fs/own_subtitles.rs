//! The subtitles cider made, told from anybody else's by their name alone.

use std::ffi::OsStr;
use std::fs::{File, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use cider_core::SubtitleLanguage;

use super::roots::ReachableRoots;
use super::{self as fs, FileOpError, delete, staging, temp_name};
use crate::subtitles::SubtitleName;

// A video's mode without its bits to run it and to run it as somebody else.
const READ_AND_WRITE: u32 = 0o666;

/// Write a subtitle cider made beside `video`, inside `roots`, never over a
/// file; it belongs to the video's owner and reads as the video does.
///
/// # Errors
/// [`FileOpError::DestinationExists`] when a file has its name,
/// [`FileOpError::OutsideLibrary`] for a video in no root, else the first step
/// that fails; nothing is left beside the video then.
pub async fn write_own_subtitle(
    roots: Vec<PathBuf>,
    video: PathBuf,
    language: SubtitleLanguage,
    text: String,
) -> Result<(), FileOpError> {
    fs::blocking(&video.clone(), move || {
        write_blocking(roots, &video, language, &text)
    })
    .await
}

/// Remove the subtitles cider made of each file in `videos`, whatever stands
/// beside them.
///
/// # Errors
/// The first failure, once every video had its turn:
/// [`FileOpError::OutsideLibrary`] for a video in none of `roots`, whose
/// subtitles stay, or a removal that failed.
pub async fn drop_own_subtitles(
    roots: Vec<PathBuf>,
    videos: Vec<PathBuf>,
) -> Result<(), FileOpError> {
    drop_of(roots, videos, Bereft::WhateverStands).await
}

/// Remove the subtitles cider made of each file in `videos` in whose folder no
/// video of exactly its stem stands.
///
/// # Errors
/// The first failure, once every video had its turn:
/// [`FileOpError::OutsideLibrary`] for a video in none of `roots`, a folder that
/// does not read, or a removal that failed; the subtitles stay each time.
pub async fn drop_orphaned_subtitles(
    roots: Vec<PathBuf>,
    videos: Vec<PathBuf>,
) -> Result<(), FileOpError> {
    drop_of(roots, videos, Bereft::WithoutAVideo).await
}

/// The stem of the video file named `name`; [`None`] for any other name.
pub fn video_stem(name: &OsStr) -> Option<&str> {
    let name = Path::new(name);
    name.extension()
        .and_then(OsStr::to_str)
        .filter(|extension| cider_core::is_video_extension(extension))
        .and_then(|_extension| name.file_stem())
        .and_then(OsStr::to_str)
}

// Which videos lose the subtitles cider made of them.
#[derive(Debug, Clone, Copy)]
enum Bereft {
    WhateverStands,
    WithoutAVideo,
}

impl Bereft {
    fn is_blocking(self, video: &Path) -> Result<bool, FileOpError> {
        match self {
            Self::WhateverStands => Ok(true),
            Self::WithoutAVideo => video_stands_blocking(video).map(|stands| !stands),
        }
    }
}

async fn drop_of(
    roots: Vec<PathBuf>,
    videos: Vec<PathBuf>,
    bereft: Bereft,
) -> Result<(), FileOpError> {
    let Some(context) = videos.first().cloned() else {
        return Ok(());
    };
    fs::blocking(&context, move || {
        let roots = ReachableRoots::resolve_blocking(roots);
        videos
            .iter()
            .map(|video| drop_blocking(&roots, video, bereft))
            .fold(Ok(()), Result::and)
    })
    .await
}

fn drop_blocking(roots: &ReachableRoots, video: &Path, bereft: Bereft) -> Result<(), FileOpError> {
    match roots.target_blocking(video)? {
        Some(video) if bereft.is_blocking(&video)? => SubtitleLanguage::ALL
            .into_iter()
            .filter_map(|language| SubtitleName::of(&video, language))
            .map(|name| remove_blocking(&video.with_file_name(name.to_string())))
            .fold(Ok(()), Result::and),
        Some(_) | None => Ok(()),
    }
}

// Only a regular file is one cider wrote.
fn remove_blocking(subtitle: &Path) -> Result<(), FileOpError> {
    match fs::identity_blocking(subtitle)? {
        Some(standing) if standing.is_regular_file() => {
            tracing::info!(path = %subtitle.display(), "removing a subtitle cider made: its video goes or has gone");
            delete::delete_blocking(subtitle)
        }
        Some(_) | None => Ok(()),
    }
}

/// Whether a video of exactly the stem of `video` stands in its folder.
///
/// # Errors
/// The folder's or an entry's that does not read.
pub fn video_stands_blocking(video: &Path) -> Result<bool, FileOpError> {
    let folder = video.parent().unwrap_or(video);
    let unread = |err| FileOpError::from_io(folder, err);
    std::fs::read_dir(folder)
        .map_err(unread)?
        .map(|entry| {
            let entry = entry.map_err(unread)?;
            let kind = entry.file_type().map_err(unread)?;
            Ok(!kind.is_dir()
                && video_stem(&entry.file_name())
                    .is_some_and(|stem| video.file_stem() == Some(OsStr::new(stem))))
        })
        .try_fold(false, |stands, of_the_stem| {
            of_the_stem.map(|of_the_stem| stands || of_the_stem)
        })
}

fn write_blocking(
    roots: Vec<PathBuf>,
    video: &Path,
    language: SubtitleLanguage,
    text: &str,
) -> Result<(), FileOpError> {
    let name = SubtitleName::of(video, language).ok_or_else(|| {
        FileOpError::from_io(
            video,
            io::Error::new(io::ErrorKind::InvalidFilename, "the video has no name"),
        )
    })?;
    let subtitle = video.with_file_name(name.to_string());
    ReachableRoots::resolve_blocking(roots).destination_blocking(&subtitle)?;
    let staged = temp_name::temp_path_for(&subtitle);
    stage_blocking(&staged, video, text)
        .map_err(|err| FileOpError::from_io(&subtitle, err))
        .and_then(|()| staging::commit_blocking(&staged, &subtitle))
        .inspect_err(|_err| staging::remove_staged_blocking(&staged))
}

fn stage_blocking(staged: &Path, video: &Path, text: &str) -> io::Result<()> {
    let of_the_video = std::fs::metadata(video)?;
    let mut file = File::create_new(staged)?;
    file.write_all(text.as_bytes())?;
    if let Err(err) =
        std::os::unix::fs::fchown(&file, Some(of_the_video.uid()), Some(of_the_video.gid()))
    {
        tracing::debug!(path = %staged.display(), error = %err, "a subtitle keeps the owner cider runs as");
    }
    let mode = of_the_video.permissions().mode() & READ_AND_WRITE;
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all()
}

#[cfg(test)]
mod test;
