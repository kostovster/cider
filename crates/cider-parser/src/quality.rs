use cider_core::{AudioAttributes, AudioCodec, AudioFormat, QualityTier, Resolution, Source};

use crate::{ParsedRelease, StatedBitrate};

/// The family of a release source, which places it on the video ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// A Blu-ray disc or a rip of one.
    BluRay,
    /// A web download or web rip.
    Web,
    /// A broadcast capture.
    Broadcast,
    /// A standard-definition or pre-release source.
    StandardDef,
}

impl SourceKind {
    #[must_use]
    pub const fn of(source: Source) -> Self {
        match source {
            Source::BluRay | Source::BluRayRemux | Source::BrRip | Source::BdRip => Self::BluRay,
            Source::WebDl | Source::WebRip => Self::Web,
            Source::Hdtv | Source::Pdtv => Self::Broadcast,
            Source::Sdtv
            | Source::Cam
            | Source::Telesync
            | Source::Telecine
            | Source::Workprint
            | Source::DvdScr
            | Source::Dvd
            | Source::DvdRip => Self::StandardDef,
        }
    }
}

impl ParsedRelease {
    /// The tier this release classifies on: its video rung, a resolution-only
    /// rung for a resolution with no source, its audio rung for a release with
    /// no video dimension, else [`QualityTier::Unknown`].
    #[must_use]
    pub fn quality_tier(&self) -> QualityTier {
        match (self.source, self.resolution) {
            (Some(source), Some(resolution)) => video_tier(source, resolution),
            (None, Some(resolution)) => resolution_only_tier(resolution),
            (None, None) => self.audio_tier(None),
            (Some(_), None) => QualityTier::Unknown,
        }
    }

    /// The audio rung of the codec this release names, else of `implied`, at
    /// the MP3 rate it states; [`QualityTier::Unknown`] when neither names a
    /// format with a rung.
    #[must_use]
    pub fn audio_tier(&self, implied: Option<AudioCodec>) -> QualityTier {
        self.audio_codec
            .or(implied)
            .map_or(QualityTier::Unknown, |codec| match (codec, self.bitrate) {
                (AudioCodec::Mp3, Some(rate)) => mp3_rung(rate),
                (codec, _) => codec_tier(codec),
            })
    }
}

// The 320 floor stays in `AudioFormat`, so a title's rate and a file's split alike.
fn mp3_rung(rate: StatedBitrate) -> QualityTier {
    match rate {
        StatedBitrate::Kbps(kbps) => AudioFormat::Mp3.tier(AudioAttributes {
            bitrate_kbps: Some(kbps.get()),
            ..AudioAttributes::default()
        }),
        StatedBitrate::Variable => QualityTier::Mp3_V0,
    }
}

// 720p, 1080p and 2160p have a resolution-only rung; a sourceless SD release is
// not worth one.
const fn resolution_only_tier(resolution: Resolution) -> QualityTier {
    match resolution {
        Resolution::R720p => QualityTier::UnknownSource720p,
        Resolution::R1080p => QualityTier::UnknownSource1080p,
        Resolution::R2160p => QualityTier::UnknownSource2160p,
        Resolution::R480p | Resolution::R576p => QualityTier::Unknown,
    }
}

// An MP3 stating no rate takes the conventional 320 rung. The soundtrack codecs
// are reached only by a release with no video dimension. A format cider never
// imports has no rung.
const fn codec_tier(codec: AudioCodec) -> QualityTier {
    match codec {
        AudioCodec::Flac
        | AudioCodec::Alac
        | AudioCodec::TrueHd
        | AudioCodec::DtsHdMa
        | AudioCodec::Pcm => QualityTier::Flac,
        AudioCodec::Mp3 => QualityTier::Mp3_320,
        AudioCodec::Opus | AudioCodec::Vorbis => QualityTier::Vorbis_High,
        AudioCodec::Aac => QualityTier::Aac_256,
        AudioCodec::Ac3
        | AudioCodec::Eac3
        | AudioCodec::Dts
        | AudioCodec::DtsHd
        | AudioCodec::DtsX
        | AudioCodec::Atmos => QualityTier::AudioOther,
        AudioCodec::Ape | AudioCodec::WavPack | AudioCodec::Dsd | AudioCodec::Aiff => {
            QualityTier::Unknown
        }
    }
}

fn video_tier(source: Source, resolution: Resolution) -> QualityTier {
    match resolution {
        Resolution::R480p => tier_for_kind(source, QualityTier::WebDl480p, QualityTier::BluRay480p),
        Resolution::R720p => tier_for_kind(source, QualityTier::WebDl720p, QualityTier::BluRay720p),
        Resolution::R1080p => {
            tier_for_kind(source, QualityTier::WebDl1080p, QualityTier::BluRay1080p)
        }
        Resolution::R2160p => {
            tier_for_kind(source, QualityTier::WebDl2160p, QualityTier::BluRay2160p)
        }
        Resolution::R576p => QualityTier::Unknown,
    }
}

fn tier_for_kind(source: Source, web_tier: QualityTier, bluray_tier: QualityTier) -> QualityTier {
    match SourceKind::of(source) {
        SourceKind::BluRay => bluray_tier,
        SourceKind::Web | SourceKind::Broadcast => web_tier,
        SourceKind::StandardDef => QualityTier::Sdtv,
    }
}

#[cfg(test)]
mod test {
    use cider_core::{AudioCodec, QualityTier, Resolution, Source};

    use crate::{ParsedRelease, parse};

    fn parsed(source: Option<Source>, resolution: Option<Resolution>) -> ParsedRelease {
        ParsedRelease {
            resolution,
            source,
            ..ParsedRelease::default()
        }
    }

    fn audio(codec: AudioCodec) -> ParsedRelease {
        ParsedRelease {
            audio_codec: Some(codec),
            ..ParsedRelease::default()
        }
    }

    #[test]
    fn maps_web_and_bluray_rungs() {
        assert_eq!(
            QualityTier::WebDl1080p,
            parsed(Some(Source::WebDl), Some(Resolution::R1080p)).quality_tier(),
        );
        assert_eq!(
            QualityTier::BluRay720p,
            parsed(Some(Source::BluRay), Some(Resolution::R720p)).quality_tier(),
        );
        assert_eq!(
            QualityTier::WebDl2160p,
            parsed(Some(Source::WebRip), Some(Resolution::R2160p)).quality_tier(),
        );
    }

    #[test]
    fn unknown_when_a_dimension_is_missing_or_unmapped() {
        assert_eq!(QualityTier::Unknown, parsed(None, None).quality_tier());
        assert_eq!(
            QualityTier::Unknown,
            parsed(Some(Source::WebDl), None).quality_tier(),
        );
        assert_eq!(
            QualityTier::Unknown,
            parsed(Some(Source::WebDl), Some(Resolution::R576p)).quality_tier(),
        );
        assert_eq!(
            QualityTier::Unknown,
            parsed(None, Some(Resolution::R480p)).quality_tier(),
        );
        assert_eq!(
            QualityTier::Unknown,
            parsed(None, Some(Resolution::R576p)).quality_tier(),
        );
    }

    #[test]
    fn a_sourceless_resolution_takes_the_resolution_only_rung() {
        assert_eq!(
            QualityTier::UnknownSource720p,
            parsed(None, Some(Resolution::R720p)).quality_tier(),
        );
        assert_eq!(
            QualityTier::UnknownSource1080p,
            parsed(None, Some(Resolution::R1080p)).quality_tier(),
        );
        assert_eq!(
            QualityTier::UnknownSource2160p,
            parsed(None, Some(Resolution::R2160p)).quality_tier(),
        );
    }

    #[test]
    fn a_name_stating_720p_or_above_always_reads_a_tier() {
        let sources = [
            None,
            Some(Source::Cam),
            Some(Source::Telesync),
            Some(Source::Telecine),
            Some(Source::Workprint),
            Some(Source::DvdScr),
            Some(Source::Dvd),
            Some(Source::DvdRip),
            Some(Source::Hdtv),
            Some(Source::Pdtv),
            Some(Source::Sdtv),
            Some(Source::WebDl),
            Some(Source::WebRip),
            Some(Source::BluRay),
            Some(Source::BluRayRemux),
            Some(Source::BrRip),
            Some(Source::BdRip),
        ];
        for resolution in [Resolution::R720p, Resolution::R1080p, Resolution::R2160p] {
            for source in sources {
                assert!(
                    parsed(source, Some(resolution))
                        .quality_tier()
                        .is_classified(),
                    "{source:?} at {resolution:?}"
                );
            }
        }
    }

    #[test]
    fn the_issue_435_titles_classify_as_resolution_only() {
        assert_eq!(
            QualityTier::UnknownSource1080p,
            parse("Cape Fear S01E07 1080p HEVC x265-MeGusta").quality_tier(),
        );
        assert_eq!(
            QualityTier::UnknownSource720p,
            parse("Cape Fear S01E07 720p HEVC x265-MeGusta").quality_tier(),
        );
        assert_eq!(
            QualityTier::UnknownSource720p,
            parse("Cape.Fear.S01E07.720p.x264-FENiX").quality_tier(),
        );
        assert_eq!(
            QualityTier::UnknownSource1080p,
            parse("Cape.Fear.S01E07.1080p.x265-ELiTE").quality_tier(),
        );
    }

    #[test]
    fn an_audio_only_release_takes_its_audio_rung() {
        assert_eq!(QualityTier::Flac, audio(AudioCodec::Flac).quality_tier());
        assert_eq!(QualityTier::Mp3_320, audio(AudioCodec::Mp3).quality_tier());
        assert_eq!(
            QualityTier::Vorbis_High,
            audio(AudioCodec::Opus).quality_tier()
        );
        assert_eq!(QualityTier::Aac_256, audio(AudioCodec::Aac).quality_tier());
    }

    #[test]
    fn music_titles_classify_on_their_codec() {
        assert_eq!(
            QualityTier::Flac,
            parse("Pink Floyd The Wall 1979 FLAC").quality_tier()
        );
        assert_eq!(
            QualityTier::Mp3_320,
            parse("Daft Punk Discovery 2001 MP3").quality_tier()
        );
    }

    #[test]
    fn a_music_title_naming_an_importable_format_tiers_on_it() {
        for (title, tier) in [
            (
                "Massive Attack - Mezzanine (1998) [MP3, 320 kbps]",
                QualityTier::Mp3_320,
            ),
            (
                "Massive Attack - Mezzanine (1998) [ALAC]",
                QualityTier::Flac,
            ),
            ("Massive Attack - Mezzanine (1998) [WAV]", QualityTier::Flac),
            (
                "Massive Attack - Mezzanine (1998) [OGG]",
                QualityTier::Vorbis_High,
            ),
            (
                "Massive Attack - Mezzanine (1998) [Vorbis]",
                QualityTier::Vorbis_High,
            ),
        ] {
            assert_eq!(
                tier,
                parse(title).quality_tier(),
                "{title} names its format"
            );
        }
    }

    #[test]
    fn a_title_stating_an_mp3_rate_below_320_takes_the_v0_rung() {
        for (title, tier) in [
            ("Artist - Album (2012) [MP3 V0]", QualityTier::Mp3_V0),
            ("Artist - Album (2012) [MP3 V2]", QualityTier::Mp3_V0),
            ("Artist - Album MP3 VBR", QualityTier::Mp3_V0),
            ("Artist - Album (2012) [MP3 256]", QualityTier::Mp3_V0),
            ("Artist - Album (2012) [MP3, 192 kbps]", QualityTier::Mp3_V0),
            ("Artist - Album (2012) [MP3 160]", QualityTier::Mp3_V0),
            ("Album-MP3-128-2001-GRP", QualityTier::Mp3_V0),
            ("Artist - Album (2012) [V0] MP3", QualityTier::Mp3_V0),
            ("Daft Punk Discovery 2001 MP3", QualityTier::Mp3_320),
            (
                "Massive Attack - Mezzanine (1998) [MP3, 320 kbps]",
                QualityTier::Mp3_320,
            ),
            ("Album MP3 320kbps", QualityTier::Mp3_320),
            ("Album [FLAC 24-192]", QualityTier::Flac),
            ("Album [FLAC] 256kbps", QualityTier::Flac),
        ] {
            assert_eq!(tier, parse(title).quality_tier(), "{title}");
        }
    }

    #[test]
    fn the_audio_rung_reads_the_named_codec_before_the_implied_one() {
        for (title, implied, tier) in [
            (
                "Album [256kbps]",
                Some(AudioCodec::Mp3),
                QualityTier::Mp3_V0,
            ),
            (
                "Album [320kbps]",
                Some(AudioCodec::Mp3),
                QualityTier::Mp3_320,
            ),
            ("Album", Some(AudioCodec::Mp3), QualityTier::Mp3_320),
            ("Album WEB FLAC", Some(AudioCodec::Mp3), QualityTier::Flac),
            ("Album [256kbps]", Some(AudioCodec::Flac), QualityTier::Flac),
            (
                "Album [WEB, APE]",
                Some(AudioCodec::Flac),
                QualityTier::Unknown,
            ),
            ("Album WEB MP3 V0", None, QualityTier::Mp3_V0),
            (
                "Artist - Album (2010) [192-320kbps]",
                Some(AudioCodec::Mp3),
                QualityTier::Mp3_V0,
            ),
            (
                "Artist - Album (2010) [MP3 192-320kbps]",
                Some(AudioCodec::Mp3),
                QualityTier::Mp3_V0,
            ),
            ("Album", None, QualityTier::Unknown),
        ] {
            assert_eq!(tier, parse(title).audio_tier(implied), "{title}");
        }
    }

    #[test]
    fn a_format_cider_never_imports_has_no_rung() {
        for title in [
            "Talvin Singh - Ha (2001) [APE]",
            "Talvin Singh - Ha (2001) [WavPack]",
            "Talvin Singh - Ha (2001) [DSD64]",
            "Talvin Singh - Ha (2001) [AIFF]",
        ] {
            assert_eq!(QualityTier::Unknown, parse(title).quality_tier(), "{title}");
        }
    }

    #[test]
    fn a_video_release_ignores_its_audio_codec() {
        let mut release = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        release.audio_codec = Some(AudioCodec::Flac);
        assert_eq!(QualityTier::WebDl1080p, release.quality_tier());
    }
}
