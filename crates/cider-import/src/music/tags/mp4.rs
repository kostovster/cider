//! An MP4's metadata list, field by field: only cider's own fields are changed,
//! and every other atom keeps its bytes and its place among the others.

use std::fs::File;
use std::ops::Range;

use lofty::tag::TagType;

use crate::music::octets::{big_endian, length, read_at_blocking};
use crate::music::payload::{
    self, Atom, MP4_HEADER_BYTES, MP4_LARGE_SIZE, MP4_LARGE_SIZE_BYTES, MP4_MOVIE, MP4_TO_END,
};

use super::edit::{self, Edit, Piece, Splice};
use super::head::{self, Head, Numbered, Spellings};
use super::{RetagError, TitleTags};

const HEADER_LEN: usize = 8;
const SIZE_BYTES: u64 = 4;
const LARGE_SIZE_AT: u64 = 8;
// The version and flags that open a full atom.
const FULL_ATOM_BYTES: u64 = 4;
const NOTHING_SET: [u8; 4] = [0; 4];
// Room for the next change of a song that had too little left.
const NEW_FREE_BYTES: u64 = 1024;
// What a stranger's song may make cider hold in memory: a name is far shorter
// than the longest field read, and an hour of sound states its chunks in a few
// hundred kilobytes.
const MAX_FIELD_BYTES: u64 = 1024 * 1024;
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
const MAX_OFFSETS_BYTES: u64 = 32 * 1024 * 1024;
const USER_DATA: [u8; 4] = *b"udta";
const METADATA: [u8; 4] = *b"meta";
const LIST: [u8; 4] = *b"ilst";
const FREE: [u8; 4] = *b"free";
const DATA: [u8; 4] = *b"data";
// What a song cut into fragments holds beside its movie, or inside it.
const FRAGMENTS: [[u8; 4]; 4] = [*b"moof", *b"sidx", *b"mfra", *b"mvex"];
const ITEM_LOCATIONS: [u8; 4] = *b"iloc";
const FREE_FORM: [u8; 4] = *b"----";
const FREE_FORM_PREFIX: &str = "----:com.apple.iTunes:";
const FREE_FORM_MEAN: &[u8] = b"com.apple.iTunes";
const MEAN: [u8; 4] = *b"mean";
const NAME: [u8; 4] = *b"name";
// The kinds of the fields cider reads or changes, free-form ones by their name.
const OWN_KINDS: [[u8; 4]; 11] = [
    *b"\xA9alb",
    *b"aART",
    *b"\xA9nam",
    *b"trkn",
    *b"disk",
    *b"\xA9day",
    *b"soal",
    *b"soaa",
    *b"sonm",
    *b"cpil",
    FREE_FORM,
];
const COMPILATION: &str = "cpil";
const TRACK_NUMBER: &str = "trkn";
// A value's type and its locale stand before it.
const VALUE_AT: usize = 8;
const UTF_8: u32 = 1;
const UTF_16: u32 = 2;
const INTEGER: u32 = 21;
const BINARY: u32 = 0;
const NUMBER_AT: usize = 2;
const TOTAL_AT: usize = 4;

/// The body of the atom that says whose metadata a list is, as players write it.
pub const HANDLER: &[u8] = b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0";

const RUNS_PAST: RetagError = RetagError::Layout("MP4 atoms that do not fill their place");
const PAST_FOUR_GIGABYTES: RetagError = RetagError::Layout("an MP4 whose chunks would pass 4 GB");
const TOO_LONG: RetagError = RetagError::Layout("more than the metadata of a song holds");

pub struct Field {
    // Where the song holds it; `None` for one put behind the others.
    at: Option<Range<u64>>,
    kind: [u8; 4],
    // Empty for a field that is not read.
    body: Vec<u8>,
    fate: Fate,
}

enum Fate {
    Kept,
    Gone,
    Written(Vec<u8>),
}

// One value of a field.
struct Value<'field> {
    kind: u32,
    bytes: &'field [u8],
}

impl Field {
    /// Whether an entry of this kind and body is the field of one of `keys`.
    pub fn is_one_of(kind: [u8; 4], body: &[u8], keys: &[&'static str]) -> bool {
        let field = Self {
            at: None,
            kind,
            body: body.to_vec(),
            fate: Fate::Kept,
        };
        keys.iter().any(|key| field.is(key))
    }

    fn is(&self, key: &str) -> bool {
        key.strip_prefix(FREE_FORM_PREFIX).map_or_else(
            || self.kind == four_letters(key),
            |name| {
                self.kind == FREE_FORM
                    && self.part(MEAN) == Some(FREE_FORM_MEAN)
                    && self
                        .part(NAME)
                        .is_some_and(|held| held.eq_ignore_ascii_case(name.as_bytes()))
            },
        )
    }

    // A free-form field's text of one kind, behind its version and flags.
    fn part(&self, kind: [u8; 4]) -> Option<&[u8]> {
        parts(&self.body)
            .find(|(held, _part)| *held == kind)
            .and_then(|(_held, part)| part.strip_prefix(&NOTHING_SET))
    }

    fn values(&self) -> impl Iterator<Item = Value<'_>> {
        parts(&self.body)
            .filter(|(kind, _part)| *kind == DATA)
            .filter_map(|(_kind, part)| {
                part.first_chunk()
                    .zip(part.get(VALUE_AT..))
                    .map(|(kind, bytes)| Value {
                        kind: u32::from_be_bytes(*kind),
                        bytes,
                    })
            })
    }
}

impl Value<'_> {
    fn text(&self) -> String {
        match self.kind {
            UTF_16 => {
                let units: Vec<u16> = self
                    .bytes
                    .chunks_exact(2)
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            }
            INTEGER => self
                .bytes
                .iter()
                .fold(0_u64, |value, byte| (value << u8::BITS) | u64::from(*byte))
                .to_string(),
            _ => String::from_utf8_lossy(self.bytes).into_owned(),
        }
    }

    fn numbered(&self) -> Numbered {
        let at = |at: usize| {
            self.bytes
                .get(at..)
                .and_then(<[u8]>::first_chunk)
                .map(|pair| u32::from(u16::from_be_bytes(*pair)))
        };
        Numbered {
            number: at(NUMBER_AT),
            total: at(TOTAL_AT),
        }
    }
}

pub struct Fields {
    fields: Vec<Field>,
    // A field was put that no atom can hold.
    overlong: bool,
}

impl Fields {
    fn held(&self, key: &'static str) -> impl Iterator<Item = &Field> {
        self.fields
            .iter()
            .filter(move |field| matches!(field.fate, Fate::Kept) && field.is(key))
    }

    // Where the field's first entry stood; its others go.
    fn write(&mut self, key: &'static str, kind: u32, value: &[u8]) {
        let Some(written) = field_atom(key, kind, value) else {
            self.overlong = true;
            return;
        };
        self.remove(key);
        let first = self
            .fields
            .iter_mut()
            .find(|field| matches!(field.fate, Fate::Gone) && field.is(key));
        match first {
            Some(field) => field.fate = Fate::Written(written),
            None => self.fields.push(Field {
                at: None,
                kind: four_letters(key),
                body: written[HEADER_LEN..].to_vec(),
                fate: Fate::Written(written),
            }),
        }
    }
}

impl Head for Fields {
    const TYPE: TagType = TagType::Mp4Ilst;
    const SPELLINGS: Spellings = Spellings {
        album_artists: &[
            "----:com.apple.iTunes:ALBUMARTIST",
            "----:com.apple.iTunes:ALBUM ARTIST",
            "----:com.apple.iTunes:ALBUM_ARTIST",
            "----:com.apple.iTunes:ALBUMARTISTS",
        ],
        disc_totals: &[
            "----:com.apple.iTunes:DISCTOTAL",
            "----:com.apple.iTunes:TOTALDISCS",
            "----:com.apple.iTunes:DISCC",
        ],
        track_totals: &[
            "----:com.apple.iTunes:TRACKTOTAL",
            "----:com.apple.iTunes:TOTALTRACKS",
            "----:com.apple.iTunes:TRACKC",
        ],
        recordings: &[
            "----:com.apple.iTunes:MUSICBRAINZ_TRACKID",
            "----:com.apple.iTunes:MUSICBRAINZ_RECORDINGID",
        ],
        releases: &["----:com.apple.iTunes:MUSICBRAINZ_ALBUMID"],
        release_tracks: &["----:com.apple.iTunes:MUSICBRAINZ_RELEASETRACKID"],
        source_release: &[],
    };

    fn values(&self, key: &'static str) -> Vec<String> {
        self.held(key)
            .flat_map(Field::values)
            .map(|value| value.text())
            .collect()
    }

    // The compilation flag is the one field that is no text.
    fn put(&mut self, key: &'static str, value: &str) {
        match value.parse::<u8>() {
            Ok(flag) if key == COMPILATION => self.write(key, INTEGER, &[flag]),
            _ => self.write(key, UTF_8, value.as_bytes()),
        }
    }

    fn remove(&mut self, key: &'static str) {
        for field in &mut self.fields {
            if field.is(key) {
                field.fate = Fate::Gone;
            }
        }
    }

    fn numbers(&self, key: &'static str) -> Vec<Numbered> {
        self.held(key)
            .flat_map(Field::values)
            .map(|value| value.numbered())
            .collect()
    }

    // A track's pair closes on two bytes a disc's lacks.
    fn put_number(&mut self, key: &'static str, number: u16, total: u16) {
        let closing: &[u8] = if key == TRACK_NUMBER { &[0; 2] } else { &[] };
        let pair = [
            &[0; 2][..],
            &number.to_be_bytes(),
            &total.to_be_bytes(),
            closing,
        ];
        self.write(key, BINARY, &pair.concat());
    }
}

// The atoms around the list, outermost first, as far as the song has them.
struct Place {
    around: Vec<Atom>,
    list: Option<Atom>,
    // The free atom right behind the list.
    free: Option<Atom>,
}

impl Place {
    fn find_blocking(file: &mut File, path_end: u64) -> Result<Self, RetagError> {
        let song = children_blocking(file, &(0..path_end))?;
        let movie = only(&song, *MP4_MOVIE)?.ok_or(RetagError::Layout("an MP4 without a movie"))?;
        let in_movie = children_blocking(file, &movie.body)?;
        if song
            .iter()
            .chain(&in_movie)
            .any(|atom| FRAGMENTS.contains(&atom.kind))
        {
            return Err(RetagError::Layout("an MP4 cut into fragments"));
        }
        // Its items lie at offsets cider does not know either.
        if song.iter().any(|atom| atom.kind == METADATA) {
            return Err(RetagError::Layout("an MP4 with metadata beside its movie"));
        }
        let user_data = only(&in_movie, USER_DATA)?;
        let metadata = match &user_data {
            Some(user_data) => only(&children_blocking(file, &user_data.body)?, METADATA)?,
            None => None,
        };
        let in_metadata = match &metadata {
            Some(metadata) => in_metadata_blocking(file, metadata)?,
            None => Vec::new(),
        };
        let list = only(&in_metadata, LIST)?;
        let free = list.as_ref().and_then(|list| {
            in_metadata
                .iter()
                .find(|atom| atom.kind == FREE && atom.start == list.body.end)
                .cloned()
        });
        Ok(Self {
            around: [Some(movie), user_data, metadata]
                .into_iter()
                .flatten()
                .collect(),
            list,
            free,
        })
    }

    // The stretch the list and its free room take, empty where a list goes.
    fn stretch(&self) -> Range<u64> {
        let end = self.around.last().map_or(0, |innermost| innermost.body.end);
        self.list.as_ref().map_or(end..end, |list| {
            list.start
                ..self
                    .free
                    .as_ref()
                    .map_or(list.body.end, |free| free.body.end)
        })
    }

    // `list` with the atoms the song lacks around it, in the usual layout.
    fn wrap(&self, list: Vec<u8>) -> Option<Vec<u8>> {
        let metadata = |list: Vec<u8>| {
            atom(
                METADATA,
                &[&NOTHING_SET[..], &atom(*b"hdlr", HANDLER)?, &list].concat(),
            )
        };
        match self.around.len() {
            1 => atom(USER_DATA, &metadata(list)?),
            2 => metadata(list),
            _ => Some(list),
        }
    }
}

pub fn edit_blocking(
    file: &mut File,
    path_end: u64,
    wanted: &TitleTags,
) -> Result<Edit, RetagError> {
    let place = Place::find_blocking(file, path_end)?;
    let mut fields = match &place.list {
        Some(list) => fields_blocking(file, list)?,
        None => Fields {
            fields: Vec::new(),
            overlong: false,
        },
    };
    let named = head::name(wanted, std::slice::from_mut(&mut fields));
    match &place.list {
        _ if fields.overlong => Err(TOO_LONG),
        _ if !named => Ok(Edit::default()),
        Some(list) => relisted_blocking(file, &place, list, &fields),
        None => listed_blocking(file, &place, &fields),
    }
}

// A song without a list gets one, and what it lacks around it.
fn listed_blocking(file: &mut File, place: &Place, fields: &Fields) -> Result<Edit, RetagError> {
    let list = atom(LIST, &fields.appended()).ok_or(TOO_LONG)?;
    let free = [free_header(NEW_FREE_BYTES)?, zeros(NEW_FREE_BYTES)?].concat();
    let bytes = place.wrap([list, free].concat()).ok_or(TOO_LONG)?;
    let at = place.stretch();
    let mut splices = moved_blocking(file, place, len_of(&bytes)?, at.end)?;
    splices.push(Splice { at, bytes });
    Ok(Edit::new(splices))
}

impl Fields {
    fn appended(&self) -> Vec<u8> {
        self.fields
            .iter()
            .filter(|field| field.at.is_none())
            .filter_map(|field| match &field.fate {
                Fate::Written(bytes) => Some(bytes.as_slice()),
                Fate::Kept | Fate::Gone => None,
            })
            .collect::<Vec<&[u8]>>()
            .concat()
    }

    fn splices(&self, list_end: u64) -> Vec<Splice> {
        self.fields
            .iter()
            .filter_map(|field| {
                let at = field.at.clone()?;
                match &field.fate {
                    Fate::Kept => None,
                    Fate::Gone => Some(Splice {
                        at,
                        bytes: Vec::new(),
                    }),
                    Fate::Written(bytes) => Some(Splice {
                        at,
                        bytes: bytes.clone(),
                    }),
                }
            })
            .chain([Splice {
                at: list_end..list_end,
                bytes: self.appended(),
            }])
            .collect()
    }
}

// The changed fields in place, and the free room behind the list taking up the
// difference when it can.
fn relisted_blocking(
    file: &mut File,
    place: &Place,
    list: &Atom,
    fields: &Fields,
) -> Result<Edit, RetagError> {
    let mut splices = fields.splices(list.body.end);
    let change = splices.iter().try_fold(0_i64, |change, splice| {
        let taken = i64::try_from(length(&splice.at)).ok()?;
        let given = i64::try_from(splice.bytes.len()).ok()?;
        change.checked_add(given)?.checked_sub(taken)
    });
    let change = change.ok_or(TOO_LONG)?;
    let behind = place
        .free
        .as_ref()
        .map_or(list.body.end..list.body.end, |free| {
            free.start..free.body.end
        });
    let (pieces, grown) = room_behind(&behind, change)?;
    splices.extend(resized_blocking(file, list, change)?);
    splices.extend(edit::in_place_of(&behind, pieces));
    splices.extend(moved_blocking(file, place, grown, behind.end)?);
    Ok(Edit::new(splices))
}

// The free atom that stands in the place of `behind`, the old one, once the list
// before it changed by `change`, and by how much the song grows. The old one's
// own bytes stay, whatever its size.
fn room_behind(behind: &Range<u64>, change: i64) -> Result<(Vec<Piece<'static>>, i64), RetagError> {
    let room = length(behind);
    let left = room
        .checked_add_signed(change.strict_neg())
        .filter(|left| *left == 0 || MP4_HEADER_BYTES <= *left);
    match left {
        Some(0) => Ok((Vec::new(), 0)),
        Some(left) => {
            let inside = left.strict_sub(MP4_HEADER_BYTES);
            let kept = inside.min(room.saturating_sub(MP4_HEADER_BYTES));
            Ok((
                vec![
                    Piece::New(free_header(inside)?.into()),
                    Piece::New(zeros(inside.strict_sub(kept))?.into()),
                    Piece::Kept(behind.end.strict_sub(kept)..behind.end),
                ],
                0,
            ))
        }
        None => {
            let new = [free_header(NEW_FREE_BYTES)?, zeros(NEW_FREE_BYTES)?].concat();
            let grown = len_of(&new)?
                .checked_add(change)
                .and_then(|grown| grown.checked_sub(i64::try_from(room).ok()?))
                .ok_or(TOO_LONG)?;
            Ok((vec![Piece::New(new.into())], grown))
        }
    }
}

// What the song says elsewhere once the metadata grew by `grown` before `from`:
// the sizes of the atoms around it, and every chunk's offset behind it.
fn moved_blocking(
    file: &mut File,
    place: &Place,
    grown: i64,
    from: u64,
) -> Result<Vec<Splice>, RetagError> {
    let Some(movie) = place.around.first().filter(|_movie| 0 != grown) else {
        return Ok(Vec::new());
    };
    let mut splices = Vec::new();
    for around in &place.around {
        splices.extend(resized_blocking(file, around, grown)?);
    }
    let tables = payload::chunk_offsets_blocking(file, &movie.body)
        .map_err(RetagError::Read)?
        .ok_or(RUNS_PAST)?;
    let held = tables.iter().fold(0, |sum: u64, table| {
        sum.saturating_add(length(&table.entries))
    });
    if MAX_OFFSETS_BYTES < held {
        return Err(TOO_LONG);
    }
    for table in &tables {
        let mut bytes = read_blocking(file, table.entries.clone())?;
        for entry in bytes.chunks_exact_mut(table.width) {
            let offset = big_endian(entry);
            if from <= offset {
                let shifted = offset
                    .checked_add_signed(grown)
                    .ok_or(PAST_FOUR_GIGABYTES)?
                    .to_be_bytes();
                let (high, low) = shifted.split_at(shifted.len().strict_sub(table.width));
                if high.iter().any(|byte| *byte != 0) {
                    return Err(PAST_FOUR_GIGABYTES);
                }
                entry.copy_from_slice(low);
            }
        }
        splices.push(Splice {
            at: table.entries.clone(),
            bytes,
        });
    }
    Ok(splices)
}

// The size of `atom` once its body changed by `change`; one that runs to the
// end of the file states none.
fn resized_blocking(
    file: &mut File,
    atom: &Atom,
    change: i64,
) -> Result<Option<Splice>, RetagError> {
    let stated = read_blocking(file, atom.start..atom.start.strict_add(SIZE_BYTES))?;
    let size = atom
        .body
        .end
        .strict_sub(atom.start)
        .checked_add_signed(change)
        .ok_or(TOO_LONG)?;
    match big_endian(&stated) {
        _ if change == 0 => Ok(None),
        MP4_TO_END => Ok(None),
        MP4_LARGE_SIZE => {
            let at = atom.start.strict_add(LARGE_SIZE_AT);
            Ok(Some(Splice {
                at: at..at.strict_add(MP4_LARGE_SIZE_BYTES),
                bytes: size.to_be_bytes().to_vec(),
            }))
        }
        _ => to_big_endian::<4>(size)
            .map(|size| {
                Some(Splice {
                    at: atom.start..atom.start.strict_add(SIZE_BYTES),
                    bytes: size.to_vec(),
                })
            })
            .ok_or(TOO_LONG),
    }
}

fn in_metadata_blocking(file: &mut File, metadata: &Atom) -> Result<Vec<Atom>, RetagError> {
    const NOT_FULL: RetagError = RetagError::Layout("an MP4 metadata atom without a version");
    let fields = metadata
        .body
        .start
        .checked_add(FULL_ATOM_BYTES)
        .filter(|fields| *fields <= metadata.body.end)
        .ok_or(NOT_FULL)?;
    if read_blocking(file, metadata.body.start..fields)? != NOTHING_SET {
        return Err(NOT_FULL);
    }
    let held = children_blocking(file, &(fields..metadata.body.end))?;
    if held.iter().any(|atom| atom.kind == ITEM_LOCATIONS) {
        Err(RetagError::Layout("an MP4 that states where its items lie"))
    } else {
        Ok(held)
    }
}

// Every field's place, and the body of those that can be cider's.
fn fields_blocking(file: &mut File, list: &Atom) -> Result<Fields, RetagError> {
    let mut read = 0_u64;
    let mut fields = Vec::new();
    for field in children_blocking(file, &list.body)? {
        let len = length(&field.body);
        let body = match (OWN_KINDS.contains(&field.kind), len <= MAX_FIELD_BYTES) {
            (true, true) => {
                read = read.strict_add(len);
                if MAX_READ_BYTES < read {
                    return Err(TOO_LONG);
                }
                read_blocking(file, field.body.clone())?
            }
            (true, false) if field.kind != FREE_FORM => return Err(TOO_LONG),
            _ => Vec::new(),
        };
        fields.push(Field {
            at: Some(field.start..field.body.end),
            kind: field.kind,
            body,
            fate: Fate::Kept,
        });
    }
    Ok(Fields {
        fields,
        overlong: false,
    })
}

fn children_blocking(file: &mut File, within: &Range<u64>) -> Result<Vec<Atom>, RetagError> {
    payload::atoms_blocking(file, within)
        .map_err(RetagError::Read)?
        .ok_or(RUNS_PAST)
}

fn read_blocking(file: &mut File, range: Range<u64>) -> Result<Vec<u8>, RetagError> {
    read_at_blocking(file, range.start, length(&range)).map_err(RetagError::Read)
}

fn only(atoms: &[Atom], kind: [u8; 4]) -> Result<Option<Atom>, RetagError> {
    let mut held = atoms.iter().filter(|atom| atom.kind == kind);
    match (held.next(), held.next()) {
        (first, None) => Ok(first.cloned()),
        (_, Some(_second)) => Err(RetagError::Layout("an MP4 with two metadata places")),
    }
}

// The atoms inside a field; the walk ends at the first that does not fit.
fn parts(body: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = body;
    std::iter::from_fn(move || {
        let (size, behind) = rest.split_first_chunk::<4>()?;
        let size = usize::try_from(u32::from_be_bytes(*size)).ok()?;
        let (kind, _behind) = behind.split_first_chunk::<4>()?;
        let part = rest.get(HEADER_LEN..size)?;
        rest = &rest[size..];
        Some((*kind, part))
    })
}

fn field_atom(key: &str, kind: u32, value: &[u8]) -> Option<Vec<u8>> {
    let value = atom(
        DATA,
        &[&kind.to_be_bytes()[..], &NOTHING_SET, value].concat(),
    )?;
    let named = |kind: [u8; 4], text: &[u8]| atom(kind, &[&NOTHING_SET[..], text].concat());
    match key.strip_prefix(FREE_FORM_PREFIX) {
        Some(name) => {
            let mean = named(MEAN, FREE_FORM_MEAN)?;
            let name = named(NAME, name.as_bytes())?;
            atom(FREE_FORM, &[mean, name, value].concat())
        }
        None => atom(four_letters(key), &value),
    }
}

fn free_header(inside: u64) -> Result<Vec<u8>, RetagError> {
    inside
        .checked_add(MP4_HEADER_BYTES)
        .and_then(to_big_endian::<4>)
        .map(|size| [size, FREE].concat())
        .ok_or(TOO_LONG)
}

// `None` for a length four bytes cannot state.
fn atom(kind: [u8; 4], body: &[u8]) -> Option<Vec<u8>> {
    let size = u32::try_from(HEADER_LEN.checked_add(body.len())?).ok()?;
    Some([&size.to_be_bytes()[..], &kind, body].concat())
}

fn zeros(len: u64) -> Result<Vec<u8>, RetagError> {
    usize::try_from(len)
        .map(|len| vec![0; len])
        .map_err(|_err| TOO_LONG)
}

// The letters of lofty's key, whose copyright sign is one byte in the file.
fn four_letters(key: &str) -> [u8; 4] {
    let mut letters = key
        .chars()
        .map(|letter| u8::try_from(letter).unwrap_or_default());
    std::array::from_fn(|_at| letters.next().unwrap_or_default())
}

fn len_of(bytes: &[u8]) -> Result<i64, RetagError> {
    i64::try_from(bytes.len()).map_err(|_err| TOO_LONG)
}

fn to_big_endian<const WIDTH: usize>(value: u64) -> Option<[u8; WIDTH]> {
    let bytes = value.to_be_bytes();
    let (high, low) = bytes.split_last_chunk::<WIDTH>()?;
    high.iter().all(|byte| *byte == 0).then_some(*low)
}

#[cfg(test)]
mod test;
