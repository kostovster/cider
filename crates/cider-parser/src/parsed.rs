//! `ParsedRelease` — the pure-data output of [`crate::parse`].

use cider_core::{AudioCodec, ReleaseLanguages, Resolution, Source};

use crate::{EpisodeNumbers, StatedBitrate};

/// Everything the parser was able to extract from a release filename.
///
/// Every dimension is `Option` — the parser never invents data it could
/// not find. An empty episode list means "no SxxExx pattern was identified."
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedRelease {
    /// Pixel resolution, when an unambiguous marker (`1080p`, `2160p`,
    /// `4K`, `UHD`) is present.
    pub resolution: Option<Resolution>,
    /// Acquisition source (`WEB-DL`, `BluRay`, etc.).
    pub source: Option<Source>,
    /// Audio codec carrier (e.g. `DDP` → `Eac3`).
    pub audio_codec: Option<AudioCodec>,
    /// Audio bitrate the name states (`256kbps`, `MP3 V0`, `VBR`).
    pub bitrate: Option<StatedBitrate>,
    /// Trailing release-group name, after the final dash and before any
    /// bracket suffix (`-FLUX` / `-NTb` / `[TGx]`).
    pub release_group: Option<String>,
    /// Movie release year, when present and unambiguous.
    pub year: Option<u16>,
    /// Season number from an `SxxExx` / `Season N` marker.
    pub season: Option<u16>,
    /// Episode numbers from an `SxxExx` / `SxxExxExx` marker. Multi-episode
    /// files have more than one entry. Anime absolute numbering is not
    /// represented.
    pub episodes: Vec<u16>,
    /// Language facts stated after the release's own title: the audio
    /// languages named, and the multi-audio, original-audio and dub markers.
    /// Subtitle groups are not read. `None` when nothing is stated, or when
    /// the name has no year or quality tag to end its title at.
    pub language: Option<ReleaseLanguages>,
}

impl ParsedRelease {
    /// The season and episodes an episode file of this name holds, season 0
    /// when it names none; `None` when it names no episode.
    #[must_use]
    pub fn episode_numbers(&self) -> Option<EpisodeNumbers> {
        EpisodeNumbers::new(self.season.unwrap_or_default(), self.episodes.clone())
    }
}

#[cfg(test)]
mod test {
    use crate::parse;

    #[test]
    fn an_episode_file_name_gives_its_season_and_every_episode() {
        let numbers = parse("Show.S03E07E08.1080p.WEB-DL")
            .episode_numbers()
            .map(|numbers| (numbers.season(), numbers.episodes().to_vec()));
        assert_eq!(Some((3, vec![7, 8])), numbers);
    }

    #[test]
    fn a_name_naming_no_episode_gives_none() {
        assert_eq!(
            (None, None),
            (
                parse("01 - Pilot").episode_numbers(),
                parse("Show.S03.1080p.WEB-DL").episode_numbers(),
            ),
            "a leading number and a season alone name no episode",
        );
    }
}
