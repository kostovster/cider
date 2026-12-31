use std::collections::HashSet;
use std::path::PathBuf;

use jiff::Timestamp;

use cider_api::ReviewCandidate;
use cider_api::music_routes::handlers::MUSIC_DISABLED;
use cider_core::{Album, Artist, CandidateRef, MbId, MediaType, MusicRef, Track};
use cider_import::music::{HeldFiles, LibraryCopies};
use cider_import::reference;
use cider_import::{AlbumIdentity, ImportError, UnitFiles};
use cider_metadata::matcher::{self, Candidate, MatchVerdict, MusicNames};
use cider_parser::LibraryName;
use cider_storage::{ScanReviewItem, StorageError};

use crate::library_scan::walk::ScanUnit;
use crate::library_scan::{Deferral, ScanError, Unanswered, UnitVerdict};
use crate::music::{ListedTracks, MusicCollaborators};

use super::answers::{self, MusicAdoption};
use super::reading::{self, Reading};
use super::{CiderScanPipeline, Halt, PlacedBy, RecordedFiles};

// The most candidates of one music unit its files are tried against, in review
// order, before it waits on the review screen; each try of an album the
// library lacks costs up to four MusicBrainz requests at one a second.
pub const PROVEN_CANDIDATES_PER_UNIT: usize = 4;

impl CiderScanPipeline {
    pub(super) async fn music_reading_of(
        &self,
        unit: &ScanUnit,
    ) -> Result<Option<Reading<MusicNames>>, ScanError> {
        let roots = self.storage.root_folders().list().await?;
        reading::read_music(unit, &roots, PROVEN_CANDIDATES_PER_UNIT).await
    }

    // All matching runs through the one shared MusicBrainz instance the bundle
    // holds. `None`: the folder reads as nothing and its files name nothing, so
    // nothing was asked.
    pub(super) async fn search_music(
        &self,
        bundle: &MusicCollaborators,
        unit: &ScanUnit,
    ) -> Result<Option<MusicSearched>, Halt> {
        let Some(reading) = self.music_reading_of(unit).await? else {
            return Ok(None);
        };
        let Reading {
            root_folder_id,
            parsed,
            evidence: names,
        } = reading;
        let provider = bundle.metadata();
        let searched = matcher::match_music(&*provider, &names).await;
        drop(provider);
        let verdict = searched.map_err(|err| Halt::of(MediaType::Music, err))?;
        Ok(Some(MusicSearched {
            root_folder_id,
            parsed,
            verdict,
        }))
    }

    pub(super) async fn process_music(
        &self,
        unit: &ScanUnit,
        placed_by: PlacedBy,
        now: Timestamp,
    ) -> Result<UnitVerdict, Halt> {
        let Some(bundle) = self.music.clone() else {
            return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                MUSIC_DISABLED.to_owned(),
            )));
        };
        let Some(MusicSearched {
            root_folder_id,
            parsed,
            verdict,
        }) = self.search_music(&bundle, unit).await?
        else {
            self.enqueue_listed(unit, None, &[], now).await?;
            return Ok(UnitVerdict::NoMatch);
        };
        if matches!(placed_by, PlacedBy::Operator) {
            return self
                .leave_to_operator(unit, parsed, verdict, now)
                .await
                .map_err(Halt::from);
        }

        let judging = MusicJudging {
            bundle: bundle.as_ref(),
            unit,
            root_folder_id,
            now,
        };
        let tried: Vec<Contender> = match &verdict {
            MatchVerdict::Confident { pick, runners_up } => {
                Contender::all(std::iter::once(pick).chain(runners_up)).collect()
            }
            MatchVerdict::NeedsReview(candidates) => Contender::all(candidates.iter()).collect(),
            MatchVerdict::NoMatch => Vec::new(),
        };
        let removed = self
            .removed_among(unit, &tried[..tried.len().min(PROVEN_CANDIDATES_PER_UNIT)])
            .await?;
        match verdict {
            MatchVerdict::Confident { pick, runners_up } => {
                self.judge_confident(&judging, parsed, pick, runners_up, &removed)
                    .await
            }
            MatchVerdict::NeedsReview(candidates) => {
                self.judge_for_review(&judging, parsed, candidates, &removed)
                    .await
            }
            MatchVerdict::NoMatch => {
                self.enqueue_listed(unit, parsed, &[], now).await?;
                Ok(UnitVerdict::NoMatch)
            }
        }
    }

    async fn judge_confident(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        pick: Candidate<MusicRef>,
        runners_up: Vec<Candidate<MusicRef>>,
        removed: &HashSet<CandidateRef>,
    ) -> Result<UnitVerdict, Halt> {
        let named = CandidateRef::from(pick.id.clone());
        if removed.contains(&named) {
            self.judge_for_review(
                judging,
                parsed,
                super::pick_first(pick, runners_up),
                removed,
            )
            .await
        } else {
            let adoption = judging
                .adopt(self, pick.id.artist.clone(), pick.id.release_group.clone())
                .await?;
            if adoption.whole() {
                Ok(UnitVerdict::Confident)
            } else {
                let review = super::pick_first(pick, runners_up);
                self.judge_runners_up(judging, parsed, &review, named, adoption, removed)
                    .await
            }
        }
    }

    async fn judge_runners_up(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        review: &[Candidate<MusicRef>],
        named: CandidateRef,
        adoption: MusicAdoption,
        removed: &HashSet<CandidateRef>,
    ) -> Result<UnitVerdict, Halt> {
        let runners_up = Contender::all(review.iter().skip(1))
            .take(PROVEN_CANDIDATES_PER_UNIT - 1)
            .collect();
        let (named, adoption) = match self.adopt_proven(judging, runners_up, removed).await? {
            Some(proven) => (proven.contender.id(), proven.adoption),
            None => (named, adoption),
        };
        self.settle_music(judging, parsed, review, named, adoption)
            .await
            .map_err(Halt::from)
    }

    async fn judge_for_review(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        candidates: Vec<Candidate<MusicRef>>,
        removed: &HashSet<CandidateRef>,
    ) -> Result<UnitVerdict, Halt> {
        let contenders = Contender::all(candidates.iter())
            .take(PROVEN_CANDIDATES_PER_UNIT)
            .collect();
        let Some(proven) = self.adopt_proven(judging, contenders, removed).await? else {
            self.enqueue_review(judging.unit, parsed, &candidates, judging.now)
                .await?;
            return Ok(UnitVerdict::NeedsReview);
        };
        self.settle_music(
            judging,
            parsed,
            &candidates,
            proven.contender.id(),
            proven.adoption,
        )
        .await
        .map_err(Halt::from)
    }

    // A unit the adoption could not record whole goes to review with `review`,
    // and with why when it recorded nothing, never counted confident and
    // searched again on every rescan.
    async fn settle_music(
        &self,
        judging: &MusicJudging<'_>,
        parsed: Option<LibraryName>,
        review: &[Candidate<MusicRef>],
        named: CandidateRef,
        adoption: MusicAdoption,
    ) -> Result<UnitVerdict, ScanError> {
        if adoption.whole() {
            return Ok(UnitVerdict::Confident);
        }
        let refused = answers::music_review_answer(adoption, judging.unit.key_path()).err();
        self.enqueue_judged(judging.unit, parsed, review, named, refused, judging.now)
            .await?;
        Ok(UnitVerdict::NeedsReview)
    }

    async fn adopt_proven(
        &self,
        judging: &MusicJudging<'_>,
        contenders: Vec<Contender>,
        removed: &HashSet<CandidateRef>,
    ) -> Result<Option<ProvenAdoption>, Halt> {
        let contenders = without(contenders, removed);
        let Some(contender) = self.first_proven(judging, contenders).await? else {
            return Ok(None);
        };
        let adoption = judging
            .adopt(
                self,
                contender.artist.clone(),
                contender.release_group.clone(),
            )
            .await?;
        Ok(Some(ProvenAdoption {
            contender,
            adoption,
        }))
    }

    // A provider that does not answer a proof ends the tries.
    pub(super) async fn first_proven(
        &self,
        judging: &MusicJudging<'_>,
        contenders: Vec<Contender>,
    ) -> Result<Option<Contender>, Halt> {
        for contender in contenders {
            if self
                .proves(judging.bundle, &contender, judging.unit)
                .await?
            {
                return Ok(Some(contender));
            }
        }
        Ok(None)
    }

    // A file another album records proves nothing.
    async fn proves(
        &self,
        bundle: &MusicCollaborators,
        contender: &Contender,
        unit: &ScanUnit,
    ) -> Result<bool, Halt> {
        let stored = self
            .storage
            .albums()
            .holding(&contender.release_group)
            .await?;
        let recorded = RecordedFiles::of(&self.storage, unit, stored.as_ref()).await?;
        if unit.files.is_empty() || 0 < recorded.elsewhere {
            Ok(false)
        } else {
            let tracks = match &stored {
                Some(album) => self.storage.tracks().by_album(album.id).await?,
                None => Vec::new(),
            };
            self.proves_unrecorded(
                bundle,
                contender,
                stored,
                tracks,
                &recorded.unrecorded,
                !recorded.on_album.is_empty(),
            )
            .await
        }
    }

    // `held_on_album`: the album records a file of the unit already.
    async fn proves_unrecorded(
        &self,
        bundle: &MusicCollaborators,
        contender: &Contender,
        stored: Option<Album>,
        tracks: Vec<Track>,
        unrecorded: &[PathBuf],
        held_on_album: bool,
    ) -> Result<bool, Halt> {
        let unit = UnitFiles::read(unrecorded).await.map_err(ScanError::from)?;
        let artist = match &stored {
            Some(album) => self.storage.artists().by_id(album.artist_id).await?,
            None => self.storage.artists().by_mb_id(&contender.artist).await?,
        };
        match (&stored, &artist) {
            (Some(album), Some(artist)) if !tracks.is_empty() => {
                let mut held = HeldFiles::read(&self.storage, album, &tracks)
                    .await
                    .map_err(ScanError::from)?;
                unit.measure(&mut held).await.map_err(ScanError::from)?;
                let identity = AlbumIdentity::of(album, artist);
                if let Some(program) = &self.fingerprints {
                    unit.listen(identity, tracks.clone(), &mut held, program)
                        .await;
                }
                let left_out = unit.left_out_among(identity, tracks.clone(), &held);
                let landing = unit.count().strict_sub(left_out.len());
                if (held_on_album || 0 < landing)
                    && (left_out.is_empty() || self.library_holds(album, &left_out).await?)
                {
                    Ok(true)
                } else {
                    let edition = self
                        .storage
                        .albums()
                        .edition(album.id)
                        .await?
                        .ok_or(ImportError::AlbumNotFound { id: album.id })?;
                    let listed = ListedTracks {
                        tracks: &tracks,
                        edition,
                    };
                    self.edition_proves(bundle, contender, identity, &unit, &held, Some(listed))
                        .await
                }
            }
            (Some(album), Some(artist)) => {
                let ranked_by = self.storage.artists().by_mb_id(&contender.artist).await?;
                let held = self.copies_ranked_by(ranked_by.as_ref()).await?;
                self.edition_proves(
                    bundle,
                    contender,
                    AlbumIdentity::of(album, artist),
                    &unit,
                    &held,
                    None,
                )
                .await
            }
            (Some(album), None) => Err(Halt::from(ImportError::AlbumNotFound { id: album.id })),
            (None, artist) => {
                let credit = artist
                    .as_ref()
                    .map(|artist| artist.name.as_str())
                    .or(contender.credit.as_deref());
                let album =
                    AlbumIdentity::listed(&contender.release_group, &contender.title, credit);
                let held = self.copies_ranked_by(artist.as_ref()).await?;
                self.edition_proves(bundle, contender, album, &unit, &held, None)
                    .await
            }
        }
    }

    async fn library_holds(&self, album: &Album, files: &[PathBuf]) -> Result<bool, ScanError> {
        let artists = [album.artist_id];
        let listening = self.listening(&artists);
        Ok(
            LibraryCopies::read(&self.storage, Some(album), files, listening)
                .await?
                .hold_every_file(),
        )
    }

    async fn copies_ranked_by(&self, artist: Option<&Artist>) -> Result<HeldFiles, ScanError> {
        let id = match artist {
            Some(artist) => artist.quality_profile_id,
            None => self.default_quality_profile(MediaType::Music).await?,
        };
        let profile = reference::quality_profile(&self.storage, id).await?;
        Ok(HeldFiles::none(profile))
    }

    async fn edition_proves(
        &self,
        bundle: &MusicCollaborators,
        contender: &Contender,
        album: AlbumIdentity<'_>,
        unit: &UnitFiles,
        held: &HeldFiles,
        listed: Option<ListedTracks<'_>>,
    ) -> Result<bool, Halt> {
        let provider = bundle.metadata();
        let judged = crate::music::edition_takes_every_file(
            &*provider,
            album,
            &contender.release_group,
            unit,
            held,
            listed,
        )
        .await;
        drop(provider);
        match judged {
            Ok(proven) => Ok(proven),
            Err(err) => match Unanswered::of(MediaType::Music, err) {
                Ok(unanswered) => Err(Halt::Unanswered(unanswered)),
                Err(err) => {
                    tracing::debug!(
                        release_group = contender.release_group.as_str(),
                        error = %err,
                        "[scan] a candidate's editions could not be read, so its tracklist proves nothing",
                    );
                    Ok(false)
                }
            },
        }
    }

    // The scan and the review pass never adopt onto an artist or album the
    // operator removed; the operator's own Adopt still can.
    async fn removed_among(
        &self,
        unit: &ScanUnit,
        contenders: &[Contender],
    ) -> Result<HashSet<CandidateRef>, ScanError> {
        let mut removed = HashSet::new();
        for contender in contenders {
            if self
                .storage
                .albums()
                .is_removed(&contender.artist, &contender.release_group)
                .await?
            {
                let candidate = contender.id();
                tracing::info!(
                    folder = %super::sanitized(&unit.key),
                    candidate = %candidate,
                    "[scan] a candidate whose artist or album the operator removed is left \
                     out; only an Adopt adds it back",
                );
                removed.insert(candidate);
            }
        }
        Ok(removed)
    }

    pub(super) async fn unremoved(
        &self,
        unit: &ScanUnit,
        contenders: Vec<Contender>,
    ) -> Result<Vec<Contender>, ScanError> {
        let removed = self.removed_among(unit, &contenders).await?;
        Ok(without(contenders, &removed))
    }
}

pub struct Contender {
    pub artist: MbId,
    release_group: MbId,
    title: String,
    credit: Option<String>,
}

struct ProvenAdoption {
    contender: Contender,
    adoption: MusicAdoption,
}

impl Contender {
    pub fn all<'candidates, I>(candidates: I) -> impl Iterator<Item = Self> + use<'candidates, I>
    where
        I: Iterator<Item = &'candidates Candidate<MusicRef>>,
    {
        candidates.map(|candidate| Self {
            artist: candidate.id.artist.clone(),
            release_group: candidate.id.release_group.clone(),
            title: candidate.title.clone(),
            credit: candidate.facts.credit.clone(),
        })
    }
}

impl Contender {
    pub fn listed_on(row: &ScanReviewItem) -> Result<Vec<Self>, ScanError> {
        let candidates =
            ReviewCandidate::decode_list(&row.candidates).map_err(StorageError::from)?;
        Ok(candidates
            .iter()
            .filter_map(|candidate| {
                let listed = Self::listed(candidate);
                if listed.is_none() {
                    tracing::warn!(
                        review_item = row.id,
                        candidate = %candidate.id,
                        "[scan] a review row lists a candidate that names no music release group; the pass leaves it out",
                    );
                }
                listed
            })
            .take(PROVEN_CANDIDATES_PER_UNIT)
            .collect())
    }

    fn listed(candidate: &ReviewCandidate) -> Option<Self> {
        match &candidate.id {
            CandidateRef::Music(MusicRef {
                artist,
                release_group,
            }) => Some(Self {
                artist: artist.clone(),
                release_group: release_group.clone(),
                title: candidate.title.clone(),
                credit: candidate.artist.clone(),
            }),
            CandidateRef::Movie(_) | CandidateRef::Series(_) => None,
        }
    }

    pub fn id(&self) -> CandidateRef {
        CandidateRef::Music(MusicRef {
            artist: self.artist.clone(),
            release_group: self.release_group.clone(),
        })
    }
}

pub struct MusicSearched {
    root_folder_id: i64,
    pub parsed: Option<LibraryName>,
    pub verdict: MatchVerdict<MusicRef>,
}

pub struct MusicJudging<'unit> {
    pub bundle: &'unit MusicCollaborators,
    pub unit: &'unit ScanUnit,
    pub root_folder_id: i64,
    pub now: Timestamp,
}

impl MusicJudging<'_> {
    async fn adopt(
        &self,
        pipeline: &CiderScanPipeline,
        artist: MbId,
        release_group: MbId,
    ) -> Result<MusicAdoption, Halt> {
        pipeline
            .adopt_music_in_place(
                self.bundle,
                artist,
                release_group,
                self.root_folder_id,
                self.unit,
                self.now,
            )
            .await
    }
}

fn without(contenders: Vec<Contender>, removed: &HashSet<CandidateRef>) -> Vec<Contender> {
    contenders
        .into_iter()
        .filter(|contender| !removed.contains(&contender.id()))
        .collect()
}
