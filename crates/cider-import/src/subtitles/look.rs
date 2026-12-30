//! What subtitles a video has, in its file and beside it.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use cider_core::{EnglishSource, Stamp, SubtitleLanguage, SubtitlesBeside, SubtitlesInFile};

use super::media::{MediaError, MediaTools};
use super::name::SubtitleName;
use crate::fs::own_subtitles;
use crate::fs::subtitles;
use crate::fs::{self, FileOpError};

const WORD_MARK: char = '.';
// A word of a file name that says it holds some lines of the film alone.
const FORCED: &str = "forced";
const TEXT_EXTENSIONS: [&str; 4] = ["srt", "ass", "ssa", "vtt"];

/// The subtitles the file `video` itself carries, and where its English can be
/// taken from.
///
/// # Errors
/// When the file does not open or a program gives no answer about it.
pub async fn look_into(tools: &MediaTools, video: &Path) -> Result<SubtitlesInFile, MediaError> {
    let tracks = tools.tracks(video).await?;
    let english = if !tracks.english_texts().is_empty() {
        Some(EnglishSource::Track)
    } else if tracks.may_hold_captions() && tools.holds_captions(video).await? {
        Some(EnglishSource::Captions)
    } else {
        tracks.english_sound().map(|_track| EnglishSource::Sound)
    };
    Ok(SubtitlesInFile::new(tracks.languages().clone(), english))
}

/// The size and the time of the last change of the file `video`; [`None`] when
/// it is gone.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the file
/// cannot be asked, [`FileOpError::Task`] when the blocking task did not
/// complete.
pub async fn stamp(video: &Path) -> Result<Option<Stamp>, FileOpError> {
    let target = video.to_path_buf();
    fs::blocking(video, move || match std::fs::metadata(&target) {
        Ok(meta) => Ok(Some(Stamp::new(meta.len(), meta.mtime()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(FileOpError::from_io(&target, err)),
    })
    .await
}

/// The subtitle files beside `video` that are its own and no other video's.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when its folder does
/// not read, [`FileOpError::Task`] when the blocking task did not complete.
pub async fn beside(video: &Path) -> Result<SubtitlesBeside, FileOpError> {
    of_video(video).await.map(|Beside { others, own }| {
        SubtitlesBeside::new(
            others.iter().map(|other| other.language).collect(),
            others.iter().any(Other::is_english_text),
            own,
        )
    })
}

/// Somebody else's English texts beside `video`, by name.
pub async fn english_texts_beside(video: &Path) -> Result<Vec<PathBuf>, FileOpError> {
    of_video(video).await.map(|Beside { others, .. }| {
        others
            .into_iter()
            .filter(Other::is_english_text)
            .map(|other| video.with_file_name(other.name))
            .collect()
    })
}

struct Beside {
    // By name.
    others: Vec<Other>,
    own: BTreeSet<SubtitleLanguage>,
}

// A subtitle file somebody else made of the video, all of whose lines it holds.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Other {
    name: String,
    language: SubtitleLanguage,
}

impl Other {
    // `behind_the_stem` is the rest of its name, from its first dot on.
    fn of(name: &str, behind_the_stem: &str) -> Option<Self> {
        let words = || behind_the_stem.split(WORD_MARK);
        (!words().any(|word| word.eq_ignore_ascii_case(FORCED)))
            .then(|| words().find_map(SubtitleLanguage::of_tag))
            .flatten()
            .map(|language| Self {
                name: name.to_owned(),
                language,
            })
    }

    fn is_english_text(&self) -> bool {
        self.language == SubtitleLanguage::English
            && Path::new(&self.name)
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|extension| {
                    TEXT_EXTENSIONS
                        .iter()
                        .any(|text| text.eq_ignore_ascii_case(extension))
                })
    }
}

async fn of_video(video: &Path) -> Result<Beside, FileOpError> {
    let target = video.to_path_buf();
    fs::blocking(video, move || {
        let folder = target.parent().unwrap_or(&target);
        Folder::read_blocking(folder).map(|folder| {
            let stem = target.file_stem().and_then(OsStr::to_str);
            folder.subtitles_of(stem.unwrap_or_default())
        })
    })
    .await
}

// The names in a folder: of everything but folders, and of its regular files.
struct Folder {
    names: Vec<OsString>,
    files: Vec<OsString>,
}

impl Folder {
    fn read_blocking(folder: &Path) -> Result<Self, FileOpError> {
        let unread = |err| FileOpError::from_io(folder, err);
        let mut read = Self {
            names: Vec::new(),
            files: Vec::new(),
        };
        for entry in std::fs::read_dir(folder).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let kind = entry.file_type().map_err(unread)?;
            if kind.is_file() {
                read.files.push(entry.file_name());
            }
            if !kind.is_dir() {
                read.names.push(entry.file_name());
            }
        }
        Ok(read)
    }

    fn subtitles_of(&self, stem: &str) -> Beside {
        let files = || self.files.iter().filter_map(|name| name.to_str());
        let own = files()
            .filter_map(SubtitleName::parse)
            .filter(|own| own.stem() == stem)
            .map(|own| own.language())
            .collect();
        let mut others: Vec<Other> = files()
            .filter(|name| SubtitleName::parse(name).is_none())
            .filter(|name| self.video_of(name) == Some(stem))
            .filter_map(|name| {
                subtitles::subtitle_suffix(name, stem).and_then(|rest| Other::of(name, rest))
            })
            .collect();
        others.sort();
        Beside { others, own }
    }

    // The stem of the video the subtitle file `name` is of: of several that open
    // the name, the longest.
    fn video_of(&self, name: &str) -> Option<&str> {
        self.names
            .iter()
            .filter_map(|video| own_subtitles::video_stem(video))
            .filter(|stem| subtitles::subtitle_suffix(name, stem).is_some())
            .max_by_key(|stem| stem.len())
    }
}

#[cfg(test)]
mod test;
