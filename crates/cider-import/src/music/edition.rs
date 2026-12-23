//! Which edition of an album holds a library-scan unit's files: the unit's
//! tags, read once, and a dry run of the adopt's own matching against an
//! edition's tracklist.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use cider_core::{EditionSummary, MbId, Track, TrackMetadata};

use super::duplicates::{self, FileClaim, HeldFiles, TaggedSource};
use super::matching::{self, AlbumIdentity, CandidateTrack, FileSite, SlotMatch};
use super::parse::{self, FilePlacement, MusicTags};
use crate::error::ImportError;
use crate::landing;
use crate::settle::fingerprint::{Listener, Program};

/// The audio files of a library-scan unit to place, with their tags, and those
/// whose stream does not read.
#[derive(Debug)]
pub struct UnitFiles {
    files: Vec<UnitFile>,
    unreadable: Vec<PathBuf>,
}

impl UnitFiles {
    /// Read the tags of `files`; a file whose stream does not read is kept
    /// apart, never a file to place.
    ///
    /// # Errors
    /// [`ImportError`] when a blocking tag read did not complete.
    pub async fn read(files: &[PathBuf]) -> Result<Self, ImportError> {
        let mut read = Vec::with_capacity(files.len());
        for source in files {
            let facts = parse::read_tags_and_size(source).await?;
            read.push(UnitFile {
                tags: facts.tags,
                size: facts.size_bytes,
                source: source.clone(),
            });
        }
        Ok(Self::of(read))
    }

    /// How many files there are to place.
    #[must_use]
    pub fn count(&self) -> usize {
        self.files.len()
    }

    /// The files to place.
    #[must_use]
    pub fn readable(&self) -> Vec<PathBuf> {
        self.files.iter().map(|file| file.source.clone()).collect()
    }

    /// The files whose stream does not read.
    #[must_use]
    pub fn unreadable(&self) -> &[PathBuf] {
        &self.unreadable
    }

    /// The release the most files are tagged with, the lowest id on a tie;
    /// `None` when no file names one.
    #[must_use]
    pub fn tagged_release(&self) -> Option<&MbId> {
        let tally = self
            .files
            .iter()
            .filter_map(|file| file.tags.release_mbid.as_ref())
            .fold(
                BTreeMap::<&str, (&MbId, usize)>::new(),
                |mut tally, release| {
                    tally.entry(release.as_str()).or_insert((release, 0)).1 += 1;
                    tally
                },
            );
        tally
            .into_values()
            .rev()
            .max_by_key(|&(_release, count)| count)
            .map(|(release, _count)| release)
    }

    /// Whether `edition` has a slot at every file's disc and track.
    #[must_use]
    pub fn fit_on(&self, edition: &EditionSummary) -> bool {
        self.files.iter().all(|file| {
            let slot = FilePlacement::read(&file.source, &landing::file_stem_lossy(&file.source))
                .slot(&file.tags, |disc, track| edition.has_slot(disc, track));
            slot.track
                .is_none_or(|track| edition.has_slot(slot.disc, track))
        })
    }

    /// How many files the adopt would settle onto `album` were its tracklist
    /// `tracks`, which hold the files of `held` by their listed position (each
    /// listed track's id is its 1-based place in `tracks`' first listing per slot).
    #[must_use]
    pub fn landing_on(
        &self,
        album: AlbumIdentity<'_>,
        tracks: &[TrackMetadata],
        held: &HeldFiles,
    ) -> usize {
        self.landing_among(album, tracklist(tracks), held)
    }

    /// How many files the adopt would settle onto `album`, whose stored tracks
    /// are `tracks`, holding the files of `held`: each file that lands on a track,
    /// replaces its file, takes it from a held image or is a copy of the file
    /// that ends on it.
    #[must_use]
    pub fn landing_among(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &HeldFiles,
    ) -> usize {
        self.taken_among(album, tracks, held).len()
    }

    /// The files the adopt would leave off `album`, whose stored tracks are
    /// `tracks`, holding the files of `held`: each one no track takes.
    #[must_use]
    pub fn left_out_among(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &HeldFiles,
    ) -> Vec<PathBuf> {
        let taken = self.taken_among(album, tracks, held);
        self.files
            .iter()
            .enumerate()
            .filter(|(index, _)| !taken.contains(index))
            .map(|(_, file)| file.source.clone())
            .collect()
    }

    /// Measure which files of `held` each of the unit's files carries the
    /// audio payload of.
    ///
    /// # Errors
    /// [`ImportError`] when a blocking comparison did not complete.
    pub async fn measure(&self, held: &mut HeldFiles) -> Result<(), ImportError> {
        let files: Vec<TaggedSource<'_>> = self
            .files
            .iter()
            .map(|file| TaggedSource {
                source: &file.source,
                tags: &file.tags,
            })
            .collect();
        held.measure(&files).await
    }

    /// Measure, by fingerprint through `program`, how each file the adopt
    /// would claim onto `album`, whose stored tracks are `tracks`, sounds
    /// against its track's one file in `held` and the other files claiming
    /// that track, for each pair the other facts leave undecided.
    pub async fn listen(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &mut HeldFiles,
        program: &Program,
    ) {
        let candidates = CandidateTrack::prepare(tracks, &held.track_ids());
        let slots = self.slots(album, &candidates);
        let mut claims = Self::claims(&slots, &candidates, held);
        held.listen(&mut claims, &mut Listener::new(program)).await;
    }

    fn of(read: Vec<UnitFile>) -> Self {
        let (unreadable, files): (Vec<UnitFile>, Vec<UnitFile>) = read
            .into_iter()
            .partition(|file| parse::unreadable(&file.source, &file.tags));
        Self {
            files,
            unreadable: unreadable.into_iter().map(|file| file.source).collect(),
        }
    }

    fn taken_among(
        &self,
        album: AlbumIdentity<'_>,
        tracks: Vec<Track>,
        held: &HeldFiles,
    ) -> BTreeSet<usize> {
        let candidates = CandidateTrack::prepare(tracks, &held.track_ids());
        let slots = self.slots(album, &candidates);
        held.settle(Self::claims(&slots, &candidates, held))
            .into_iter()
            .filter(|(_, verdict)| verdict.takes_its_track())
            .map(|(index, _)| index)
            .collect()
    }

    fn slots(&self, album: AlbumIdentity<'_>, candidates: &[CandidateTrack]) -> Vec<Slotted<'_>> {
        self.files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.source.to_str().is_some())
            .filter_map(|(index, file)| {
                matching::match_rescan_track(
                    &file.source,
                    &file.tags,
                    album,
                    FileSite::AdoptedUnit,
                    candidates,
                )
                .into_slot()
                .map(|slot| Slotted { index, file, slot })
            })
            .collect()
    }

    fn claims<'slot>(
        slots: &'slot [Slotted<'_>],
        candidates: &[CandidateTrack],
        held: &HeldFiles,
    ) -> Vec<FileClaim<'slot>> {
        slots
            .iter()
            .filter_map(|Slotted { index, file, slot }| {
                file.size.map(|size| FileClaim {
                    file: *index,
                    slot,
                    copy: held.copy_of(
                        &file.source,
                        &file.tags,
                        size,
                        &slot.track,
                        duplicates::title_as_written(
                            &file.source,
                            &file.tags,
                            &slot.track,
                            candidates,
                        ),
                    ),
                })
            })
            .collect()
    }
}

#[derive(Debug)]
struct UnitFile {
    source: PathBuf,
    tags: MusicTags,
    // `None` when it does not stat; such a file is never judged a copy.
    size: Option<u64>,
}

struct Slotted<'file> {
    index: usize,
    file: &'file UnitFile,
    slot: SlotMatch,
}

// The tracks the adopt would match against once `tracks` is stored; never
// stored themselves, so their ids only tell them apart.
fn tracklist(tracks: &[TrackMetadata]) -> Vec<Track> {
    (1..)
        .zip(TrackMetadata::first_per_slot(tracks))
        .map(|(id, track)| Track {
            id,
            album_id: 0,
            mb_id: track.mb_id.clone(),
            disc_number: track.disc_number,
            track_number: track.track_number,
            title: track.title.clone(),
            duration_ms: track.duration_ms,
        })
        .collect()
}

#[cfg(test)]
mod test;
