use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use cider_core::{Album, Artist, AudioFormat, FileTitle, QualityTier, SlotTitle, Track, TrackFile};
use cider_download::QueueItem;
use cider_storage::Storage;
use jiff::Timestamp;

use crate::error::ImportError;
use crate::fs::{self, FileOpError};
use crate::landing;
use crate::place::{self, Destination, Origin, Placed, Placement};
use crate::reference;

use super::parse::{self, MusicTags};
use super::partial::{self, TookTrack};
use super::settling::{Naming, TitlePlacement};
use super::{
    AS_WRITTEN, AlbumContext, AlbumFolder, Landing, MusicImportOutcome, MusicImportPipeline,
    arrival, tags,
};

// What the naming scheme writes between a track file name's number, its
// compilation artist and its title.
const NAME_SEPARATOR: &str = " - ";

// The artist credit of a copy named with no artist, the shape every credit of
// a compilation's name fills.
const UNCREDITED: &str = "";

/// An item grab's completed download as its import reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemHint {
    pub album_id: i64,
    pub grab_id: i64,
    pub covered: Vec<CoveredTrack>,
}

/// A track an item grab covers and the file the grab selected for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoveredTrack {
    pub track_id: i64,
    /// The file's path relative to the download's content path; a download
    /// whose content path is a file brings that file, whatever its name.
    pub file: String,
}

/// The import that would land a copy, which decides the files that keep its
/// name from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameRule {
    /// An item grab's: a file a row records or whose stream reads.
    Item,
    /// An album grab's: any file.
    Album,
}

/// Where an import would land a copy of each track of one album, and the
/// files holding those names.
pub struct CopyNames<'album> {
    storage: Storage,
    placement: TitlePlacement<'album>,
    folder: AlbumFolder,
    rule: NameRule,
}

impl<'album> CopyNames<'album> {
    /// The names of `album`'s copies, credited to its `artist`, held by
    /// `rule`.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails or the artist's root folder is gone.
    pub async fn read(
        storage: &Storage,
        album: &'album Album,
        artist: &'album Artist,
        rule: NameRule,
    ) -> Result<Self, ImportError> {
        let root = reference::root_path(storage, artist.root_folder_id).await?;
        Ok(Self {
            storage: storage.clone(),
            placement: TitlePlacement::read(storage, album, artist).await?,
            folder: AlbumFolder::read(storage, album, artist, &root).await?,
            rule,
        })
    }

    /// The file holding, by the names' rule, the name the import would land
    /// a copy of `track` in `extension` at, on a Various Artists album under
    /// any artist credit.
    ///
    /// # Errors
    /// [`ImportError`] when the folder cannot be listed or named, or storage
    /// fails.
    pub async fn holder(
        &self,
        track: &Track,
        extension: &str,
    ) -> Result<Option<PathBuf>, ImportError> {
        let uncredited =
            self.folder
                .destination(&self.placement, track, extension, Some(UNCREDITED))?;
        let named: Vec<PathBuf> = audio_files_in(uncredited.home())
            .await?
            .into_iter()
            .filter(|file| self.names(track, extension, file, uncredited.path()))
            .collect();
        let mut holder = None;
        for file in named {
            if holder.is_none() && self.holds_its_name(&file).await? {
                holder = Some(file);
            }
        }
        Ok(holder)
    }

    fn names(&self, track: &Track, extension: &str, file: &Path, uncredited: &Path) -> bool {
        self.folder
            .destination(
                &self.placement,
                track,
                extension,
                credited_artist(file, uncredited),
            )
            .is_ok_and(|named| named.path() == file)
    }

    // The album import refuses any file at its destination but one holding the
    // download's own bytes, which no copy shows before its download.
    async fn holds_its_name(&self, file: &Path) -> Result<bool, ImportError> {
        Ok(match self.rule {
            NameRule::Album => true,
            NameRule::Item => {
                landing::recorded_anywhere(&self.storage, &file.display().to_string()).await?
                    || !stream_unreadable(file).await?
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemClaim {
    Recording,
    Title,
}

enum Selected {
    Audio(PathBuf),
    Unusable(String),
}

struct ItemFile<'a> {
    pipeline: &'a MusicImportPipeline<'a>,
    album: &'a Album,
    context: &'a AlbumContext,
    placement: &'a TitlePlacement<'a>,
    source: &'a Path,
    grab_id: i64,
    now: Timestamp,
}

impl ItemFile<'_> {
    async fn land(&self, track_id: i64) -> Result<MusicImportOutcome, ImportError> {
        let track = self
            .pipeline
            .storage
            .tracks()
            .by_id(track_id)
            .await?
            .filter(|track| track.album_id == self.album.id);
        let tags = parse::read_tags(self.source).await?;
        let retaggable = tags::retaggable(self.source).await?;
        let claimed = track.and_then(|track| {
            claim_of(&track, &tags, self.context.compilation())
                .filter(|_claim| retaggable)
                .map(|claim| (track, claim))
        });
        match claimed {
            Some((track, claim)) => self.land_claimed(&track, &tags, claim).await,
            None => Ok(self.unclaimed()),
        }
    }

    async fn land_claimed(
        &self,
        track: &Track,
        tags: &MusicTags,
        claim: ItemClaim,
    ) -> Result<MusicImportOutcome, ImportError> {
        let naming = Naming::of_item(
            self.source,
            track,
            tags.artist.as_deref(),
            title_agrees_as_written(tags, track),
            claim == ItemClaim::Recording,
        );
        let landing = Landing {
            album: self.album,
            track,
            tags,
            source: self.source,
            grab_id: Some(self.grab_id),
            now: self.now,
        };
        let _turn = self.pipeline.adoptions.turn().await;
        if self.pipeline.holds_a_file(track.id).await? {
            arrival::replace_with_item(
                self.pipeline.storage,
                &landing,
                &self.context.artist,
                self.context.compilation(),
                &naming,
            )
            .await
            .map(|replaced| replaced.unwrap_or_else(|| landing.onto_a_held_track()))
        } else {
            self.place(&landing, &naming).await
        }
    }

    async fn place(
        &self,
        landing: &Landing<'_>,
        naming: &Naming<'_>,
    ) -> Result<MusicImportOutcome, ImportError> {
        let folder = AlbumFolder::read(
            self.pipeline.storage,
            self.album,
            &self.context.artist,
            &self.context.root,
        )
        .await?;
        let destination = folder.destination(
            self.placement,
            landing.track,
            &landing::extension_lossy(self.source),
            landing.tags.artist.as_deref(),
        )?;
        match self
            .place_at(landing, naming, &destination, &folder.roots)
            .await?
        {
            Arrival::Landed(copy) => Ok(self.imported(landing, &copy)),
            Arrival::Taken => {
                self.taken_name(landing, naming, &destination, &folder.roots)
                    .await
            }
            Arrival::Unchecked => Ok(self.unclaimed()),
        }
    }

    async fn place_at(
        &self,
        landing: &Landing<'_>,
        naming: &Naming<'_>,
        destination: &Destination,
        roots: &[PathBuf],
    ) -> Result<Arrival, ImportError> {
        let placement = Placement::new(
            Origin::Download {
                source: self.source.to_path_buf(),
                grab_id: Some(self.grab_id),
                track_id: landing.track.id,
            },
            destination.clone(),
            landing.tags.quality.unwrap_or(QualityTier::Unknown),
        )
        .retagged(self.placement.tags(naming));
        match place::place_one(self.pipeline.storage, roots.to_vec(), placement, self.now).await {
            Ok(Placed::Landed { path, size_bytes }) => {
                Ok(Arrival::Landed(PlacedCopy { path, size_bytes }))
            }
            Ok(Placed::RowChanged) => {
                unreachable!("invariant: a download's placement records a new row")
            }
            Err(ImportError::File(FileOpError::DestinationExists { .. })) => Ok(Arrival::Taken),
            Err(ImportError::File(err @ FileOpError::Retag { .. })) => {
                tracing::warn!(source = %self.source.display(), error = %err, "an item file stays in its download: its retag could not be checked");
                Ok(Arrival::Unchecked)
            }
            Err(err) => Err(err),
        }
    }

    // A pass that stopped between the move and the row write left its copy at
    // the name; an unrecorded file whose stream does not read gives the name
    // up; any other file keeps it.
    async fn taken_name(
        &self,
        landing: &Landing<'_>,
        naming: &Naming<'_>,
        destination: &Destination,
        roots: &[PathBuf],
    ) -> Result<MusicImportOutcome, ImportError> {
        let at = destination.path();
        let unrecorded =
            !landing::recorded_anywhere(self.pipeline.storage, &at.display().to_string()).await?;
        if unrecorded && tags::carries_audio_of(at, self.source).await? {
            self.record_placed(landing, at).await
        } else if unrecorded && stream_unreadable(at).await? {
            self.beside_unreadable(landing, naming, destination, roots)
                .await
        } else {
            tracing::warn!(source = %self.source.display(), destination = %at.display(), "an item file stays in its download: another file holds its name in the album's folder");
            Ok(self.conflict(at))
        }
    }

    // Never an overwrite: the copy is recorded under the unreadable file's
    // twin name first, the unreadable file then goes as its partial, and only
    // then does the copy take the name.
    async fn beside_unreadable(
        &self,
        landing: &Landing<'_>,
        naming: &Naming<'_>,
        unreadable: &Destination,
        roots: &[PathBuf],
    ) -> Result<MusicImportOutcome, ImportError> {
        let twin = unreadable
            .named_as(&partial::twin_name(unreadable.path()))
            .map_err(|overlong| landing::too_long(&overlong))?;
        match self.place_at(landing, naming, &twin, roots).await? {
            Arrival::Landed(copy) => {
                let partials = [unreadable.path().to_path_buf()];
                let took = [TookTrack::recorded(copy.path.clone(), self.album.id)];
                if let Err(err) =
                    partial::drop_partials(self.pipeline.storage, &partials, &took, self.now).await
                {
                    tracing::warn!(partial = %unreadable.path().display(), error = %err, "an unreadable file an item copy landed beside may still be on disk, its delete unrecorded");
                }
                let copy = self.take_name(landing, copy, unreadable, roots).await;
                Ok(self.imported(landing, &copy))
            }
            Arrival::Taken => {
                tracing::warn!(source = %self.source.display(), destination = %twin.path().display(), "an item file stays in its download: another file holds the name beside an unreadable one");
                Ok(self.conflict(unreadable.path()))
            }
            Arrival::Unchecked => Ok(self.unclaimed()),
        }
    }

    // A copy that cannot take the name stays recorded where it landed.
    async fn take_name(
        &self,
        landing: &Landing<'_>,
        copy: PlacedCopy,
        name: &Destination,
        roots: &[PathBuf],
    ) -> PlacedCopy {
        match self
            .pipeline
            .storage
            .track_files()
            .by_path(&copy.path.display().to_string())
            .await
        {
            Ok(Some(row)) => self.move_onto(landing, row, copy, name, roots).await,
            Ok(None) => copy,
            Err(err) => {
                tracing::warn!(path = %copy.path.display(), name = %name.path().display(), error = %err, "an item copy keeps the name it landed under");
                copy
            }
        }
    }

    async fn move_onto(
        &self,
        landing: &Landing<'_>,
        row: TrackFile,
        copy: PlacedCopy,
        name: &Destination,
        roots: &[PathBuf],
    ) -> PlacedCopy {
        let placement = Placement::new(
            Origin::Library(row),
            name.clone(),
            landing.tags.quality.unwrap_or(QualityTier::Unknown),
        );
        match place::place_one(self.pipeline.storage, roots.to_vec(), placement, self.now).await {
            Ok(Placed::Landed { path, size_bytes }) => PlacedCopy { path, size_bytes },
            Ok(Placed::RowChanged) => copy,
            Err(err) => {
                tracing::warn!(path = %copy.path.display(), name = %name.path().display(), error = %err, "an item copy keeps the name it landed under");
                copy
            }
        }
    }

    fn imported(&self, landing: &Landing<'_>, copy: &PlacedCopy) -> MusicImportOutcome {
        MusicImportOutcome::Imported {
            album_id: self.album.id,
            landed: landing.landed(&copy.path, copy.size_bytes, self.context.compilation()),
        }
    }

    fn conflict(&self, destination: &Path) -> MusicImportOutcome {
        MusicImportOutcome::Conflict {
            album_id: self.album.id,
            source: self.source.display().to_string(),
            destination: destination.display().to_string(),
        }
    }

    async fn record_placed(
        &self,
        landing: &Landing<'_>,
        destination: &Path,
    ) -> Result<MusicImportOutcome, ImportError> {
        let size_bytes = landing::file_size(destination).await?;
        self.pipeline
            .storage
            .track_files()
            .record_landed(&[landing.recorded(destination, size_bytes)], None)
            .await?;
        Ok(self.imported(
            landing,
            &PlacedCopy {
                path: destination.to_path_buf(),
                size_bytes,
            },
        ))
    }

    fn unclaimed(&self) -> MusicImportOutcome {
        MusicImportOutcome::NoTrackMatch {
            source: self.source.display().to_string(),
        }
    }
}

enum Arrival {
    Landed(PlacedCopy),
    Taken,
    Unchecked,
}

struct PlacedCopy {
    path: PathBuf,
    size_bytes: u64,
}

pub(super) async fn import(
    pipeline: &MusicImportPipeline<'_>,
    item: &QueueItem,
    hint: &ItemHint,
    now: Timestamp,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    let album = reference::album(pipeline.storage, hint.album_id).await?;
    let mut selected = Vec::with_capacity(hint.covered.len());
    for covered in &hint.covered {
        selected.push(select(&item.content_path, &covered.file).await?);
    }
    if selected
        .iter()
        .all(|selected| matches!(selected, Selected::Unusable(_)))
    {
        Err(ImportError::NoMediaFile {
            save_path: item.content_path.display().to_string(),
        })
    } else {
        land_selected(pipeline, &album, hint, selected, now).await
    }
}

async fn land_selected(
    pipeline: &MusicImportPipeline<'_>,
    album: &Album,
    hint: &ItemHint,
    selected: Vec<Selected>,
    now: Timestamp,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    let context = pipeline.album_context(album).await?;
    let placement = TitlePlacement::read(pipeline.storage, album, &context.artist).await?;
    let mut outcomes = Vec::with_capacity(selected.len());
    for (covered, selected) in hint.covered.iter().zip(selected) {
        outcomes.push(match selected {
            Selected::Audio(source) => {
                let item = ItemFile {
                    pipeline,
                    album,
                    context: &context,
                    placement: &placement,
                    source: &source,
                    grab_id: hint.grab_id,
                    now,
                };
                item.land(covered.track_id).await?
            }
            Selected::Unusable(source) => MusicImportOutcome::NoTrackMatch { source },
        });
    }
    pipeline.emit_album_events(&outcomes, now).await?;
    Ok(outcomes)
}

// A Various Artists album's track is claimed by its recording id alone: its
// title, with no artist to read beside it, matches another performer's song.
fn claim_of(track: &Track, tags: &MusicTags, compilation: bool) -> Option<ItemClaim> {
    let another_version = tags
        .title
        .as_deref()
        .is_some_and(|title| cider_core::names_a_version_beyond(title, &track.title));
    let same_length = super::length_matches(tags.duration, track);
    let same_recording = tags.recording_mbid.is_some() && tags.recording_mbid == track.mb_id;
    let claim = if same_recording {
        (same_length != Some(false)).then_some(ItemClaim::Recording)
    } else {
        (!compilation && same_length == Some(true) && title_agrees_as_written(tags, track))
            .then_some(ItemClaim::Title)
    };
    claim.filter(|_claim| !another_version)
}

fn title_agrees_as_written(tags: &MusicTags, track: &Track) -> bool {
    tags.title
        .as_deref()
        .and_then(|title| FileTitle::new(title, None))
        .is_some_and(|title| {
            title.decorations_to_agree(&SlotTitle::new(&track.title)) == Some(AS_WRITTEN)
        })
}

// The artist `file`'s name credits between the number and the title the
// `uncredited` name gives; the name the import computes for that artist
// decides whether the file is the track's.
fn credited_artist<'file>(file: &'file Path, uncredited: &Path) -> Option<&'file str> {
    let (number, rest) = uncredited
        .file_name()?
        .to_str()?
        .split_once(NAME_SEPARATOR)?;
    file.file_name()?
        .to_str()?
        .strip_prefix(number)?
        .strip_prefix(NAME_SEPARATOR)?
        .strip_suffix(rest)?
        .strip_suffix(NAME_SEPARATOR)
}

async fn stream_unreadable(path: &Path) -> Result<bool, ImportError> {
    Ok(parse::unreadable(path, &parse::read_tags(path).await?))
}

async fn audio_files_in(folder: &Path) -> Result<Vec<PathBuf>, ImportError> {
    let listed = folder.to_path_buf();
    fs::blocking(folder, move || audio_files_in_blocking(&listed)).await
}

// A folder not made yet holds no file.
fn audio_files_in_blocking(folder: &Path) -> Result<Vec<PathBuf>, ImportError> {
    match std::fs::read_dir(folder) {
        Ok(entries) => entries
            .map(|entry| {
                let entry = entry.map_err(|source| FileOpError::from_io(folder, source))?;
                let path = entry.path();
                let audio = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(AudioFormat::of_file_name)
                    .is_some();
                let file = entry
                    .file_type()
                    .map_err(|source| FileOpError::from_io(&path, source))?
                    .is_file();
                Ok((audio && file).then_some(path))
            })
            .filter_map(Result::transpose)
            .collect::<Result<Vec<PathBuf>, ImportError>>()
            .map(|mut files| {
                files.sort();
                files
            }),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(ImportError::File(FileOpError::from_io(folder, source))),
    }
}

async fn select(content_path: &Path, file: &str) -> Result<Selected, ImportError> {
    let root = content_path.to_path_buf();
    let file = file.to_owned();
    fs::blocking(content_path, move || select_blocking(&root, &file)).await
}

// A content path that is itself a regular file is a one-file job's, holding
// only the file its grab chose under whatever name its daemon gave it. Below a
// folder the name comes from a torrent's metainfo, an NZB or a peer's listing:
// only plain names reach a file, through no symbolic link, and a name no file
// can have (too long, a NUL byte) reaches none. Only a missing content path or
// file is an error, the download being gone.
fn select_blocking(content_path: &Path, file: &str) -> Result<Selected, ImportError> {
    let root = std::fs::symlink_metadata(content_path)
        .map_err(|source| FileOpError::from_io(content_path, source))?
        .file_type();
    let (tried, reached) = if root.is_file() {
        (content_path.to_path_buf(), Some(content_path.to_path_buf()))
    } else {
        (
            content_path.join(file),
            reach_below_blocking(content_path, file, root.is_dir())?,
        )
    };
    Ok(reached
        .filter(|at| {
            at.file_name()
                .and_then(|name| name.to_str())
                .and_then(AudioFormat::of_file_name)
                .is_some()
        })
        .map_or_else(
            || Selected::Unusable(tried.display().to_string()),
            Selected::Audio,
        ))
}

fn reach_below_blocking(
    content_path: &Path,
    file: &str,
    root_is_folder: bool,
) -> Result<Option<PathBuf>, ImportError> {
    let names: Vec<Component<'_>> = Path::new(file).components().collect();
    let plain = !names.is_empty()
        && names
            .iter()
            .all(|name| matches!(name, Component::Normal(_)));
    if !plain {
        tracing::warn!(file = %cider_common::redact::log_excerpt(file), "an item grab's selected file is no plain path below its download; it is not read");
    }
    if plain && root_is_folder {
        reach_blocking(content_path, &names)
    } else {
        Ok(None)
    }
}

fn reach_blocking(
    content_path: &Path,
    names: &[Component<'_>],
) -> Result<Option<PathBuf>, ImportError> {
    names.iter().enumerate().try_fold(
        Some(content_path.to_path_buf()),
        |reached, (index, name)| {
            reached.map_or(Ok(None), |folder| {
                let at = folder.join(name);
                let last = index + 1 == names.len();
                match std::fs::symlink_metadata(&at) {
                    Ok(meta)
                        if meta.file_type().is_file() == last
                            && meta.file_type().is_dir() != last =>
                    {
                        Ok(Some(at))
                    }
                    Err(source) if source.kind() == ErrorKind::NotFound => {
                        Err(ImportError::File(FileOpError::from_io(&at, source)))
                    }
                    Err(source) => {
                        tracing::warn!(path = %cider_common::redact::log_excerpt(&at.display().to_string()), kind = ?source.kind(), "an item grab's selected file cannot be read below its download; it is not read");
                        Ok(None)
                    }
                    Ok(_) => Ok(None),
                }
            })
        },
    )
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::time::Duration;

    use cider_core::{MbId, Track};

    use super::{ItemClaim, claim_of};
    use crate::music::parse::MusicTags;

    const RECORDING: &str = "b1a9c0e9-d987-4042-ae91-78d6a3267d69";
    const OTHER_RECORDING: &str = "0c2d5b1e-2f0a-4b8e-9d55-1b0e5a7c9f31";

    #[test]
    fn an_item_claim_reads_the_recording_id_then_the_title_and_a_known_length() {
        let cases = [
            (
                "same recording, lengths agree",
                file("Anything", Some(RECORDING), Some(201_000)),
                Some(200_000),
                Some(ItemClaim::Recording),
            ),
            (
                "same recording, no file length",
                file("Anything", Some(RECORDING), None),
                Some(200_000),
                Some(ItemClaim::Recording),
            ),
            (
                "same recording, no stored length",
                file("Anything", Some(RECORDING), Some(90_000)),
                None,
                Some(ItemClaim::Recording),
            ),
            (
                "same recording, another length",
                file("Circles", Some(RECORDING), Some(236_000)),
                Some(200_000),
                None,
            ),
            (
                "title as written, 2 s off",
                file("Circles", None, Some(202_000)),
                Some(200_000),
                Some(ItemClaim::Title),
            ),
            (
                "title as written, 2.5 s off",
                file("Circles", None, Some(202_500)),
                Some(200_000),
                None,
            ),
            (
                "title as written, no file length",
                file("Circles", None, None),
                Some(200_000),
                None,
            ),
            (
                "title as written, no stored length",
                file("Circles", None, Some(200_000)),
                None,
                None,
            ),
            (
                "another recording, title as written",
                file("Circles", Some(OTHER_RECORDING), Some(200_000)),
                Some(200_000),
                Some(ItemClaim::Title),
            ),
            (
                "decorated title",
                file("Circles (Remastered)", None, Some(200_000)),
                Some(200_000),
                None,
            ),
            (
                "a version word, the recording id",
                file("Circles (Radio Edit)", Some(RECORDING), Some(200_000)),
                Some(200_000),
                None,
            ),
        ];
        for (case, tags, stored, expected) in cases {
            assert_eq!(expected, claim_of(&track(stored), &tags, false), "{case}");
        }
    }

    #[test]
    fn a_various_artists_item_lands_only_by_recording_id() {
        assert_eq!(
            (Some(ItemClaim::Recording), None),
            (
                claim_of(
                    &track(Some(200_000)),
                    &file("Anything", Some(RECORDING), Some(200_000)),
                    true,
                ),
                claim_of(
                    &track(Some(200_000)),
                    &file("Circles", None, Some(200_000)),
                    true,
                ),
            ),
            "on a Various Artists album the recording id claims the file and the title alone \
             never does",
        );
    }

    fn track(duration_ms: Option<i64>) -> Track {
        Track {
            id: 7,
            album_id: 1,
            mb_id: Some(MbId::try_from(RECORDING).expect("mbid")),
            disc_number: 1,
            track_number: 5,
            title: "Circles".to_owned(),
            duration_ms,
        }
    }

    fn file(title: &str, recording: Option<&str>, length_ms: Option<u64>) -> MusicTags {
        MusicTags {
            title: Some(title.to_owned()),
            recording_mbid: recording.map(|raw| MbId::try_from(raw).expect("mbid")),
            duration: length_ms.map(Duration::from_millis),
            ..MusicTags::default()
        }
    }
}
