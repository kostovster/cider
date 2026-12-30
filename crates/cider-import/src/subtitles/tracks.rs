//! The tracks of a video file, as `ffprobe` lists them, and what each is good
//! for.

use std::collections::BTreeSet;
use std::time::Duration;

use cider_core::SubtitleLanguage;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

// Every other codec of a subtitle track draws its text.
const TEXT_CODECS: [&str; 5] = ["subrip", "ass", "ssa", "mov_text", "webvtt"];
// The pictures whose captions `ffmpeg` finds.
const CAPTIONED_CODECS: [&str; 2] = ["h264", "hevc"];
const UNDETERMINED: &str = "und";
// What a title says of a track whose flags say nothing.
const ASIDE_WORDS: [&str; 3] = ["forced", "commentary", "comments"];
const DEAF_WORDS: [&str; 3] = ["sdh", "cc", "hearing"];
const DESCRIBED_WORD_START: &str = "descri";
// A file states what it likes, and its length bounds how long it is read.
const LONGEST: Duration = Duration::from_hours(7 * 24);

/// What a video file carries of subtitles and of English.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracks {
    length: Duration,
    english_texts: Vec<u32>,
    english_sound: Option<SoundTrack>,
    languages: BTreeSet<SubtitleLanguage>,
    may_hold_captions: bool,
}

/// A track of sound, by its place in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundTrack {
    pub index: u32,
    pub channels: u16,
}

impl Tracks {
    /// # Errors
    /// When `answer` is no list of tracks, or states no length of up to a week.
    pub fn parse(answer: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice::<Answer>(answer).map(Self::of)
    }

    fn of(answer: Answer) -> Self {
        let streams = answer.streams;
        let of_kind = |kind| streams.iter().filter(move |stream| stream.kind == kind);
        let subtitles = || of_kind(Kind::Subtitle).filter(|stream| !stream.is_aside());
        let mut texts: Vec<&Stream> = subtitles()
            .filter(|stream| stream.is_english() && stream.is_coded_as(&TEXT_CODECS))
            .collect();
        texts.sort_by_key(|stream| stream.is_for_the_deaf());
        let sounds: Vec<&Stream> = of_kind(Kind::Audio).collect();
        let lone_untagged = match sounds.as_slice() {
            [only] if only.is_untagged() => Some(*only),
            _ => None,
        };
        Self {
            length: answer.format.duration,
            english_texts: texts.iter().map(|stream| stream.index).collect(),
            english_sound: sounds
                .iter()
                .copied()
                .find(|stream| stream.is_english() && !stream.is_aside() && !stream.is_described())
                .or(lone_untagged)
                .map(|stream| SoundTrack {
                    index: stream.index,
                    channels: stream.channels,
                }),
            languages: subtitles().filter_map(Stream::language).collect(),
            may_hold_captions: of_kind(Kind::Video)
                .find(|stream| !is_set(stream.disposition.attached_pic))
                .is_some_and(|picture| picture.is_coded_as(&CAPTIONED_CODECS)),
        }
    }

    pub const fn length(&self) -> Duration {
        self.length
    }

    /// The places of the full English text tracks, those for the deaf last.
    pub fn english_texts(&self) -> &[u32] {
        &self.english_texts
    }

    /// The track to hear the video's English from.
    pub const fn english_sound(&self) -> Option<SoundTrack> {
        self.english_sound
    }

    /// The languages of every full subtitle track, a drawn one included.
    pub const fn languages(&self) -> &BTreeSet<SubtitleLanguage> {
        &self.languages
    }

    /// Whether the picture is of a kind that can carry captions.
    pub const fn may_hold_captions(&self) -> bool {
        self.may_hold_captions
    }
}

#[derive(Deserialize)]
struct Answer {
    streams: Vec<Stream>,
    format: Format,
}

#[derive(Deserialize)]
struct Format {
    #[serde(deserialize_with = "seconds")]
    duration: Duration,
}

#[derive(Deserialize)]
struct Stream {
    index: u32,
    #[serde(default)]
    codec_name: String,
    #[serde(default, rename = "codec_type")]
    kind: Kind,
    #[serde(default)]
    channels: u16,
    #[serde(default)]
    disposition: Disposition,
    #[serde(default)]
    tags: Tags,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Video,
    Audio,
    Subtitle,
    #[default]
    #[serde(other)]
    Other,
}

// Each flag is 0 or 1.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Disposition {
    forced: u8,
    hearing_impaired: u8,
    comment: u8,
    visual_impaired: u8,
    attached_pic: u8,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tags {
    language: Option<String>,
    title: Option<String>,
}

impl Stream {
    fn language(&self) -> Option<SubtitleLanguage> {
        self.tags
            .language
            .as_deref()
            .and_then(SubtitleLanguage::of_tag)
    }

    fn is_english(&self) -> bool {
        self.language() == Some(SubtitleLanguage::English)
    }

    fn is_untagged(&self) -> bool {
        self.tags
            .language
            .as_deref()
            .is_none_or(|tag| tag.eq_ignore_ascii_case(UNDETERMINED))
    }

    fn is_coded_as(&self, codecs: &[&str]) -> bool {
        codecs.contains(&self.codec_name.as_str())
    }

    // Beside the film's own words: some lines of it alone, or somebody's about it.
    fn is_aside(&self) -> bool {
        is_set(self.disposition.forced)
            || is_set(self.disposition.comment)
            || self.is_titled(|word| ASIDE_WORDS.contains(&word))
    }

    fn is_for_the_deaf(&self) -> bool {
        is_set(self.disposition.hearing_impaired)
            || self.is_titled(|word| DEAF_WORDS.contains(&word))
    }

    fn is_described(&self) -> bool {
        is_set(self.disposition.visual_impaired)
            || self.is_titled(|word| word.starts_with(DESCRIBED_WORD_START))
    }

    fn is_titled<F>(&self, says: F) -> bool
    where
        F: Fn(&str) -> bool,
    {
        self.tags.title.as_deref().is_some_and(|title| {
            title
                .to_lowercase()
                .split(|sign: char| !sign.is_alphanumeric())
                .any(says)
        })
    }
}

const fn is_set(flag: u8) -> bool {
    flag != 0
}

fn seconds<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: Deserializer<'de>,
{
    let stated = String::deserialize(deserializer)?;
    stated
        .parse()
        .ok()
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .filter(|length| *length <= LONGEST)
        .ok_or_else(|| D::Error::custom("the length is no time of up to a week"))
}

#[cfg(test)]
mod test;
