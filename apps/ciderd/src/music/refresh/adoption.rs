//! The tracklist a library-scan adoption gives an album: the edition of its
//! release group that holds the unit's files.

use std::collections::HashSet;
use std::iter;
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use cider_core::{
    Album, AlbumEdition, EditionSummary, Editions, MbId, MediaType, Track, TrackMetadata,
};
use cider_import::music::{HeldFiles, TrackMove};
use cider_import::reference;
use cider_import::{AlbumIdentity, ImportError, UnitFiles};
use cider_metadata::{MetadataError, MusicMetadataProviderCore};
use cider_storage::{EditionRewrite, EditionTrack, KeptTrack, Storage};

use super::edition;
use crate::library_scan::Unanswered;

// The most tracklists one adoption reads, the standard edition's included.
const EDITION_LOOKUPS_PER_UNIT: usize = 3;

/// Whether an album holds tracks, and why not when it does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tracklist {
    /// The album holds tracks.
    Held,
    /// The provider lists no tracks for the album's release group, lists no
    /// release of it, or refuses the fetch in a way a retry would meet again.
    Unlisted,
}

/// The tracklist an album lists already: its stored tracks and the edition
/// they are.
pub struct ListedTracks<'tracks> {
    pub tracks: &'tracks [Track],
    pub edition: AlbumEdition,
}

/// Give `album`, the album of `release_group`, the tracks of the edition that
/// holds the unit `files`, those the standard edition lacks optional, stamped
/// refreshed and judged; an album holding tracks takes it only when it lists
/// every track holding a file, which keeps its row. [`Unanswered`] when the
/// provider did not answer a fetch.
///
/// # Errors
/// [`ImportError`] when storage or a blocking tag read fails.
pub async fn ensure_album_tracks(
    storage: &Storage,
    provider: &dyn MusicMetadataProviderCore,
    album: &Album,
    release_group: &MbId,
    files: &[PathBuf],
) -> Result<Result<Tracklist, Unanswered>, ImportError> {
    let tracks = storage.tracks().by_album(album.id).await?;
    let recorded = storage.track_files().by_album(album.id).await?;
    let holding_files = recorded.iter().map(|file| file.track_id).collect();
    let artist = reference::album_artist(storage, album).await?;
    let unit = UnitFiles::read(files).await?;
    let mut held = HeldFiles::read(storage, album, &tracks).await?;
    unit.measure(&mut held).await?;
    let on_record: HashSet<&Path> = recorded.iter().map(|file| Path::new(&file.path)).collect();
    let unrecorded: Vec<PathBuf> = files
        .iter()
        .filter(|file| !on_record.contains(file.as_path()))
        .cloned()
        .collect();
    let read;
    let arriving = if unrecorded.len() == files.len() {
        &unit
    } else {
        read = UnitFiles::read(&unrecorded).await?;
        &read
    };
    let choice = Choice {
        album,
        trial: Trial {
            provider,
            album: AlbumIdentity::of(album, &artist),
            unit: &unit,
            arriving,
            tracks: &tracks,
            stored: Stored::of(&tracks, &holding_files),
            held: &held,
        },
    };
    choice.fill(storage, release_group).await
}

/// Whether the edition an adoption would give `album` of `release_group` takes
/// every file of `unit`, each onto a track of its own or as a copy of one that
/// takes it, its copies ranked as `held` ranks them; for an album `listed`
/// already, only another tracklist listing every track `held` fills counts:
/// another edition's, or the standard one's as it is today. `false` when the
/// provider lists no edition of it.
///
/// # Errors
/// The provider's [`MetadataError`] when it does not answer or refuses.
pub async fn edition_takes_every_file(
    provider: &dyn MusicMetadataProviderCore,
    album: AlbumIdentity<'_>,
    release_group: &MbId,
    unit: &UnitFiles,
    held: &HeldFiles,
    listed: Option<ListedTracks<'_>>,
) -> Result<bool, MetadataError> {
    match provider.release_group_editions(release_group).await {
        Ok(Some(editions)) => {
            let (tracks, recorded) = listed.map_or((&[][..], None), |listed| {
                (listed.tracks, Some(listed.edition))
            });
            let holding: HashSet<i64> = held.track_ids().into_iter().collect();
            let trial = Trial {
                provider,
                album,
                unit,
                arriving: unit,
                tracks,
                stored: Stored::of(tracks, &holding),
                held,
            };
            let trials = trial.try_editions(&editions).await?;
            let standard = &editions.standard().id;
            let best = trials.best(standard);
            Ok(trial.settles(best) && trial.pick(best, standard).rewrites(recorded.as_ref()))
        }
        Ok(None) | Err(MetadataError::NotFound) => Ok(false),
        Err(err) => Err(err),
    }
}

struct Choice<'unit> {
    album: &'unit Album,
    trial: Trial<'unit>,
}

struct Trial<'unit> {
    provider: &'unit dyn MusicMetadataProviderCore,
    album: AlbumIdentity<'unit>,
    unit: &'unit UnitFiles,
    // The files of `unit` the album does not record yet.
    arriving: &'unit UnitFiles,
    tracks: &'unit [Track],
    stored: Stored<'unit>,
    held: &'unit HeldFiles,
}

impl Choice<'_> {
    async fn fill(
        &self,
        storage: &Storage,
        release_group: &MbId,
    ) -> Result<Result<Tracklist, Unanswered>, ImportError> {
        match self.choose(release_group).await {
            Ok(Some(chosen)) if self.trial.stored.is_empty() => {
                self.store(storage, &chosen).await.map(Ok)
            }
            Ok(Some(chosen)) => self.rewrite(storage, chosen).await.map(Ok),
            Ok(None) if self.trial.stored.is_empty() => Ok(Ok(Tracklist::Unlisted)),
            Ok(None) => Ok(Ok(Tracklist::Held)),
            Err(err) => {
                tracing::warn!(
                    album_id = self.album.id,
                    release_group = release_group.as_str(),
                    error = %err,
                    "[scan] the album's tracklist could not be fetched",
                );
                Ok(Unanswered::of(MediaType::Music, err).map_or(Ok(Tracklist::Unlisted), Err))
            }
        }
    }

    async fn rewrite(&self, storage: &Storage, chosen: Chosen) -> Result<Tracklist, ImportError> {
        let stored_edition = storage.albums().edition(self.album.id).await?;
        if chosen.pick.rewrites(stored_edition.as_ref()) {
            let rewrite = self.trial.stored.rewrite_to(chosen);
            let rewritten = storage
                .tracks()
                .rewrite_edition(self.album.id, &rewrite, Timestamp::now())
                .await?;
            if rewritten {
                tracing::info!(
                    album_id = self.album.id,
                    edition = ?rewrite.edition,
                    kept = rewrite.kept.len(),
                    dropped = rewrite.dropped.len(),
                    added = rewrite.added.len(),
                    "[scan] rewrote the album's tracklist from the edition that holds the folder's files",
                );
            }
        } else if !chosen.pick.keeps_recorded {
            tracing::info!(
                album_id = self.album.id,
                "[scan] no edition lists every track holding a file; the album keeps its tracklist",
            );
        }
        Ok(Tracklist::Held)
    }

    async fn choose(&self, release_group: &MbId) -> Result<Option<Chosen>, MetadataError> {
        let editions = match self
            .trial
            .provider
            .release_group_editions(release_group)
            .await
        {
            Ok(Some(editions)) => editions,
            Ok(None) | Err(MetadataError::NotFound) => {
                tracing::debug!(
                    album_id = self.album.id,
                    release_group = release_group.as_str(),
                    "[scan] the album's release group lists no tracks yet",
                );
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        let standard = &editions.standard().id;
        let trials = self.trial.try_editions(&editions).await?;
        let best = trials.best(standard);
        let pick = self.trial.pick(best, standard);
        let chosen = match &pick.edition {
            AlbumEdition::Standard => self.chosen(best, pick, &[]),
            AlbumEdition::Release(_) => {
                let fetched;
                let standard_tracks = if let Some(tracks) = trials.tracks_of(standard) {
                    tracks
                } else {
                    fetched = self.trial.provider.edition_tracks(standard).await?;
                    &fetched
                };
                self.chosen(best, pick, standard_tracks)
            }
        };
        Ok((!chosen.tracks.is_empty()).then_some(chosen))
    }

    fn chosen(&self, best: &Tried, pick: Pick, standard: &[TrackMetadata]) -> Chosen {
        let slots: Vec<&TrackMetadata> = TrackMetadata::first_per_slot(&best.tracks).collect();
        Chosen {
            pick,
            tracks: edition_tracks(&slots, standard),
            counterparts: edition::counterparts(&self.trial.stored.tracks, &slots),
        }
    }

    async fn store(&self, storage: &Storage, chosen: &Chosen) -> Result<Tracklist, ImportError> {
        let populated = storage
            .tracks()
            .populate_edition(
                self.album.id,
                &chosen.pick.edition,
                &chosen.tracks,
                Timestamp::now(),
            )
            .await?;
        if populated {
            tracing::info!(
                album_id = self.album.id,
                edition = ?chosen.pick.edition,
                tracks = chosen.tracks.len(),
                optional = chosen.tracks.iter().filter(|entry| entry.optional).count(),
                "[scan] filled the album from the edition that holds the folder's files",
            );
        }
        Ok(Tracklist::Held)
    }
}

impl Trial<'_> {
    async fn try_editions(&self, editions: &Editions) -> Result<Trials, MetadataError> {
        let candidates = Candidates::of(editions, self.unit);
        let first = self.tried(candidates.first).await?;
        let mut rest = Vec::with_capacity(candidates.rest.len());
        let mut done = self.settles(&first);
        for candidate in candidates.rest {
            if done {
                break;
            }
            let entry = self.tried(candidate).await?;
            done = self.settles(&entry);
            rest.push(entry);
        }
        Ok(Trials { first, rest })
    }

    async fn tried(&self, candidate: &EditionSummary) -> Result<Tried, MetadataError> {
        let tracks = self.provider.edition_tracks(&candidate.id).await?;
        Ok(Tried {
            lands: self.landing_on(self.unit, &tracks),
            keeps_recorded: self.stored.kept_by(&tracks),
            edition: candidate.id.clone(),
            tracks,
        })
    }

    fn landing_on(&self, files: &UnitFiles, tracks: &[TrackMetadata]) -> usize {
        let held = self.held.moved_to(&self.stored.places_on(tracks));
        files.landing_on(self.album, tracks, &held)
    }

    fn pick(&self, best: &Tried, standard: &MbId) -> Pick {
        if &best.edition == standard {
            Pick {
                edition: AlbumEdition::Standard,
                keeps_recorded: best.keeps_recorded,
                outgrows_stored: self.outgrows_stored(best),
            }
        } else {
            Pick {
                edition: AlbumEdition::Release(best.edition.clone()),
                keeps_recorded: best.keeps_recorded,
                outgrows_stored: false,
            }
        }
    }

    // Whether `edition` takes every arriving file and the stored tracks do not.
    fn outgrows_stored(&self, edition: &Tried) -> bool {
        let every = self.arriving.count();
        let stored = self
            .arriving
            .landing_among(self.album, self.tracks.to_vec(), self.held);
        stored < every && self.landing_on(self.arriving, &edition.tracks) == every
    }

    // The choice takes the first edition that keeps every recorded file and
    // lands every file of the unit.
    fn settles(&self, tried: &Tried) -> bool {
        tried.keeps_recorded && 0 < tried.lands && tried.lands == self.unit.count()
    }
}

struct Candidates<'editions> {
    first: &'editions EditionSummary,
    rest: Vec<&'editions EditionSummary>,
}

impl<'editions> Candidates<'editions> {
    fn of(editions: &'editions Editions, unit: &UnitFiles) -> Self {
        let tagged = unit
            .tagged_release()
            .and_then(|release| editions.others().iter().find(|other| &other.id == release));
        let fitting = editions
            .others()
            .iter()
            .filter(|other| tagged.is_none_or(|tagged| tagged.id != other.id))
            .filter(|other| unit.fit_on(other));
        let rest = match tagged {
            Some(_) => iter::once(editions.standard())
                .chain(fitting)
                .take(EDITION_LOOKUPS_PER_UNIT - 1)
                .collect(),
            None => fitting.take(EDITION_LOOKUPS_PER_UNIT - 1).collect(),
        };
        Self {
            first: tagged.unwrap_or_else(|| editions.standard()),
            rest,
        }
    }
}

struct Trials {
    first: Tried,
    rest: Vec<Tried>,
}

impl Trials {
    fn best(&self, standard: &MbId) -> &Tried {
        self.rest.iter().fold(&self.first, |best, entry| {
            if best.rank(standard) < entry.rank(standard) {
                entry
            } else {
                best
            }
        })
    }

    fn tracks_of(&self, edition: &MbId) -> Option<&[TrackMetadata]> {
        iter::once(&self.first)
            .chain(&self.rest)
            .find(|entry| &entry.edition == edition)
            .map(|entry| entry.tracks.as_slice())
    }
}

struct Tried {
    edition: MbId,
    tracks: Vec<TrackMetadata>,
    lands: usize,
    keeps_recorded: bool,
}

impl Tried {
    fn rank(&self, standard: &MbId) -> Rank {
        Rank {
            keeps_recorded: self.keeps_recorded,
            lands: self.lands,
            standard: &self.edition == standard,
        }
    }
}

// The derived order compares the fields top to bottom: an edition keeping
// every recorded file first, then more files landing, then the standard
// edition.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    keeps_recorded: bool,
    lands: usize,
    standard: bool,
}

struct Pick {
    edition: AlbumEdition,
    keeps_recorded: bool,
    // An album on record with the standard edition took its tracks from what
    // the provider listed as that then, which can be another list today.
    outgrows_stored: bool,
}

impl Pick {
    fn rewrites(&self, recorded: Option<&AlbumEdition>) -> bool {
        self.keeps_recorded && (recorded != Some(&self.edition) || self.outgrows_stored)
    }
}

struct Chosen {
    pick: Pick,
    tracks: Vec<EditionTrack>,
    // For each stored track, in `Stored` order, the index in `tracks` of its
    // counterpart.
    counterparts: Vec<Option<usize>>,
}

// An album's stored tracks, those holding a file first, so they take their
// counterparts on an edition before the others.
struct Stored<'tracks> {
    tracks: Vec<&'tracks Track>,
    filed: usize,
}

impl<'tracks> Stored<'tracks> {
    fn of(tracks: &'tracks [Track], filed: &HashSet<i64>) -> Self {
        let (holding, empty): (Vec<&Track>, Vec<&Track>) =
            tracks.iter().partition(|track| filed.contains(&track.id));
        Self {
            filed: holding.len(),
            tracks: holding.into_iter().chain(empty).collect(),
        }
    }

    fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    // The id `UnitFiles::landing_on` gives a stored track's counterpart on
    // `listed` is its 1-based place among the slots.
    fn places_on(&self, listed: &[TrackMetadata]) -> Vec<TrackMove> {
        let slots: Vec<&TrackMetadata> = TrackMetadata::first_per_slot(listed).collect();
        self.tracks
            .iter()
            .zip(edition::counterparts(&self.tracks, &slots))
            .filter_map(|(track, place)| {
                place
                    .and_then(|place| i64::try_from(place).ok())
                    .and_then(|place| place.checked_add(1))
                    .map(|listed| TrackMove {
                        stored: track.id,
                        listed,
                    })
            })
            .collect()
    }

    fn kept_by(&self, listed: &[TrackMetadata]) -> bool {
        let slots: Vec<&TrackMetadata> = TrackMetadata::first_per_slot(listed).collect();
        edition::counterparts(&self.tracks, &slots)
            .iter()
            .take(self.filed)
            .all(Option::is_some)
    }

    fn rewrite_to(&self, chosen: Chosen) -> EditionRewrite {
        let mut places: Vec<Option<EditionTrack>> = chosen.tracks.into_iter().map(Some).collect();
        let mut kept = Vec::new();
        let mut dropped = Vec::new();
        for (track, counterpart) in self.tracks.iter().zip(chosen.counterparts) {
            match counterpart
                .and_then(|place| places.get_mut(place))
                .and_then(Option::take)
            {
                Some(to) => kept.push(KeptTrack { id: track.id, to }),
                None => dropped.push(track.id),
            }
        }
        EditionRewrite {
            edition: chosen.pick.edition,
            kept,
            dropped,
            added: places.into_iter().flatten().collect(),
        }
    }
}

fn edition_tracks(tracks: &[&TrackMetadata], standard: &[TrackMetadata]) -> Vec<EditionTrack> {
    // With `standard` empty every track is on it.
    let extras = if standard.is_empty() {
        vec![false; tracks.len()]
    } else {
        edition::extras_of(tracks, standard)
    };
    tracks
        .iter()
        .copied()
        .zip(extras)
        .map(|(entry, optional)| EditionTrack {
            mb_id: entry.mb_id.clone(),
            disc_number: entry.disc_number,
            track_number: entry.track_number,
            title: entry.title.clone(),
            duration_ms: entry.duration_ms,
            artist_credit: cider_core::known_credit(&entry.artist_credit).map(str::to_owned),
            optional,
        })
        .collect()
}
