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
mod test;
