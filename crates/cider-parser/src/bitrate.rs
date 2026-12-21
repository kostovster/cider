use std::num::NonZeroU32;

use crate::{audio_codec, normalise, title_trim};

const MPEG_LAYER3_BITRATES_KBPS: [u32; 14] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const VBR_WORD: &str = "VBR";
const LAME_PRESET_PREFIX: u8 = b'V';
const UNIT_WORDS: [&str; 3] = ["kbps", "kbit", "kbits"];
const GLUED_K: &str = "k";

/// An audio bitrate a release name states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatedBitrate {
    /// A constant rate in kbit/s.
    Kbps(NonZeroU32),
    /// A variable rate: `VBR`, a LAME preset or a range of rates.
    Variable,
}

#[derive(Clone, Copy)]
struct Part<'token> {
    word: usize,
    text: &'token str,
}

/// The bitrate the tokens state, a variable one first.
pub fn extract(tokens: &[String]) -> Option<StatedBitrate> {
    let parts: Vec<Part<'_>> = tokens
        .iter()
        .filter(|token| !title_trim::is_separator_token(token))
        .enumerate()
        .flat_map(|(word, token)| {
            normalise::glued_parts(token).map(move |text| Part { word, text })
        })
        .collect();
    let variable = tokens.iter().any(|token| is_bracketed_preset(token))
        || (0..parts.len()).any(|at| states_variable(&parts, at));
    if variable {
        Some(StatedBitrate::Variable)
    } else {
        (0..parts.len())
            .find_map(|at| constant_at(&parts, at))
            .map(StatedBitrate::Kbps)
    }
}

fn states_variable(parts: &[Part<'_>], at: usize) -> bool {
    debug_assert!(
        at < parts.len(),
        "states_variable takes an index into parts"
    );
    let text = parts[at].text;
    text.eq_ignore_ascii_case(VBR_WORD)
        || (is_lame_preset(text)
            && previous(parts, at).is_some_and(|before| {
                before.eq_ignore_ascii_case(audio_codec::T_MP3)
                    || before.eq_ignore_ascii_case(VBR_WORD)
            }))
        || opens_a_range(parts, at)
}

fn opens_a_range(parts: &[Part<'_>], at: usize) -> bool {
    debug_assert!(at < parts.len(), "opens_a_range takes an index into parts");
    let word = parts[at].word;
    let in_word = |index: usize| parts.get(index).is_some_and(|part| part.word == word);
    let starts_word = at.checked_sub(1).is_none_or(|before| !in_word(before));
    let ends_in_a_unit = |upper: &str| {
        glued_unit(upper).is_some()
            || (number(upper).is_some() && parts.get(at + 2).is_some_and(|part| is_unit(part.text)))
    };
    starts_word
        && in_word(at + 1)
        && !in_word(at + 2)
        && number(parts[at].text).is_some()
        && ends_in_a_unit(parts[at + 1].text)
}

fn constant_at(parts: &[Part<'_>], at: usize) -> Option<NonZeroU32> {
    debug_assert!(at < parts.len(), "constant_at takes an index into parts");
    let text = parts[at].text;
    let after_mp3 =
        previous(parts, at).is_some_and(|before| before.eq_ignore_ascii_case(audio_codec::T_MP3));
    let before_unit = parts.get(at + 1).is_some_and(|part| is_unit(part.text));
    let kbps = glued_unit(text)
        .or_else(|| number(text).filter(|_| before_unit))
        .or_else(|| glued_k(text).filter(|kbps| is_mpeg_layer3(*kbps)))
        .or_else(|| number(text).filter(|kbps| after_mp3 && is_mpeg_layer3(*kbps)));
    kbps.and_then(NonZeroU32::new)
}

fn previous<'token>(parts: &[Part<'token>], at: usize) -> Option<&'token str> {
    at.checked_sub(1)
        .and_then(|before| parts.get(before))
        .map(|part| part.text)
}

fn is_bracketed_preset(token: &str) -> bool {
    token.starts_with(audio_codec::OPENING_BRACKETS)
        && token.ends_with(audio_codec::CLOSING_BRACKETS)
        && is_lame_preset(normalise::trim_bracket_edges(token))
}

fn is_lame_preset(text: &str) -> bool {
    matches!(
        text.as_bytes(),
        [prefix, digit] if prefix.eq_ignore_ascii_case(&LAME_PRESET_PREFIX) && digit.is_ascii_digit()
    )
}

fn is_unit(text: &str) -> bool {
    UNIT_WORDS
        .iter()
        .any(|unit| text.eq_ignore_ascii_case(unit))
}

fn glued_unit(text: &str) -> Option<u32> {
    UNIT_WORDS
        .iter()
        .find_map(|unit| strip_suffix_ignoring_case(text, unit).and_then(number))
}

fn glued_k(text: &str) -> Option<u32> {
    strip_suffix_ignoring_case(text, GLUED_K).and_then(number)
}

fn strip_suffix_ignoring_case<'text>(text: &'text str, suffix: &str) -> Option<&'text str> {
    text.len()
        .checked_sub(suffix.len())
        .and_then(|cut| text.split_at_checked(cut))
        .filter(|(_, tail)| tail.eq_ignore_ascii_case(suffix))
        .map(|(head, _)| head)
}

fn number(text: &str) -> Option<u32> {
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn is_mpeg_layer3(kbps: u32) -> bool {
    MPEG_LAYER3_BITRATES_KBPS.contains(&kbps)
}

#[cfg(test)]
mod test {
    use std::num::NonZeroU32;

    use super::{StatedBitrate, extract};
    use crate::normalise::tokenise;

    fn kbps(rate: u32) -> Option<StatedBitrate> {
        NonZeroU32::new(rate).map(StatedBitrate::Kbps)
    }

    fn read(name: &str) -> Option<StatedBitrate> {
        extract(&tokenise(name))
    }

    #[test]
    fn reads_a_rate_with_its_unit_and_a_bare_mp3_rate() {
        for (name, rate) in [
            ("Album [256kbps]", 256),
            ("Album [MP3, 192 kbps]", 192),
            ("Album 128 Kbit", 128),
            ("Album 96kbits", 96),
            ("Album 256k", 256),
            ("Album MP3@320kbps", 320),
            ("Album [MP3 160]", 160),
            ("Album-MP3-128-2001-GRP", 128),
            ("Album 999kbps", 999),
        ] {
            assert_eq!(kbps(rate), read(name), "{name}");
        }
    }

    #[test]
    fn variable_markers_win_over_a_number() {
        for name in [
            "Album MP3 VBR 192-320 kbps",
            "Album [MP3 V0]",
            "6th Borough Project - Find Your Rhythm - 2017 (WEB - MP3 - V0)",
            "Album [MP3, 192-320 kbps]",
            "Artist - Album (2010) [192-320kbps]",
            "Artist - Album (2010) [MP3 192-320kbps]",
            "Album 320kbps (VBR V2)",
            "Album (2012) [V0]",
            "Album MP3-V2",
            "Album vbr",
        ] {
            assert_eq!(Some(StatedBitrate::Variable), read(name), "{name}");
        }
    }

    #[test]
    fn a_title_word_a_sample_rate_or_a_year_is_no_rate() {
        for name in [
            "Robot V2 (2020)",
            "Album [FLAC 24-192]",
            "Album 24-192kHz",
            "Album 192kHz",
            "Album MP3 2001",
            "Movie 2160p 4K",
            "Album 0kbps",
            "Album [V0 Remix Edition]",
            "Album 16-44 FLAC 999",
            "Album 99999999999kbps",
            "Album Ükbps",
        ] {
            assert_eq!(None, read(name), "{name}");
        }
    }
}
