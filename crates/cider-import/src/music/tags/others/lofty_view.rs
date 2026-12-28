//! What the reader the import uses sees in a song beside cider's names.

use std::error::Error as _;
use std::fmt::{self, Debug, Write as _};
use std::fs::File;
use std::path::Path;

use lofty::config::ParseOptions;
use lofty::error::LoftyError;
use lofty::file::AudioFile as _;
use lofty::flac::FlacFile;
use lofty::id3::v2::Frame;
use lofty::mp4::{AtomData, AtomIdent, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::OggPictureStorage as _;
use lofty::picture::Picture;
use sha2::{Digest as _, Sha256};

use crate::music::tags::RetagError;
use crate::music::tags::id3v2::Id3v2;

// The tag of a song's format, without the fields of these keys.
#[derive(Debug, Clone, Copy)]
pub(super) enum Of<'keys> {
    Comments(&'keys [&'static str]),
    Id3v2(&'keys [&'static str]),
    Ilst(&'keys [&'static str]),
}

// One field, by a digest of all the reader says of it: its own comparison of
// two fields leaves their values out.
type Field = [u8; 32];

struct Digested(Sha256);

impl fmt::Write for Digested {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0.update(text);
        Ok(())
    }
}

// `true` when every field of `source` is one of `copy`'s; a song the reader
// refuses has none to compare. A failure of the moment, of either, is an error.
pub(super) fn keeps_blocking(source: &Path, copy: &Path, of: Of<'_>) -> Result<bool, RetagError> {
    let read = |path| fields_blocking(path, of).map_err(RetagError::Audio);
    let held = match read(source) {
        Err(err) if err.is_of_the_file() => {
            tracing::debug!(path = %source.display(), error = %err, cause = ?err.source().map(ToString::to_string), "the tag reader refuses the song; what it holds beside its names is compared by its bytes alone");
            return Ok(true);
        }
        held => held?,
    };
    match read(copy) {
        Err(err) if err.is_of_the_file() => Ok(false),
        kept => kept.map(|mut kept| {
            held.into_iter().all(|field| {
                kept.iter()
                    .position(|kept| *kept == field)
                    .map(|at| kept.swap_remove(at))
                    .is_some()
            })
        }),
    }
}

fn fields_blocking(path: &Path, of: Of<'_>) -> Result<Vec<Field>, LoftyError> {
    let options = ParseOptions::new().read_properties(false);
    let mut file = File::open(path)?;
    Ok(match of {
        Of::Comments(keys) => comments(&FlacFile::read_from(&mut file, options)?, keys),
        Of::Id3v2(keys) => frames(&MpegFile::read_from(&mut file, options)?, keys),
        Of::Ilst(keys) => atoms(&Mp4File::read_from(&mut file, options)?, keys),
    })
}

fn is_one_of(name: &str, keys: &[&'static str]) -> bool {
    keys.iter().any(|key| key.eq_ignore_ascii_case(name))
}

fn comments(song: &FlacFile, keys: &[&'static str]) -> Vec<Field> {
    let comments = song.vorbis_comments();
    let texts = comments
        .iter()
        .flat_map(|comments| comments.items())
        .filter(|(key, _value)| !is_one_of(key, keys))
        .map(|comment| field(&comment, None));
    let pictures = comments
        .iter()
        .flat_map(|comments| comments.pictures())
        .chain(song.pictures())
        .map(|picture| field(picture, Some(&picture.0)));
    texts.chain(pictures).collect()
}

fn frames(song: &MpegFile, keys: &[&'static str]) -> Vec<Field> {
    song.id3v2()
        .into_iter()
        .flatten()
        .filter(|frame| !Id3v2::is_one_of_lofty_s(frame, keys))
        .map(|frame| {
            let picture = match frame {
                Frame::Picture(frame) => Some(&*frame.picture),
                _ => None,
            };
            field(frame, picture)
        })
        .collect()
}

fn atoms(song: &Mp4File, keys: &[&'static str]) -> Vec<Field> {
    song.ilst()
        .into_iter()
        .flatten()
        .filter(|atom| !is_one_of(&key(atom.ident()), keys))
        .flat_map(|atom| {
            atom.data().map(|value| {
                let picture = match value {
                    AtomData::Picture(picture) => Some(picture),
                    _ => None,
                };
                field(&(atom.ident(), value), picture)
            })
        })
        .collect()
}

fn key(ident: &AtomIdent<'_>) -> String {
    match ident {
        AtomIdent::Fourcc(letters) => letters.iter().copied().map(char::from).collect(),
        AtomIdent::Freeform { mean, name } => format!("----:{mean}:{name}"),
    }
}

// What is said of a picture leaves out its bytes.
fn field<T>(said: &T, picture: Option<&Picture>) -> Field
where
    T: Debug,
{
    let mut digested = Digested(Sha256::new());
    let _written = write!(digested, "{said:?}");
    if let Some(picture) = picture {
        digested.0.update(picture.data());
    }
    digested.0.finalize().into()
}
