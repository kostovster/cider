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
mod merging;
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
pub use merging::{WorkMerge, merge_one_work};
pub use own_length::Listings;
pub use partial::{TookTrack, drop_partials};
pub use settling::{SettledCopy, settle_library_copies};

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use cider_core::{
    Album, Artist, AudioFormat, FileTitle, MbId, MediaType, QualityTier, SlotTitle, Track,
    TrackFile,
};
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
use crate::music::parse::{FilePlacement, FileSlot, MusicTags, read_tags};
use crate::music::settling::TitlePlacement;
use crate::naming::{self, FolderMark, album_destination_dir};
use crate::place::{Destination, TitleFolder};
use crate::reference;
use crate::settle::fingerprint::{Listener, Program};

/// The MusicBrainz "Various Artists" special-purpose artist mbid.
///
/// An album whose cider artist row carries this `mb_id` is a compilation: it
/// routes to `Compilations/` and uses the per-track artist only in the file
/// name.
pub const VARIOUS_ARTISTS_MBID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

/// The version of the rules that match a music file to a track of its album.
///
/// Bump it in the change that alters what any file matches. The music import
/// loop records it on each grab it judges and on the blocklist entry of a
/// release it refused, and a newer version judges those releases afresh.
pub const MATCHER_VERSION: i64 = 12;

const REFRESH_SITE: &str = "music_import";

const AS_WRITTEN: usize = 0;

const LENGTH_TOLERANCE: Duration = Duration::from_secs(2);

const MIN_MEASURED_FILES: usize = 4;

const AGREEING_SHARE_NUMERATOR: usize = 9;

const AGREEING_SHARE_DENOMINATOR: usize = 10;

/// A track that landed (fresh import or idempotent skip/adopt).
///
/// Carries everything the album-grain event payload needs — captured during the
/// per-file loop so the Phase-2 event build never re-reads the file's tags (the
/// tag artist, load-bearing for a compilation's payload, is gone by then).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedTrack {
    /// The track id the file backs.
    pub track_id: i64,
    /// Disc number of the track.
    pub disc: u16,
    /// Track number of the track within its disc.
    pub track: u16,
    /// Track title.
    pub title: String,
    /// Per-track artist from the file's own tag (carried for a compilation's
    /// file-name + payload). `None` when the tag named no artist.
    pub artist: Option<String>,
    /// The stored file's library path.
    pub path: String,
    /// The file it landed from: a download's, or where a library file lay.
    pub source: String,
    /// The stored file's size in bytes.
    pub size_bytes: u64,
    /// The resolved quality tier, when classified.
    pub quality: Option<QualityTier>,
}

/// What the music import, the adopt or a rescan did with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MusicImportOutcome {
    /// A fresh track file landed in the library.
    Imported {
        /// The album id the track belongs to.
        album_id: i64,
        /// The landed track's payload data.
        landed: LandedTrack,
    },
    /// The destination existed with byte-identical content, or held this track's
    /// file from an earlier pass (possibly rewritten in place since); the
    /// re-import was an idempotent no-op (or the file was adopted into the DB if
    /// it had no row).
    SkippedIdentical {
        /// The album id the track belongs to.
        album_id: i64,
        /// The skipped/adopted track's payload data.
        landed: LandedTrack,
    },
    /// The destination held another file — other bytes, or a file recorded for
    /// another track; nothing was imported and a conflict event was emitted
    /// (never overwrite).
    Conflict {
        /// The album id the track belongs to.
        album_id: i64,
        /// The source path that could not be imported.
        source: String,
        /// The conflicting destination path.
        destination: String,
    },
    /// The file resolved no `(album, disc, track)` match — neither the strict
    /// release-group path nor the ID3 fallback resolved an album, or no track sits
    /// at its resolved slot / title. It did NOT land at track 0 and did NOT abort
    /// its siblings (fail-loud).
    NoTrackMatch {
        /// The source file that matched no track.
        source: String,
    },
    /// The file of a grabbed download claimed its own track number and lies
    /// more than 10 s from every length MusicBrainz lists for that track, so it
    /// landed nowhere.
    LengthRefused {
        /// The album id the refused track belongs to.
        album_id: i64,
        /// The track the file claimed.
        track_id: i64,
        /// The refused file.
        source: String,
        /// The file's length in milliseconds.
        file_ms: i64,
        /// The track's stored length in milliseconds.
        track_ms: i64,
    },
    /// The file matched a track of the album and nothing landed: the track
    /// already holds a recorded file, or the file's claim yielded when its file
    /// set settled (another file claims the track more strongly, or a claim as
    /// strong competes for it; in the import two claims as written both stand,
    /// and the first to land takes the track). Unlike a [`Self::NoTrackMatch`]
    /// the file did match a track of the album.
    ContestedSlot {
        /// The album id the contested track belongs to.
        album_id: i64,
        /// The contested track's id.
        track_id: i64,
        /// The source file whose claim yielded.
        source: String,
        /// The source file's length in milliseconds, when its stream declares
        /// one.
        duration_ms: Option<i64>,
        /// Whether the track already holds a recorded file; otherwise the claim
        /// yielded to another claim of the file set.
        held: bool,
    },
    /// The file held what the file its track keeps holds, as well or worse,
    /// and was deleted from disk.
    RemovedAsCopy {
        /// The album id the copy's track belongs to.
        album_id: i64,
        /// The track whose kept file holds the copy's content.
        track_id: i64,
        /// The deleted copy.
        source: String,
        /// The file the track keeps.
        kept: String,
    },
    /// The file was a better copy of its track's recorded file: it took the
    /// track, and the replaced file was deleted from disk.
    Replaced {
        /// The album id the track belongs to.
        album_id: i64,
        /// The better copy's payload data, at the path it lies at now.
        landed: LandedTrack,
        /// The replaced file.
        replaced: String,
    },
    /// The file is already recorded on a track of another album; that record
    /// stays as it is and nothing landed.
    RecordedOnAnotherAlbum {
        /// The album id the adopt was for.
        album_id: i64,
        /// The file another album records.
        source: String,
    },
    /// The adopt read a file whose tags name another album and whose title
    /// lands on no track of the adopted album. Nothing landed.
    TaggedForAnotherAlbum {
        /// The album id the adopt was for.
        album_id: i64,
        /// The file whose tags name another album.
        source: String,
    },
    /// The file's path is not valid UTF-8, so it cannot be stored losslessly in
    /// the `TEXT` `path` column — skipped, never adopted, so two
    /// distinct non-UTF-8 paths can never collide on one lossy `U+FFFD` key.
    SkippedNonUtf8Path {
        /// A lossy rendering of the skipped path, for the run summary only —
        /// never stored and never used as an idempotency key.
        path: String,
    },
}

impl MusicImportOutcome {
    /// The album this outcome landed a file on, a better copy replacing a held
    /// file included; `None` for any other outcome.
    #[must_use]
    pub const fn landed_album_id(&self) -> Option<i64> {
        match self {
            Self::Imported { album_id, .. } | Self::Replaced { album_id, .. } => Some(*album_id),
            Self::SkippedIdentical { .. }
            | Self::RemovedAsCopy { .. }
            | Self::Conflict { .. }
            | Self::NoTrackMatch { .. }
            | Self::LengthRefused { .. }
            | Self::ContestedSlot { .. }
            | Self::RecordedOnAnotherAlbum { .. }
            | Self::TaggedForAnotherAlbum { .. }
            | Self::SkippedNonUtf8Path { .. } => None,
        }
    }

    const fn album_id(&self) -> Option<i64> {
        match self {
            Self::Imported { album_id, .. }
            | Self::SkippedIdentical { album_id, .. }
            | Self::Conflict { album_id, .. }
            | Self::LengthRefused { album_id, .. }
            | Self::ContestedSlot { album_id, .. }
            | Self::RemovedAsCopy { album_id, .. }
            | Self::Replaced { album_id, .. }
            | Self::RecordedOnAnotherAlbum { album_id, .. }
            | Self::TaggedForAnotherAlbum { album_id, .. } => Some(*album_id),
            Self::NoTrackMatch { .. } | Self::SkippedNonUtf8Path { .. } => None,
        }
    }

    const fn landed(&self) -> Option<&LandedTrack> {
        match self {
            Self::Imported { landed, .. }
            | Self::SkippedIdentical { landed, .. }
            | Self::Replaced { landed, .. } => Some(landed),
            Self::Conflict { .. }
            | Self::NoTrackMatch { .. }
            | Self::LengthRefused { .. }
            | Self::ContestedSlot { .. }
            | Self::RemovedAsCopy { .. }
            | Self::RecordedOnAnotherAlbum { .. }
            | Self::TaggedForAnotherAlbum { .. }
            | Self::SkippedNonUtf8Path { .. } => None,
        }
    }
}

/// What a file's tags may name an album by: its release group, title and
/// artist.
#[derive(Debug, Clone, Copy)]
pub struct AlbumIdentity<'names> {
    release_group: Option<&'names MbId>,
    title: &'names str,
    artist: Option<&'names str>,
}

impl<'names> AlbumIdentity<'names> {
    /// The identity of the stored `album` by `artist`.
    #[must_use]
    pub fn of(album: &'names Album, artist: &'names Artist) -> Self {
        Self {
            release_group: album.mb_id.as_ref(),
            title: &album.title,
            artist: Some(&artist.name),
        }
    }

    /// The identity of an album the library does not hold yet: the release
    /// group `release_group` titled `title`, credited to `artist` when known.
    #[must_use]
    pub const fn listed(
        release_group: &'names MbId,
        title: &'names str,
        artist: Option<&'names str>,
    ) -> Self {
        Self {
            release_group: Some(release_group),
            title,
            artist,
        }
    }
}

/// Why a file resolved no track of its album, as
/// [`MusicImportPipeline::explain_refusal`] reconstructs it for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRefusal {
    /// The disc the file resolved to: its tag, its name, an enclosing `Disc N`
    /// folder, else 1.
    pub disc: u16,
    /// The track number the file resolved to (its tag, else its name), when
    /// one did.
    pub track: Option<u16>,
    /// The file's title tag, when tagged.
    pub tag_title: Option<String>,
    /// The title of the album's track at `(disc, track)`, when it has one.
    pub slot_title: Option<String>,
    /// Why no track took the file.
    pub reason: RefusalReason,
}

/// Why a file resolved no track of its album.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    /// The album is no longer in the library.
    NoAlbum,
    /// No track number resolved from the tags or the file name. A file without
    /// a release-group tag can still take a track by its title alone, and did
    /// not: its title agrees with no single track of its disc.
    NoTrackNumber,
    /// The album has no track at the resolved disc and number, and relocation
    /// (by recording id, by the number counted straight through the discs, or
    /// by title) found none either.
    NoSlot,
    /// The album's track at the resolved slot carries a title the file's does
    /// not agree with.
    TitleDisagrees,
    /// The album has a track at the resolved slot, and the file carries no
    /// title tag to compare with it.
    Untitled,
}

impl RefusalReason {
    /// The reason as the operator reads it in a log line.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoAlbum => "the album is not in the library",
            Self::NoTrackNumber => "no track number resolved from the tags or the file name",
            Self::NoSlot => {
                "the album has no track at this disc and number, and none to relocate it to"
            }
            Self::TitleDisagrees => "the title disagrees with the track at this disc and number",
            Self::Untitled => {
                "the file has no title tag to compare with the track at this disc and number"
            }
        }
    }
}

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
        let contested = contested_tracks(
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
    /// [`ImportError::NoMediaFile`] when no selected file is audio cider
    /// imports, a file-op `NotFound` when the download or a selected file is
    /// gone, or any lookup, storage or file failure.
    pub async fn on_item_download_complete(
        &self,
        client: &dyn DownloadClient,
        external_id: &str,
        hint: &ItemHint,
        now: Timestamp,
    ) -> Result<Vec<MusicImportOutcome>, ImportError> {
        let item = landing::locate_item(client, external_id).await?;
        item::import(self, &item, hint, now).await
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
            Some(album_id) => lengths_agree(candidates.of(self.storage, album_id).await?, &read),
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
        let refusal = track_refusal(candidates, album.is_some(), &placement, &tags);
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
        let slot = placed(candidates, placement, tags);
        Ok(slot.track.and_then(|track_number| {
            candidates
                .iter()
                .find(|candidate| candidate.is_at(slot.disc, track_number))
                .map_or_else(
                    || relocate(candidates, track_number, tags),
                    |own| {
                        let file_title = tags
                            .title
                            .as_deref()
                            .and_then(|title| FileTitle::new(title, Some(track_number)));
                        if tags_name_another_track(candidates, own, tags, file_title.as_ref()) {
                            match_track_in_album(candidates, slot.disc, Some(track_number), tags)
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
        let slot = placed(candidates, placement, tags);
        let found = match_track_in_album(candidates, slot.disc, slot.track, tags);
        let off_its_slot = found
            .as_ref()
            .is_none_or(|found| found.agreement == SlotAgreement::Relocated);
        Ok(if measured && off_its_slot {
            measured_slot(candidates, slot, tags).or(found)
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
                let claim = match_rescan_track(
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
        let claim = match_rescan_track(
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

// A file neither vouched for nor naming the album is a no-match (IGNORE), but for an untitled file in the adopt whose file name gives its own slot's title, so a stray file that merely shares a disc/track slot is never adopted.
fn match_rescan_track(
    source: &Path,
    tags: &MusicTags,
    album: AlbumIdentity<'_>,
    site: FileSite,
    candidates: &[CandidateTrack],
) -> AlbumClaim {
    let placement = FilePlacement::read(source, &landing::file_stem_lossy(source));
    let slot = placed(candidates, &placement, tags);
    let titled = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, slot.track))
        .is_some();
    let named = rescan_identity_matches(tags, album, site);
    let vouched = titled
        && match site {
            FileSite::Unvouched => false,
            FileSite::OwnedFolder => tags.album_release_group_mbid.is_none(),
            // The adopt already chose this album for the unit, so a title
            // landing on one of its tracks outweighs whatever album the tags name.
            FileSite::AdoptedUnit => !named,
        };
    let refused = || {
        if tags.names_an_album() {
            AlbumClaim::AnotherAlbum
        } else {
            AlbumClaim::NoSlot
        }
    };
    let claim = || match_track_in_album(candidates, slot.disc, slot.track, tags);
    match site {
        FileSite::AdoptedUnit if !titled && !named => {
            named_by_file_name(candidates, source, slot, tags)
                .map_or_else(refused, AlbumClaim::Slot)
        }
        _ if !vouched && !named => refused(),
        FileSite::AdoptedUnit if vouched => claim()
            .filter(|found| {
                tags.track
                    .is_none_or(|number| number == found.track.track_number)
            })
            .map_or_else(refused, AlbumClaim::Slot),
        FileSite::Unvouched | FileSite::OwnedFolder | FileSite::AdoptedUnit => {
            claim().map_or(AlbumClaim::NoSlot, AlbumClaim::Slot)
        }
    }
}

fn named_by_file_name(
    candidates: &[CandidateTrack],
    source: &Path,
    slot: FileSlot,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let number = slot.track?;
    let own = candidates
        .iter()
        .find(|candidate| candidate.is_at(slot.disc, number))?;
    let stem = landing::file_stem_lossy(source);
    let name_title = FileTitle::new(parse::name_title(&stem, slot)?, Some(number))?;
    let names_another = candidates
        .iter()
        .filter(|candidate| candidate.track.id != own.track.id)
        .any(|candidate| names(&name_title, candidate));
    (name_title.decorations_to_agree(&own.title) == Some(AS_WRITTEN)
        && !names_another
        && !tags_name_another_track(candidates, own, tags, None))
    .then(|| SlotMatch::exact(own.track.clone()))
}

#[derive(Debug, PartialEq, Eq)]
enum AlbumClaim {
    Slot(SlotMatch),
    NoSlot,
    AnotherAlbum,
}

impl AlbumClaim {
    const fn slot(&self) -> Option<&SlotMatch> {
        match self {
            Self::Slot(slot) => Some(slot),
            Self::NoSlot | Self::AnotherAlbum => None,
        }
    }

    fn into_slot(self) -> Option<SlotMatch> {
        match self {
            Self::Slot(slot) => Some(slot),
            Self::NoSlot | Self::AnotherAlbum => None,
        }
    }
}

#[derive(Clone, Copy)]
enum FileSite {
    Unvouched,
    OwnedFolder,
    AdoptedUnit,
}

struct PlacedRefusal<'c> {
    disc: u16,
    track: Option<u16>,
    slot: Option<&'c CandidateTrack>,
    reason: RefusalReason,
}

fn track_refusal<'c>(
    candidates: &'c [CandidateTrack],
    album_present: bool,
    placement: &FilePlacement,
    tags: &MusicTags,
) -> PlacedRefusal<'c> {
    let FileSlot { disc, track } = placed(candidates, placement, tags);
    let slot = track.and_then(|track| {
        candidates
            .iter()
            .find(|candidate| candidate.is_at(disc, track))
    });
    let titled = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, track))
        .is_some();
    let reason = match (album_present, track.is_some(), slot.is_some(), titled) {
        (false, _, _, _) => RefusalReason::NoAlbum,
        (true, false, _, _) => RefusalReason::NoTrackNumber,
        (true, true, false, _) => RefusalReason::NoSlot,
        (true, true, true, true) => RefusalReason::TitleDisagrees,
        (true, true, true, false) => RefusalReason::Untitled,
    };
    PlacedRefusal {
        disc,
        track,
        slot,
        reason,
    }
}

fn placed(candidates: &[CandidateTrack], placement: &FilePlacement, tags: &MusicTags) -> FileSlot {
    placement.slot(tags, |disc_number, track_number| {
        candidates
            .iter()
            .any(|candidate| candidate.is_at(disc_number, track_number))
    })
}

fn rescan_identity_matches(tags: &MusicTags, album: AlbumIdentity<'_>, site: FileSite) -> bool {
    let same_group = tags
        .album_release_group_mbid
        .as_ref()
        .zip(album.release_group)
        .is_some_and(|(tagged, stored)| tagged.as_str() == stored.as_str());
    let same_title = tags.album_title.as_deref().is_some_and(|title| match site {
        FileSite::AdoptedUnit => cider_core::album_titles_agree(title, album.title),
        FileSite::Unvouched | FileSite::OwnedFolder => {
            cider_core::normalise_for_match(title) == cider_core::normalise_for_match(album.title)
        }
    });
    // The adopt already chose this album for the unit, so an untagged file's album tag vouches for it.
    let same_artist = matches!(site, FileSite::AdoptedUnit)
        && tags.album_release_group_mbid.is_none()
        || tags
            .album_artist
            .as_deref()
            .or(tags.artist.as_deref())
            .zip(album.artist)
            .is_some_and(|(tagged, name)| {
                cider_core::normalise_for_match(tagged) == cider_core::normalise_for_match(name)
            });
    same_group || (same_title && same_artist)
}

struct ReadFile {
    tags: MusicTags,
    placement: FilePlacement,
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

/// What placed a file on its track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundBy {
    /// The file's number, its own slot's or counted straight through the discs.
    Number,
    /// The file's title.
    Title,
    /// The file's recording id, its title not agreeing as written.
    Recording,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SlotMatch {
    track: Track,
    agreement: SlotAgreement,
    found_by: FoundBy,
}

impl SlotMatch {
    const fn exact(track: Track) -> Self {
        Self {
            track,
            agreement: SlotAgreement::Exact,
            found_by: FoundBy::Number,
        }
    }

    const fn variant(track: Track) -> Self {
        Self {
            track,
            agreement: SlotAgreement::Decorated,
            found_by: FoundBy::Number,
        }
    }

    // The slot matched with `decorations` set aside: as written at zero.
    const fn with_decorations(track: Track, decorations: usize) -> Self {
        Self {
            track,
            agreement: if decorations == 0 {
                SlotAgreement::Exact
            } else {
                SlotAgreement::Decorated
            },
            found_by: FoundBy::Number,
        }
    }

    fn found_by(self, found_by: FoundBy) -> Self {
        Self { found_by, ..self }
    }

    // Every claim the file's own number places stays unrelocated; a move by
    // number goes straight through the discs and is relocated.
    fn at_own_number(&self) -> bool {
        self.found_by == FoundBy::Number && self.agreement != SlotAgreement::Relocated
    }

    const fn relocated(track: Track, found_by: FoundBy) -> Self {
        Self {
            track,
            agreement: SlotAgreement::Relocated,
            found_by,
        }
    }
}

// One file's claim in a file set: the file's position in the set, the slot it
// claims, and its title read as a twin key (two files of one title on one
// track are copies of one recording).
struct Claim<'claim> {
    file: usize,
    slot: &'claim SlotMatch,
    twin: Option<String>,
}

impl<'claim> Claim<'claim> {
    const fn untitled(file: usize, slot: &'claim SlotMatch) -> Self {
        Self {
            file,
            slot,
            twin: None,
        }
    }

    fn titled(file: usize, slot: &'claim SlotMatch, tags: &MusicTags) -> Self {
        Self {
            file,
            slot,
            twin: tags
                .title
                .as_deref()
                .map(cider_core::normalise_for_match)
                .filter(|title| !title.is_empty()),
        }
    }
}

// The files of an import's set whose claims yield: a claim on a track another
// file claims more strongly (as written over decorated, either over
// relocated), or among two or more claims of the strongest kind on one track,
// unless they are claims as written of different titles, which all stand, or
// twins of one title, of which the first stands. Nothing is held out.
fn contested_tracks<'claim, I>(claims: I) -> BTreeSet<usize>
where
    I: IntoIterator<Item = Claim<'claim>>,
{
    let mut by_track = BTreeMap::<i64, Vec<Claim<'claim>>>::new();
    for claim in claims {
        by_track.entry(claim.slot.track.id).or_default().push(claim);
    }
    let mut contested = BTreeSet::new();
    for mut claims in by_track.into_values() {
        claims.sort_by_key(|claim| (claim.slot.agreement, claim.file));
        let strongest = claims
            .first()
            .map_or(SlotAgreement::Exact, |claim| claim.slot.agreement);
        let (rivals, weaker): (Vec<Claim<'claim>>, Vec<Claim<'claim>>) = claims
            .into_iter()
            .partition(|claim| claim.slot.agreement == strongest);
        contested.extend(weaker.iter().map(|claim| claim.file));
        let standing = standing_in_import(&rivals, strongest);
        contested.extend(
            rivals
                .iter()
                .map(|claim| claim.file)
                .filter(|file| !standing.contains(file)),
        );
    }
    contested
}

// `rivals` are in file order, all of `agreement`.
fn standing_in_import(rivals: &[Claim<'_>], agreement: SlotAgreement) -> Vec<usize> {
    let first_of_its_title = |index: usize| {
        let claim = &rivals[index];
        claim.twin.is_none()
            || !rivals[..index]
                .iter()
                .any(|earlier| earlier.twin == claim.twin)
    };
    let one_recording = rivals.first().is_some_and(|first| {
        first.twin.is_some() && rivals.iter().all(|claim| claim.twin == first.twin)
    });
    if agreement == SlotAgreement::Exact || one_recording {
        (0..rivals.len())
            .filter(|&index| first_of_its_title(index))
            .map(|index| rivals[index].file)
            .collect()
    } else {
        rivals
            .first()
            .filter(|_| rivals.len() == 1)
            .map(|claim| vec![claim.file])
            .unwrap_or_default()
    }
}

fn first_claims(claims: &[Option<&SlotMatch>]) -> Vec<bool> {
    let mut groups: BTreeMap<(i64, SlotAgreement), (usize, &SlotMatch)> = BTreeMap::new();
    for (file, slot) in claims
        .iter()
        .enumerate()
        .filter_map(|(file, claim)| claim.map(|slot| (file, slot)))
    {
        groups
            .entry((slot.track.id, slot.agreement))
            .or_insert((file, slot));
    }
    // One claim per track and agreement: only a stronger agreement makes one yield.
    let yielding = contested_tracks(
        groups
            .values()
            .map(|&(file, slot)| Claim::untitled(file, slot)),
    );
    let standing: BTreeSet<(i64, SlotAgreement)> = groups
        .into_iter()
        .filter(|(_, (file, _))| !yielding.contains(file))
        .map(|(group, _)| group)
        .collect();
    let mut proposed = BTreeSet::new();
    claims
        .iter()
        .map(|claim| {
            claim.is_some_and(|slot| {
                standing.contains(&(slot.track.id, slot.agreement))
                    && proposed.insert(slot.track.id)
            })
        })
        .collect()
}

struct CandidateTrack {
    track: Track,
    title: SlotTitle,
    // Held a recorded file when read (never, with files ignored); a renumber never lands on it.
    filled: bool,
}

impl CandidateTrack {
    fn prepare(tracks: Vec<Track>, held: &BTreeSet<i64>) -> Vec<Self> {
        tracks
            .into_iter()
            .map(|track| Self {
                title: SlotTitle::new(&track.title),
                filled: held.contains(&track.id),
                track,
            })
            .collect()
    }

    const fn is_at(&self, disc_number: u16, track_number: u16) -> bool {
        self.track.disc_number == disc_number && self.track.track_number == track_number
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

// How a file's title agreed with the track slot it resolved to, ordered strongest first (`contested_tracks` ranks competing claims by it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SlotAgreement {
    Exact,
    Decorated,
    Relocated,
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
        is_various_artists(&self.artist)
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

fn match_track_in_album(
    candidates: &[CandidateTrack],
    disc_number: u16,
    track_number: Option<u16>,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let file_title = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, track_number));

    if let Some(track_number) = track_number {
        return candidates
            .iter()
            .find(|candidate| candidate.is_at(disc_number, track_number))
            .map_or_else(
                || relocate(candidates, track_number, tags),
                |slot| {
                    match_numbered_slot(candidates, slot, file_title.as_ref())
                        .or_else(|| approximate(candidates, slot, file_title.as_ref()?, tags))
                        .or_else(|| renumber(candidates, tags, file_title.as_ref()?))
                },
            );
    }

    // No track number anywhere: resolve by a UNIQUE title match on this disc.
    let file_title = file_title?;
    titled_alike(candidates, disc_number, &file_title)
}

fn relocate(
    candidates: &[CandidateTrack],
    track_number: u16,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let file_title = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, Some(track_number)));
    let placed = match recording_move(candidates, tags) {
        RecordingMove::To(found) => Some((
            found.track.clone(),
            by_recording(file_title.as_ref(), found),
        )),
        RecordingMove::Refused => None,
        RecordingMove::Unnamed => file_title.as_ref().and_then(|file_title| {
            // A multi-disc album downloaded as one flat disc numbers its tracks straight through.
            straight_through(candidates, track_number)
                .and_then(|slot| match_numbered_slot(candidates, slot, Some(file_title)))
                .map(|slot| (slot.track, FoundBy::Number))
                .or_else(|| {
                    titled_as_written(candidates, file_title)
                        .filter(|found| length_matches(tags.duration, &found.track) != Some(false))
                        .map(|found| (found.track.clone(), FoundBy::Title))
                })
        }),
    };
    placed.map(|(track, found_by)| SlotMatch::relocated(track, found_by))
}

// A recording id places the file, but a title agreeing as written is the evidence shown.
fn by_recording(file_title: Option<&FileTitle>, found: &CandidateTrack) -> FoundBy {
    if file_title.is_some_and(|title| title.decorations_to_agree(&found.title) == Some(AS_WRITTEN))
    {
        FoundBy::Title
    } else {
        FoundBy::Recording
    }
}

// Whether the numbered files of a download nearly all agree with their own
// tracks' lengths: at least `MIN_MEASURED_FILES` of them, and the agreeing
// share of those whose slot the album has.
fn lengths_agree(candidates: &[CandidateTrack], files: &[ReadFile]) -> bool {
    let own_lengths: Vec<Option<bool>> = files
        .iter()
        .filter_map(|file| {
            let slot = placed(candidates, &file.placement, &file.tags);
            let number = slot.track?;
            candidates
                .iter()
                .find(|candidate| candidate.is_at(slot.disc, number))
                .map(|own| length_matches(file.tags.duration, &own.track))
        })
        .collect();
    let agreeing = own_lengths
        .iter()
        .filter(|matches| **matches == Some(true))
        .count();
    let needed = own_lengths.len().checked_mul(AGREEING_SHARE_NUMERATOR);
    let held = agreeing.checked_mul(AGREEING_SHARE_DENOMINATOR);
    MIN_MEASURED_FILES <= agreeing
        && needed
            .zip(held)
            .is_some_and(|(needed, held)| needed <= held)
}

// A file of a measured download takes its own numbered slot whatever its title
// says, unless its title names a version the slot's title does not or its tags
// name another track of the album.
fn measured_slot(
    candidates: &[CandidateTrack],
    slot: FileSlot,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let number = slot.track?;
    let own = candidates
        .iter()
        .find(|candidate| candidate.is_at(slot.disc, number))?;
    let file_title = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, Some(number)));
    let another_version = tags
        .title
        .as_deref()
        .is_some_and(|title| cider_core::names_a_version_beyond(title, &own.track.title));
    (!another_version && !tags_name_another_track(candidates, own, tags, file_title.as_ref()))
        .then(|| SlotMatch::variant(own.track.clone()))
}

fn approximate(
    candidates: &[CandidateTrack],
    slot: &CandidateTrack,
    file_title: &FileTitle,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let same_length = length_matches(tags.duration, &slot.track) == Some(true);
    let titled_elsewhere = candidates
        .iter()
        .any(|candidate| names(file_title, candidate));
    let close_enough = slot.title.is_placeholder()
        || file_title.one_letter_from(&slot.title)
        || file_title.credits_the_same_version(&slot.title);
    (same_length && !titled_elsewhere && close_enough)
        .then(|| SlotMatch::with_decorations(slot.track.clone(), 1))
}

fn renumber(
    candidates: &[CandidateTrack],
    tags: &MusicTags,
    file_title: &FileTitle,
) -> Option<SlotMatch> {
    let found = match recording_move(candidates, tags) {
        RecordingMove::To(found) => Some((found, by_recording(Some(file_title), found))),
        RecordingMove::Refused => None,
        RecordingMove::Unnamed => titled_as_written(candidates, file_title)
            .filter(|found| length_matches(tags.duration, &found.track) != Some(false))
            .map(|found| (found, FoundBy::Title)),
    };
    found
        .filter(|(found, _)| !found.filled)
        .map(|(found, found_by)| SlotMatch::relocated(found.track.clone(), found_by))
}

fn length_matches(file: Option<Duration>, track: &Track) -> Option<bool> {
    file.zip(length_of(track))
        .map(|(file, track)| file.abs_diff(track) <= LENGTH_TOLERANCE)
}

fn length_of(track: &Track) -> Option<Duration> {
    track
        .duration_ms
        .and_then(|ms| u64::try_from(ms).ok())
        .map(Duration::from_millis)
}

enum RecordingMove<'candidate> {
    // The file's recording id names no single track; other evidence decides.
    Unnamed,
    To(&'candidate CandidateTrack),
    // It names a track whose length disagrees with the file's: tags and length
    // naming two tracks leave the file to be placed by hand.
    Refused,
}

fn recording_move<'candidate>(
    candidates: &'candidate [CandidateTrack],
    tags: &MusicTags,
) -> RecordingMove<'candidate> {
    match carrying_recording(candidates.iter(), tags) {
        None => RecordingMove::Unnamed,
        Some(found) if length_matches(tags.duration, &found.track) == Some(false) => {
            RecordingMove::Refused
        }
        Some(found) => RecordingMove::To(found),
    }
}

// Whether a file numbered to `own` names another track of the album: its
// recording id is that track's and not `own`'s, or its title names that track
// and does not agree with `own`'s.
fn tags_name_another_track(
    candidates: &[CandidateTrack],
    own: &CandidateTrack,
    tags: &MusicTags,
    file_title: Option<&FileTitle>,
) -> bool {
    let others = || {
        candidates
            .iter()
            .filter(|candidate| candidate.track.id != own.track.id)
    };
    let recording = tags.recording_mbid.as_ref().is_some_and(|recording| {
        own.track.mb_id.as_ref() != Some(recording)
            && others().any(|other| other.track.mb_id.as_ref() == Some(recording))
    });
    let titled = file_title.is_some_and(|file_title| {
        file_title.decorations_to_agree(&own.title).is_none()
            && !file_title.reads_alike(&own.title)
            && others().any(|other| names(file_title, other))
    });
    recording || titled
}

fn carrying_recording<'candidate, C>(
    candidates: C,
    tags: &MusicTags,
) -> Option<&'candidate CandidateTrack>
where
    C: Iterator<Item = &'candidate CandidateTrack>,
{
    let recording = tags.recording_mbid.as_ref()?;
    sole(candidates.filter(|candidate| candidate.track.mb_id.as_ref() == Some(recording)))
}

fn titled_as_written<'candidate>(
    candidates: &'candidate [CandidateTrack],
    file_title: &FileTitle,
) -> Option<&'candidate CandidateTrack> {
    (!names_two_tracks(candidates, file_title))
        .then(|| {
            sole(candidates.iter().filter(|candidate| {
                file_title.decorations_to_agree(&candidate.title) == Some(AS_WRITTEN)
            }))
        })
        .flatten()
}

fn titled_alike(
    candidates: &[CandidateTrack],
    disc_number: u16,
    file_title: &FileTitle,
) -> Option<SlotMatch> {
    let on_disc = candidates.iter().filter(|candidate| {
        candidate.track.disc_number == disc_number && file_title.reads_alike(&candidate.title)
    });
    (!names_two_tracks(candidates, file_title))
        .then(|| sole(on_disc))
        .flatten()
        .map(|only| {
            if file_title.decorations_to_agree(&only.title) == Some(AS_WRITTEN) {
                SlotMatch::exact(only.track.clone())
            } else {
                SlotMatch::variant(only.track.clone())
            }
            .found_by(FoundBy::Title)
        })
}

fn names(file_title: &FileTitle, candidate: &CandidateTrack) -> bool {
    file_title.decorations_to_agree(&candidate.title).is_some()
        || file_title.reads_alike(&candidate.title)
}

fn names_two_tracks(candidates: &[CandidateTrack], file_title: &FileTitle) -> bool {
    let named: Vec<&CandidateTrack> = candidates
        .iter()
        .filter(|candidate| names(file_title, candidate))
        .collect();
    // Tracks named as written or decorated are told apart by closeness; only a variant is ambiguous.
    matches!(named.as_slice(), [_, _, ..])
        && named
            .iter()
            .any(|candidate| file_title.decorations_to_agree(&candidate.title).is_none())
}

// The track `absolute` reaches counting straight through the album's discs in order, each disc as long as its highest track number.
fn straight_through(candidates: &[CandidateTrack], absolute: u16) -> Option<&CandidateTrack> {
    let disc_lengths =
        candidates
            .iter()
            .fold(BTreeMap::<u16, u16>::new(), |mut lengths, candidate| {
                let length = lengths.entry(candidate.track.disc_number).or_default();
                *length = (*length).max(candidate.track.track_number);
                lengths
            });
    disc_lengths
        .into_iter()
        .try_fold(absolute, |remaining, (disc_number, length)| {
            if remaining <= length {
                ControlFlow::Break((disc_number, remaining))
            } else {
                ControlFlow::Continue(remaining - length)
            }
        })
        .break_value()
        .and_then(|(disc_number, track_number)| {
            candidates
                .iter()
                .find(|candidate| candidate.is_at(disc_number, track_number))
        })
}

fn sole<T, I>(mut items: I) -> Option<T>
where
    I: Iterator<Item = T>,
{
    let only = items.next()?;
    items.next().is_none().then_some(only)
}

fn match_numbered_slot(
    candidates: &[CandidateTrack],
    slot: &CandidateTrack,
    file_title: Option<&FileTitle>,
) -> Option<SlotMatch> {
    file_title.map_or_else(
        || Some(SlotMatch::exact(slot.track.clone())),
        |file_title| {
            file_title
                .decorations_to_agree(&slot.title)
                .filter(|&decorations| {
                    !agrees_closer_elsewhere(candidates, slot, file_title, decorations)
                        // A title agreeing as written with the slot checked, its own or
                        // the straight-through one relocation tries, is that track,
                        // whatever else it names.
                        && (decorations == AS_WRITTEN || !names_two_tracks(candidates, file_title))
                })
                .map(|decorations| SlotMatch::with_decorations(slot.track.clone(), decorations))
                .or_else(|| {
                    (file_title.reads_alike(&slot.title)
                        && !names_two_tracks(candidates, file_title))
                    .then(|| SlotMatch::variant(slot.track.clone()))
                })
        },
    )
}

fn agrees_closer_elsewhere(
    candidates: &[CandidateTrack],
    slot: &CandidateTrack,
    file_title: &FileTitle,
    decorations: usize,
) -> bool {
    0 < decorations
        && candidates
            .iter()
            .filter(|candidate| !candidate.is_at(slot.track.disc_number, slot.track.track_number))
            .filter_map(|candidate| file_title.decorations_to_agree(&candidate.title))
            .any(|other| other < decorations)
}

// Branches on the artist's `mb_id`, not its name, so a band literally named "Various Artists" is not mis-flagged.
fn is_various_artists(artist: &Artist) -> bool {
    artist
        .mb_id
        .as_ref()
        .is_some_and(|id| id.as_str() == VARIOUS_ARTISTS_MBID)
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
        is_various_artists(artist),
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

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::Timestamp;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use cider_core::{
        Album, Artist, MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType,
        Track, TrackHistoryKind,
    };
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, NewTrackFile, Storage,
    };

    use super::{
        AlbumClaim, AlbumContext, AlbumHomes, AlbumIdentity, CandidateTrack, Claim, FileSite,
        FoundBy, LandedTrack, LandingFolder, MATCHER_VERSION, MusicImportOutcome, SlotAgreement,
        SlotMatch, VARIOUS_ARTISTS_MBID, contested_tracks, is_various_artists, length_matches,
        locate_audio_files, match_rescan_track, match_track_in_album, prune_vanished,
    };
    use crate::music::parse::MusicTags;

    const REMIX_SINGLE: &str = "Choo Choo (Alligatorz Remix)";
    const OTHER_RELEASE_GROUP: &str = "f0e1d2c3-b4a5-4968-8776-a5b4c3d2e1f0";

    #[test]
    fn the_matcher_version_is_twelve() {
        assert_eq!(12, MATCHER_VERSION);
    }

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

    // Seed an artist with one album of one track; return the album and track ids.
    async fn seed_track(storage: &Storage) -> (i64, i64) {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/music".to_owned(),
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
                    upgrade_allowed: true,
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
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: None,
                name: "Radiohead".to_owned(),
                sort_name: "Radiohead".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Airbag".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        (album.id, track.id)
    }

    fn artist(mb: Option<&str>) -> Artist {
        Artist {
            id: 1,
            mb_id: mb.map(|m| MbId::try_from(m).expect("mbid")),
            name: "Various Artists".to_owned(),
            sort_name: "Various Artists".to_owned(),
            country: None,
            genres: Vec::new(),
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: Timestamp::from_second(1).expect("ts"),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        }
    }

    fn scheme_of(folder: &LandingFolder) -> Option<PathBuf> {
        match folder {
            LandingFolder::Scheme(folder) => Some(folder.clone()),
            LandingFolder::Home(_) => None,
        }
    }

    #[tokio::test]
    async fn a_pass_keeps_the_folder_it_first_read_for_an_album_with_no_file() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (album_id, _track_id) = seed_track(&storage).await;
        let album = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album reads")
            .expect("album");
        let context = AlbumContext {
            artist: storage
                .artists()
                .by_id(album.artist_id)
                .await
                .expect("artist reads")
                .expect("artist"),
            root: PathBuf::from("/music"),
            release_group_mbid: None,
        };
        let mut homes = AlbumHomes::default();
        let first = scheme_of(homes.of(&storage, &album, &context).await.expect("first"));
        storage
            .albums()
            .create(&NewAlbum {
                artist_id: album.artist_id,
                mb_id: None,
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Single,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("sibling");

        let later = scheme_of(homes.of(&storage, &album, &context).await.expect("later"));
        let next_pass = scheme_of(
            AlbumHomes::default()
                .of(&storage, &album, &context)
                .await
                .expect("next pass"),
        );

        assert_eq!(
            (
                Some(PathBuf::from("/music/Radiohead/OK Computer")),
                Some(PathBuf::from("/music/Radiohead/OK Computer")),
                Some(PathBuf::from("/music/Radiohead/OK Computer [Album]")),
            ),
            (first, later, next_pass),
            "a sibling added mid-pass moves no later file of the pass; the next pass reads it",
        );
        storage.close().await;
    }

    #[test]
    fn various_artists_sentinel_is_detected_by_mbid_not_name() {
        assert!(
            is_various_artists(&artist(Some(VARIOUS_ARTISTS_MBID))),
            "the sentinel mbid marks a compilation",
        );
        // A band literally named "Various Artists" but with a DIFFERENT mbid is
        // NOT a compilation — the branch is on the mbid, never the name.
        assert!(
            !is_various_artists(&artist(Some("11111111-1111-4111-8111-111111111111"))),
            "a non-sentinel mbid is not a compilation even if named V/A",
        );
        assert!(
            !is_various_artists(&artist(None)),
            "an artist with no mbid is not a compilation",
        );
    }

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

    #[test]
    fn outcome_album_and_landed_accessors() {
        let landed = LandedTrack {
            track_id: 3,
            disc: 1,
            track: 6,
            title: "T".to_owned(),
            artist: None,
            path: "/x.flac".to_owned(),
            source: "/x.flac".to_owned(),
            size_bytes: 1,
            quality: None,
        };
        let imported = MusicImportOutcome::Imported {
            album_id: 7,
            landed,
        };
        assert_eq!(Some(7), imported.album_id());
        assert_eq!(Some(3), imported.landed().map(|l| l.track_id));

        let nomatch = MusicImportOutcome::NoTrackMatch {
            source: "/y.flac".to_owned(),
        };
        assert_eq!(None, nomatch.album_id());
        assert_eq!(None, nomatch.landed());

        let conflict = MusicImportOutcome::Conflict {
            album_id: 9,
            source: "/s".to_owned(),
            destination: "/d".to_owned(),
        };
        assert_eq!(Some(9), conflict.album_id());
        assert!(conflict.landed().is_none(), "a conflict lands no track");

        let contested = MusicImportOutcome::ContestedSlot {
            album_id: 11,
            track_id: 5,
            source: "/c.flac".to_owned(),
            duration_ms: None,
            held: false,
        };
        assert_eq!(Some(11), contested.album_id());
        assert!(
            contested.landed().is_none(),
            "a yielded claim lands no track"
        );

        let elsewhere = MusicImportOutcome::RecordedOnAnotherAlbum {
            album_id: 13,
            source: "/e.flac".to_owned(),
        };
        assert_eq!(Some(13), elsewhere.album_id());
        assert!(
            elsewhere.landed().is_none(),
            "a file recorded on another album lands no track"
        );
    }

    fn standing(claims: &[&SlotMatch]) -> Vec<bool> {
        let contested = contested_tracks(
            claims
                .iter()
                .enumerate()
                .map(|(file, slot)| Claim::untitled(file, slot)),
        );
        (0..claims.len())
            .map(|file| !contested.contains(&file))
            .collect()
    }

    // Of twins (one title) on one track in the import the first stands, as
    // written or decorated; a decorated claim of another title still makes
    // them all yield.
    #[test]
    fn in_the_import_the_first_of_twins_stands() {
        let song = MusicTags {
            title: Some("Song (Remastered)".to_owned()),
            ..MusicTags::default()
        };
        let other = MusicTags {
            title: Some("Song (Mono)".to_owned()),
            ..MusicTags::default()
        };
        let decorated = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
        let exact = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
        let settle = |claims: &[(&SlotMatch, &MusicTags)]| {
            let contested = contested_tracks(
                claims
                    .iter()
                    .enumerate()
                    .map(|(file, (slot, tags))| Claim::titled(file, slot, tags)),
            );
            (0..claims.len())
                .map(|file| !contested.contains(&file))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            (
                vec![true, false],
                vec![true, false],
                vec![false, false, false],
            ),
            (
                settle(&[(&decorated, &song), (&decorated, &song)]),
                settle(&[(&exact, &song), (&exact, &song)]),
                settle(&[
                    (&decorated, &song),
                    (&decorated, &song),
                    (&decorated, &other)
                ]),
            ),
            "the first twin stands in the import, unless another title competes",
        );
    }

    fn track(disc: u16, number: u16, title: &str) -> Track {
        Track {
            id: i64::from(number),
            album_id: 1,
            mb_id: None,
            disc_number: disc,
            track_number: number,
            title: title.to_owned(),
            duration_ms: None,
        }
    }

    fn title_tags(track_number: Option<u16>, title: &str) -> MusicTags {
        MusicTags {
            track: track_number,
            title: Some(title.to_owned()),
            ..MusicTags::default()
        }
    }

    // MB records featured artists in the artist credit, not the title, so the fallback tie-break must strip the credit from both sides before comparing.
    #[test]
    fn feat_credit_titles_slot_onto_their_musicbrainz_title() {
        let cases: &[(&str, &str)] = &[
            ("Brave the Storm (feat. DJ Ivan6)", "Brave the Storm"),
            ("High Steppin (feat. DJ Ivan6)", "High Steppin"),
            ("Friday Night (feat. Panthurr & Jeff Kaale)", "Friday Night"),
            ("Intro (feat. Noumenom)", "Intro"),
            ("Pedestrian Flow (feat. DJ Dash)", "Pedestrian Flow"),
            (
                "Thru City Lights (feat. Mitchell Rivers)",
                "Thru City Lights",
            ),
            ("Brave the Storm (ft. DJ Ivan6)", "Brave the Storm"),
            ("Brave the Storm (featuring DJ Ivan6)", "Brave the Storm"),
            ("Brave the Storm feat. DJ Ivan6", "Brave the Storm"),
            ("High Steppin featuring DJ Ivan6", "High Steppin"),
        ];
        for &(file_title, slot_title) in cases {
            let slot = track(1, 3, slot_title);
            let candidates = [slot.clone()];
            assert_eq!(
                Some(slot),
                numbered(&candidates, 3, file_title),
                "the feat-tagged file {file_title:?} slots onto {slot_title:?}",
            );
        }
    }

    #[test]
    fn feat_credit_titles_match_by_title_alone_when_no_track_number() {
        let slot = track(1, 4, "Intro");
        let candidates = [track(1, 1, "Opening"), slot.clone()];
        assert_eq!(
            Some(slot),
            by_title_alone(&candidates, "Intro (feat. Noumenom)"),
            "a feat-tagged file with no track number resolves by its stripped title",
        );
    }

    #[test]
    fn a_non_feat_parenthetical_still_mismatches_the_bare_slot_title() {
        let candidates = [track(1, 2, "Song")];
        assert_eq!(
            None,
            match_track_in_album(
                &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
                1,
                Some(2),
                &title_tags(Some(2), "Song (Remix)")
            ),
            "a (Remix) title is a distinct track from the bare title",
        );
    }

    // Bare `ft` is the "Ft." (Fort) abbreviation, not a credit — stripping it would collapse two distinct Fort titles onto one string and false-match in the title-alone path.
    #[test]
    fn a_bare_ft_abbreviation_stays_distinct_in_the_title_alone_match() {
        let worth = track(1, 1, "Live in Ft. Worth");
        let candidates = [worth.clone(), track(1, 2, "Live in Ft. Wayne")];
        assert_eq!(
            Some(worth),
            by_title_alone(&candidates, "Live in Ft. Worth"),
            "the Fort abbreviation is preserved, so the two cities stay distinct",
        );
    }

    #[test]
    fn a_post_feat_parenthetical_qualifier_does_not_match_the_studio_slot() {
        let candidates = [track(1, 1, "Song")];
        assert_eq!(
            None,
            match_track_in_album(
                &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
                1,
                Some(1),
                &title_tags(Some(1), "Song feat. X (Live)")
            ),
            "a live take with a feat credit is not the studio track",
        );
    }

    // Every title tag carries a recording-session suffix the MusicBrainz title lacks — one of them with letters in it.
    #[test]
    fn session_suffixed_titles_slot_onto_their_numbered_tracks() {
        let album = album_of(&[
            "At Peace With It",
            "My Favorites",
            "With My Thoughts",
            "Flute Mantra",
            "Weight Lifted",
            "Negative 3",
            "Nostalgical Pt 1",
            "Gotta Live With It",
            "Feel the Sound",
            "Breath & Breathe",
            "Take a Break Please",
            "Nostalgical Pt 2",
            "Let the Tension Go",
        ]);
        let tags = [
            "At Peace With It (120321_01)",
            "My Favorites (122021_TRC8)",
            "With My Thoughts (120721_01)",
            "Flute Mantra (120421_01)",
            "Weight Lifted (111321_02)",
            "Negative 3 (111421_01)",
            "Nostalgical Pt 1 (111421_03)",
            "Gotta Live With It (111421_04)",
            "Feel The Sound (113021_04)",
            "Breath & Breathe (111621_02)",
            "Take A Break Please (120421_02)",
            "Nostalgical Pt 2 (111521_02)",
            "Let The Tension Go (120321_02)",
        ];
        for (slot, file_title) in album.iter().zip(tags) {
            assert_eq!(
                Some(slot.clone()),
                numbered(&album, slot.track_number, file_title),
                "{file_title:?} slots onto track {} {:?}",
                slot.track_number,
                slot.title,
            );
        }
    }

    #[test]
    fn a_trailing_credit_slots_onto_its_numbered_track() {
        let album = album_of(&[
            "Alpha Omega",
            "Goldikus",
            "Virgil",
            "Express Your Soul",
            "Sandcastles",
            "Still The Same",
            "Mercury",
            "Siamese Ghost",
            "Secret Handshake",
        ]);
        assert_eq!(
            Some(track(1, 8, "Siamese Ghost")),
            numbered(&album, 8, "Siamese Ghost (Rufige Kru vs Submotive)"),
            "the vs-credit suffix is a decoration at the file's own number",
        );
    }

    #[test]
    fn a_decoration_on_either_side_slots_onto_the_numbered_track() {
        let cases: &[(&str, &str)] = &[
            ("Outroduction (with Chris Gill)", "Outroduction"),
            ("Encore [Bonus Track]", "Encore"),
            ("Song (Live) [Remastered]", "Song (Live)"),
            ("Song", "Song (2011 Remaster)"),
            ("Wrong Number", "Wrong Number [Bonus Track]"),
        ];
        for &(file_title, slot_title) in cases {
            let candidates = [track(1, 4, slot_title)];
            assert_eq!(
                Some(track(1, 4, slot_title)),
                numbered(&candidates, 4, file_title),
                "{file_title:?} slots onto {slot_title:?} at its own number",
            );
        }
    }

    // The contraction is expanded on both sides — the same words, so no similarity threshold is involved — and apostrophes fold away rather than splitting a word.
    #[test]
    fn contraction_and_apostrophe_spellings_slot_onto_their_numbered_track() {
        let cases: &[(&str, &str)] = &[
            ("I Don't Want To See You", "I Don\u{2019}t Wanna See You"),
            ("I Don\u{2019}t Wanna See You", "I Don't Want To See You"),
            ("Never Gonna Stop", "Never Going to Stop"),
            ("You Got To Move", "You Gotta Move"),
            ("Dont Stop", "Don't Stop"),
            ("Aint No Sunshine", "Ain\u{2019}t No Sunshine"),
            ("Breath and Breathe", "Breath & Breathe"),
        ];
        for &(file_title, slot_title) in cases {
            let candidates = [track(1, 9, slot_title)];
            assert_eq!(
                Some(track(1, 9, slot_title)),
                numbered(&candidates, 9, file_title),
                "{file_title:?} slots onto {slot_title:?}",
            );
        }
    }

    #[test]
    fn a_title_leading_with_its_own_track_number_slots_onto_that_track() {
        let album = album_of(&["Pen Ar Bed", "Tough Times"]);
        assert_eq!(
            Some(track(1, 1, "Pen Ar Bed")),
            numbered(&album, 1, "01. Pen Ar Bed"),
            "the zero-padded track-number prefix is set aside",
        );
        assert_eq!(
            Some(track(1, 2, "Tough Times")),
            numbered(&album, 2, "2 - Tough Times"),
            "a dash-separated prefix is the same shape",
        );
    }

    #[test]
    fn a_title_starting_with_its_number_still_matches_as_written() {
        let seconds = [track(1, 7, "7 Seconds")];
        assert_eq!(
            Some(track(1, 7, "7 Seconds")),
            numbered(&seconds, 7, "7 Seconds"),
            "the number is part of this title",
        );
    }

    #[test]
    fn a_version_decoration_is_refused_at_the_right_number() {
        let cases: &[(&str, &str)] = &[
            ("Pen Ar Bed (Instrumental)", "Pen Ar Bed"),
            ("Pen Ar Bed (Live at Pohoda Festival 2017)", "Pen Ar Bed"),
            ("Pen Ar Bed (Four Tet Remix)", "Pen Ar Bed"),
            ("Pen Ar Bed (Radio Edit)", "Pen Ar Bed"),
            ("Pen Ar Bed (Acoustic)", "Pen Ar Bed"),
            ("Pen Ar Bed (Demo)", "Pen Ar Bed"),
            ("Pen Ar Bed (Original Club Mix)", "Pen Ar Bed"),
            ("Pen Ar Bed (Live) [Remastered]", "Pen Ar Bed"),
            ("01. Pen Ar Bed (Extended Mix)", "Pen Ar Bed"),
            ("Wrong Number", "Wrong Number (extended)"),
            ("Pen Ar Bed", "Pen Ar Bed (Instrumental)"),
        ];
        for &(file_title, slot_title) in cases {
            let candidates = [track(1, 1, slot_title)];
            assert_eq!(
                None,
                numbered(&candidates, 1, file_title),
                "{file_title:?} is a different recording from {slot_title:?}",
            );
        }
    }

    // "(Original Mix)" names the release's own primary recording — what an unmarked MusicBrainz title means — so it is set aside on either side despite the word "mix".
    #[test]
    fn the_original_mix_is_set_aside_as_the_primary_recording() {
        let cases: &[(&str, &str)] = &[
            ("Pen Ar Bed (Original Mix)", "Pen Ar Bed"),
            ("Pen Ar Bed", "Pen Ar Bed (Original Mix)"),
            ("Pen Ar Bed (Original Version)", "Pen Ar Bed"),
        ];
        for &(file_title, slot_title) in cases {
            let candidates = [track(1, 1, slot_title)];
            assert_eq!(
                Some(track(1, 1, slot_title)),
                numbered(&candidates, 1, file_title),
                "{file_title:?} is the primary recording {slot_title:?} names",
            );
        }
    }

    #[test]
    fn a_version_word_inside_a_feat_credit_does_not_block_a_decoration() {
        let candidates = [track(1, 3, "Song")];
        assert_eq!(
            Some(track(1, 3, "Song")),
            numbered(&candidates, 3, "Song [Bonus] (feat. Live Crew)"),
            "the credit and the bonus note are both set aside",
        );
    }

    // The new fold is added beside it, never in place of it (an apostrophe elided vs a word break, `&` vs `+`) — including by title alone.
    #[test]
    fn titles_the_old_fold_equated_still_agree() {
        let cases: &[(&str, &str)] = &[
            ("Rice'n'Beans", "Rice 'n' Beans"),
            (
                "The Great Drum+Bass Swindle",
                "The Great Drum & Bass Swindle",
            ),
            ("What\u{2019}s Goin\u{2019}on", "What's Goin' On"),
        ];
        for &(file_title, slot_title) in cases {
            let candidates = [track(1, 3, slot_title)];
            assert_eq!(
                Some(track(1, 3, slot_title)),
                numbered(&candidates, 3, file_title),
                "{file_title:?} still slots onto {slot_title:?}",
            );
            assert_eq!(
                Some(track(1, 3, slot_title)),
                by_title_alone(&candidates, file_title),
                "{file_title:?} still matches {slot_title:?} by title alone",
            );
        }
    }

    #[test]
    fn a_decorated_title_naming_another_track_is_refused_at_the_wrong_number() {
        let album = album_of(&["Siamese Ghost", "Secret Handshake"]);
        assert_eq!(
            None,
            numbered(&album, 2, "Siamese Ghost (Rufige Kru vs Submotive)"),
            "track 1's title at number 2 is refused, not moved",
        );
    }

    #[test]
    fn a_leading_number_naming_another_track_is_refused() {
        let album = album_of(&["Pen Ar Bed", "Tough Times"]);
        assert_eq!(
            None,
            numbered(&album, 1, "02. Tough Times"),
            "a prefix naming track 2 does not land at track 1",
        );
    }

    #[test]
    fn a_decorated_title_another_track_carries_as_written_renumbers_there() {
        let album = album_of(&["Intro", "Song", "Song (Bonus Track)"]);
        assert_eq!(
            Some(track(1, 3, "Song (Bonus Track)")),
            numbered(&album, 2, "Song (Bonus Track)"),
            "track 3 carries this title as written, so the file is track 3, not track 2",
        );
    }

    #[test]
    fn a_decorated_title_another_track_matches_more_closely_is_refused() {
        let album = album_of(&["Intro", "Song", "Song (Bonus Track)"]);
        assert_eq!(
            None,
            numbered(&album, 2, "Song (Bonus Track) [2011 Remaster]"),
            "track 3 still matches with fewer decorations set aside",
        );
    }

    #[test]
    fn a_decorated_title_lands_at_the_track_it_matches_most_closely() {
        let album = album_of(&["Intro", "Song", "Song (Bonus Track)"]);
        assert_eq!(
            Some(track(1, 3, "Song (Bonus Track)")),
            numbered(&album, 3, "Song (Bonus Track) [2011 Remaster]"),
            "the remaster note is set aside at track 3's own number",
        );
    }

    // A leading copy of the file's own track number counts as a decoration — so a decorated claim can settle against the other files of its set.
    #[test]
    fn a_numbered_match_reports_how_its_title_agreed() {
        let prepared =
            CandidateTrack::prepare(vec![track(1, 8, "Siamese Ghost")], &BTreeSet::new());
        let agreement = |tags: &MusicTags| {
            match_track_in_album(&prepared, 1, Some(8), tags).map(|slot| slot.agreement)
        };
        assert_eq!(
            Some(SlotAgreement::Exact),
            agreement(&title_tags(Some(8), "Siamese Ghost")),
            "the title as written",
        );
        assert_eq!(
            Some(SlotAgreement::Decorated),
            agreement(&title_tags(
                Some(8),
                "Siamese Ghost (Rufige Kru vs Submotive)"
            )),
            "a credit set aside",
        );
        assert_eq!(
            Some(SlotAgreement::Decorated),
            agreement(&title_tags(Some(8), "08. Siamese Ghost")),
            "the file's own leading track number set aside",
        );
        assert_eq!(
            Some(SlotAgreement::Exact),
            agreement(&MusicTags {
                track: Some(8),
                ..MusicTags::default()
            }),
            "an untitled file takes the slot on its number alone",
        );
    }

    #[test]
    fn a_decorated_claim_yields_to_an_as_written_claim_on_its_track() {
        let exact = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
        let decorated = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
        assert_eq!(
            vec![false, true],
            standing(&[&decorated, &exact]),
            "the decorated claim yields and the as-written claim lands",
        );
    }

    #[test]
    fn a_relocated_claim_yields_to_an_as_written_claim_on_its_track() {
        let candidates = CandidateTrack::prepare(
            vec![track(1, 1, "Song"), track(2, 2, "Other")],
            &BTreeSet::new(),
        );
        let relocated =
            match_track_in_album(&candidates, 1, Some(3), &title_tags(Some(3), "Other"))
                .expect("the file's number reaches 2-2 straight through");
        assert_eq!(SlotAgreement::Relocated, relocated.agreement);
        let exact = SlotMatch::exact(track(2, 2, "Other"));
        assert_eq!(
            vec![false, true],
            standing(&[&relocated, &exact]),
            "the relocated claim yields and the as-written claim lands",
        );
    }

    #[test]
    fn a_relocated_claim_yields_to_a_decorated_claim_on_its_track() {
        let decorated = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
        let relocated = SlotMatch {
            track: track(1, 2, "Song"),
            agreement: SlotAgreement::Relocated,
            found_by: FoundBy::Number,
        };
        assert_eq!(
            vec![false, true],
            standing(&[&relocated, &decorated]),
            "the relocated claim yields and the decorated claim at its own slot lands",
        );
    }

    // Counting straight through, a disc is as long as its highest track number, not its row count.
    #[test]
    fn straight_through_measures_a_disc_by_its_highest_track_number() {
        let candidates = CandidateTrack::prepare(
            vec![
                track(1, 1, "Song"),
                track(1, 3, "Third"),
                track(2, 1, "Other"),
            ],
            &BTreeSet::new(),
        );
        assert_eq!(
            Some(SlotMatch {
                track: track(2, 1, "Other"),
                agreement: SlotAgreement::Relocated,
                found_by: FoundBy::Number,
            }),
            match_track_in_album(
                &candidates,
                1,
                Some(4),
                &title_tags(Some(4), "Other (120321_01)")
            ),
            "file 4 lands on 2-1 past disc 1's three positions",
        );
    }

    fn renumbered(title: &str, held: &[i64]) -> Option<SlotMatch> {
        let tracks = vec![
            track(1, 1, "First"),
            track(1, 2, "Second"),
            track(1, 3, "Second"),
            track(1, 4, "Fourth"),
        ];
        match_track_in_album(
            &CandidateTrack::prepare(tracks, &held.iter().copied().collect()),
            1,
            Some(1),
            &title_tags(Some(1), title),
        )
    }

    #[test]
    fn a_refused_numbered_file_is_renumbered_onto_the_track_its_title_names() {
        assert_eq!(
            Some(SlotMatch {
                track: track(1, 4, "Fourth"),
                agreement: SlotAgreement::Relocated,
                found_by: FoundBy::Title,
            }),
            renumbered("Fourth", &[]),
        );
    }

    #[test]
    fn a_refused_numbered_file_is_never_renumbered_onto_a_filled_track() {
        assert_eq!(None, renumbered("Fourth", &[4]));
    }

    #[test]
    fn a_title_two_tracks_share_renumbers_nothing() {
        assert_eq!(
            None,
            renumbered("Second", &[]),
            "neither track holds a file"
        );
        assert_eq!(None, renumbered("Second", &[2]), "one track holds a file");
    }

    #[test]
    fn a_refused_numbered_file_is_renumbered_by_its_recording_id() {
        let recording =
            cider_core::MbId::try_from("00000000-0000-4000-8000-000000000003").expect("mbid");
        let third = Track {
            mb_id: Some(recording.clone()),
            ..track(1, 3, "Third")
        };
        let tags = MusicTags {
            recording_mbid: Some(recording),
            ..title_tags(Some(1), "Something Else")
        };
        assert_eq!(
            Some(SlotMatch {
                track: third.clone(),
                agreement: SlotAgreement::Relocated,
                found_by: FoundBy::Recording,
            }),
            match_track_in_album(
                &CandidateTrack::prepare(vec![track(1, 1, "First"), third], &BTreeSet::new()),
                1,
                Some(1),
                &tags,
            ),
        );
    }

    fn relocated_by_title(
        track_length: Option<i64>,
        file_length: Option<u64>,
    ) -> Option<SlotMatch> {
        let seventh = Track {
            duration_ms: track_length,
            ..track(1, 7, "Lay It Down Re-Smoked")
        };
        let tags = MusicTags {
            duration: file_length.map(Duration::from_millis),
            ..title_tags(Some(10), "Lay It Down Re-Smoked")
        };
        match_track_in_album(
            &CandidateTrack::prepare(vec![track(1, 1, "First"), seventh], &BTreeSet::new()),
            1,
            Some(10),
            &tags,
        )
    }

    fn relocated_onto_seventh(length: Option<i64>) -> SlotMatch {
        SlotMatch {
            track: Track {
                duration_ms: length,
                ..track(1, 7, "Lay It Down Re-Smoked")
            },
            agreement: SlotAgreement::Relocated,
            found_by: FoundBy::Title,
        }
    }

    #[test]
    fn a_length_matches_its_track_within_two_seconds_and_is_unknown_without_both() {
        let stored = |ms: i64| Track {
            duration_ms: Some(ms),
            ..track(1, 1, "First")
        };
        let file = Some(Duration::from_secs(200));
        assert_eq!(
            Some(true),
            length_matches(file, &stored(202_000)),
            "exactly 2000 ms longer"
        );
        assert_eq!(
            Some(true),
            length_matches(file, &stored(198_000)),
            "exactly 2000 ms shorter"
        );
        assert_eq!(
            Some(false),
            length_matches(file, &stored(202_001)),
            "2001 ms apart"
        );
        assert_eq!(
            None,
            length_matches(None, &stored(200_000)),
            "the file's length unknown"
        );
        assert_eq!(
            None,
            length_matches(file, &track(1, 1, "First")),
            "the track's length unknown"
        );
    }

    #[test]
    fn a_relocated_title_of_another_length_places_nothing() {
        assert_eq!(
            None,
            relocated_by_title(Some(407_000), Some(311_500)),
            "a title-only relocation onto a track of another length places nothing",
        );
    }

    #[test]
    fn a_relocated_title_lands_within_the_length_tolerance() {
        assert_eq!(
            Some(relocated_onto_seventh(Some(200_000))),
            relocated_by_title(Some(200_000), Some(202_000)),
            "a 2 s gap still lands",
        );
        assert_eq!(
            None,
            relocated_by_title(Some(200_000), Some(202_001)),
            "a gap past 2 s places nothing",
        );
    }

    #[test]
    fn a_relocated_title_of_unknown_length_still_lands() {
        assert_eq!(
            Some(relocated_onto_seventh(Some(407_000))),
            relocated_by_title(Some(407_000), None),
            "the file declares no length",
        );
        assert_eq!(
            Some(relocated_onto_seventh(None)),
            relocated_by_title(None, Some(311_500)),
            "the track has no length",
        );
    }

    #[test]
    fn a_renumbered_title_of_another_length_places_nothing() {
        let fourth = Track {
            duration_ms: Some(200_000),
            ..track(1, 4, "Fourth")
        };
        let tags = MusicTags {
            duration: Some(Duration::from_secs(260)),
            ..title_tags(Some(1), "Fourth")
        };
        assert_eq!(
            None,
            match_track_in_album(
                &CandidateTrack::prepare(vec![track(1, 1, "First"), fourth], &BTreeSet::new()),
                1,
                Some(1),
                &tags,
            ),
            "a title-only renumbering onto a track of another length places nothing",
        );
    }

    fn two_hundred_seconds(slot_title: &str) -> Track {
        Track {
            duration_ms: Some(200_000),
            ..track(1, 2, slot_title)
        }
    }

    fn lands_by_length(
        slot_title: &str,
        other: &str,
        file_title: &str,
        length: Option<u64>,
    ) -> Option<SlotMatch> {
        let candidates = CandidateTrack::prepare(
            vec![track(1, 1, other), two_hundred_seconds(slot_title)],
            &BTreeSet::new(),
        );
        let tags = MusicTags {
            duration: length.map(Duration::from_millis),
            ..title_tags(Some(2), file_title)
        };
        match_track_in_album(&candidates, 1, Some(2), &tags)
    }

    #[test]
    fn a_one_letter_typo_lands_at_the_tracks_length() {
        assert_eq!(
            Some(SlotMatch::with_decorations(two_hundred_seconds("Know"), 1)),
            lands_by_length("Know", "First", "Knows", Some(201_999)),
        );
    }

    #[test]
    fn a_placeholder_slot_takes_a_file_of_its_length() {
        assert_eq!(
            Some(SlotMatch::with_decorations(
                two_hundred_seconds("[untitled]"),
                1
            )),
            lands_by_length("[untitled]", "First", "Hidden", Some(198_000)),
        );
    }

    #[test]
    fn a_one_letter_typo_off_the_tracks_length_is_refused() {
        assert_eq!(
            None,
            lands_by_length("Know", "First", "Knows", Some(202_001))
        );
    }

    #[test]
    fn a_one_letter_typo_of_unknown_length_is_refused() {
        assert_eq!(None, lands_by_length("Know", "First", "Knows", None));
    }

    #[test]
    fn a_remixer_credit_on_the_track_lands_at_its_length() {
        let slot = "Warm & Easy (Leo Zero Instrumental)";
        let cases: &[(&str, u64, &str)] = &[
            (
                "Warm & Easy - Instrumental",
                200_000,
                "the spaced-dash qualifier names the version the credited group names",
            ),
            (
                "Warm & Easy (Instrumental)",
                201_500,
                "a bracketed qualifier reads alike",
            ),
            (
                "Warm & Easy (Zero Instrumental)",
                200_000,
                "the file's group may carry part of the credit",
            ),
        ];
        for &(file, length, why) in cases {
            assert_eq!(
                Some(SlotMatch::with_decorations(two_hundred_seconds(slot), 1)),
                lands_by_length(slot, "Warm & Easy", file, Some(length)),
                "{why}",
            );
        }
    }

    #[test]
    fn a_fuller_remixer_credit_on_the_file_lands_at_the_tracks_length() {
        let cases: &[(&str, &str)] = &[
            ("Back 2 Love (Minx remix)", "Back 2 Love (DJ Minx Remix)"),
            (
                "Fuck Dub (Baby Mammoth mix 1)",
                "Fuck Dub (Baby Mammoth Mix Nr. 1)",
            ),
            (
                "Take 'em On (T Power remix)",
                "Take 'Em On (T Power Remix Ft Zoe Theodorou)",
            ),
            (
                "Sabor Tropical (Sabo feat. Dario Boente Remix)",
                "Sabor Tropical (DJ Sabo ft. Dario Boente Remix)",
            ),
        ];
        for &(slot, file) in cases {
            assert_eq!(
                Some(SlotMatch::with_decorations(two_hundred_seconds(slot), 1)),
                lands_by_length(slot, "First", file, Some(200_039)),
                "{file:?} lands on {slot:?}",
            );
        }
    }

    #[test]
    fn a_remixer_credit_needs_the_same_version_words_and_the_tracks_length() {
        let cases: &[(&str, &str, Option<u64>, &str)] = &[
            (
                "Warm & Easy (Leo Zero Remix)",
                "Warm & Easy - Instrumental",
                Some(200_000),
                "the track names another version",
            ),
            (
                "Warm & Easy (Leo Zero Instrumental Dub)",
                "Warm & Easy - Instrumental",
                Some(200_000),
                "the track's group adds a version word",
            ),
            (
                "Warm & Easy (Leo Zero Instrumental)",
                "Warm & Easy - Instrumental Dub",
                Some(200_000),
                "the file names a version word the track lacks",
            ),
            (
                "Warm & Easy (Leo Zero Instrumental)",
                "Warm & Easy (Bob Instrumental)",
                Some(200_000),
                "each credits someone the other does not",
            ),
            (
                "Warm & Easy (Remix)",
                "Warm & Easy (Leo Zero Instrumental)",
                Some(200_000),
                "the file's fuller credit names another version",
            ),
            (
                "Warm & Easy (Zero Instrumental)",
                "Warm & Easy (Leo Zero Instrumental)",
                Some(202_001),
                "the file's fuller credit is more than 2 s off the track",
            ),
            (
                "Warm & Easy (Leo Zero Instrumental)",
                "Cold & Hard - Instrumental",
                Some(200_000),
                "the titles before the qualifiers differ",
            ),
            (
                "Warm & Easy (Leo Zero Original Mix)",
                "Warm & Easy - Original Mix",
                Some(200_000),
                "a qualifier naming the primary recording names no version",
            ),
            (
                "Warm & Easy (Leo Zero Instrumental)",
                "Warm & Easy - Instrumental",
                Some(202_001),
                "the lengths are more than 2 s apart",
            ),
            (
                "Warm & Easy (Leo Zero Instrumental)",
                "Warm & Easy - Instrumental",
                None,
                "the file's length is unknown",
            ),
        ];
        for &(slot, file, length, why) in cases {
            assert_eq!(
                None,
                lands_by_length(slot, "Warm & Easy", file, length),
                "{why}"
            );
        }
        assert_eq!(
            None,
            lands_by_length(
                "Warm & Easy (Leo Zero)",
                "First",
                "Warm & Easy (Zero)",
                Some(200_000)
            ),
            "a shorter credit naming no version is no remixer credit",
        );
    }

    #[test]
    fn a_title_another_track_carries_is_renumbered_not_approximated() {
        assert_eq!(
            Some(SlotMatch {
                track: track(1, 1, "Hidden"),
                agreement: SlotAgreement::Relocated,
                found_by: FoundBy::Title,
            }),
            lands_by_length("[untitled]", "Hidden", "Hidden", Some(200_000)),
        );
    }

    #[test]
    fn competing_decorated_claims_on_one_track_all_yield() {
        let radio = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
        let remaster = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
        assert_eq!(
            vec![false, false],
            standing(&[&radio, &remaster]),
            "both competing decorated claims yield",
        );
    }

    #[test]
    fn in_the_import_a_lone_decorated_claim_and_as_written_claims_stand() {
        let decorated = SlotMatch::with_decorations(track(1, 3, "Other"), 2);
        let first = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
        let second = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
        assert_eq!(
            vec![true; 3],
            standing(&[&decorated, &first, &second]),
            "nothing is contested in the import",
        );
    }

    // Including near-misses a Jaro-Winkler floor low enough for "Want To" / "Wanna" (0.91) would accept, and two titles that each name a different version.
    #[test]
    fn a_clearly_different_title_at_the_right_number_stays_refused() {
        let cases: &[(&str, &str)] = &[
            ("Paranoid Android", "Airbag"),
            ("Blues", "Blue Sky"),
            ("The One", "The Tune"),
            ("Introlude", "Intro"),
            ("Touch Down, Pt. II", "Touch Down, Pt. I"),
            ("Live in Ft. Wayne", "Live in Ft. Worth"),
            ("Song (Live)", "Song (Acoustic)"),
            ("Mother VIP (vocal mix)", "Mother"),
        ];
        for &(file_title, slot_title) in cases {
            let candidates = [track(1, 5, slot_title)];
            assert_eq!(
                None,
                numbered(&candidates, 5, file_title),
                "{file_title:?} is not {slot_title:?}",
            );
        }
    }

    #[test]
    fn a_title_spaced_differently_names_its_track() {
        for (file_title, slot_title) in [
            ("Greensand", "Green Sand"),
            ("Green Sand", "Greensand"),
            ("Nowhere", "No Where"),
            ("No Where", "Nowhere"),
        ] {
            let slot = track(1, 3, slot_title);
            let candidates = [track(1, 1, "Opening"), slot.clone()];
            for number in [Some(3), None] {
                assert_eq!(
                    Some(SlotMatch {
                        track: slot.clone(),
                        agreement: SlotAgreement::Decorated,
                        found_by: placed_by(number),
                    }),
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} names {slot_title:?}",
                );
            }
        }
    }

    #[test]
    fn a_named_remix_qualifier_reads_as_its_mix() {
        for (file_title, slot_title) in [
            ("X (Y Remix)", "X (Y Mix)"),
            ("X (Y Mix)", "X (Y Remix)"),
            ("Choo Choo (Alligatorz Mix)", "Choo Choo - Alligatorz Remix"),
        ] {
            let slot = track(1, 2, slot_title);
            let candidates = [track(1, 1, "Opening"), slot.clone()];
            for number in [Some(2), None] {
                assert_eq!(
                    Some(SlotMatch {
                        track: slot.clone(),
                        agreement: SlotAgreement::Decorated,
                        found_by: placed_by(number),
                    }),
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} names {slot_title:?}",
                );
            }
        }
    }

    #[test]
    fn a_tracklist_holding_both_variants_refuses_a_variant_file() {
        for (file_title, variant, as_written) in [
            ("Greensand", "Green Sand", "Greensand"),
            ("X (Y Remix)", "X (Y Mix)", "X (Y Remix)"),
        ] {
            let candidates = [track(1, 3, variant), track(1, 5, as_written)];
            for number in [Some(3), None] {
                assert_eq!(
                    None,
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} names both {variant:?} and {as_written:?}",
                );
            }
        }
    }

    #[test]
    fn a_title_as_written_at_its_own_slot_lands_beside_its_variant() {
        let as_written = track(1, 5, "Greensand");
        let candidates = [track(1, 3, "Green Sand"), as_written.clone()];
        assert_eq!(
            Some(SlotMatch::exact(as_written)),
            claim_on(&candidates, Some(5), "Greensand"),
            "the number and the title as written agree",
        );
    }

    #[test]
    fn a_variant_title_never_renumbers_a_file() {
        let candidates = [track(1, 3, "Opening"), track(1, 5, "Green Sand")];
        assert_eq!(
            None,
            claim_on(&candidates, Some(3), "Greensand"),
            "a variant of track 5's title leaves the file at 3 unmatched",
        );
    }

    #[test]
    fn titles_naming_another_version_are_no_variants() {
        for (file_title, slot_title) in [
            ("X (Z Remix)", "X (Y Remix)"),
            ("X - Live", "X (Remix)"),
            ("Greens And", "Green Sand"),
            ("X (Y Remixed)", "X (Y Remix)"),
            ("X (Mix)", "X (Remix)"),
        ] {
            let candidates = [track(1, 1, "Opening"), track(1, 2, slot_title)];
            for number in [Some(2), None] {
                assert_eq!(
                    None,
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} is not {slot_title:?}",
                );
            }
        }
    }

    #[test]
    fn a_dashed_qualifier_reads_as_its_bracketed_form() {
        for (file_title, slot_title, agrees) in [
            (
                "Choo Choo (Alligatorz Remix)",
                "Choo Choo - Alligatorz Remix",
                true,
            ),
            (
                "Choo Choo - Alligatorz Remix",
                "Choo Choo (Alligatorz Remix)",
                true,
            ),
            ("Artist - Song", "Artist - Song", true),
            ("Choo Choo - Alligatorz Remix", "Choo Choo", false),
            (
                "Choo Choo (Alligatorz Remix)",
                "Choo Choo - Other Remix",
                false,
            ),
            ("Artist - Song", "Artist", false),
        ] {
            let slot = track(1, 1, slot_title);
            let candidates = [slot.clone(), track(1, 2, "Closing")];
            for number in [Some(1), None] {
                assert_eq!(
                    agrees.then(|| SlotMatch::exact(slot.clone()).found_by(placed_by(number))),
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} {} {slot_title:?}",
                    if agrees {
                        "agrees with"
                    } else {
                        "stays apart from"
                    },
                );
            }
        }
    }

    #[test]
    fn a_version_word_mix_qualifier_is_no_named_remix() {
        for (file_title, slot_title) in [
            ("X (Extended Remix)", "X (Extended Mix)"),
            ("X (Dub Remix)", "X (Dub Mix)"),
            ("X (Instrumental Mix)", "X (Instrumental Remix)"),
            ("X - Vocal Remix", "X (Vocal Mix)"),
        ] {
            let candidates = [track(1, 1, "Opening"), track(1, 2, slot_title)];
            for number in [Some(2), None] {
                assert_eq!(
                    None,
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} names no one, so is not {slot_title:?}",
                );
            }
        }
    }

    #[test]
    fn variants_keep_one_letter_words_numbers_and_the_title_before_a_qualifier() {
        for (file_title, slot_title) in [
            ("A Live", "Alive"),
            ("The M", "Them"),
            ("Part 12", "Part 1 2"),
            ("Song 1 2", "Song 12"),
            ("Blade Runner 2049", "Blade Runner2049"),
            ("X (Y Z Remix)", "X Y (Z Mix)"),
            ("X (Y Remix)", "W (Y Mix)"),
        ] {
            let candidates = [track(1, 1, "Opening"), track(1, 2, slot_title)];
            for number in [Some(2), None] {
                assert_eq!(
                    None,
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} is not {slot_title:?}",
                );
            }
        }
    }

    #[test]
    fn a_title_reading_alike_two_tracks_is_refused_on_every_title_path() {
        let candidates = [
            track(1, 3, "Opening"),
            track(1, 5, "Greensand"),
            track(1, 7, "Green Sand"),
        ];
        for number in [Some(3), Some(9), None] {
            assert_eq!(
                None,
                claim_on(&candidates, number, "Greensand"),
                "`Greensand` numbered {number:?} names both tracks 5 and 7",
            );
        }
    }

    #[test]
    fn a_variant_title_whose_decorated_twin_is_listed_elsewhere_is_refused() {
        for (file_title, variant, decorated_twin) in [
            ("X (Y Remix)", "X (Y Mix)", "X (Y Remix) (Bonus Track)"),
            ("Greensand", "Green Sand", "Greensand (Remastered)"),
        ] {
            let candidates = [track(1, 3, variant), track(1, 12, decorated_twin)];
            for number in [Some(3), Some(12), None] {
                assert_eq!(
                    None,
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} names both {variant:?} and {decorated_twin:?}",
                );
            }
        }
    }

    #[test]
    fn a_title_naming_two_tracks_lands_by_its_recording_id() {
        let recording = MbId::try_from("00000000-0000-4000-8000-000000000003")
            .expect("the recording id is a valid mbid");
        let green_sand = Track {
            mb_id: Some(recording.clone()),
            ..track(1, 3, "Green Sand")
        };
        let candidates = CandidateTrack::prepare(
            vec![
                track(1, 1, "Opening"),
                green_sand.clone(),
                track(1, 5, "Greensand"),
            ],
            &BTreeSet::new(),
        );
        for number in [1, 3, 9] {
            let tags = MusicTags {
                recording_mbid: Some(recording.clone()),
                ..title_tags(Some(number), "Greensand")
            };
            assert_eq!(
                Some(SlotMatch {
                    track: green_sand.clone(),
                    agreement: SlotAgreement::Relocated,
                    found_by: FoundBy::Recording,
                }),
                match_track_in_album(&candidates, 1, Some(number), &tags),
                "`Greensand` numbered {number} carries track 3's recording id, so it lands there",
            );
        }
    }

    #[test]
    fn an_unnumbered_title_naming_two_tracks_stays_unmatched_despite_its_recording_id() {
        let recording = MbId::try_from("00000000-0000-4000-8000-000000000003")
            .expect("the recording id is a valid mbid");
        let candidates = CandidateTrack::prepare(
            vec![
                track(1, 1, "Opening"),
                Track {
                    mb_id: Some(recording.clone()),
                    ..track(1, 3, "Green Sand")
                },
                track(1, 5, "Greensand"),
            ],
            &BTreeSet::new(),
        );
        let tags = MusicTags {
            recording_mbid: Some(recording),
            ..title_tags(None, "Greensand")
        };
        assert_eq!(
            None,
            match_track_in_album(&candidates, 1, None, &tags),
            "an unnumbered `Greensand` is placed by its title alone, which names tracks 3 and 5",
        );
    }

    #[test]
    fn a_title_naming_two_tracks_lands_as_written_at_its_straight_through_track() {
        let greensand = track(2, 1, "Greensand");
        let candidates = [
            track(1, 1, "Green Sand"),
            track(1, 2, "Opening"),
            greensand.clone(),
        ];
        assert_eq!(
            Some(SlotMatch {
                track: greensand,
                agreement: SlotAgreement::Relocated,
                found_by: FoundBy::Number,
            }),
            claim_on(&candidates, Some(3), "Greensand"),
            "`Greensand` numbered 3 reaches 2-1 `Greensand` straight through and lands there",
        );
    }

    #[test]
    fn a_decorated_twin_names_only_the_spelling_it_decorates() {
        for (file_title, decorated_twin) in [
            ("Green Sand", "Greensand (Remastered)"),
            ("X (Y Mix)", "X (Y Remix) (Bonus Track)"),
        ] {
            let named = track(1, 3, file_title);
            let candidates = [
                track(1, 1, "Opening"),
                named.clone(),
                track(1, 12, decorated_twin),
            ];
            for (number, agreement) in [
                (Some(1), SlotAgreement::Relocated),
                (Some(12), SlotAgreement::Relocated),
                (None, SlotAgreement::Exact),
            ] {
                assert_eq!(
                    Some(SlotMatch {
                        track: named.clone(),
                        agreement,
                        found_by: FoundBy::Title,
                    }),
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} names only track 3, not {decorated_twin:?}",
                );
            }
        }
    }

    #[test]
    fn title_alone_refuses_a_variant_when_another_disc_holds_the_other_form() {
        for (file_title, disc_one, disc_two) in [
            ("Greensand", "Green Sand", "Greensand"),
            ("X (Y Remix)", "X (Y Mix)", "X (Y Remix)"),
        ] {
            let candidates = [track(1, 3, disc_one), track(2, 5, disc_two)];
            for number in [Some(3), None] {
                assert_eq!(
                    None,
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} reads alike disc 1 {disc_one:?} and disc 2 \
                     {disc_two:?}",
                );
            }
        }
    }

    #[test]
    fn a_title_reading_alike_another_track_never_lands_by_its_length() {
        let slot = Track {
            duration_ms: Some(200_000),
            ..track(1, 3, "Greenland")
        };
        let candidates =
            CandidateTrack::prepare(vec![slot, track(1, 5, "Green Sand")], &BTreeSet::new());
        let tags = MusicTags {
            duration: Some(Duration::from_secs(200)),
            ..title_tags(Some(3), "Greensand")
        };
        assert_eq!(
            None,
            match_track_in_album(&candidates, 1, Some(3), &tags),
            "`Greensand` reads alike track 5, so its length does not place it at 3",
        );
    }

    #[test]
    fn a_mix_descriptor_qualifier_is_no_named_remix() {
        for (file_title, slot_title, alike) in [
            ("X (Radio Remix)", "X (Radio Mix)", false),
            ("X (Club Remix)", "X (Club Mix)", false),
            ("X (Original Remix)", "X (Original Mix)", false),
            ("X (12\" Remix)", "X (12\" Mix)", false),
            ("X (2011 Remix)", "X (2011 Mix)", false),
            ("X (Kerri Chandler Remix)", "X (Kerri Chandler Mix)", true),
        ] {
            let slot = track(1, 2, slot_title);
            let candidates = [track(1, 1, "Opening"), slot.clone()];
            for number in [Some(2), None] {
                assert_eq!(
                    alike.then(|| SlotMatch {
                        track: slot.clone(),
                        agreement: SlotAgreement::Decorated,
                        found_by: placed_by(number),
                    }),
                    claim_on(&candidates, number, file_title),
                    "{file_title:?} numbered {number:?} {} {slot_title:?}",
                    if alike {
                        "reads alike"
                    } else {
                        "stays apart from"
                    },
                );
            }
        }
    }

    #[test]
    fn an_unvouched_file_naming_no_album_is_not_tagged_for_another() {
        let candidates = CandidateTrack::prepare(vec![track(1, 1, REMIX_SINGLE)], &BTreeSet::new());
        let untitled = MusicTags {
            track: Some(1),
            ..MusicTags::default()
        };
        assert_eq!(
            AlbumClaim::NoSlot,
            match_rescan_track(
                Path::new("/music/AllttA/Choo Choo/01.flac"),
                &untitled,
                AlbumIdentity::of(&remix_single(), &artist(None)),
                FileSite::AdoptedUnit,
                &candidates,
            ),
        );
    }

    #[test]
    fn in_the_adopt_a_title_landing_on_a_track_outweighs_the_files_album_tags() {
        let slot = track(1, 1, "Choo Choo - Alligatorz Remix");
        let candidates = CandidateTrack::prepare(vec![slot.clone()], &BTreeSet::new());
        let mut remixer = artist(None);
        remixer.name = "Alligatorz".to_owned();
        for (case, site, tags, lands) in [
            (
                "the adopted unit",
                FileSite::AdoptedUnit,
                remix_tags(REMIX_SINGLE, None),
                true,
            ),
            (
                "an unvouched rescan",
                FileSite::Unvouched,
                remix_tags(REMIX_SINGLE, None),
                false,
            ),
            (
                "another album",
                FileSite::AdoptedUnit,
                remix_tags("Another Single", None),
                true,
            ),
            (
                "another release group",
                FileSite::AdoptedUnit,
                remix_tags(REMIX_SINGLE, Some(OTHER_RELEASE_GROUP)),
                true,
            ),
            (
                "another release group in a rescan",
                FileSite::Unvouched,
                remix_tags(REMIX_SINGLE, Some(OTHER_RELEASE_GROUP)),
                false,
            ),
        ] {
            assert_eq!(
                lands.then(|| SlotMatch::exact(slot.clone())),
                match_rescan_track(
                    Path::new("/music/AllttA/Choo Choo/01 - Choo Choo.flac"),
                    &tags,
                    AlbumIdentity::of(&remix_single(), &remixer),
                    site,
                    &candidates,
                )
                .into_slot(),
                "{case}: the AllttA-tagged file lands on the Alligatorz single by its title only \
                 in the adopt",
            );
        }
    }

    #[test]
    fn an_album_tag_without_the_folders_qualifier_names_the_adopted_album() {
        let remix = track(1, 23, "Sucre pimenté (Remix)");
        let candidates = CandidateTrack::prepare(
            vec![track(1, 22, "Banlieusard"), remix.clone()],
            &BTreeSet::new(),
        );
        let mut grodash = artist(None);
        grodash.name = "Grödash".to_owned();
        let tags = MusicTags {
            disc: Some(1),
            track: Some(23),
            title: Some(
                "Sucre pimenté (feat. Oxmo Puccino, Orelsan, Greg Frite, Busta Flex, Youssoupha, \
                 Dabaaz, 3010, 20Syl) (Remix)"
                    .to_owned(),
            ),
            artist: Some("Grödash".to_owned()),
            album_title: Some("Crème 2 la crème".to_owned()),
            album_artist: Some("Grödash".to_owned()),
            ..MusicTags::default()
        };
        let landed = |site| {
            match_rescan_track(
                Path::new(
                    "/music/Grödash/Crème 2 la crème (Summertape)/Grödash - Sucre pimenté.mp3",
                ),
                &tags,
                AlbumIdentity::of(&titled_album("Crème 2 la crème (Summertape)"), &grodash),
                site,
                &candidates,
            )
            .into_slot()
            .map(|slot| slot.track)
        };
        assert_eq!(
            (Some(remix), None),
            (landed(FileSite::AdoptedUnit), landed(FileSite::Unvouched)),
            "in the adopt the file tagged \"Crème 2 la crème\" lands at 23 of \"Crème 2 la crème \
             (Summertape)\"; a rescan still compares the album titles exactly",
        );
    }

    #[test]
    fn an_untitled_file_names_the_adopted_album_only_by_an_agreeing_album_tag() {
        let slot = track(1, 1, "Devil");
        let candidates = CandidateTrack::prepare(vec![slot.clone()], &BTreeSet::new());
        let mut band = artist(None);
        band.name = "Electro Deluxe".to_owned();
        for (case, album_tag, album_title, lands) in [
            (
                "the album's version qualifier",
                "Home",
                "Home (Remixes)",
                false,
            ),
            (
                "the tag's version qualifier",
                "Home (Remixes)",
                "Home",
                false,
            ),
            (
                "the tag's edition qualifier",
                "Home (Deluxe Edition)",
                "Home",
                true,
            ),
            ("another album", "Away", "Home (Summertape)", false),
        ] {
            let tags = MusicTags {
                track: Some(1),
                album_title: Some(album_tag.to_owned()),
                album_artist: Some("Electro Deluxe".to_owned()),
                ..MusicTags::default()
            };
            let claim = match_rescan_track(
                Path::new("/music/Electro Deluxe/Home/01.flac"),
                &tags,
                AlbumIdentity::of(&titled_album(album_title), &band),
                FileSite::AdoptedUnit,
                &candidates,
            );
            assert_eq!(
                if lands {
                    AlbumClaim::Slot(SlotMatch::exact(slot.clone()))
                } else {
                    AlbumClaim::AnotherAlbum
                },
                claim,
                "{case}: a file tagged {album_tag:?} adopted as {album_title:?}",
            );
        }
    }

    const NINETEEN_NINETY_FIVE: [(&str, &str); 4] = [
        ("Johnson", "0e9249bd-3936-4152-9adc-8a9e5dcd41b6"),
        ("Love Hope Change", "9130a000-3784-4c20-8b25-39ee529d7fef"),
        ("Swallowed the Moon", "e6017099-bdfe-45ab-ad77-91a829b596fe"),
        ("Spring", "bce8d628-86b2-4624-93e5-66c025bddece"),
    ];

    fn nineteen_ninety_five() -> Vec<Track> {
        (1_u16..)
            .zip(NINETEEN_NINETY_FIVE)
            .map(|(number, (title, recording))| Track {
                mb_id: Some(MbId::try_from(recording).expect("mbid")),
                ..track(1, number, title)
            })
            .collect()
    }

    fn carrying(recording: &str) -> MusicTags {
        MusicTags {
            recording_mbid: Some(MbId::try_from(recording).expect("mbid")),
            ..MusicTags::default()
        }
    }

    fn nineteen_ninety_five_claim(name: &str, tags: &MusicTags, site: FileSite) -> Option<Track> {
        let mut band = artist(None);
        band.name = "Kruder & Dorfmeister".to_owned();
        match_rescan_track(
            &Path::new("/music/Kruder & Dorfmeister/1995 (2020)").join(name),
            tags,
            AlbumIdentity::of(&titled_album("1995"), &band),
            site,
            &CandidateTrack::prepare(nineteen_ninety_five(), &BTreeSet::new()),
        )
        .into_slot()
        .map(|slot| {
            assert_eq!(
                SlotAgreement::Exact,
                slot.agreement,
                "{name} claims its slot exactly",
            );
            slot.track
        })
    }

    #[test]
    fn in_the_adopt_an_untitled_file_is_named_by_the_title_its_name_gives_its_number() {
        let tracks = nineteen_ninety_five();
        let love_hope_change = "Kruder & Dorfmeister - 1995 - 02 - Love Hope Change.flac";
        for (case, name, tags, site, lands) in [
            (
                "its own number and title",
                love_hope_change,
                carrying(NINETEEN_NINETY_FIVE[1].1),
                FileSite::AdoptedUnit,
                Some(&tracks[1]),
            ),
            (
                "no recording id",
                "04 - Spring.flac",
                MusicTags::default(),
                FileSite::AdoptedUnit,
                Some(&tracks[3]),
            ),
            (
                "a rescan of the album's folder",
                love_hope_change,
                carrying(NINETEEN_NINETY_FIVE[1].1),
                FileSite::OwnedFolder,
                None,
            ),
            (
                "an unvouched rescan",
                love_hope_change,
                carrying(NINETEEN_NINETY_FIVE[1].1),
                FileSite::Unvouched,
                None,
            ),
        ] {
            assert_eq!(
                lands.cloned(),
                nineteen_ninety_five_claim(name, &tags, site),
                "{case}: {name} lands on {lands:?}",
            );
        }
    }

    #[test]
    fn an_untitled_file_whose_name_or_tags_disagree_with_its_slot_is_not_named_by_its_name() {
        for (case, name, tags) in [
            (
                "another track's title at its number",
                "Kruder & Dorfmeister - 1995 - 03 - Johnson.flac",
                MusicTags::default(),
            ),
            (
                "a number the album lacks",
                "Kruder & Dorfmeister - 1995 - 05 - Johnson.flac",
                MusicTags::default(),
            ),
            (
                "a title agreeing only once decorated",
                "04 - Spring (2020 Remaster).flac",
                MusicTags::default(),
            ),
            (
                "a recording id naming another track",
                "Kruder & Dorfmeister - 1995 - 02 - Love Hope Change.flac",
                carrying(NINETEEN_NINETY_FIVE[0].1),
            ),
            (
                "a number tag other than the name's",
                "02 - Love Hope Change.flac",
                MusicTags {
                    track: Some(3),
                    ..MusicTags::default()
                },
            ),
        ] {
            assert_eq!(
                None,
                nineteen_ninety_five_claim(name, &tags, FileSite::AdoptedUnit),
                "{case}: {name} is not named by its name",
            );
        }
    }

    #[test]
    fn a_file_name_title_naming_two_tracks_places_nothing() {
        let candidates =
            CandidateTrack::prepare(album_of(&["Intro", "Bumps", "Intro"]), &BTreeSet::new());
        let mut band = artist(None);
        band.name = "The Deli".to_owned();
        assert_eq!(
            AlbumClaim::NoSlot,
            match_rescan_track(
                Path::new("/music/The Deli/Bumps Tape (2016)/01 - Intro.wav"),
                &MusicTags::default(),
                AlbumIdentity::of(&titled_album("Bumps Tape"), &band),
                FileSite::AdoptedUnit,
                &candidates,
            ),
            "a name whose title reads alike two tracks places nothing",
        );
    }

    fn titled_album(title: &str) -> Album {
        Album {
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            ..remix_single()
        }
    }

    fn album_of(titles: &[&str]) -> Vec<Track> {
        (1_u16..)
            .zip(titles)
            .map(|(number, title)| track(1, number, title))
            .collect()
    }

    fn numbered(candidates: &[Track], number: u16, file_title: &str) -> Option<Track> {
        match_track_in_album(
            &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
            1,
            Some(number),
            &title_tags(Some(number), file_title),
        )
        .map(|slot| slot.track)
    }

    fn remix_tags(album: &str, release_group: Option<&str>) -> MusicTags {
        MusicTags {
            track: Some(1),
            title: Some("Choo Choo (Alligatorz Remix)".to_owned()),
            artist: Some("AllttA".to_owned()),
            album_title: Some(album.to_owned()),
            album_release_group_mbid: release_group
                .map(|raw| MbId::try_from(raw).expect("the release-group id is a valid mbid")),
            ..MusicTags::default()
        }
    }

    fn remix_single() -> Album {
        Album {
            id: 1,
            artist_id: 1,
            mb_id: None,
            title: REMIX_SINGLE.to_owned(),
            release_type: ReleaseType::Single,
            released_at: None,
            monitored: false,
            cover_art_url: None,
        }
    }

    fn claim_on(candidates: &[Track], number: Option<u16>, file_title: &str) -> Option<SlotMatch> {
        match_track_in_album(
            &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
            1,
            number,
            &title_tags(number, file_title),
        )
    }

    fn placed_by(number: Option<u16>) -> FoundBy {
        if number.is_some() {
            FoundBy::Number
        } else {
            FoundBy::Title
        }
    }

    fn by_title_alone(candidates: &[Track], file_title: &str) -> Option<Track> {
        match_track_in_album(
            &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
            1,
            None,
            &title_tags(None, file_title),
        )
        .map(|slot| slot.track)
    }

    #[test]
    fn an_outcome_names_the_album_it_landed_a_file_on() {
        let landed = || LandedTrack {
            track_id: 3,
            disc: 1,
            track: 6,
            title: "T".to_owned(),
            artist: None,
            path: "/x.flac".to_owned(),
            source: "/x.flac".to_owned(),
            size_bytes: 1,
            quality: None,
        };
        let source = || "/y.flac".to_owned();
        let outcomes = [
            MusicImportOutcome::Imported {
                album_id: 7,
                landed: landed(),
            },
            MusicImportOutcome::Replaced {
                album_id: 8,
                landed: landed(),
                replaced: source(),
            },
            MusicImportOutcome::SkippedIdentical {
                album_id: 9,
                landed: landed(),
            },
            MusicImportOutcome::Conflict {
                album_id: 9,
                source: source(),
                destination: source(),
            },
            MusicImportOutcome::NoTrackMatch { source: source() },
            MusicImportOutcome::ContestedSlot {
                album_id: 9,
                track_id: 3,
                source: source(),
                duration_ms: None,
                held: true,
            },
            MusicImportOutcome::RemovedAsCopy {
                album_id: 9,
                track_id: 3,
                source: source(),
                kept: source(),
            },
            MusicImportOutcome::RecordedOnAnotherAlbum {
                album_id: 9,
                source: source(),
            },
            MusicImportOutcome::TaggedForAnotherAlbum {
                album_id: 9,
                source: source(),
            },
            MusicImportOutcome::SkippedNonUtf8Path { path: source() },
        ];
        assert_eq!(
            vec![
                Some(7),
                Some(8),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None
            ],
            outcomes
                .iter()
                .map(MusicImportOutcome::landed_album_id)
                .collect::<Vec<_>>(),
            "an imported file or a better copy names its album; every other outcome none",
        );
    }
}
