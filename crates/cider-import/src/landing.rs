use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cider_core::{HeldStays, MediaType, QualityProfile, QualityTier};
use cider_download::{DownloadClient, QueueItem};
use cider_storage::Storage;

use crate::error::ImportError;
use crate::fs::moves::Move;
use crate::fs::{self, FileOpError};
use crate::held::VideoRow;
use crate::length::Ruler;
use crate::settle::video;
use crate::weigh::{Held, Pick, Supersession};

// Matched case-insensitively against the file name, so a sample clip is never
// imported as the feature.
const SAMPLE_MARKER: &str = "sample";

// The file of a download that lands and the library name it takes.
#[derive(Debug, Clone, Copy)]
pub struct Paths<'landing> {
    pub source: &'landing Path,
    pub destination: &'landing Path,
}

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

pub fn display(path: &Path) -> String {
    path.display().to_string()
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

// The row of a landing a stop kept from its rename: the pick's own, of
// `source`'s size, over a file of another size that was there before it. A file
// written since is one another tool changed.
pub async fn unfinished<Row>(
    pick: Option<&Pick>,
    held: &[Held<Row>],
    paths: Paths<'_>,
) -> Result<Option<Row>, ImportError>
where
    Row: VideoRow,
{
    let recorded = pick.and_then(|pick| {
        held.iter()
            .map(|held| &held.row)
            .find(|row| pick.landed(*row) && Path::new(row.path()) == paths.destination)
    });
    Ok(match recorded {
        Some(row) if fs::exists(paths.destination).await? => {
            let source = file_size(paths.source).await?;
            let on_disk = file_size(paths.destination).await?;
            let was_there =
                written_at(paths.destination).await? <= SystemTime::from(row.recorded_at());
            (was_there && row.size_bytes() == source && row.size_bytes() != on_disk)
                .then(|| row.clone())
        }
        Some(_) | None => None,
    })
}

// Only a pick takes the name of a file it replaces: to a copy cider chose, a
// taken name is a conflict. `collision` is awaited for every other taken name.
// Every answer that lets the file land has passed `ruler`.
pub async fn at_destination<Row, Outcome, Colliding>(
    unfinished: Option<Row>,
    pick: Option<&Pick>,
    supersession: &Supersession<Row>,
    paths: Paths<'_>,
    ruler: Ruler<'_>,
    collision: Colliding,
) -> Result<AtDestination<Row, Outcome>, ImportError>
where
    Row: VideoRow,
    Colliding: Future<Output = Result<Collided<Outcome>, ImportError>>,
{
    let found = if let Some(recorded) = unfinished {
        AtDestination::Unfinished(recorded)
    } else if !fs::exists(paths.destination).await? {
        AtDestination::Free
    } else if pick.is_some()
        && supersession.replaces(paths.destination)
        && matches!(
            DestinationRecord::Ours
                .judge(paths.source, paths.destination)
                .await?,
            CollisionVerdict::Conflict
        )
    {
        AtDestination::ReplacedFile
    } else {
        AtDestination::Collided(collision.await?)
    };
    if !matches!(found, AtDestination::Collided(Collided::Settled(_))) {
        ruler
            .admit(paths.source, supersession, pick.is_some())
            .await?;
    }
    Ok(found)
}

// The old file lay under the new row meanwhile, so cider may have made
// subtitles of it that say they are the new one's.
pub async fn finish<Row>(
    storage: &Storage,
    media: MediaType,
    paths: Paths<'_>,
    recorded: Row,
) -> Result<Row, ImportError>
where
    Row: VideoRow,
{
    land_over(storage, media, paths, |_size_bytes| async move {
        drop_replaced_subtitles::<Row>(storage, media, &[], paths).await;
        Ok(recorded)
    })
    .await
}

// Put the source under its free name. What cider made of an earlier video of that
// name goes first: a stop right after the placing, and a scan before the
// download's next pass, would record the new file beside it for good.
pub async fn place(
    storage: &Storage,
    media: MediaType,
    paths: Paths<'_>,
) -> Result<(), FileOpError> {
    let earlier = vec![paths.destination.to_path_buf()];
    drop_subtitles_of(storage, media, earlier, paths.destination).await;
    fs::staging::stage_and_commit(paths.source, paths.destination).await
}

// The subtitles cider made of the files a landing replaces and of whatever
// lay at its destination before, taken away while the row still tells of the
// old file: a stop then leaves a film without subtitles, never one with
// another's. A file recorded where it lies replaces nothing and keeps its own.
pub async fn drop_replaced_subtitles<Row>(
    storage: &Storage,
    media: MediaType,
    superseded: &[Row],
    paths: Paths<'_>,
) where
    Row: VideoRow,
{
    let videos: Vec<PathBuf> = superseded
        .iter()
        .map(|row| PathBuf::from(row.path()))
        .chain((paths.source != paths.destination).then(|| paths.destination.to_path_buf()))
        .collect();
    if !videos.is_empty() {
        drop_subtitles_of(storage, media, videos, paths.destination).await;
    }
}

// Best-effort: a subtitle that stays never stops an import.
async fn drop_subtitles_of(
    storage: &Storage,
    media: MediaType,
    videos: Vec<PathBuf>,
    destination: &Path,
) {
    let dropped = match storage.root_folders().paths_for(media).await {
        Ok(roots) => fs::own_subtitles::drop_own_subtitles(roots, videos)
            .await
            .map_err(ImportError::from),
        Err(err) => Err(err.into()),
    };
    if let Err(err) = dropped {
        tracing::warn!(destination = %destination.display(), error = %err, "a subtitle cider made of a replaced video stays");
    }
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

// Land the source at its destination, a name one of the files it replaces holds:
// staged beside it, recorded at the staged copy's size, then renamed over it. A
// failed record leaves the held file and no staged copy; a failed rename leaves
// the held file under the new row, which the download's next pass finishes.
pub async fn land_over<R, F, Recording>(
    storage: &Storage,
    media: MediaType,
    Paths {
        source,
        destination,
    }: Paths<'_>,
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
    let pending = fs::moves::stage_moves(roots, vec![onto]).await?;
    let size_bytes = match pending.first() {
        Some(staged) => staged.size_bytes(),
        None => file_size(destination).await?,
    };
    match record(size_bytes).await {
        Ok(recorded) => {
            fs::moves::commit_replacements(pending).await?;
            Ok(recorded)
        }
        Err(err) => {
            if let Err(kept) = fs::moves::discard_replacements(pending).await {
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
        fs::compare::same_bytes_blocking(&left, &right).map_err(ImportError::File)
    })
    .await
}

#[cfg(test)]
mod test;
