//! The music import pipeline, the library-scan adopt and the album rescan.
//!
//! [`MusicImportPipeline`] lands a download's files on an album's tracks and
//! emits one event per album, never per file; a track never takes a second
//! file, and a file that matches no track is reported, never landed.

mod arrival;
mod duplicates;
mod edition;
// A module, not re-exported items: its path names the boot pass apart from the import (`music::folder_split::run`).
pub mod folder_split;
mod item;
mod manual;
mod matching;
mod merging;
mod outcome;
mod own_length;
pub mod parse;
mod partial;
// A module for the same reason as `folder_split`.
pub mod rejudge;
mod settling;
pub mod tags;
// A module for the same reason as `folder_split`.
pub mod unrecorded;

pub use duplicates::{HeldFiles, LibraryCopies, Listening, TrackMove};
pub use edition::UnitFiles;
pub use item::{CopyNames, CoveredTrack, ItemHint, NameRule};
pub use manual::{
    DownloadFile, DownloadSummary, FileMapping, MappedFile, MappedImport, MappedOutcome, Placement,
    download_summary,
};
pub use matching::{AlbumIdentity, FoundBy, MATCHER_VERSION};
pub use merging::{WorkMerge, merge_one_work};
pub use outcome::{LandedTrack, MusicImportOutcome, RefusalReason, TrackRefusal};
pub use own_length::Listings;
pub use partial::{TookTrack, drop_partials};
pub use settling::{SettledCopy, settle_library_copies};

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use cider_core::{Album, Artist, AudioFormat, FileTitle, MbId, MediaType, Track, TrackFile};
use cider_download::DownloadClient;
use cider_events::{
    AlbumImported, AlbumImportedPartial, Event, EventBus, MissingTrack, TrackImportConflict,
    TrackPayload,
};
use cider_mediaserver::LibraryNotifier;
use cider_storage::{NewTrackFile, Storage};

use crate::AdoptionLock;
use crate::error::ImportError;
use crate::fs::{self, FileOpError, Presence};
use crate::landing::{self, CollisionVerdict, DestinationRecord};
use crate::music::duplicates::{FileClaim, HeldFile, Kept, TaggedSource, Verdict};
use crate::music::matching::{
    AlbumClaim, CandidateTrack, Claim, FileSite, ReadFile, SlotAgreement, SlotMatch,
};
use crate::music::parse::{FilePlacement, MusicTags, read_tags};
use crate::music::settling::TitlePlacement;
use crate::naming::{self, FolderMark, album_destination_dir};
use crate::place::{Destination, TitleFolder};
use crate::reference;
use crate::settle::fingerprint::{Listener, Program};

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
    storage: &'a Storage,
    events: &'a EventBus,
    notifiers: &'a [Arc<dyn LibraryNotifier>],
    refresh_timeout: Duration,
    adoptions: AdoptionLock,
    fingerprints: Option<&'a Program>,
}

impl<'a> MusicImportPipeline<'a> {
    /// A pipeline that replaces a held file only on a turn of `adoptions`, the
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
        let mut homes = AlbumHomes::default();
        for (index, (source, file)) in files.iter().zip(resolved).enumerate() {
            let outcome = match refused.remove(&index) {
                Some(refusal) => refusal.outcome(source),
                None => {
                    self.land_resolved(
                        source,
                        file,
                        contested.contains(&index),
                        hint.grab_id,
                        now,
                        &mut homes,
                    )
                    .await?
                }
            };
            outcomes.push(outcome);
        }

        // Phase 2: per album, decide complete-vs-partial and emit ONE event.
        self.emit_album_events(&outcomes, now).await?;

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
    async fn resolve_download(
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

    /// Explain why `source`, imported for album `album_id`, resolved no track
    /// of it: the disc and number it resolved to, its title tag, the title of
    /// the album's track at that slot, and the [`RefusalReason`]. It reads the
    /// tags and resolves the numbers the way the import does, but does not
    /// re-run the title rules: a file whose slot exists is reported as
    /// disagreeing with it. Meant for a file the import pinned to the album
    /// reported as [`MusicImportOutcome::NoTrackMatch`].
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
        homes: &mut AlbumHomes,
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
            homes,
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

    // The album event is NOT emitted here. A file of an album holding files lands
    // in the album's folder as the pass first read it, so one pass never splits
    // its files between two folders.
    async fn land_track(
        &self,
        landing: &Landing<'_>,
        homes: &mut AlbumHomes,
        held: HeldTrack,
    ) -> Result<MusicImportOutcome, ImportError> {
        let context = self.album_context(landing.album).await?;
        let replaced = if held == HeldTrack::Settle && self.holds_a_file(landing.track.id).await? {
            let _turn = self.adoptions.turn().await;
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
            let destination = match homes.of(self.storage, landing.album, &context).await? {
                LandingFolder::Home(home) => {
                    arrival::home_destination(self.storage, landing, home, &context.artist).await?
                }
                LandingFolder::Scheme(folder) => {
                    let placement =
                        TitlePlacement::read(self.storage, landing.album, &context.artist).await?;
                    destination_for(landing, &placement, folder)?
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
        let staged = fs::stage_and_commit(vec![(
            landing.source.to_path_buf(),
            destination.to_path_buf(),
        )])
        .await;
        match staged {
            Ok(()) => {
                self.persist_import(landing, destination, context.compilation())
                    .await
            }
            Err(FileOpError::DestinationExists { .. }) => {
                self.resolve_collision(landing, destination, context).await
            }
            Err(err) => Err(ImportError::File(err)),
        }
    }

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
        // already landed with no compare: the album enhancer rewrites the library
        // file in place, and a copy-mode library is not the download's inode.
        let earlier_pass = record == DestinationRecord::Ours
            && recorded
                .as_ref()
                .is_some_and(|file| file.imported_at.as_second() < landing.now.as_second());
        let verdict = if earlier_pass {
            CollisionVerdict::AlreadyLanded
        } else {
            record.judge(landing.source, destination).await?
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

    async fn holds_a_file(&self, track_id: i64) -> Result<bool, ImportError> {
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

    /// Adopt `files`, on-disk audio files the walk located inside a root
    /// folder (not re-validated), onto `album` where they lie, settling their
    /// duplicate copies of its tracks; the unit's rows and `album`'s monitored
    /// flag commit in one transaction.
    ///
    /// # Errors
    /// Any [`ImportError`] from a per-file tag read, size stat, or the recording
    /// transaction.
    pub async fn adopt_album_in_place(
        &self,
        album: &Album,
        files: &[PathBuf],
        now: Timestamp,
    ) -> Result<Vec<MusicImportOutcome>, ImportError> {
        let artist = reference::album_artist(self.storage, album).await?;
        let tracks = self.storage.tracks().by_album(album.id).await?;
        let mut held_files = HeldFiles::read(self.storage, album, &tracks).await?;
        let held = held_files.track_ids();
        let candidates = CandidateTrack::prepare(tracks, &held);
        let mut adoptees = Vec::with_capacity(files.len());
        for source in files {
            adoptees.push(self.adoptee(source, album, &artist, &candidates).await?);
        }
        let claimed: Vec<TaggedSource<'_>> =
            adoptees.iter().filter_map(Adoptee::claimed_file).collect();
        held_files.measure(&claimed).await?;
        let mut claims: Vec<FileClaim<'_>> = adoptees
            .iter()
            .enumerate()
            .filter_map(|(file, adoptee)| adoptee.claim(file, &held_files))
            .collect();
        if let Some(program) = self.fingerprints {
            held_files
                .listen(&mut claims, &mut Listener::new(program))
                .await;
        }
        let verdicts = held_files.settle(claims);
        let settled: Vec<Settled<'_>> = adoptees
            .into_iter()
            .enumerate()
            .map(|(index, adoptee)| adoptee.settle(album.id, verdicts.get(&index).copied(), &held))
            .collect();
        // Monitoring an album the adopt leaves incomplete would make tracks another
        // folder on disk may hold wanted.
        let seeds = !settled.is_empty()
            && held.is_empty()
            && settled.iter().all(Settled::ends_on_album)
            && self.leaves_complete(album.id, &settled).await?;
        let unit = settling::UnitRecord {
            storage: self.storage,
            album,
            artist: &artist,
            held: &held_files,
            seeds,
            leftovers: settling::Leftovers::IntoTheAlbum,
            now,
        };
        unit.record(settled).await
    }

    async fn leaves_complete(
        &self,
        album_id: i64,
        settled: &[Settled<'_>],
    ) -> Result<bool, ImportError> {
        let landing: BTreeSet<i64> = settled.iter().filter_map(Settled::landing_track).collect();
        let wanted = self.storage.tracks().wanted_by_album(album_id).await?;
        Ok(wanted.iter().all(|track| landing.contains(&track.id)))
    }

    async fn adoptee<'file>(
        &self,
        source: &'file Path,
        album: &Album,
        artist: &Artist,
        candidates: &[CandidateTrack],
    ) -> Result<Adoptee<'file>, ImportError> {
        let Some(path) = source.to_str() else {
            return Ok(Adoptee::NonUtf8Path {
                path: source.to_string_lossy().into_owned(),
            });
        };
        let adoptee = match self.storage.track_files().by_path(path).await? {
            Some(row)
                if candidates
                    .iter()
                    .any(|candidate| candidate.track.id == row.track_id) =>
            {
                Adoptee::Recorded
            }
            Some(_) => Adoptee::RecordedElsewhere {
                path: path.to_owned(),
            },
            None => {
                let facts = parse::read_tags_and_size(source).await?;
                let claim = matching::match_rescan_track(
                    source,
                    &facts.tags,
                    AlbumIdentity::of(album, artist),
                    FileSite::AdoptedUnit,
                    candidates,
                );
                let as_written = claim.slot().is_some_and(|slot| {
                    duplicates::title_as_written(source, &facts.tags, &slot.track, candidates)
                });
                Adoptee::Tagged(Box::new(TaggedFile {
                    source,
                    path: path.to_owned(),
                    tags: facts.tags,
                    size_bytes: facts.size_bytes,
                    claim,
                    as_written,
                }))
            }
        };
        Ok(adoptee)
    }

    // Album grain, unlike the per-file movie and TV events: it runs once, after
    // the whole file loop, and an album whose files were all already in the
    // library sends no event and refreshes no media server.
    async fn emit_album_events(
        &self,
        outcomes: &[MusicImportOutcome],
        now: Timestamp,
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
            self.emit_one_album(album_id, landed, now).await?;
        }
        Ok(())
    }

    async fn emit_one_album(
        &self,
        album_id: i64,
        mut landed: Vec<LandedTrack>,
        _now: Timestamp,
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
                // compilation (used in the file name there too); a single-artist
                // album's payload omits it.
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

    async fn album_context(&self, album: &Album) -> Result<AlbumContext, ImportError> {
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
    let canonical = scheme_folder(storage, &album, &artist, &root_path).await?;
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

struct UnrecordedFiles<'album> {
    storage: &'album Storage,
    album: &'album Album,
    artist: &'album Artist,
    held: HeldFiles,
    files: Vec<RescanFile>,
}

impl UnrecordedFiles<'_> {
    // A file whose verdict `carries_out` refuses yields and stays as it is.
    async fn settle<C>(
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
async fn unrecorded_files(
    storage: &Storage,
    folders: &BTreeSet<PathBuf>,
    owned: &BTreeSet<PathBuf>,
    album: &Album,
    artist: &Artist,
    candidates: &[CandidateTrack],
) -> Result<Vec<RescanFile>, ImportError> {
    let mut sources = BTreeSet::new();
    for folder in folders {
        sources.extend(locate_audio_files(folder).await?);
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

struct RescanFile {
    source: PathBuf,
    path: String,
    size_bytes: Option<u64>,
    tags: MusicTags,
    claim: Option<SlotMatch>,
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
            Some(slot) => settled_claim(SettledClaim {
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

async fn album_folders(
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

fn parent_folder(path: &str) -> Option<PathBuf> {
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

struct ResolvedFile {
    tags: MusicTags,
    slot: Option<AlbumSlot>,
}

impl ResolvedFile {
    fn claim(&self, file: usize) -> Option<Claim<'_>> {
        self.slot
            .as_ref()
            .map(|found| Claim::titled(file, &found.slot, &self.tags))
    }
}

struct AlbumSlot {
    album: Album,
    slot: SlotMatch,
}

enum Adoptee<'file> {
    NonUtf8Path { path: String },
    Recorded,
    RecordedElsewhere { path: String },
    Tagged(Box<TaggedFile<'file>>),
}

impl<'file> Adoptee<'file> {
    fn claimed_file(&self) -> Option<TaggedSource<'_>> {
        match self {
            Self::Tagged(tagged) if tagged.claim.slot().is_some() => Some(TaggedSource {
                source: tagged.source,
                tags: &tagged.tags,
            }),
            Self::Tagged(_)
            | Self::NonUtf8Path { .. }
            | Self::Recorded
            | Self::RecordedElsewhere { .. } => None,
        }
    }

    fn claim(&self, file: usize, held: &HeldFiles) -> Option<FileClaim<'_>> {
        match self {
            Self::Tagged(tagged) => {
                let size = tagged.size_bytes?;
                tagged.claim.slot().map(|slot| FileClaim {
                    file,
                    slot,
                    copy: held.copy_of(
                        tagged.source,
                        &tagged.tags,
                        size,
                        &slot.track,
                        tagged.as_written,
                    ),
                })
            }
            Self::NonUtf8Path { .. } | Self::Recorded | Self::RecordedElsewhere { .. } => None,
        }
    }

    fn settle(
        self,
        album_id: i64,
        verdict: Option<Verdict<'file>>,
        held: &BTreeSet<i64>,
    ) -> Settled<'file> {
        match self {
            Self::NonUtf8Path { path } => {
                Settled::Reported(MusicImportOutcome::SkippedNonUtf8Path { path })
            }
            Self::Recorded => Settled::Kept,
            Self::RecordedElsewhere { path } => {
                Settled::Reported(MusicImportOutcome::RecordedOnAnotherAlbum {
                    album_id,
                    source: path,
                })
            }
            Self::Tagged(file) => (*file).settle(album_id, verdict, held),
        }
    }
}

enum Settled<'file> {
    Kept,
    Reported(MusicImportOutcome),
    Lands(Box<Adoption<'file>>),
    Copy(Box<CopyOf<'file>>),
    Replaces {
        adoption: Box<Adoption<'file>>,
        held: &'file HeldFile,
    },
    TakesFromImage {
        adoption: Box<Adoption<'file>>,
        image: &'file HeldFile,
    },
}

impl Settled<'_> {
    const fn ends_on_album(&self) -> bool {
        matches!(
            self,
            Self::Kept
                | Self::Lands(_)
                | Self::Copy(_)
                | Self::Replaces { .. }
                | Self::TakesFromImage { .. }
        )
    }

    fn landing_track(&self) -> Option<i64> {
        match self {
            Self::Lands(adoption) | Self::TakesFromImage { adoption, .. } => {
                Some(adoption.track.id)
            }
            Self::Kept | Self::Reported(_) | Self::Copy(_) | Self::Replaces { .. } => None,
        }
    }
}

struct Adoption<'file> {
    source: &'file Path,
    track: Track,
    tags: MusicTags,
    as_written: bool,
}

struct CopyOf<'file> {
    source: &'file Path,
    path: String,
    track_id: i64,
    kept: Kept<'file>,
    duration_ms: Option<i64>,
}

impl<'file> Adoption<'file> {
    fn landing<'adoption>(
        &'adoption self,
        album: &'adoption Album,
        now: Timestamp,
    ) -> Landing<'adoption>
    where
        'file: 'adoption,
    {
        Landing {
            album,
            track: &self.track,
            tags: &self.tags,
            source: self.source,
            grab_id: None,
            now,
        }
    }
}

struct TaggedFile<'file> {
    source: &'file Path,
    path: String,
    tags: MusicTags,
    size_bytes: Option<u64>,
    claim: AlbumClaim,
    as_written: bool,
}

impl<'file> TaggedFile<'file> {
    fn settle(
        self,
        album_id: i64,
        verdict: Option<Verdict<'file>>,
        held: &BTreeSet<i64>,
    ) -> Settled<'file> {
        let Self {
            source,
            path,
            tags,
            size_bytes: _,
            claim,
            as_written,
        } = self;
        match claim {
            AlbumClaim::Slot(slot) => {
                let verdict = verdict.unwrap_or_else(|| Verdict::Yields {
                    held: held.contains(&slot.track.id),
                });
                settled_claim(SettledClaim {
                    album_id,
                    source,
                    path,
                    tags,
                    slot,
                    as_written,
                    verdict,
                })
            }
            AlbumClaim::NoSlot => {
                Settled::Reported(MusicImportOutcome::NoTrackMatch { source: path })
            }
            AlbumClaim::AnotherAlbum => {
                Settled::Reported(MusicImportOutcome::TaggedForAnotherAlbum {
                    album_id,
                    source: path,
                })
            }
        }
    }
}

struct SettledClaim<'file> {
    album_id: i64,
    source: &'file Path,
    path: String,
    tags: MusicTags,
    slot: SlotMatch,
    as_written: bool,
    verdict: Verdict<'file>,
}

fn settled_claim(claim: SettledClaim<'_>) -> Settled<'_> {
    let SettledClaim {
        album_id,
        source,
        path,
        tags,
        slot,
        as_written,
        verdict,
    } = claim;
    let track_id = slot.track.id;
    let duration_ms = tags.length_ms();
    let adoption = move || {
        Box::new(Adoption {
            source,
            track: slot.track,
            tags,
            as_written,
        })
    };
    match verdict {
        Verdict::Lands => Settled::Lands(adoption()),
        Verdict::Replaces { held } => Settled::Replaces {
            adoption: adoption(),
            held,
        },
        Verdict::TakesFromImage { image } => Settled::TakesFromImage {
            adoption: adoption(),
            image,
        },
        Verdict::Copy { kept } => Settled::Copy(Box::new(CopyOf {
            source,
            path,
            track_id,
            kept,
            duration_ms,
        })),
        Verdict::Yields { held } => Settled::Reported(MusicImportOutcome::ContestedSlot {
            album_id,
            track_id,
            source: path,
            duration_ms,
            held,
        }),
    }
}

// The candidate tracks of each album a download's files resolve to, read and prepared once per album however many files resolve to it.
#[derive(Default)]
struct AlbumCandidates {
    by_album: BTreeMap<i64, Vec<CandidateTrack>>,
    // Every track reads as holding no file, so a file names its track whatever it holds.
    files_ignored: bool,
}

impl AlbumCandidates {
    fn ignoring_files() -> Self {
        Self {
            by_album: BTreeMap::new(),
            files_ignored: true,
        }
    }

    // Read from `storage` only the first time the album is asked for.
    async fn of(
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
struct Landing<'a> {
    album: &'a Album,
    track: &'a Track,
    tags: &'a MusicTags,
    source: &'a Path,
    grab_id: Option<i64>,
    now: Timestamp,
}

impl Landing<'_> {
    fn recorded(&self, path: &Path, size_bytes: u64) -> NewTrackFile {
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

    fn imported(&self, path: &Path, size_bytes: u64, compilation: bool) -> MusicImportOutcome {
        MusicImportOutcome::Imported {
            album_id: self.album.id,
            landed: self.landed(path, size_bytes, compilation),
        }
    }

    fn landed(&self, path: &Path, size_bytes: u64, compilation: bool) -> LandedTrack {
        landed_track(self, &path.display().to_string(), size_bytes, compilation)
    }

    fn onto_a_held_track(&self) -> MusicImportOutcome {
        MusicImportOutcome::ContestedSlot {
            album_id: self.album.id,
            track_id: self.track.id,
            source: self.source.display().to_string(),
            duration_ms: self.tags.length_ms(),
            held: true,
        }
    }

    fn title_as_written(&self, tracks: Vec<Track>) -> bool {
        let candidates = CandidateTrack::prepare(tracks, &BTreeSet::new());
        duplicates::title_as_written(self.source, self.tags, self.track, &candidates)
    }
}

struct AlbumContext {
    artist: Artist,
    root: PathBuf,
    release_group_mbid: Option<String>,
}

impl AlbumContext {
    fn compilation(&self) -> bool {
        self.artist.is_various_artists()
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

async fn scheme_folder(
    storage: &Storage,
    album: &Album,
    artist: &Artist,
    root: &Path,
) -> Result<PathBuf, ImportError> {
    let artist_albums = storage.albums().by_artist(album.artist_id).await?;
    Ok(album_destination_dir(
        root,
        &artist.name,
        &album.title,
        album.released_at.map(naming::year_of),
        artist.is_various_artists(),
        FolderMark::of(album, &artist_albums).as_ref(),
    ))
}

enum LandingFolder {
    Home(TitleFolder),
    Scheme(PathBuf),
}

impl LandingFolder {
    async fn read(
        storage: &Storage,
        album: &Album,
        artist: &Artist,
        root: &Path,
    ) -> Result<Self, ImportError> {
        Ok(match duplicates::album_folder(storage, album.id).await? {
            Some(home) => Self::Home(home),
            None => Self::Scheme(scheme_folder(storage, album, artist, root).await?),
        })
    }
}

struct AlbumFolder {
    folder: LandingFolder,
    roots: Vec<PathBuf>,
}

impl AlbumFolder {
    async fn read(
        storage: &Storage,
        album: &Album,
        artist: &Artist,
        root: &Path,
    ) -> Result<Self, ImportError> {
        Ok(Self {
            roots: storage.root_folders().paths_for(MediaType::Music).await?,
            folder: LandingFolder::read(storage, album, artist, root).await?,
        })
    }

    fn destination(
        &self,
        placement: &TitlePlacement<'_>,
        track: &Track,
        extension: &str,
        track_artist: Option<&str>,
    ) -> Result<Destination, ImportError> {
        let name = placement.track_file_name(extension, track, track_artist);
        let home = match &self.folder {
            LandingFolder::Home(home) => home.clone(),
            LandingFolder::Scheme(folder) => {
                let scheme = folder.join(&name);
                TitleFolder::of(MediaType::Music, &scheme, &self.roots).ok_or_else(|| {
                    ImportError::InvalidReference {
                        kind: "root_folder",
                        detail: format!("{} lies under no music root folder", scheme.display()),
                    }
                })?
            }
        };
        let path = home.path().join(name);
        Destination::in_home(home, &path).map_err(|overlong| landing::too_long(&overlong))
    }
}

// Each album's folder as a pass first read it, read once per album however
// many files of the pass land on it.
#[derive(Default)]
struct AlbumHomes {
    by_album: BTreeMap<i64, LandingFolder>,
}

impl AlbumHomes {
    async fn of(
        &mut self,
        storage: &Storage,
        album: &Album,
        context: &AlbumContext,
    ) -> Result<&LandingFolder, ImportError> {
        Ok(match self.by_album.entry(album.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry
                .insert(LandingFolder::read(storage, album, &context.artist, &context.root).await?),
        })
    }
}

// What a landing does with a track that holds a file: a better copy replaces
// it (`Settle`), or the track keeps it whatever the copy (`Keep`, the manual
// import's rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldTrack {
    Settle,
    Keep,
}

// Symlink-safe (`lstat` checks), and runs as ONE blocking task rather than a handoff per syscall.
async fn locate_audio_files(content_path: &Path) -> Result<Vec<PathBuf>, ImportError> {
    let root = content_path.to_path_buf();
    fs::blocking(content_path, move || {
        fs::importable_leaves_blocking(&root, is_importable_blocking).map_err(ImportError::File)
    })
    .await
}

// `lstat`, not `stat`: a torrent's symlink is refused before it can be linked
// out of the download.
pub(crate) fn is_importable_blocking(path: &Path) -> bool {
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
