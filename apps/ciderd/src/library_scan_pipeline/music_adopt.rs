use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use cider_api::{AddArtist, UnrecordedCause};
use cider_core::{Album, Artist, MbId, MediaType};
use cider_import::UnitFiles;
use cider_import::music::{
    self as music_import, MusicImportOutcome, MusicImportPipeline, SettledCopy, TookTrack,
};
use cider_import::reference;

use crate::library_publisher;
use crate::library_scan::ScanError;
use crate::library_scan::walk::ScanUnit;
use crate::music::{AlbumAdd, ArtistAdd, MusicCollaborators, Tracklist};

use super::answers::{self, AlbumFiles, Landing, LeftOutFile, MusicAdoption, Unrecorded};
use super::{Adoption, CiderScanPipeline, Halt, RecordedFiles};

impl CiderScanPipeline {
    async fn default_metadata_profile(&self) -> Result<i64, ScanError> {
        Ok(self.storage.metadata_profiles().default_profile().await?.id)
    }

    pub(super) async fn adopt_music_in_place(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        release_group: MbId,
        root_folder_id: i64,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, Halt> {
        let _adopting = self.adoptions.turn().await;
        match self
            .music_target(bundle, artist_mb_id, &release_group, root_folder_id, now)
            .await?
        {
            MusicTarget::Album { album, created } => {
                self.adopt_and_clean_up(bundle, &album, created, &release_group, unit, now)
                    .await
            }
            MusicTarget::Refused(outcome) => Ok(outcome),
        }
    }

    async fn adopt_and_clean_up(
        &self,
        bundle: &MusicCollaborators,
        album: &Album,
        created: CreatedRows,
        release_group: &MbId,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, Halt> {
        let adopted = self
            .adopt_into_album(bundle, album, release_group, unit, now)
            .await;
        let is_new = self.remove_fileless(bundle, created).await.any();
        let landed = matches!(
            &adopted,
            Ok(MusicAdoption::Adopted(files)) if matches!(files.landing, Landing::Recorded { .. })
        );
        self.tell(
            MediaType::Music,
            album.artist_id,
            Adoption { is_new, landed },
        );
        adopted
    }

    // Of the artists whose albums `settled` changed; the adoption tells of
    // `adopting`, its own.
    pub(super) async fn tell_settled(&self, settled: &[SettledCopy], adopting: Option<i64>) {
        let albums: Vec<i64> = settled
            .iter()
            .filter_map(|settled| {
                if let MusicImportOutcome::RemovedAsCopy { album_id, .. }
                | MusicImportOutcome::Replaced { album_id, .. } = &settled.outcome
                {
                    Some(*album_id)
                } else {
                    None
                }
            })
            .collect();
        match self.storage.albums().artists_for(&albums).await {
            Ok(artists) => library_publisher::publish_changed(
                self.library.as_ref(),
                MediaType::Music,
                &artists
                    .into_values()
                    .filter(|artist| Some(*artist) != adopting)
                    .collect(),
            ),
            Err(err) => {
                tracing::warn!(error = %err, "the artists of the albums a settle changed could not be read; open pages are not told");
            }
        }
    }

    // A refusal leaves no row this adoption added.
    async fn music_target(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        release_group: &MbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<MusicTarget, Halt> {
        if let Some(album) = self.storage.albums().holding(release_group).await? {
            return Ok(MusicTarget::stored(album));
        }
        match self
            .artist_for(bundle, artist_mb_id, root_folder_id, now)
            .await?
        {
            Ok((artist, added)) => self.album_for(bundle, &artist, added, release_group).await,
            Err(refused) => Ok(MusicTarget::Refused(refused)),
        }
    }

    async fn artist_for(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Result<(Artist, bool), MusicAdoption>, Halt> {
        match self.storage.artists().by_mb_id(&artist_mb_id).await? {
            Some(artist) => Ok(Ok((artist, false))),
            None => {
                self.add_artist(bundle, artist_mb_id, root_folder_id, now)
                    .await
            }
        }
    }

    // A refusal leaves no row this adoption added.
    async fn album_for(
        &self,
        bundle: &MusicCollaborators,
        artist: &Artist,
        artist_added: bool,
        release_group: &MbId,
    ) -> Result<MusicTarget, Halt> {
        let created = CreatedRows {
            artist: artist_added.then_some(artist.id),
            album: None,
        };
        let target = bundle
            .add_album(artist, release_group)
            .await
            .map(|add| add.map(|add| MusicTarget::of(add, created)));
        if !matches!(target, Ok(Ok(MusicTarget::Album { .. }))) {
            self.remove_fileless(bundle, created).await;
        }
        Ok(target??)
    }

    async fn add_artist(
        &self,
        bundle: &MusicCollaborators,
        artist_mb_id: MbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Result<(Artist, bool), MusicAdoption>, Halt> {
        let request = AddArtist {
            mb_id: artist_mb_id,
            root_folder_id,
            quality_profile_id: self.default_quality_profile(MediaType::Music).await?,
            metadata_profile_id: self.default_metadata_profile().await?,
            monitored: false,
            release_group: None,
        };
        let added = bundle
            .add_artist_without_discography(&request, now)
            .await??;
        Ok(added_artist(added))
    }

    async fn adopt_into_album(
        &self,
        bundle: &MusicCollaborators,
        album: &Album,
        release_group: &MbId,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, Halt> {
        // An artist or album add materialises the album TRACKLESS (tracks are
        // lazy), and in-place adoption tag-matches files to existing
        // track rows — so without populating the album first, a confident first
        // pass lands no file and the resume guard never latches. Fill it now,
        // from the edition that holds the unit's files, through the shared
        // provider the background refresh loop uses; a re-scan is a no-op.
        let provider = bundle.metadata();
        let tracklist = crate::music::ensure_album_tracks(
            &self.storage,
            &*provider,
            album,
            release_group,
            &unit.file_paths(),
        )
        .await;
        drop(provider);
        match tracklist?? {
            Tracklist::Held => self
                .adopt_tracks(bundle, album, unit, now)
                .await
                .map_err(Halt::from),
            Tracklist::Unlisted => Ok(MusicAdoption::TracklistUnlisted),
        }
    }

    async fn adopt_tracks(
        &self,
        bundle: &MusicCollaborators,
        album: &Album,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<MusicAdoption, ScanError> {
        let notifiers = bundle.notifiers();
        let pipeline = MusicImportPipeline::new(
            &self.storage,
            &self.events,
            notifiers,
            self.adoptions.clone(),
        )
        .fingerprinted_by(self.fingerprints.as_ref());
        let read = UnitFiles::read(&unit.file_paths()).await?;
        let readable = read.readable();
        let outcomes = pipeline.adopt_album_in_place(album, &readable, now).await?;
        let elsewhere = self.settle_left_out(album, &outcomes, now).await?;
        let on_album = RecordedFiles::of(&self.storage, unit, Some(album))
            .await?
            .on_album;
        let took: Vec<TookTrack> = outcomes
            .iter()
            .chain(elsewhere.iter().map(|settled| &settled.outcome))
            .filter_map(TookTrack::of)
            .chain(
                on_album
                    .iter()
                    .filter(|file| readable.contains(file))
                    .map(|file| TookTrack::recorded(file.clone(), album.id)),
            )
            .collect();
        music_import::drop_partials(&self.storage, read.unreadable(), &took, now).await?;
        let mut left_out = Vec::new();
        for (outcome, unrecorded) in outcomes
            .iter()
            .filter_map(|outcome| answers::unrecorded_file(outcome).map(|file| (outcome, file)))
            .filter(|(_, unrecorded)| {
                !elsewhere
                    .iter()
                    .any(|settled| settled.source.as_os_str() == unrecorded.file)
            })
        {
            left_out.push(
                self.left_out_file(&pipeline, album.id, outcome, unrecorded)
                    .await?,
            );
        }
        for left in &left_out {
            tracing::info!(
                album_id = album.id,
                file = %super::sanitized(&left.path.to_string_lossy()),
                reason = %super::sanitized(&left.sentence()),
                "[scan] the adoption left a file of the folder unrecorded on its album",
            );
        }
        let on_album = on_album.len();
        let settled = SettledFiles::of(&outcomes, unit);
        let removed = settled.removed.strict_add(elsewhere.len());
        let landing = if 0 < on_album + settled.imported + removed {
            Landing::Recorded {
                imported: settled.imported,
                // Every file the adoption imported where it lies is recorded on the album.
                already_recorded: on_album.strict_sub(settled.imported_in_place),
                removed,
            }
        } else if every_file_duplicates_a_held_track(&outcomes) {
            Landing::EveryFileHeld
        } else {
            Landing::NothingRecorded
        };
        let artist = reference::album_artist(&self.storage, album).await?;
        let monitored = self
            .storage
            .albums()
            .by_id(album.id)
            .await?
            .is_some_and(|stored| stored.monitored);
        Ok(MusicAdoption::Adopted(AlbumFiles {
            album_id: album.id,
            artist: artist.name,
            title: album.title.clone(),
            monitored,
            left_out,
            landing,
        }))
    }

    // A file the adoption could not judge keeps every file.
    async fn settle_left_out(
        &self,
        album: &Album,
        outcomes: &[MusicImportOutcome],
        now: Timestamp,
    ) -> Result<Vec<SettledCopy>, ScanError> {
        let mut left = Vec::new();
        for outcome in outcomes {
            match outcome {
                MusicImportOutcome::NoTrackMatch { source }
                | MusicImportOutcome::LengthRefused { source, .. }
                | MusicImportOutcome::ContestedSlot { source, .. }
                | MusicImportOutcome::TaggedForAnotherAlbum { source, .. } => {
                    left.push(PathBuf::from(source));
                }
                MusicImportOutcome::Conflict { .. }
                | MusicImportOutcome::SkippedNonUtf8Path { .. } => return Ok(Vec::new()),
                MusicImportOutcome::Imported { .. }
                | MusicImportOutcome::SkippedIdentical { .. }
                | MusicImportOutcome::RemovedAsCopy { .. }
                | MusicImportOutcome::Replaced { .. }
                | MusicImportOutcome::RecordedOnAnotherAlbum { .. } => {}
            }
        }
        if left.is_empty() {
            return Ok(Vec::new());
        }
        let artists = [album.artist_id];
        let settled = music_import::settle_library_copies(
            &self.storage,
            Some(album),
            &left,
            self.listening(&artists),
            now,
        )
        .await?;
        self.tell_settled(&settled, Some(album.artist_id)).await;
        Ok(settled.into_iter().filter(settled_elsewhere).collect())
    }

    async fn left_out_file(
        &self,
        pipeline: &MusicImportPipeline<'_>,
        album_id: i64,
        outcome: &MusicImportOutcome,
        unrecorded: Unrecorded<'_>,
    ) -> Result<LeftOutFile, ScanError> {
        let path = PathBuf::from(unrecorded.file);
        let (cause, detail) = match outcome {
            MusicImportOutcome::NoTrackMatch { .. } => {
                (explained_cause(pipeline, &path, album_id).await, None)
            }
            MusicImportOutcome::ContestedSlot {
                track_id,
                duration_ms,
                held: true,
                ..
            } => (
                unrecorded.cause,
                self.held_track(*track_id, *duration_ms).await?,
            ),
            _ => (unrecorded.cause, None),
        };
        Ok(LeftOutFile {
            path,
            cause,
            detail,
        })
    }

    async fn held_track(
        &self,
        track_id: i64,
        file_ms: Option<i64>,
    ) -> Result<Option<String>, ScanError> {
        let Some(track) = self.storage.tracks().by_id(track_id).await? else {
            tracing::warn!(
                track_id,
                "[scan] the track a file of the folder duplicates is gone; its refusal names no track",
            );
            return Ok(None);
        };
        let held = self.storage.track_files().by_track(track_id).await?;
        let held_by = held
            .first()
            .and_then(|file| Path::new(&file.path).file_name())
            .and_then(OsStr::to_str);
        Ok(Some(answers::describe_held_track(&track, file_ms, held_by)))
    }

    async fn remove_fileless(
        &self,
        bundle: &MusicCollaborators,
        created: CreatedRows,
    ) -> CreatedRows {
        let mut kept = CreatedRows::default();
        if let Some(album_id) = created.album
            && !self.remove_album_if_fileless(bundle, album_id).await
        {
            kept.album = Some(album_id);
        }
        if let Some(artist_id) = created.artist
            && !self.remove_artist_if_empty(bundle, artist_id).await
        {
            kept.artist = Some(artist_id);
        }
        kept
    }

    async fn remove_album_if_fileless(&self, bundle: &MusicCollaborators, album_id: i64) -> bool {
        let held = self
            .storage
            .track_files()
            .album_track_ids_with_files(album_id)
            .await;
        let removed = match held {
            Ok(held) if !held.is_empty() => Ok(false),
            Ok(_) => self.storage.albums().delete(album_id).await.map(|left| {
                bundle.remove_left_downloads(left);
                true
            }),
            Err(err) => Err(err),
        };
        removed.unwrap_or_else(|err| {
            tracing::warn!(
                album_id,
                error = %err,
                "library scan could not remove an album its adoption added without a file",
            );
            false
        })
    }

    async fn remove_artist_if_empty(&self, bundle: &MusicCollaborators, artist_id: i64) -> bool {
        let removed = match self.storage.albums().by_artist(artist_id).await {
            Ok(albums) if albums.is_empty() => {
                self.storage.artists().delete(artist_id).await.map(|left| {
                    bundle.remove_left_downloads(left);
                    true
                })
            }
            Ok(_) => Ok(false),
            Err(err) => Err(err),
        };
        removed.unwrap_or_else(|err| {
            tracing::warn!(
                artist_id,
                error = %err,
                "library scan could not remove an artist its adoption added",
            );
            false
        })
    }
}

struct SettledFiles {
    imported: usize,
    imported_in_place: usize,
    removed: usize,
}

impl SettledFiles {
    fn of(outcomes: &[MusicImportOutcome], unit: &ScanUnit) -> Self {
        let in_place = |path: &str| unit.files.iter().any(|file| file == path);
        outcomes.iter().fold(
            Self {
                imported: 0,
                imported_in_place: 0,
                removed: 0,
            },
            |tally, outcome| match outcome {
                MusicImportOutcome::Imported { landed, .. } => Self {
                    imported: tally.imported.strict_add(1),
                    imported_in_place: tally
                        .imported_in_place
                        .strict_add(usize::from(in_place(&landed.path))),
                    ..tally
                },
                MusicImportOutcome::Replaced { landed, .. } => Self {
                    imported: tally.imported.strict_add(1),
                    imported_in_place: tally
                        .imported_in_place
                        .strict_add(usize::from(in_place(&landed.path))),
                    removed: tally.removed.strict_add(1),
                },
                MusicImportOutcome::RemovedAsCopy { .. } => Self {
                    removed: tally.removed.strict_add(1),
                    ..tally
                },
                MusicImportOutcome::SkippedIdentical { .. }
                | MusicImportOutcome::Conflict { .. }
                | MusicImportOutcome::NoTrackMatch { .. }
                | MusicImportOutcome::LengthRefused { .. }
                | MusicImportOutcome::ContestedSlot { .. }
                | MusicImportOutcome::RecordedOnAnotherAlbum { .. }
                | MusicImportOutcome::TaggedForAnotherAlbum { .. }
                | MusicImportOutcome::SkippedNonUtf8Path { .. } => tally,
            },
        )
    }
}

enum MusicTarget {
    Album { album: Album, created: CreatedRows },
    Refused(MusicAdoption),
}

impl MusicTarget {
    fn stored(album: Album) -> Self {
        Self::Album {
            album,
            created: CreatedRows::default(),
        }
    }

    fn of(add: AlbumAdd, created: CreatedRows) -> Self {
        match add {
            AlbumAdd::Created(album) => Self::added(album, created),
            AlbumAdd::Stored(album) => Self::Album { album, created },
            AlbumAdd::Unknown => Self::Refused(MusicAdoption::UnknownReleaseGroup),
        }
    }

    fn added(album: Album, created: CreatedRows) -> Self {
        let created = CreatedRows {
            album: Some(album.id),
            ..created
        };
        Self::Album { album, created }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct CreatedRows {
    artist: Option<i64>,
    album: Option<i64>,
}

impl CreatedRows {
    const fn any(self) -> bool {
        self.artist.is_some() || self.album.is_some()
    }
}

fn added_artist(add: ArtistAdd) -> Result<(Artist, bool), MusicAdoption> {
    match add {
        ArtistAdd::Created(artist) => Ok((artist, true)),
        ArtistAdd::Stored(artist) => Ok((artist, false)),
        ArtistAdd::Unknown => Err(MusicAdoption::UnknownArtist),
    }
}

async fn explained_cause(
    pipeline: &MusicImportPipeline<'_>,
    source: &Path,
    album_id: i64,
) -> UnrecordedCause {
    match pipeline.explain_refusal(source, album_id).await {
        Ok(refusal) => UnrecordedCause::from(refusal.reason),
        Err(err) => {
            tracing::warn!(
                album_id,
                file = %super::sanitized(&source.to_string_lossy()),
                error = %err,
                "[scan] could not say why a file of the folder matched no track of its album",
            );
            UnrecordedCause::NoTrack
        }
    }
}

pub fn settled_elsewhere(settled: &SettledCopy) -> bool {
    let (album_id, how) = match &settled.outcome {
        MusicImportOutcome::RemovedAsCopy { album_id, .. } => (*album_id, "deleted as a copy"),
        MusicImportOutcome::Replaced { album_id, .. } => (*album_id, "replaced the album's file"),
        MusicImportOutcome::Imported { .. }
        | MusicImportOutcome::SkippedIdentical { .. }
        | MusicImportOutcome::Conflict { .. }
        | MusicImportOutcome::NoTrackMatch { .. }
        | MusicImportOutcome::LengthRefused { .. }
        | MusicImportOutcome::ContestedSlot { .. }
        | MusicImportOutcome::RecordedOnAnotherAlbum { .. }
        | MusicImportOutcome::TaggedForAnotherAlbum { .. }
        | MusicImportOutcome::SkippedNonUtf8Path { .. } => return false,
    };
    tracing::info!(
        album_id,
        file = %super::sanitized(&settled.source.to_string_lossy()),
        how,
        "[scan] a file of the folder settled against the album holding its content",
    );
    true
}

fn every_file_duplicates_a_held_track(outcomes: &[MusicImportOutcome]) -> bool {
    debug_assert!(
        !outcomes.is_empty(),
        "precondition: an adoption that recorded no file reports each of the unit's files"
    );
    outcomes.iter().all(|outcome| {
        matches!(
            outcome,
            MusicImportOutcome::ContestedSlot { held: true, .. }
        )
    })
}
