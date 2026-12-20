//! The provider ids a title's own Kodi sidecar (`.nfo`) names.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use cider_core::{ImdbId, MediaType, TmdbId, TvdbId};

use crate::fs::{self, FileOpError};

const SIDECAR_EXTENSION: &str = "nfo";
const MOVIE_SIDECAR: &str = "movie.nfo";
const SERIES_SIDECAR: &str = "tvshow.nfo";
const MAX_SIDECAR_BYTES: u64 = 64 * 1024;
const IMDB_PREFIX: &[u8] = b"tt";
const IMDB_DIGITS_MIN: usize = 7;
const IMDB_DIGITS_MAX: usize = 9;
const UNIQUE_ID_OPEN: &[u8] = b"<uniqueid";
// An opening tag, its value and its closing tag fit in this; a Kodi `<uniqueid>` holds a
// short id.
const MAX_TAG_BYTES: usize = 256;
const TYPE_ATTRIBUTE: &[u8] = b"type=";
const TAG_END: u8 = b'>';
const TAG_START: u8 = b'<';
const QUOTES: [u8; 2] = [b'"', b'\''];
const TMDB_MOVIE_URL: &[u8] = b"themoviedb.org/movie/";
const TVDB_URLS: [&[u8]; 2] = [b"thetvdb.com/series/", b"thetvdb.com/?id="];
const KIND_IMDB: &[u8] = b"imdb";
const KIND_TMDB: &[u8] = b"tmdb";
const KIND_TVDB: &[u8] = b"tvdb";

/// The provider ids a title's own sidecar names, at most one of each kind:
/// a kind the sidecar names twice with different ids names none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SidecarIds {
    pub imdb: Option<ImdbId>,
    /// A movie sidecar's TMDB movie id; a series sidecar names none.
    pub tmdb_movie: Option<TmdbId>,
    pub tvdb: Option<TvdbId>,
}

enum Title {
    Movie(PathBuf),
    Series(PathBuf),
}

impl SidecarIds {
    fn of(text: &[u8], title: &Title) -> Self {
        let tagged: Vec<(&'static [u8], String)> = unique_ids(text).collect();
        let tagged_as = |kind: &'static [u8]| {
            tagged
                .iter()
                .filter(move |(tag_kind, _value)| *tag_kind == kind)
                .map(|(_tag_kind, value)| value.clone())
        };
        let imdb: Vec<String> = tagged_as(KIND_IMDB).chain(imdb_ids(text)).collect();
        let tmdb_movie: Vec<u32> = match title {
            Title::Movie(_file) => numbers(tagged_as(KIND_TMDB))
                .chain(numbers_after(text, TMDB_MOVIE_URL))
                .collect(),
            Title::Series(_folder) => Vec::new(),
        };
        let tvdb: Vec<u32> = numbers(tagged_as(KIND_TVDB))
            .chain(
                TVDB_URLS
                    .into_iter()
                    .flat_map(|url| numbers_after(text, url)),
            )
            .collect();
        Self {
            imdb: one_of(&imdb).and_then(|raw| ImdbId::try_from(raw.as_str()).ok()),
            tmdb_movie: one_of(&tmdb_movie).and_then(|raw| TmdbId::try_from(*raw).ok()),
            tvdb: one_of(&tvdb).and_then(|raw| TvdbId::try_from(*raw).ok()),
        }
    }
}

/// The ids the movie file `file`'s own sidecars name.
///
/// Those are `<stem>.nfo` beside it, and `movie.nfo` in the folder holding the
/// movie (above its disc folder) when that folder holds no other movie file. A
/// sidecar that is not a regular file or is unreadable names none.
pub async fn movie_ids(file: &Path) -> SidecarIds {
    ids_of(file, Title::Movie(file.to_path_buf())).await
}

/// The ids the series folder `folder`'s `tvshow.nfo` names; one that is not a
/// regular file or is unreadable names none.
pub async fn series_ids(folder: &Path) -> SidecarIds {
    ids_of(folder, Title::Series(folder.join(SERIES_SIDECAR))).await
}

async fn ids_of(context: &Path, title: Title) -> SidecarIds {
    let read = fs::blocking(context, move || {
        let sidecars = match &title {
            Title::Movie(file) => movie_sidecars_blocking(file),
            Title::Series(sidecar) => vec![sidecar.clone()],
        };
        let text: Vec<u8> = sidecars
            .iter()
            .filter_map(|sidecar| sidecar_text_blocking(sidecar))
            .flatten()
            .collect();
        Ok::<_, FileOpError>(SidecarIds::of(&text, &title))
    })
    .await;
    read.unwrap_or_else(|err| {
        tracing::debug!(error = %err, "[scan] a sidecar read did not complete; it names no id");
        SidecarIds::default()
    })
}

fn movie_sidecars_blocking(file: &Path) -> Vec<PathBuf> {
    let own = file.with_extension(SIDECAR_EXTENSION);
    let title_folder = file.parent().map(|parent| {
        let is_part = parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| cider_parser::is_part_folder(name, MediaType::Movies));
        match parent.parent() {
            Some(above) if is_part => above,
            _ => parent,
        }
    });
    let shared = title_folder
        .filter(|folder| holds_no_other_movie_blocking(folder, file))
        .map(|folder| folder.join(MOVIE_SIDECAR));
    std::iter::once(own).chain(shared).collect()
}

fn holds_no_other_movie_blocking(folder: &Path, file: &Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|entries| {
        !entries.filter_map(Result::ok).any(|entry| {
            let path = entry.path();
            path != file && crate::is_importable_leaf_blocking(&path, MediaType::Movies)
        })
    })
}

fn sidecar_text_blocking(path: &Path) -> Option<Vec<u8>> {
    let regular = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file());
    let mut text = Vec::new();
    (regular
        && File::open(path)
            .and_then(|sidecar| sidecar.take(MAX_SIDECAR_BYTES).read_to_end(&mut text))
            .is_ok())
    .then_some(text)
}

// Each tag is read within `MAX_TAG_BYTES` of its opener, so a sidecar of unclosed openers
// costs time linear in its length.
fn unique_ids(text: &[u8]) -> impl Iterator<Item = (&'static [u8], String)> + use<'_> {
    positions(text, UNIQUE_ID_OPEN).filter_map(move |at| {
        let tag = &text[at..text.len().min(at + MAX_TAG_BYTES)];
        let open_end = tag.iter().position(|&byte| byte == TAG_END)?;
        let kind = unique_id_kind(&tag[..open_end])?;
        let value: Vec<u8> = tag[open_end + 1..]
            .iter()
            .copied()
            .take_while(|&byte| byte != TAG_START)
            .collect();
        Some((kind, String::from_utf8_lossy(&value).trim().to_owned()))
    })
}

fn unique_id_kind(open_tag: &[u8]) -> Option<&'static [u8]> {
    let at = positions(open_tag, TYPE_ATTRIBUTE).next()?;
    let value = open_tag[at + TYPE_ATTRIBUTE.len()..]
        .strip_prefix(&QUOTES[..1])
        .or_else(|| open_tag[at + TYPE_ATTRIBUTE.len()..].strip_prefix(&QUOTES[1..]))?;
    [KIND_IMDB, KIND_TMDB, KIND_TVDB].into_iter().find(|kind| {
        value
            .get(..kind.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(kind))
            && value
                .get(kind.len())
                .is_some_and(|byte| QUOTES.contains(byte))
    })
}

fn imdb_ids(text: &[u8]) -> impl Iterator<Item = String> + use<'_> {
    positions(text, IMDB_PREFIX).filter_map(move |at| {
        let before_is_word = at
            .checked_sub(1)
            .and_then(|before| text.get(before))
            .is_some_and(u8::is_ascii_alphanumeric);
        let digits = leading_digits(&text[at + IMDB_PREFIX.len()..]);
        let after_is_word = text
            .get(at + IMDB_PREFIX.len() + digits.len())
            .is_some_and(u8::is_ascii_alphanumeric);
        (!before_is_word
            && !after_is_word
            && (IMDB_DIGITS_MIN..=IMDB_DIGITS_MAX).contains(&digits.len()))
        .then(|| String::from_utf8_lossy(&[IMDB_PREFIX, digits].concat()).into_owned())
    })
}

fn numbers<I>(values: I) -> impl Iterator<Item = u32>
where
    I: Iterator<Item = String>,
{
    values.filter_map(|value| value.parse().ok())
}

fn numbers_after<'text>(
    text: &'text [u8],
    prefix: &'static [u8],
) -> impl Iterator<Item = u32> + use<'text> {
    positions(text, prefix).filter_map(move |at| {
        std::str::from_utf8(leading_digits(&text[at + prefix.len()..]))
            .ok()?
            .parse()
            .ok()
    })
}

fn leading_digits(text: &[u8]) -> &[u8] {
    let end = text
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(text.len());
    &text[..end]
}

fn positions<'text>(
    text: &'text [u8],
    needle: &'static [u8],
) -> impl Iterator<Item = usize> + use<'text> {
    text.windows(needle.len())
        .enumerate()
        .filter(move |(_at, window)| window.eq_ignore_ascii_case(needle))
        .map(|(at, _window)| at)
}

fn one_of<T>(values: &[T]) -> Option<&T>
where
    T: PartialEq,
{
    let first = values.first()?;
    values.iter().all(|value| value == first).then_some(first)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]

    use std::path::PathBuf;

    use cider_core::{ImdbId, TmdbId, TvdbId};

    use super::{SidecarIds, Title};

    fn movie() -> Title {
        Title::Movie(PathBuf::from("movie.mkv"))
    }

    #[test]
    fn a_kodi_sidecar_names_its_ids_by_tag_and_by_link() {
        let text = br#"<movie>
  <uniqueid type="imdb" default="true">tt0137523</uniqueid>
  <uniqueid type='tmdb'>550</uniqueid>
</movie>
https://thetvdb.com/series/81189
"#;
        assert_eq!(
            SidecarIds {
                imdb: Some(ImdbId::try_from("tt0137523").expect("imdb")),
                tmdb_movie: Some(TmdbId::try_from(550_u32).expect("tmdb")),
                tvdb: Some(TvdbId::try_from(81_189_u32).expect("tvdb")),
            },
            SidecarIds::of(text, &movie()),
            "each tag and link names its kind's id",
        );
    }

    #[test]
    fn a_series_sidecar_names_no_tmdb_movie_id() {
        let text = br#"<tvshow><uniqueid type="tmdb">1396</uniqueid></tvshow>
https://www.themoviedb.org/movie/550"#;
        assert_eq!(
            SidecarIds::default(),
            SidecarIds::of(text, &Title::Series(PathBuf::from("tvshow.nfo"))),
            "a TV id is no movie id, and a series sidecar's links name no movie",
        );
    }

    #[test]
    fn a_kind_named_twice_differently_names_none() {
        let text = b"https://www.imdb.com/title/tt0137523/ and tt0133093 \
                     https://www.themoviedb.org/movie/550 https://www.themoviedb.org/movie/550";
        assert_eq!(
            SidecarIds {
                imdb: None,
                tmdb_movie: Some(TmdbId::try_from(550_u32).expect("tmdb")),
                tvdb: None,
            },
            SidecarIds::of(text, &movie()),
            "two imdb ids cancel, one tmdb id named twice stands",
        );
    }

    #[test]
    fn an_imdb_id_written_in_capitals_is_the_same_id() {
        assert_eq!(
            Some(ImdbId::try_from("tt0137523").expect("imdb")),
            SidecarIds::of(b"TT0137523 https://www.imdb.com/title/tt0137523/", &movie()).imdb,
            "the id in either case names one imdb id",
        );
    }

    #[test]
    fn a_sidecar_of_unclosed_tag_openers_names_no_id() {
        let text: Vec<u8> = b"<uniqueid type=\"imdb\""
            .iter()
            .copied()
            .cycle()
            .take(64 * 1024)
            .collect();
        assert_eq!(
            SidecarIds::default(),
            SidecarIds::of(&text, &movie()),
            "64 KiB of openers that never close name no id",
        );
    }

    #[test]
    fn scene_art_and_short_numbers_name_no_id() {
        let text = b"\xdb\xdb\xb2 tt123 xtt0137523 tt01375239999 \xb0\xb1 cattt0137523";
        assert_eq!(
            SidecarIds::default(),
            SidecarIds::of(text, &movie()),
            "no word-bounded tt id of 7 to 9 digits, so no id"
        );
    }
}
