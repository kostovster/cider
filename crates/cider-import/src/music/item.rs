use std::error::Error as _;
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

use super::folder::{AlbumContext, AlbumFolder};
use super::import::{Landing, MusicImportPipeline};
use super::matching::{self, AS_WRITTEN, LENGTH_TOLERANCE};
use super::outcome::MusicImportOutcome;
use super::own_length::{self, Asked, Listings};
use super::parse::{self, MusicTags};
use super::partial::{self, TookTrack};
use super::settling::{Naming, TitlePlacement};
use super::{arrival, payload, tags};

// What the naming scheme writes between a track file name's number, its
// compilation artist and its title.
const NAME_SEPARATOR: &str = " - ";

// The artist of a copy named with none, the shape every artist of an
// uncredited compilation track's name fills.
const UNCREDITED: &str = "";

// An ID3v1 title field holds 30 characters, so a title tag of exactly that
// many may have been cut there.
const ID3V1_TITLE_CHARS: usize = 30;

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
    /// any artist while the track's own credit is not known.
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

struct Claimed<'file> {
    track: &'file Track,
    claim: ItemClaim,
}

// How a file's title names its track: its tag as written or with decorations
// set aside, or its name standing in for a tag that is missing or may be cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Titled {
    AsWritten,
    Decorated,
    ByName,
}

// A claimed file's length against its track's stored one: `Far` when both are
// known and more than 2 s apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoredLength {
    Lands,
    Refused,
    Far,
}

enum Selected {
    Audio(PathBuf),
    Unusable(String),
}

enum Covered {
    Audio(Box<ItemRead>),
    Unusable(String),
}

struct ItemRead {
    source: PathBuf,
    // The name the grab selected, the one the single-song search read.
    name: String,
    track: Option<Track>,
    tags: MusicTags,
    retaggable: bool,
}

impl ItemRead {
    async fn of(
        pipeline: &MusicImportPipeline<'_>,
        album: &Album,
        covered: &CoveredTrack,
        source: PathBuf,
    ) -> Result<Self, ImportError> {
        Ok(Self {
            track: pipeline
                .storage
                .tracks()
                .by_id(covered.track_id)
                .await?
                .filter(|track| track.album_id == album.id),
            tags: parse::read_tags(&source).await?,
            retaggable: tags::retaggable(&source).await?,
            name: Path::new(&covered.file)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            source,
        })
    }

    async fn claim<'file>(
        &'file self,
        compilation: bool,
        asked: &mut Asked<'file>,
        listings: Listings<'_>,
    ) -> Result<Option<Claimed<'file>>, ImportError> {
        let evidence = self
            .track
            .as_ref()
            .filter(|_track| self.retaggable)
            .and_then(|track| {
                evidence_of(track, &self.tags, &self.name, compilation)
                    .map(|claim| Claimed { track, claim })
            });
        let lands = match evidence {
            Some(Claimed { track, claim }) => match stored_length(claim, &self.tags, track) {
                StoredLength::Lands => true,
                StoredLength::Refused => false,
                StoredLength::Far => listed_length(&self.tags, track, asked, listings).await?,
            },
            None => false,
        };
        Ok(evidence.filter(|_claimed| lands))
    }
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
    async fn land(
        &self,
        read: &ItemRead,
        track: &Track,
        claim: ItemClaim,
    ) -> Result<MusicImportOutcome, ImportError> {
        let tags = &read.tags;
        let naming = Naming::of_item(
            self.source,
            track,
            tags.artist.as_deref(),
            matches!(
                titled(tags, track, &read.name),
                Some(Titled::AsWritten | Titled::ByName)
            ) && !matching::names_a_guest_of_its_own(tags, track),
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
                tracing::warn!(source = %self.source.display(), error = %err, cause = err.source(), "an item file stays in its download: its retag could not be checked");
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
        if unrecorded && payload::carries_audio_of(at, self.source).await? {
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
    listings: Listings<'_>,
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
        land_selected(pipeline, &album, hint, selected, listings, now).await
    }
}

async fn land_selected(
    pipeline: &MusicImportPipeline<'_>,
    album: &Album,
    hint: &ItemHint,
    selected: Vec<Selected>,
    listings: Listings<'_>,
    now: Timestamp,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    let compilation = pipeline.album_context(album).await?.compilation();
    let mut covered = Vec::with_capacity(selected.len());
    for (track, selected) in hint.covered.iter().zip(selected) {
        covered.push(match selected {
            Selected::Audio(source) => Covered::Audio(Box::new(
                ItemRead::of(pipeline, album, track, source).await?,
            )),
            Selected::Unusable(source) => Covered::Unusable(source),
        });
    }
    // Every file is judged before any lands, so a MusicBrainz that does not
    // answer lands nothing.
    let claims = claims_of(&covered, compilation, listings).await?;
    let mut outcomes = Vec::with_capacity(covered.len());
    for (covered, claim) in covered.iter().zip(claims) {
        outcomes.push(match (covered, claim) {
            (Covered::Audio(read), Some(claimed)) => {
                land_claimed(pipeline, album, read, &claimed, hint.grab_id, now).await?
            }
            (Covered::Audio(read), None) => MusicImportOutcome::NoTrackMatch {
                source: read.source.display().to_string(),
            },
            (Covered::Unusable(source), _) => MusicImportOutcome::NoTrackMatch {
                source: source.clone(),
            },
        });
    }
    pipeline.emit_album_events(&outcomes).await?;
    Ok(outcomes)
}

// The track, read again on the turn, may have another number and title than the
// one the claim was judged on, or be gone; by its id the claim stands.
async fn land_claimed(
    pipeline: &MusicImportPipeline<'_>,
    album: &Album,
    read: &ItemRead,
    claimed: &Claimed<'_>,
    grab_id: i64,
    now: Timestamp,
) -> Result<MusicImportOutcome, ImportError> {
    let _turn = pipeline.adoptions.turn().await;
    let track = reference::track(pipeline.storage, album.id, claimed.track.id).await?;
    let context = pipeline.album_context(album).await?;
    let placement = TitlePlacement::read(pipeline.storage, album, &context.artist).await?;
    let item = ItemFile {
        pipeline,
        album,
        context: &context,
        placement: &placement,
        source: &read.source,
        grab_id,
        now,
    };
    item.land(read, &track, claimed.claim).await
}

async fn claims_of<'file>(
    covered: &'file [Covered],
    compilation: bool,
    listings: Listings<'_>,
) -> Result<Vec<Option<Claimed<'file>>>, ImportError> {
    let mut asked = Asked::default();
    let mut claims = Vec::with_capacity(covered.len());
    for file in covered {
        claims.push(match file {
            Covered::Audio(read) => read.claim(compilation, &mut asked, listings).await?,
            Covered::Unusable(_) => None,
        });
    }
    Ok(claims)
}

// A Various Artists album's track is claimed by its recording id alone: its
// title, with no artist to read beside it, matches another performer's song.
fn evidence_of(
    track: &Track,
    tags: &MusicTags,
    file_name: &str,
    compilation: bool,
) -> Option<ItemClaim> {
    let titled = titled(tags, track, file_name);
    // A cut tag still tells a version by the whole words its open group kept.
    let another_version = tags.title.as_deref().is_some_and(|title| {
        cider_core::names_a_version_beyond(title, &track.title)
            || (name_stands_in(tags)
                && titled != Some(Titled::AsWritten)
                && cider_core::cut_group_names_a_version_beyond(title, &track.title))
    });
    let same_recording = tags.recording_mbid.is_some() && tags.recording_mbid == track.mb_id;
    let claim = if same_recording {
        Some(ItemClaim::Recording)
    } else {
        (!compilation && titled.is_some()).then_some(ItemClaim::Title)
    };
    claim.filter(|_claim| !another_version)
}

fn titled(tags: &MusicTags, track: &Track, file_name: &str) -> Option<Titled> {
    let slot = SlotTitle::new(&track.title);
    let by_tag = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, None))
        .and_then(|title| title.decorations_to_agree(&slot))
        .map(|set_aside| {
            if set_aside == AS_WRITTEN {
                Titled::AsWritten
            } else {
                Titled::Decorated
            }
        });
    let by_name =
        (name_stands_in(tags) && slot.named_by_file_name(file_name)).then_some(Titled::ByName);
    by_tag
        .filter(|titled| *titled == Titled::AsWritten)
        .or(by_name)
        .or(by_tag)
}

// Characters, not bytes: the reader decodes an ID3v1 field to UTF-8 untrimmed.
fn name_stands_in(tags: &MusicTags) -> bool {
    tags.title
        .as_deref()
        .is_none_or(|title| title.chars().count() == ID3V1_TITLE_CHARS)
}

fn stored_length(claim: ItemClaim, tags: &MusicTags, track: &Track) -> StoredLength {
    match (matching::length_matches(tags.duration, track), claim) {
        (Some(true), _) | (None, ItemClaim::Recording) => StoredLength::Lands,
        (Some(false), _) => StoredLength::Far,
        (None, ItemClaim::Title) => StoredLength::Refused,
    }
}

async fn listed_length<'file>(
    tags: &MusicTags,
    track: &'file Track,
    asked: &mut Asked<'file>,
    listings: Listings<'_>,
) -> Result<bool, ImportError> {
    match (listings, track.mb_id.as_ref(), tags.duration) {
        (Listings::Ask(source), Some(recording), Some(length)) => asked
            .recording_lengths(source, recording)
            .await
            .map(|listed| own_length::near_any(length, listed, LENGTH_TOLERANCE))
            .map_err(ImportError::Metadata),
        _ => Ok(false),
    }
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
    use std::time::Duration;

    use cider_core::{MbId, Track};

    use super::{ItemClaim, StoredLength, evidence_of, stored_length};
    use crate::music::parse::MusicTags;

    const RECORDING: &str = "b1a9c0e9-d987-4042-ae91-78d6a3267d69";
    const OTHER_RECORDING: &str = "0c2d5b1e-2f0a-4b8e-9d55-1b0e5a7c9f31";
    const NAME: &str = "05 Circles.flac";
    const SCENE_NAME: &str = "05-artist--circles-grp.flac";

    // A case's name, the file's tags and name, its track and the claim expected.
    type ClaimCase<'case> = (
        &'case str,
        MusicTags,
        &'case str,
        Track,
        Option<(ItemClaim, StoredLength)>,
    );

    #[test]
    fn an_item_claim_reads_the_recording_id_then_the_title_and_a_known_length() {
        let cases = [
            (
                "same recording, lengths agree",
                file(Some("Anything"), Some(RECORDING), Some(201_000)),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Recording, StoredLength::Lands)),
            ),
            (
                "same recording, no file length",
                file(Some("Anything"), Some(RECORDING), None),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Recording, StoredLength::Lands)),
            ),
            (
                "same recording, no stored length",
                file(Some("Anything"), Some(RECORDING), Some(90_000)),
                NAME,
                track("Circles", None),
                Some((ItemClaim::Recording, StoredLength::Lands)),
            ),
            (
                "same recording, another length",
                file(Some("Circles"), Some(RECORDING), Some(236_000)),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Recording, StoredLength::Far)),
            ),
            (
                "title as written, 2 s off",
                file(Some("Circles"), None, Some(202_000)),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Lands)),
            ),
            (
                "title as written, 2.5 s off",
                file(Some("Circles"), None, Some(202_500)),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Far)),
            ),
            (
                "title as written, no file length",
                file(Some("Circles"), None, None),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Refused)),
            ),
            (
                "title as written, no stored length",
                file(Some("Circles"), None, Some(200_000)),
                NAME,
                track("Circles", None),
                Some((ItemClaim::Title, StoredLength::Refused)),
            ),
            (
                "another recording, title as written",
                file(Some("Circles"), Some(OTHER_RECORDING), Some(200_000)),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Lands)),
            ),
            (
                "decorated title",
                file(Some("Circles (Remastered)"), None, Some(200_000)),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Lands)),
            ),
            (
                "a harmless note",
                file(Some("Circles [Bandcamp bonus track]"), None, Some(200_000)),
                NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Lands)),
            ),
            (
                "a version word, the recording id",
                file(Some("Circles (Radio Edit)"), Some(RECORDING), Some(200_000)),
                NAME,
                track("Circles", Some(200_000)),
                None,
            ),
        ];
        assert_claims(&cases);
    }

    #[test]
    fn an_item_title_sets_aside_notes_and_accents_and_a_cut_tag_gives_way_to_the_name() {
        let cases = [
            (
                "a live version",
                file(Some("Circles (Live)"), None, Some(200_000)),
                NAME,
                track("Circles", Some(200_000)),
                None,
            ),
            (
                "an accented remixer",
                file(Some("Circles (d\u{c9}bruit Remix)"), None, Some(200_000)),
                NAME,
                track("Circles (dEbruit remix)", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Lands)),
            ),
            (
                "a 30-character tag, the name agreeing",
                file(Some("Some Other Words Entirely Here"), None, Some(200_000)),
                SCENE_NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Lands)),
            ),
            (
                "a 29-character tag, the name agreeing",
                file(Some("Some Other Words Entirely Her"), None, Some(200_000)),
                SCENE_NAME,
                track("Circles", Some(200_000)),
                None,
            ),
            (
                "a 30-character tag cut inside a live group, the name agreeing",
                file(Some("Some Other Words (Live at Glas"), None, Some(200_000)),
                SCENE_NAME,
                track("Circles", Some(200_000)),
                None,
            ),
            (
                "no title tag, the name agreeing",
                file(None, None, Some(200_000)),
                SCENE_NAME,
                track("Circles", Some(200_000)),
                Some((ItemClaim::Title, StoredLength::Lands)),
            ),
        ];
        assert_claims(&cases);
    }

    #[test]
    fn a_various_artists_item_lands_only_by_recording_id() {
        let track = track("Circles", Some(200_000));
        assert_eq!(
            (Some(ItemClaim::Recording), None, None),
            (
                evidence_of(
                    &track,
                    &file(Some("Anything"), Some(RECORDING), Some(200_000)),
                    NAME,
                    true,
                ),
                evidence_of(
                    &track,
                    &file(Some("Circles"), None, Some(200_000)),
                    NAME,
                    true,
                ),
                evidence_of(&track, &file(None, None, Some(200_000)), SCENE_NAME, true),
            ),
            "on a Various Artists album the recording id claims the file, and neither its title \
             nor its name alone ever does",
        );
    }

    fn assert_claims(cases: &[ClaimCase<'_>]) {
        for (case, tags, name, track, expected) in cases {
            assert_eq!(
                *expected,
                evidence_of(track, tags, name, false)
                    .map(|claim| (claim, stored_length(claim, tags, track))),
                "{case}",
            );
        }
    }

    fn track(title: &str, duration_ms: Option<i64>) -> Track {
        Track {
            id: 7,
            album_id: 1,
            mb_id: Some(MbId::try_from(RECORDING).expect("mbid")),
            disc_number: 1,
            track_number: 5,
            title: title.to_owned(),
            duration_ms,
        }
    }

    fn file(title: Option<&str>, recording: Option<&str>, length_ms: Option<u64>) -> MusicTags {
        MusicTags {
            title: title.map(str::to_owned),
            recording_mbid: recording.map(|raw| MbId::try_from(raw).expect("mbid")),
            duration: length_ms.map(Duration::from_millis),
            ..MusicTags::default()
        }
    }
}
