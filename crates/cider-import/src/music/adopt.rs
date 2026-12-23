//! The library-scan adopt: a unit's files recorded on an album where they lie,
//! its copies of the album's tracks settled.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::{Album, Artist};
use jiff::Timestamp;

use super::duplicates::{self, FileClaim, HeldFiles, TaggedSource, Verdict};
use super::import::MusicImportPipeline;
use super::matching::{self, AlbumClaim, AlbumIdentity, CandidateTrack, FileSite};
use super::outcome::MusicImportOutcome;
use super::parse::{self, MusicTags};
use super::settling::{self, Settled, SettledClaim};
use crate::error::ImportError;
use crate::reference;
use crate::settle::fingerprint::Listener;

impl<'a> MusicImportPipeline<'a> {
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
                settling::settled_claim(SettledClaim {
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
