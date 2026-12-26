//! Unreadable partial downloads of a library-scan unit, deleted once a
//! readable twin of theirs took its track.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use cider_core::MediaType;
use cider_storage::{CopySettled, SettledUnit, Storage};

use crate::error::ImportError;
use crate::fs;
use crate::fs::delete::Duplicate;

use super::outcome::MusicImportOutcome;
use super::settling;

// The copy suffixes a download client or file manager gives a second copy, as
// the real folders show them: `Intro(1)`, `Intro (2)`, `Intro copy`.
const COPY_WORD: &str = " copy";
// A copy counter's digits, so a bracketed year (`Song (2003)`) names no copy.
const COUNTER_DIGITS: RangeInclusive<usize> = 1..=2;
// The counter a first copy beside its original takes.
const FIRST_COPY: usize = 1;
const EXTENSION_SEPARATOR: &str = ".";

/// A file of a library-scan unit that took its track, and the file that track
/// keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TookTrack {
    twin: PathBuf,
    kept: PathBuf,
    album_id: i64,
}

impl TookTrack {
    /// The file `outcome` settled on its track; `None` for an outcome that
    /// took no track.
    #[must_use]
    pub fn of(outcome: &MusicImportOutcome) -> Option<Self> {
        match outcome {
            MusicImportOutcome::Imported { album_id, landed }
            | MusicImportOutcome::SkippedIdentical { album_id, landed }
            | MusicImportOutcome::Replaced {
                album_id, landed, ..
            } => Some(Self {
                twin: PathBuf::from(&landed.source),
                kept: PathBuf::from(&landed.path),
                album_id: *album_id,
            }),
            MusicImportOutcome::RemovedAsCopy {
                album_id,
                source,
                kept,
                ..
            } => Some(Self {
                twin: PathBuf::from(source),
                kept: PathBuf::from(kept),
                album_id: *album_id,
            }),
            MusicImportOutcome::Conflict { .. }
            | MusicImportOutcome::NoTrackMatch { .. }
            | MusicImportOutcome::LengthRefused { .. }
            | MusicImportOutcome::ContestedSlot { .. }
            | MusicImportOutcome::RecordedOnAnotherAlbum { .. }
            | MusicImportOutcome::TaggedForAnotherAlbum { .. }
            | MusicImportOutcome::SkippedNonUtf8Path { .. } => None,
        }
    }

    /// `file`, which `album_id` records where it lies.
    #[must_use]
    pub fn recorded(file: PathBuf, album_id: i64) -> Self {
        Self {
            twin: file.clone(),
            kept: file,
            album_id,
        }
    }
}

/// Delete each of `unreadable` whose twin in `took` (same folder, same name
/// save a copy suffix) took its track.
///
/// The caller holds the adoption lock's turn.
///
/// # Errors
/// [`ImportError`] when the root folders cannot be read or an event cannot be
/// recorded.
pub async fn drop_partials(
    storage: &Storage,
    unreadable: &[PathBuf],
    took: &[TookTrack],
    now: Timestamp,
) -> Result<(), ImportError> {
    if unreadable.is_empty() {
        return Ok(());
    }
    let roots = storage.root_folders().paths_for(MediaType::Music).await?;
    let mut dropped: BTreeMap<i64, (Vec<CopySettled>, Vec<PathBuf>)> = BTreeMap::new();
    for partial in unreadable {
        let Some(twin) = took.iter().find(|took| are_twins(partial, &took.twin)) else {
            tracing::debug!(
                partial = %partial.display(),
                "an unreadable audio file stays: no readable file named as its copy took a track",
            );
            continue;
        };
        let doomed = Duplicate {
            copy: partial.clone(),
            kept: twin.kept.clone(),
        };
        let deleted = fs::delete::delete_partial_within_roots(roots.clone(), doomed)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(partial = %partial.display(), error = %err, "an unreadable partial download stays");
                false
            });
        if deleted {
            let (settled, gone) = dropped.entry(twin.album_id).or_default();
            settled.push(CopySettled::RemovedPartial {
                partial: partial.display().to_string(),
                twin: twin.twin.display().to_string(),
            });
            gone.push(partial.clone());
        }
    }
    for (album_id, (settled, gone)) in dropped {
        let recorded = storage
            .track_files()
            .record_settled(&SettledUnit {
                album_id,
                landed: &[],
                replacements: &[],
                relocations: &[],
                reassignments: &[],
                removals: &[],
                settled: &settled,
                monitors_album: false,
                at: now,
            })
            .await?;
        debug_assert!(recorded, "a settle that changes no row is never refused");
        settling::prune_empty(album_id, &roots, &gone).await;
    }
    Ok(())
}

// The name beside `partial` that `are_twins` reads as its twin: its stem with
// a copy counter.
pub fn twin_name(partial: &Path) -> PathBuf {
    counted_name(partial, FIRST_COPY)
}

// `path` with the copy counter `count` after its stem, as `are_twins` reads it
// up to the counter's digits.
pub fn counted_name(path: &Path, count: usize) -> PathBuf {
    let mut name = path.file_stem().unwrap_or_default().to_os_string();
    name.push(format!(" ({count})"));
    if let Some(extension) = path.extension() {
        name.push(EXTENSION_SEPARATOR);
        name.push(extension);
    }
    path.with_file_name(name)
}

fn are_twins(partial: &Path, twin: &Path) -> bool {
    let extension = |path: &Path| {
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
    };
    partial != twin
        && partial.parent() == twin.parent()
        && extension(partial) == extension(twin)
        && named(partial).is_some_and(|partial| named(twin) == Some(partial))
}

fn named(path: &Path) -> Option<&str> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(before_copy_suffix)
}

fn before_copy_suffix(stem: &str) -> &str {
    counted(stem)
        .or_else(|| stem.strip_suffix(COPY_WORD))
        .unwrap_or(stem)
}

fn counted(stem: &str) -> Option<&str> {
    let (base, count) = stem.strip_suffix(')')?.rsplit_once('(')?;
    (COUNTER_DIGITS.contains(&count.len()) && count.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| base.trim_end())
}

#[cfg(test)]
mod test {
    use std::path::{Path, PathBuf};

    use cider_core::MediaType;
    use cider_storage::NewRootFolder;
    use cider_storage::test_util::{TestStorage, storage};
    use jiff::Timestamp;
    use proptest::prelude::{ProptestConfig, prop_assert, prop_assume, proptest};
    use proptest::sample::select;

    use super::{COPY_WORD, TookTrack, are_twins, drop_partials, twin_name};

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        // A scheme name whose title ends in no copy suffix of its own.
        #[test]
        fn the_twin_name_is_read_as_the_partial_s_twin(
            number in 1_u8..=99,
            title in "[A-Za-z][A-Za-z0-9 .,'&!()-]{0,30}[A-Za-z0-9!.]",
            extension in select(vec!["flac", "mp3", "m4a", "ogg", "opus", "FLAC"]),
        ) {
            prop_assume!(!title.ends_with(COPY_WORD));
            let partial = Path::new("/music/Artist/Album (2001)")
                .join(format!("{number:02} - {title}.{extension}"));
            prop_assert!(are_twins(&partial, &twin_name(&partial)));
        }
    }

    // Each partial beside the twin that took its track, and whether the
    // partial goes.
    const PAIRS: [(&str, &str, bool); 12] = [
        ("01 - Intro.m4a", "01 - Intro(1).m4a", true),
        ("02 - Swish.m4a", "02 - Swish (2).m4a", true),
        ("03 - California.m4a", "03 - California copy.m4a", true),
        ("04 - Low Down(1).m4a", "04 - Low Down.M4A", true),
        ("05 - Let Go.m4a", "05 - Let Go copy 2.m4a", false),
        ("06 - Century.m4a", "06 - Century - Copy.m4a", false),
        ("07 - Goodbye.m4a", "07 - Goodbye.flac", false),
        ("08 - Game Over.m4a", "08 - Game On(1).m4a", false),
        ("Carbon Copy.m4a", "Carbon.m4a", false),
        ("Song (2003).m4a", "Song.m4a", false),
        ("Track 2.m4a", "Track.m4a", false),
        ("09 - Making Love(1).m4a", "09 - Making Love(1).m4a", false),
    ];

    #[tokio::test]
    async fn a_partial_goes_only_beside_a_twin_named_as_its_copy() {
        let TestStorage { storage, dir } = storage().await;
        let root = dir.path().join("music");
        let folder = root.join("Onra/Swing Convention");
        let elsewhere = root.join("OXP/Swing Convention (2020)");
        for path in [&folder, &elsewhere] {
            std::fs::create_dir_all(path).expect("mkdir the folder");
        }
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: root.to_string_lossy().into_owned(),
                media_type: MediaType::Music,
                created_at: Timestamp::now(),
            })
            .await
            .expect("the root folder");
        let write = |path: &Path, bytes: &[u8]| std::fs::write(path, bytes).expect("write");
        let mut partials: Vec<PathBuf> = Vec::new();
        let mut took = Vec::new();
        for (partial, twin, _) in PAIRS {
            let (partial, twin) = (folder.join(partial), folder.join(twin));
            write(&twin, b"audio");
            write(&partial, b"ftyp, no moov");
            partials.push(partial);
            took.push(TookTrack::recorded(twin, 1));
        }
        let in_another_folder = folder.join("10 - Ten.m4a");
        write(&in_another_folder, b"ftyp, no moov");
        let other_twin = elsewhere.join("10 - Ten(1).m4a");
        write(&other_twin, b"audio");
        partials.push(in_another_folder);
        took.push(TookTrack::recorded(other_twin, 1));

        drop_partials(&storage, &partials, &took, Timestamp::now())
            .await
            .expect("the partials settle");

        let mut expected: Vec<bool> = PAIRS.iter().map(|(_, _, goes)| !goes).collect();
        expected.push(true);
        assert_eq!(
            expected,
            partials
                .iter()
                .map(|path| path.exists())
                .collect::<Vec<bool>>(),
            "a partial goes beside its '(1)', ' (2)' or ' copy' twin, either way round; never \
             beside ' copy 2', ' - Copy', another format or title, a title word, a year, a \
             number in the title, itself or a twin in another folder",
        );
    }
}
