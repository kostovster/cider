//! Directory-aware library-name parsing mode.
//!
//! A pure, no-I/O parser over the path chain below a root folder. It recovers
//! the title/season/artist dimensions a post-import library layout carries in
//! its parent directories — the dimension the release-name [`crate::parse`]
//! discards by construction. Additive to and distinct from `parse`.

use cider_core::MediaType;

use crate::{ParsedRelease, normalise, season_episode, title_trim, year};

const FORMAT_WORDS: &[&str] = &[
    "24-192", "24-44,1", "24bit", "2lp", "320", "44.1khz", "flac", "hd", "hi-res", "lp", "web",
];
const OPENING_BRACKETS: [char; 2] = ['(', '['];
const CLOSING_BRACKETS: [char; 2] = [')', ']'];
const BRACE_OPEN: char = '{';
const BRACE_CLOSE: char = '}';
const PAREN_OPEN: char = '(';
const PAREN_CLOSE: char = ')';
const COLLABORATOR_JOINERS: &[&str] = &["&", "x", "and", "feat."];
const SCENE_ARTIST_BREAK: &str = "--";
const SCENE_FIELD_BREAK: char = '-';
const SCENE_WORD_BREAK: char = '_';
const WORD_BREAK: &str = " ";
const SIDE_WORD: &str = "side";
const SIDE_LETTER_LEN: usize = 1;
// The folders a part is stepped over only while they stay above it: a movie's title folder,
// a track's artist and album folders.
const MOVIE_FOLDERS_ABOVE_PART: usize = 1;
const MUSIC_FOLDERS_ABOVE_PART: usize = 2;

/// The season and episodes a TV file names, at least one episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeNumbers {
    season: u16,
    episodes: Vec<u16>,
}

impl EpisodeNumbers {
    /// The `episodes` of `season`; `None` when there are none.
    #[must_use]
    pub fn new(season: u16, episodes: Vec<u16>) -> Option<Self> {
        (!episodes.is_empty()).then_some(Self { season, episodes })
    }

    /// The one `episode` of `season`.
    #[must_use]
    pub fn one(season: u16, episode: u16) -> Self {
        Self {
            season,
            episodes: vec![episode],
        }
    }

    #[must_use]
    pub const fn season(&self) -> u16 {
        self.season
    }

    /// The episodes in the name's order; never empty.
    #[must_use]
    pub fn episodes(&self) -> &[u16] {
        &self.episodes
    }
}

/// Directory-aware library-name parse output. Pure, no I/O.
///
/// The caller supplies the media type (known from the root folder), so each
/// arm carries exactly the fields that type can yield. Absence of an optional
/// dimension is `None`; a name whose *required* fields cannot be recovered
/// yields `None` from [`parse_library_name`] — never a half-populated guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryName {
    /// A movie leaf. `title` is required; `year` is optional (used downstream
    /// for disambiguation when present).
    Movie {
        /// Recovered movie title.
        title: String,
        /// Release year, when the name carries one.
        year: Option<u16>,
    },
    /// A TV episode leaf. `series_title`, `season`, and `episode` are all
    /// required; `episode_title` is optional and never gates adoption.
    Episode {
        /// Recovered series title.
        series_title: String,
        season: u16,
        episode: u16,
        /// Episode title, when the name carries one.
        episode_title: Option<String>,
    },
    /// A music track leaf. `artist` and `album` are both required; `album_year`
    /// and `track_number` are optional.
    Track {
        /// Recovered artist.
        artist: String,
        /// Recovered album.
        album: String,
        /// Album year, when the name carries one.
        album_year: Option<u16>,
        /// Track number, when the name carries one.
        track_number: Option<u16>,
    },
}

struct YearWord {
    at: usize,
    year: u16,
}

struct AlbumFolder {
    title: String,
    leading_year: Option<u16>,
}

struct LeadingYear<'words> {
    year: Option<u16>,
    rest: &'words [&'words str],
}

/// Parse a library-style name from the path `segments` below the matched root
/// folder (e.g. `["Show (2019)", "Season 01", "S01E01 - Title.mkv"]`), directed
/// by the root folder's `media` type.
///
/// Pure: same input always produces the same output; no I/O, no async. Returns `None` when the media type's required fields cannot be
/// recovered — an unparseable name goes straight to review / no-match, never a
/// half-populated guess.
#[must_use]
pub fn parse_library_name(segments: &[&str], media: MediaType) -> Option<LibraryName> {
    let total: usize = segments.iter().map(|s| s.len()).sum();
    if total > crate::MAX_INPUT_LEN {
        return None;
    }
    match media {
        MediaType::Movies => parse_movie(segments),
        MediaType::Tv => parse_episode(segments),
        MediaType::Music => parse_track(segments),
    }
}

/// Whether the folder `name` holds one part of the `media` title above it.
///
/// Every media type reads `disc`, `disk` and `cd` folders (`CD1`, `Disc 2`);
/// music also reads a medium label (Digital Media, Vinyl, Cassette, SACD,
/// Unknown or a disc word) after an optional one- or two-digit size, then a
/// number, alone or followed by a title (`12" Vinyl 02 - Bonus`, `Cassette_2`,
/// `Unknown 01`), and `Side <letter>`. `Volume 1` and `Part 2` are titles.
#[must_use]
pub fn is_part_folder(name: &str, media: MediaType) -> bool {
    cider_core::disc_folder_number(name).is_some()
        || (media == MediaType::Music && is_music_part(name))
}

/// The season and episodes of the TV file at `segments` below its root folder.
///
/// They are its own marker's, every episode kept, else the nearest `Season N`
/// / `Series N` folder's season and its leading number; `None` when it names no
/// episode or no season.
#[must_use]
pub fn library_episode(segments: &[&str]) -> Option<EpisodeNumbers> {
    let (folders, leaf) = match segments {
        [] => return None,
        [only] => (&[][..], *only),
        [_series, between @ .., last] => (between, *last),
    };
    let marked = season_episode::extract(&normalise::tokenise(leaf));
    let season = marked.season.or_else(|| {
        folders
            .iter()
            .rev()
            .find_map(|folder| season_folder(folder))
    })?;
    let episodes = if marked.episodes.is_empty() && marked.season.is_none() {
        track_number_of(leaf).into_iter().collect()
    } else {
        marked.episodes
    };
    EpisodeNumbers::new(season, episodes)
}

fn parse_movie(segments: &[&str]) -> Option<LibraryName> {
    let folder = match segments {
        [] => return None,
        [only] => only,
        [parents @ .., _leaf] => {
            without_parts(parents, MediaType::Movies, MOVIE_FOLDERS_ABOVE_PART).last()?
        }
    };
    let movie = parenthetical_year(folder).map_or_else(
        || scene_movie(folder).unwrap_or_else(|| movie_titled(folder, None)),
        |year| movie_titled(folder, Some(year)),
    );
    matches!(&movie, LibraryName::Movie { title, .. } if !title.is_empty()).then_some(movie)
}

fn movie_titled(folder: &str, year: Option<u16>) -> LibraryName {
    LibraryName::Movie {
        title: titled(folder, year),
        year,
    }
}

// Parts are stepped over only while `keep` folders stay above them, since a
// title can read like a part.
fn without_parts<'segments>(
    mut parents: &'segments [&'segments str],
    media: MediaType,
    keep: usize,
) -> &'segments [&'segments str] {
    while let [above @ .., part] = parents
        && keep <= above.len()
        && is_part_folder(part, media)
    {
        parents = above;
    }
    parents
}

// A year leading the title and closing it in brackets (`1984 (1984)`) leaves
// the title before the closing one, where the cut at its first word leaves none.
fn titled(text: &str, year: Option<u16>) -> String {
    let title = title_trim::title_of(
        text,
        &ParsedRelease {
            year,
            ..ParsedRelease::default()
        },
    );
    match year.and_then(|year| before_closing_year(text, year)) {
        Some(before) if title.is_empty() => title_trim::title_of(before, &ParsedRelease::default()),
        _ => title,
    }
}

fn before_closing_year(text: &str, year: u16) -> Option<&str> {
    let text = text.trim_end();
    let start = trailing_group_start(text)?;
    let (before, group) = text.split_at(start);
    (bracketed_year(group) == Some(year)).then_some(before)
}

fn scene_movie(folder: &str) -> Option<LibraryName> {
    let words = title_trim::normalise_words(folder);
    let found = title_trim::first_tag_position(&words).and_then(|tags| {
        // Word 0 is never the year, so the title keeps at least one word.
        (1..tags)
            .rev()
            .find_map(|at| bare_year(&words[at]).map(|year| YearWord { at, year }))
    });
    found.map(|word| LibraryName::Movie {
        title: title_trim::title_of(&words[..word.at].join(" "), &ParsedRelease::default()),
        year: Some(word.year),
    })
}

// Both are required — a name with no recoverable series title, or no season and episode, is not an adoptable episode.
fn parse_episode(segments: &[&str]) -> Option<LibraryName> {
    let series_dir = segments.first()?;
    let series_title = title_trim::series_title_of(series_dir);
    if series_title.is_empty() {
        return None;
    }
    let numbers = library_episode(segments)?;
    Some(LibraryName::Episode {
        series_title,
        season: numbers.season(),
        episode: *numbers.episodes().first()?,
        episode_title: None,
    })
}

fn parse_track(segments: &[&str]) -> Option<LibraryName> {
    let (&track_file, parents) = segments.split_last()?;
    let [.., artist_dir, album_dir] =
        without_parts(parents, MediaType::Music, MUSIC_FOLDERS_ABOVE_PART)
    else {
        return None;
    };
    let artist = artist_dir.trim().to_owned();
    if artist.is_empty() {
        return None;
    }
    let folder = scene_album(album_dir).unwrap_or_else(|| album_folder(album_dir, &artist));
    let bracketed_year = parenthetical_year(&folder.title);
    let album = titled(&folder.title, bracketed_year);
    if album.is_empty() {
        return None;
    }
    Some(LibraryName::Track {
        artist,
        album,
        album_year: folder.leading_year.or(bracketed_year),
        track_number: track_number_of(track_file),
    })
}

fn scene_album(album_dir: &str) -> Option<AlbumFolder> {
    if album_dir.contains(char::is_whitespace) {
        return None;
    }
    let (_, rest) = album_dir
        .split_once(SCENE_ARTIST_BREAK)
        .filter(|(artist, _)| !artist.is_empty())?;
    let (title, tags) = rest.split_once(SCENE_FIELD_BREAK)?;
    let year = tags.split(SCENE_FIELD_BREAK).find_map(bare_year)?;
    Some(AlbumFolder {
        title: title.replace(SCENE_WORD_BREAK, WORD_BREAK),
        leading_year: Some(year),
    })
}

fn album_folder(album_dir: &str, artist: &str) -> AlbumFolder {
    let unbraced: String = album_dir.chars().map(brace_as_paren).collect();
    let words: Vec<&str> = unbraced.split_whitespace().collect();
    let first = leading_year(&words);
    let unprefixed = without_artist_prefix(first.rest, artist);
    let led = first.year.map_or_else(
        || leading_year(unprefixed),
        |year| LeadingYear {
            year: Some(year),
            rest: unprefixed,
        },
    );
    let rest = led.rest.join(" ");
    // A strip that would leave no title word is skipped: a name of only years and tags reads as written.
    let title = if holds_title(led.rest) {
        without_format_groups(&rest)
    } else {
        rest
    };
    AlbumFolder {
        title,
        leading_year: led.year,
    }
}

const fn brace_as_paren(ch: char) -> char {
    match ch {
        BRACE_OPEN => PAREN_OPEN,
        BRACE_CLOSE => PAREN_CLOSE,
        other => other,
    }
}

fn leading_year<'words>(words: &'words [&'words str]) -> LeadingYear<'words> {
    let found = match words {
        [first, separator, rest @ ..]
            if title_trim::is_separator_token(separator) && holds_title(rest) =>
        {
            whole_year(first).map(|year| LeadingYear {
                year: Some(year),
                rest,
            })
        }
        // A bare year with no separator may begin the title (`2001 A Space Odyssey`).
        [first, rest @ ..] if holds_title(rest) => bracketed_year(first).map(|year| LeadingYear {
            year: Some(year),
            rest,
        }),
        _ => None,
    };
    found.unwrap_or(LeadingYear {
        year: None,
        rest: words,
    })
}

fn whole_year(word: &str) -> Option<u16> {
    bracketed_year(word).or_else(|| bare_year(word))
}

fn bare_year(word: &str) -> Option<u16> {
    word.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| year::extract(&[word.to_owned()]))
        .flatten()
}

fn bracketed_year(word: &str) -> Option<u16> {
    year::from_bracketed_token(word).filter(|_year| word.ends_with(CLOSING_BRACKETS))
}

fn without_artist_prefix<'words>(
    words: &'words [&'words str],
    artist: &str,
) -> &'words [&'words str] {
    let artist = cider_core::normalize(artist);
    words
        .iter()
        .position(|word| title_trim::is_separator_token(word))
        .filter(|&at| {
            !artist.is_empty()
                && holds_title(&words[at + 1..])
                && names_the_artist(&words[..at], &artist)
        })
        .map_or(words, |at| &words[at + 1..])
}

fn names_the_artist(prefix: &[&str], artist: &str) -> bool {
    let is_artist = |words: &[&str]| cider_core::normalize(&words.join(" ")) == artist;
    is_artist(prefix)
        || prefix.iter().enumerate().any(|(at, word)| {
            COLLABORATOR_JOINERS
                .iter()
                .any(|joiner| word.eq_ignore_ascii_case(joiner))
                && at + 1 < prefix.len()
                && is_artist(&prefix[..at])
        })
}

fn holds_title(words: &[&str]) -> bool {
    without_format_groups(&words.join(" "))
        .split_whitespace()
        .any(|word| !title_trim::is_separator_token(word) && whole_year(word).is_none())
}

fn without_format_groups(text: &str) -> String {
    let text = text.trim_end();
    match trailing_group_start(text).map(|start| text.split_at(start)) {
        Some((before, group)) if is_format_group(group) => without_format_groups(before),
        Some((before, group)) if bracketed_year(group).is_some() => {
            format!("{} {group}", without_format_groups(before))
                .trim_start()
                .to_owned()
        }
        _ => text.to_owned(),
    }
}

fn trailing_group_start(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let opens_the_group = |&(_, ch): &(usize, char)| {
        depth = bracket_depth(depth, ch);
        OPENING_BRACKETS.contains(&ch) && depth == 0
    };
    text.ends_with(CLOSING_BRACKETS)
        .then(|| text.char_indices().rev().find(opens_the_group))
        .flatten()
        .map(|(start, _)| start)
}

fn bracket_depth(depth: usize, ch: char) -> usize {
    match ch {
        closing if CLOSING_BRACKETS.contains(&closing) => depth + 1,
        opening if OPENING_BRACKETS.contains(&opening) => depth.saturating_sub(1),
        _ => depth,
    }
}

fn is_format_group(group: &str) -> bool {
    let words: Vec<&str> = group
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|ch| OPENING_BRACKETS.contains(&ch) || CLOSING_BRACKETS.contains(&ch))
        })
        .collect();
    !words.is_empty()
        && words.iter().all(|word| {
            title_trim::is_separator_token(word)
                || FORMAT_WORDS.contains(&word.to_lowercase().as_str())
        })
}

// Only a `(YYYY)` / `[YYYY]` token counts, so a numeric title word (`2001 A Space Odyssey (1968)`) is not mistaken for the year.
fn parenthetical_year(segment: &str) -> Option<u16> {
    normalise::tokenise(segment)
        .iter()
        .find_map(|token| year::from_bracketed_token(token))
}

fn track_number_of(track_file: &str) -> Option<u16> {
    normalise::tokenise(track_file).first()?.parse().ok()
}

fn is_music_part(name: &str) -> bool {
    let words: Vec<String> = name.split_whitespace().map(str::to_lowercase).collect();
    match words.as_slice() {
        [side, letter] if side == SIDE_WORD => {
            letter.len() == SIDE_LETTER_LEN && letter.bytes().all(|byte| byte.is_ascii_alphabetic())
        }
        _ => cider_core::medium_folder_number(name).is_some(),
    }
}

fn season_folder(folder: &str) -> Option<u16> {
    let marked = season_episode::extract(&normalise::tokenise(folder));
    marked
        .episodes
        .is_empty()
        .then_some(marked.season)
        .flatten()
}

#[cfg(test)]
mod test {
    use cider_core::MediaType;

    use super::parse_library_name;
    use crate::MAX_INPUT_LEN;

    #[test]
    fn oversized_input_is_none() {
        // Defence-in-depth parity with the sibling `parse`: a segment
        // chain past the input ceiling is rejected rather than parsed.
        let huge = "A".repeat(MAX_INPUT_LEN + 1);
        assert_eq!(
            None,
            parse_library_name(&[huge.as_str(), "file.mkv"], MediaType::Movies),
        );
    }
}
