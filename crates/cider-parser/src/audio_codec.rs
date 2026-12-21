//! Audio-codec extractor.
//!
//! Order of precedence: a more specific codec wins over a more general
//! one. `TrueHD` and `DTS-HD MA` are recognised; `DD` and `DDP` map
//! to `Ac3` and `Eac3` respectively.

use cider_core::AudioCodec;

use crate::{GROUP_SEPARATOR, normalise};

pub const T_MP3: &str = "MP3";
// The tokeniser keeps a group's punctuation on its tokens: `[24.44 FLAC]` gives
// `FLAC]`, `[MP3, 320]` gives `[MP3,`.
pub const OPENING_BRACKETS: &[char] = &['[', '(', '{'];
pub const CLOSING_BRACKETS: &[char] = &[']', ')', '}'];

const T_DDP: &str = "DDP";
const T_EAC3_SOLID: &str = "EAC3";
const T_E_AC_3: &str = "E-AC-3";
const T_DD: &str = "DD";
const T_AC3: &str = "AC3";
const T_AC_DASH_3: &str = "AC-3";
const T_DTS_HD: &str = "DTS-HD";
const T_DTSHD: &str = "DTSHD";
const T_DTS_X: &str = "DTS-X";
const T_DTSX_SOLID: &str = "DTSX";
const T_DTS_X_COLON: &str = "DTS:X";
const T_DTS: &str = "DTS";
const T_TRUEHD: &str = "TrueHD";
const T_TRUE_HD: &str = "TRUE-HD";
const T_ATMOS: &str = "ATMOS";
const T_FLAC: &str = "FLAC";
const T_AAC: &str = "AAC";
const T_AAC2: &str = "AAC2";
const T_OPUS: &str = "OPUS";
const T_PCM: &str = "PCM";
const T_LPCM: &str = "LPCM";
const T_HD: &str = "HD";
const T_MA: &str = "MA";
const T_X: &str = "X";
const T_ALAC: &str = "ALAC";
const T_WAVPACK: &str = "WavPack";
const T_VORBIS: &str = "Vorbis";
const T_DSD: &str = "DSD";

// Format names that double as title words (`Planet of the Ape`) count only as a
// whole technical-tag item: a bracket group of their own (`[APE]`) or one item
// of a comma list inside a bracket group (`(WAV, 16-44)`).
const TAG_ITEM_ONLY: &[(&str, AudioCodec)] = &[
    ("APE", AudioCodec::Ape),
    ("WV", AudioCodec::WavPack),
    ("WAV", AudioCodec::Pcm),
    ("OGG", AudioCodec::Vorbis),
    ("DSD", AudioCodec::Dsd),
    ("DSF", AudioCodec::Dsd),
    ("DFF", AudioCodec::Dsd),
    ("AIFF", AudioCodec::Aiff),
    ("AIF", AudioCodec::Aiff),
];

// Read inside a word joined by dashes or brackets (`Car-24BIT-WEB-FLAC-2022-YumYum`,
// `(1994)(flac`); `OPUS` stays out, being a title word too (`Magnum-Opus`).
const GLUED_FORMATS: &[(&str, AudioCodec)] = &[
    (T_FLAC, AudioCodec::Flac),
    (T_MP3, AudioCodec::Mp3),
    (T_ALAC, AudioCodec::Alac),
    (T_AAC, AudioCodec::Aac),
];

const LIST_SEPARATOR: char = ',';

/// The codec the release names: the first one cider can import, else the
/// first named. Recognises both solid (`DDP`, `EAC3`) and dashed (`E-AC-3`,
/// `DTS-HD`) forms, plus the multi-token `DTS HD MA` split-on-dash style.
#[must_use]
pub fn extract(tokens: &[String]) -> Option<AudioCodec> {
    let items = tag_items(tokens);
    let named: Vec<AudioCodec> = (0..tokens.len())
        .filter_map(|idx| codec_at(tokens, idx, items[idx]))
        .collect();
    named
        .iter()
        .copied()
        .find(|codec| !codec.is_unimportable_music_format())
        .or_else(|| named.first().copied())
}

fn codec_at(tokens: &[String], idx: usize, tag_item: bool) -> Option<AudioCodec> {
    let unwrapped = trim_brackets(&tokens[idx]);
    // Canonical codec tokens that carry their own dashes — these must not
    // have their dashes mistaken for a `-GROUP` separator.
    let token = if preserves_internal_dashes(unwrapped) {
        unwrapped
    } else {
        trim_trailing_group(strip_trailing_digits(unwrapped))
    };
    let next1 = tokens
        .get(idx + 1)
        .map(String::as_str)
        .map(canonicalize_next);
    let next2 = tokens
        .get(idx + 2)
        .map(String::as_str)
        .map(canonicalize_next);
    match_at(token, next1, next2)
        .or_else(|| music_format(token))
        .or_else(|| tag_item.then(|| tag_item_music_format(token)).flatten())
        .or_else(|| glued_music_format(unwrapped))
}

fn tag_items(tokens: &[String]) -> Vec<bool> {
    let mut depth = 0_usize;
    let mut after_comma = false;
    tokens
        .iter()
        .map(|raw| {
            let opens = raw.starts_with(OPENING_BRACKETS);
            let closes = raw
                .trim_end_matches(LIST_SEPARATOR)
                .ends_with(CLOSING_BRACKETS);
            let in_group = opens || 0 < depth;
            let starts_item = opens || after_comma;
            let ends_item = closes || raw.ends_with(LIST_SEPARATOR);
            if opens && !closes {
                depth += 1;
            } else if closes && !opens {
                depth = depth.saturating_sub(1);
            }
            after_comma = raw.ends_with(LIST_SEPARATOR);
            in_group && starts_item && ends_item
        })
        .collect()
}

fn trim_trailing_group(token: &str) -> &str {
    token.split(GROUP_SEPARATOR).next().unwrap_or(token)
}

fn trim_brackets(token: &str) -> &str {
    token.trim_matches(|c: char| {
        OPENING_BRACKETS.contains(&c) || CLOSING_BRACKETS.contains(&c) || c == LIST_SEPARATOR
    })
}

const PRESERVED_DASHED_CODECS: &[&str] = &["DTS-HD", "DTS-X", "AC-3", "E-AC-3", "DTS:X"];

fn preserves_internal_dashes(token: &str) -> bool {
    PRESERVED_DASHED_CODECS
        .iter()
        .any(|c| token.eq_ignore_ascii_case(c))
}

fn canonicalize_next(token: &str) -> &str {
    let unwrapped = trim_brackets(token);
    if preserves_internal_dashes(unwrapped) {
        unwrapped
    } else {
        trim_trailing_group(unwrapped)
    }
}

// Strip trailing digits ONLY for the narrow set of codecs whose scene form glues a channel-count digit onto the codec name (`DDP5` → `DDP`, `DD2` → `DD`).
fn strip_trailing_digits(token: &str) -> &str {
    let bytes = token.as_bytes();
    let mut cut = bytes.len();
    while cut > 0 && bytes[cut - 1].is_ascii_digit() {
        cut -= 1;
    }
    let has_trimmable_suffix = cut > 0 && cut < bytes.len();
    let prefix = &token[..cut];
    let is_glued_channel_codec = has_trimmable_suffix
        && (prefix.eq_ignore_ascii_case(T_DDP) || prefix.eq_ignore_ascii_case(T_DD));
    if is_glued_channel_codec {
        prefix
    } else {
        token
    }
}

fn match_at(token: &str, next1: Option<&str>, next2: Option<&str>) -> Option<AudioCodec> {
    if eq_ci(token, T_DDP) || eq_ci(token, T_EAC3_SOLID) || eq_ci(token, T_E_AC_3) {
        Some(AudioCodec::Eac3)
    } else if eq_ci(token, T_DTS) && next1.is_some_and(|n| eq_ci(n, T_HD)) {
        if next2.is_some_and(|n| eq_ci(n, T_MA)) {
            Some(AudioCodec::DtsHdMa)
        } else {
            Some(AudioCodec::DtsHd)
        }
    } else if eq_ci(token, T_DTS_HD) || eq_ci(token, T_DTSHD) {
        if next1.is_some_and(|n| eq_ci(n, T_MA)) {
            Some(AudioCodec::DtsHdMa)
        } else {
            Some(AudioCodec::DtsHd)
        }
    } else if eq_ci(token, T_DTS_X)
        || eq_ci(token, T_DTSX_SOLID)
        || eq_ci(token, T_DTS_X_COLON)
        || (eq_ci(token, T_DTS) && next1.is_some_and(|n| eq_ci(n, T_X)))
    {
        Some(AudioCodec::DtsX)
    } else if eq_ci(token, T_DTS) {
        Some(AudioCodec::Dts)
    } else if eq_ci(token, T_TRUEHD) || eq_ci(token, T_TRUE_HD) {
        Some(AudioCodec::TrueHd)
    } else if eq_ci(token, T_ATMOS) {
        Some(AudioCodec::Atmos)
    } else if eq_ci(token, T_FLAC) {
        Some(AudioCodec::Flac)
    } else if eq_ci(token, T_MP3) {
        Some(AudioCodec::Mp3)
    } else if eq_ci(token, T_AAC) || eq_ci(token, T_AAC2) {
        Some(AudioCodec::Aac)
    } else if eq_ci(token, T_OPUS) {
        Some(AudioCodec::Opus)
    } else if eq_ci(token, T_PCM) || eq_ci(token, T_LPCM) {
        Some(AudioCodec::Pcm)
    } else if eq_ci(token, T_DD) || eq_ci(token, T_AC3) || eq_ci(token, T_AC_DASH_3) {
        Some(AudioCodec::Ac3)
    } else {
        None
    }
}

// The music format names no title word spells: `ALAC`, `WavPack`, `Vorbis`,
// and a DSD rate such as `DSD64`.
fn music_format(token: &str) -> Option<AudioCodec> {
    if eq_ci(token, T_ALAC) {
        Some(AudioCodec::Alac)
    } else if eq_ci(token, T_WAVPACK) {
        Some(AudioCodec::WavPack)
    } else if eq_ci(token, T_VORBIS) {
        Some(AudioCodec::Vorbis)
    } else {
        let rate = token
            .split_at_checked(T_DSD.len())
            .filter(|(prefix, _)| eq_ci(prefix, T_DSD))
            .map(|(_, digits)| digits);
        rate.is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .then_some(AudioCodec::Dsd)
    }
}

fn tag_item_music_format(token: &str) -> Option<AudioCodec> {
    TAG_ITEM_ONLY
        .iter()
        .find(|(name, _)| eq_ci(token, name))
        .map(|(_, codec)| *codec)
}

fn glued_music_format(token: &str) -> Option<AudioCodec> {
    normalise::glued_parts(token).find_map(|part| {
        GLUED_FORMATS
            .iter()
            .find(|(name, _)| eq_ci(part, name))
            .map(|(_, codec)| *codec)
    })
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod test {
    use super::extract;
    use cider_core::AudioCodec;

    fn toks(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn matches_eac3_variants() {
        assert_eq!(Some(AudioCodec::Eac3), extract(&toks(&["DDP"])));
        assert_eq!(Some(AudioCodec::Eac3), extract(&toks(&["DDP5"])));
        assert_eq!(Some(AudioCodec::Eac3), extract(&toks(&["EAC3"])));
        assert_eq!(Some(AudioCodec::Eac3), extract(&toks(&["E-AC-3"])));
    }

    #[test]
    fn matches_ac3_and_dd() {
        assert_eq!(Some(AudioCodec::Ac3), extract(&toks(&["AC3"])));
        assert_eq!(Some(AudioCodec::Ac3), extract(&toks(&["AC-3"])));
        assert_eq!(Some(AudioCodec::Ac3), extract(&toks(&["DD"])));
    }

    #[test]
    fn matches_dts_family() {
        assert_eq!(Some(AudioCodec::Dts), extract(&toks(&["DTS"])));
        assert_eq!(Some(AudioCodec::DtsHd), extract(&toks(&["DTS-HD"])));
        assert_eq!(Some(AudioCodec::DtsHd), extract(&toks(&["DTS", "HD"])));
        assert_eq!(
            Some(AudioCodec::DtsHdMa),
            extract(&toks(&["DTS", "HD", "MA"])),
        );
        assert_eq!(Some(AudioCodec::DtsX), extract(&toks(&["DTS-X"])));
        assert_eq!(Some(AudioCodec::DtsX), extract(&toks(&["DTS:X"])));
    }

    #[test]
    fn matches_truehd_and_atmos() {
        assert_eq!(Some(AudioCodec::TrueHd), extract(&toks(&["TrueHD"])));
        assert_eq!(Some(AudioCodec::Atmos), extract(&toks(&["Atmos"])));
    }

    #[test]
    fn matches_flac_mp3_aac_opus_pcm() {
        assert_eq!(Some(AudioCodec::Flac), extract(&toks(&["FLAC"])));
        assert_eq!(Some(AudioCodec::Mp3), extract(&toks(&["MP3"])));
        assert_eq!(Some(AudioCodec::Aac), extract(&toks(&["AAC"])));
        assert_eq!(Some(AudioCodec::Aac), extract(&toks(&["AAC2"])));
        assert_eq!(Some(AudioCodec::Opus), extract(&toks(&["OPUS"])));
        assert_eq!(Some(AudioCodec::Pcm), extract(&toks(&["PCM"])));
        assert_eq!(Some(AudioCodec::Pcm), extract(&toks(&["LPCM"])));
    }

    #[test]
    fn group_suffix_does_not_block_match() {
        assert_eq!(Some(AudioCodec::Atmos), extract(&toks(&["Atmos-FLUX"])));
    }

    #[test]
    fn bracket_wrapped_codec_matches() {
        // Music release titles wrap the codec in brackets/parens that the
        // tokeniser keeps on the token (`[24.44 FLAC]` → token `FLAC]`). The
        // codec must still classify, or the release scores as unclassified.
        assert_eq!(Some(AudioCodec::Flac), extract(&toks(&["FLAC]"])));
        assert_eq!(Some(AudioCodec::Flac), extract(&toks(&["[FLAC]"])));
        assert_eq!(Some(AudioCodec::Mp3), extract(&toks(&["(MP3)"])));
    }

    #[test]
    fn a_comma_glued_codec_matches() {
        assert_eq!(Some(AudioCodec::Mp3), extract(&toks(&["[MP3,", "320]"])));
        assert_eq!(
            Some(AudioCodec::Aac),
            extract(&toks(&["Web,", "AAC,", "256"]))
        );
    }

    #[test]
    fn music_format_names_match() {
        for (token, codec) in [
            ("ALAC", AudioCodec::Alac),
            ("WavPack", AudioCodec::WavPack),
            ("vorbis", AudioCodec::Vorbis),
            ("DSD64", AudioCodec::Dsd),
            ("[APE]", AudioCodec::Ape),
            ("(WV)", AudioCodec::WavPack),
            ("[WAV,", AudioCodec::Pcm),
            ("[OGG]", AudioCodec::Vorbis),
            ("[DSD]", AudioCodec::Dsd),
            ("[DSF]", AudioCodec::Dsd),
            ("[AIFF]", AudioCodec::Aiff),
        ] {
            assert_eq!(Some(codec), extract(&toks(&[token])), "{token}");
        }
    }

    #[test]
    fn a_format_name_is_read_only_as_a_whole_tag_item() {
        assert_eq!(
            [Some(AudioCodec::Ape), None, None, None],
            [
                extract(&toks(&["[Web,", "APE,", "16-44]"])),
                extract(&toks(&["(Ape", "Remix)"])),
                extract(&toks(&["Planet", "of", "the", "Ape,", "Vol"])),
                extract(&toks(&["[24bit", "APE]"])),
            ],
        );
    }

    #[test]
    fn an_importable_codec_wins_over_an_unimportable_one_named_first() {
        assert_eq!(
            [Some(AudioCodec::Flac), Some(AudioCodec::Dsd)],
            [
                extract(&toks(&["[DSD128", "to", "FLAC", "24-352.8]"])),
                extract(&toks(&["[DSD128]"])),
            ],
        );
    }

    #[test]
    fn a_format_name_that_is_also_a_word_needs_its_brackets() {
        for word in ["Ape", "Wav", "Ogg", "DSD", "Aiff", "WV", "DSDX"] {
            assert_eq!(None, extract(&toks(&[word])), "{word}");
        }
    }

    #[test]
    fn a_format_joined_with_dashes_or_brackets_is_read() {
        assert_eq!(
            [
                Some(AudioCodec::Flac),
                Some(AudioCodec::Flac),
                Some(AudioCodec::Flac),
                Some(AudioCodec::Mp3),
                Some(AudioCodec::Alac),
                Some(AudioCodec::Aac),
                None,
                None,
            ],
            [
                extract(&toks(&["Car-24BIT-WEB-FLAC-2022-YumYum"])),
                extract(&toks(&["(1994)(flac", "24Bits)"])),
                extract(&toks(&["Light-CD-FLAC-2017-RiBS"])),
                extract(&toks(&["MP3@320kbps"])),
                extract(&toks(&["Album-WEB-ALAC-2020-GRP"])),
                extract(&toks(&["Album-WEB-AAC-2020-GRP"])),
                extract(&toks(&["Ape-Escape"])),
                extract(&toks(&["Magnum-Opus-2001"])),
            ],
        );
    }

    #[test]
    fn case_insensitive() {
        assert_eq!(Some(AudioCodec::Eac3), extract(&toks(&["ddp"])));
        assert_eq!(Some(AudioCodec::Dts), extract(&toks(&["dts"])));
    }

    #[test]
    fn returns_none_when_nothing_matches() {
        assert_eq!(None, extract(&toks(&["just", "a", "title"])));
    }
}
