//! An MP3's ID3v2 tags, frame by frame as they are written: 2.2, 2.3 and 2.4,
//! each written back in its own version.

use std::fs::File;
use std::ops::Range;

use lofty::tag::{ItemKey, TagType};

use crate::music::parse::MusicTags;
use crate::music::payload;

use super::edit::{Edit, Splice};
use super::head::{self, Head, Spellings};
use super::{RetagError, TitleTags};

const HEADER_BYTES: usize = 10;
const MAGIC: &[u8] = b"ID3";
const VERSION_AT: usize = 3;
const FLAGS_AT: usize = 5;
const FLAG_UNSYNCHRONISED: u8 = 0x80;
// Compression of the whole tag in 2.2, an extended header since.
const FLAG_EXTENDED: u8 = 0x40;
const FLAG_FOOTER: u8 = 0x10;
// Of a 2.4 frame's second flag byte.
const FRAME_UNSYNCHRONISED: u8 = 0x02;
// Seven bits of each byte of a synchsafe size count.
const SYNCHSAFE_BITS: u32 = 7;
const SYNCHSAFE_HIGH: u8 = 0x80;
const MAX_SYNCHSAFE: usize = 0x0FFF_FFFF;
const SIZE_BYTES: usize = 4;
// Room for the next change of a tag that had too little left.
const NEW_PADDING_BYTES: usize = 1024;
const MUSICBRAINZ: &[u8] = b"http://musicbrainz.org";
const UNIQUE_FILE_ID: &str = "UFID";
const USER_TEXT: &str = "TXXX";
const YEAR_OF_V2_3: &str = "TYER";
const DATE_OF_V2_4: &str = "TDRC";
// The day and the hour 2.3 keeps beside the year, wrong once the year changes.
const BESIDE_THE_YEAR: [&str; 2] = ["TDAT", "TIME"];
const YEAR_DIGITS: usize = 4;
const LATIN_1: u8 = 0;
const UTF_16: u8 = 1;
const UTF_16_BE: u8 = 2;
const UTF_8: u8 = 3;
const LITTLE_ENDIAN_MARK: [u8; 2] = [0xFF, 0xFE];
const BIG_ENDIAN_MARK: [u8; 2] = [0xFE, 0xFF];
// What a packed or encrypted frame says, which no name is.
const UNREADABLE: &str = "\u{FFFD}";
const V2_2_IDS: [(&str, &[u8]); 17] = [
    ("TALB", b"TAL"),
    ("TPE1", b"TP1"),
    ("TPE2", b"TP2"),
    ("TIT2", b"TT2"),
    ("TRCK", b"TRK"),
    ("TPOS", b"TPA"),
    ("TYER", b"TYE"),
    ("TDAT", b"TDA"),
    ("TIME", b"TIM"),
    ("TSOA", b"TSA"),
    ("TSO2", b"TS2"),
    ("TSOT", b"TST"),
    ("TCMP", b"TCP"),
    ("TPUB", b"TPB"),
    ("TMED", b"TMT"),
    ("TORY", b"TOR"),
    ("UFID", b"UFI"),
];
const V2_2_USER_TEXT: &[u8] = b"TXX";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    V2_2,
    V2_3,
    V2_4,
}

impl Version {
    const fn number(self) -> u8 {
        match self {
            Self::V2_2 => 2,
            Self::V2_3 => 3,
            Self::V2_4 => 4,
        }
    }

    const fn id_bytes(self) -> usize {
        match self {
            Self::V2_2 => 3,
            Self::V2_3 | Self::V2_4 => 4,
        }
    }

    const fn frame_header_bytes(self) -> usize {
        match self {
            Self::V2_2 => 6,
            Self::V2_3 | Self::V2_4 => HEADER_BYTES,
        }
    }

    // The year frame of a 2.3 tag for a 2.4 date, and three letters in 2.2.
    fn id(self, key: &'static str) -> Option<&'static [u8]> {
        match self {
            Self::V2_2 if key == USER_TEXT => Some(V2_2_USER_TEXT),
            Self::V2_2 => V2_2_IDS
                .iter()
                .find(|(id, _short)| *id == key)
                .map(|(_id, short)| *short),
            Self::V2_3 | Self::V2_4 => Some(key.as_bytes()),
        }
    }

    const fn year(self) -> &'static str {
        match self {
            Self::V2_2 | Self::V2_3 => YEAR_OF_V2_3,
            Self::V2_4 => DATE_OF_V2_4,
        }
    }
}

// How a 2.4 tag states its frames' sizes: old writers left them plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sizes {
    Plain,
    Synchsafe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Frame {
    id: Vec<u8>,
    flags: [u8; 2],
    body: Vec<u8>,
}

struct Id3v2 {
    version: Version,
    flags: u8,
    frames: Vec<Frame>,
    // What lies behind the padding.
    tail: Vec<u8>,
    changed: bool,
}

// A field as the tag keeps it: a frame of its own, or a described user text.
#[derive(Debug, Clone, Copy)]
enum Field {
    Recording,
    Date,
    Frame(&'static [u8]),
    UserText(&'static str),
}

impl Id3v2 {
    const fn new() -> Self {
        Self {
            version: Version::V2_4,
            flags: 0,
            frames: Vec::new(),
            tail: Vec::new(),
            changed: false,
        }
    }

    fn parse(tag: &[u8]) -> Result<Self, RetagError> {
        let (header, body) = tag
            .split_at_checked(HEADER_BYTES)
            .ok_or(RetagError::Layout("an ID3v2 tag shorter than its header"))?;
        let version = match header[VERSION_AT] {
            2 => Ok(Version::V2_2),
            3 => Ok(Version::V2_3),
            4 => Ok(Version::V2_4),
            _ => Err(RetagError::Layout("an unknown ID3v2 version")),
        }?;
        let flags = header[FLAGS_AT];
        let extended = flags & FLAG_EXTENDED != 0;
        if version == Version::V2_2 && extended {
            return Err(RetagError::Layout("an ID3v2.2 tag that is packed"));
        }
        let body = if flags & FLAG_FOOTER != 0 && version == Version::V2_4 {
            &body[..body.len().saturating_sub(HEADER_BYTES)]
        } else {
            body
        };
        let unsynchronised = flags & FLAG_UNSYNCHRONISED != 0;
        let body = if unsynchronised && version != Version::V2_4 {
            synchronised(body)
        } else {
            body.to_vec()
        };
        let frames_at = if extended {
            extended_header(version, &body)
        } else {
            Some(0)
        }
        .filter(|at| *at <= body.len())
        .ok_or(RetagError::Layout("an extended ID3v2 header out of place"))?;
        let (mut frames, tail) = frames(version, &body[frames_at..])
            .ok_or(RetagError::Layout("ID3v2 frames that do not end"))?;
        // 2.4 says it of every frame, which stops being true with the first of
        // cider's, so each of the tag's own says it for itself.
        if unsynchronised && version == Version::V2_4 {
            for frame in &mut frames {
                frame.flags[1] |= FRAME_UNSYNCHRONISED;
            }
        }
        Ok(Self {
            version,
            flags: flags & !(FLAG_EXTENDED | FLAG_FOOTER | FLAG_UNSYNCHRONISED),
            frames,
            tail,
            changed: false,
        })
    }

    // The tag in the `held` bytes it had, or with a little padding.
    fn to_bytes(&self, held: usize) -> Result<Vec<u8>, RetagError> {
        const TOO_LONG: RetagError = RetagError::Layout("more than an ID3v2 tag holds");
        let mut frames = Vec::new();
        for frame in &self.frames {
            let size = match self.version {
                Version::V2_2 => u32::try_from(frame.body.len())
                    .ok()
                    .map(u32::to_be_bytes)
                    .filter(|size| size[0] == 0)
                    .map(|size| size[1..].to_vec()),
                Version::V2_3 => u32::try_from(frame.body.len())
                    .ok()
                    .map(|size| size.to_be_bytes().to_vec()),
                Version::V2_4 => to_synchsafe(frame.body.len()).map(|size| size.to_vec()),
            }
            .ok_or(TOO_LONG)?;
            frames.extend_from_slice(&frame.id);
            frames.extend_from_slice(&size);
            if self.version != Version::V2_2 {
                frames.extend_from_slice(&frame.flags);
            }
            frames.extend_from_slice(&frame.body);
        }
        let padding = held
            .checked_sub(HEADER_BYTES)
            .and_then(|room| room.checked_sub(frames.len()))
            .and_then(|room| room.checked_sub(self.tail.len()))
            .unwrap_or(NEW_PADDING_BYTES);
        let size = to_synchsafe(frames.len().strict_add(padding).strict_add(self.tail.len()))
            .ok_or(TOO_LONG)?;
        Ok([
            MAGIC,
            &[self.version.number(), 0, self.flags],
            &size,
            &frames,
            &vec![0; padding],
            &self.tail,
        ]
        .concat())
    }

    fn field(&self, key: &'static str) -> Option<Field> {
        match key {
            UNIQUE_FILE_ID => Some(Field::Recording),
            DATE_OF_V2_4 => Some(Field::Date),
            // Every text frame's id opens with a T and has four letters.
            _ if key.len() == Version::V2_4.id_bytes() && key.starts_with('T') => {
                self.version.id(key).map(Field::Frame)
            }
            _ => Some(Field::UserText(key)),
        }
    }

    fn holds(&self, frame: &Frame, field: Field) -> bool {
        let is = |key: &'static str| self.version.id(key).is_some_and(|id| frame.id == id);
        match field {
            Field::Recording => is(UNIQUE_FILE_ID) && recording(&frame.body).is_some(),
            Field::Date => [YEAR_OF_V2_3, DATE_OF_V2_4]
                .into_iter()
                .chain(BESIDE_THE_YEAR)
                .any(is),
            Field::Frame(id) => frame.id == id,
            Field::UserText(description) => {
                is(USER_TEXT)
                    && self
                        .texts(frame)
                        .is_some_and(|texts| texts[0].eq_ignore_ascii_case(description))
            }
        }
    }

    // The texts of a frame, one at least; `None` for one that is packed or
    // encrypted.
    fn texts(&self, frame: &Frame) -> Option<Vec<String>> {
        let body = self.plain(frame)?;
        let (encoding, text) = body.split_first()?;
        let decoded = decode(*encoding, text);
        let kept = decoded.trim_end_matches('\0');
        Some(
            kept.split('\0')
                .map(|text| text.trim_start_matches('\u{FEFF}').to_owned())
                .collect(),
        )
    }

    // A frame's body without what its flags put before it.
    fn plain(&self, frame: &Frame) -> Option<Vec<u8>> {
        const V2_3_PACKED: u8 = 0x80 | 0x40;
        const V2_3_GROUPED: u8 = 0x20;
        const V2_4_GROUPED: u8 = 0x40;
        const V2_4_PACKED: u8 = 0x08 | 0x04;
        const V2_4_STATES_LENGTH: u8 = 0x01;
        let flags = frame.flags[1];
        let has = |flag: u8| flags & flag != 0;
        let before = |bytes: usize| frame.body.get(bytes..).map(<[u8]>::to_vec);
        match self.version {
            Version::V2_2 => before(0),
            Version::V2_3 if has(V2_3_PACKED) => None,
            Version::V2_3 => before(usize::from(has(V2_3_GROUPED))),
            Version::V2_4 if has(V2_4_PACKED) => None,
            Version::V2_4 => {
                let stated = if has(V2_4_STATES_LENGTH) {
                    SIZE_BYTES
                } else {
                    0
                };
                before(usize::from(has(V2_4_GROUPED)).strict_add(stated)).map(|body| {
                    if has(FRAME_UNSYNCHRONISED) {
                        synchronised(&body)
                    } else {
                        body
                    }
                })
            }
        }
    }

    // The year frame of the tag's own version first, then one of another
    // version that says something else: some players believe that one.
    fn dates(&self) -> Vec<String> {
        let of = |key: &'static str| {
            self.frames
                .iter()
                .filter(move |frame| self.version.id(key).is_some_and(|id| frame.id == id))
                .flat_map(|frame| {
                    self.texts(frame)
                        .unwrap_or_else(|| vec![UNREADABLE.to_owned()])
                })
                .collect::<Vec<String>>()
        };
        let own = of(self.version.year());
        let foreign = match self.version {
            Version::V2_4 => of(YEAR_OF_V2_3),
            Version::V2_2 | Version::V2_3 => of(DATE_OF_V2_4),
        };
        let year = own.first().and_then(|date| date.get(..YEAR_DIGITS));
        let differing: Vec<String> = foreign
            .into_iter()
            .filter(|date| !year.is_some_and(|year| date.starts_with(year)))
            .collect();
        [own, differing].concat()
    }

    fn put_frame(&mut self, field: Field, key: &'static str, body: Vec<u8>) {
        if let Some(id) = self.version.id(key) {
            let at = self
                .frames
                .iter()
                .position(|frame| self.holds(frame, field))
                .unwrap_or(self.frames.len());
            self.drop_frames(field);
            self.frames.insert(
                at,
                Frame {
                    id: id.to_vec(),
                    flags: [0; 2],
                    body,
                },
            );
            self.changed = true;
        }
    }

    fn drop_frames(&mut self, field: Field) {
        let kept: Vec<bool> = self
            .frames
            .iter()
            .map(|frame| !self.holds(frame, field))
            .collect();
        self.changed |= kept.contains(&false);
        let mut kept = kept.into_iter();
        self.frames.retain(|_frame| kept.next().unwrap_or(true));
    }

    // 2.4 in UTF-8, which needs no unsynchronisation; the older ones know only
    // Latin-1 and UTF-16.
    fn encoded(&self, texts: &[&str]) -> Vec<u8> {
        let latin_1: Option<Vec<Vec<u8>>> = texts
            .iter()
            .map(|text| {
                text.chars()
                    .map(|letter| u8::try_from(letter).ok())
                    .collect()
            })
            .collect();
        match (self.version, latin_1) {
            (Version::V2_4, _) => [&[UTF_8][..], texts.join("\0").as_bytes()].concat(),
            (_, Some(latin_1)) => [&[LATIN_1][..], &latin_1.join(&0)].concat(),
            (_, None) => {
                let marked: Vec<Vec<u8>> = texts
                    .iter()
                    .map(|text| {
                        LITTLE_ENDIAN_MARK
                            .into_iter()
                            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
                            .collect()
                    })
                    .collect();
                [&[UTF_16][..], &marked.join(&[0, 0][..])].concat()
            }
        }
    }
}

impl Head for Id3v2 {
    const TYPE: TagType = TagType::Id3v2;
    const SPELLINGS: Spellings = Spellings {
        album_artists: &[
            "ALBUMARTIST",
            "ALBUM ARTIST",
            "ALBUM_ARTIST",
            "ALBUMARTISTS",
        ],
        disc_totals: &["TOTALDISCS", "DISCTOTAL"],
        track_totals: &["TOTALTRACKS", "TRACKTOTAL"],
        recordings: &[
            "MusicBrainz Recording Id",
            "MusicBrainz Track Id",
            "MUSICBRAINZ_TRACKID",
            "MUSICBRAINZ_RECORDINGID",
        ],
        releases: &["MUSICBRAINZ_ALBUMID"],
        release_tracks: &["MUSICBRAINZ_RELEASETRACKID"],
        source_release: &["TORY"],
    };

    // lofty keeps the recording's frame out of its key table.
    fn native(key: ItemKey) -> Option<&'static str> {
        if key == ItemKey::MusicBrainzRecordingId {
            Some(UNIQUE_FILE_ID)
        } else {
            key.map_key(Self::TYPE)
        }
    }

    fn values(&self, key: &'static str) -> Vec<String> {
        match self.field(key) {
            None => Vec::new(),
            Some(Field::Date) => self.dates(),
            Some(field) => self
                .frames
                .iter()
                .filter(|frame| self.holds(frame, field))
                .flat_map(|frame| match field {
                    Field::Recording => recording(&frame.body)
                        .into_iter()
                        .map(|id| String::from_utf8_lossy(id).into_owned())
                        .collect(),
                    Field::UserText(_) => self
                        .texts(frame)
                        .map(|texts| texts[1..].to_vec())
                        .unwrap_or_default(),
                    Field::Date | Field::Frame(_) => self
                        .texts(frame)
                        .unwrap_or_else(|| vec![UNREADABLE.to_owned()]),
                })
                .collect(),
        }
    }

    fn put(&mut self, key: &'static str, value: &str) {
        match self.field(key) {
            None => {}
            Some(field @ Field::Recording) => {
                let body = [MUSICBRAINZ, &[0], value.as_bytes()].concat();
                self.put_frame(field, UNIQUE_FILE_ID, body);
            }
            Some(field @ Field::Date) => {
                let body = self.encoded(&[value]);
                self.put_frame(field, self.version.year(), body);
            }
            Some(field @ Field::Frame(_)) => {
                let body = self.encoded(&[value]);
                self.put_frame(field, key, body);
            }
            Some(field @ Field::UserText(description)) => {
                let body = self.encoded(&[description, value]);
                self.put_frame(field, USER_TEXT, body);
            }
        }
    }

    fn remove(&mut self, key: &'static str) {
        if let Some(field) = self.field(key) {
            self.drop_frames(field);
        }
    }

    fn put_number(&mut self, key: &'static str, number: u16, total: u16) {
        self.put(key, &format!("{number}/{total}"));
    }
}

// `older` reads what a tag of another kind names, which a player no longer reads
// beside a new ID3v2 one.
pub fn edit_blocking<F>(
    file: &mut File,
    path_end: u64,
    wanted: &TitleTags,
    older: F,
) -> Result<Edit, RetagError>
where
    F: FnOnce() -> Result<MusicTags, RetagError>,
{
    let places = payload::id3v2_tags_blocking(file, path_end)
        .map_err(RetagError::Read)?
        .ok_or(RetagError::Layout("an ID3v2 tag that runs past the file"))?;
    if places.is_empty() {
        first_tag(wanted, older()?)
    } else {
        rewritten_blocking(file, &places, wanted)
    }
}

fn first_tag(wanted: &TitleTags, older: MusicTags) -> Result<Edit, RetagError> {
    let mut tag = Id3v2::new();
    for (key, value) in [
        (ItemKey::TrackTitle, older.title),
        (ItemKey::TrackArtist, older.artist),
        (
            ItemKey::MusicBrainzRecordingId,
            older.recording_mbid.map(|id| id.to_string()),
        ),
    ] {
        if let Some((key, value)) = Id3v2::native(key).zip(value) {
            tag.put(key, &value);
        }
    }
    head::name(wanted, std::slice::from_mut(&mut tag));
    tag.to_bytes(0)
        .map(|bytes| Edit::new(vec![Splice { at: 0..0, bytes }]))
}

fn rewritten_blocking(
    file: &mut File,
    places: &[Range<u64>],
    wanted: &TitleTags,
) -> Result<Edit, RetagError> {
    let mut tags = places
        .iter()
        .map(|place| {
            payload::read_at_blocking(file, place.start, place.end.strict_sub(place.start))
                .map_err(RetagError::Read)
                .and_then(|tag| Id3v2::parse(&tag))
        })
        .collect::<Result<Vec<Id3v2>, RetagError>>()?;
    if head::name(wanted, &mut tags) {
        tags.iter()
            .zip(places)
            .filter(|(tag, _place)| tag.changed)
            .map(|(tag, place)| {
                let held = usize::try_from(place.end.strict_sub(place.start)).unwrap_or(0);
                tag.to_bytes(held).map(|bytes| Splice {
                    at: place.clone(),
                    bytes,
                })
            })
            .collect::<Result<Vec<Splice>, RetagError>>()
            .map(Edit::new)
    } else {
        Ok(Edit::default())
    }
}

// Where the frames begin behind an extended header.
fn extended_header(version: Version, body: &[u8]) -> Option<usize> {
    let size = body.first_chunk::<SIZE_BYTES>()?;
    match version {
        // The size counts itself in 2.4 alone.
        Version::V2_4 => from_synchsafe(*size).filter(|size| SIZE_BYTES < *size),
        Version::V2_2 | Version::V2_3 => usize::try_from(u32::from_be_bytes(*size))
            .ok()?
            .checked_add(SIZE_BYTES),
    }
}

// The frames, and what lies behind their padding; `None` for a walk that does
// not end on padding or on the end. Of a 2.4 tag's two size forms the one whose
// walk ends counts.
fn frames(version: Version, body: &[u8]) -> Option<(Vec<Frame>, Vec<u8>)> {
    match version {
        Version::V2_4 => {
            walk(version, Sizes::Synchsafe, body).or_else(|| walk(version, Sizes::Plain, body))
        }
        Version::V2_2 | Version::V2_3 => walk(version, Sizes::Plain, body),
    }
}

fn walk(version: Version, sizes: Sizes, body: &[u8]) -> Option<(Vec<Frame>, Vec<u8>)> {
    let mut frames = Vec::new();
    let mut rest = body;
    while rest.first().is_some_and(|byte| *byte != 0) {
        let (header, behind) = rest.split_at_checked(version.frame_header_bytes())?;
        let (id, header) = header.split_at_checked(version.id_bytes())?;
        if !id
            .iter()
            .all(|letter| letter.is_ascii_uppercase() || letter.is_ascii_digit())
        {
            return None;
        }
        let (size, flags) = match (version, header) {
            (Version::V2_2, [high, middle, low]) => (
                usize::try_from(u32::from_be_bytes([0, *high, *middle, *low])).ok()?,
                [0; 2],
            ),
            (_, [first, second, third, fourth, status, format]) => {
                let size = [*first, *second, *third, *fourth];
                let size = match sizes {
                    Sizes::Plain => usize::try_from(u32::from_be_bytes(size)).ok()?,
                    Sizes::Synchsafe => from_synchsafe(size)?,
                };
                (size, [*status, *format])
            }
            _ => return None,
        };
        let (frame, behind) = behind.split_at_checked(size)?;
        frames.push(Frame {
            id: id.to_vec(),
            flags,
            body: frame.to_vec(),
        });
        rest = behind;
    }
    let tail = rest
        .iter()
        .position(|byte| *byte != 0)
        .map_or_else(Vec::new, |at| rest[at..].to_vec());
    Some((frames, tail))
}

fn recording(body: &[u8]) -> Option<&[u8]> {
    body.strip_prefix(MUSICBRAINZ)?.strip_prefix(&[0])
}

fn synchronised(bytes: &[u8]) -> Vec<u8> {
    let mut whole = Vec::with_capacity(bytes.len());
    let mut after_ones = false;
    for byte in bytes {
        if !(after_ones && *byte == 0) {
            whole.push(*byte);
        }
        after_ones = *byte == u8::MAX;
    }
    whole
}

fn decode(encoding: u8, text: &[u8]) -> String {
    let wide = |text: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = text
            .chunks_exact(2)
            .map(|pair| unit([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    };
    match encoding {
        LATIN_1 => text.iter().copied().map(char::from).collect(),
        UTF_16 if text.starts_with(&BIG_ENDIAN_MARK) => wide(text, u16::from_be_bytes),
        UTF_16 => wide(text, u16::from_le_bytes),
        UTF_16_BE => wide(text, u16::from_be_bytes),
        UTF_8 => String::from_utf8_lossy(text).into_owned(),
        _ => UNREADABLE.to_owned(),
    }
}

fn from_synchsafe(size: [u8; SIZE_BYTES]) -> Option<usize> {
    size.iter().try_fold(0_usize, |sum, byte| {
        (byte & SYNCHSAFE_HIGH == 0).then(|| (sum << SYNCHSAFE_BITS) | usize::from(*byte))
    })
}

fn to_synchsafe(size: usize) -> Option<[u8; SIZE_BYTES]> {
    let seven = |shift: u32| u8::try_from((size >> (shift * SYNCHSAFE_BITS)) & 0x7F).ok();
    if size <= MAX_SYNCHSAFE {
        Some([seven(3)?, seven(2)?, seven(1)?, seven(0)?])
    } else {
        None
    }
}

#[cfg(test)]
mod test;
