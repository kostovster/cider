use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::LazyLock;

use crate::fold_to_base_letters;

const NAMES: &str = include_str!("genre/names.txt");

// The list's own names by their key; of two that fold alike the first stands.
static LISTED: LazyLock<HashMap<String, &'static str>> = LazyLock::new(|| {
    NAMES
        .lines()
        .filter(|line| !line.starts_with('#'))
        .fold(HashMap::new(), |mut listed, name| {
            listed.entry(key_of(name)).or_insert(name);
            listed
        })
});

// The keys of the names too broad to say much of an album.
const BROAD_KEYS: [&str; 27] = [
    "alternative",
    "blues",
    "classical",
    "club",
    "country",
    "dance",
    "edm",
    "electronic",
    "electronica",
    "experimental",
    "folk",
    "funk",
    "hiphop",
    "indie",
    "instrumental",
    "jazz",
    "latin",
    "metal",
    "pop",
    "punk",
    "randb",
    "rap",
    "reggae",
    "rock",
    "soul",
    "urban",
    "world",
];

const TAG_SEPARATORS: [char; 5] = [';', ',', '|', '/', '\\'];
const SPACED_DASH: &str = " - ";

const AND: &str = "and";

// Words the shown form spells their own way, whatever stands around them.
const CAPITALS: [&str; 18] = [
    "aor", "asmr", "bh", "c86", "eai", "ebm", "edm", "fm", "idm", "mpb", "nrg", "opm", "r&b",
    "rkt", "tbm", "uk", "uk82", "us",
];

// Words the shown form keeps small, but for a name's first.
const SMALL_WORDS: [&str; 13] = [
    "'n'", "a", "and", "con", "de", "del", "en", "for", "lo", "of", "the", "wa", "à",
];

const SHOWN_AT_MOST: usize = 3;
const OF_THE_ARTIST_AT_MOST: usize = 2;

/// A music genre under one of MusicBrainz's names. Two are equal when their
/// names differ only in case, accents, spaces, marks or how "and" is written.
#[derive(Debug, Clone)]
pub struct Genre {
    name: String,
    key: String,
}

impl PartialEq for Genre {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for Genre {}

impl Genre {
    /// The genre of cider's list `text` spells, or `None` for any other text.
    #[must_use]
    pub fn listed(text: &str) -> Option<Self> {
        let key = key_of(text);
        LISTED.get(&key).map(|name| Self {
            name: (*name).to_owned(),
            key,
        })
    }

    /// The genre MusicBrainz calls `name`: the one of cider's list, else a newer
    /// one under the name as given; `None` when it holds no letter or digit.
    #[must_use]
    pub fn named_by_musicbrainz(name: &str) -> Option<Self> {
        Self::listed(name).or_else(|| {
            let key = key_of(name);
            (!key.is_empty()).then(|| Self {
                name: name.trim().to_owned(),
                key,
            })
        })
    }

    /// The genres of cider's list a song's genre tag names, each once: the one
    /// the whole text spells, else those its parts between separators spell.
    #[must_use]
    pub fn in_tag(text: &str) -> Vec<Self> {
        Self::listed(text).map_or_else(
            || {
                distinct(
                    text.split(SPACED_DASH)
                        .flat_map(|part| part.split(TAG_SEPARATORS))
                        .filter_map(Self::listed),
                )
            },
            |whole| vec![whole],
        )
    }

    /// The name as MusicBrainz writes it, e.g. `uk garage`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The name as a page shows it, e.g. `UK Garage`, `Drum and Bass`, `Lo-Fi`.
    #[must_use]
    pub fn shown(&self) -> String {
        self.name
            .split(' ')
            .enumerate()
            .map(|(place, word)| {
                if 0 < place && SMALL_WORDS.contains(&word) {
                    word.to_owned()
                } else {
                    word.split('-')
                        .map(shown_word)
                        .collect::<Vec<_>>()
                        .join("-")
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn is_broad(&self) -> bool {
        BROAD_KEYS.contains(&self.key.as_str())
    }
}

fn shown_word(word: &str) -> String {
    if CAPITALS.contains(&word) {
        return word.to_uppercase();
    }
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

fn key_of(text: &str) -> String {
    fold_to_base_letters(&text.to_lowercase())
        .replace('’', "'")
        .replace("'n'", " and ")
        .replace('&', " and ")
        .split_whitespace()
        .map(|word| if word == "n" { AND } else { word })
        .flat_map(str::chars)
        .filter(|letter| letter.is_alphanumeric())
        .collect()
}

fn distinct(genres: impl Iterator<Item = Genre>) -> Vec<Genre> {
    genres.fold(Vec::new(), |mut kept, genre| {
        if !kept.contains(&genre) {
            kept.push(genre);
        }
        kept
    })
}

/// A genre and how many name it: MusicBrainz's voters, or an album's songs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VotedGenre {
    pub genre: Genre,
    pub votes: u32,
}

/// What names an album's genres, by source; a source that names none is empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenreSources {
    /// The genres MusicBrainz lists for the album's release group.
    pub musicbrainz: Vec<VotedGenre>,
    /// The genres in its songs' tags, as [`genres_of_songs`] counts them.
    pub songs: Vec<VotedGenre>,
    /// Its artist's genres in the order stored; empty for Various Artists.
    pub artist: Vec<Genre>,
}

/// Which source an album's genres come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenreSource {
    MusicBrainz,
    Songs,
    Artist,
}

const SOURCE_MUSICBRAINZ: &str = "musicbrainz";
const SOURCE_SONGS: &str = "songs";
const SOURCE_ARTIST: &str = "artist";

impl GenreSource {
    /// The storage-contract string of this source.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MusicBrainz => SOURCE_MUSICBRAINZ,
            Self::Songs => SOURCE_SONGS,
            Self::Artist => SOURCE_ARTIST,
        }
    }

    /// Parse a storage string; `None` for an unrecognised one.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            SOURCE_MUSICBRAINZ => Some(Self::MusicBrainz),
            SOURCE_SONGS => Some(Self::Songs),
            SOURCE_ARTIST => Some(Self::Artist),
            _ => None,
        }
    }
}

/// The genres an album is given: one to three, the first the most fitting, all
/// from one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumGenres {
    pub genres: Vec<Genre>,
    pub source: GenreSource,
}

/// Whether `voted` names a genre fine enough that no other source is asked for
/// one; broad names, such as rock or electronic, are not.
#[must_use]
pub fn names_a_fine_genre(voted: &[VotedGenre]) -> bool {
    voted.iter().any(|voted| !voted.genre.is_broad())
}

/// The genres `songs` name, each with the number of songs that name it; a song
/// is the texts of its genre tag.
#[must_use]
pub fn genres_of_songs(songs: &[Vec<String>]) -> Vec<VotedGenre> {
    songs
        .iter()
        .flat_map(|texts| distinct(texts.iter().flat_map(|text| Genre::in_tag(text))))
        .fold(Vec::new(), |mut counted: Vec<VotedGenre>, genre| {
            match counted.iter_mut().find(|voted| voted.genre == genre) {
                Some(voted) => voted.votes += 1,
                None => counted.push(VotedGenre { genre, votes: 1 }),
            }
            counted
        })
}

impl GenreSources {
    /// The album's genres: from the first of MusicBrainz, its songs and its
    /// artist that names a fine one, else from the first that names any. The
    /// most named go first, at equal votes those another source names too, then
    /// by the alphabet; the artist's are its first two.
    #[must_use]
    pub fn pick(&self) -> Option<AlbumGenres> {
        [false, true].into_iter().find_map(|broad| {
            [
                (GenreSource::MusicBrainz, self.by_musicbrainz(broad)),
                (
                    GenreSource::Songs,
                    most_named(&self.songs, broad, |genre| self.artist.contains(genre)),
                ),
                (GenreSource::Artist, self.by_artist(broad)),
            ]
            .into_iter()
            .find(|(_source, genres)| !genres.is_empty())
            .map(|(source, genres)| AlbumGenres { genres, source })
        })
    }

    fn by_musicbrainz(&self, broad: bool) -> Vec<Genre> {
        most_named(&self.musicbrainz, broad, |genre| {
            self.artist.contains(genre) || self.songs.iter().any(|named| named.genre == *genre)
        })
    }

    fn by_artist(&self, broad: bool) -> Vec<Genre> {
        self.artist
            .iter()
            .filter(|genre| genre.is_broad() == broad)
            .take(OF_THE_ARTIST_AT_MOST)
            .cloned()
            .collect()
    }
}

fn most_named(
    voted: &[VotedGenre],
    broad: bool,
    is_named_elsewhere: impl Fn(&Genre) -> bool,
) -> Vec<Genre> {
    let mut named: Vec<&VotedGenre> = voted
        .iter()
        .filter(|voted| voted.genre.is_broad() == broad)
        .collect();
    named.sort_by_key(|voted| {
        (
            Reverse(voted.votes),
            !is_named_elsewhere(&voted.genre),
            voted.genre.name(),
        )
    });
    named
        .into_iter()
        .take(SHOWN_AT_MOST)
        .map(|voted| voted.genre.clone())
        .collect()
}

#[cfg(test)]
mod test;
