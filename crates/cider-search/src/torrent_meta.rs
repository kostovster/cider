use std::path::Path;

use cider_core::{AudioFormat, EpisodeIndex};
use cider_download::nzb::Nzb;
use cider_download::{FileSelection, WantedFiles};
use cider_parser::EpisodeNumbers;

// A larger input is rejected rather than parsed, bounding the decoder's cost on an attacker-controlled blob.
const MAX_TORRENT_BYTES: usize = 4 * 1024 * 1024;

// This bound stops a pathologically-nested blob from overflowing the stack.
const MAX_DEPTH: usize = 32;

const ARCHIVE_EXTENSIONS: [&str; 3] = ["rar", "7z", "zip"];
// A `.r00` RAR volume or a `.001` split.
const VOLUME_EXTENSION_CHARS: usize = 3;
const RAR_VOLUME_PREFIX: char = 'r';

/// One file a release lists: a torrent's info dictionary entry, or a file
/// an NZB names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFileEntry {
    /// Path components relative to the release root, in order.
    pub path: Vec<String>,
}

impl TorrentFileEntry {
    /// The file's path relative to the torrent root, `/`-joined, the shape a
    /// download client's per-file selection names it by.
    #[must_use]
    pub fn relative_path(&self) -> String {
        self.path.join("/")
    }

    fn is_media(&self) -> bool {
        self.path.last().is_some_and(|name| {
            AudioFormat::of_file_name(name).is_some()
                || extension_of(name).is_some_and(cider_core::is_video_extension)
        })
    }

    // A `.rar`, `.7z` or `.zip`, a `.r00` volume or a `.001` split.
    fn is_archive_part(&self) -> bool {
        self.path
            .last()
            .and_then(|name| extension_of(name))
            .is_some_and(|extension| {
                let numbered =
                    |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
                ARCHIVE_EXTENSIONS
                    .iter()
                    .any(|archive| extension.eq_ignore_ascii_case(archive))
                    || (extension.len() == VOLUME_EXTENSION_CHARS
                        && (numbered(extension)
                            || extension
                                .strip_prefix(|first: char| {
                                    first.eq_ignore_ascii_case(&RAR_VOLUME_PREFIX)
                                })
                                .is_some_and(numbered)))
            })
    }
}

/// The files a release lists before download: the decoded, matching-relevant
/// slice of a `.torrent`'s info dictionary, or the files an NZB names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileListing {
    /// The info `name` — the torrent's root directory (multi-file) or the single
    /// file's name; an NZB's release title.
    pub name: String,
    /// The multi-file `files` list. A single-file torrent yields one entry whose
    /// `path` is `[name]`; an NZB one entry per named file.
    pub files: Vec<TorrentFileEntry>,
    /// Whether the torrent is one file with no root folder.
    pub single_file: bool,
}

impl FileListing {
    /// The listing of the release titled `name` that `nzb` describes: one
    /// folder holding every file it names but its verification files. `None`
    /// when it names no audio or video file, or any archive part, since such
    /// a post's contents cannot be read before download.
    #[must_use]
    pub fn of_nzb(nzb: &Nzb<'_>, name: &str) -> Option<Self> {
        let files: Vec<TorrentFileEntry> = nzb
            .file_names()
            .map(|file| TorrentFileEntry {
                path: vec![file.to_owned()],
            })
            .collect();
        (files.iter().any(TorrentFileEntry::is_media)
            && !files.iter().any(TorrentFileEntry::is_archive_part))
        .then(|| Self {
            name: name.to_owned(),
            files,
            single_file: false,
        })
    }

    /// How a grab of `wanted` downloads the release: whole when `wanted`
    /// keeps every audio and video file the listing names, else only `wanted`.
    #[must_use]
    pub fn selecting(&self, wanted: WantedFiles) -> FileSelection {
        let keeps_every_media_file = self
            .files
            .iter()
            .filter(|entry| entry.is_media())
            .all(|entry| wanted.as_slice().contains(&entry.relative_path()));
        if keeps_every_media_file {
            FileSelection::Whole
        } else {
            FileSelection::Only(wanted)
        }
    }

    /// The relative paths of the files whose own name, read as the TV import
    /// reads a downloaded episode file's, is episodes `covers` accepts: its
    /// episode title, or the torrent name's when it reads none, judged against
    /// the series' `index`; a season folder names none.
    #[must_use]
    pub fn episode_files<F>(&self, index: &EpisodeIndex, covers: F) -> Vec<String>
    where
        F: Fn(&EpisodeNumbers) -> bool,
    {
        let download = cider_parser::episode_name_of(&self.name);
        self.files
            .iter()
            .filter(|entry| {
                entry
                    .path
                    .last()
                    .and_then(|name| Path::new(name).file_stem())
                    .and_then(|stem| cider_parser::episode_name_of(&stem.to_string_lossy()))
                    .map(|name| match &download {
                        Some(download) => name.titled_by(download),
                        None => name,
                    })
                    .is_some_and(|name| covers(&name.episodes_in(index)))
            })
            .map(TorrentFileEntry::relative_path)
            .collect()
    }
}

// Every accessor is bounded and fallible: a malformed structure yields `None`, never a panic.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    // `depth` bounds nesting so a hostile blob cannot overflow the stack.
    fn value(&mut self, depth: usize) -> Option<Bencode<'a>> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            b'i' => self.integer(),
            b'l' => self.list(depth),
            b'd' => self.dict(depth),
            b'0'..=b'9' => self.byte_string().map(Bencode::Bytes),
            _ => None,
        }
    }

    fn integer(&mut self) -> Option<Bencode<'a>> {
        self.pos += 1; // 'i'
        let end = self.bytes[self.pos..].iter().position(|&b| b == b'e')?;
        let text = std::str::from_utf8(&self.bytes[self.pos..self.pos + end]).ok()?;
        let value: i64 = text.parse().ok()?;
        self.pos += end + 1; // digits + 'e'
        Some(Bencode::Int(value))
    }

    fn byte_string(&mut self) -> Option<&'a [u8]> {
        let colon = self.bytes[self.pos..].iter().position(|&b| b == b':')?;
        let len_text = std::str::from_utf8(&self.bytes[self.pos..self.pos + colon]).ok()?;
        let len: usize = len_text.parse().ok()?;
        let start = self.pos + colon + 1;
        let end = start.checked_add(len)?;
        if end > self.bytes.len() {
            return None;
        }
        self.pos = end;
        Some(&self.bytes[start..end])
    }

    fn list(&mut self, depth: usize) -> Option<Bencode<'a>> {
        self.pos += 1; // 'l'
        let mut items = Vec::new();
        loop {
            match self.peek()? {
                b'e' => {
                    self.pos += 1;
                    return Some(Bencode::List(items));
                }
                _ => items.push(self.value(depth + 1)?),
            }
        }
    }

    fn dict(&mut self, depth: usize) -> Option<Bencode<'a>> {
        self.pos += 1; // 'd'
        let mut entries = Vec::new();
        loop {
            match self.peek()? {
                b'e' => {
                    self.pos += 1;
                    return Some(Bencode::Dict(entries));
                }
                b'0'..=b'9' => {
                    let key = self.byte_string()?;
                    let value = self.value(depth + 1)?;
                    entries.push((key, value));
                }
                _ => return None,
            }
        }
    }
}

enum Bencode<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Self>),
    Dict(Vec<(&'a [u8], Self)>),
}

impl Bencode<'_> {
    fn dict_get(&self, key: &[u8]) -> Option<&Self> {
        match self {
            Self::Dict(entries) => entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    const fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    fn as_utf8(&self) -> Option<String> {
        match self {
            Self::Bytes(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
            _ => None,
        }
    }

    fn as_string_list(&self) -> Option<Vec<String>> {
        match self {
            Self::List(items) => items.iter().map(Self::as_utf8).collect(),
            _ => None,
        }
    }
}

/// Decode a `.torrent`'s file tree from its raw bytes, or `None` when the bytes
/// are not a decodable v1 metainfo (oversized, malformed, or a v2-only
/// `file tree` we do not enumerate — all fail closed).
#[must_use]
pub fn parse_torrent_meta(bytes: &[u8]) -> Option<FileListing> {
    if bytes.is_empty() || bytes.len() > MAX_TORRENT_BYTES {
        return None;
    }
    let mut cursor = Cursor::new(bytes);
    let root = cursor.value(0)?;
    let info = root.dict_get(b"info")?;
    let name = info.dict_get(b"name")?.as_utf8()?;

    // Multi-file: `info.files` is a list of `{ length, path }` dicts. Single-file:
    // `info.length` + the top-level `name` is the file.
    if let Some(files) = info.dict_get(b"files") {
        let list = files.as_list()?;
        let mut entries = Vec::with_capacity(list.len());
        for file in list {
            states_a_length(file)?;
            let path = file.dict_get(b"path")?.as_string_list()?;
            if path.is_empty() {
                return None;
            }
            entries.push(TorrentFileEntry { path });
        }
        Some(FileListing {
            name,
            files: entries,
            single_file: false,
        })
    } else {
        states_a_length(info)?;
        Some(FileListing {
            files: vec![TorrentFileEntry {
                path: vec![name.clone()],
            }],
            name,
            single_file: true,
        })
    }
}

// Metainfo that states no length for a file, or a negative one, is malformed; nothing reads the length.
fn states_a_length(entry: &Bencode<'_>) -> Option<()> {
    entry
        .dict_get(b"length")?
        .as_int()
        .filter(|length| 0 <= *length)
        .map(|_length| ())
}

fn extension_of(name: &str) -> Option<&str> {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
}

#[cfg(test)]
pub fn torrent_bytes(name: &str, files: &[(&[&str], u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"d4:info");
    out.extend_from_slice(b"d5:files");
    out.push(b'l');
    for (path, length) in files {
        out.extend_from_slice(format!("d6:lengthi{length}e4:pathl").as_bytes());
        for component in *path {
            out.extend_from_slice(format!("{}:{component}", component.len()).as_bytes());
        }
        out.extend_from_slice(b"ee"); // close path list + file dict
    }
    out.push(b'e'); // close files list
    out.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
    out.extend_from_slice(b"ee"); // close info dict + root dict
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{Episode, EpisodeIndex};
    use cider_download::nzb::Nzb;
    use cider_download::{FileSelection, WantedFiles};

    use super::{parse_torrent_meta, torrent_bytes};

    #[test]
    fn an_episode_file_is_read_by_its_own_name_alone() {
        let long = format!("Show.S02E01.{}.mkv", "x".repeat(5_000));
        let bytes = torrent_bytes(
            "Show",
            &[
                (&["Season 1", "Show.S02E01.mkv"], 1),
                (&["Season 2", "01 - Pilot.mkv"], 1),
                (&["Show.S02E02E03.mkv"], 1),
                (&[long.as_str()], 1),
            ],
        );
        let meta = parse_torrent_meta(&bytes).expect("the pack parses");
        let no_episodes: EpisodeIndex = std::iter::empty::<(u16, &Episode)>().collect();

        assert_eq!(
            vec![
                "Season 1/Show.S02E01.mkv".to_owned(),
                "Show.S02E02E03.mkv".to_owned()
            ],
            meta.episode_files(&no_episodes, |numbers| numbers.season() == 2
                && numbers
                    .episodes()
                    .iter()
                    .any(|episode| [1, 3].contains(episode))),
            "a name's own marker counts whatever folder it is in, a season folder never does, \
             one covered episode takes a two-episode file, and a name past the parser's limit names none",
        );
    }

    #[test]
    fn a_file_reading_no_title_takes_the_torrent_names_title() {
        let episode = |number: u16, title: &str| Episode {
            id: i64::from(number),
            series_id: 1,
            season_id: 1,
            number,
            absolute_number: None,
            title: Some(title.to_owned()),
            aired_at: None,
            monitored: true,
        };
        let episodes = [
            episode(3, "Prometheus, The Rebel of Olympus"),
            episode(4, "Hades, A Reluctant King"),
        ];
        let index: EpisodeIndex = episodes.iter().map(|episode| (1, episode)).collect();
        let bytes = torrent_bytes(
            "Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL",
            &[(&["great.greek.myths.s01e03.1080p.mkv"], 1)],
        );
        let meta = parse_torrent_meta(&bytes).expect("the torrent parses");

        assert_eq!(
            vec!["great.greek.myths.s01e03.1080p.mkv".to_owned()],
            meta.episode_files(&index, |numbers| numbers.episodes() == [4]),
            "the file numbered E03 under a torrent titled Hades is cider's E04",
        );
    }

    #[test]
    fn an_nzb_listing_names_its_media_and_other_files_but_no_verification_file() {
        let body = nzb_of(&[
            "01 - One.flac",
            "02 - Two.flac",
            "Album.nfo",
            "Album.sfv",
            "Album.par2",
            "Album.vol00+01.par2",
        ]);
        let listing = listed(&body);

        assert_eq!(
            Some((
                "Artist - Album [FLAC]".to_owned(),
                vec![
                    vec!["01 - One.flac".to_owned()],
                    vec!["02 - Two.flac".to_owned()],
                    vec!["Album.nfo".to_owned()],
                ],
                false,
            )),
            listing.map(|listing| (
                listing.name,
                listing
                    .files
                    .into_iter()
                    .map(|entry| entry.path)
                    .collect::<Vec<_>>(),
                listing.single_file,
            )),
            "one folder named by the title, holding every named file but the .sfv and the par2 set",
        );
    }

    #[test]
    fn an_archived_obfuscated_or_nfo_only_nzb_lists_nothing() {
        let posts: [&[&str]; 4] = [
            &["album.part01.rar", "album.part02.rar", "album.par2"],
            &["album.rar", "album.r00", "album.r01"],
            &["9f8e7d6c5b4a", "1a2b3c4d5e6f"],
            &["Album.nfo", "Album.sfv"],
        ];

        for names in posts {
            let body = nzb_of(names);
            assert_eq!(
                None,
                listed(&body),
                "{names:?} names no file the trim could keep"
            );
        }
    }

    #[test]
    fn an_archived_nzb_with_a_loose_sample_lists_nothing() {
        let posts: [&[&str]; 4] = [
            &[
                "show.s01e01.rar",
                "show.s01e01.r00",
                "Sample/show.s01e01-sample.mkv",
            ],
            &["show.s01e01-sample.mkv", "show.s01e01.7z"],
            &["show.s01e01-sample.mkv", "show.s01e01.zip"],
            &[
                "show.s01e01-sample.mkv",
                "show.s01e01.mkv.001",
                "show.s01e01.mkv.002",
            ],
        ];

        for names in posts {
            let body = nzb_of(names);
            assert_eq!(
                None,
                listed(&body),
                "{names:?}: a loose sample beside an archive names nothing of the archive"
            );
        }
    }

    #[test]
    fn an_nzb_listing_holds_the_album_and_names_a_track_by_its_bare_file() {
        let body = nzb_of(&[
            "Artist - Album - 01 - Morning Tide.flac",
            "Artist - Album - 02 - Glass Harbour.flac",
            "Artist - Other - 01 - Night Ferry.flac",
            "Artist.nfo",
        ]);
        let listing = listed(&body).expect("named FLAC files list");
        let expected = crate::album_match::ExpectedAlbum {
            track_titles: vec!["Morning Tide".to_owned(), "Glass Harbour".to_owned()],
        };

        assert_eq!(
            (
                Some("Artist - Album - 02 - Glass Harbour.flac".to_owned()),
                true,
            ),
            (
                listing.track_file("Glass Harbour"),
                listing.holds_album(&expected),
            ),
            "the post holds the album beside another's track, and a track's file is its bare name",
        );
    }

    #[test]
    fn a_selection_keeping_every_media_file_is_the_whole_release() {
        let meta = parse_torrent_meta(&torrent_bytes(
            "Album",
            &[
                (&["Album", "01 - One.flac"], 1),
                (&["Album", "02 - Two.flac"], 1),
                (&["Album", "cover.jpg"], 1),
                (&["Album", "Album.nfo"], 1),
            ],
        ))
        .expect("the torrent parses");
        let wanted = |files: &[&str]| {
            WantedFiles::new(files.iter().map(|file| (*file).to_owned()).collect())
                .expect("at least one file")
        };

        assert_eq!(
            (
                FileSelection::Whole,
                FileSelection::Only(wanted(&["Album/02 - Two.flac"])),
            ),
            (
                meta.selecting(wanted(&["Album/01 - One.flac", "Album/02 - Two.flac"])),
                meta.selecting(wanted(&["Album/02 - Two.flac"])),
            ),
            "keeping both tracks keeps every media file, so the release goes whole, its \
             artwork and .nfo with it; keeping one trims",
        );
    }

    #[test]
    fn parses_a_multi_file_torrent_tree() {
        let bytes = torrent_bytes(
            "Pack",
            &[
                (&["Album A", "01 - One.flac"], 100),
                (&["Album A", "02 - Two.flac"], 200),
            ],
        );
        let meta = parse_torrent_meta(&bytes).expect("valid torrent parses");
        assert_eq!("Pack", meta.name);
        assert_eq!(2, meta.files.len());
        assert_eq!(vec!["Album A", "01 - One.flac"], meta.files[0].path);
        assert_eq!("Album A/01 - One.flac", meta.files[0].relative_path());
    }

    #[test]
    fn parses_a_single_file_torrent() {
        let bytes = b"d4:infod6:lengthi500e4:name8:Song.mp3ee".to_vec();
        let meta = parse_torrent_meta(&bytes).expect("single-file torrent parses");
        assert_eq!("Song.mp3", meta.name);
        assert_eq!(1, meta.files.len());
        assert_eq!(vec!["Song.mp3"], meta.files[0].path);
    }

    #[test]
    fn rejects_malformed_and_oversized_bytes() {
        assert!(parse_torrent_meta(b"").is_none());
        assert!(parse_torrent_meta(b"not bencode").is_none());
        assert!(parse_torrent_meta(b"d4:info").is_none(), "truncated");
        // A byte-string length that runs past the buffer must not panic.
        assert!(parse_torrent_meta(b"d4:info d5:names999:xe").is_none());
    }

    fn nzb_of(names: &[&str]) -> Vec<u8> {
        let files = names
            .iter()
            .map(|name| {
                format!(
                    "<file poster=\"p@example.invalid\" subject=\"[1/1] - &quot;{name}&quot; yEnc (1/1)\">\
                     <segments><segment bytes=\"1\" number=\"1\">s@news.example.invalid</segment></segments></file>"
                )
            })
            .collect::<Vec<_>>()
            .concat();
        format!("<?xml version=\"1.0\"?><nzb>{files}</nzb>").into_bytes()
    }

    fn listed(body: &[u8]) -> Option<super::FileListing> {
        let nzb = Nzb::parse(body).expect("the NZB reads");
        super::FileListing::of_nzb(&nzb, "Artist - Album [FLAC]")
    }
}
