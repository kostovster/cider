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

use crate::fs::{self, EmptiedFolder, Move};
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
    let pending = fs::stage_moves(roots.to_vec(), staged)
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
        let removed = fs::delete_second_name(roots.to_vec(), old.clone(), to.clone()).await;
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
            fs::delete_second_name(roots.to_vec(), to.clone(), PathBuf::from(&file.path)).await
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
    if let Err(err) = fs::prune_empty_folders(roots.to_vec(), emptied).await {
        tracing::warn!(album_id = each.album_id, folder = %each.destination.display(), error = %err, "album folder split could not remove the marked folder of a refused album");
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use cider_core::{MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType};
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, NewTrackFile, Storage,
    };
    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::{SplitSummary, run};
    use crate::AdoptionLock;

    const ALBUM_RG: &str = "eab4437c-b427-35ed-8cc6-60d364038b2f";
    const SINGLE_RG: &str = "7a44cb00-8637-3545-ac71-627055754c71";
    const OTHER_SINGLE_RG: &str = "dc93da0a-9d11-434b-9aa3-52d5a1aac581";
    const FOLDER: &str = "Phuturistix/Feel It Out (2003)";

    struct Library {
        _dir: TempDir,
        root: PathBuf,
        artist_id: i64,
    }

    struct Seeded {
        album_id: i64,
        tracks: Vec<i64>,
    }

    impl Library {
        fn path(&self, below: &str) -> PathBuf {
            self.root.join(below)
        }
    }

    // 2003-01-01T00:00:00Z.
    fn in_2003() -> Timestamp {
        at(1_041_379_200)
    }

    async fn library(storage: &Storage) -> Library {
        let dir = TempDir::new().expect("library");
        let root = dir.path().to_path_buf();
        let root_row = storage
            .root_folders()
            .create(&NewRootFolder {
                path: root.display().to_string(),
                media_type: MediaType::Music,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Lossless".to_owned(),
                    media_type: MediaType::Music,
                    allowed: BTreeSet::from([QualityTier::Flac]),
                    preferred_order: vec![QualityTier::Flac],
                    upgrade_allowed: false,
                    cutoff: QualityTier::Flac,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let metadata_profile_id = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")[0]
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: None,
                name: "Phuturistix".to_owned(),
                sort_name: "Phuturistix".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id,
                quality_profile_id: profile.id,
                root_folder_id: root_row.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("artist");
        Library {
            _dir: dir,
            root,
            artist_id: artist.id,
        }
    }

    async fn seed(
        storage: &Storage,
        library: &Library,
        release_type: ReleaseType,
        mb_id: Option<&str>,
        files: &[(u16, &str)],
    ) -> Seeded {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: library.artist_id,
                mb_id: mb_id.map(|id| MbId::try_from(id).expect("mbid")),
                title: "Feel It Out".to_owned(),
                release_type,
                released_at: Some(in_2003()),
                monitored: true,
            })
            .await
            .expect("album");
        let mut tracks = Vec::with_capacity(files.len());
        for &(number, below) in files {
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("Track {number}"),
                    duration_ms: None,
                })
                .await
                .expect("track");
            record(storage, track.id, &library.path(below)).await;
            tracks.push(track.id);
        }
        Seeded {
            album_id: album.id,
            tracks,
        }
    }

    fn bytes_of(path: &Path) -> Vec<u8> {
        format!("audio of {}", path.display()).into_bytes()
    }

    async fn record(storage: &Storage, track_id: i64, path: &Path) {
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        std::fs::write(path, bytes_of(path)).expect("write");
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id,
                path: path.display().to_string(),
                size_bytes: u64::try_from(bytes_of(path).len()).expect("size"),
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(2),
                grab_id: None,
            })
            .await
            .expect("record");
    }

    async fn album_and_single(storage: &Storage, library: &Library) -> (Seeded, Seeded) {
        let album = seed(
            storage,
            library,
            ReleaseType::Album,
            Some(ALBUM_RG),
            &[
                (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
                (2, "Phuturistix/Feel It Out (2003)/03 - Beautiful.flac"),
                (3, "Phuturistix/Feel It Out (2003)/04 - Cohiba.flac"),
            ],
        )
        .await;
        let single = seed(
            storage,
            library,
            ReleaseType::Single,
            Some(SINGLE_RG),
            &[(
                2,
                "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
            )],
        )
        .await;
        (album, single)
    }

    async fn split(storage: &Storage) -> SplitSummary {
        run(storage, &[], &AdoptionLock::default(), at(9_000)).await
    }

    async fn recorded(storage: &Storage, track_id: i64) -> Vec<String> {
        storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files")
            .into_iter()
            .map(|file| file.path)
            .collect()
    }

    fn names_in(folder: &Path) -> BTreeSet<String> {
        std::fs::read_dir(folder).map_or_else(
            |_| BTreeSet::new(),
            |entries| {
                entries
                    .map(|entry| {
                        entry
                            .expect("entry")
                            .file_name()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect()
            },
        )
    }

    fn summary(moved: usize, refused: usize) -> SplitSummary {
        SplitSummary { moved, refused }
    }

    async fn moved_events(storage: &Storage) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_event WHERE kind = 'copy_settled' AND reason = 'moved'",
        )
        .fetch_one(storage.pool().read())
        .await
        .expect("events")
    }

    #[tokio::test]
    async fn the_album_with_fewer_files_moves_into_its_own_marked_folder() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (album, single) = album_and_single(&storage, &library).await;
        let shared = library.path(FOLDER);
        let before = names_in(&shared);
        let moved = library
            .path("Phuturistix/Feel It Out (2003) [Single]/02 - Feel It Out (Daluq mix).flac");

        assert_eq!(summary(1, 0), split(&storage).await);

        assert_eq!(
            Some(bytes_of(&shared.join("02 - Feel It Out (Daluq mix).flac"))),
            std::fs::read(&moved).ok(),
            "the single's file is in its own folder",
        );
        assert_eq!(
            vec![moved.display().to_string()],
            recorded(&storage, single.tracks[0]).await,
        );
        let mut stays = before;
        stays.remove("02 - Feel It Out (Daluq mix).flac");
        assert_eq!(
            stays,
            names_in(&shared),
            "the album's files stay where they were"
        );
        for &track in &album.tracks {
            assert!(
                recorded(&storage, track).await[0].starts_with(&shared.display().to_string()),
                "the album's rows stay",
            );
        }
        assert_eq!(1, moved_events(&storage).await, "one moved event");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_second_run_moves_nothing() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        album_and_single(&storage, &library).await;
        split(&storage).await;

        assert_eq!(summary(0, 0), split(&storage).await);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_tie_keeps_the_older_album_and_a_same_type_pair_marks_the_release_group() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let older = seed(
            &storage,
            &library,
            ReleaseType::Single,
            Some(SINGLE_RG),
            &[
                (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
                (
                    2,
                    "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
                ),
            ],
        )
        .await;
        let newer = seed(
            &storage,
            &library,
            ReleaseType::Single,
            Some(OTHER_SINGLE_RG),
            &[
                (
                    1,
                    "Phuturistix/Feel It Out (2003)/01 - Feel It Out (Edit).flac",
                ),
                (
                    2,
                    "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Dub).flac",
                ),
            ],
        )
        .await;

        assert_eq!(summary(2, 0), split(&storage).await);

        assert_eq!(
            (
                vec![library.path(FOLDER).join("01 - Feel It Out.flac").display().to_string()],
                vec![
                    library
                        .path("Phuturistix/Feel It Out (2003) [Single dc93da0a]/01 - Feel It Out (Edit).flac")
                        .display()
                        .to_string()
                ],
            ),
            (
                recorded(&storage, older.tracks[0]).await,
                recorded(&storage, newer.tracks[0]).await,
            ),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_same_type_pair_with_no_release_group_is_refused() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        seed(
            &storage,
            &library,
            ReleaseType::Single,
            None,
            &[
                (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
                (
                    2,
                    "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
                ),
            ],
        )
        .await;
        let newer = seed(
            &storage,
            &library,
            ReleaseType::Single,
            None,
            &[(
                1,
                "Phuturistix/Feel It Out (2003)/01 - Feel It Out (Edit).flac",
            )],
        )
        .await;

        assert_eq!(summary(0, 1), split(&storage).await);

        assert_eq!(
            vec![
                library
                    .path(FOLDER)
                    .join("01 - Feel It Out (Edit).flac")
                    .display()
                    .to_string()
            ],
            recorded(&storage, newer.tracks[0]).await,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_moving_album_with_no_release_group_beside_one_of_its_type_is_refused() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        seed(
            &storage,
            &library,
            ReleaseType::Single,
            Some(SINGLE_RG),
            &[
                (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
                (
                    2,
                    "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
                ),
            ],
        )
        .await;
        let newer = seed(
            &storage,
            &library,
            ReleaseType::Single,
            None,
            &[(
                1,
                "Phuturistix/Feel It Out (2003)/01 - Feel It Out (Edit).flac",
            )],
        )
        .await;

        assert_eq!(summary(0, 1), split(&storage).await);

        assert_eq!(
            vec![
                library
                    .path(FOLDER)
                    .join("01 - Feel It Out (Edit).flac")
                    .display()
                    .to_string()
            ],
            recorded(&storage, newer.tracks[0]).await,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_whose_new_name_another_file_holds_is_refused_and_that_file_kept() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        let foreign = library
            .path("Phuturistix/Feel It Out (2003) [Single]/02 - Feel It Out (Daluq mix).flac");
        std::fs::create_dir_all(foreign.parent().expect("folder")).expect("mkdir");
        std::fs::write(&foreign, b"another file").expect("write");

        assert_eq!(summary(0, 1), split(&storage).await);

        assert_eq!(
            (
                Some(b"another file".to_vec()),
                vec![
                    library
                        .path(FOLDER)
                        .join("02 - Feel It Out (Daluq mix).flac")
                        .display()
                        .to_string()
                ],
            ),
            (
                std::fs::read(&foreign).ok(),
                recorded(&storage, single.tracks[0]).await,
            ),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_new_name_a_stopped_pass_linked_finishes_the_move() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        let old = library
            .path(FOLDER)
            .join("02 - Feel It Out (Daluq mix).flac");
        let new = library
            .path("Phuturistix/Feel It Out (2003) [Single]/02 - Feel It Out (Daluq mix).flac");
        std::fs::create_dir_all(new.parent().expect("folder")).expect("mkdir");
        std::fs::hard_link(&old, &new).expect("placed by a stopped pass");

        assert_eq!(summary(1, 0), split(&storage).await);

        assert_eq!(
            (false, vec![new.display().to_string()]),
            (old.exists(), recorded(&storage, single.tracks[0]).await),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_recorded_size_disagreeing_with_disk_still_moves_and_records_the_size_on_disk() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        sqlx::query("UPDATE track_files SET size_bytes = size_bytes + 7 WHERE track_id = ?1")
            .bind(single.tracks[0])
            .execute(storage.pool().write())
            .await
            .expect("size");

        assert_eq!(summary(1, 0), split(&storage).await);

        let file = storage
            .track_files()
            .by_track(single.tracks[0])
            .await
            .expect("files")
            .remove(0);
        assert_eq!(
            std::fs::metadata(&file.path).expect("moved").len(),
            file.size_bytes,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_symlinked_file_refuses_its_album() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        let old = library
            .path(FOLDER)
            .join("02 - Feel It Out (Daluq mix).flac");
        let elsewhere = library.path("elsewhere.flac");
        std::fs::rename(&old, &elsewhere).expect("move away");
        std::os::unix::fs::symlink(&elsewhere, &old).expect("symlink");

        assert_eq!(summary(0, 1), split(&storage).await);

        assert_eq!(
            vec![old.display().to_string()],
            recorded(&storage, single.tracks[0]).await,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_holding_a_file_outside_the_shared_folder_is_refused() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: single.album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 3,
                title: "Elsewhere".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        record(
            &storage,
            track.id,
            &library.path("Phuturistix/Feel It Out/03 - Elsewhere.flac"),
        )
        .await;

        assert_eq!(summary(0, 1), split(&storage).await);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_record_leaves_no_new_name() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        sqlx::query(
            "CREATE TRIGGER refuse_move BEFORE UPDATE ON track_files \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("trigger");

        assert_eq!(summary(0, 1), split(&storage).await);

        assert_eq!(
            (
                false,
                vec![
                    library
                        .path(FOLDER)
                        .join("02 - Feel It Out (Daluq mix).flac")
                        .display()
                        .to_string()
                ],
            ),
            (
                library
                    .path("Phuturistix/Feel It Out (2003) [Single]")
                    .exists(),
                recorded(&storage, single.tracks[0]).await,
            ),
            "no new name and no marked folder are left",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_file_landing_on_the_moving_album_during_the_pass_refuses_it_until_the_next() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        let planned = super::plan(&storage).await.expect("plan");
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: single.album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Feel It Out".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        let landed = library.path(FOLDER).join("01 - Feel It Out (Single).flac");
        record(&storage, track.id, &landed).await;

        let refused = super::execute(&storage, &planned, at(9_000)).await;
        let unmoved = recorded(&storage, single.tracks[0]).await;
        let next = split(&storage).await;

        assert_eq!(
            (
                summary(0, 1),
                vec![
                    library
                        .path(FOLDER)
                        .join("02 - Feel It Out (Daluq mix).flac")
                        .display()
                        .to_string()
                ],
                summary(2, 0),
                vec![
                    library
                        .path(
                            "Phuturistix/Feel It Out (2003) [Single]/01 - Feel It Out (Single).flac"
                        )
                        .display()
                        .to_string()
                ],
            ),
            (refused, unmoved, next, recorded(&storage, track.id).await),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_artist_folder_leading_out_of_the_root_refuses_its_album_and_another_moves() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        album_and_single(&storage, &library).await;
        let outside = TempDir::new().expect("outside");
        let other = storage
            .artists()
            .create(&NewArtist {
                mb_id: None,
                name: "Caribou".to_owned(),
                sort_name: "Caribou".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id: storage.metadata_profiles().list().await.expect("profiles")[0]
                    .id,
                quality_profile_id: storage
                    .artists()
                    .by_id(library.artist_id)
                    .await
                    .expect("artist reads")
                    .expect("artist")
                    .quality_profile_id,
                root_folder_id: storage.root_folders().list().await.expect("roots")[0].id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("artist");
        std::os::unix::fs::symlink(outside.path(), library.path("Caribou")).expect("symlink");
        let elsewhere = Library {
            _dir: TempDir::new().expect("unused"),
            root: library.root.clone(),
            artist_id: other.id,
        };
        seed(
            &storage,
            &elsewhere,
            ReleaseType::Album,
            Some("224850e8-6a9d-4351-8401-1ec2d3585219"),
            &[
                (1, "Caribou/Feel It Out (2003)/01 - Honey.flac"),
                (2, "Caribou/Feel It Out (2003)/02 - Volume.flac"),
            ],
        )
        .await;
        seed(
            &storage,
            &elsewhere,
            ReleaseType::Single,
            Some("262955df-6d4f-4b6b-9945-d244fc48c075"),
            &[(1, "Caribou/Feel It Out (2003)/01 - Honey (Edit).flac")],
        )
        .await;

        assert_eq!(summary(1, 1), split(&storage).await);
        storage.close().await;
    }
}
