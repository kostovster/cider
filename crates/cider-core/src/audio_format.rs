use crate::{AudioAttributes, QualityTier};

// Under 320: a stream's averaged bitrate can read a CBR 320 file as 319.
const MP3_320_FLOOR_KBPS: u32 = 310;

// AAC never reaches it; ALAC always does.
const LOSSLESS_MP4_FLOOR_KBPS: u32 = 500;

const EXTENSIONS: [(&str, AudioFormat); 8] = [
    ("flac", AudioFormat::Flac),
    ("alac", AudioFormat::Alac),
    ("wav", AudioFormat::Wav),
    ("m4a", AudioFormat::Mp4),
    ("mp3", AudioFormat::Mp3),
    ("ogg", AudioFormat::Vorbis),
    ("opus", AudioFormat::Opus),
    ("aac", AudioFormat::Aac),
];

/// An audio file format cider imports. A file in any other format (APE,
/// WavPack, AIFF, DSD, ...) is neither downloaded nor imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioFormat {
    Flac,
    /// A bare ALAC stream (`.alac`).
    Alac,
    Wav,
    /// An MP4 audio container (`.m4a`): ALAC or AAC.
    Mp4,
    /// MPEG audio layer III.
    Mp3,
    /// Ogg Vorbis (`.ogg`).
    Vorbis,
    Opus,
    /// A bare AAC stream (`.aac`).
    Aac,
}

impl AudioFormat {
    /// The format a file name's extension names, ignoring case, or `None` for a
    /// file cider does not import.
    #[must_use]
    pub fn of_file_name(name: &str) -> Option<Self> {
        name.rsplit_once('.')
            .and_then(|(_, extension)| Self::of_extension(extension))
    }

    /// The format a file extension (without its dot) names, ignoring case, or
    /// `None` for one cider does not import.
    #[must_use]
    pub fn of_extension(extension: &str) -> Option<Self> {
        EXTENSIONS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(extension))
            .map(|(_, format)| *format)
    }

    /// The tier a file of this format classifies to, from what its stream
    /// reports: an MP4 is lossless when it states a bit depth or a lossless
    /// bitrate, and MPEG audio splits on its bitrate (unknown reads as V0).
    #[must_use]
    pub fn tier(self, audio: AudioAttributes) -> QualityTier {
        match self {
            Self::Flac | Self::Alac | Self::Wav => QualityTier::Flac,
            Self::Mp4
                if audio.bit_depth.is_some()
                    || audio
                        .bitrate_kbps
                        .is_some_and(|kbps| LOSSLESS_MP4_FLOOR_KBPS <= kbps) =>
            {
                QualityTier::Flac
            }
            Self::Mp4 | Self::Aac => QualityTier::Aac_256,
            Self::Mp3
                if audio
                    .bitrate_kbps
                    .is_some_and(|kbps| MP3_320_FLOOR_KBPS <= kbps) =>
            {
                QualityTier::Mp3_320
            }
            Self::Mp3 => QualityTier::Mp3_V0,
            Self::Vorbis | Self::Opus => QualityTier::Vorbis_High,
        }
    }
}

#[cfg(test)]
mod test {
    use super::AudioFormat;
    use crate::{AudioAttributes, QualityTier};

    fn stream(bitrate_kbps: Option<u32>, bit_depth: Option<u32>) -> AudioAttributes {
        AudioAttributes {
            bitrate_kbps,
            bit_depth,
            sample_rate_hz: None,
            length_secs: None,
        }
    }

    #[test]
    fn only_the_formats_cider_imports_are_named() {
        for (name, format) in [
            ("01.flac", AudioFormat::Flac),
            ("01.ALAC", AudioFormat::Alac),
            ("01.wav", AudioFormat::Wav),
            ("01.m4a", AudioFormat::Mp4),
            ("01.Mp3", AudioFormat::Mp3),
            ("01.ogg", AudioFormat::Vorbis),
            ("01.opus", AudioFormat::Opus),
            ("01.aac", AudioFormat::Aac),
        ] {
            assert_eq!(Some(format), AudioFormat::of_file_name(name), "{name}");
        }
        for name in [
            "01.ape",
            "01.wv",
            "01.aiff",
            "01.aif",
            "01.dsf",
            "01.dff",
            "01.wma",
            "cover.jpg",
            "album.cue",
            "no-extension",
        ] {
            assert_eq!(None, AudioFormat::of_file_name(name), "{name}");
        }
    }

    #[test]
    fn an_mp4_is_lossless_when_its_stream_says_so() {
        assert_eq!(
            [QualityTier::Flac, QualityTier::Flac, QualityTier::Aac_256],
            [
                AudioFormat::Mp4.tier(stream(None, Some(16))),
                AudioFormat::Mp4.tier(stream(Some(900), None)),
                AudioFormat::Mp4.tier(stream(Some(256), None)),
            ],
        );
    }

    #[test]
    fn mpeg_audio_splits_at_the_320_floor() {
        assert_eq!(
            [
                QualityTier::Mp3_320,
                QualityTier::Mp3_320,
                QualityTier::Mp3_V0,
                QualityTier::Mp3_V0
            ],
            [
                AudioFormat::Mp3.tier(stream(Some(320), None)),
                AudioFormat::Mp3.tier(stream(Some(319), None)),
                AudioFormat::Mp3.tier(stream(Some(245), None)),
                AudioFormat::Mp3.tier(stream(None, None)),
            ],
        );
    }
}
