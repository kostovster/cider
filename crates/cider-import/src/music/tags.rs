//! Writing the tags that name a music file's title into its head, whose every
//! other byte stays.

use std::error::Error as _;
use std::fs::File;
use std::io;
use std::path::Path;

use cider_core::MbId;
use lofty::config::{ParseOptions, ParsingMode};
use lofty::error::{ErrorKind, LoftyError};
use lofty::file::{AudioFile as _, FileType};
use lofty::mpeg::MpegFile;

use crate::fs::{self, FileOpError};

use self::edit::Edit;
use super::parse::{self, MusicTags};
use super::payload;

pub mod edit;
mod head;
mod id3v2;
mod mp4;
mod others;
mod vorbis;

/// The tags that name the title a music file is placed into. A `None` field
/// leaves the file's own value; the track artist is never written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleTags {
    pub album: String,
    pub album_artist: String,
    /// The album's release year.
    pub year: Option<i32>,
    pub release_group: Option<MbId>,
    /// The MusicBrainz release the album's tracklist came from.
    pub release: Option<MbId>,
    pub album_artist_id: Option<MbId>,
    /// What names the song itself; `None` for a file whose own title names
    /// another song of the album.
    pub song: Option<SongTags>,
    pub source_release: SourceRelease,
}

/// The tags that name one song of an album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongTags {
    /// The track's title, when the file has earned it.
    pub title: Option<String>,
    pub disc: u16,
    /// Written with the disc; one that differs alone is no reason to write.
    pub disc_total: u16,
    pub track: u16,
    /// Written with the track; one that differs alone is no reason to write.
    pub track_total: u16,
    /// The track's MusicBrainz recording, written only into a file that names
    /// none.
    pub recording: Option<MbId>,
}

/// What becomes of the marks of the release a file came from.
///
/// The marks: its MusicBrainz release id where [`TitleTags`] writes none, its
/// release track id, its compilation flag and that release's own tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceRelease {
    /// They stay, but for the two ids once they contradict what is written.
    Kept,
    /// The file came from another release than its title's: the ids and the
    /// release's tags go, and the flag is set when `compilation` (its title is
    /// a compilation), else removed.
    Dropped { compilation: bool },
}

/// Why a music file could not be retagged safely.
#[derive(Debug, thiserror::Error)]
pub enum RetagError {
    /// Its format has no retag whose audio cider can check afterwards.
    #[error("cider does not retag this format")]
    Unsupported,
    /// Its head is not laid out as cider writes one.
    #[error("the file's tag cannot be written: {0}")]
    Layout(&'static str),
    /// The file could not be read as audio.
    #[error("the file could not be read as audio")]
    Audio(#[source] LoftyError),
    /// The file's head could not be read.
    #[error("the file's tag could not be read")]
    Read(#[source] io::Error),
    /// The file could not be read to check its audio.
    #[error("the audio could not be checked")]
    Check(#[source] FileOpError),
    /// The audio bytes or the length differ from the source's after the write.
    #[error("the tag write changed the audio")]
    AudioChanged,
    /// The names written do not read back.
    #[error("the names written do not read back")]
    NamesUnread,
    /// Something beside the names is not in the copy as the song has it.
    #[error("the tag write changed more than the names")]
    OthersChanged,
}

impl RetagError {
    /// Whether the file's own format or tag refuses the names, so that another
    /// try ends the same way; `false` for a failure of the moment.
    #[must_use]
    pub fn is_of_the_file(&self) -> bool {
        match self {
            Self::Unsupported
            | Self::Layout(_)
            | Self::AudioChanged
            | Self::NamesUnread
            | Self::OthersChanged => true,
            // A song that ends too soon, or states a place before its start, is
            // no failure of the disk.
            Self::Audio(err) => match err.kind() {
                ErrorKind::Io(err) => matches!(
                    err.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidInput
                ),
                _ => true,
            },
            Self::Read(_) | Self::Check(_) => false,
        }
    }
}

// What of `file` changes to carry `wanted`; empty when it names all of it.
pub(crate) fn edit_blocking(
    path: &Path,
    file: &mut File,
    file_type: FileType,
    wanted: &TitleTags,
) -> Result<Edit, RetagError> {
    let end = file.metadata().map_err(RetagError::Read)?.len();
    match file_type {
        FileType::Flac => vorbis::edit_blocking(file, end, wanted),
        FileType::Mpeg => {
            let older = || older_tags_blocking(path);
            id3v2::edit_blocking(file, end, wanted, older)
        }
        FileType::Mp4 => mp4::edit_blocking(file, end, wanted),
        _ => Err(RetagError::Unsupported),
    }
}

// What the older tags name of an MP3 without an ID3v2 tag at its start. One the
// import's reader finds further on would be lost to it behind a new one.
fn older_tags_blocking(path: &Path) -> Result<MusicTags, RetagError> {
    let options = ParseOptions::new()
        .read_properties(false)
        .parsing_mode(ParsingMode::Relaxed);
    let has_tag = File::open(path)
        .map_err(LoftyError::from)
        .and_then(|mut song| MpegFile::read_from(&mut song, options))
        .map_err(RetagError::Audio)?
        .id3v2()
        .is_some();
    if has_tag {
        Err(RetagError::Layout("an ID3v2 tag that is not at the start"))
    } else {
        parse::written_tags_blocking(path, FileType::Mpeg).map_err(RetagError::Audio)
    }
}

// `copy`, written from `source`, holds its sound, carries the names of `wanted`
// and has every other byte of its tags as they were.
pub(crate) fn verify_copy_blocking(
    source: &Path,
    copy: &Path,
    file_type: FileType,
    wanted: &TitleTags,
) -> Result<(), RetagError> {
    payload::verify_audio_blocking(source, copy)?;
    verify_names_blocking(copy, file_type, wanted)?;
    others::verify_blocking(source, copy, file_type, wanted)
}

// The names of `wanted` in the file at `path`: read by the other reader, and
// with nothing left to write.
fn verify_names_blocking(
    path: &Path,
    file_type: FileType,
    wanted: &TitleTags,
) -> Result<(), RetagError> {
    let mut file = File::open(path).map_err(RetagError::Read)?;
    let held = parse::written_tags_blocking(path, file_type).map_err(RetagError::Audio)?;
    let text = |wanted: &str, held: Option<&String>| {
        held.is_some_and(|held| *held == parse::capped_tag(wanted))
    };
    let id = |wanted: Option<&MbId>, held: Option<&MbId>| wanted.is_none() || wanted == held;
    let song = wanted.song.as_ref().is_none_or(|song| {
        song.title
            .as_ref()
            .is_none_or(|title| text(title, held.title.as_ref()))
            && held.disc.unwrap_or_default() == song.disc
            && held.track.unwrap_or_default() == song.track
    });
    if song
        && text(&wanted.album, held.album_title.as_ref())
        && text(&wanted.album_artist, held.album_artist.as_ref())
        && id(
            wanted.release_group.as_ref(),
            held.album_release_group_mbid.as_ref(),
        )
        && id(wanted.release.as_ref(), held.release_mbid.as_ref())
        && edit_blocking(path, &mut file, file_type, wanted)?.is_empty()
    {
        Ok(())
    } else {
        Err(RetagError::NamesUnread)
    }
}

// The tags of the song at `path`, of a format the retag can check, read as
// `verify_names_blocking` reads them.
pub(crate) fn song_tags_blocking(path: &Path) -> Result<MusicTags, RetagError> {
    let file_type = payload::retaggable_type_blocking(path)?;
    parse::written_tags_blocking(path, file_type).map_err(RetagError::Audio)
}

// The tags of the song at `path`, told by its content; `None`, the cause
// logged, for one whose format or tag does not read.
pub(crate) async fn of_song(path: &Path) -> Result<Option<MusicTags>, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        Ok(song_tags_blocking(&target)
            .inspect_err(|err| {
                tracing::debug!(path = %target.display(), error = %err, cause = ?err.source().map(ToString::to_string), "a song's tags could not be read by its content");
            })
            .ok())
    })
    .await
}

// Whether the content probe reads the file as a format the retag can check;
// a file it cannot read is not one, and the cause is logged.
pub(crate) async fn retaggable(path: &Path) -> Result<bool, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        Ok(match payload::retaggable_type_blocking(&target) {
            Ok(_file_type) => true,
            Err(RetagError::Unsupported) => false,
            Err(err) => {
                tracing::debug!(path = %target.display(), error = %err, cause = ?err.source().map(ToString::to_string), "the file's format could not be probed; it moves untagged");
                false
            }
        })
    })
    .await
}

#[cfg(test)]
mod laws;
#[cfg(test)]
mod test;
