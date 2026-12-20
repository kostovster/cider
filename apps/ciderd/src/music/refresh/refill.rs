use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use cider_core::{MbId, MediaType, Track, TrackMetadata};
use cider_import::place::TitleFolder;
use cider_storage::{
    FileAdoption, FolderOwnFile, NewTrack, PlannedTrack, RecordingFile, SourceTrack,
};

// The same title within this many milliseconds is the same track.
const MERGED_RECORDING_TOLERANCE_MS: u64 = 3_000;

// What separates the fields of a `<artist> - <album> - NN - <title>` file name.
const NAME_FIELD_SEPARATOR: &str = " - ";

const TRACK_NUMBER_MAX_DIGITS: usize = 3;

const DISC_NUMBER_MAX_DIGITS: usize = 2;

// What may follow a number that opens a file name (`07 Title`, `07. Title`, `07 - Title`, `07_Title`, `1-07 Title`).
const NUMBER_TERMINATORS: [char; 4] = [' ', '.', '_', '-'];

const DISC_TRACK_SEPARATORS: [char; 2] = ['-', '.'];

// An album's home folder holds more than one in this many of its own files.
const MAJORITY_DIVISOR: usize = 2;

/// Why an album's stored tracks and a provider tracklist are not the same
/// release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disagreement {
    /// The two list different disc numbers.
    DiscLayout,
    /// The provider lists fewer tracks on the disc than the album's highest
    /// stored track number there.
    ShortDisc { disc: u16 },
    /// Both carry a recording at the slot and neither the recording ids nor the
    /// title and duration match.
    ConflictingSlot {
        /// The slot's disc.
        disc: u16,
        /// The slot's track number.
        track: u16,
    },
    /// No slot carries a matching recording on both sides.
    NoSharedRecording,
}

/// An album's home folder, when the refill may take files out of it, with the
/// files of the album's missing recordings that sit in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeFolder {
    /// The `<music root>/<artist>/<album>` folder.
    pub path: String,
    /// Files inside `path`, by the recording their track carries.
    pub files: HashMap<MbId, Vec<RecordingFile>>,
    /// Every other album holding one of `files`, with the paths of its own
    /// (lowest-id) files inside `path`.
    pub others_own_files: HashMap<i64, Vec<String>>,
}

/// The inserts a refill plans for an album that agrees with its provider
/// tracklist, and the free slots it leaves out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FillPlan {
    /// Tracks to insert, each with the file it takes over, if any.
    pub tracks: Vec<PlannedTrack>,
    /// Free slots past a disc's highest stored track left out for lack of
    /// folder evidence.
    pub unproven: usize,
    /// Free slots left out because the album already holds their recording as
    /// often as the provider lists it.
    pub duplicates: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatedSlot {
    Slot { disc: Option<u16>, track: u16 },
    // No slot, one in a form this reading cannot tell, or two statements that disagree.
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NamedSlot {
    disc: Option<u16>,
    track: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameStatement {
    Nothing,
    Slot(NamedSlot),
    Unreadable,
}

/// Whether `stored` — an album's tracks, at least one — and `listed` — the
/// provider's tracklist for the album — are the same release.
///
/// # Errors
/// The first [`Disagreement`] found.
pub fn agreement(stored: &[Track], listed: &[TrackMetadata]) -> Result<(), Disagreement> {
    debug_assert!(
        !stored.is_empty(),
        "precondition: agreement is judged for an album holding tracks",
    );
    let stored_discs: BTreeSet<u16> = stored.iter().map(|track| track.disc_number).collect();
    let listed_discs: BTreeSet<u16> = listed.iter().map(|track| track.disc_number).collect();
    let highest = highest_stored(stored);
    let short_disc = stored_discs.iter().copied().find(|disc| {
        let listed_on_disc = listed
            .iter()
            .filter(|track| track.disc_number == *disc)
            .count();
        highest
            .get(disc)
            .is_some_and(|max| listed_on_disc < usize::from(*max))
    });
    if stored_discs != listed_discs {
        Err(Disagreement::DiscLayout)
    } else if let Some(disc) = short_disc {
        Err(Disagreement::ShortDisc { disc })
    } else {
        shared_recordings(stored, listed)
    }
}

/// Every listed track of a track-less album as a planned insert, the first
/// listing of a slot winning.
pub fn plan_all(album_id: i64, listed: &[TrackMetadata]) -> Vec<PlannedTrack> {
    TrackMetadata::first_per_slot(listed)
        .map(|entry| PlannedTrack {
            track: new_track(album_id, entry),
            adopt: None,
        })
        .collect()
}

/// The recordings the provider lists at slots `stored` leaves free.
pub fn missing_recordings(stored: &[Track], listed: &[TrackMetadata]) -> Vec<MbId> {
    let taken: HashSet<(u16, u16)> = stored
        .iter()
        .map(|track| (track.disc_number, track.track_number))
        .collect();
    let recordings: BTreeSet<&MbId> = listed
        .iter()
        .filter(|entry| !taken.contains(&(entry.disc_number, entry.track_number)))
        .filter_map(|entry| entry.mb_id.as_ref())
        .collect();
    recordings.into_iter().cloned().collect()
}

/// Whether album `album_id` may take files out of the folder whose own
/// (lowest-id) files are `own_files`: every one of them either backs a track of
/// the album or carries one of the album's `missing` recordings — a file
/// recorded on another album's track while it sits in this album's folder. A
/// folder another album really shares, holding that album's other recordings,
/// is never usable.
pub fn home_is_usable(album_id: i64, missing: &[MbId], own_files: &[FolderOwnFile]) -> bool {
    own_files.iter().all(|file| {
        file.album_id == album_id
            || file
                .recording
                .as_ref()
                .is_some_and(|recording| missing.contains(recording))
    })
}

/// Plan the inserts for the free slots of an album whose `stored` tracks agree
/// with `listed`. A free slot below its disc's highest
/// stored track is planned; one past it only when `home` holds a file of its
/// recording that names the slot and that the album may take. A slot whose
/// recording the album already holds as often as the provider lists it is never
/// planned, so a refill cannot duplicate a recording.
pub fn plan_fill(
    album_id: i64,
    stored: &[Track],
    listed: &[TrackMetadata],
    home: Option<&HomeFolder>,
) -> FillPlan {
    let unrestricted = plan_slots(album_id, stored, listed, home, &HashSet::new());
    let at_home = home.map_or_else(HashSet::new, |folder| albums_at_home(folder, &unrestricted));
    if at_home.is_empty() {
        unrestricted
    } else {
        plan_slots(album_id, stored, listed, home, &at_home)
    }
}

fn plan_slots(
    album_id: i64,
    stored: &[Track],
    listed: &[TrackMetadata],
    home: Option<&HomeFolder>,
    at_home: &HashSet<i64>,
) -> FillPlan {
    let highest = highest_stored(stored);
    let multi_disc = 1 < highest.len();
    let listed_counts = recording_counts(listed.iter().map(|entry| entry.mb_id.as_ref()));
    let mut held = recording_counts(stored.iter().map(|track| track.mb_id.as_ref()));
    let mut slots: HashSet<(u16, u16)> = stored
        .iter()
        .map(|track| (track.disc_number, track.track_number))
        .collect();
    let mut plan = FillPlan::default();
    for entry in listed {
        if !slots.insert((entry.disc_number, entry.track_number)) {
            continue;
        }
        let recording = entry.mb_id.as_ref();
        let held_already = recording.map_or(0, |id| held.get(id).copied().unwrap_or(0));
        let listed_times = recording.map_or(0, |id| listed_counts.get(id).copied().unwrap_or(0));
        if recording.is_some() && listed_times <= held_already {
            plan.duplicates += 1;
            continue;
        }
        let disc_implied = !multi_disc || recording_on_one_disc(listed, recording);
        let naming = files_naming(home, entry, disc_implied);
        let past_highest = highest
            .get(&entry.disc_number)
            .is_none_or(|max| *max < entry.track_number);
        let takeable = naming.iter().any(|file| may_take(album_id, at_home, file));
        if past_highest && !takeable {
            plan.unproven += 1;
            continue;
        }
        if let Some(id) = recording {
            *held.entry(id.clone()).or_default() += 1;
        }
        let adopt = match (home, naming.as_slice()) {
            (Some(folder), [only]) if may_take(album_id, at_home, only) => {
                Some(adoption(album_id, &folder.path, only))
            }
            _ => None,
        };
        plan.tracks.push(PlannedTrack {
            track: new_track(album_id, entry),
            adopt,
        });
    }
    plan
}

fn albums_at_home(home: &HomeFolder, plan: &FillPlan) -> HashSet<i64> {
    let taken_ids: HashSet<i64> = plan
        .tracks
        .iter()
        .filter_map(|planned| planned.adopt.as_ref())
        .map(|adoption| adoption.file_id)
        .collect();
    let taken_paths: HashSet<&str> = home
        .files
        .values()
        .flatten()
        .filter(|file| taken_ids.contains(&file.file_id))
        .map(|file| file.path.as_str())
        .collect();
    home.others_own_files
        .iter()
        .filter(|(_album, own_paths)| {
            own_paths
                .iter()
                .any(|path| !taken_paths.contains(path.as_str()))
        })
        .map(|(album, _own_paths)| *album)
        .collect()
}

/// The `<root>/<artist>/<album>` folder of `path`: the longest of the music
/// `roots` it sits under, plus the next two path components — `None` when the
/// path is under no root or less than two folders below it.
pub fn album_folder(path: &str, roots: &[PathBuf]) -> Option<String> {
    TitleFolder::of(MediaType::Music, Path::new(path), roots)
        .and_then(|folder| folder.path().to_str().map(str::to_owned))
}

/// The album folder holding more than half of
/// `own_paths` — an album's tracks' own files — when one does.
pub fn home_folder(own_paths: &[String], roots: &[PathBuf]) -> Option<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for folder in own_paths
        .iter()
        .filter_map(|path| album_folder(path, roots))
    {
        *counts.entry(folder).or_default() += 1;
    }
    counts
        .into_iter()
        .find(|(_folder, count)| own_paths.len() < count * MAJORITY_DIVISOR)
        .map(|(folder, _count)| folder)
}

fn highest_stored(stored: &[Track]) -> HashMap<u16, u16> {
    let mut highest: HashMap<u16, u16> = HashMap::new();
    for track in stored {
        let max = highest.entry(track.disc_number).or_default();
        *max = (*max).max(track.track_number);
    }
    highest
}

fn shared_recordings(stored: &[Track], listed: &[TrackMetadata]) -> Result<(), Disagreement> {
    let by_slot = listed_by_slot(listed);
    stored
        .iter()
        .filter_map(|track| {
            by_slot
                .get(&(track.disc_number, track.track_number))
                .filter(|entry| track.mb_id.is_some() && entry.mb_id.is_some())
                .map(|entry| (track, *entry))
        })
        .try_fold(false, |_shared, (track, entry)| {
            if same_recording(track, entry) {
                Ok(true)
            } else {
                Err(Disagreement::ConflictingSlot {
                    disc: track.disc_number,
                    track: track.track_number,
                })
            }
        })
        .and_then(|shared| {
            if shared {
                Ok(())
            } else {
                Err(Disagreement::NoSharedRecording)
            }
        })
}

fn listed_by_slot(listed: &[TrackMetadata]) -> HashMap<(u16, u16), &TrackMetadata> {
    let mut by_slot = HashMap::new();
    for entry in listed {
        by_slot
            .entry((entry.disc_number, entry.track_number))
            .or_insert(entry);
    }
    by_slot
}

fn recording_counts<'recordings, I>(recordings: I) -> HashMap<MbId, usize>
where
    I: Iterator<Item = Option<&'recordings MbId>>,
{
    let mut counts: HashMap<MbId, usize> = HashMap::new();
    for recording in recordings.flatten() {
        *counts.entry(recording.clone()).or_default() += 1;
    }
    counts
}

fn recording_on_one_disc(listed: &[TrackMetadata], recording: Option<&MbId>) -> bool {
    recording.is_some_and(|id| {
        listed
            .iter()
            .filter(|entry| entry.mb_id.as_ref() == Some(id))
            .map(|entry| entry.disc_number)
            .collect::<BTreeSet<u16>>()
            .len()
            == 1
    })
}

fn same_recording(stored: &Track, listed: &TrackMetadata) -> bool {
    stored.mb_id == listed.mb_id
        || (stored.title.to_lowercase() == listed.title.to_lowercase()
            && stored
                .duration_ms
                .zip(listed.duration_ms)
                .is_some_and(|(ours, theirs)| {
                    ours.abs_diff(theirs) <= MERGED_RECORDING_TOLERANCE_MS
                }))
}

fn files_naming<'home>(
    home: Option<&'home HomeFolder>,
    entry: &TrackMetadata,
    disc_implied: bool,
) -> Vec<&'home RecordingFile> {
    home.zip(entry.mb_id.as_ref())
        .and_then(|(folder, recording)| {
            folder.files.get(recording).map(|files| {
                files
                    .iter()
                    .filter(|file| {
                        names_slot(stated_slot(&file.path, &folder.path), entry, disc_implied)
                    })
                    .collect()
            })
        })
        .unwrap_or_default()
}

// Whether album `album_id` may take `file` out of its home folder: a file of one of its own tracks only while that track keeps another file, a file of another album's track unless that album is `at_home` in the folder.
fn may_take(album_id: i64, at_home: &HashSet<i64>, file: &RecordingFile) -> bool {
    if file.album_id == album_id {
        1 < file.track_file_count
    } else {
        !at_home.contains(&file.album_id)
    }
}

fn names_slot(stated: StatedSlot, entry: &TrackMetadata, disc_implied: bool) -> bool {
    match stated {
        StatedSlot::Slot { disc, track } => {
            track == entry.track_number
                && disc.map_or(disc_implied, |stated_disc| stated_disc == entry.disc_number)
        }
        StatedSlot::Unreadable => false,
    }
}

// Another album's track may be left without the file; one of this album must keep another.
fn adoption(album_id: i64, folder: &str, file: &RecordingFile) -> FileAdoption {
    FileAdoption {
        file_id: file.file_id,
        from_track_id: file.track_id,
        folder: folder.to_owned(),
        source: if file.album_id == album_id {
            SourceTrack::KeepsAFile
        } else {
            SourceTrack::MayEmpty
        },
    }
}

fn stated_slot(path: &str, folder: &str) -> StatedSlot {
    let inner = path
        .strip_prefix(folder)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path);
    let (subfolder, file_name) = inner
        .rsplit_once('/')
        .map_or((None, inner), |(dirs, name)| {
            (dirs.rsplit('/').next(), name)
        });
    let folder_disc = subfolder.map_or_else(
        || {
            folder
                .rsplit('/')
                .next()
                .and_then(cider_core::medium_folder_number)
        },
        cider_core::medium_folder_number,
    );
    named_slot(file_name)
        .and_then(|named| match (named.disc, folder_disc) {
            (Some(name_disc), Some(foldered)) if name_disc != foldered => None,
            (name_disc, foldered) => Some(StatedSlot::Slot {
                disc: name_disc.or(foldered),
                track: named.track,
            }),
        })
        .unwrap_or(StatedSlot::Unreadable)
}

// An opening `NN`, `D-NN` or `D.NN` number and the number fields of a `<artist> - <album> - [DD - ]NN - <title>` name, which must agree.
fn named_slot(file_name: &str) -> Option<NamedSlot> {
    match (prefix_slot(file_name), field_slot(file_name)) {
        (NameStatement::Slot(slot), NameStatement::Nothing)
        | (NameStatement::Nothing, NameStatement::Slot(slot)) => Some(slot),
        (NameStatement::Slot(prefix), NameStatement::Slot(field)) => {
            let disc_agrees = prefix
                .disc
                .zip(field.disc)
                .is_none_or(|(prefixed, fielded)| prefixed == fielded);
            (prefix.track == field.track && disc_agrees).then_some(NamedSlot {
                disc: prefix.disc.or(field.disc),
                track: prefix.track,
            })
        }
        (NameStatement::Nothing | NameStatement::Unreadable, _)
        | (NameStatement::Slot(_), NameStatement::Unreadable) => None,
    }
}

// A number followed by a disc/track separator and another number is a `D-NN` prefix, read whole or not at all.
fn prefix_slot(file_name: &str) -> NameStatement {
    let digits = leading_digits(file_name);
    let rest = &file_name[digits.len()..];
    let disc_track = rest
        .strip_prefix(DISC_TRACK_SEPARATORS)
        .filter(|after| after.starts_with(|character: char| character.is_ascii_digit()));
    if digits.is_empty() {
        NameStatement::Nothing
    } else if let Some(after) = disc_track {
        let track = leading_digits(after);
        (digits.len() <= DISC_NUMBER_MAX_DIGITS
            && track.len() <= TRACK_NUMBER_MAX_DIGITS
            && after[track.len()..].starts_with(NUMBER_TERMINATORS))
        .then(|| digits.parse().ok().zip(track.parse().ok()))
        .flatten()
        .map_or(NameStatement::Unreadable, |(disc, track)| {
            NameStatement::Slot(NamedSlot {
                disc: Some(disc),
                track,
            })
        })
    } else {
        (digits.len() <= TRACK_NUMBER_MAX_DIGITS && rest.starts_with(NUMBER_TERMINATORS))
            .then(|| digits.parse().ok())
            .flatten()
            .map_or(NameStatement::Unreadable, |track| {
                NameStatement::Slot(NamedSlot { disc: None, track })
            })
    }
}

// A ` - NN - ` inside the artist, album or title also reads as a number field. That is safe: it
// can only move a file already carrying the slot's recording onto it, when no other file names it.
fn field_slot(file_name: &str) -> NameStatement {
    let fields: Vec<&str> = file_name.split(NAME_FIELD_SEPARATOR).collect();
    let numbers: Vec<u16> = fields
        .get(1..fields.len().saturating_sub(1))
        .unwrap_or_default()
        .iter()
        .filter(|field| {
            (1..=TRACK_NUMBER_MAX_DIGITS).contains(&field.len())
                && field.bytes().all(|byte| byte.is_ascii_digit())
        })
        .filter_map(|field| field.parse().ok())
        .collect();
    match numbers.as_slice() {
        [] => NameStatement::Nothing,
        [track] => NameStatement::Slot(NamedSlot {
            disc: None,
            track: *track,
        }),
        [disc, track] => NameStatement::Slot(NamedSlot {
            disc: Some(*disc),
            track: *track,
        }),
        _ => NameStatement::Unreadable,
    }
}

fn leading_digits(text: &str) -> &str {
    let end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    &text[..end]
}

// The per-track artist credit is not stored on the track row: the import reads
// it from the file's own tag for a compilation.
fn new_track(album_id: i64, entry: &TrackMetadata) -> NewTrack {
    NewTrack {
        album_id,
        mb_id: entry.mb_id.clone(),
        disc_number: entry.disc_number,
        track_number: entry.track_number,
        title: entry.title.clone(),
        duration_ms: entry.duration_ms,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::path::{Path, PathBuf};

    use cider_core::{MbId, MediaType, Track, TrackMetadata};
    use cider_import::place::TitleFolder;
    use cider_storage::FolderOwnFile;

    use super::{
        Disagreement, StatedSlot, agreement, album_folder, home_folder, home_is_usable, stated_slot,
    };

    const STORED_RECORDING: &str = "11111111-1111-4111-8111-000000000001";
    const MERGED_RECORDING: &str = "22222222-2222-4222-8222-000000000001";

    fn roots() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/music"),
            PathBuf::from("/music/Various Artists/"),
        ]
    }

    fn listed(disc: u16, number: u16) -> TrackMetadata {
        TrackMetadata {
            mb_id: None,
            disc_number: disc,
            track_number: number,
            title: "Track".to_owned(),
            artist_credit: "Artist".to_owned(),
            duration_ms: None,
        }
    }

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("mbid")
    }

    #[test]
    fn a_merged_recording_agrees_within_three_seconds_and_conflicts_past_them() {
        let stored = [Track {
            id: 1,
            album_id: 1,
            mb_id: Some(mbid(STORED_RECORDING)),
            disc_number: 1,
            track_number: 1,
            title: "Airbag".to_owned(),
            duration_ms: Some(284_000),
        }];
        let merged = |title: &str, duration_ms: i64| {
            [TrackMetadata {
                mb_id: Some(mbid(MERGED_RECORDING)),
                title: title.to_owned(),
                duration_ms: Some(duration_ms),
                ..listed(1, 1)
            }]
        };
        let conflict = Err(Disagreement::ConflictingSlot { disc: 1, track: 1 });
        assert_eq!(
            vec![Ok(()), Ok(()), conflict, conflict],
            vec![
                agreement(&stored, &merged("AIRBAG", 287_000)),
                agreement(&stored, &merged("airbag", 281_000)),
                agreement(&stored, &merged("Airbag", 287_001)),
                agreement(&stored, &merged("Lucky", 284_000)),
            ],
            "another recording id agrees only with the same title and a duration within \
             three seconds either way",
        );
    }

    #[test]
    fn album_folder_is_the_root_artist_and_album_under_the_longest_root() {
        assert_eq!(
            vec![
                Some("/music/Makoto/Eastern Dub (2007)".to_owned()),
                Some("/music/Blame/Between Worlds EP".to_owned()),
                Some("/music/Various Artists/Om Lounge 9/CD 01".to_owned()),
                None,
                None,
                None,
            ],
            [
                "/music/Makoto/Eastern Dub (2007)/02 Eastern Dub.mp3",
                "/music/Blame/Between Worlds EP/Disc 02/2-02 Between Worlds.mp3",
                "/music/Various Artists/Om Lounge 9/CD 01/09 Smile.mp3",
                "/music/Makoto/loose file.mp3",
                "/musicals/Cats/Act 1/01 Overture.flac",
                "/elsewhere/Artist/Album/01 Track.flac",
            ]
            .map(|path| album_folder(path, &roots()))
            .to_vec(),
            "an album folder is two components below the longest matching music root; a \
             file too shallow, under a sibling-named directory or outside every root has \
             none",
        );
    }

    #[test]
    fn home_folder_needs_more_than_half_of_the_own_files() {
        let own = |paths: &[&str]| {
            paths
                .iter()
                .map(|path| (*path).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            (
                Some("/music/Groove Armada/Northern Star (1998)".to_owned()),
                None,
                None,
            ),
            (
                home_folder(
                    &own(&[
                        "/music/Groove Armada/Northern Star (1998)/01 A.flac",
                        "/music/Groove Armada/Northern Star (1998)/02 B.flac",
                        "/music/Groove Armada/Vertigo (1999)/03 C.flac",
                    ]),
                    &roots(),
                ),
                home_folder(
                    &own(&[
                        "/music/UNKLE/DO6KLQ~I/01 A.flac",
                        "/music/UNKLE/DBGNG4~G/02 B.flac",
                    ]),
                    &roots(),
                ),
                home_folder(&[], &roots()),
            ),
            "a strict majority of the own files picks the home folder; a split or an \
             album without files has none",
        );
    }

    #[test]
    fn refill_home_is_unchanged() {
        let own: Vec<String> = [
            "/music/Moby/Play (1999)/01 A.flac",
            "/music/Moby/Play (1999)/02 B.flac",
            "/music/Moby/Play/03 C.flac",
            "/music/Moby/Play [Deluxe]/04 D.flac",
        ]
        .map(str::to_owned)
        .to_vec();

        assert_eq!(
            (None, Some(Path::new("/music/Moby/Play (1999)"))),
            (
                home_folder(&own, &roots()),
                cider_import::place::home_of(MediaType::Music, &own, &roots())
                    .as_ref()
                    .map(TitleFolder::path),
            ),
            "the refill still needs a strict majority where a placement takes the folder \
             holding the most",
        );
    }

    #[test]
    fn a_folder_is_usable_only_when_other_albums_files_there_are_missing_recordings() {
        let own_file = |album_id, recording: Option<&str>| FolderOwnFile {
            album_id,
            recording: recording.map(mbid),
        };
        let missing = [mbid(MERGED_RECORDING)];
        assert_eq!(
            vec![true, true, false, false],
            vec![
                home_is_usable(1, &missing, &[own_file(1, Some(STORED_RECORDING))]),
                home_is_usable(1, &missing, &[own_file(2, Some(MERGED_RECORDING))]),
                home_is_usable(1, &missing, &[own_file(2, Some(STORED_RECORDING))]),
                home_is_usable(1, &missing, &[own_file(2, None)]),
            ],
            "the album's own files and another album's file of a recording the album \
             misses keep the folder usable; another album's other file does not",
        );
    }

    #[test]
    fn a_file_states_its_slot_by_name_prefix_fields_and_disc_folder() {
        const FOLDER: &str = "/music/Blame/Between Worlds EP";
        const DISC_FOLDER: &str = "/music/Various Artists/Om Lounge 9/CD 01";
        let stated = |folder: &str, inner: &str| stated_slot(&format!("{folder}/{inner}"), folder);
        let slot = |disc, track| StatedSlot::Slot { disc, track };
        assert_eq!(
            vec![
                slot(None, 2),
                slot(None, 2),
                slot(Some(1), 3),
                slot(Some(1), 3),
                slot(None, 5),
                slot(Some(1), 1),
                slot(Some(2), 2),
                slot(Some(1), 9),
                slot(Some(1), 2),
                slot(None, 2),
            ],
            vec![
                stated(FOLDER, "02 Theme.mp3"),
                stated(FOLDER, "02. Theme.mp3"),
                stated(FOLDER, "1-03 Blame - Centuries.m4a"),
                stated(FOLDER, "1.03 Blame - Centuries.m4a"),
                stated(FOLDER, "Blame - Between Worlds - 05 - Theme.mp3"),
                stated(
                    FOLDER,
                    "Chameleon - Points in Time 009 - 01 - 01 - Listen.mp3"
                ),
                stated(FOLDER, "Disc 02/2-02 Theme.mp3"),
                stated(DISC_FOLDER, "09 Smile.mp3"),
                stated(FOLDER, "12 Vinyl 01/Blame - EP - 02 - Theme.mp3"),
                stated(FOLDER, "Session 2/Blame - EP - 02 - Theme.mp3"),
            ],
            "an opening NN, D-NN or D.NN number, the number fields of an artist - album - \
             NN - title name, and a disc folder below or at the home folder each state the \
             slot; a folder that is no disc folder states nothing",
        );
    }

    #[test]
    fn a_file_stating_no_slot_an_unreadable_one_or_two_that_disagree_is_unreadable() {
        const FOLDER: &str = "/music/Blame/Between Worlds EP";
        let stated = |inner: &str| stated_slot(&format!("{FOLDER}/{inner}"), FOLDER);
        assert_eq!(
            vec![StatedSlot::Unreadable; 8],
            vec![
                stated("Blame - Centuries.m4a"),
                stated("360° Clic.mp3"),
                stated("A1 Blame - Centuries.m4a"),
                stated("03 Blame - EP - 05 - Centuries.m4a"),
                stated("CD 01/2-03 Blame - Centuries.m4a"),
                stated("Blame - 1 - 2 - 3 - Centuries.m4a"),
                stated("1-03Title.flac"),
                stated("1-1000 x.flac"),
            ],
            "no number, a number in an unknown form, a prefix and a field or a name and a \
             disc folder that disagree, too many number fields, and a disc-track prefix \
             failing its own checks all leave the slot unreadable",
        );
    }

    #[test]
    fn a_home_folder_opening_with_a_medium_label_and_a_number_states_its_disc() {
        let stated = |folder: &str| stated_slot(&format!("{folder}/05 Title.mp3"), folder);
        let slot = |disc| StatedSlot::Slot { disc, track: 5 };
        assert_eq!(
            vec![
                slot(Some(2)),
                slot(Some(1)),
                slot(Some(1)),
                slot(None),
                slot(None),
                slot(Some(2023)),
            ],
            vec![
                stated("/music/Various Artists/Om Lounge 9/Disc 2"),
                stated("/music/Various Artists/Om Lounge 9/12 Vinyl 01"),
                stated("/music/Various Artists/Om Lounge 9/7\" Vinyl 01"),
                stated("/music/Various Artists/Sounds of the Vinyl 2"),
                stated("/music/Various Artists/Best of CD 2"),
                stated("/music/Various Artists/Om Lounge 9/CD 2023"),
            ],
            "a home folder states its disc only when its name is a medium label and a disc \
             number, after an optional size and before an optional separated tail; an album \
             title ending in a label and a number states none",
        );
    }

    #[test]
    fn a_disc_folder_named_without_a_space_or_with_a_title_states_its_disc() {
        const FOLDER: &str = "/music/Various Artists/Om Lounge 9";
        let stated = |inner: &str| stated_slot(&format!("{FOLDER}/{inner}"), FOLDER);
        let slot = |disc, track| StatedSlot::Slot { disc, track };
        assert_eq!(
            vec![
                slot(Some(1), 3),
                slot(Some(2), 5),
                slot(Some(1), 4),
                slot(Some(2), 6),
                slot(Some(1), 7),
            ],
            vec![
                stated("CD1/03 Title.flac"),
                stated("Disc 2 - Title/05 x.flac"),
                stated("Cassette 1/04 x.flac"),
                stated("SACD 2/06 x.flac"),
                stated("Vinyl1/07 x.flac"),
            ],
            "a medium folder states its disc with no space before the number, with a title \
             after it, and under the cassette, SACD and vinyl labels",
        );
    }
}
