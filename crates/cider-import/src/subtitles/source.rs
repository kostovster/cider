//! The English of a video, from the first source that holds any.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use cider_models::Spoken;

use super::media::{MediaError, MediaTools};
use super::rows::{At, Cue, NoRows, Origin, Rows};
use super::{look, srt};
use crate::fs::FileOpError;

/// The English of a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum English {
    Text {
        rows: Rows,
        source: TextSource,
    },
    /// An MP3 of its sound, still to be heard.
    Sound(Bytes),
}

/// Where the text of a video's English was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSource {
    /// A track of the video.
    Track,
    /// A file beside the video.
    File,
    /// The captions in its picture.
    Captions,
}

impl TextSource {
    /// One word for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::File => "file",
            Self::Captions => "captions",
        }
    }
}

/// Why a video gives no English.
#[derive(Debug, thiserror::Error)]
pub enum NoEnglish {
    #[error("no English was found in the video or beside it")]
    None,
    #[error("the last source of its English could not be read")]
    Unread(#[source] MediaError),
    #[error(transparent)]
    Rows(#[from] NoRows),
    #[error("the folder of the video could not be read")]
    Folder(#[source] FileOpError),
}

/// The English of `video` from the first source that holds a spoken line: a
/// text track, a text file beside it that cider did not make, the captions in
/// its picture and, when `listening`, its sound.
///
/// # Errors
/// What was wrong with the last source there is, or that there is none.
pub async fn english(
    tools: &MediaTools,
    video: &Path,
    listening: bool,
) -> Result<English, NoEnglish> {
    let tracks = tools.tracks(video).await.map_err(NoEnglish::Unread)?;
    let files = look::english_texts_beside(video)
        .await
        .map_err(NoEnglish::Folder)?;
    let texts = tracks
        .english_texts()
        .iter()
        .copied()
        .map(Text::Track)
        .chain(files.into_iter().map(Text::File))
        .chain(tracks.may_hold_captions().then_some(Text::Captions));
    let mut missed = NoEnglish::None;
    for text in texts {
        match text.rows(tools, video, tracks.length()).await {
            Ok(rows) => {
                return Ok(English::Text {
                    rows,
                    source: text.source(),
                });
            }
            // A picture without captions is no source at all.
            Err(NoEnglish::None) => {}
            Err(why) => {
                tracing::debug!(video = %video.display(), source = ?text, error = ?why, "a source of a video's English is passed over");
                missed = why;
            }
        }
    }
    match tracks.english_sound().filter(|_track| listening) {
        Some(track) => tools
            .sound(video, track, tracks.length())
            .await
            .map(|sound| English::Sound(sound.into()))
            .map_err(NoEnglish::Unread),
        None => Err(missed),
    }
}

/// The rows of what a listening model wrote down of a video.
///
/// # Errors
/// [`NoRows`] when nothing is said in it, or it has too many of them.
pub fn heard(segments: Vec<Spoken>) -> Result<Rows, NoRows> {
    let cues = segments
        .into_iter()
        .filter_map(|Spoken { from, until, text }| {
            let (start, end) = (At::try_from(from).ok()?, At::try_from(until).ok()?);
            Some(Cue {
                start,
                end,
                lines: vec![text],
            })
        })
        .collect();
    Rows::try_new(cues, Origin::Heard)
}

#[derive(Debug)]
enum Text {
    Track(u32),
    File(PathBuf),
    Captions,
}

impl Text {
    const fn source(&self) -> TextSource {
        match self {
            Self::Track(_) => TextSource::Track,
            Self::File(_) => TextSource::File,
            Self::Captions => TextSource::Captions,
        }
    }

    async fn rows(
        &self,
        tools: &MediaTools,
        video: &Path,
        length: Duration,
    ) -> Result<Rows, NoEnglish> {
        let written = match self {
            Self::Track(index) => tools.text(video, *index, length).await,
            Self::File(file) => tools.text_file(file).await,
            Self::Captions => match tools.holds_captions(video).await {
                Ok(true) => tools.captions(video, length).await,
                Ok(false) => return Err(NoEnglish::None),
                Err(err) => Err(err),
            },
        };
        let written = written.map_err(NoEnglish::Unread)?;
        Rows::try_new(srt::read(&written), Origin::Written).map_err(NoEnglish::from)
    }
}

#[cfg(test)]
mod test;
