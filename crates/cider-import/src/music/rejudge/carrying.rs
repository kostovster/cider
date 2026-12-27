//! Carrying out one set of a re-judge's plan, all of it or none.

use std::collections::BTreeSet;
use std::error::Error as _;
use std::path::{Path, PathBuf};

use cider_core::{Album, Track, TrackFile};
use cider_storage::{
    AlbumEvent, CopySettled, NewTrackFile, Refile, RejudgedSet, Relocation, Replacement,
    SettledUnit, Storage, StorageError,
};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::fs::delete::Duplicate;
use crate::fs::moves::Move;
use crate::fs::{self, FileOpError};
use crate::place::Destination;
use crate::{landing, reference};

use super::super::folder::AlbumFolder;
use super::super::partial;
use super::super::settling::{self, Naming, TitlePlacement};
use super::super::{payload, tags};
use super::judging::Recorded;
use super::planning::{Action, Planned};

#[derive(Debug, thiserror::Error)]
pub(super) enum Refusal {
    #[error("a file or track changed since the plan")]
    Changed,
    #[error("another file holds the name it takes: {}", .0.display())]
    NameHeld(PathBuf),
    #[error("a file's row could not be read again")]
    ReadRow(#[source] StorageError),
    #[error("the album it lands in could not be read")]
    ReadAlbum(#[source] ImportError),
    #[error("the name it takes could not be read")]
    ReadName(#[source] ImportError),
    #[error("the file's format could not be probed")]
    ProbeFormat(#[source] ImportError),
    #[error("its name aside could not be linked")]
    LinkAside(#[source] FileOpError),
    #[error("a file it moves could not be placed")]
    Place(#[source] FileOpError),
    #[error("a placed file's size could not be read")]
    ReadSize(#[source] ImportError),
    #[error("its record failed")]
    Record(#[source] StorageError),
}

#[derive(Debug, Default)]
pub(super) struct Carried {
    pub moved: usize,
    pub dropped: usize,
    pub replaced: usize,
    pub set_aside: usize,
}

struct Landing<'set> {
    planned: &'set Planned,
    album: &'set Album,
    track: &'set Track,
    scheme: PathBuf,
    // The name its row records first: the scheme's, or the counted name beside
    // it while a file that leaves in the same set holds the scheme's.
    at: PathBuf,
    // Whether a stopped pass already placed its copy there.
    placed_before: bool,
    retag: Option<tags::TitleTags>,
}

impl Landing<'_> {
    fn source(&self) -> &Path {
        Path::new(&self.planned.recorded.file.path)
    }

    fn staged(&self) -> Option<Move> {
        (!self.placed_before).then(|| {
            let each = Move::new(self.source().to_path_buf(), self.at.clone());
            match &self.retag {
                Some(retag) => each.retagged(retag.clone()),
                None => each,
            }
        })
    }
}

struct Aside<'set> {
    recorded: &'set Recorded,
    name: PathBuf,
}

impl Aside<'_> {
    fn old_name(&self) -> &Path {
        Path::new(&self.recorded.file.path)
    }
}

// What the set placed on disk before its transaction, for its undo.
#[derive(Default)]
struct Placed<'set> {
    new_names: Vec<Duplicate>,
    asides: Vec<Aside<'set>>,
}

// A refused set leaves every file and row as it was.
pub(super) async fn carry(
    storage: &Storage,
    roots: &[PathBuf],
    set: &[&Planned],
    at: Timestamp,
) -> Result<Carried, Refusal> {
    unchanged(storage, set).await?;
    let landings = landings(storage, set).await?;
    let mut placed = Placed::default();
    let recorded = match place(roots, set, &landings, &mut placed).await {
        Ok(()) => record(storage, set, &landings, &placed, at).await,
        Err(refusal) => Err(refusal),
    };
    match recorded {
        Ok(()) => {
            finish(storage, roots, set, &landings, placed, at).await;
            Ok(counted(set))
        }
        Err(refusal) => {
            undo(roots, set, &landings, placed).await;
            Err(refusal)
        }
    }
}

async fn unchanged(storage: &Storage, set: &[&Planned]) -> Result<(), Refusal> {
    let rows: Vec<&TrackFile> = set
        .iter()
        .flat_map(|planned| {
            std::iter::once(&planned.recorded.file).chain(match &planned.action {
                Action::Drop { kept, .. } => Some(&kept.file),
                Action::Replace { replaced, .. } => Some(&replaced.file),
                Action::Move { .. }
                | Action::SetAside { .. }
                | Action::Stay { .. }
                | Action::Wait { .. } => None,
            })
        })
        .collect();
    for row in rows {
        let now = storage
            .track_files()
            .by_id(row.id)
            .await
            .map_err(Refusal::ReadRow)?;
        if now.as_ref().is_none_or(|now| !same_row(now, row)) {
            return Err(Refusal::Changed);
        }
    }
    Ok(())
}

fn same_row(now: &TrackFile, planned: &TrackFile) -> bool {
    now.path == planned.path && now.track_id == planned.track_id && now.grab_id == planned.grab_id
}

async fn landings<'set>(
    storage: &Storage,
    set: &[&'set Planned],
) -> Result<Vec<Landing<'set>>, Refusal> {
    let leaving = leaving(set);
    let mut landings = Vec::new();
    for planned in set {
        let (album, track) = match &planned.action {
            Action::Move { to, to_album, .. } => (to_album, to),
            Action::Replace { replaced, .. } => (&replaced.album, &replaced.track),
            Action::Drop { .. }
            | Action::SetAside { .. }
            | Action::Stay { .. }
            | Action::Wait { .. } => continue,
        };
        landings.push(landing(storage, planned, album, track, &leaving).await?);
    }
    Ok(landings)
}

fn leaving<'set>(set: &[&'set Planned]) -> BTreeSet<&'set Path> {
    set.iter()
        .filter(|planned| planned.action.leaves())
        .map(|planned| planned.recorded.file.path.as_str())
        .chain(set.iter().filter_map(|planned| match &planned.action {
            Action::Replace { replaced, .. } => Some(replaced.file.path.as_str()),
            Action::Move { .. }
            | Action::Drop { .. }
            | Action::SetAside { .. }
            | Action::Stay { .. }
            | Action::Wait { .. } => None,
        }))
        .map(Path::new)
        .collect()
}

async fn landing<'set>(
    storage: &Storage,
    planned: &'set Planned,
    album: &'set Album,
    track: &'set Track,
    leaving: &BTreeSet<&Path>,
) -> Result<Landing<'set>, Refusal> {
    let source = Path::new(&planned.recorded.file.path);
    let track_artist = planned.recorded.tags.artist.as_deref();
    let artist = reference::album_artist(storage, album)
        .await
        .map_err(Refusal::ReadAlbum)?;
    let placement = TitlePlacement::read(storage, album, &artist)
        .await
        .map_err(Refusal::ReadAlbum)?;
    let root = reference::root_path(storage, artist.root_folder_id)
        .await
        .map_err(Refusal::ReadAlbum)?;
    let scheme = AlbumFolder::read(storage, album, &artist, &root)
        .await
        .and_then(|folder| {
            folder.destination(
                &placement,
                track,
                &landing::extension_lossy(source),
                track_artist,
            )
        })
        .map_err(Refusal::ReadAlbum)?;
    let at = if leaving.contains(scheme.path()) {
        counted_beside(&scheme)?
    } else {
        scheme.clone()
    };
    let placed_before = placed_before(storage, at.path(), source).await?;
    let retag = placement
        .retag(&Naming::of_the_track(source, track, track_artist))
        .await
        .map_err(Refusal::ProbeFormat)?;
    Ok(Landing {
        planned,
        album,
        track,
        scheme: scheme.path().to_path_buf(),
        at: at.path().to_path_buf(),
        placed_before,
        retag,
    })
}

fn counted_beside(scheme: &Destination) -> Result<Destination, Refusal> {
    scheme
        .named_as(&partial::twin_name(scheme.path()))
        .map_err(|overlong| Refusal::ReadName(landing::too_long(&overlong)))
}

// Whether a stopped pass placed the copy at `name`: no row records it and it
// carries the source's audio. Any other file there refuses the set.
async fn placed_before(storage: &Storage, name: &Path, source: &Path) -> Result<bool, Refusal> {
    let standing = fs::identity(name)
        .await
        .map_err(|err| Refusal::ReadName(err.into()))?;
    if standing.is_none() {
        return Ok(false);
    }
    let recorded = landing::recorded_anywhere(storage, &name.display().to_string())
        .await
        .map_err(Refusal::ReadName)?;
    let ours = !recorded
        && payload::carries_audio_of(name, source)
            .await
            .map_err(|err| Refusal::ReadName(err.into()))?;
    ours.then_some(true)
        .ok_or_else(|| Refusal::NameHeld(name.to_path_buf()))
}

async fn place<'set>(
    roots: &[PathBuf],
    set: &[&'set Planned],
    landings: &[Landing<'_>],
    placed: &mut Placed<'set>,
) -> Result<(), Refusal> {
    for planned in set
        .iter()
        .filter(|planned| matches!(planned.action, Action::SetAside { .. }))
    {
        let recorded = &planned.recorded;
        let name = fs::aside::link_aside(roots.to_vec(), PathBuf::from(&recorded.file.path))
            .await
            .map_err(Refusal::LinkAside)?;
        placed.asides.push(Aside { recorded, name });
    }
    let staged = landings.iter().filter_map(Landing::staged).collect();
    let pending = fs::moves::stage_moves(roots.to_vec(), staged)
        .await
        .map_err(Refusal::Place)?;
    debug_assert!(pending.is_empty(), "invariant: no move replaces a file");
    placed.new_names = landings
        .iter()
        .filter(|landing| !landing.placed_before)
        .map(|landing| Duplicate {
            copy: landing.at.clone(),
            kept: landing.source().to_path_buf(),
        })
        .collect();
    Ok(())
}

async fn record(
    storage: &Storage,
    set: &[&Planned],
    landings: &[Landing<'_>],
    placed: &Placed<'_>,
    at: Timestamp,
) -> Result<(), Refusal> {
    let mut written = Written::default();
    for landing in landings {
        written.landed(landing, at).await?;
    }
    for planned in set {
        written.left(planned);
    }
    for aside in &placed.asides {
        written.set_aside(aside);
    }
    written.tracks.sort_by_key(|track| track.id);
    written.tracks.dedup_by_key(|track| track.id);
    let recorded = storage
        .track_files()
        .record_rejudged(&RejudgedSet {
            refiles: &written.refiles,
            replacements: &written.replacements,
            removals: &written.removals,
            tracks: &written.tracks,
            settled: &written.settled,
            at,
        })
        .await
        .map_err(Refusal::Record)?;
    recorded.then_some(()).ok_or(Refusal::Changed)
}

#[derive(Default)]
struct Written {
    refiles: Vec<Refile>,
    replacements: Vec<Replacement>,
    removals: Vec<TrackFile>,
    tracks: Vec<Track>,
    settled: Vec<AlbumEvent>,
}

impl Written {
    async fn landed(&mut self, landing: &Landing<'_>, at: Timestamp) -> Result<(), Refusal> {
        let file = &landing.planned.recorded.file;
        let path = landing.at.display().to_string();
        let size_bytes = landing::file_size(&landing.at)
            .await
            .map_err(Refusal::ReadSize)?;
        self.tracks.push(landing.track.clone());
        let settled = if let Action::Replace { replaced, .. } = &landing.planned.action {
            self.replacements.push(Replacement {
                replaced: replaced.file.clone(),
                by: NewTrackFile {
                    track_id: landing.track.id,
                    path: path.clone(),
                    size_bytes,
                    quality: file.quality,
                    parsed: file.parsed.clone(),
                    imported_at: at,
                    grab_id: file.grab_id,
                },
            });
            self.removals.push(file.clone());
            CopySettled::Replaced {
                replaced: replaced.file.path.clone(),
                kept: path,
            }
        } else {
            self.refiles.push(Refile {
                file: file.clone(),
                track_id: landing.track.id,
                path: path.clone(),
                size_bytes,
            });
            CopySettled::Moved {
                from: file.path.clone(),
                to: path,
            }
        };
        self.settled.push(AlbumEvent {
            album_id: landing.album.id,
            settled,
        });
        Ok(())
    }

    fn left(&mut self, planned: &Planned) {
        self.tracks.push(planned.recorded.track.clone());
        if let Action::Drop { kept, .. } = &planned.action {
            let file = &planned.recorded.file;
            self.tracks.push(kept.track.clone());
            self.removals.push(file.clone());
            self.settled.push(AlbumEvent {
                album_id: kept.album.id,
                settled: CopySettled::RemovedCopy {
                    copy: file.path.clone(),
                    kept: kept.file.path.clone(),
                },
            });
        }
    }

    fn set_aside(&mut self, aside: &Aside<'_>) {
        let recorded = aside.recorded;
        self.removals.push(recorded.file.clone());
        self.settled.push(AlbumEvent {
            album_id: recorded.album.id,
            settled: CopySettled::SetAside {
                from: recorded.file.path.clone(),
                to: aside.name.display().to_string(),
            },
        });
    }
}

// The names the set placed go again, each only while the file it copies
// stands, and so does a folder made for them.
async fn undo(roots: &[PathBuf], set: &[&Planned], landings: &[Landing<'_>], placed: Placed<'_>) {
    for name in placed.new_names {
        remove_name(roots, name).await;
    }
    for aside in placed.asides {
        remove_link(roots, &aside.name, aside.old_name()).await;
    }
    let made: Vec<PathBuf> = landings.iter().map(|landing| landing.at.clone()).collect();
    prune(roots, set, &made).await;
}

// No landing lies at a name the set leaves, so removing those names takes no
// file a row records; only then is a held scheme name free.
async fn finish(
    storage: &Storage,
    roots: &[PathBuf],
    set: &[&Planned],
    landings: &[Landing<'_>],
    placed: Placed<'_>,
    at: Timestamp,
) {
    let mut gone = Vec::new();
    for aside in placed.asides {
        remove_link(roots, aside.old_name(), &aside.name).await;
        gone.push(aside.old_name().to_path_buf());
    }
    for old in old_names(set, landings) {
        gone.push(old.copy.clone());
        remove_name(roots, old).await;
    }
    for landing in landings
        .iter()
        .filter(|landing| landing.at != landing.scheme)
    {
        if let Err(refusal) = take_scheme_name(storage, roots, landing, at).await {
            tracing::warn!(
                name = %landing.at.display(),
                scheme = %landing.scheme.display(),
                reason = %refusal,
                cause = ?refusal.source().map(ToString::to_string),
                "re-judge left a file recorded under its counted name",
            );
        }
    }
    prune(roots, set, &gone).await;
}

fn old_names(set: &[&Planned], landings: &[Landing<'_>]) -> Vec<Duplicate> {
    let landed = landings.iter().flat_map(|landing| {
        let replaced = match &landing.planned.action {
            Action::Replace { replaced, .. } => Some(PathBuf::from(&replaced.file.path)),
            _ => None,
        };
        std::iter::once(landing.source().to_path_buf())
            .chain(replaced)
            .map(|copy| Duplicate {
                copy,
                kept: landing.at.clone(),
            })
    });
    let dropped = set.iter().filter_map(|planned| match &planned.action {
        Action::Drop { kept, .. } => Some(Duplicate {
            copy: PathBuf::from(&planned.recorded.file.path),
            kept: PathBuf::from(&kept.file.path),
        }),
        _ => None,
    });
    landed.chain(dropped).collect()
}

// Linked there, recorded there, and only then off its counted name, so its row
// names a file holding its audio at every step.
async fn take_scheme_name(
    storage: &Storage,
    roots: &[PathBuf],
    landing: &Landing<'_>,
    at: Timestamp,
) -> Result<(), Refusal> {
    let counted = landing.at.display().to_string();
    let file = storage
        .track_files()
        .by_path(&counted)
        .await
        .map_err(Refusal::ReadRow)?
        .ok_or(Refusal::Changed)?;
    let pending = fs::moves::stage_moves(
        roots.to_vec(),
        vec![Move::new(landing.at.clone(), landing.scheme.clone())],
    )
    .await
    .map_err(Refusal::Place)?;
    debug_assert!(pending.is_empty(), "invariant: the move replaces no file");
    let path = landing.scheme.display().to_string();
    let recorded = storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id: landing.album.id,
            landed: &[],
            replacements: &[],
            relocations: &[Relocation {
                size_bytes: file.size_bytes,
                file,
                path: path.clone(),
            }],
            reassignments: &[],
            removals: &[],
            settled: &[CopySettled::Moved {
                from: counted,
                to: path,
            }],
            monitors_album: false,
            at,
        })
        .await
        .map_err(Refusal::Record)
        .and_then(|recorded| recorded.then_some(()).ok_or(Refusal::Changed));
    match &recorded {
        Ok(()) => remove_link(roots, &landing.at, &landing.scheme).await,
        Err(_unrecorded) => remove_link(roots, &landing.scheme, &landing.at).await,
    }
    recorded
}

async fn prune(roots: &[PathBuf], set: &[&Planned], gone: &[PathBuf]) {
    if let Some(first) = set.first() {
        settling::prune_empty(first.recorded.album.id, roots, gone).await;
    }
}

async fn remove_name(roots: &[PathBuf], name: Duplicate) {
    let copy = name.copy.clone();
    let removed = fs::delete::delete_copy_within_roots(roots.to_vec(), name).await;
    warn_if_left(&copy, removed);
}

async fn remove_link(roots: &[PathBuf], name: &Path, kept: &Path) {
    let removed =
        fs::delete::delete_second_name(roots.to_vec(), name.to_path_buf(), kept.to_path_buf())
            .await;
    warn_if_left(name, removed);
}

fn warn_if_left(name: &Path, removed: Result<bool, FileOpError>) {
    match removed {
        Ok(true) => {}
        outcome => tracing::warn!(
            name = %name.display(),
            error = ?outcome.err().map(|err| err.to_string()),
            "re-judge left a second name of a file it carried",
        ),
    }
}

fn counted(set: &[&Planned]) -> Carried {
    set.iter().fold(Carried::default(), |mut carried, planned| {
        match planned.action {
            Action::Move { .. } => carried.moved += 1,
            Action::Drop { .. } => carried.dropped += 1,
            Action::Replace { .. } => carried.replaced += 1,
            Action::SetAside { .. } => carried.set_aside += 1,
            Action::Stay { .. } | Action::Wait { .. } => {}
        }
        carried
    })
}
