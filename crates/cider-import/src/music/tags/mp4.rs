//! An MP4's metadata list, field by field: only cider's own fields are changed,
//! and every other atom keeps its bytes and its place among the others.

use std::fs::File;
use std::ops::Range;

use lofty::tag::TagType;

use crate::music::payload::{self, Atom};

use super::edit::{Edit, Splice};
use super::head::{self, Head, Numbered, Spellings};
use super::{RetagError, TitleTags};

const HEADER_BYTES: usize = 8;
const SIZE_BYTES: u64 = 4;
const LARGE_SIZE_AT: u64 = 8;
const LARGE_SIZE_BYTES: u64 = 8;
// A size of 1 announces a 64-bit one after the kind; 0 runs to the end.
const LARGE_SIZE: u64 = 1;
const TO_END: u64 = 0;
// The version and flags that open a full atom.
const FULL_ATOM_BYTES: u64 = 4;
const NOTHING_SET: [u8; 4] = [0; 4];
// Room for the next change of a song that had too little left.
const NEW_FREE_BYTES: usize = 1024;
// A name is far shorter: a longer field is none of cider's and is never read.
const MAX_FIELD_BYTES: u64 = 1 << 20;
const MOVIE: [u8; 4] = *b"moov";
const USER_DATA: [u8; 4] = *b"udta";
const METADATA: [u8; 4] = *b"meta";
const LIST: [u8; 4] = *b"ilst";
const FREE: [u8; 4] = *b"free";
const DATA: [u8; 4] = *b"data";
const SAMPLE_TABLE_PATH: [[u8; 4]; 4] = [*b"trak", *b"mdia", *b"minf", *b"stbl"];
const CHUNK_OFFSETS: [u8; 4] = *b"stco";
const LARGE_CHUNK_OFFSETS: [u8; 4] = *b"co64";
// A table of offsets opens with its version, its flags and its entry count.
const OFFSETS_AT: usize = 8;
// What a song cut into fragments holds beside its movie, or inside it.
const FRAGMENTS: [[u8; 4]; 4] = [*b"moof", *b"sidx", *b"mfra", *b"mvex"];
const ITEM_LOCATIONS: [u8; 4] = *b"iloc";
const FREE_FORM: [u8; 4] = *b"----";
const FREE_FORM_PREFIX: &str = "----:com.apple.iTunes:";
const FREE_FORM_MEAN: &[u8] = b"com.apple.iTunes";
const MEAN: [u8; 4] = *b"mean";
const NAME: [u8; 4] = *b"name";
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

const RUNS_PAST: RetagError = RetagError::Layout("MP4 atoms that do not fill their place");
const TOO_LONG: RetagError = RetagError::Layout("an MP4 atom longer than its size can say");

struct Field {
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

struct Fields(Vec<Field>);

impl Fields {
    fn held(&self, key: &'static str) -> impl Iterator<Item = &Field> {
        self.0
            .iter()
            .filter(move |field| matches!(field.fate, Fate::Kept) && field.is(key))
    }

    // Where the field's first entry stood; its others go.
    fn write(&mut self, key: &'static str, kind: u32, value: &[u8]) {
        let value = atom(
            DATA,
            &[&kind.to_be_bytes()[..], &NOTHING_SET, value].concat(),
        );
        let named = |kind: [u8; 4], text: &[u8]| atom(kind, &[&NOTHING_SET[..], text].concat());
        let written = key.strip_prefix(FREE_FORM_PREFIX).map_or_else(
            || atom(four_letters(key), &value),
            |name| {
                let named = [
                    named(MEAN, FREE_FORM_MEAN),
                    named(NAME, name.as_bytes()),
                    value.clone(),
                ];
                atom(FREE_FORM, &named.concat())
            },
        );
        self.remove(key);
        let first = self
            .0
            .iter_mut()
            .find(|field| matches!(field.fate, Fate::Gone) && field.is(key));
        match first {
            Some(field) => field.fate = Fate::Written(written),
            None => self.0.push(Field {
                at: None,
                kind: four_letters(key),
                body: written[HEADER_BYTES..].to_vec(),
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
        for field in &mut self.0 {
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
        let movie = only(&song, MOVIE)?.ok_or(RetagError::Layout("an MP4 without a movie"))?;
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
    fn wrap(&self, list: Vec<u8>) -> Vec<u8> {
        const HANDLER: &[u8] = b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0";
        let metadata = |list: Vec<u8>| {
            atom(
                METADATA,
                &[&NOTHING_SET[..], &atom(*b"hdlr", HANDLER), &list].concat(),
            )
        };
        match self.around.len() {
            1 => atom(USER_DATA, &metadata(list)),
            2 => metadata(list),
            _ => list,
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
        None => Fields(Vec::new()),
    };
    let named = head::name(wanted, std::slice::from_mut(&mut fields));
    match &place.list {
        _ if !named => Ok(Edit::default()),
        Some(list) => relisted_blocking(file, &place, list, &fields),
        None => listed_blocking(file, &place, &fields),
    }
}

// A song without a list gets one, and what it lacks around it.
fn listed_blocking(file: &mut File, place: &Place, fields: &Fields) -> Result<Edit, RetagError> {
    let list = atom(LIST, &fields.appended());
    let bytes = place.wrap([list, free(NEW_FREE_BYTES)].concat());
    let at = place.stretch();
    let mut splices = moved_blocking(file, place, len_of(&bytes)?, at.end)?;
    splices.push(Splice { at, bytes });
    Ok(Edit::new(splices))
}

impl Fields {
    fn appended(&self) -> Vec<u8> {
        self.0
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
        self.0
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
        let taken = i64::try_from(splice.at.end.strict_sub(splice.at.start)).ok()?;
        let given = i64::try_from(splice.bytes.len()).ok()?;
        change.checked_add(given)?.checked_sub(taken)
    });
    let change = change.ok_or(TOO_LONG)?;
    let room = place.free.as_ref().map_or(0, |free| {
        i64::try_from(free.body.end.strict_sub(free.start)).unwrap_or(i64::MAX)
    });
    let left = room.strict_sub(change);
    let (behind, grown) = match usize::try_from(left) {
        Ok(0) => (Vec::new(), 0),
        Ok(left) if HEADER_BYTES <= left => (free(left.strict_sub(HEADER_BYTES)), 0),
        _ => {
            let behind = free(NEW_FREE_BYTES);
            let grown = len_of(&behind)?.strict_sub(left);
            (behind, grown)
        }
    };
    splices.extend(resized_blocking(file, list, change)?);
    splices.push(Splice {
        at: place
            .free
            .as_ref()
            .map_or(list.body.end..list.body.end, |free| {
                free.start..free.body.end
            }),
        bytes: behind,
    });
    splices.extend(moved_blocking(file, place, grown, place.stretch().end)?);
    Ok(Edit::new(splices))
}

// What the song says elsewhere once the metadata grew by `grown` before `from`:
// the sizes of the atoms around it, and every chunk's offset behind it.
fn moved_blocking(
    file: &mut File,
    place: &Place,
    grown: i64,
    from: u64,
) -> Result<Vec<Splice>, RetagError> {
    let Some(movie) = place.around.first().filter(|_movie| grown != 0) else {
        return Ok(Vec::new());
    };
    let mut splices = Vec::new();
    for around in &place.around {
        splices.extend(resized_blocking(file, around, grown)?);
    }
    let mut tables = vec![movie.clone()];
    for kind in SAMPLE_TABLE_PATH {
        let mut deeper = Vec::new();
        for table in &tables {
            deeper.extend(
                children_blocking(file, &table.body)?
                    .into_iter()
                    .filter(|atom| atom.kind == kind),
            );
        }
        tables = deeper;
    }
    for table in &tables {
        for offsets in children_blocking(file, &table.body)? {
            match offsets.kind {
                CHUNK_OFFSETS => splices.push(shifted_blocking::<4>(file, &offsets, grown, from)?),
                LARGE_CHUNK_OFFSETS => {
                    splices.push(shifted_blocking::<8>(file, &offsets, grown, from)?);
                }
                _ => {}
            }
        }
    }
    Ok(splices)
}

fn shifted_blocking<const WIDTH: usize>(
    file: &mut File,
    table: &Atom,
    grown: i64,
    from: u64,
) -> Result<Splice, RetagError> {
    let body = body_blocking(file, table)?;
    let (head, offsets) = body.split_at_checked(OFFSETS_AT).ok_or(RUNS_PAST)?;
    let (offsets, rest) = offsets.as_chunks::<WIDTH>();
    if !rest.is_empty() {
        return Err(RUNS_PAST);
    }
    let shifted = offsets
        .iter()
        .map(|offset| {
            let offset = big_endian(offset);
            let shifted = if from <= offset {
                offset.checked_add_signed(grown)
            } else {
                Some(offset)
            };
            shifted
                .and_then(to_big_endian::<WIDTH>)
                .ok_or(RetagError::Layout("an MP4 whose chunks would pass 4 GB"))
        })
        .collect::<Result<Vec<[u8; WIDTH]>, RetagError>>()?;
    Ok(Splice {
        at: table.body.clone(),
        bytes: [head, shifted.as_flattened()].concat(),
    })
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
        TO_END => Ok(None),
        LARGE_SIZE => {
            let at = atom.start.strict_add(LARGE_SIZE_AT);
            Ok(Some(Splice {
                at: at..at.strict_add(LARGE_SIZE_BYTES),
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

fn fields_blocking(file: &mut File, list: &Atom) -> Result<Fields, RetagError> {
    children_blocking(file, &list.body)?
        .into_iter()
        .map(|field| {
            let body = if field.body.end.strict_sub(field.body.start) <= MAX_FIELD_BYTES {
                body_blocking(file, &field)?
            } else {
                Vec::new()
            };
            Ok(Field {
                at: Some(field.start..field.body.end),
                kind: field.kind,
                body,
                fate: Fate::Kept,
            })
        })
        .collect::<Result<Vec<Field>, RetagError>>()
        .map(Fields)
}

fn children_blocking(file: &mut File, within: &Range<u64>) -> Result<Vec<Atom>, RetagError> {
    payload::atoms_blocking(file, within)
        .map_err(RetagError::Read)?
        .ok_or(RUNS_PAST)
}

fn body_blocking(file: &mut File, atom: &Atom) -> Result<Vec<u8>, RetagError> {
    read_blocking(file, atom.body.clone())
}

fn read_blocking(file: &mut File, range: Range<u64>) -> Result<Vec<u8>, RetagError> {
    payload::read_at_blocking(file, range.start, range.end.strict_sub(range.start))
        .map_err(RetagError::Read)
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
        let part = rest.get(HEADER_BYTES..size)?;
        rest = &rest[size..];
        Some((*kind, part))
    })
}

fn free(bytes: usize) -> Vec<u8> {
    atom(FREE, &vec![0; bytes])
}

fn atom(kind: [u8; 4], body: &[u8]) -> Vec<u8> {
    let len = HEADER_BYTES.strict_add(body.len());
    let [zeros @ .., first, second, third, fourth] = len.to_be_bytes();
    debug_assert!(
        zeros.iter().all(|byte| *byte == 0),
        "precondition: names and free room are far under 4 GB",
    );
    [&[first, second, third, fourth][..], &kind, body].concat()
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

fn big_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << u8::BITS) | u64::from(*byte))
}

fn to_big_endian<const WIDTH: usize>(value: u64) -> Option<[u8; WIDTH]> {
    let bytes = value.to_be_bytes();
    let (high, low) = bytes.split_last_chunk::<WIDTH>()?;
    high.iter().all(|byte| *byte == 0).then_some(*low)
}

#[cfg(test)]
mod test;
