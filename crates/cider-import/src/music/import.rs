//! The import of a download's files onto the tracks of an album.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cider_core::{Album, AudioFormat, FileTitle, MbId, MediaType, Track};
use cider_download::DownloadClient;
use cider_events::{
    AlbumImported, AlbumImportedPartial, Event, EventBus, MissingTrack, TrackImportConflict,
    TrackPayload,
};
use cider_mediaserver::LibraryNotifier;
use cider_storage::{NewTrackFile, Storage};
use jiff::Timestamp;

use super::arrival;
use super::folder::{AlbumContext, LandingFolder};
use super::item::{self, ItemHint};
use super::matching::{self, CandidateTrack, Claim, ReadFile, SlotAgreement, SlotMatch};
use super::outcome::{LandedTrack, MusicImportOutcome, TrackRefusal};
use super::own_length::{self, Listings};
use super::parse::{FilePlacement, MusicTags, read_tags};
use super::payload;
use super::settling::{Naming, TitlePlacement};
use super::tags::TitleTags;
use crate::AdoptionLock;
use crate::error::ImportError;
use crate::fs::moves::{self, Move};
use crate::fs::{self, FileOpError};
use crate::landing::{self, CollisionVerdict, DestinationRecord};
use crate::reference;
use crate::settle::fingerprint::Program;

const REFRESH_SITE: &str = "music_import";

/// How a completed music download correlates to a library album when the
/// pipeline runs — the grab's recorded typed target.
#[derive(Debug, Clone, Default)]
pub struct AlbumMatchHint {
    /// The grab's target album id, when a typed album grab produced this
    /// download. When set, the album is loaded by id and all tag-driven album
    /// matching is skipped (the grab records the operator's chosen album, so a
    /// divergent album tag or a duplicate album row no longer defeats the
    /// import); `None` keeps the
    /// tag-driven album selection.
    pub album_id: Option<i64>,
    /// The `grab_history` row the download came from, which every file row the
    /// import writes records; `None` writes unlinked rows (an untargeted
    /// download, or a re-walk of a grab already terminal).
    pub grab_id: Option<i64>,
}

/// The music import pipeline. Cheap to construct (borrows its collaborators);
/// built per import-loop iteration, exactly like the movie/TV pipelines.
///
/// Media servers are optional: an operator who runs none passes an empty slice
/// and the refresh asks nobody, as it sends nothing to a server with no music
/// library.
pub struct MusicImportPipeline<'a> {
    pub(super) storage: &'a Storage,
    events: &'a EventBus,
    notifiers: &'a [Arc<dyn LibraryNotifier>],
    refresh_timeout: Duration,
    pub(super) adoptions: AdoptionLock,
    pub(super) fingerprints: Option<&'a Program>,
}

impl<'a> MusicImportPipeline<'a> {
    /// A pipeline that lands each download's file on a turn of `adoptions`, the
    /// library's lock.
    #[must_use]
    pub fn new(
        storage: &'a Storage,
        events: &'a EventBus,
        notifiers: &'a [Arc<dyn LibraryNotifier>],
        adoptions: AdoptionLock,
    ) -> Self {
        Self {
            storage,
            events,
            notifiers,
            refresh_timeout: cider_mediaserver::DEFAULT_REFRESH_TIMEOUT,
            adoptions,
            fingerprints: None,
        }
    }

    /// This pipeline with the library-scan adopt also comparing the audio of
    /// a claim and its track's file by fingerprint, through `program`.
    #[must_use]
    pub const fn fingerprinted_by(mut self, program: Option<&'a Program>) -> Self {
        self.fingerprints = program;
        self
    }

    /// This pipeline with each media server's refresh bounded by
    /// `refresh_timeout` in place of the default.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_refresh_timeout(mut self, refresh_timeout: Duration) -> Self {
        self.refresh_timeout = refresh_timeout;
        self
    }

    /// Land the audio files of the download `client` lists as `external_id`,
    /// one event per album, and answer each file's outcome in directory order;
    /// with a target album, a file at its own number over 10 s from every
    /// length `listings` gives for its track is refused.
    ///
    /// # Errors
    /// No such download, no importable audio, a busy or unreachable `listings`
    /// ([`ImportError::Metadata`], nothing landed), or a storage or file error.
    pub async fn on_download_complete(
        &self,
        client: &dyn DownloadClient,
        external_id: &str,
        hint: &AlbumMatchHint,
        listings: Listings<'_>,
        now: Timestamp,
    ) -> Result<Vec<MusicImportOutcome>, ImportError> {
        let item = landing::locate_item(client, external_id).await?;
        let files = locate_audio_files(&item.content_path).await?;
        if files.is_empty() {
            return Err(ImportError::NoMediaFile {
                save_path: item.content_path.display().to_string(),
            });
        }

        // Phase 1: resolve every file to its slot, settle the claims across the
        // download, then import in directory order, one transaction per track.
        // Nothing is held out up front: a track that already holds a file refuses
        // one when it would land (`land_track`). The album event is
        // fired only AFTER this whole loop (the album-grain departure from the
        // per-file movie/TV emission).
        let paths: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
        let resolved = self
            .resolve_download(&paths, hint, &mut AlbumCandidates::default())
            .await?;
        // Judged before the claims settle, so a refused claim makes no rival yield.
        let mut refused = if hint.album_id.is_some() {
            own_length::refused(&resolved, listings).await?
        } else {
            BTreeMap::new()
        };
        let contested = matching::contested_tracks(
            resolved
                .iter()
                .enumerate()
                .filter(|(file, _)| !refused.contains_key(file))
                .filter_map(|(file, resolved)| resolved.claim(file)),
        );
        let mut outcomes = Vec::with_capacity(files.len());
        for (index, (source, file)) in files.iter().zip(resolved).enumerate() {
            let outcome = match refused.remove(&index) {
                Some(refusal) => refusal.outcome(source),
                None => {
                    self.land_resolved(source, file, contested.contains(&index), hint.grab_id, now)
                        .await?
                }
            };
            outcomes.push(outcome);
        }

        // Phase 2: per album, decide complete-vs-partial and emit ONE event.
        self.emit_album_events(&outcomes).await?;

        Ok(outcomes)
    }

    /// Land on each track `hint` covers the file its grab selected from
    /// `client`'s download `external_id`, when that file claims the track; one
    /// outcome per covered track, in coverage order.
    ///
    /// # Errors
    /// [`ImportError::NoMediaFile`] when no selected file is audio cider imports,
    /// [`ImportError::Metadata`] when `listings` is busy or unreachable (nothing
    /// landed), or a lookup, storage or file failure (`NotFound`: a file is gone).
    pub async fn on_item_download_complete(
        &self,
        client: &dyn DownloadClient,
        external_id: &str,
        hint: &ItemHint,
        listings: Listings<'_>,
        now: Timestamp,
    ) -> Result<Vec<MusicImportOutcome>, ImportError> {
        let item = landing::locate_item(client, external_id).await?;
        item::import(self, &item, hint, listings, now).await
    }

    // Resolve the files of one download. A targeted download whose numbered
    // files nearly all agree with their tracks' lengths is measured: each of its
    // files may take its own slot on that evidence (`measured_slot`).
    pub(super) async fn resolve_download(
        &self,
        files: &[&Path],
        hint: &AlbumMatchHint,
        candidates: &mut AlbumCandidates,
    ) -> Result<Vec<ResolvedFile>, ImportError> {
        let mut read = Vec::with_capacity(files.len());
        for &source in files {
            read.push(ReadFile {
                tags: read_tags(source).await?,
                placement: FilePlacement::read(source, &landing::file_stem_lossy(source)),
            });
        }
        let measured = match hint.album_id {
            Some(album_id) => {
                matching::lengths_agree(candidates.of(self.storage, album_id).await?, &read)
            }
            None => false,
        };
        let mut resolved = Vec::with_capacity(read.len());
        for ReadFile { tags, placement } in read {
            resolved.push(
                self.resolve_read(tags, &placement, hint, measured, candidates)
                    .await?,
            );
        }
        Ok(resolved)
    }

    async fn resolve_read(
        &self,
        tags: MusicTags,
        placement: &FilePlacement,
        hint: &AlbumMatchHint,
        measured: bool,
        candidates: &mut AlbumCandidates,
    ) -> Result<ResolvedFile, ImportError> {
        let slot = if let Some(album_id) = hint.album_id {
            self.resolve_against_target(album_id, &tags, placement, measured, candidates)
                .await?
        } else if tags.album_release_group_mbid.is_some() {
            self.resolve_strict(&tags, placement, candidates).await?
        } else {
            self.resolve_fallback(&tags, placement, candidates).await?
        };
        Ok(ResolvedFile { tags, slot })
    }

    /// Explain why `source`, a file the import pinned to album `album_id` and
    /// reported as [`MusicImportOutcome::NoTrackMatch`], resolved no track of it.
    ///
    /// The title rules are not run again: a titled file whose slot exists is
    /// reported as disagreeing with it.
    ///
    /// # Errors
    /// A tag read or storage failure.
    pub async fn explain_refusal(
        &self,
        source: &Path,
        album_id: i64,
    ) -> Result<TrackRefusal, ImportError> {
        let tags = read_tags(source).await?;
        let placement = FilePlacement::read(source, &landing::file_stem_lossy(source));
        let album = self.storage.albums().by_id(album_id).await?;
        let mut album_candidates = AlbumCandidates::default();
        let candidates = match &album {
            Some(album) => album_candidates.of(self.storage, album.id).await?,
            None => &[],
        };
        let refusal = matching::track_refusal(candidates, album.is_some(), &placement, &tags);
        Ok(TrackRefusal {
            disc: refusal.disc,
            track: refusal.track,
            tag_title: tags.title,
            slot_title: refusal.slot.map(|candidate| candidate.track.title.clone()),
            reason: refusal.reason,
        })
    }

    async fn land_resolved(
        &self,
        source: &Path,
        resolved: ResolvedFile,
        yields: bool,
        grab_id: Option<i64>,
        now: Timestamp,
    ) -> Result<MusicImportOutcome, ImportError> {
        let Some(found) = resolved.slot else {
            return Ok(MusicImportOutcome::NoTrackMatch {
                source: source.display().to_string(),
            });
        };
        if yields {
            return Ok(MusicImportOutcome::ContestedSlot {
                album_id: found.album.id,
                track_id: found.slot.track.id,
                source: source.display().to_string(),
                duration_ms: resolved.tags.length_ms(),
                held: false,
            });
        }
        self.land_track(
            &Landing {
                album: &found.album,
                track: &found.slot.track,
                tags: &resolved.tags,
                source,
                grab_id,
                now,
            },
            HeldTrack::Settle,
        )
        .await
    }

    // The grab's target album, never one the tags name (a divergent album tag
    // or a duplicate album row never defeats the import). Only the album's own
    // release-group tag takes the strict path; another group's tag is no
    // evidence of a slot, so its file must agree by title and never takes one
    // on a `measured` download's lengths.
    async fn resolve_against_target(
        &self,
        album_id: i64,
        tags: &MusicTags,
        placement: &FilePlacement,
        measured: bool,
        candidates: &mut AlbumCandidates,
    ) -> Result<Option<AlbumSlot>, ImportError> {
        let Some(album) = self.storage.albums().by_id(album_id).await? else {
            return Ok(None);
        };
        let own_group = tags
            .album_release_group_mbid
            .as_ref()
            .is_some_and(|tagged| album.mb_id.as_ref() == Some(tagged));
        let measured = measured && tags.album_release_group_mbid.is_none();
        let slot = if own_group {
            self.strict_track_slot(&album, placement, tags, candidates)
                .await?
        } else {
            self.fallback_track_slot(&album, placement, tags, measured, candidates)
                .await?
        };
        Ok(slot.map(|slot| AlbumSlot { album, slot }))
    }

    // A file with the album tag but no track number is fail-loud (`None`), never landed at track 0.
    async fn resolve_strict(
        &self,
        tags: &MusicTags,
        placement: &FilePlacement,
        candidates: &mut AlbumCandidates,
    ) -> Result<Option<AlbumSlot>, ImportError> {
        let Some(album_mbid) = tags.album_release_group_mbid.as_ref() else {
            return Ok(None);
        };
        let Some(album) = self.match_album(album_mbid).await? else {
            return Ok(None);
        };
        let slot = self
            .strict_track_slot(&album, placement, tags, candidates)
            .await?;
        Ok(slot.map(|slot| AlbumSlot { album, slot }))
    }

    // The album is the wrong-album guard — a rip whose album / artist tags name no library album resolves nothing, so a stray file never lands on an unrelated album that happens to share a track slot.
    async fn resolve_fallback(
        &self,
        tags: &MusicTags,
        placement: &FilePlacement,
        candidates: &mut AlbumCandidates,
    ) -> Result<Option<AlbumSlot>, ImportError> {
        let Some(album) = self.match_album_by_tags(tags).await? else {
            return Ok(None);
        };
        let slot = self
            .fallback_track_slot(&album, placement, tags, false, candidates)
            .await?;
        Ok(slot.map(|slot| AlbumSlot { album, slot }))
    }

    // A file of the album's own release group takes its `(disc, track_number)`
    // slot by number alone unless its tags name another track of the album,
    // when the title rules decide; a slot the album lacks is relocated. A file
    // with no track number lands nowhere, never at track 0.
    async fn strict_track_slot(
        &self,
        album: &Album,
        placement: &FilePlacement,
        tags: &MusicTags,
        candidates: &mut AlbumCandidates,
    ) -> Result<Option<SlotMatch>, ImportError> {
        let candidates = candidates.of(self.storage, album.id).await?;
        let slot = matching::placed(candidates, placement, tags);
        Ok(slot.track.and_then(|track_number| {
            candidates
                .iter()
                .find(|candidate| candidate.is_at(slot.disc, track_number))
                .map_or_else(
                    || matching::relocate(candidates, track_number, tags),
                    |own| {
                        let file_title = tags
                            .title
                            .as_deref()
                            .and_then(|title| FileTitle::new(title, Some(track_number)));
                        if matching::tags_name_another_track(
                            candidates,
                            own,
                            tags,
                            file_title.as_ref(),
                        ) {
                            matching::match_track_in_album(
                                candidates,
                                slot.disc,
                                Some(track_number),
                                tags,
                            )
                        } else {
                            Some(SlotMatch::exact(own.track.clone()))
                        }
                    },
                )
        }))
    }

    // The title rules' track (`match_track_in_album`); on a `measured`
    // download, a file the rules leave off its own slot may take it on the
    // album's lengths (`measured_slot`).
    async fn fallback_track_slot(
        &self,
        album: &Album,
        placement: &FilePlacement,
        tags: &MusicTags,
        measured: bool,
        candidates: &mut AlbumCandidates,
    ) -> Result<Option<SlotMatch>, ImportError> {
        let candidates = candidates.of(self.storage, album.id).await?;
        let slot = matching::placed(candidates, placement, tags);
        let found = matching::match_track_in_album(candidates, slot.disc, slot.track, tags);
        let off_its_slot = found
            .as_ref()
            .is_none_or(|found| found.agreement == SlotAgreement::Relocated);
        Ok(if measured && off_its_slot {
            matching::measured_slot(candidates, slot, tags).or(found)
        } else {
            found
        })
    }

    // `None` when either tag is absent or names no monitored library row — the untagged-import fallback's wrong-album guard.
    async fn match_album_by_tags(&self, tags: &MusicTags) -> Result<Option<Album>, ImportError> {
        let Some(album_title) = tags.album_title.as_deref() else {
            return Ok(None);
        };
        let Some(artist_name) = tags.album_artist.as_deref().or(tags.artist.as_deref()) else {
            return Ok(None);
        };
        let wanted_artist = cider_core::normalise_for_match(artist_name);
        if wanted_artist.is_empty() {
            return Ok(None);
        }
        let Some(artist) = self
            .storage
            .artists()
            .list()
            .await?
            .into_iter()
            .find(|artist| cider_core::normalise_for_match(&artist.name) == wanted_artist)
        else {
            return Ok(None);
        };
        let wanted_album = cider_core::normalise_for_match(album_title);
        if wanted_album.is_empty() {
            return Ok(None);
        }
        let album = self
            .storage
            .albums()
            .by_artist(artist.id)
            .await?
            .into_iter()
            .find(|album| cider_core::normalise_for_match(&album.title) == wanted_album);
        Ok(album.filter(|album| album.monitored))
    }

    // The album event is NOT emitted here. One turn, held by no caller, covers
    // the whole landing, so no file moves between the read of the folder and the
    // row; the track is read again on it, since it may have gone meanwhile.
    pub(super) async fn land_track(
        &self,
        landing: &Landing<'_>,
        held: HeldTrack,
    ) -> Result<MusicImportOutcome, ImportError> {
        let _turn = self.adoptions.turn().await;
        let track = reference::track(self.storage, landing.album.id, landing.track.id).await?;
        let landing = &Landing {
            track: &track,
            ..*landing
        };
        let context = self.album_context(landing.album).await?;
        let replaced = if held == HeldTrack::Settle && self.holds_a_file(track.id).await? {
            arrival::replace(
                self.storage,
                landing,
                &context.artist,
                context.compilation(),
            )
            .await?
        } else {
            None
        };
        if let Some(replaced) = replaced {
            Ok(replaced)
        } else {
            let folder =
                LandingFolder::read(self.storage, landing.album, &context.artist, &context.root)
                    .await?;
            let destination = match folder {
                LandingFolder::Home(home) => {
                    arrival::home_destination(self.storage, landing, &home, &context.artist).await?
                }
                LandingFolder::Scheme(folder) => {
                    let placement =
                        TitlePlacement::read(self.storage, landing.album, &context.artist).await?;
                    destination_for(landing, &placement, &folder)?
                }
            };
            self.land_at(landing, &destination, &context).await
        }
    }

    // The held check follows the destination's, so a re-walked download whose
    // file already is this track's stays SkippedIdentical.
    async fn land_at(
        &self,
        landing: &Landing<'_>,
        destination: &Path,
        context: &AlbumContext,
    ) -> Result<MusicImportOutcome, ImportError> {
        if fs::exists(destination).await? {
            self.resolve_collision(landing, destination, context).await
        } else if self.holds_a_file(landing.track.id).await? {
            Ok(landing.onto_a_held_track())
        } else {
            self.stage_and_persist(landing, destination, context).await
        }
    }

    // A destination that appears meanwhile is resolved as a collision.
    async fn stage_and_persist(
        &self,
        landing: &Landing<'_>,
        destination: &Path,
        context: &AlbumContext,
    ) -> Result<MusicImportOutcome, ImportError> {
        match self.place(landing, destination, context).await {
            Ok(()) => {
                self.persist_import(landing, destination, context.compilation())
                    .await
            }
            Err(ImportError::File(FileOpError::DestinationExists { .. })) => {
                self.resolve_collision(landing, destination, context).await
            }
            Err(err) => Err(err),
        }
    }

    // While names go into songs, a copy that carries them, so that no media
    // server ever sees the file without; one that cannot take them lands as it
    // came.
    async fn place(
        &self,
        landing: &Landing<'_>,
        destination: &Path,
        context: &AlbumContext,
    ) -> Result<(), ImportError> {
        if let Some(names) = self.names(landing, context).await? {
            let roots = self
                .storage
                .root_folders()
                .paths_for(MediaType::Music)
                .await?;
            let named = Move::new(landing.source.to_path_buf(), destination.to_path_buf());
            match moves::stage_moves(roots, vec![named.retagged(names)]).await {
                Ok(_landed) => return Ok(()),
                Err(err @ (FileOpError::Retag { .. } | FileOpError::NoSpace { .. })) => {
                    tracing::warn!(
                        source = %landing.source.display(),
                        error = %err,
                        cause = err.source(),
                        "an imported song could not take cider's names and lands as it came",
                    );
                }
                Err(err) => return Err(ImportError::File(err)),
            }
        }
        fs::staging::stage_and_commit(landing.source, destination)
            .await
            .map_err(ImportError::File)
    }

    // `None` while the switch is off, and for a format cider does not write.
    async fn names(
        &self,
        landing: &Landing<'_>,
        context: &AlbumContext,
    ) -> Result<Option<TitleTags>, ImportError> {
        if !self.storage.library_settings().get().await?.tag_music_files {
            return Ok(None);
        }
        TitlePlacement::read(self.storage, landing.album, &context.artist)
            .await?
            .retag(&Naming::new(landing.source, landing.track, landing.tags))
            .await
    }

    // A song at the name is told by its sound: this import's own copy can carry
    // other names than its source.
    async fn resolve_collision(
        &self,
        landing: &Landing<'_>,
        destination: &Path,
        context: &AlbumContext,
    ) -> Result<MusicImportOutcome, ImportError> {
        let recorded = self
            .storage
            .track_files()
            .by_path(&destination.display().to_string())
            .await?;
        let record = match &recorded {
            Some(file) if file.track_id == landing.track.id => DestinationRecord::Ours,
            Some(_) => DestinationRecord::Others,
            None => DestinationRecord::Unrecorded,
        };
        // An earlier pass's row (in the whole seconds storage keeps) is this file
        // already landed with no compare: a seeding download is walked at every
        // tick.
        let earlier_pass = record == DestinationRecord::Ours
            && recorded
                .as_ref()
                .is_some_and(|file| file.imported_at.as_second() < landing.now.as_second());
        let same_song = earlier_pass
            || record != DestinationRecord::Others
                && (fs::is_same_file(landing.source, destination).await?
                    || payload::is_landed_as(destination, landing.source).await?);
        let verdict = match record {
            DestinationRecord::Ours if same_song => CollisionVerdict::AlreadyLanded,
            DestinationRecord::Unrecorded if same_song => CollisionVerdict::AdoptInPlace,
            _ => CollisionVerdict::Conflict,
        };
        match verdict {
            CollisionVerdict::AlreadyLanded => {
                already_landed(landing, destination, context.compilation()).await
            }
            CollisionVerdict::AdoptInPlace if self.holds_a_file(landing.track.id).await? => {
                Ok(landing.onto_a_held_track())
            }
            CollisionVerdict::AdoptInPlace => {
                self.persist_import(landing, destination, context.compilation())
                    .await
            }
            CollisionVerdict::Conflict => {
                self.record_conflict_once(landing, destination, context)
                    .await
            }
        }
    }

    pub(super) async fn holds_a_file(&self, track_id: i64) -> Result<bool, ImportError> {
        Ok(!self
            .storage
            .track_files()
            .track_ids_with_files(&[track_id])
            .await?
            .is_empty())
    }

    // That idempotency stops a destination whose bytes never match its source from re-writing one conflict row and re-publishing one event on every poll tick (609k junk rows in production).
    async fn record_conflict_once(
        &self,
        landing: &Landing<'_>,
        destination: &Path,
        context: &AlbumContext,
    ) -> Result<MusicImportOutcome, ImportError> {
        let recorded = self
            .storage
            .track_history()
            .record_conflict_once(
                landing.track.id,
                &destination.display().to_string(),
                landing.now,
            )
            .await?;
        if recorded {
            self.events
                .publish(Event::TrackImportConflict(TrackImportConflict {
                    album_id: landing.album.id,
                    album: landing.album.title.clone(),
                    release_group_mbid: context.release_group_mbid.clone(),
                    source_path: landing.source.display().to_string(),
                    destination_path: destination.display().to_string(),
                }))
                .ok();
        }
        Ok(MusicImportOutcome::Conflict {
            album_id: landing.album.id,
            source: landing.source.display().to_string(),
            destination: destination.display().to_string(),
        })
    }

    // A failure in either write rolls back both.
    async fn persist_import(
        &self,
        landing: &Landing<'_>,
        destination: &Path,
        compilation: bool,
    ) -> Result<MusicImportOutcome, ImportError> {
        let size_bytes = landing::file_size(destination).await?;
        self.storage
            .track_files()
            .record_landed(&[landing.recorded(destination, size_bytes)], None)
            .await?;
        Ok(landing.imported(destination, size_bytes, compilation))
    }

    // Album grain, unlike the per-file movie and TV events: it runs once, after
    // the whole file loop, and an album whose files were all already in the
    // library sends no event and refreshes no media server.
    pub(super) async fn emit_album_events(
        &self,
        outcomes: &[MusicImportOutcome],
    ) -> Result<(), ImportError> {
        // Albums the pass imported or replaced a file in, in first-seen order;
        // a NoTrackMatch (no album), pure-skip or pure-conflict album fires no
        // import/partial event, and a payload lists landed paths only. The
        // landed payloads are captured per album so the event is built without
        // re-reading any file.
        let mut album_landed: BTreeMap<i64, Vec<LandedTrack>> = BTreeMap::new();
        let mut album_order: Vec<i64> = Vec::new();
        let mut imported_into: BTreeSet<i64> = BTreeSet::new();
        for outcome in outcomes {
            if let MusicImportOutcome::Imported { album_id, .. }
            | MusicImportOutcome::Replaced { album_id, .. } = outcome
            {
                imported_into.insert(*album_id);
            }
            if let (Some(album_id), Some(landed)) = (outcome.album_id(), outcome.landed()) {
                let entry = album_landed.entry(album_id).or_default();
                if entry.is_empty() {
                    album_order.push(album_id);
                }
                if !entry.iter().any(|l| l.track_id == landed.track_id) {
                    entry.push(landed.clone());
                }
            }
        }

        for album_id in album_order
            .into_iter()
            .filter(|album_id| imported_into.contains(album_id))
        {
            let landed = album_landed.remove(&album_id).unwrap_or_default();
            self.emit_one_album(album_id, landed).await?;
        }
        Ok(())
    }

    async fn emit_one_album(
        &self,
        album_id: i64,
        mut landed: Vec<LandedTrack>,
    ) -> Result<(), ImportError> {
        let album = reference::album(self.storage, album_id).await?;
        let context = self.album_context(&album).await?;
        let without_file = self.storage.tracks().wanted_without_file(album_id).await?;

        // Order the landed payloads by disc then track for a stable event.
        landed.sort_by_key(|l| (l.disc, l.track, l.track_id));
        let tracks: Vec<TrackPayload> = landed
            .into_iter()
            .map(|l| {
                // The per-track artist is carried in the payload only for a
                // compilation; a single-artist album's payload omits it.
                let artist = if context.compilation() {
                    l.artist
                } else {
                    None
                };
                TrackPayload::new(
                    l.disc,
                    l.track,
                    l.title,
                    artist,
                    l.path,
                    l.size_bytes,
                    l.quality,
                )
            })
            .collect();

        // Completeness: every wanted track (an optional track, not on the standard
        // edition, is not wanted) holds a file afterwards → full import; else
        // partial with the slots still without one listed. No silent full-import
        // on a gap.
        let missing: Vec<MissingTrack> = without_file
            .into_iter()
            .map(|track| MissingTrack {
                disc: track.disc_number,
                track: track.track_number,
                title: track.title,
            })
            .collect();

        // Refresh the media servers once per album (best-effort).
        self.refresh_libraries().await;

        let event = if missing.is_empty() {
            Event::AlbumImported(AlbumImported {
                album_id,
                album: album.title.clone(),
                artist_id: context.artist.id,
                artist: context.artist.name.clone(),
                release_group_mbid: context.release_group_mbid.clone(),
                compilation: context.compilation(),
                tracks,
            })
        } else {
            Event::AlbumImportedPartial(AlbumImportedPartial {
                album_id,
                album: album.title.clone(),
                artist_id: context.artist.id,
                artist: context.artist.name.clone(),
                release_group_mbid: context.release_group_mbid.clone(),
                compilation: context.compilation(),
                tracks,
                missing,
            })
        };
        self.events.publish(event).ok();
        Ok(())
    }

    pub(super) async fn album_context(&self, album: &Album) -> Result<AlbumContext, ImportError> {
        let artist = reference::album_artist(self.storage, album).await?;
        let root = reference::root_path(self.storage, artist.root_folder_id).await?;
        Ok(AlbumContext {
            artist,
            root,
            release_group_mbid: album.mb_id.as_ref().map(|id| id.as_str().to_owned()),
        })
    }

    async fn match_album(&self, release_group: &MbId) -> Result<Option<Album>, ImportError> {
        let Some(album) = self.storage.albums().by_mb_id(release_group).await? else {
            return Ok(None);
        };
        Ok(album.monitored.then_some(album))
    }

    // A failure or timeout is logged, never returned.
    async fn refresh_libraries(&self) {
        cider_mediaserver::refresh_all(
            self.notifiers,
            MediaType::Music,
            self.refresh_timeout,
            REFRESH_SITE,
        )
        .await;
    }
}

pub struct ResolvedFile {
    pub tags: MusicTags,
    pub slot: Option<AlbumSlot>,
}

impl ResolvedFile {
    fn claim(&self, file: usize) -> Option<Claim<'_>> {
        self.slot
            .as_ref()
            .map(|found| Claim::titled(file, &found.slot, &self.tags))
    }
}

pub struct AlbumSlot {
    pub album: Album,
    pub slot: SlotMatch,
}

// The candidate tracks of each album a download's files resolve to, read and prepared once per album however many files resolve to it.
#[derive(Default)]
pub struct AlbumCandidates {
    by_album: BTreeMap<i64, Vec<CandidateTrack>>,
    // Every track reads as holding no file, so a file names its track whatever it holds.
    files_ignored: bool,
}

impl AlbumCandidates {
    pub fn ignoring_files() -> Self {
        Self {
            by_album: BTreeMap::new(),
            files_ignored: true,
        }
    }

    // Read from `storage` only the first time the album is asked for.
    pub async fn of(
        &mut self,
        storage: &Storage,
        album_id: i64,
    ) -> Result<&[CandidateTrack], ImportError> {
        let candidates = match self.by_album.entry(album_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let tracks = storage.tracks().by_album(album_id).await?;
                let held = if self.files_ignored {
                    BTreeSet::new()
                } else {
                    storage
                        .track_files()
                        .album_track_ids_with_files(album_id)
                        .await?
                        .into_iter()
                        .collect()
                };
                entry.insert(CandidateTrack::prepare(tracks, &held))
            }
        };
        Ok(candidates)
    }
}

// `grab_id` is the grab whose download carried the file, recorded on its row; `None` when no grab did.
pub struct Landing<'a> {
    pub album: &'a Album,
    pub track: &'a Track,
    pub tags: &'a MusicTags,
    pub source: &'a Path,
    pub grab_id: Option<i64>,
    pub now: Timestamp,
}

impl Landing<'_> {
    pub fn recorded(&self, path: &Path, size_bytes: u64) -> NewTrackFile {
        NewTrackFile {
            track_id: self.track.id,
            path: path.display().to_string(),
            size_bytes,
            quality: self.tags.quality,
            parsed: None,
            imported_at: self.now,
            grab_id: self.grab_id,
        }
    }

    pub fn imported(&self, path: &Path, size_bytes: u64, compilation: bool) -> MusicImportOutcome {
        MusicImportOutcome::Imported {
            album_id: self.album.id,
            landed: self.landed(path, size_bytes, compilation),
        }
    }

    pub fn landed(&self, path: &Path, size_bytes: u64, compilation: bool) -> LandedTrack {
        landed_track(self, &path.display().to_string(), size_bytes, compilation)
    }

    pub fn onto_a_held_track(&self) -> MusicImportOutcome {
        MusicImportOutcome::ContestedSlot {
            album_id: self.album.id,
            track_id: self.track.id,
            source: self.source.display().to_string(),
            duration_ms: self.tags.length_ms(),
            held: true,
        }
    }

    pub fn title_as_written(&self, tracks: Vec<Track>) -> bool {
        let candidates = CandidateTrack::prepare(tracks, &BTreeSet::new());
        matching::title_as_written(self.source, self.tags, self.track, &candidates)
    }
}

// The per-track tag artist is captured only for a compilation (the dimension that uses it); a single-artist album carries `None`, so the payload never repeats the album artist per track.
fn landed_track(
    landing: &Landing<'_>,
    path: &str,
    size_bytes: u64,
    compilation: bool,
) -> LandedTrack {
    let artist = compilation.then(|| landing.tags.artist.clone()).flatten();
    LandedTrack {
        track_id: landing.track.id,
        disc: landing.track.disc_number,
        track: landing.track.track_number,
        title: landing.track.title.clone(),
        artist,
        path: path.to_owned(),
        source: landing.source.display().to_string(),
        size_bytes,
        quality: landing.tags.quality,
    }
}

fn destination_for(
    landing: &Landing<'_>,
    placement: &TitlePlacement<'_>,
    folder: &Path,
) -> Result<PathBuf, ImportError> {
    let destination = folder.join(placement.track_file_name(
        &landing::extension_lossy(landing.source),
        landing.track,
        landing.tags.artist.as_deref(),
    ));
    if !fs::path_within_limit(&destination) {
        return Err(landing::too_long(&destination));
    }
    Ok(destination)
}

// What a landing does with a track that holds a file: a better copy replaces
// it (`Settle`), or the track keeps it whatever the copy (`Keep`, the manual
// import's rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldTrack {
    Settle,
    Keep,
}

// Symlink-safe (`lstat` checks), and runs as ONE blocking task rather than a handoff per syscall.
pub async fn locate_audio_files(content_path: &Path) -> Result<Vec<PathBuf>, ImportError> {
    let root = content_path.to_path_buf();
    fs::blocking(content_path, move || {
        fs::importable_leaves_blocking(&root, is_importable_blocking).map_err(ImportError::File)
    })
    .await
}

// `lstat`, not `stat`: a torrent's symlink is refused before it can be linked
// out of the download.
pub fn is_importable_blocking(path: &Path) -> bool {
    let is_regular_file =
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file());
    if !is_regular_file {
        return false;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .and_then(AudioFormat::of_extension)
        .is_some()
}

async fn already_landed(
    landing: &Landing<'_>,
    destination: &Path,
    compilation: bool,
) -> Result<MusicImportOutcome, ImportError> {
    let path = destination.display().to_string();
    landing::file_size(destination)
        .await
        .map(|size_bytes| MusicImportOutcome::SkippedIdentical {
            album_id: landing.album.id,
            landed: landed_track(landing, &path, size_bytes, compilation),
        })
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use super::locate_audio_files;

    #[tokio::test]
    async fn locate_audio_files_filters_to_audio_extensions_sorted() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let album = dir.path().join("Album");
        std::fs::create_dir_all(&album).expect("mkdir");
        std::fs::write(album.join("01 - A.flac"), b"a").expect("a");
        std::fs::write(album.join("02 - B.mp3"), b"b").expect("b");
        std::fs::write(album.join("cover.jpg"), b"img").expect("jpg");
        std::fs::write(album.join("album.log"), b"log").expect("log");

        let found = locate_audio_files(&album).await.expect("scan");
        assert_eq!(
            vec![album.join("01 - A.flac"), album.join("02 - B.mp3")],
            found,
            "only the audio files, sorted; cover/log excluded",
        );
    }

    #[tokio::test]
    async fn locate_audio_files_walks_every_subfolder_and_lists_no_symlink() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let album = dir.path().join("Album");
        let scans = album.join("CD2").join("Scans");
        let outside = dir.path().join("Outside");
        for folder in [&scans, &outside] {
            std::fs::create_dir_all(folder).expect("mkdir");
        }
        for file in [
            album.join("01 - A.flac"),
            album.join("CD2").join("01 - B.mp3"),
            scans.join("cover.jpg"),
            scans.join("02 - C.flac"),
            outside.join("03 - D.flac"),
        ] {
            std::fs::write(&file, b"audio").expect("write");
        }
        std::os::unix::fs::symlink(&outside, album.join("Linked")).expect("link folder");
        let linked_file = album.join("04 - E.flac");
        std::os::unix::fs::symlink(outside.join("03 - D.flac"), &linked_file).expect("link file");

        let found = (
            locate_audio_files(&album).await.expect("scan dir"),
            locate_audio_files(&album.join("01 - A.flac"))
                .await
                .expect("scan file"),
            locate_audio_files(&linked_file)
                .await
                .expect("scan linked file"),
        );

        assert_eq!(
            (
                vec![
                    album.join("01 - A.flac"),
                    album.join("CD2").join("01 - B.mp3"),
                    scans.join("02 - C.flac"),
                ],
                vec![album.join("01 - A.flac")],
                Vec::<PathBuf>::new(),
            ),
            found,
            "every nested audio file, sorted; an audio content path is itself; a symlinked \
                 folder is not entered and a symlinked file is never listed",
        );
    }

    #[tokio::test]
    async fn an_audio_content_path_that_is_gone_is_the_source_missing() {
        let dir = tempfile::TempDir::new().expect("tempdir");

        let err = locate_audio_files(&dir.path().join("Gone"))
            .await
            .expect_err("a gone content path cannot be scanned");

        assert!(
            err.is_source_missing(),
            "a gone content path reads as the download gone: {err:?}"
        );
    }
}
