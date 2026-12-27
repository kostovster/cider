//! Every atom of an MP4 but cider's own fields and the free room among them.

use std::fs::File;
use std::ops::Range;

use crate::music::octets::{length, read_at_blocking};
use crate::music::payload::{self, Atom};
use crate::music::tags::RetagError;
use crate::music::tags::mp4::{Field, HANDLER};

use super::{Bytes, Part};

const UNREAD: RetagError = RetagError::Layout("MP4 atoms that do not fill their place");
const VERSION_BYTES: u64 = 4;
// The atoms on the way to the list, and to the tables of the chunks' places.
const AROUND: [&[u8]; 7] = [
    b"moov",
    b"moov/udta",
    b"moov/udta/meta/ilst",
    b"moov/trak",
    b"moov/trak/mdia",
    b"moov/trak/mdia/minf",
    b"moov/trak/mdia/minf/stbl",
];
const METADATA: &[u8] = b"moov/udta/meta";
const LIST: &[u8] = b"moov/udta/meta/ilst";
const FREE_ROOM: &[u8] = b"moov/udta/meta/free";
// The sound, and the places of its chunks: the check of the sound has them.
const SOUND: [&[u8]; 3] = [
    b"mdat",
    b"moov/trak/mdia/minf/stbl/stco",
    b"moov/trak/mdia/minf/stbl/co64",
];

pub(super) fn parts_blocking(
    file: &mut File,
    keys: &[&'static str],
) -> Result<Vec<Part>, RetagError> {
    let end = file.metadata().map_err(RetagError::Read)?.len();
    let mut parts = Vec::new();
    inside_blocking(file, &(0..end), &[], keys, &mut parts)?;
    // A song without a list is given one, in the usual atoms.
    if !parts.iter().any(|part| part.what.starts_with(METADATA)) {
        parts.extend([
            Part {
                what: METADATA.to_vec(),
                bytes: Bytes::Held(vec![0; 4]),
            },
            Part {
                what: [METADATA, b"/hdlr"].concat(),
                bytes: Bytes::Held(HANDLER.to_vec()),
            },
        ]);
    }
    parts.sort_by(|one, other| {
        one.what
            .starts_with(METADATA)
            .cmp(&other.what.starts_with(METADATA))
    });
    Ok(parts)
}

fn inside_blocking(
    file: &mut File,
    within: &Range<u64>,
    path: &[u8],
    keys: &[&'static str],
    parts: &mut Vec<Part>,
) -> Result<(), RetagError> {
    let atoms = payload::atoms_blocking(file, within)
        .map_err(RetagError::Read)?
        .ok_or(UNREAD)?;
    for Atom { kind, body, .. } in atoms {
        let what = if path.is_empty() {
            kind.to_vec()
        } else {
            [path, b"/", &kind].concat()
        };
        if what == METADATA {
            let fields = body
                .start
                .checked_add(VERSION_BYTES)
                .filter(|fields| *fields <= body.end)
                .ok_or(UNREAD)?;
            parts.push(Part {
                what: what.clone(),
                bytes: Bytes::At(body.start..fields),
            });
            inside_blocking(file, &(fields..body.end), &what, keys, parts)?;
        } else if AROUND.contains(&what.as_slice()) {
            inside_blocking(file, &body, &what, keys, parts)?;
        } else if SOUND.contains(&what.as_slice()) {
            parts.push(Part {
                what,
                bytes: Bytes::Held(Vec::new()),
            });
        } else if what != FREE_ROOM
            && !(path == LIST && Field::is_one_of(kind, &named_blocking(file, &body)?, keys))
        {
            parts.push(Part {
                what,
                bytes: Bytes::At(body),
            });
        }
    }
    Ok(())
}

// The opening of a field, which holds a free-form one's name.
fn named_blocking(file: &mut File, body: &Range<u64>) -> Result<Vec<u8>, RetagError> {
    const NAMED_BYTES: u64 = 64 * 1024;
    read_at_blocking(file, body.start, length(body).min(NAMED_BYTES)).map_err(RetagError::Read)
}
