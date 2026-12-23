use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cider_common::hex;
use cider_core::{Album, Track};
use cider_download::{DownloadClient, DownloadClientExt as _, QueueItem, QueueState};
use jiff::Timestamp;
use sha2::{Digest as _, Sha256};

use super::folder::AlbumHomes;
use super::import::{
    self, AlbumCandidates, AlbumMatchHint, HeldTrack, Landing, MusicImportPipeline,
};
use super::matching::{self, FoundBy};
use super::outcome::{MusicImportOutcome, RefusalReason};
use super::parse::{self, FilePlacement};
use crate::error::ImportError;
use crate::fs::{self, FileOpError};
use crate::landing;
use crate::reference;

/// One audio file of a completed download, as the manual import lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFile {
    /// The file's position in the download's sorted audio-file list.
    pub index: usize,
    /// The file's path below the download's own folder (its name alone for a
    /// single-file download).
    pub name: String,
    pub size_bytes: u64,
    /// Binds the listing to this file's name and size; an import naming the
    /// file must carry it back.
    pub token: String,
    /// The file's title tag, when tagged.
    pub title: Option<String>,
    /// The disc the file's tags and name place it on.
    pub disc: u16,
    /// The track number its tags or name give, when one does.
    pub track: Option<u16>,
    /// Where the matcher places the file.
    pub placement: Placement,
}

/// Where the matcher places a listed file on the album.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// It fills an empty track and is proposed for it, placed there by `by`.
    Fills {
        track_id: i64,
        /// What placed it there.
        by: FoundBy,
    },
    /// It fits an empty track another listed file is proposed for.
    AlsoFits { track_id: i64 },
    /// Its track already holds a file, which it keeps.
    Keeps { track_id: i64 },
    /// It fits no track, for this reason.
    Unplaced(RefusalReason),
}

/// What a completed download holds: its audio files and their total size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadSummary {
    /// Its audio files, as the manual import lists them.
    pub file_count: usize,
    /// Their total size in bytes.
    pub size_bytes: u64,
}

/// One file of a download, mapped by the operator to a track of the album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMapping {
    /// The file's position in the listing it was chosen from.
    pub index: usize,
    /// The token that listing gave the file.
    pub token: String,
    /// The album track the file is for.
    pub track_id: i64,
}

/// What became of one mapped file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappedOutcome {
    /// The file landed as the track's file.
    Imported,
    /// The track's destination already held these exact bytes, recorded.
    AlreadyLanded,
    /// The track already holds a file; nothing was touched.
    Occupied,
    /// The track's destination holds a different file; nothing was overwritten.
    Conflict,
}

/// The outcome of one [`FileMapping`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedFile {
    /// The file's position in the listing.
    pub index: usize,
    /// The track it was mapped to.
    pub track_id: i64,
    /// What became of it.
    pub outcome: MappedOutcome,
}

/// What [`MusicImportPipeline::import_mapped`] made of a mapping.
#[derive(Debug)]
pub struct MappedImport {
    /// The outcome of each mapping, in order, up to the failure when one
    /// stopped the import.
    pub files: Vec<MappedFile>,
    /// What stopped the import part way, after `files`: a landing that
    /// failed, or the album's event that could not be emitted. The files that
    /// landed before it stay landed and recorded.
    pub failure: Option<ImportError>,
}

struct ListedFile {
    path: PathBuf,
    name: String,
    size_bytes: u64,
}

impl ListedFile {
    fn token(&self) -> String {
        file_token(&self.name, self.size_bytes)
    }
}

/// The count and total size of the audio files the manual import lists for
/// `item`, a download of `client`.
///
/// # Errors
/// - [`ImportError::DownloadItemNotFound`] when its files are gone from disk.
/// - [`ImportError::DownloadRefused`] when it has not finished or is not
///   confined to the client's download directory.
/// - any filesystem or client failure.
pub async fn download_summary(
    client: &dyn DownloadClient,
    item: &QueueItem,
) -> Result<DownloadSummary, ImportError> {
    confined_item(client, item)
        .await
        .map(|files| DownloadSummary {
            file_count: files.len(),
            size_bytes: files.iter().map(|file| file.size_bytes).sum(),
        })
}

impl MusicImportPipeline<'_> {
    /// List the audio files of `client`'s completed download `external_id`,
    /// each with its placement on album `album_id`.
    ///
    /// # Errors
    /// - [`ImportError::AlbumNotFound`] when no album has `album_id`.
    /// - [`ImportError::DownloadItemNotFound`] when the client lists no such
    ///   download, or its files are gone from disk.
    /// - [`ImportError::DownloadRefused`] when the download has not finished or
    ///   is not confined to the client's download directory.
    /// - any tag-read, storage or client failure.
    pub async fn download_files(
        &self,
        client: &dyn DownloadClient,
        external_id: &str,
        album_id: i64,
    ) -> Result<Vec<DownloadFile>, ImportError> {
        if self.storage.albums().by_id(album_id).await?.is_none() {
            return Err(ImportError::AlbumNotFound { id: album_id });
        }
        let files = confined_download(client, external_id).await?;
        let hint = AlbumMatchHint {
            album_id: Some(album_id),
            grab_id: None,
        };
        let mut candidates = AlbumCandidates::ignoring_files();
        let paths: Vec<&Path> = files.iter().map(|file| file.path.as_path()).collect();
        let resolved = self
            .resolve_download(&paths, &hint, &mut candidates)
            .await?;
        let candidates = candidates.of(self.storage, album_id).await?;
        let track_ids: Vec<i64> = candidates
            .iter()
            .map(|candidate| candidate.track.id)
            .collect();
        let filled: BTreeSet<i64> = self
            .storage
            .track_files()
            .track_ids_with_files(&track_ids)
            .await?
            .into_iter()
            .collect();
        let open_claims: Vec<_> = resolved
            .iter()
            .map(|file| {
                file.slot
                    .as_ref()
                    .map(|found| &found.slot)
                    .filter(|slot| !filled.contains(&slot.track.id))
            })
            .collect();
        let proposed = matching::first_claims(&open_claims);
        Ok(files
            .into_iter()
            .zip(resolved)
            .zip(proposed)
            .enumerate()
            .map(|(index, ((file, resolved), proposed))| {
                let placement =
                    FilePlacement::read(&file.path, &landing::file_stem_lossy(&file.path));
                let refusal = matching::track_refusal(candidates, true, &placement, &resolved.tags);
                let token = file.token();
                let placement = match resolved.slot.as_ref().map(|found| &found.slot) {
                    None => Placement::Unplaced(refusal.reason),
                    Some(slot) if filled.contains(&slot.track.id) => Placement::Keeps {
                        track_id: slot.track.id,
                    },
                    Some(slot) if proposed => Placement::Fills {
                        track_id: slot.track.id,
                        by: slot.found_by,
                    },
                    Some(slot) => Placement::AlsoFits {
                        track_id: slot.track.id,
                    },
                };
                DownloadFile {
                    index,
                    name: file.name,
                    size_bytes: file.size_bytes,
                    token,
                    title: resolved.tags.title,
                    disc: refusal.disc,
                    track: refusal.track,
                    placement,
                }
            })
            .collect())
    }

    /// Import the files of `client`'s completed download `external_id` that
    /// `mappings` name onto the tracks of album `album_id` they name, recording
    /// `grab_id` as the grab each landed from, then emit the album's one
    /// album-grain event when any landed. A landing that fails stops the
    /// import there: the files that landed before it keep their event, and the
    /// failure is reported in [`MappedImport::failure`] beside their outcomes.
    /// Every mapping is checked before any file lands: its track must be on
    /// the album, no file or track may be named twice, and each file must
    /// still be the one listed. A track that holds a file when its landing
    /// comes keeps it ([`MappedOutcome::Occupied`]).
    ///
    /// # Errors
    /// - [`ImportError::AlbumNotFound`] when no album has `album_id`.
    /// - [`ImportError::InvalidReference`] when `mappings` is empty, names a
    ///   track not on the album, or names a file or a track twice.
    /// - [`ImportError::DownloadFilesChanged`] when a mapped file is no longer
    ///   the one its token was listed for.
    /// - as [`Self::download_files`] for the download itself.
    /// - any storage failure before the first landing.
    pub async fn import_mapped(
        &self,
        client: &dyn DownloadClient,
        external_id: &str,
        album_id: i64,
        grab_id: Option<i64>,
        mappings: &[FileMapping],
        now: Timestamp,
    ) -> Result<MappedImport, ImportError> {
        let album = reference::album(self.storage, album_id).await?;
        let tracks: BTreeMap<i64, Track> = self
            .storage
            .tracks()
            .by_album(album_id)
            .await?
            .into_iter()
            .map(|track| (track.id, track))
            .collect();
        check_mappings(mappings, &tracks, album_id)?;
        let files = confined_download(client, external_id).await?;
        let mut sources = Vec::with_capacity(mappings.len());
        for mapping in mappings {
            match files.get(mapping.index) {
                Some(file) if file.token() == mapping.token => sources.push(file),
                _ => {
                    return Err(ImportError::DownloadFilesChanged {
                        external_id: external_id.to_owned(),
                    });
                }
            }
        }
        let mut mapped = Vec::with_capacity(mappings.len());
        let mut landed = Vec::with_capacity(mappings.len());
        let mut failure = None;
        let mut homes = AlbumHomes::default();
        for (mapping, file) in mappings.iter().zip(sources) {
            let landing = match tracks.get(&mapping.track_id) {
                Some(track) => {
                    self.land_mapped(&album, track, &file.path, grab_id, now, &mut homes)
                        .await
                }
                None => Ok(None),
            };
            let outcome = match landing {
                Ok(Some(outcome)) => {
                    let mapped_outcome = mapped_outcome(&outcome);
                    landed.push(outcome);
                    mapped_outcome
                }
                Ok(None) => MappedOutcome::Occupied,
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            };
            mapped.push(MappedFile {
                index: mapping.index,
                track_id: mapping.track_id,
                outcome,
            });
        }
        if let Err(err) = self.emit_album_events(&landed, now).await {
            match &failure {
                Some(_) => {
                    tracing::warn!(album_id, error = %err, "manual import could not emit the album's event after a landing failed");
                }
                None => failure = Some(err),
            }
        }
        Ok(MappedImport {
            files: mapped,
            failure,
        })
    }

    async fn land_mapped(
        &self,
        album: &Album,
        track: &Track,
        source: &Path,
        grab_id: Option<i64>,
        now: Timestamp,
        homes: &mut AlbumHomes,
    ) -> Result<Option<MusicImportOutcome>, ImportError> {
        // The read and the landing are not one transaction, so a landing onto the same track in the instant between them can still give it a second file.
        if self.holds_a_file(track.id).await? {
            return Ok(None);
        }
        let tags = parse::read_tags(source).await?;
        self.land_track(
            &Landing {
                album,
                track,
                tags: &tags,
                source,
                grab_id,
                now,
            },
            homes,
            HeldTrack::Keep,
        )
        .await
        .map(Some)
    }
}

async fn confined_download(
    client: &dyn DownloadClient,
    external_id: &str,
) -> Result<Vec<ListedFile>, ImportError> {
    let item = landing::listed(client.prompt_queue().await?, external_id)?;
    confined_item(client, &item).await
}

// Walked only once it has finished and its content path is confined to the client's download directory.
async fn confined_item(
    client: &dyn DownloadClient,
    item: &QueueItem,
) -> Result<Vec<ListedFile>, ImportError> {
    if !matches!(
        item.state,
        QueueState::Completed | QueueState::PartiallyCompleted { .. }
    ) {
        return Err(ImportError::DownloadRefused {
            detail: "the download has not finished".to_owned(),
        });
    }
    let root = client.default_save_path().await?;
    let content = item.content_path.clone();
    let external = item.handle.external_id.clone();
    fs::blocking(&item.content_path, move || {
        confined_files_blocking(&root, &content, &external)
    })
    .await
}

fn check_mappings(
    mappings: &[FileMapping],
    tracks: &BTreeMap<i64, Track>,
    album_id: i64,
) -> Result<(), ImportError> {
    let invalid = |detail: String| ImportError::InvalidReference {
        kind: "manual import",
        detail,
    };
    if mappings.is_empty() {
        return Err(invalid("no file is mapped to a track".to_owned()));
    }
    let mut indexes = BTreeSet::new();
    let mut track_ids = BTreeSet::new();
    for mapping in mappings {
        if !tracks.contains_key(&mapping.track_id) {
            return Err(invalid(format!(
                "track {} is not on album {album_id}",
                mapping.track_id
            )));
        }
        if !indexes.insert(mapping.index) {
            return Err(invalid(format!("file {} is mapped twice", mapping.index)));
        }
        if !track_ids.insert(mapping.track_id) {
            return Err(invalid(format!(
                "track {} is mapped to two files",
                mapping.track_id
            )));
        }
    }
    Ok(())
}

// Landing a track only ever imports it, finds it already landed, finds the track holding another file or meets a conflict; the other import outcomes come from resolving a file, which a mapped file skips.
const fn mapped_outcome(outcome: &MusicImportOutcome) -> MappedOutcome {
    match outcome {
        MusicImportOutcome::Imported { .. } => MappedOutcome::Imported,
        MusicImportOutcome::SkippedIdentical { .. } => MappedOutcome::AlreadyLanded,
        MusicImportOutcome::ContestedSlot { held: true, .. } => MappedOutcome::Occupied,
        MusicImportOutcome::Conflict { .. }
        | MusicImportOutcome::NoTrackMatch { .. }
        | MusicImportOutcome::LengthRefused { .. }
        | MusicImportOutcome::ContestedSlot { held: false, .. }
        | MusicImportOutcome::RemovedAsCopy { .. }
        | MusicImportOutcome::Replaced { .. }
        | MusicImportOutcome::RecordedOnAnotherAlbum { .. }
        | MusicImportOutcome::TaggedForAnotherAlbum { .. }
        | MusicImportOutcome::SkippedNonUtf8Path { .. } => MappedOutcome::Conflict,
    }
}

fn file_token(name: &str, size_bytes: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    hasher.update([0u8]);
    hasher.update(size_bytes.to_le_bytes());
    hex::lower(&hasher.finalize())
}

// A file whose path below the download is not UTF-8 is left out, never lossily named.
fn confined_files_blocking(
    root: &Path,
    content: &Path,
    external_id: &str,
) -> Result<Vec<ListedFile>, ImportError> {
    let refused = |detail: &str| ImportError::DownloadRefused {
        detail: detail.to_owned(),
    };
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|_unreadable| refused("the download client's directory cannot be read"))?;
    let metadata = match std::fs::symlink_metadata(content) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ImportError::DownloadItemNotFound {
                external_id: external_id.to_owned(),
            });
        }
        Err(err) => return Err(ImportError::File(FileOpError::from_io(content, err))),
    };
    if metadata.file_type().is_symlink() {
        return Err(refused("the download is a symbolic link"));
    }
    let canonical =
        std::fs::canonicalize(content).map_err(|err| FileOpError::from_io(content, err))?;
    if canonical == canonical_root || !canonical.starts_with(&canonical_root) {
        return Err(refused(
            "the download is not inside the download client's directory",
        ));
    }
    let (base, paths) = if metadata.is_dir() {
        let paths = fs::importable_leaves_blocking(&canonical, import::is_importable_blocking)?;
        (canonical, paths)
    } else {
        let base = canonical
            .parent()
            .map_or_else(|| canonical.clone(), Path::to_path_buf);
        let paths = if import::is_importable_blocking(&canonical) {
            vec![canonical]
        } else {
            Vec::new()
        };
        (base, paths)
    };
    let mut listed = Vec::with_capacity(paths.len());
    for path in paths {
        let Some(name) = path
            .strip_prefix(&base)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned)
        else {
            continue;
        };
        let size_bytes = std::fs::symlink_metadata(&path)
            .map_err(|err| FileOpError::from_io(&path, err))?
            .len();
        listed.push(ListedFile {
            path,
            name,
            size_bytes,
        });
    }
    Ok(listed)
}

#[cfg(test)]
mod test {
    use super::file_token;

    #[test]
    fn a_token_changes_with_the_name_or_the_size_and_only_then() {
        let token = file_token("CD1/01 Song.flac", 1_024);
        assert_eq!(
            (true, false, false, 64),
            (
                token == file_token("CD1/01 Song.flac", 1_024),
                token == file_token("CD1/01 Song.flac", 1_025),
                token == file_token("CD1/02 Song.flac", 1_024),
                token.len(),
            ),
            "the token is stable for one name and size and changes with either",
        );
    }
}
