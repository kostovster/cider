//! An MP3's ID3v2 tags, frame by frame as they are written: 2.2, 2.3 and 2.4,
//! each written back in its own version.

use std::fs::File;
use std::io::{Cursor, Read, Seek};
use std::ops::Range;

use lofty::tag::{ItemKey, TagType};

use crate::music::octets::{self, from_synchsafe, length, read_at_blocking, to_synchsafe};
use crate::music::parse::MusicTags;
use crate::music::payload::{self, ID3V2_FOOTER_FLAG, ID3V2_HEADER_BYTES, ID3V2_MAGIC, Id3v2Place};

use super::edit::{self, Edit, Piece, Splice};
use super::head::{self, Head, Spellings};
use super::{RetagError, TitleTags};

const FLAG_UNSYNCHRONISED: u8 = 0x80;
// Compression of the whole tag in 2.2, an extended header since.
const FLAG_EXTENDED: u8 = 0x40;
// The least a byte behind one of all ones is where sound begins.
const SOUND_OPENS: u8 = 0xE0;
// Of a 2.4 frame's second flag byte.
const FRAME_UNSYNCHRONISED: u8 = 0x02;
const SIZE_BYTES: usize = 4;
const EXTENDED_SIZE_BYTES: u64 = 4;
// Room for the next change of a tag that had too little left.
const NEW_PADDING_BYTES: u64 = 1024;
// What a stranger's song may make cider hold in memory, all its tags together: a
// name is far shorter than the longest field read, a song has far fewer frames,
// and only a tag that has to be undone is read whole.
const MAX_FIELD_BYTES: u64 = 1024 * 1024;
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
const MAX_UNDONE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FRAMES: usize = 10_000;
const DO_NOT_END: RetagError = RetagError::Layout("ID3v2 frames that do not end");
const TOO_LONG: RetagError = RetagError::Layout("more than an ID3v2 tag of a song holds");
const UNTOLD: RetagError = RetagError::Layout("an ID3v2 tag that may or may not be unsynchronised");
const MUSICBRAINZ: &[u8] = b"http://musicbrainz.org";
const UNIQUE_FILE_ID: &str = "UFID";
const USER_TEXT: &str = "TXXX";
const YEAR_OF_V2_3: &str = "TYER";
const DATE_OF_V2_4: &str = "TDRC";
// Every frame that says when, whichever version it is of: 2.3 keeps the day and
// the hour beside the year, wrong once that changes.
const DATES: [&str; 4] = [YEAR_OF_V2_3, DATE_OF_V2_4, "TDAT", "TIME"];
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
const OWN_IDS: [&str; 21] = [
    "TALB",
    "TPE2",
    "TIT2",
    "TRCK",
    "TPOS",
    "TDRC",
    "TYER",
    "TDAT",
    "TIME",
    "TSOA",
    "TSO2",
    "TSOT",
    "TCMP",
    "TPUB",
    "TMED",
    "TDOR",
    "TORY",
    "TDRL",
    "TSST",
    UNIQUE_FILE_ID,
    USER_TEXT,
];
const NAMES: [ItemKey; 10] = [
    ItemKey::TrackTitle,
    ItemKey::AlbumTitle,
    ItemKey::AlbumArtist,
    ItemKey::DiscNumber,
    ItemKey::TrackNumber,
    ItemKey::RecordingDate,
    ItemKey::MusicBrainzRecordingId,
    ItemKey::MusicBrainzReleaseGroupId,
    ItemKey::MusicBrainzReleaseId,
    ItemKey::MusicBrainzReleaseArtistId,
];
const V2_2_USER_TEXT: &[u8] = b"TXX";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    V2_2,
    V2_3,
    V2_4,
}

impl Version {
    const fn of(number: u8) -> Option<Self> {
        match number {
            2 => Some(Self::V2_2),
            3 => Some(Self::V2_3),
            4 => Some(Self::V2_4),
            _ => None,
        }
    }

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

    const fn frame_header_bytes(self) -> u64 {
        match self {
            Self::V2_2 => 6,
            Self::V2_3 | Self::V2_4 => ID3V2_HEADER_BYTES,
        }
    }

    // Three letters in 2.2, `None` for a frame it does not have.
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

    // Whether cider reads or changes a frame of this id.
    fn is_own(self, id: &[u8]) -> bool {
        OWN_IDS
            .into_iter()
            .any(|own| self.id(own).is_some_and(|own| own == id))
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
    body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Body {
    // Of a frame that is none of cider's, never read.
    At(Range<u64>),
    Read(Vec<u8>),
}

impl Body {
    fn len(&self) -> Option<usize> {
        match self {
            Self::At(at) => usize::try_from(length(at)).ok(),
            Self::Read(bytes) => Some(bytes.len()),
        }
    }
}

// What one song may still make cider hold.
struct Left {
    undone: u64,
    read: u64,
    frames: usize,
}

impl Left {
    const fn new() -> Self {
        Self {
            undone: MAX_UNDONE_BYTES,
            read: MAX_READ_BYTES,
            frames: MAX_FRAMES,
        }
    }
}

/// What a frame is to a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The write may put, change or take it away.
    Written,
    /// It names the song too, so it goes before the others, as it is.
    Name,
    Other,
}

pub struct Id3v2 {
    version: Version,
    flags: u8,
    frames: Vec<Frame>,
    padding: Range<u64>,
    // The body of a tag unsynchronised as a whole, undone, which the ranges
    // then lie in instead of the file.
    undone: Option<Vec<u8>>,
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
    /// What a frame of a tag of this version is to a write of the fields `keys`.
    pub fn role(
        version: u8,
        id: &[u8],
        flags: [u8; 2],
        body: Vec<u8>,
        keys: &[&'static str],
    ) -> Role {
        let frame = Frame {
            id: id.to_vec(),
            flags,
            body: Body::Read(body),
        };
        Version::of(version).map_or(Role::Other, |version| {
            let tag = Self {
                version,
                ..Self::new()
            };
            let is_written = keys
                .iter()
                .filter_map(|key| tag.field(key))
                .any(|field| tag.holds(&frame, field));
            if is_written {
                Role::Written
            } else if tag.is_name(&frame) {
                Role::Name
            } else {
                Role::Other
            }
        })
    }

    /// Whether a frame, as the reader the import uses holds it, is the field of
    /// one of `keys`.
    pub fn is_one_of_lofty_s(frame: &lofty::id3::v2::Frame<'_>, keys: &[&'static str]) -> bool {
        use lofty::id3::v2::Frame;
        let is = |name: &str| keys.iter().any(|key| key.eq_ignore_ascii_case(name));
        match frame {
            Frame::UserText(frame) => is(&frame.description),
            Frame::UniqueFileIdentifier(frame) => {
                is(UNIQUE_FILE_ID) && frame.owner.as_bytes() == MUSICBRAINZ
            }
            _ => {
                let id = frame.id_str();
                // It leaves an id of 2.2 as it stands when it knows no longer one.
                let id = V2_2_IDS
                    .iter()
                    .find(|(_id, short)| *short == id.as_bytes())
                    .map_or(id, |(id, _short)| id);
                is(id) || (DATES.contains(&id) && is(DATE_OF_V2_4))
            }
        }
    }

    const fn new() -> Self {
        Self {
            version: Version::V2_4,
            flags: 0,
            frames: Vec::new(),
            padding: 0..0,
            undone: None,
            changed: false,
        }
    }

    // Reads the heads of the tag's frames and the bodies of cider's own.
    fn parse_blocking(
        file: &mut File,
        place: &Id3v2Place,
        left: &mut Left,
    ) -> Result<Self, RetagError> {
        let version =
            Version::of(place.version).ok_or(RetagError::Layout("an unknown ID3v2 version"))?;
        let (flags, body) = (place.flags, place.body.clone());
        if version == Version::V2_2 && flags & FLAG_EXTENDED != 0 {
            return Err(RetagError::Layout("an ID3v2.2 tag that is packed"));
        }
        if flags & FLAG_UNSYNCHRONISED != 0
            && version != Version::V2_4
            && let Some(tag) = Self::undone_blocking(file, version, flags, &body, left)?
        {
            return Ok(tag);
        }
        Self::read_blocking(file, version, flags, body, left)?.ok_or(DO_NOT_END)
    }

    // The tag read from its body with the unsynchronisation undone; `None` when
    // it was marked as unsynchronised and is not. One that reads to an end as it
    // stands too, over other frames, is refused: the mark can be false, or the
    // sizes be of the bytes as stored.
    fn undone_blocking(
        file: &mut File,
        version: Version,
        flags: u8,
        body: &Range<u64>,
        left: &mut Left,
    ) -> Result<Option<Self>, RetagError> {
        take(&mut left.undone, length(body))?;
        let stands = read_at_blocking(file, body.start, length(body)).map_err(RetagError::Read)?;
        if !is_unsynchronised(&stands) {
            return Ok(None);
        }
        let undone = synchronised(&stands);
        let framed = |body| framed_blocking(body, version, flags, left.frames);
        let as_it_stands = framed(&stands);
        if as_it_stands.is_some() && as_it_stands != framed(&undone) {
            return Err(UNTOLD);
        }
        let end = u64::try_from(undone.len()).map_err(|_err| TOO_LONG)?;
        let mut undone = Cursor::new(undone);
        let tag = Self::read_blocking(&mut undone, version, flags, 0..end, left)?;
        tag.ok_or(DO_NOT_END).map(|tag| {
            Some(Self {
                undone: Some(undone.into_inner()),
                ..tag
            })
        })
    }

    // `None` when its frames do not end where nothing but zeros follows.
    fn read_blocking<S>(
        source: &mut S,
        version: Version,
        flags: u8,
        body: Range<u64>,
        left: &mut Left,
    ) -> Result<Option<Self>, RetagError>
    where
        S: Read + Seek,
    {
        let Some(Walk { mut frames, end }) =
            tag_walk_blocking(source, version, flags, &body, left.frames)?
        else {
            return Ok(None);
        };
        left.frames = left.frames.strict_sub(frames.len());
        read_own_blocking(source, version, &mut frames, &mut left.read)?;
        // 2.4 says it of every frame, which stops being true with the first of
        // cider's, so each of the tag's own says it for itself.
        if flags & FLAG_UNSYNCHRONISED != 0 && version == Version::V2_4 {
            for frame in &mut frames {
                frame.flags[1] |= FRAME_UNSYNCHRONISED;
            }
        }
        Ok(Some(Self {
            version,
            flags: flags & !(FLAG_EXTENDED | ID3V2_FOOTER_FLAG | FLAG_UNSYNCHRONISED),
            frames,
            padding: end..body.end,
            undone: None,
            changed: false,
        }))
    }

    // The frames that name the song, then the others, each in their order: a
    // reader that stops at a frame it cannot read has the names by then.
    fn names_first(&self) -> impl Iterator<Item = &Frame> {
        let (first, others): (Vec<&Frame>, Vec<&Frame>) =
            self.frames.iter().partition(|frame| self.is_name(frame));
        first.into_iter().chain(others)
    }

    fn is_name(&self, frame: &Frame) -> bool {
        NAMES
            .into_iter()
            .filter_map(Self::native)
            .filter_map(|key| self.field(key))
            .any(|field| self.holds(frame, field))
    }

    // The tag in the `held` bytes it had, or with a little padding.
    fn pieces(&self, held: u64) -> Result<Vec<Piece<'_>>, RetagError> {
        let mut pieces = Vec::with_capacity(self.frames.len().strict_mul(2));
        let mut size = 0_u64;
        for frame in self.names_first() {
            let header = self.frame_header(frame).ok_or(TOO_LONG)?;
            let body = frame.body.len().ok_or(TOO_LONG)?;
            size = u64::try_from(header.len().strict_add(body))
                .ok()
                .and_then(|frame| size.checked_add(frame))
                .ok_or(TOO_LONG)?;
            pieces.push(Piece::New(header.into()));
            pieces.push(match &frame.body {
                Body::At(at) => self.kept(at)?,
                Body::Read(bytes) => Piece::New(bytes.into()),
            });
        }
        let room = held
            .checked_sub(ID3V2_HEADER_BYTES)
            .and_then(|room| room.checked_sub(size))
            .unwrap_or(NEW_PADDING_BYTES);
        let kept = room.min(length(&self.padding));
        let added = room.strict_sub(kept).min(MAX_READ_BYTES);
        pieces.push(Piece::New(zeros(added)?.into()));
        pieces.push(self.kept(&(self.padding.end.strict_sub(kept)..self.padding.end))?);

        let size = size
            .checked_add(kept.strict_add(added))
            .and_then(to_synchsafe)
            .ok_or(TOO_LONG)?;
        let header = [ID3V2_MAGIC, &[self.version.number(), 0, self.flags], &size].concat();
        pieces.insert(0, Piece::New(header.into()));
        Ok(pieces)
    }

    fn kept(&self, at: &Range<u64>) -> Result<Piece<'_>, RetagError> {
        match &self.undone {
            None => Ok(Piece::Kept(at.clone())),
            Some(undone) => {
                let index = |at: u64| usize::try_from(at).map_err(|_err| TOO_LONG);
                undone
                    .get(index(at.start)?..index(at.end)?)
                    .map(|bytes| Piece::New(bytes.into()))
                    .ok_or(TOO_LONG)
            }
        }
    }

    fn frame_header(&self, frame: &Frame) -> Option<Vec<u8>> {
        let len = frame.body.len()?;
        let plain = u32::try_from(len).ok().map(u32::to_be_bytes);
        match self.version {
            Version::V2_2 => plain
                .filter(|size| size[0] == 0)
                .map(|size| [&frame.id, &size[1..]].concat()),
            Version::V2_3 => plain.map(|size| [&frame.id, &size[..], &frame.flags].concat()),
            Version::V2_4 => to_synchsafe(u64::try_from(len).ok()?)
                .map(|size| [&frame.id, &size[..], &frame.flags].concat()),
        }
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
            Field::Recording => is(UNIQUE_FILE_ID) && self.recording(frame).is_some(),
            Field::Date => DATES.into_iter().any(is),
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

    fn recording(&self, frame: &Frame) -> Option<String> {
        let body = self.plain(frame)?;
        let id = body.strip_prefix(MUSICBRAINZ)?.strip_prefix(&[0])?;
        Some(String::from_utf8_lossy(id).into_owned())
    }

    // The ids of the song itself, and one for each frame that may hold it and
    // does not say, so that none is ever put beside the song's own.
    fn recordings(&self) -> Vec<String> {
        let may_hold = |frame: &&Frame| {
            [UNIQUE_FILE_ID, USER_TEXT]
                .into_iter()
                .filter_map(|key| self.version.id(key))
                .any(|id| frame.id == id)
        };
        let is_unreadable =
            |frame: &Frame| matches!(frame.body, Body::Read(_)) && self.plain(frame).is_none();
        self.frames
            .iter()
            .filter(may_hold)
            .filter_map(|frame| {
                self.recording(frame)
                    .or_else(|| is_unreadable(frame).then(|| UNREADABLE.to_owned()))
            })
            .collect()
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
        let Body::Read(body) = &frame.body else {
            return None;
        };
        let before = |bytes: usize| body.get(bytes..).map(<[u8]>::to_vec);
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
                    body: Body::Read(body),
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
            Some(Field::Recording) => self.recordings(),
            Some(field) => self
                .frames
                .iter()
                .filter(|frame| self.holds(frame, field))
                .flat_map(|frame| match field {
                    Field::UserText(_) => self
                        .texts(frame)
                        .map(|texts| texts[1..].to_vec())
                        .unwrap_or_default(),
                    Field::Recording | Field::Date | Field::Frame(_) => self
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
                let year = value.get(..YEAR_DIGITS).unwrap_or(value);
                let body = self.encoded(&[match self.version {
                    Version::V2_4 => value,
                    Version::V2_2 | Version::V2_3 => year,
                }]);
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
        .ok_or(RetagError::Layout("an ID3v2 tag that does not end"))?;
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
    tag.pieces(0)
        .map(|pieces| Edit::new(edit::in_place_of(&(0..0), pieces)))
}

fn rewritten_blocking(
    file: &mut File,
    places: &[Id3v2Place],
    wanted: &TitleTags,
) -> Result<Edit, RetagError> {
    let mut left = Left::new();
    let mut tags = places
        .iter()
        .map(|place| Id3v2::parse_blocking(file, place, &mut left))
        .collect::<Result<Vec<Id3v2>, RetagError>>()?;
    if head::name(wanted, &mut tags) {
        tags.iter()
            .zip(places)
            .filter(|(tag, _place)| tag.changed)
            .map(|(tag, place)| {
                tag.pieces(length(&place.whole))
                    .map(|pieces| edit::in_place_of(&place.whole, pieces))
            })
            .collect::<Result<Vec<Vec<Splice>>, RetagError>>()
            .map(|splices| Edit::new(splices.into_iter().flatten().collect()))
    } else {
        Ok(Edit::default())
    }
}

fn take(left: &mut u64, len: u64) -> Result<(), RetagError> {
    *left = left.checked_sub(len).ok_or(TOO_LONG)?;
    Ok(())
}

// Where the frames begin behind an extended header; `None` when that lies out
// of the tag.
fn behind_extended_header_blocking<S>(
    source: &mut S,
    version: Version,
    body: &Range<u64>,
) -> Result<Option<u64>, RetagError>
where
    S: Read + Seek,
{
    if length(body) < EXTENDED_SIZE_BYTES {
        return Ok(None);
    }
    let stated =
        read_at_blocking(source, body.start, EXTENDED_SIZE_BYTES).map_err(RetagError::Read)?;
    // The size counts itself in 2.4 alone.
    let len = stated.first_chunk().and_then(|size| match version {
        Version::V2_4 => from_synchsafe(*size).filter(|size| EXTENDED_SIZE_BYTES < *size),
        Version::V2_2 | Version::V2_3 => {
            u64::from(u32::from_be_bytes(*size)).checked_add(EXTENDED_SIZE_BYTES)
        }
    });
    Ok(len
        .and_then(|len| body.start.checked_add(len))
        .filter(|start| *start <= body.end))
}

#[derive(Debug, PartialEq, Eq)]
struct Walk {
    frames: Vec<Frame>,
    end: u64,
}

// A body held in memory up to where its frames end; `None` when they do not.
fn framed_blocking(body: &[u8], version: Version, flags: u8, most: usize) -> Option<&[u8]> {
    let within = 0..u64::try_from(body.len()).ok()?;
    let walk = tag_walk_blocking(&mut Cursor::new(body), version, flags, &within, most).ok()??;
    body.get(..usize::try_from(walk.end).ok()?)
}

// `None` when the frames of a tag's body do not end.
fn tag_walk_blocking<S>(
    source: &mut S,
    version: Version,
    flags: u8,
    body: &Range<u64>,
    most: usize,
) -> Result<Option<Walk>, RetagError>
where
    S: Read + Seek,
{
    let start = if flags & FLAG_EXTENDED == 0 {
        Some(body.start)
    } else {
        behind_extended_header_blocking(source, version, body)?
    }
    .ok_or(RetagError::Layout("an extended ID3v2 header out of place"))?;
    frames_blocking(source, version, &(start..body.end), most)
}

// `None` when they do not end. 2.4 states its sizes synchsafe, yet old writers
// left them plain, and one tag can read to an end both ways.
fn frames_blocking<S>(
    source: &mut S,
    version: Version,
    within: &Range<u64>,
    most: usize,
) -> Result<Option<Walk>, RetagError>
where
    S: Read + Seek,
{
    let plain = walk_blocking(source, version, Sizes::Plain, within, most)?;
    let synchsafe = match version {
        Version::V2_4 => walk_blocking(source, version, Sizes::Synchsafe, within, most)?,
        Version::V2_2 | Version::V2_3 => None,
    };
    match (synchsafe, plain) {
        // A plain size that reaches further took the padding for its frame's.
        (Some(synchsafe), Some(plain)) if synchsafe.end < plain.end || synchsafe == plain => {
            Ok(Some(synchsafe))
        }
        (Some(_synchsafe), Some(_plain)) => {
            Err(RetagError::Layout("ID3v2 frames that read two ways"))
        }
        (synchsafe, plain) => Ok(synchsafe.or(plain)),
    }
}

// The frames up to the end or to where nothing but zeros follows; `None` for a
// walk that ends nowhere or holds more than `most`.
fn walk_blocking<S>(
    source: &mut S,
    version: Version,
    sizes: Sizes,
    within: &Range<u64>,
    most: usize,
) -> Result<Option<Walk>, RetagError>
where
    S: Read + Seek,
{
    let mut frames = Vec::new();
    let mut at = within.start;
    while at < within.end {
        let left = within.end.strict_sub(at);
        let header = read_at_blocking(source, at, left.min(version.frame_header_bytes()))
            .map_err(RetagError::Read)?;
        if header[0] == 0 {
            break;
        }
        let Some((frame, end)) = frame_at(version, sizes, &header, at)
            .filter(|(_frame, end)| *end <= within.end && frames.len() < most)
        else {
            return Ok(None);
        };
        frames.push(frame);
        at = end;
    }
    let is_ended = octets::zeros_end_blocking(source, &(at..within.end))
        .map_err(RetagError::Read)?
        == within.end;
    Ok(is_ended.then_some(Walk { frames, end: at }))
}

// The frame whose header stands at `at`, and where it ends.
fn frame_at(version: Version, sizes: Sizes, header: &[u8], at: u64) -> Option<(Frame, u64)> {
    let (id, rest) = header.split_at_checked(version.id_bytes())?;
    let (size, flags) = match (version, rest) {
        (Version::V2_2, [high, middle, low]) => (
            Some(u64::from(u32::from_be_bytes([0, *high, *middle, *low]))),
            [0; 2],
        ),
        (_, [first, second, third, fourth, status, format]) => {
            let size = [*first, *second, *third, *fourth];
            let size = match sizes {
                Sizes::Plain => Some(u64::from(u32::from_be_bytes(size))),
                Sizes::Synchsafe => from_synchsafe(size),
            };
            (size, [*status, *format])
        }
        _ => (None, [0; 2]),
    };
    let body = at.checked_add(version.frame_header_bytes())?;
    let end = body.checked_add(size?)?;
    let named = id
        .iter()
        .all(|letter| letter.is_ascii_uppercase() || letter.is_ascii_digit());
    named.then(|| {
        let frame = Frame {
            id: id.to_vec(),
            flags,
            body: Body::At(body..end),
        };
        (frame, end)
    })
}

// A user text too long to be a name stays unread: what it is called says that
// it is none of cider's.
fn read_own_blocking<S>(
    source: &mut S,
    version: Version,
    frames: &mut [Frame],
    left: &mut u64,
) -> Result<(), RetagError>
where
    S: Read + Seek,
{
    for frame in frames.iter_mut().filter(|frame| version.is_own(&frame.id)) {
        let Body::At(at) = &frame.body else {
            continue;
        };
        let len = length(at);
        if MAX_FIELD_BYTES < len {
            if version.id(USER_TEXT).is_some_and(|id| frame.id == id) {
                continue;
            }
            return Err(TOO_LONG);
        }
        take(left, len)?;
        let bytes = read_at_blocking(source, at.start, len).map_err(RetagError::Read)?;
        frame.body = Body::Read(bytes);
    }
    Ok(())
}

fn zeros(len: u64) -> Result<Vec<u8>, RetagError> {
    usize::try_from(len)
        .map(|len| vec![0; len])
        .map_err(|_err| TOO_LONG)
}

// A body that was made so holds no byte that could open a frame of sound.
fn is_unsynchronised(body: &[u8]) -> bool {
    !body
        .windows(2)
        .any(|pair| pair[0] == u8::MAX && SOUND_OPENS <= pair[1])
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

#[cfg(test)]
mod test;
