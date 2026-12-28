// Minimal audio files the unit tests write: real enough for lofty to read and
// write their tags, small enough to build in memory.
use std::path::{Path, PathBuf};

use cider_test_support::media_files;
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::{Accessor as _, TagExt as _};
use lofty::tag::{ItemKey, Tag, TagType};
use tempfile::TempDir;

pub const RECORDING: &str = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";

// A bare FLAC file and bytes standing for its audio frames.
pub fn flac_stream() -> Vec<u8> {
    let mut flac = media_files::bare_flac();
    flac.extend_from_slice(b"\xFF\xF8 pretend audio frames that no tag write may touch");
    flac
}

// A FLAC file at `path` whose Vorbis comments name `album`.
pub fn write_flac_blocking(path: &Path, album: &str) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    std::fs::write(path, flac_stream()).expect("flac");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_album(album.to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("flac tags");
}

pub fn flac_with_extras(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("02 - Sonic Bloom.flac");
    std::fs::write(&path, flac_stream()).expect("flac");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_title("Sonic Bloom (Instrumental)".to_owned());
    tag.set_artist("Camo & Krooked, TC".to_owned());
    tag.set_album("Old Folder Name".to_owned());
    tag.set_comment("ripped from the original CD".to_owned());
    tag.insert_text(ItemKey::ReplayGainTrackGain, "-6.20 dB".to_owned());
    tag.push_picture(
        Picture::unchecked(b"\x89PNG art".to_vec())
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Png)
            .build(),
    );
    tag.save_to_path(&path, WriteOptions::default())
        .expect("flac tags");
    path
}

// An APE tag that holds one comment of so many letters.
pub fn ape_tag(letters: u32) -> Vec<u8> {
    let item = [
        &letters.to_le_bytes()[..],
        &0_u32.to_le_bytes(),
        b"Comment\0",
        &vec![b'x'; usize::try_from(letters).expect("length")],
    ]
    .concat();
    let end = |flags: u32| {
        [
            b"APETAGEX".as_slice(),
            &2000_u32.to_le_bytes(),
            &u32::try_from(item.len() + 32).expect("size").to_le_bytes(),
            &1_u32.to_le_bytes(),
            &flags.to_le_bytes(),
            &[0; 8],
        ]
        .concat()
    };
    [end(0xA000_0000), item.clone(), end(0x8000_0000)].concat()
}

pub fn atom(kind: &[u8], body: &[u8]) -> Vec<u8> {
    let mut atom = u32::try_from(body.len() + 8)
        .expect("size")
        .to_be_bytes()
        .to_vec();
    atom.extend_from_slice(kind);
    atom.extend_from_slice(body);
    atom
}

// ftyp, then a moov whose one sound track's stco points at each sample in the
// mdat after it, so a moov that grows has to move every offset; `with_ilst`
// gives the moov an empty udta.meta.ilst, as a tagger leaves one.
pub fn minimal_m4a(samples: &[&[u8]], with_ilst: bool) -> Vec<u8> {
    let ftyp = atom(b"ftyp", b"M4A \0\0\0\0M4A isom");
    let moov = |offsets: &[u32]| {
        let mdhd = atom(
            b"mdhd",
            &[
                [0_u8; 12].as_slice(),
                &44_100_u32.to_be_bytes(),
                &44_100_u32.to_be_bytes(),
                &[0x55, 0xC4, 0, 0],
            ]
            .concat(),
        );
        let hdlr = atom(
            b"hdlr",
            &[[0_u8; 8].as_slice(), b"soun", &[0_u8; 13]].concat(),
        );
        let stsd = atom(b"stsd", &[0_u8; 8]);
        let count = u32::try_from(offsets.len()).expect("count").to_be_bytes();
        let entries: Vec<u8> = offsets
            .iter()
            .flat_map(|offset| offset.to_be_bytes())
            .collect();
        let stco = atom(b"stco", &[[0_u8; 4].as_slice(), &count, &entries].concat());
        let stbl = atom(b"stbl", &[stsd, stco].concat());
        let minf = atom(b"minf", &stbl);
        let mdia = atom(b"mdia", &[mdhd, hdlr, minf].concat());
        let udta = if with_ilst {
            let meta_hdlr = atom(
                b"hdlr",
                &[[0_u8; 8].as_slice(), b"mdir", b"appl", &[0_u8; 9]].concat(),
            );
            let meta = [[0_u8; 4].as_slice(), &meta_hdlr, &atom(b"ilst", &[])].concat();
            atom(b"udta", &atom(b"meta", &meta))
        } else {
            Vec::new()
        };
        atom(b"moov", &[atom(b"trak", &mdia), udta].concat())
    };
    let moov_len = moov(&vec![0; samples.len()]).len();
    let mut at = u32::try_from(ftyp.len() + moov_len + 8).expect("offset");
    let offsets: Vec<u32> = samples
        .iter()
        .map(|sample| {
            let offset = at;
            at += u32::try_from(sample.len()).expect("len");
            offset
        })
        .collect();
    [ftyp, moov(&offsets), atom(b"mdat", &samples.concat())].concat()
}
