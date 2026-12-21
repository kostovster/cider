//! Pure release-name parser. No I/O, no async, no other workspace deps
//! besides [`cider_core`] for the dimension enums.
//!
//! Failure mode: missing data is `None`, not an error.

mod audio_codec;
mod bitrate;
mod episode_name;
mod group;
mod language;
mod library_name;
mod normalise;
mod parsed;
mod quality;
mod resolution;
mod season_episode;
mod source;
mod title_trim;
mod video_codec;
mod year;

pub use bitrate::StatedBitrate;
pub use episode_name::{EpisodeName, episode_name_of};
pub use library_name::{
    EpisodeNumbers, LibraryName, is_part_folder, library_episode, parse_library_name,
};
pub use parsed::ParsedRelease;
pub use quality::SourceKind;
pub use season_episode::SeasonSpan;
pub use title_trim::{series_name_of, series_title_of, series_year_of, title_of};

/// Hard cap on accepted input length. Release names in the wild rarely
/// exceed a few hundred bytes; this ceiling is an order of magnitude over
/// any realistic input and bounds memory allocation against pathological
/// or attacker-controlled inputs from indexer HTML / torrent metadata.
pub(crate) const MAX_INPUT_LEN: usize = 4 * 1024;

/// Shared release-group separator. Scene release names glue the trailing
/// group identifier on with a single `-` after the codec/source tokens
/// (`...H.264-NTb`, `...x265-FLUX`). Used by every per-dimension matcher
/// that needs to ignore a trailing `-GROUP` when checking a token.
pub(crate) const GROUP_SEPARATOR: char = '-';

/// Parse a release name into the typed dimensions it carries.
///
/// Pure: same input always produces the same output.
///
/// Inputs longer than `MAX_INPUT_LEN` are rejected — the parser returns
/// the default `ParsedRelease` (all `None`, empty episodes vector).
/// Callers should validate at their own trust boundary too.
#[must_use]
pub fn parse(input: &str) -> ParsedRelease {
    if input.len() > MAX_INPUT_LEN {
        return ParsedRelease::default();
    }
    let tokens = normalise::tokenise(input);
    let se = season_episode::extract(&tokens);
    let year = year::extract(&tokens);

    ParsedRelease {
        resolution: resolution::extract(&tokens),
        source: source::extract(&tokens),
        audio_codec: audio_codec::extract(&tokens),
        bitrate: bitrate::extract(&tokens),
        release_group: group::extract(&tokens),
        year,
        season: se.season,
        episodes: se.episodes,
        language: title_trim::tag_onset(&tokens, year)
            .and_then(|onset| language::extract(&tokens[onset..])),
    }
}

/// The seasons a multi-season or complete-series release name spans.
///
/// A range opens at the season the name's first season marker reads; a
/// complete series is read only from a name that names no season. `None` for a
/// name spanning no seasons or longer than the 4 KiB input limit.
#[must_use]
pub fn season_span_of(input: &str) -> Option<SeasonSpan> {
    if MAX_INPUT_LEN < input.len() {
        return None;
    }
    season_episode::span(&normalise::tokenise(input))
}

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;

    use cider_core::{AudioCodec, Language, ReleaseLanguages, Resolution, Source};

    use super::{MAX_INPUT_LEN, ParsedRelease, parse};

    #[test]
    fn empty_input_yields_default() {
        let r = parse("");
        assert_eq!(None, r.resolution);
        assert_eq!(None, r.source);
        assert_eq!(None, r.year);
        assert!(r.episodes.is_empty());
    }

    #[test]
    fn canonical_tv_release_parses_all_dimensions() {
        let expected = ParsedRelease {
            resolution: Some(Resolution::R720p),
            source: Some(Source::WebDl),
            audio_codec: Some(AudioCodec::Eac3),
            bitrate: None,
            release_group: Some("NTb".to_owned()),
            year: None,
            season: Some(7),
            episodes: vec![8],
            language: None,
        };
        assert_eq!(
            expected,
            parse("The.Rookie.S07E08.Wildfire.720p.AMZN.WEB-DL.DDP5.1.H.264-NTb"),
        );
    }

    #[test]
    fn canonical_movie_release_parses_year_and_codec() {
        let expected = ParsedRelease {
            resolution: Some(Resolution::R2160p),
            source: Some(Source::WebDl),
            audio_codec: Some(AudioCodec::Eac3),
            bitrate: None,
            release_group: Some("FLUX".to_owned()),
            year: Some(2023),
            season: None,
            episodes: Vec::new(),
            language: None,
        };
        assert_eq!(
            expected,
            parse("Oppenheimer.2023.IMAX.2160p.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-FLUX"),
        );
    }

    #[test]
    fn multi_episode_pack_recognised() {
        let expected = ParsedRelease {
            resolution: Some(Resolution::R1080p),
            source: None,
            audio_codec: None,
            bitrate: None,
            release_group: Some("FOO".to_owned()),
            year: None,
            season: Some(3),
            episodes: vec![7, 8],
            language: None,
        };
        assert_eq!(expected, parse("Series.S03E07E08.1080p.WEB-DL-FOO"));
    }

    #[test]
    fn dotted_trailing_codec_music_release_keeps_codec() {
        // A dotted scene name whose final token is the codec must still surface
        // that codec.
        assert_eq!(
            Some(AudioCodec::Flac),
            parse("Artist.Album.2017.FLAC").audio_codec,
        );
        assert_eq!(Some(AudioCodec::Mp3), parse("Some.Album.MP3").audio_codec);
        assert_eq!(Some(AudioCodec::Mp3), parse("Album.MP3").audio_codec);
        assert_eq!(Some(AudioCodec::Aac), parse("Artist.Album.AAC").audio_codec);
        assert_eq!(
            Some(AudioCodec::Opus),
            parse("Artist.Album.OPUS").audio_codec,
        );
    }

    #[test]
    fn a_codec_glued_to_a_comma_in_a_bracket_group_is_read() {
        for (title, codec) in [
            (
                "Massive Attack - Mezzanine (1998) [MP3, 320 kbps]",
                AudioCodec::Mp3,
            ),
            ("Bonobo - Migration (2017) [FLAC, 24-96]", AudioCodec::Flac),
            ("Bonobo - Migration (2017) (Web, AAC, 256)", AudioCodec::Aac),
        ] {
            assert_eq!(Some(codec), parse(title).audio_codec, "{title}");
        }
    }

    #[test]
    fn a_dash_joined_scene_music_name_reads_its_format() {
        for title in [
            "Arctic Monkeys-The Car-24BIT-WEB-FLAC-2022-YumYum",
            "Beastie Boys - Ill Communication (1994)(flac 24Bits)",
        ] {
            assert_eq!(Some(AudioCodec::Flac), parse(title).audio_codec, "{title}");
        }
    }

    #[test]
    fn a_title_word_next_to_a_comma_or_paren_is_not_a_format() {
        for title in [
            "Planet of the Ape, Vol. 2 (2001) [FLAC]",
            "Artist - Album (Ape Remix) (2001) [FLAC]",
        ] {
            let parsed = parse(title);
            assert_eq!(
                "Some(Flac) Flac",
                format!("{:?} {:?}", parsed.audio_codec, parsed.quality_tier()),
                "{title}: the title word Ape is not the APE format",
            );
        }
    }

    #[test]
    fn a_title_naming_an_importable_format_beside_an_unimportable_one_is_the_importable_one() {
        for title in [
            "Miles Davis - Kind of Blue (1959) [DSD128 to FLAC 24-352.8]",
            "Miles Davis - Kind of Blue (1959) [APE + FLAC]",
        ] {
            assert_eq!(
                Some(AudioCodec::Flac),
                parse(title).audio_codec,
                "{title}: the copy holds FLAC files",
            );
        }
        assert_eq!(
            Some(AudioCodec::Dsd),
            parse("Miles Davis - Kind of Blue (1959) [DSD128]").audio_codec,
            "a title naming only DSD stays DSD",
        );
    }

    #[test]
    fn dotted_trailing_codec_does_not_regress_video_releases() {
        // The existing video shapes — trailing container extension and mid-string
        // codec — must be untouched by the codec-aware extension handling.
        let tv = parse("The.Rookie.S07E08.720p.AMZN.WEB-DL.DDP5.1.H.264-NTb.mkv");
        assert_eq!(Some(AudioCodec::Eac3), tv.audio_codec);
        assert_eq!(Some(7), tv.season);
    }

    #[test]
    fn oversized_input_returns_default() {
        let huge = "A".repeat(MAX_INPUT_LEN + 1);
        assert_eq!(ParsedRelease::default(), parse(&huge));
    }

    #[test]
    fn pathological_episode_range_rejected() {
        // S01E0-E9999 would otherwise expand into 10 000 episode entries.
        let r = parse("Show.S01E0-E9999.1080p.WEB-DL-FOO");
        assert!(r.episodes.is_empty(), "oversized range must be rejected");
    }

    #[test]
    fn pathological_episode_repetition_rejected() {
        // 600 × "E1" exceeds MAX_EPISODES_PER_TOKEN.
        let mut token = String::from("S01");
        for _ in 0..600 {
            token.push_str("E1");
        }
        let r = parse(&token);
        assert!(
            r.episodes.is_empty(),
            "excessive episode-repetition must be rejected",
        );
    }

    #[test]
    fn rutracker_bracket_movie_parses_quality_dimensions() {
        // Real RuTracker movie title shape: quality lives inside a
        // comma-separated bracket group. The dimension extractors trim the
        // bracket/comma edges off each token so `1080p]` and `[2024,` still
        // match, without collapsing brackets globally (which would break the
        // scene `-[GROUP]` convention).
        let r = parse("Deadpool & Wolverine [2024, WEB-DL 1080p] Dub (MovieDalen)");
        assert_eq!(Some(Resolution::R1080p), r.resolution);
        assert_eq!(Some(Source::WebDl), r.source);
        assert_eq!(Some(2024), r.year);
    }

    #[test]
    fn rutracker_bracket_bdremux_2160p_parses() {
        let r = parse("Deadpool & Wolverine [2024, UHD BDRemux 2160p, HDR10, Dolby Vision]");
        assert_eq!(Some(Resolution::R2160p), r.resolution);
        assert_eq!(Some(Source::BluRayRemux), r.source);
        assert_eq!(Some(2024), r.year);
    }

    #[test]
    fn bracketed_scene_group_survives_edge_trimming() {
        // Regression guard: the edge-trim must not disturb the scene
        // `-[GROUP]` release-group convention (that lives in the group
        // extractor, not the edge-trim path).
        let r = parse("The.Legend.of.Aang.2026.WEBRip.1080p.H264-[LEAK]");
        assert_eq!(Some(Resolution::R1080p), r.resolution);
        assert_eq!(Some("LEAK".to_owned()), r.release_group);
    }

    #[test]
    fn hyphen_glued_resolution_ahead_of_size_and_group_parses() {
        // Real unmatched sample: the resolution, a file size and the group
        // share one hyphen-glued run. The resolution must surface while the
        // group is still read off the run's `-YIFY` tail.
        let expected = ParsedRelease {
            resolution: Some(Resolution::R720p),
            release_group: Some("YIFY".to_owned()),
            year: Some(2001),
            ..ParsedRelease::default()
        };
        assert_eq!(
            expected,
            parse("Harry Potter and the Philosophers Stone (2001) 720p-550MB-YIFY"),
        );
    }

    #[test]
    fn bracket_glued_year_and_source_parse() {
        // Real unmatched sample: `[2001]DVDRIP` glues the year and the
        // source onto the alternate-title bracket, so neither surfaced.
        let expected = ParsedRelease {
            source: Some(Source::DvdRip),
            release_group: Some("DUQA".to_owned()),
            year: Some(2001),
            language: Some(ReleaseLanguages {
                audio: BTreeSet::from([Language::English]),
                ..ReleaseLanguages::default()
            }),
            ..ParsedRelease::default()
        };
        assert_eq!(
            expected,
            parse("Formula 51 [The 51st State][2001]DVDRIP.XVID.[Eng]-DUQA"),
        );
    }

    #[test]
    fn hyphen_glued_source_and_codec_split_ahead_of_the_group_tail() {
        let expected = ParsedRelease {
            source: Some(Source::DvdRip),
            release_group: Some("GRP".to_owned()),
            year: Some(2003),
            ..ParsedRelease::default()
        };
        assert_eq!(expected, parse("Some.Movie.2003.DVDRip-XviD-GRP"));
    }

    #[test]
    fn hyphenated_source_spellings_stay_whole() {
        let expected = ParsedRelease {
            resolution: Some(Resolution::R1080p),
            source: Some(Source::WebDl),
            release_group: Some("NTb".to_owned()),
            season: Some(1),
            episodes: vec![1],
            ..ParsedRelease::default()
        };
        assert_eq!(expected, parse("Show.S01E01.1080p.WEB-DL.x264-NTb"));
        let glued_web_dl = ParsedRelease {
            resolution: Some(Resolution::R1080p),
            source: Some(Source::WebDl),
            release_group: Some("NTb".to_owned()),
            year: Some(2020),
            ..ParsedRelease::default()
        };
        assert_eq!(glued_web_dl, parse("Some.Movie.2020.1080p-WEB-DL-x264-NTb"));
        let glued_blu_ray = ParsedRelease {
            resolution: Some(Resolution::R720p),
            source: Some(Source::BluRay),
            release_group: Some("GRP".to_owned()),
            year: Some(2020),
            ..ParsedRelease::default()
        };
        assert_eq!(
            glued_blu_ray,
            parse("Some.Movie.2020.720p-Blu-Ray-x264-GRP")
        );
    }

    #[test]
    fn hyphenated_title_words_do_not_split() {
        let spider_man = ParsedRelease {
            resolution: Some(Resolution::R1080p),
            source: Some(Source::BluRay),
            release_group: Some("GRP".to_owned()),
            year: Some(2002),
            ..ParsedRelease::default()
        };
        assert_eq!(spider_man, parse("Spider-Man.2002.1080p.BluRay.x264-GRP"));
        let x_men = ParsedRelease {
            resolution: Some(Resolution::R720p),
            source: Some(Source::BluRay),
            release_group: Some("GRP".to_owned()),
            year: Some(2000),
            ..ParsedRelease::default()
        };
        assert_eq!(x_men, parse("X-Men.2000.720p.BluRay.x264-GRP"));
    }

    #[test]
    fn a_long_hyphen_glued_run_parses() {
        // Hostile input at the length cap: about 800 glued hyphens still
        // parse and read the first tag.
        let run = "720p-".repeat(MAX_INPUT_LEN / 5);
        let first_tag_only = ParsedRelease {
            resolution: Some(Resolution::R720p),
            ..ParsedRelease::default()
        };
        assert_eq!(first_tag_only, parse(&run));
    }

    #[test]
    fn a_short_tag_word_inside_a_hyphenated_title_is_not_a_source() {
        // `Cam` is also the `CAM` source tag; read as one it would outrank the
        // real source, which comes later in the name.
        let cam_girl = ParsedRelease {
            resolution: Some(Resolution::R720p),
            source: Some(Source::WebRip),
            release_group: Some("GRP".to_owned()),
            year: Some(2019),
            ..ParsedRelease::default()
        };
        assert_eq!(
            cam_girl,
            parse("The.Cam-Girl-Diaries.2019.720p.WEBRip.x264-GRP")
        );
    }

    #[test]
    fn residual_a_short_tag_title_word_glued_to_a_quality_tag_is_the_source() {
        // Accepted residual (normalise module doc): `4K` qualifies, so
        // `Cam-4K-Show` splits and the title word `Cam` is read as the source
        // ahead of the real `WEBRip`.
        let cam_4k = ParsedRelease {
            resolution: Some(Resolution::R720p),
            source: Some(Source::Cam),
            release_group: Some("GRP".to_owned()),
            year: Some(2019),
            ..ParsedRelease::default()
        };
        assert_eq!(cam_4k, parse("The.Cam-4K-Show.2019.720p.WEBRip.x264-GRP"));
    }

    #[test]
    fn a_quality_named_group_is_still_read_from_the_scene_tail() {
        let codec_tail = ParsedRelease {
            resolution: Some(Resolution::R1080p),
            source: Some(Source::BluRay),
            release_group: Some("DVD".to_owned()),
            year: Some(2021),
            ..ParsedRelease::default()
        };
        assert_eq!(codec_tail, parse("Some.Movie.2021.1080p.BluRay.x264-DVD"));
        // The run's final hyphen always glues the group on, so `BluRay-HDTV`
        // stays whole: `HDTV` is the group and `BluRay` is not read as the
        // source either (the source extractor does not strip a `-GROUP` tail).
        let glued_tail = ParsedRelease {
            resolution: Some(Resolution::R720p),
            release_group: Some("HDTV".to_owned()),
            year: Some(2021),
            ..ParsedRelease::default()
        };
        assert_eq!(glued_tail, parse("Some.Movie.2021.720p-BluRay-HDTV"));
    }
}
