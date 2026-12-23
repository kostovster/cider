//! Reconciling an album's recorded files with its folders on disk: rows whose
//! file is gone pruned, the files no row records settled onto its tracks.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use cider_core::{Album, Artist, MediaType, TrackFile};
use cider_storage::Storage;
use jiff::Timestamp;

use super::duplicates::{self, FileClaim, HeldFiles, TaggedSource, Verdict};
use super::matching::{self, AlbumIdentity, CandidateTrack, FileSite, SlotMatch};
use super::outcome::MusicImportOutcome;
use super::parse::{self, MusicTags};
use super::settling::{self, Settled, SettledClaim};
use super::{folder, import};
use crate::error::ImportError;
use crate::fs::{self, Presence};
use crate::reference;

/// Outcome counts of an album rescan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AlbumRescanSummary {
    /// Track-file rows pruned because their on-disk file was gone.
    pub pruned: u32,
    /// Track-file rows added for matched files, where they lie or moved into
    /// the album's folder, a better copy replacing a file included.
    pub added: u32,
    /// On-disk audio files ignored: they matched no track in this album, their
    /// track holds a kept file with other content or another file claims it as
    /// strongly with other content, or their path is not UTF-8.
    pub ignored: u32,
    /// Files deleted from disk: copies of a file a track keeps, and recorded
    /// files a better copy replaced.
    pub removed: u32,
}

impl AlbumRescanSummary {
    fn count(&mut self, album_id: i64, outcome: &MusicImportOutcome) {
        let ignored = match outcome {
            MusicImportOutcome::RemovedAsCopy { source, kept, .. } => {
                tracing::info!(album_id, path = %source, kept = %kept, "rescan deleted a copy of a track's file");
                self.removed = self.removed.strict_add(1);
                None
            }
            MusicImportOutcome::Replaced {
                landed, replaced, ..
            } => {
                tracing::info!(album_id, path = %landed.path, replaced = %replaced, "rescan replaced a track's file with a better copy");
                self.added = self.added.strict_add(1);
                self.removed = self.removed.strict_add(1);
                None
            }
            MusicImportOutcome::ContestedSlot {
                source, held: true, ..
            } => Some((source, "its track already holds a file")),
            MusicImportOutcome::ContestedSlot { source, .. } => {
                Some((source, "another file claims its track"))
            }
            MusicImportOutcome::NoTrackMatch { source }
            | MusicImportOutcome::SkippedNonUtf8Path { path: source } => {
                Some((source, "it matched no track of the album"))
            }
            MusicImportOutcome::LengthRefused { source, .. } => Some((
                source,
                "its length is more than 10 s from every length MusicBrainz lists for its track",
            )),
            MusicImportOutcome::Imported { landed, .. } => {
                tracing::info!(album_id, track_id = landed.track_id, path = %landed.path, "rescan added track file");
                self.added = self.added.strict_add(1);
                None
            }
            MusicImportOutcome::SkippedIdentical { .. }
            | MusicImportOutcome::Conflict { .. }
            | MusicImportOutcome::RecordedOnAnotherAlbum { .. }
            | MusicImportOutcome::TaggedForAnotherAlbum { .. } => None,
        };
        if let Some((path, reason)) = ignored {
            tracing::info!(album_id, path = %path, reason, "rescan ignored a file");
            self.ignored = self.ignored.strict_add(1);
        }
    }
}

/// Reconcile one album's `track_files` with its folders on disk, settling
/// duplicate copies as the library scan does; makes no MusicBrainz calls.
///
/// # Errors
/// [`ImportError::AlbumNotFound`] when the album or its artist is absent,
/// [`ImportError::InvalidReference`] when the artist's root folder is gone,
/// [`ImportError::AlbumFolderMissing`] when no folder is readable (nothing is
/// pruned), or [`ImportError`] on a persistence failure.
pub async fn rescan_album(
    storage: &Storage,
    album_id: i64,
    now: Timestamp,
) -> Result<AlbumRescanSummary, ImportError> {
    let album = reference::album(storage, album_id).await?;
    let artist = reference::album_artist(storage, &album).await?;
    // Backfill the derived Cover Art Archive URL
    // — a pure derivation from the stored `mb_id`, no
    // MusicBrainz call.
    if let (None, Some(mb_id)) = (&album.cover_art_url, album.mb_id.as_ref()) {
        let url = cider_core::release_group_cover_art_url(mb_id);
        storage
            .albums()
            .set_cover_art_url(album_id, Some(&url))
            .await?;
    }
    let root_path = reference::root_path(storage, artist.root_folder_id).await?;
    let canonical = folder::scheme_folder(storage, &album, &artist, &root_path).await?;
    let tracks = storage.tracks().by_album(album_id).await?;
    let mut recorded = Vec::new();
    for track in &tracks {
        recorded.extend(storage.track_files().by_track(track.id).await?);
    }

    // GUARD: read every album folder once, BEFORE any prune. When none is
    // readable (absent, or a non-directory at that path, which `read_dir` also
    // rejects) the rescan aborts — a mount blip must never look like "every file
    // vanished".
    let folders = album_folders(storage, album_id, &canonical, &recorded).await?;
    if folders.is_empty() {
        return Err(ImportError::AlbumFolderMissing {
            album_id,
            path: canonical.display().to_string(),
        });
    }

    let mut summary = AlbumRescanSummary::default();
    let mut held = BTreeSet::new();
    let mut owned = BTreeSet::new();

    // (a) PRUNE rows whose on-disk file is gone — but only while a folder the
    // rescan read is still present: the row's own folder, else the naming-scheme
    // folder; a row under neither is kept. Two guards close the TOCTOU window: a
    // file is pruned only when (1) it stats a DEFINITE `NotFound`
    // (`symlink_metadata`, not `exists`, so a transient EACCES / ESTALE / mount
    // flap leaves the row) AND (2) a fresh re-check confirms that folder is still
    // readable. If the folder itself vanished mid-loop — a mount drop makes every
    // path `NotFound` — ABORT the remaining prunes rather than wiping the album's
    // rows.
    for file in recorded {
        let own = parent_folder(&file.path).filter(|own| folders.contains(own));
        let guard = own.as_ref().or_else(|| folders.get(&canonical));
        if prune_recorded(storage, album_id, &file, guard, now).await? {
            summary.pruned += 1;
        } else {
            held.insert(file.track_id);
            owned.extend(own);
        }
    }

    // (b) SETTLE / ADD / (c) IGNORE each on-disk audio file that has no row yet.
    // Every such file is matched before any row lands, so the claims settle as a
    // set: a copy of a track's kept file goes, a better copy replaces it, a held
    // image of several tracks gives its track up, and no file takes a track
    // another row the prune kept or left in place already holds, or one another
    // file claims as strongly with other content.
    let held_files = HeldFiles::read(storage, &album, &tracks).await?;
    debug_assert!(
        held_files.track_ids() == held,
        "the held files are the ones the prune kept"
    );
    let candidates = CandidateTrack::prepare(tracks, &held);
    let mut unrecorded = UnrecordedFiles {
        storage,
        album: &album,
        artist: &artist,
        held: held_files,
        files: unrecorded_files(storage, &folders, &owned, &album, &artist, &candidates).await?,
    };
    for outcome in &unrecorded.settle(now, |_verdict| true).await? {
        summary.count(album_id, outcome);
    }
    Ok(summary)
}

pub struct UnrecordedFiles<'album> {
    pub storage: &'album Storage,
    pub album: &'album Album,
    pub artist: &'album Artist,
    pub held: HeldFiles,
    pub files: Vec<RescanFile>,
}

impl UnrecordedFiles<'_> {
    // A file whose verdict `carries_out` refuses yields and stays as it is.
    pub async fn settle<C>(
        &mut self,
        now: Timestamp,
        carries_out: C,
    ) -> Result<Vec<MusicImportOutcome>, ImportError>
    where
        C: Fn(Verdict<'_>) -> bool,
    {
        let claimed: Vec<TaggedSource<'_>> = self
            .files
            .iter()
            .filter(|file| file.claim.is_some())
            .map(|file| TaggedSource {
                source: &file.source,
                tags: &file.tags,
            })
            .collect();
        self.held.measure(&claimed).await?;
        let held = self.held.track_ids();
        let verdicts = self.held.settle(
            self.files
                .iter()
                .enumerate()
                .filter_map(|(index, file)| file.claim(index, &self.held))
                .collect(),
        );
        let settled: Vec<Settled<'_>> = self
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let verdict = verdicts
                    .get(&index)
                    .copied()
                    .filter(|verdict| carries_out(*verdict));
                file.settled(self.album.id, verdict, &held)
            })
            .collect();
        let unit = settling::UnitRecord {
            storage: self.storage,
            album: self.album,
            artist: self.artist,
            held: &self.held,
            seeds: false,
            leftovers: settling::Leftovers::IntoTheAlbum,
            now,
        };
        unit.record(settled).await
    }
}

// A file directly in one of the `owned` folders — those holding a recorded file of the album — may belong to the album on its location, unless a file on disk in that folder is recorded on another album.
pub async fn unrecorded_files(
    storage: &Storage,
    folders: &BTreeSet<PathBuf>,
    owned: &BTreeSet<PathBuf>,
    album: &Album,
    artist: &Artist,
    candidates: &[CandidateTrack],
) -> Result<Vec<RescanFile>, ImportError> {
    let mut sources = BTreeSet::new();
    for folder in folders {
        sources.extend(import::locate_audio_files(folder).await?);
    }
    let mut unrecorded = Vec::new();
    let mut unread = Vec::new();
    let mut shared = BTreeSet::new();
    for source in sources {
        let Some(path) = source.to_str().map(str::to_owned) else {
            tracing::info!(album_id = album.id, path = %source.display(), "rescan cannot record a non-UTF-8 path");
            unrecorded.push(RescanFile {
                path: source.to_string_lossy().into_owned(),
                source,
                size_bytes: None,
                tags: MusicTags::default(),
                claim: None,
                as_written: false,
            });
            continue;
        };
        match storage.track_files().by_path(&path).await? {
            None => unread.push((source, path)),
            Some(row) if !candidates.iter().any(|slot| slot.track.id == row.track_id) => {
                shared.extend(source.parent().map(Path::to_path_buf));
            }
            Some(_) => {}
        }
    }
    for (source, path) in unread {
        // One blocking hop per file carries BOTH the tag read and the stat: a
        // large library's rescan is one handoff per track, not one per syscall.
        // The matching itself is pure and stays on the runtime.
        let facts = parse::read_tags_and_size(&source).await?;
        let site = if source
            .parent()
            .is_some_and(|parent| owned.contains(parent) && !shared.contains(parent))
        {
            FileSite::OwnedFolder
        } else {
            FileSite::Unvouched
        };
        let claim = matching::match_rescan_track(
            &source,
            &facts.tags,
            AlbumIdentity::of(album, artist),
            site,
            candidates,
        )
        .into_slot();
        let as_written = claim.as_ref().is_some_and(|slot| {
            duplicates::title_as_written(&source, &facts.tags, &slot.track, candidates)
        });
        unrecorded.push(RescanFile {
            source,
            path,
            size_bytes: facts.size_bytes,
            tags: facts.tags,
            claim,
            as_written,
        });
    }
    Ok(unrecorded)
}

pub struct RescanFile {
    pub source: PathBuf,
    pub path: String,
    size_bytes: Option<u64>,
    pub tags: MusicTags,
    pub claim: Option<SlotMatch>,
    as_written: bool,
}

impl RescanFile {
    fn claim(&self, file: usize, held: &HeldFiles) -> Option<FileClaim<'_>> {
        let size = self.size_bytes?;
        self.claim.as_ref().map(|slot| FileClaim {
            file,
            slot,
            copy: held.copy_of(&self.source, &self.tags, size, &slot.track, self.as_written),
        })
    }

    fn settled<'file>(
        &'file self,
        album_id: i64,
        verdict: Option<Verdict<'file>>,
        held: &BTreeSet<i64>,
    ) -> Settled<'file> {
        match &self.claim {
            None if self.source.to_str().is_none() => {
                Settled::Reported(MusicImportOutcome::SkippedNonUtf8Path {
                    path: self.path.clone(),
                })
            }
            None => Settled::Reported(MusicImportOutcome::NoTrackMatch {
                source: self.path.clone(),
            }),
            Some(slot) => settling::settled_claim(SettledClaim {
                album_id,
                source: &self.source,
                path: self.path.clone(),
                tags: self.tags.clone(),
                slot: slot.clone(),
                as_written: self.as_written,
                verdict: verdict.unwrap_or_else(|| Verdict::Yields {
                    held: held.contains(&slot.track.id),
                }),
            }),
        }
    }
}

pub async fn album_folders(
    storage: &Storage,
    album_id: i64,
    canonical: &Path,
    recorded: &[TrackFile],
) -> Result<BTreeSet<PathBuf>, ImportError> {
    let roots = storage.root_folders().paths_for(MediaType::Music).await?;
    let mut folders = BTreeSet::new();
    if folder_readable(canonical).await? {
        folders.insert(canonical.to_path_buf());
    }
    // An album the library scan adopted in place can sit in a folder without the year suffix.
    let legacy = recorded
        .iter()
        .filter_map(|file| parent_folder(&file.path))
        .filter(|folder| folder != canonical)
        .collect::<BTreeSet<_>>();
    for folder in legacy {
        if !at_album_depth(&folder, &roots) {
            tracing::info!(album_id, folder = %folder.display(), "rescan refused a recorded folder not at album depth below a music root");
        } else if folder_readable(&folder).await? {
            folders.insert(folder);
        } else {
            tracing::info!(album_id, folder = %folder.display(), "rescan could not read a recorded folder");
        }
    }
    Ok(folders)
}

async fn prune_recorded(
    storage: &Storage,
    album_id: i64,
    file: &TrackFile,
    guard: Option<&PathBuf>,
    now: Timestamp,
) -> Result<bool, ImportError> {
    let Some(guard) = guard else {
        tracing::info!(
            album_id,
            path = %file.path,
            "rescan kept a track file under no folder it could read"
        );
        return Ok(false);
    };
    match prune_verdict(Path::new(&file.path), guard).await? {
        PruneVerdict::Keep => Ok(false),
        PruneVerdict::FolderGone => Err(ImportError::AlbumFolderMissing {
            album_id,
            path: guard.display().to_string(),
        }),
        PruneVerdict::Prune => prune_vanished(storage, album_id, file, now).await,
    }
}

pub fn parent_folder(path: &str) -> Option<PathBuf> {
    Path::new(path).parent().map(Path::to_path_buf)
}

// A root or an artist folder would walk, and claim files of, every album below it, and a `..` step could leave the root.
fn at_album_depth(folder: &Path, roots: &[PathBuf]) -> bool {
    let depths = roots
        .iter()
        .filter_map(|root| names_below(folder, root))
        .collect::<Vec<_>>();
    !depths.is_empty() && depths.iter().all(|depth| *depth >= 2)
}

fn names_below(folder: &Path, root: &Path) -> Option<usize> {
    folder
        .strip_prefix(root)
        .ok()?
        .components()
        .try_fold(0, |depth, step| {
            matches!(step, Component::Normal(_)).then_some(depth + 1)
        })
}

async fn folder_readable(folder: &Path) -> Result<bool, ImportError> {
    let target = folder.to_path_buf();
    fs::blocking(folder, move || Ok(std::fs::read_dir(&target).is_ok())).await
}

// File ids are reused once freed, so the retirement matches id, path and track, never the id alone.
async fn prune_vanished(
    storage: &Storage,
    album_id: i64,
    file: &TrackFile,
    now: Timestamp,
) -> Result<bool, ImportError> {
    match reprobe(Path::new(&file.path)).await? {
        Presence::Missing => {}
        Presence::Present => {
            tracing::info!(
                album_id,
                path = %file.path,
                "rescan left a track file no longer missing since it was probed"
            );
            return Ok(false);
        }
        Presence::Errored(err) => {
            tracing::warn!(
                album_id,
                path = %file.path,
                error = %err,
                "rescan could not stat a track file it probed missing; left it alone"
            );
            return Ok(false);
        }
    }
    let pruned = storage
        .track_files()
        .delete_vanished(file.id, &file.path, file.track_id, now)
        .await?;
    if pruned {
        tracing::info!(album_id, path = %file.path, "rescan pruned missing track file");
    } else {
        tracing::info!(
            album_id,
            path = %file.path,
            "rescan left a track file row removed or replaced since it was read"
        );
    }
    Ok(pruned)
}

async fn reprobe(path: &Path) -> Result<Presence, ImportError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || Ok(stat_blocking(&target))).await
}

// `symlink_metadata`, not `exists`, so only a definite `NotFound` reads as missing.
fn stat_blocking(path: &Path) -> Presence {
    Presence::of(std::fs::symlink_metadata(path))
}

enum PruneVerdict {
    Keep,
    Prune,
    FolderGone,
}

// Wrapping the two calls separately would double the thread handoffs of a full-library prune.
async fn prune_verdict(path: &Path, folder: &Path) -> Result<PruneVerdict, ImportError> {
    let (target, album_folder) = (path.to_path_buf(), folder.to_path_buf());
    fs::blocking(path, move || {
        if !matches!(stat_blocking(&target), Presence::Missing) {
            return Ok(PruneVerdict::Keep);
        }
        if std::fs::read_dir(&album_folder).is_err() {
            return Ok(PruneVerdict::FolderGone);
        }
        Ok(PruneVerdict::Prune)
    })
    .await
}

#[cfg(test)]
mod test {
    use cider_core::{QualityTier, TrackHistoryKind};
    use cider_storage::NewTrackFile;
    use cider_storage::test_util::{TestStorage, at, storage};

    use super::prune_vanished;
    use crate::music::album_fixture::seed_track;

    // The sweep retired the row the rescan read and a new file took its freed id before the rescan's prune ran: the prune must leave the live row alone.
    #[tokio::test]
    async fn prune_leaves_a_row_alone_when_its_id_now_names_another_file() {
        let TestStorage { storage, dir } = storage().await;
        let (album_id, track_id) = seed_track(&storage).await;
        let files = storage.track_files();
        // Never created, so the re-probe finds it gone on any build host.
        let gone = dir.path().join("gone.flac");
        let gone = gone.to_str().expect("utf8 path");
        let read = files
            .insert(&track_file(track_id, gone))
            .await
            .expect("the rescanned row is stored");
        assert!(
            files
                .delete_vanished(read.id, &read.path, track_id, at(5))
                .await
                .expect("the sweep retires the row first"),
            "precondition: the sweep's retirement matched",
        );
        let live = files
            .insert(&track_file(
                track_id,
                dir.path().join("live.flac").to_str().expect("utf8 path"),
            ))
            .await
            .expect("a new file lands");
        assert_eq!(read.id, live.id, "precondition: the freed id was reused");

        let pruned = prune_vanished(&storage, album_id, &read, at(10))
            .await
            .expect("prune");

        assert!(
            !pruned,
            "a row whose id now names another file matches nothing"
        );
        assert_eq!(
            Some(live),
            files.by_id(read.id).await.expect("by_id"),
            "the live row that reused the id stays",
        );
        // Deliberately partial: the insert-assigned `id` and the `track_id` the
        // read is keyed on are left out.
        let trail: Vec<_> = storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("the track's history reads back")
            .into_iter()
            .map(|row| (row.kind, row.release_title, row.created_at))
            .collect();
        assert_eq!(
            vec![(
                TrackHistoryKind::Deleted,
                Some(format!("file disappeared outside cider: {gone}")),
                at(5),
            )],
            trail,
            "only the sweep's retirement is recorded",
        );
    }

    #[tokio::test]
    async fn prune_leaves_a_file_back_on_disk_alone() {
        let TestStorage { storage, dir } = storage().await;
        let (album_id, track_id) = seed_track(&storage).await;
        let path = dir.path().join("01 - Airbag.flac");
        std::fs::write(&path, b"x").expect("the file is back on disk");
        let read = storage
            .track_files()
            .insert(&track_file(track_id, path.to_str().expect("utf8 path")))
            .await
            .expect("the rescanned row is stored");

        let pruned = prune_vanished(&storage, album_id, &read, at(10))
            .await
            .expect("prune");

        assert!(!pruned, "a file back on disk is not pruned");
        assert_eq!(
            Some(read.clone()),
            storage.track_files().by_id(read.id).await.expect("by_id"),
            "the row stays",
        );
        assert!(
            storage
                .track_history()
                .by_track(track_id)
                .await
                .expect("the track's history reads back")
                .is_empty(),
            "no disappearance is recorded for a file that is present",
        );
    }

    #[tokio::test]
    async fn prune_leaves_a_file_whose_re_probe_errors_alone() {
        let TestStorage { storage, dir } = storage().await;
        let (album_id, track_id) = seed_track(&storage).await;
        // A regular file where the path needs a directory: the stat fails with
        // `NotADirectory`, not `NotFound`, even for root, which a permission
        // error would not stop.
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").expect("the blocker is written");
        let path = blocker.join("01 - Airbag.flac");
        let stat = std::fs::symlink_metadata(&path).expect_err("the path cannot stat");
        assert_ne!(
            std::io::ErrorKind::NotFound,
            stat.kind(),
            "precondition: the stat fails with something other than NotFound",
        );
        let read = storage
            .track_files()
            .insert(&track_file(track_id, path.to_str().expect("utf8 path")))
            .await
            .expect("the rescanned row is stored");

        let pruned = prune_vanished(&storage, album_id, &read, at(10))
            .await
            .expect("an unstattable file does not fail the prune");

        assert!(!pruned, "a file whose state is unknown is not pruned");
        assert_eq!(
            Some(read.clone()),
            storage.track_files().by_id(read.id).await.expect("by_id"),
            "the row stays",
        );
        assert!(
            storage
                .track_history()
                .by_track(track_id)
                .await
                .expect("the track's history reads back")
                .is_empty(),
            "no disappearance is recorded for a file whose state is unknown",
        );
    }

    fn track_file(track_id: i64, path: &str) -> NewTrackFile {
        NewTrackFile {
            track_id,
            path: path.to_owned(),
            size_bytes: 1,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(1),
            grab_id: None,
        }
    }
}
