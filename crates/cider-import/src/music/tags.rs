//! Writing the tags that name a music file's title.

use std::error::Error as _;
use std::fs::OpenOptions;
use std::io::{self, Seek as _};
use std::path::Path;

use cider_core::MbId;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::error::LoftyError;
use lofty::file::{AudioFile, FileType};
use lofty::flac::FlacFile;
use lofty::id3::v2::{Id3v2Tag, Id3v2Version};
use lofty::mp4::{Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::VorbisComments;
use lofty::prelude::Accessor as _;
use lofty::tag::{ItemKey, ItemValue, MergeTag, SplitTag, Tag, TagItem};

use crate::fs::{self, FileOpError};

use super::payload;

pub mod edit;
pub mod head;
pub mod id3v2;
pub mod mp4;
pub mod vorbis;

const COMPILATION_FLAG_SET: &str = "1";
const SOURCE_RELEASE_KEYS: [ItemKey; 11] = [
    ItemKey::Barcode,
    ItemKey::CatalogNumber,
    ItemKey::Label,
    ItemKey::Publisher,
    ItemKey::ReleaseCountry,
    ItemKey::OriginalMediaType,
    ItemKey::MusicBrainzReleaseType,
    ItemKey::OriginalReleaseDate,
    ItemKey::ReleaseDate,
    ItemKey::Script,
    ItemKey::SetSubtitle,
];
// Totals a generic tag cannot hold, beside the ones it writes.
const VORBIS_OTHER_TOTALS: [&str; 2] = ["DISCC", "TRACKC"];
const ID3V2_OTHER_TOTALS: [&str; 4] = ["TOTALTRACKS", "TOTALDISCS", "DISCTOTAL", "TRACKTOTAL"];

/// The tags that name the title a music file is placed into. A `None` field
/// leaves the file's own value; the track artist is never written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleTags {
    pub album: String,
    pub album_artist: String,
    /// The album's release year.
    pub year: Option<i32>,
    pub release_group: Option<MbId>,
    /// The MusicBrainz release the album's tracklist came from.
    pub release: Option<MbId>,
    pub album_artist_id: Option<MbId>,
    /// What names the song itself; `None` for a file whose own title names
    /// another song of the album.
    pub song: Option<SongTags>,
    pub source_release: SourceRelease,
}

/// The tags that name one song of an album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongTags {
    /// The track's title, given only when the file's own title agreed with it
    /// as written.
    pub title: Option<String>,
    pub disc: u16,
    pub disc_total: u16,
    pub track: u16,
    pub track_total: u16,
    /// The track's MusicBrainz recording.
    pub recording: Option<MbId>,
}

/// What becomes of the marks of the release a file came from.
///
/// The marks: its MusicBrainz release id where [`TitleTags`] writes none, its
/// release track id, its compilation flag and that release's own tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceRelease {
    Kept,
    /// The file came from another release than its title's: the ids and the
    /// release's tags go, and the flag is set when `compilation` (its title is
    /// a compilation), else removed.
    Dropped {
        compilation: bool,
    },
}

impl TitleTags {
    // `true` when any field differed from what `tag` held.
    fn apply(&self, tag: &mut Tag) -> bool {
        let dropped = self.drop_source_release(tag);
        let song = self.song.as_ref();
        let id = |id: Option<&MbId>| id.map(ToString::to_string);
        let year = self.year.map(|year| year.to_string()).filter(|year| {
            !tag.get_string(ItemKey::RecordingDate)
                .is_some_and(|date| date.starts_with(year.as_str()))
        });
        let differing: Vec<(ItemKey, String)> = [
            (
                ItemKey::TrackTitle,
                song.and_then(|song| song.title.clone()),
            ),
            (ItemKey::AlbumTitle, Some(self.album.clone())),
            (ItemKey::AlbumArtist, Some(self.album_artist.clone())),
            (
                ItemKey::MusicBrainzRecordingId,
                id(song.and_then(|song| song.recording.as_ref())),
            ),
            (
                ItemKey::MusicBrainzReleaseGroupId,
                id(self.release_group.as_ref()),
            ),
            (ItemKey::MusicBrainzReleaseId, id(self.release.as_ref())),
            (
                ItemKey::MusicBrainzReleaseArtistId,
                id(self.album_artist_id.as_ref()),
            ),
        ]
        .into_iter()
        .filter_map(|(key, wanted)| {
            wanted
                .filter(|wanted| tag.get_string(key) != Some(wanted.as_str()))
                .map(|wanted| (key, wanted))
        })
        .chain(year.map(|year| (ItemKey::RecordingDate, year)))
        .collect();
        let texts_changed = !differing.is_empty();
        for (key, wanted) in differing {
            put_text(tag, key, wanted);
        }
        dropped | texts_changed | song.is_some_and(|song| song.apply_numbers(tag))
    }

    fn drop_source_release(&self, tag: &mut Tag) -> bool {
        match self.source_release {
            SourceRelease::Kept => false,
            SourceRelease::Dropped { compilation } => {
                let release = self
                    .release
                    .is_none()
                    .then_some(ItemKey::MusicBrainzReleaseId);
                let flag = (!compilation).then_some(ItemKey::FlagCompilation);
                let held: Vec<ItemKey> = release
                    .into_iter()
                    .chain(flag)
                    .chain([ItemKey::MusicBrainzTrackId])
                    .chain(SOURCE_RELEASE_KEYS)
                    .filter(|key| tag.get(*key).is_some())
                    .collect();
                for key in &held {
                    tag.remove_key(*key);
                }
                let flagged = compilation
                    && tag.get_string(ItemKey::FlagCompilation) != Some(COMPILATION_FLAG_SET);
                if flagged {
                    put_text(
                        tag,
                        ItemKey::FlagCompilation,
                        COMPILATION_FLAG_SET.to_owned(),
                    );
                }
                !held.is_empty() | flagged
            }
        }
    }
}

impl SongTags {
    fn apply_numbers(&self, tag: &mut Tag) -> bool {
        renumber(tag, Tag::disk, Tag::set_disk, self.disc)
            | renumber(tag, Tag::disk_total, Tag::set_disk_total, self.disc_total)
            | renumber(tag, Tag::track, Tag::set_track, self.track)
            | renumber(
                tag,
                Tag::track_total,
                Tag::set_track_total,
                self.track_total,
            )
    }
}

/// Why a music file could not be retagged safely.
#[derive(Debug, thiserror::Error)]
pub enum RetagError {
    /// Its format has no retag whose audio cider can check afterwards.
    #[error("cider does not retag this format")]
    Unsupported,
    /// Its head is not laid out as cider writes one.
    #[error("the file's tag cannot be written: {0}")]
    Layout(&'static str),
    /// The file's head could not be read.
    #[error("the file's tag could not be read")]
    Read(#[source] io::Error),
    /// The file could not be read or written as audio.
    #[error("the file could not be read or written as audio")]
    Audio(#[source] LoftyError),
    /// The file could not be read to check its audio.
    #[error("the audio could not be checked")]
    Check(#[source] FileOpError),
    /// The audio bytes or the length differ from the source's after the write.
    #[error("the tag write changed the audio")]
    AudioChanged,
}

// A format's own tag: how it is written back (an ID3v2.3 tag stays 2.3), and
// the totals it holds beside the ones the generic tag writes.
trait NativeTag {
    fn write_options(&self) -> WriteOptions;
    // `true` when such a total was held and is now gone.
    fn drop_other_totals(&mut self) -> bool;
}

impl NativeTag for Id3v2Tag {
    fn write_options(&self) -> WriteOptions {
        WriteOptions::default().use_id3v23(self.original_version() == Id3v2Version::V3)
    }

    fn drop_other_totals(&mut self) -> bool {
        0 < ID3V2_OTHER_TOTALS
            .iter()
            .map(|description| std::iter::from_fn(|| self.remove_user_text(description)).count())
            .sum::<usize>()
    }
}

impl NativeTag for VorbisComments {
    fn write_options(&self) -> WriteOptions {
        WriteOptions::default()
    }

    // `remove` reorders the comments it leaves, so the others are taken out and
    // pushed back in their order.
    fn drop_other_totals(&mut self) -> bool {
        let other_total = |key: &str| {
            VORBIS_OTHER_TOTALS
                .iter()
                .any(|total| total.eq_ignore_ascii_case(key))
        };
        let held = self.items().any(|(key, _value)| other_total(key));
        if held {
            for (key, value) in self.take_items().filter(|(key, _value)| !other_total(key)) {
                self.push(key, value);
            }
        }
        held
    }
}

// `trkn` and `disk` hold an MP4's only totals.
impl NativeTag for Ilst {
    fn write_options(&self) -> WriteOptions {
        WriteOptions::default()
    }

    fn drop_other_totals(&mut self) -> bool {
        false
    }
}

// Unchecked: an ID3v2 tag maps its recording id onto a UFID frame only when the
// tag is merged back, so the checked insert would refuse that key.
fn put_text(tag: &mut Tag, key: ItemKey, value: String) {
    tag.insert_unchecked(TagItem::new(key, ItemValue::Text(value)));
}

// `true` when the number `held` reads differs from `wanted`, which `set` writes.
fn renumber(
    tag: &mut Tag,
    held: fn(&Tag) -> Option<u32>,
    set: fn(&mut Tag, u32),
    wanted: u16,
) -> bool {
    let differs = held(tag) != Some(u32::from(wanted));
    if differs {
        set(tag, u32::from(wanted));
    }
    differs
}

// `true` when a field differed and the file was rewritten.
pub(crate) fn write_title_tags_blocking(
    path: &Path,
    wanted: &TitleTags,
) -> Result<bool, RetagError> {
    match payload::retaggable_type_blocking(path)? {
        FileType::Flac => edit_blocking::<FlacFile, VorbisComments>(
            path,
            wanted,
            FlacFile::remove_vorbis_comments,
            FlacFile::set_vorbis_comments,
        ),
        FileType::Mpeg => edit_blocking::<MpegFile, Id3v2Tag>(
            path,
            wanted,
            MpegFile::remove_id3v2,
            MpegFile::set_id3v2,
        ),
        _ => edit_blocking::<Mp4File, Ilst>(path, wanted, Mp4File::remove_ilst, Mp4File::set_ilst),
    }
}

// Whether the content probe reads the file as a format the retag can check;
// a file it cannot read is not one, and the cause is logged.
pub(crate) async fn retaggable(path: &Path) -> Result<bool, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        Ok(match payload::retaggable_type_blocking(&target) {
            Ok(_file_type) => true,
            Err(RetagError::Unsupported) => false,
            Err(err) => {
                tracing::debug!(path = %target.display(), error = %err, cause = ?err.source().map(ToString::to_string), "the file's format could not be probed; it moves untagged");
                false
            }
        })
    })
    .await
}

// The file's own tag is split, so every item the generic tag cannot hold (art,
// ReplayGain, comments, a format's own frames) but another total goes back
// untouched.
fn edit_blocking<A, T>(
    path: &Path,
    wanted: &TitleTags,
    take: fn(&mut A) -> Option<T>,
    put: fn(&mut A, T) -> Option<T>,
) -> Result<bool, RetagError>
where
    A: AudioFile,
    T: SplitTag + Default + NativeTag,
    <T as SplitTag>::Remainder: MergeTag<Merged = T>,
{
    let write_err = |err: io::Error| RetagError::Audio(LoftyError::from(err));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(write_err)?;
    let mut audio = A::read_from(&mut file, ParseOptions::new()).map_err(RetagError::Audio)?;
    let mut held = take(&mut audio).unwrap_or_default();
    let options = held.write_options();
    let totals_dropped = held.drop_other_totals();
    let (remainder, mut tag) = held.split_tag();
    let changed = totals_dropped | wanted.apply(&mut tag);
    if changed {
        put(&mut audio, remainder.merge_tag(tag));
        file.rewind().map_err(write_err)?;
        audio
            .save_to(&mut file, options)
            .map_err(RetagError::Audio)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod test;
