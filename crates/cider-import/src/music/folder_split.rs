//! The boot split: an album whose files share a folder with another album of
//! its artist the scheme names the same moves into its own marked folder.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cider_core::{Album, MediaType, TrackFile};
use cider_mediaserver::LibraryNotifier;
use cider_storage::{CopySettled, Relocation, SettledUnit, Storage};
use jiff::Timestamp;

use crate::fs;
use crate::fs::moves::Move;
use crate::fs::prune::EmptiedFolder;
use crate::naming::{self, FolderMark};
use crate::place::TitleFolder;
use crate::{AdoptionLock, ImportError, landing};

const REFRESH_SITE: &str = "music_folder_split";

/// What one split pass did: the files it moved and the albums it left in a
/// shared folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SplitSummary {
    /// Files now in their own album's folder.
    pub moved: usize,
    /// Albums that stay in a folder another album shares.
    pub refused: usize,
}

/// Split each folder albums of one artist the scheme names alike share.
///
/// The album holding most files there stays, the older on a tie; each other
/// moves into its own marked folder, all its files or none.
pub async fn run(
    storage: &Storage,
    notifiers: &[Arc<dyn LibraryNotifier>],
    adoptions: &AdoptionLock,
    at: Timestamp,
) -> SplitSummary {
    let summary = {
        let _turn = adoptions.turn().await;
        match plan(storage).await {
            Ok(plan) => {
                log_plan(&plan);
                execute(storage, &plan, at).await
            }
            Err(err) => {
                tracing::warn!(error = %err, "album folder split could not read the library");
                SplitSummary::default()
            }
        }
    };
    tracing::info!(
        moved = summary.moved,
        refused = summary.refused,
        "album folder split finished",
    );
    if 0 < summary.moved {
        cider_mediaserver::refresh_all(
            notifiers,
            MediaType::Music,
            cider_mediaserver::DEFAULT_REFRESH_TIMEOUT,
            REFRESH_SITE,
        )
        .await;
    }
    summary
}

struct Plan {
    roots: Vec<PathBuf>,
    folders: Vec<SharedFolder>,
}

struct SharedFolder {
    folder: PathBuf,
    stays: i64,
    moves: Vec<Mover>,
    refused: Vec<Refused>,
}

struct Mover {
    album_id: i64,
    destination: PathBuf,
    // Every recorded file of the album, each with its new name.
    files: Vec<(TrackFile, PathBuf)>,
}

struct Refused {
    album_id: i64,
    reason: &'static str,
}

impl Mover {
    fn planned(&self) -> BTreeSet<(i64, &str)> {
        self.files
            .iter()
            .map(|(file, _)| (file.id, file.path.as_str()))
            .collect()
    }
}

async fn plan(storage: &Storage) -> Result<Plan, ImportError> {
    let roots = storage.root_folders().paths_for(MediaType::Music).await?;
    let mut by_artist: BTreeMap<i64, Vec<Album>> = BTreeMap::new();
    for each in storage.albums().list_all_with_artist().await? {
        by_artist
            .entry(each.album.artist_id)
            .or_default()
            .push(each.album);
    }
    let mut folders = Vec::new();
    for artist_albums in by_artist.values() {
        let mut by_name: BTreeMap<String, Vec<&Album>> = BTreeMap::new();
        for album in artist_albums {
            by_name
                .entry(naming::album_folder_of(album, None))
                .or_default()
                .push(album);
        }
        for (name, group) in by_name.iter().filter(|(_, group)| 1 < group.len()) {
            let group = Group {
                name,
                albums: group,
                artist_albums,
            };
            folders.extend(group.shared_folders(storage, &roots).await?);
        }
    }
    Ok(Plan { roots, folders })
}

struct Group<'a> {
    name: &'a str,
    albums: &'a [&'a Album],
    artist_albums: &'a [Album],
}

impl Group<'_> {
    async fn shared_folders(
        &self,
        storage: &Storage,
        roots: &[PathBuf],
    ) -> Result<Vec<SharedFolder>, ImportError> {
        let mut files: BTreeMap<i64, Vec<TrackFile>> = BTreeMap::new();
        let mut held: BTreeMap<TitleFolder, BTreeMap<i64, usize>> = BTreeMap::new();
        for album in self.albums {
            let recorded = album_files(storage, album.id).await?;
            for file in &recorded {
                if let Some(folder) =
                    TitleFolder::of(MediaType::Music, Path::new(&file.path), roots)
                {
                    *held.entry(folder).or_default().entry(album.id).or_default() += 1;
                }
            }
            files.insert(album.id, recorded);
        }
        Ok(held
            .into_iter()
            .filter(|(_, counts)| 1 < counts.len())
            .filter_map(|(folder, counts)| self.shared_folder(&folder, &counts, &files, roots))
            .collect())
    }

    // The album holding most of the folder's files stays, the lower id on a
    // tie; every other moves or is refused.
    fn shared_folder(
        &self,
        folder: &TitleFolder,
        counts: &BTreeMap<i64, usize>,
        files: &BTreeMap<i64, Vec<TrackFile>>,
        roots: &[PathBuf],
    ) -> Option<SharedFolder> {
        let stays = counts
            .iter()
            .max_by_key(|&(&album_id, &count)| (count, Reverse(album_id)))
            .map(|(&album_id, _)| album_id)?;
        let mut shared = SharedFolder {
            folder: folder.path().to_path_buf(),
            stays,
            moves: Vec::new(),
            refused: Vec::new(),
        };
        let marks: BTreeMap<i64, FolderMark> = self
            .albums
            .iter()
            .filter_map(|album| {
                FolderMark::of(album, self.artist_albums).map(|mark| (album.id, mark))
            })
            .collect();
        let marked: BTreeMap<i64, String> = self
            .albums
            .iter()
            .filter_map(|album| {
                marks
                    .get(&album.id)
                    .map(|mark| (album.id, naming::album_folder_of(album, Some(mark))))
            })
            .collect();
        for &album_id in counts.keys().filter(|&&album_id| album_id != stays) {
            if marks
                .get(&album_id)
                .is_some_and(FolderMark::lacks_its_release_group)
            {
                shared.refused.push(Refused {
                    album_id,
                    reason: "an album of its type and folder name leaves it no release group to mark",
                });
                continue;
            }
            let recorded = files.get(&album_id).map_or(&[][..], Vec::as_slice);
            match mover(folder, self.name, album_id, recorded, &marked, roots) {
                Ok(each) => shared.moves.push(each),
                Err(reason) => shared.refused.push(Refused { album_id, reason }),
            }
        }
        Some(shared)
    }
}

fn mover(
    folder: &TitleFolder,
    name: &str,
    album_id: i64,
    recorded: &[TrackFile],
    marked: &BTreeMap<i64, String>,
    roots: &[PathBuf],
) -> Result<Mover, &'static str> {
    if folder.path().file_name().and_then(|own| own.to_str()) != Some(name) {
        return Err("the shared folder is not named as the scheme names its albums");
    }
    let outside = recorded.iter().any(|file| {
        TitleFolder::of(MediaType::Music, Path::new(&file.path), roots).as_ref() != Some(folder)
    });
    if outside {
        return Err("the album holds files outside the shared folder");
    }
    let Some(own) = marked.get(&album_id) else {
        return Err("the album's folder has no mark");
    };
    if marked
        .iter()
        .any(|(&other, other_name)| other != album_id && other_name == own)
    {
        return Err("another album of the artist takes the same marked folder");
    }
    let destination = folder
        .path()
        .parent()
        .map(|artist| artist.join(own))
        .ok_or("the shared folder has no parent")?;
    let mut files = Vec::with_capacity(recorded.len());
    for file in recorded {
        let to = Path::new(&file.path)
            .strip_prefix(folder.path())
            .map(|below| destination.join(below))
            .map_err(|_outside| "the album holds files outside the shared folder")?;
        if !fs::path_within_limit(&to) {
            return Err("a new name is over the path length limit");
        }
        files.push((file.clone(), to));
    }
    Ok(Mover {
        album_id,
        destination,
        files,
    })
}

pub(super) async fn album_files(
    storage: &Storage,
    album_id: i64,
) -> Result<Vec<TrackFile>, ImportError> {
    let mut files = Vec::new();
    for track in storage.tracks().by_album(album_id).await? {
        files.extend(storage.track_files().by_track(track.id).await?);
    }
    Ok(files)
}

// Logged before any file is touched, so a pass run without its library still
// reports what it would move.
fn log_plan(plan: &Plan) {
    for shared in &plan.folders {
        for each in &shared.moves {
            tracing::info!(
                folder = %shared.folder.display(),
                stays = shared.stays,
                album_id = each.album_id,
                to = %each.destination.display(),
                files = each.files.len(),
                "album folder split planned: an album moves out of a folder another album shares",
            );
        }
        for Refused { album_id, reason } in &shared.refused {
            tracing::warn!(
                folder = %shared.folder.display(),
                stays = shared.stays,
                album_id,
                reason,
                "album folder split refused an album: it stays in a folder another album shares",
            );
        }
    }
    tracing::info!(
        folders = plan.folders.len(),
        albums = plan
            .folders
            .iter()
            .map(|shared| shared.moves.len())
            .sum::<usize>(),
        files = plan
            .folders
            .iter()
            .flat_map(|shared| &shared.moves)
            .map(|each| each.files.len())
            .sum::<usize>(),
        refused = plan
            .folders
            .iter()
            .map(|shared| shared.refused.len())
            .sum::<usize>(),
        "album folder split plan",
    );
}

async fn execute(storage: &Storage, plan: &Plan, at: Timestamp) -> SplitSummary {
    let mut summary = SplitSummary::default();
    for shared in &plan.folders {
        summary.refused += shared.refused.len();
        for each in &shared.moves {
            match split(storage, &plan.roots, each, at).await {
                Ok(()) => summary.moved += each.files.len(),
                Err(reason) => {
                    tracing::warn!(
                        folder = %shared.folder.display(),
                        album_id = each.album_id,
                        reason,
                        "album folder split refused an album: it stays in a folder another album shares",
                    );
                    withdraw(&plan.roots, each).await;
                    summary.refused += 1;
                }
            }
        }
    }
    summary
}

async fn split(
    storage: &Storage,
    roots: &[PathBuf],
    each: &Mover,
    at: Timestamp,
) -> Result<(), &'static str> {
    let staged = staging(each).await?;
    let pending = fs::moves::stage_moves(roots.to_vec(), staged)
        .await
        .map_err(|err| logged(each, &err, "its files could not be placed"))?;
    debug_assert!(pending.is_empty(), "invariant: no move replaces a file");
    let now_recorded = album_files(storage, each.album_id)
        .await
        .map_err(|err| logged(each, &err, "its files could not be read again"))?;
    let unchanged = now_recorded
        .iter()
        .map(|file| (file.id, file.path.as_str()))
        .collect::<BTreeSet<_>>()
        == each.planned();
    if !unchanged {
        return Err("a file of the album was recorded or changed since the plan");
    }
    let mut relocations = Vec::with_capacity(each.files.len());
    let mut settled = Vec::with_capacity(each.files.len());
    for (file, to) in &each.files {
        let size_bytes = landing::file_size(to)
            .await
            .map_err(|err| logged(each, &err, "a new name's size could not be read"))?;
        if size_bytes != file.size_bytes {
            tracing::info!(
                file_id = file.id,
                recorded = file.size_bytes,
                on_disk = size_bytes,
                "album folder split records a moved file's size as it is on disk",
            );
        }
        relocations.push(Relocation {
            file: file.clone(),
            path: to.display().to_string(),
            size_bytes,
        });
        settled.push(CopySettled::Moved {
            from: file.path.clone(),
            to: to.display().to_string(),
        });
    }
    let unit = SettledUnit {
        album_id: each.album_id,
        landed: &[],
        replacements: &[],
        relocations: &relocations,
        reassignments: &[],
        removals: &[],
        settled: &settled,
        monitors_album: false,
        at,
    };
    match storage.track_files().record_settled(&unit).await {
        Ok(true) => {}
        Ok(false) => return Err("a file's row changed since it was read"),
        Err(err) => return Err(logged(each, &err, "its record failed")),
    }
    for (file, to) in &each.files {
        let old = PathBuf::from(&file.path);
        let removed = fs::delete::delete_second_name(roots.to_vec(), old.clone(), to.clone()).await;
        if !matches!(removed, Ok(true)) {
            tracing::warn!(
                album_id = each.album_id,
                name = %old.display(),
                kept = %to.display(),
                error = ?removed.err().map(|err| err.to_string()),
                "album folder split leaves a second name of a file it moved",
            );
        }
    }
    Ok(())
}

// A new name already linking the moving file is one a stopped pass placed,
// finished here; any other file there, or a moving file that is gone or no
// regular file, refuses the album.
async fn staging(each: &Mover) -> Result<Vec<Move>, &'static str> {
    let mut staged = Vec::new();
    for (file, to) in &each.files {
        let from = Path::new(&file.path);
        let source = fs::identity(from)
            .await
            .map_err(|err| logged(each, &err, "a file it moves could not be read"))?
            .filter(|source| source.is_regular_file())
            .ok_or("a file it moves is gone or is no regular file")?;
        match fs::identity(to)
            .await
            .map_err(|err| logged(each, &err, "a new name could not be read"))?
        {
            None => staged.push(Move::new(from.to_path_buf(), to.clone())),
            Some(placed) if placed.same_inode(source) => {}
            Some(_other) => return Err("another file holds a new name"),
        }
    }
    Ok(staged)
}

fn logged(each: &Mover, err: &dyn std::error::Error, reason: &'static str) -> &'static str {
    tracing::warn!(album_id = each.album_id, error = %err, reason, "album folder split met an error");
    reason
}

async fn withdraw(roots: &[PathBuf], each: &Mover) {
    for (file, to) in &each.files {
        if let Err(err) =
            fs::delete::delete_second_name(roots.to_vec(), to.clone(), PathBuf::from(&file.path))
                .await
        {
            tracing::warn!(album_id = each.album_id, name = %to.display(), error = %err, "album folder split could not remove a new name of a refused album");
        }
    }
    let emptied: Vec<EmptiedFolder> = each
        .files
        .iter()
        .filter_map(|(_, to)| to.parent())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|folder| EmptiedFolder::new(folder.to_path_buf(), each.destination.clone()))
        .collect();
    if let Err(err) = fs::prune::prune_empty_folders(roots.to_vec(), emptied).await {
        tracing::warn!(album_id = each.album_id, folder = %each.destination.display(), error = %err, "album folder split could not remove the marked folder of a refused album");
    }
}

#[cfg(test)]
mod test;
