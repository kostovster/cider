use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cider_core::{HeldStays, MediaType, QualityProfile, QualityTier};
use cider_download::{DownloadClient, QueueItem};
use cider_storage::Storage;

use crate::error::ImportError;
use crate::fs::{self, FileOpError, Move};
use crate::settle::video::{self, VideoRow};
use crate::weigh::{Held, Pick, Supersession};

// Matched case-insensitively against the file name, so a sample clip is never
// imported as the feature.
const SAMPLE_MARKER: &str = "sample";

// Whom the library row at an existing destination records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestinationRecord {
    Unrecorded,
    // The import's own target: its movie, one of its episodes, its track.
    Ours,
    Others,
}

impl DestinationRecord {
    // A destination is never overwritten. Ours already landed when it is the
    // source's own inode (a seeding torrent's hardlink, spared the whole-file
    // compare every tick) or bytes; an unrecorded copy of the source's bytes is
    // adopted in place; anything else is a conflict.
    pub async fn judge(
        self,
        source: &Path,
        destination: &Path,
    ) -> Result<CollisionVerdict, ImportError> {
        let verdict = match self {
            Self::Ours => {
                if fs::is_same_file(source, destination).await?
                    || files_have_same_bytes(source, destination).await?
                {
                    CollisionVerdict::AlreadyLanded
                } else {
                    CollisionVerdict::Conflict
                }
            }
            Self::Unrecorded => {
                if files_have_same_bytes(source, destination).await? {
                    CollisionVerdict::AdoptInPlace
                } else {
                    CollisionVerdict::Conflict
                }
            }
            Self::Others => CollisionVerdict::Conflict,
        };
        Ok(verdict)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionVerdict {
    AlreadyLanded,
    AdoptInPlace,
    Conflict,
}

pub enum RejectImport {
    NotAnUpgrade {
        candidate: QualityTier,
        existing: QualityTier,
    },
    // The best existing file already meets the profile's cutoff, so upgrading
    // stops even when the candidate ranks strictly higher.
    CutoffSatisfied {
        candidate: QualityTier,
        existing: QualityTier,
        cutoff: QualityTier,
    },
}

impl RejectImport {
    pub fn into_error(self, source: &Path) -> ImportError {
        match self {
            Self::NotAnUpgrade {
                candidate,
                existing,
            } => ImportError::NotAnUpgrade {
                release: file_stem_lossy(source),
                candidate,
                existing,
            },
            Self::CutoffSatisfied {
                candidate,
                existing,
                cutoff,
            } => ImportError::CutoffSatisfied {
                release: file_stem_lossy(source),
                candidate,
                existing,
                cutoff,
            },
        }
    }
}

/// Whether a track, movie or episode file row records `path`.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn recorded_anywhere(storage: &Storage, path: &str) -> Result<bool, ImportError> {
    Ok(storage.track_files().by_path(path).await?.is_some()
        || storage.movie_files().by_path(path).await?.is_some()
        || storage.episode_files().by_path(path).await?.is_some())
}

pub async fn file_size(path: &Path) -> Result<u64, ImportError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        std::fs::metadata(&target)
            .map(|meta| meta.len())
            .map_err(|err| ImportError::File(FileOpError::from_io(&target, err)))
    })
    .await
}

pub fn too_long(path: &Path) -> ImportError {
    ImportError::File(FileOpError::Io {
        path: path.display().to_string(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "destination path exceeds filesystem limit",
        ),
    })
}

pub fn file_stem_lossy(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn extension_lossy(path: &Path) -> String {
    path.extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// `None` proceeds: no existing file, or a better copy the profile admits over
// the best existing tier, the one its preferred order ranks first (a tier it
// does not rank comes last, so the gate, the reported tier and the replaced
// file agree however the order diverges from the ladder).
pub fn upgrade_decision<I>(
    candidate: QualityTier,
    existing: I,
    profile: &QualityProfile,
) -> Option<RejectImport>
where
    I: IntoIterator<Item = QualityTier>,
{
    let best = profile.best_held(existing)?;
    match profile.better_copy(best) {
        Ok(better) if better.admits(candidate) => None,
        // Held files the profile cannot place are never replaced, so a copy it
        // ranks still lands beside them.
        Err(HeldStays::Unranked)
            if profile
                .ranked_above(best)
                .is_some_and(|beside| beside.admits(candidate)) =>
        {
            None
        }
        Ok(_)
        | Err(HeldStays::UpgradesOff | HeldStays::Unranked | HeldStays::NothingRanksAbove) => {
            Some(RejectImport::NotAnUpgrade {
                candidate,
                existing: best,
            })
        }
        Err(HeldStays::CutoffMet { cutoff }) => Some(RejectImport::CutoffSatisfied {
            candidate,
            existing: best,
            cutoff,
        }),
    }
}

pub fn preference_rank(tier: QualityTier, profile: &QualityProfile) -> usize {
    profile
        .preference_rank(tier)
        .unwrap_or(profile.preferred_order.len())
}

// The row of a landing `land_over` recorded and a stop kept from taking the name
// `destination`: the pick's own, of `source`'s size, over a file of another size
// that was there before it. A file written since is one another tool changed.
pub async fn unfinished<Row>(
    pick: Option<&Pick>,
    held: &[Held<Row>],
    source: &Path,
    destination: &Path,
) -> Result<Option<Row>, ImportError>
where
    Row: VideoRow,
{
    let recorded = pick.and_then(|pick| {
        held.iter()
            .map(|held| &held.row)
            .find(|row| pick.landed(*row) && Path::new(row.path()) == destination)
    });
    Ok(match recorded {
        Some(row) if fs::exists(destination).await? => {
            let (source, on_disk) = (file_size(source).await?, file_size(destination).await?);
            let was_there = written_at(destination).await? <= SystemTime::from(row.recorded_at());
            (was_there && row.size_bytes() == source && row.size_bytes() != on_disk)
                .then(|| row.clone())
        }
        Some(_) | None => None,
    })
}

// What stands at the name a movie or TV landing takes.
pub enum AtDestination<Row, Outcome> {
    Free,
    // A row an earlier pass recorded for the source and never renamed it onto.
    Unfinished(Row),
    // A file the pick replaces, whose name the source takes.
    ReplacedFile,
    Collided(Collided<Outcome>),
}

pub enum Collided<Outcome> {
    Settled(Outcome),
    // An unrecorded file of the source's bytes holds the destination: the one
    // an earlier pass placed and never recorded.
    TakeOver,
}

// Only a pick takes the name of a file it replaces: to a copy cider chose, a
// taken name is a conflict. `collision` is awaited for every other taken name.
pub async fn at_destination<Row, Outcome, Colliding>(
    unfinished: Option<Row>,
    pick: Option<&Pick>,
    supersession: &Supersession<Row>,
    source: &Path,
    destination: &Path,
    collision: Colliding,
) -> Result<AtDestination<Row, Outcome>, ImportError>
where
    Row: VideoRow,
    Colliding: Future<Output = Result<Collided<Outcome>, ImportError>>,
{
    if let Some(recorded) = unfinished {
        Ok(AtDestination::Unfinished(recorded))
    } else if !fs::exists(destination).await? {
        Ok(AtDestination::Free)
    } else if pick.is_some()
        && supersession.replaces(destination)
        && matches!(
            DestinationRecord::Ours.judge(source, destination).await?,
            CollisionVerdict::Conflict
        )
    {
        Ok(AtDestination::ReplacedFile)
    } else {
        collision.await.map(AtDestination::Collided)
    }
}

// Rename `source` onto `destination`: its record, `recorded`, is already
// written and the rename is all that is left.
pub async fn finish<Row>(
    storage: &Storage,
    media: MediaType,
    source: &Path,
    destination: &Path,
    recorded: Row,
) -> Result<Row, ImportError> {
    land_over(storage, media, source, destination, |_size_bytes| {
        std::future::ready(Ok(recorded))
    })
    .await
}

async fn written_at(path: &Path) -> Result<SystemTime, ImportError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        std::fs::metadata(&target)
            .and_then(|meta| meta.modified())
            .map_err(|err| ImportError::File(FileOpError::from_io(&target, err)))
    })
    .await
}

// Land `source` at `destination`, a name one of the files it replaces holds:
// staged beside it, recorded at the staged copy's size, then renamed over it. A
// failed record leaves the held file and no staged copy; a failed rename leaves
// the held file under the new row, which the download's next pass finishes.
pub async fn land_over<R, F, Recording>(
    storage: &Storage,
    media: MediaType,
    source: &Path,
    destination: &Path,
    record: F,
) -> Result<R, ImportError>
where
    F: FnOnce(u64) -> Recording,
    Recording: Future<Output = Result<R, ImportError>>,
{
    let roots = storage.root_folders().paths_for(media).await?;
    let onto = Move::new(source.to_path_buf(), destination.to_path_buf());
    let onto = match fs::identity(destination).await? {
        Some(held) => onto.replacing(held),
        None => onto,
    };
    let pending = fs::stage_moves(roots, vec![onto]).await?;
    let size_bytes = match pending.first() {
        Some(staged) => staged.size_bytes(),
        None => file_size(destination).await?,
    };
    match record(size_bytes).await {
        Ok(recorded) => {
            fs::commit_replacements(pending).await?;
            Ok(recorded)
        }
        Err(err) => {
            if let Err(kept) = fs::discard_replacements(pending).await {
                tracing::warn!(path = %destination.display(), error = %kept, "a staged copy stays for the orphan sweep");
            }
            Err(err)
        }
    }
}

// A held file the landing at `destination` replaces, once the landing's
// transaction removed its row: deleted inside the roots of `media`
// only while the landed file stands apart from it and no other row records it.
// Best-effort: the new file landed and its row is durable, so a failure is only
// logged.
pub async fn delete_superseded(
    storage: &Storage,
    media: MediaType,
    previous_path: &str,
    destination: &Path,
) {
    let roots = match recorded_anywhere(storage, previous_path).await {
        Ok(false) => storage
            .root_folders()
            .paths_for(media)
            .await
            .map_err(ImportError::from),
        Ok(true) => {
            tracing::info!(path = %previous_path, "a replaced file stays: another row records it");
            return;
        }
        Err(err) => Err(err),
    };
    match roots {
        Ok(roots) => {
            video::retire_replaced(media, roots, Path::new(previous_path), destination).await;
        }
        Err(err) => {
            tracing::warn!(path = %previous_path, error = %err, "a replaced file stays: whether it may go could not be read");
        }
    }
}

// The download `client` lists under the handle id `external_id`.
pub async fn locate_item(
    client: &dyn DownloadClient,
    external_id: &str,
) -> Result<QueueItem, ImportError> {
    listed(client.queue().await?, external_id)
}

// The download `queue` lists under the handle id `external_id`.
pub fn listed(queue: Vec<QueueItem>, external_id: &str) -> Result<QueueItem, ImportError> {
    queue
        .into_iter()
        .find(|item| item.handle.external_id == external_id)
        .ok_or_else(|| ImportError::DownloadItemNotFound {
            external_id: external_id.to_owned(),
        })
}

// Every importable video file under `save_path` (a file or a directory), in
// sorted order; `claimed_title` is the grabbed movie's title, whose own words
// the companion filter exempts.
pub async fn locate_video_files(
    save_path: &Path,
    claimed_title: Option<&str>,
) -> Result<Vec<PathBuf>, ImportError> {
    let root = save_path.to_path_buf();
    let claimed = claimed_title.map(str::to_owned);
    fs::blocking(save_path, move || {
        fs::importable_leaves_blocking(&root, |path| {
            is_video_file_blocking(path, claimed.as_deref())
        })
        .map_err(ImportError::File)
    })
    .await
}

// A regular file only (`lstat`, so a torrent's symlink to `/etc/passwd` is
// refused before it can be copied out of the download) with a known video
// extension, whose name does not advertise companion content for
// `claimed_title`.
pub fn is_video_file_blocking(path: &Path, claimed_title: Option<&str>) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if is_companion_file_name(name, claimed_title) {
        return false;
    }
    let is_regular_file =
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file());
    if !is_regular_file {
        return false;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(cider_core::is_video_extension)
}

// Whether a video file's name advertises companion content rather than the
// feature: a sample (any name holding `sample`), or a trailer, making-of or
// other promo marker the search-side scoring cliff also reads, so promo content
// refused upstream cannot be imported as the feature. `claimed_title`, the
// grabbed title when known, owns its own words, so *The Interview* imports. With
// `None` the marker rule judges only past the name's own title run (its year or
// first quality tag, never `SxxEyy`), so an episode titled *The Trailer Park*
// stays; a name with neither boundary passes, and the per-file mapping is the
// net.
pub fn is_companion_file_name(name: &str, claimed_title: Option<&str>) -> bool {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    // The sample rule is a substring, so it also fires on a feature whose own
    // title contains the word. Disarm it only for the file that IS that target:
    // the claimed title must own `sample`, this name must open with it, and no
    // FURTHER `sample` may follow. A bare `Sample.mkv` and a
    // `Sample.This.2012-sample.mkv` clip both still fall beside the feature in
    // the same download, where disarming per-download would have imported them.
    let owns_sample = claimed_title.is_some_and(|title| {
        let claimed = cider_core::title_tokens(title);
        let words = cider_core::title_tokens(stem);
        claimed.iter().any(|word| word == SAMPLE_MARKER)
            && words.starts_with(&claimed)
            && !words[claimed.len()..]
                .iter()
                .any(|word| word == SAMPLE_MARKER)
    });
    (!owns_sample && name.to_ascii_lowercase().contains(SAMPLE_MARKER))
        || claimed_title.map_or_else(
            || {
                cider_core::is_promo_content_past_title(
                    stem,
                    &cider_parser::title_of(stem, &cider_parser::parse(stem)),
                )
            },
            |title| {
                cider_core::is_promo_content_for_target(
                    stem,
                    &cider_core::TargetTitles::new([title]),
                )
            },
        )
}

async fn files_have_same_bytes(a: &Path, b: &Path) -> Result<bool, ImportError> {
    let (left, right) = (a.to_path_buf(), b.to_path_buf());
    fs::blocking(a, move || {
        fs::same_bytes_blocking(&left, &right).map_err(ImportError::File)
    })
    .await
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier};
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewEpisodeFile, NewRootFolder};
    use jiff::Timestamp;
    use proptest::prelude::{ProptestConfig, any, prop_assert_eq, proptest};
    use proptest::sample::select;
    use tempfile::TempDir;

    use super::{
        CollisionVerdict, DestinationRecord, RejectImport, delete_superseded,
        is_companion_file_name, locate_video_files, upgrade_decision,
    };

    const GATE_CASES: u32 = 4_096;

    #[tokio::test]
    async fn a_destination_the_target_records_already_landed_only_with_the_sources_inode_or_bytes()
    {
        let files = files();

        let verdicts = judged(
            DestinationRecord::Ours,
            &files.source,
            [&files.hardlink, &files.copy, &files.other],
        )
        .await;

        assert_eq!(
            vec![
                CollisionVerdict::AlreadyLanded,
                CollisionVerdict::AlreadyLanded,
                CollisionVerdict::Conflict,
            ],
            verdicts,
            "the source's hardlink and a copy of its bytes already landed; other bytes conflict",
        );
    }

    #[tokio::test]
    async fn an_unrecorded_destination_is_adopted_only_with_the_sources_bytes() {
        let files = files();

        let verdicts = judged(
            DestinationRecord::Unrecorded,
            &files.source,
            [&files.hardlink, &files.copy, &files.other],
        )
        .await;

        assert_eq!(
            vec![
                CollisionVerdict::AdoptInPlace,
                CollisionVerdict::AdoptInPlace,
                CollisionVerdict::Conflict,
            ],
            verdicts,
            "an unrecorded copy of the source's bytes is adopted in place; other bytes conflict",
        );
    }

    #[tokio::test]
    async fn a_destination_another_target_records_always_conflicts() {
        let files = files();

        let verdicts = judged(
            DestinationRecord::Others,
            &files.source,
            [&files.hardlink, &files.copy, &files.other],
        )
        .await;

        assert_eq!(
            vec![CollisionVerdict::Conflict; 3],
            verdicts,
            "a row recording another target is never this file landed, whatever its bytes",
        );
    }

    #[test]
    fn a_fresh_import_always_proceeds() {
        assert!(
            upgrade_decision(QualityTier::WebDl720p, [], &profile(true)).is_none(),
            "with no existing file the gate always proceeds",
        );
    }

    #[test]
    fn only_a_strictly_more_preferred_classified_tier_upgrades() {
        let decide =
            |candidate, existing| upgrade_decision(candidate, [existing], &profile(true)).is_none();
        assert_eq!(
            [true, false, false, false],
            [
                decide(QualityTier::BluRay1080p, QualityTier::WebDl720p),
                decide(QualityTier::WebDl1080p, QualityTier::WebDl1080p),
                decide(QualityTier::WebDl720p, QualityTier::BluRay1080p),
                decide(QualityTier::Unknown, QualityTier::WebDl720p),
            ],
            "a more-preferred tier upgrades; an equal, worse or unclassified one does not",
        );
    }

    #[test]
    fn a_profile_forbidding_upgrades_rejects_as_not_an_upgrade_whatever_the_cutoff() {
        let mut forbids = profile_with_cutoff(QualityTier::WebDl720p);
        forbids.upgrade_allowed = false;
        assert!(
            matches!(
                upgrade_decision(
                    QualityTier::WebDl1080p,
                    [QualityTier::BluRay1080p],
                    &forbids
                ),
                Some(RejectImport::NotAnUpgrade { .. }),
            ),
            "upgrades forbidden reject before the cutoff gate",
        );
    }

    #[test]
    fn an_upgrade_stops_once_an_existing_file_meets_the_cutoff() {
        let cutoff = profile_with_cutoff(QualityTier::WebDl1080p);
        let above = profile_with_cutoff(QualityTier::WebDl720p);
        assert_eq!(
            (true, true, true),
            (
                upgrade_decision(QualityTier::WebDl1080p, [QualityTier::WebDl720p], &cutoff)
                    .is_none(),
                matches!(
                    upgrade_decision(QualityTier::BluRay1080p, [QualityTier::WebDl1080p], &cutoff),
                    Some(RejectImport::CutoffSatisfied { .. }),
                ),
                matches!(
                    upgrade_decision(QualityTier::BluRay1080p, [QualityTier::WebDl1080p], &above),
                    Some(RejectImport::CutoffSatisfied { .. }),
                ),
            ),
            "below the cutoff an upgrade proceeds; at or above it a better candidate stops",
        );
    }

    #[test]
    fn an_unranked_cutoff_is_met_only_by_an_unranked_existing_tier() {
        let unranked = profile_with_cutoff(QualityTier::Sdtv);
        assert_eq!(
            (true, true),
            (
                upgrade_decision(QualityTier::WebDl1080p, [QualityTier::WebDl720p], &unranked)
                    .is_none(),
                matches!(
                    upgrade_decision(
                        QualityTier::WebDl1080p,
                        [QualityTier::BluRay2160p],
                        &unranked
                    ),
                    Some(RejectImport::CutoffSatisfied { .. }),
                ),
            ),
            "a ranked existing tier never meets an unranked cutoff; an unranked one does",
        );
    }

    #[test]
    fn the_gate_compares_with_the_tier_the_profile_ranks_first() {
        let mut inverted = profile(true);
        inverted.preferred_order = vec![
            QualityTier::WebDl720p,
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
        ];
        assert!(
            upgrade_decision(
                QualityTier::WebDl1080p,
                [QualityTier::WebDl720p, QualityTier::BluRay1080p],
                &inverted,
            )
            .is_some(),
            "against an order that inverts the ladder, a candidate worse than the \
             most-preferred existing tier is not an upgrade",
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(GATE_CASES))]

        #[test]
        fn the_upgrade_gate_accepts_exactly_what_the_better_copy_rule_admits(
            order in proptest::collection::vec(select(every_tier()), 0..8),
            unlisted in proptest::collection::btree_set(select(every_tier()), 0..4),
            cutoff in select(every_tier()),
            upgrade_allowed in any::<bool>(),
            held in proptest::collection::vec(select(every_tier()), 0..4),
            candidate in select(every_tier()),
        ) {
            let profile = QualityProfile {
                name: "generated".to_owned(),
                media_type: MediaType::Movies,
                allowed: order.iter().copied().chain(unlisted).collect(),
                preferred_order: order,
                upgrade_allowed,
                cutoff,
                language: ProfileLanguage::Any,
            };
            prop_assert_eq!(
                reference_decision(candidate, held.clone(), &profile).as_ref().map(verdict),
                upgrade_decision(candidate, held, &profile).as_ref().map(verdict),
                "the gate refuses or accepts as the formula it replaced did",
            );
        }
    }

    #[tokio::test]
    async fn delete_superseded_removes_only_a_file_no_row_records_inside_the_roots() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = TempDir::new().expect("library");
        let elsewhere = TempDir::new().expect("outside every root");
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: library.path().display().to_string(),
                media_type: MediaType::Movies,
                created_at: Timestamp::from_second(1).expect("timestamp"),
            })
            .await
            .expect("root");
        let folder = library.path().join("Movie (2023)");
        std::fs::create_dir_all(&folder).expect("movie folder");
        let destination = folder.join("Movie (2023) BluRay-1080p.mkv");
        let previous = folder.join("Movie (2023) WEBDL-720p.mkv");
        let recorded = folder.join("Movie (2023) WEBDL-480p.mkv");
        let outside = elsewhere.path().join("Movie (2023) WEBDL-720p.mkv");
        let missing = folder.join("already-gone.mkv");
        for (path, bytes) in [
            (&destination, &b"the upgraded file"[..]),
            (&previous, b"old lower-quality file"),
            (&recorded, b"a file another row records"),
            (&outside, b"a file outside every root"),
        ] {
            std::fs::write(path, bytes).expect("write");
        }
        storage
            .episode_files()
            .create(&NewEpisodeFile {
                path: recorded.display().to_string(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: Timestamp::from_second(1).expect("timestamp"),
                grab_id: None,
            })
            .await
            .expect("another row");

        for gone in [&previous, &recorded, &outside, &destination, &missing] {
            delete_superseded(
                &storage,
                MediaType::Movies,
                &gone.to_string_lossy(),
                &destination,
            )
            .await;
        }

        assert_eq!(
            (false, true, true, true, false),
            (
                previous.exists(),
                recorded.exists(),
                outside.exists(),
                destination.exists(),
                missing.exists(),
            ),
            "a replaced file inside the roots is removed; one another row records, one \
             outside every root, the destination's own path and a missing path change nothing",
        );
    }

    #[tokio::test]
    async fn a_single_file_content_path_is_located_only_when_it_is_a_video() {
        let dir = TempDir::new().expect("tempdir");
        let media = dir.path().join("MyMovie.2008.1080p.WEB-DL.mkv");
        let nfo = dir.path().join("MyMovie.nfo");
        std::fs::write(&media, b"bytes").expect("write media");
        std::fs::write(&nfo, b"nfo").expect("write nfo");

        let found = (
            locate_video_files(&media, None).await.expect("scan file"),
            locate_video_files(&nfo, None).await.expect("scan nfo"),
        );

        assert_eq!(
            (vec![media], Vec::<PathBuf>::new()),
            found,
            "a video content path returns itself; any other file returns nothing",
        );
    }

    #[tokio::test]
    async fn a_directory_content_path_yields_its_videos_sorted_without_samples() {
        let dir = TempDir::new().expect("tempdir");
        let pack = dir.path().join("Pack");
        std::fs::create_dir_all(&pack).expect("mkdir pack");
        for name in ["b.s01e02.mkv", "a.s01e01.mkv", "notes.nfo", "sample.mkv"] {
            std::fs::write(pack.join(name), name).expect("write");
        }

        let found = locate_video_files(&pack, None).await.expect("scan dir");

        assert_eq!(
            vec![pack.join("a.s01e01.mkv"), pack.join("b.s01e02.mkv")],
            found,
            "the two feature files are returned sorted; sample and nfo excluded",
        );
    }

    #[tokio::test]
    async fn a_directory_content_path_yields_the_videos_of_every_subfolder_and_no_symlink() {
        let dir = TempDir::new().expect("tempdir");
        let pack = dir.path().join("Pack");
        let deeper = pack.join("Season 1").join("Deeper");
        let outside = dir.path().join("Outside");
        for folder in [&deeper, &outside] {
            std::fs::create_dir_all(folder).expect("mkdir");
        }
        for file in [
            pack.join("b.s01e02.mkv"),
            pack.join("Season 1").join("a.s01e01.mkv"),
            deeper.join("c.s01e03.mkv"),
            outside.join("d.s01e04.mkv"),
        ] {
            std::fs::write(&file, b"bytes").expect("write");
        }
        std::os::unix::fs::symlink(&outside, pack.join("Linked")).expect("link folder");
        let linked_file = pack.join("e.s01e05.mkv");
        std::os::unix::fs::symlink(outside.join("d.s01e04.mkv"), &linked_file).expect("link file");

        let found = (
            locate_video_files(&pack, None).await.expect("scan dir"),
            locate_video_files(&linked_file, None)
                .await
                .expect("scan linked file"),
        );

        assert_eq!(
            (
                vec![
                    deeper.join("c.s01e03.mkv"),
                    pack.join("Season 1").join("a.s01e01.mkv"),
                    pack.join("b.s01e02.mkv"),
                ],
                Vec::<PathBuf>::new(),
            ),
            found,
            "every nested video, sorted; a symlinked folder is not entered and a symlinked \
             file is never listed, as a content path or inside one",
        );
    }

    #[tokio::test]
    async fn a_video_content_path_that_is_gone_is_the_source_missing() {
        let dir = TempDir::new().expect("tempdir");

        let err = locate_video_files(&dir.path().join("Gone"), None)
            .await
            .expect_err("a gone content path cannot be scanned");

        assert!(
            err.is_source_missing(),
            "a gone content path reads as the download gone: {err:?}"
        );
    }

    #[test]
    fn companion_file_names_are_not_importable() {
        for name in [
            "sample.mkv",
            "The.Odyssey.2026-sample.mkv",
            "The.Odyssey.The.Making.Of.An.Epic.2026.1080p.WEBRip.mkv",
            "Some.Movie.2026.Behind.The.Scenes.mkv",
            "Some.Movie.2026.Deleted.Scenes.mkv",
            "Show.S01E03.1080p.WEB.Bloopers.mkv",
        ] {
            assert!(
                is_companion_file_name(name, None),
                "expected {name} rejected"
            );
        }
    }

    #[test]
    fn a_feature_file_name_stays_importable() {
        for name in [
            "The.Odyssey.2026.1080p.WEBRip.x264-LAMA.mkv",
            "Trailer.Park.Boys.The.Movie.2006.1080p.BluRay.mkv",
            "Interview.With.The.Vampire.1994.1080p.BluRay.mkv",
            // The episode title is inside the name's own title run, so the
            // marker rule must not reach it — dropping this leaf leaves a
            // download that imports nothing, which the TV loop then retires by
            // blocklisting a good release.
            "Show.S01E03.The.Trailer.Park.1080p.WEB.mkv",
            // Accepted, deliberate residual: no year and no quality tag
            // means no title-run boundary, so the marker rule is a no-op here.
            // The per-file episode mapping is the net — this imports nothing and
            // is reported, rather than being deleted from the walk on one word.
            "Show.S01E03.Bloopers.mkv",
            "The.Interview.2014.1080p.BluRay.x264-SPARKS.mkv",
        ] {
            assert!(!is_companion_file_name(name, None), "expected {name} kept");
        }
    }

    #[test]
    fn a_claimed_title_scopes_the_companion_rule_both_ways() {
        // A marker inside the title run is only a marker once the claimed target
        // proves it is not part of the target's own name.
        assert!(
            is_companion_file_name("Moana.2.Official.Trailer.2026.mkv", Some("Moana 2")),
            "a trailer of the claimed title is a companion",
        );
        assert!(
            !is_companion_file_name("The.Interview.2014.1080p.BluRay.mkv", Some("The Interview")),
            "the claimed title owns its own marker word",
        );
        // The sample substring is disarmed the same way, so a feature whose own
        // title is `Sample This` is not filtered out of its own download.
        assert!(
            !is_companion_file_name("Sample.This.2012.1080p.WEB-DL.mkv", Some("Sample This")),
            "the claimed title owns the sample word",
        );
        assert!(
            is_companion_file_name("Sample.This.2012-sample.mkv", Some("Something Else")),
            "another claimed title disarms nothing",
        );
        // The disarm is per FILE, not per download: a bare sample clip beside the
        // feature in the same torrent still falls, because its own name does not
        // open with the claimed title.
        assert!(
            is_companion_file_name("sample.mkv", Some("Sample This")),
            "a bare sample clip beside the feature still falls",
        );
        assert!(
            is_companion_file_name("Sample.This.2012-sample.mkv", Some("Sample This")),
            "a further sample after the claimed title still falls",
        );
    }

    struct Files {
        _dir: TempDir,
        source: PathBuf,
        hardlink: PathBuf,
        copy: PathBuf,
        other: PathBuf,
    }

    fn files() -> Files {
        let dir = TempDir::new().expect("a temp dir is created");
        let source = dir.path().join("source.flac");
        let hardlink = dir.path().join("hardlink.flac");
        let copy = dir.path().join("copy.flac");
        let other = dir.path().join("other.flac");
        std::fs::write(&source, b"the same bytes").expect("the source is written");
        std::fs::hard_link(&source, &hardlink).expect("the hardlink is made");
        std::fs::write(&copy, b"the same bytes").expect("the copy is written");
        std::fs::write(&other, b"other bytes").expect("the other file is written");
        Files {
            _dir: dir,
            source,
            hardlink,
            copy,
            other,
        }
    }

    async fn judged(
        record: DestinationRecord,
        source: &Path,
        destinations: [&Path; 3],
    ) -> Vec<CollisionVerdict> {
        let mut verdicts = Vec::new();
        for destination in destinations {
            verdicts.push(
                record
                    .judge(source, destination)
                    .await
                    .expect("the collision is judged"),
            );
        }
        verdicts
    }

    fn profile(upgrade_allowed: bool) -> QualityProfile {
        QualityProfile {
            name: "HD".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([
                QualityTier::WebDl1080p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl720p,
            ]),
            preferred_order: vec![
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
            ],
            upgrade_allowed,
            cutoff: QualityTier::BluRay1080p,
            language: ProfileLanguage::Any,
        }
    }

    fn profile_with_cutoff(cutoff: QualityTier) -> QualityProfile {
        QualityProfile {
            cutoff,
            ..profile(true)
        }
    }

    fn every_tier() -> Vec<QualityTier> {
        QualityTier::video_ladder()
            .iter()
            .chain(QualityTier::audio_ladder())
            .copied()
            .collect()
    }

    // The reference formula the generated cases are held to.
    fn reference_decision<I>(
        candidate: QualityTier,
        existing: I,
        profile: &QualityProfile,
    ) -> Option<RejectImport>
    where
        I: IntoIterator<Item = QualityTier>,
    {
        let rank = |tier| {
            profile
                .preference_rank(tier)
                .unwrap_or(profile.preferred_order.len())
        };
        let best = existing.into_iter().min_by_key(|tier| rank(*tier))?;
        if !profile.upgrade_allowed {
            return Some(RejectImport::NotAnUpgrade {
                candidate,
                existing: best,
            });
        }
        if profile.cutoff_met(best) {
            return Some(RejectImport::CutoffSatisfied {
                candidate,
                existing: best,
                cutoff: profile.cutoff,
            });
        }
        if candidate.is_classified() && rank(candidate) < rank(best) {
            None
        } else {
            Some(RejectImport::NotAnUpgrade {
                candidate,
                existing: best,
            })
        }
    }

    fn verdict(refusal: &RejectImport) -> (&'static str, QualityTier, QualityTier, QualityTier) {
        match *refusal {
            RejectImport::NotAnUpgrade {
                candidate,
                existing,
            } => ("not an upgrade", candidate, existing, existing),
            RejectImport::CutoffSatisfied {
                candidate,
                existing,
                cutoff,
            } => ("cutoff satisfied", candidate, existing, cutoff),
        }
    }
}
