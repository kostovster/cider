use std::path::Path;

use jiff::Timestamp;

use cider_api::movie_routes::handlers::MOVIES_DISABLED;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_api::{
    AddSeries, AdoptionOutcome, MovieLibrary, ScanReviewError, SeasonMonitor, SeriesLibrary,
    SeriesSource,
};
use cider_core::{CandidateRef, MediaType, Movie, Series, SeriesCandidate, TmdbId, TvdbId};
use cider_import::sidecar::{self, SidecarIds};
use cider_import::tv::{TvImportOutcome, TvImportPipeline};
use cider_import::{AddMovie, ImportError, ImportOutcome, ImportPipeline};
use cider_metadata::matcher::{self, Candidate, CandidateFacts, MatchVerdict};
use cider_metadata::{MetadataError, SeriesMetadataProviderCore};
use cider_parser::LibraryName;
use cider_storage::StorageError;

use crate::library_scan::walk::ScanUnit;
use crate::library_scan::{Deferral, ScanError, UnitVerdict};
use crate::movies::MovieCollaborators;
use crate::tv::TvCollaborators;

use super::answers;
use super::reading::{self, Reading};
use super::{Adoption, CiderScanPipeline, Halt, PlacedBy};

const NO_EPISODE_MATCHED: &str = "no file in the folder matched an episode of the chosen series";

const RECORDED_FOR_ANOTHER_EPISODE: &str =
    "every file in the folder is already recorded for another episode";

const RECORDED_FOR_ANOTHER_MOVIE: &str =
    "the file in the folder is already recorded for another movie";

const MOVIE_COPY_UNSETTLED: &str = "the file in the folder is a copy of the movie's file that \
     could not be deleted or take its place";

const EPISODE_COPIES_UNSETTLED: &str = "no file in the folder could be recorded: each is a copy \
     of an episode's file that could not be deleted or take its place";

const SERIES_ADD_COLLIDES: &str =
    "the series could not be added: a stored series already uses one of its ids";

const MOVIE_ADD_VANISHED: &str = "the movie was removed while the adoption added it; try again";

// Counted AFTER de-duplication, because an auto-adopt is an unattended DB write: if a page's first rows all collapse onto one id, the runner-up that would demote the unit to review must still be reached.
pub const KEYED_CANDIDATES_PER_UNIT: usize = 5;

// Hard ceiling on per-id tvdb lookups for one match unit, so the search for
// [`KEYED_CANDIDATES_PER_UNIT`] distinct candidates cannot walk a whole page.
//
// Twice the target leaves room for the common collapse (several rows resolving
// onto one series) without letting a 20-row page cost 20 lookups.
// In HTTP terms the true ceiling is higher than it reads: each lookup is a
// `cider-http` call carrying its own retry budget, and a deferred unit re-runs
// the whole walk next tick.
// **Residual:** a page where more than this many rows collapse onto the same
// id still stops short of the target, so a runner-up sitting past the ceiling
// is missed and such a unit can auto-adopt where a full walk would have sent it
// to review. Bounded provider spend is worth that tail; a wider bound only
// moves it.
pub const MAX_RESOLVE_ATTEMPTS_PER_UNIT: usize = 2 * KEYED_CANDIDATES_PER_UNIT;

impl CiderScanPipeline {
    pub(super) async fn process_movie(
        &self,
        unit: &ScanUnit,
        placed_by: PlacedBy,
        now: Timestamp,
    ) -> Result<UnitVerdict, Halt> {
        let Some(bundle) = self.movie.clone() else {
            return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                MOVIES_DISABLED.to_owned(),
            )));
        };
        let (Some(file), Some(reading)) = (
            unit.files.first(),
            self.sidecar_reading_of(unit, sidecar::movie_ids(unit.key_path()))
                .await?,
        ) else {
            self.enqueue_listed(unit, None, &[], now).await?;
            return Ok(UnitVerdict::NoMatch);
        };
        let searched =
            reading::movie_verdict(&*bundle.tmdb(), reading.parsed.as_ref(), &reading.evidence)
                .await;
        self.judge_sidecar_verdict(
            unit,
            placed_by,
            reading,
            searched,
            move |tmdb_id, root_folder_id| async move {
                self.adopt_movie_in_place(bundle.as_ref(), tmdb_id, root_folder_id, file, now)
                    .await
            },
            now,
        )
        .await
    }

    pub(super) async fn process_tv(
        &self,
        unit: &ScanUnit,
        placed_by: PlacedBy,
        now: Timestamp,
    ) -> Result<UnitVerdict, Halt> {
        let Some(bundle) = self.tv.clone() else {
            return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                SERIES_DISABLED.to_owned(),
            )));
        };
        let Some(reading) = self
            .sidecar_reading_of(unit, sidecar::series_ids(unit.key_path()))
            .await?
        else {
            self.enqueue_listed(unit, None, &[], now).await?;
            return Ok(UnitVerdict::NoMatch);
        };
        let series_title = match &reading.parsed {
            Some(LibraryName::Episode { series_title, .. }) => Some(series_title.as_str()),
            _ => None,
        };
        let searched =
            reading::series_verdict(&*bundle.series(), series_title, &reading.evidence).await;
        self.judge_sidecar_verdict(
            unit,
            placed_by,
            reading,
            searched,
            move |tvdb_id, root_folder_id| async move {
                self.adopt_series_in_place(bundle.as_ref(), tvdb_id, root_folder_id, unit, now)
                    .await
            },
            now,
        )
        .await
    }

    async fn judge_sidecar_verdict<Id, Adopt, Adopting>(
        &self,
        unit: &ScanUnit,
        placed_by: PlacedBy,
        reading: Reading<SidecarIds>,
        searched: Result<MatchVerdict<Id>, MetadataError>,
        adopt: Adopt,
        now: Timestamp,
    ) -> Result<UnitVerdict, Halt>
    where
        Id: Clone + Into<CandidateRef> + Send + Sync,
        Adopt: FnOnce(Id, i64) -> Adopting + Send,
        Adopting:
            Future<Output = Result<Result<AdoptionOutcome, ScanReviewError>, ScanError>> + Send,
    {
        let verdict = searched.map_err(|err| Halt::of(unit.media_type, err))?;
        let parsed = reading.parsed;
        match (placed_by, verdict) {
            (PlacedBy::Scan, MatchVerdict::Confident { pick, runners_up }) => {
                match adopt(pick.id.clone(), reading.root_folder_id).await? {
                    Ok(_) => Ok(UnitVerdict::Confident),
                    // Never counted confident and searched again on every rescan.
                    Err(refused) => {
                        self.enqueue_match(unit, parsed, pick, runners_up, Some(refused), now)
                            .await?;
                        Ok(UnitVerdict::NeedsReview)
                    }
                }
            }
            (PlacedBy::Scan | PlacedBy::Operator, searched) => self
                .leave_to_operator(unit, parsed, searched, now)
                .await
                .map_err(Halt::from),
        }
    }

    async fn sidecar_reading_of(
        &self,
        unit: &ScanUnit,
        ids: impl Future<Output = SidecarIds>,
    ) -> Result<Option<Reading<SidecarIds>>, ScanError> {
        let roots = self.storage.root_folders().list().await?;
        Ok(reading::read_sidecar(unit, &roots, ids).await)
    }

    pub(super) async fn adopt_movie_in_place(
        &self,
        bundle: &MovieCollaborators,
        tmdb_id: TmdbId,
        root_folder_id: i64,
        file: &str,
        now: Timestamp,
    ) -> Result<Result<AdoptionOutcome, ScanReviewError>, ScanError> {
        let _adopting = self.adoptions.turn().await;
        if self.records_another_movie(tmdb_id, file).await? {
            return Ok(Err(answers::no_file(RECORDED_FOR_ANOTHER_MOVIE)));
        }
        let (movie, is_new) = match self.movie_for(bundle, tmdb_id, root_folder_id, now).await? {
            Added::Created(movie) => (movie, true),
            Added::Stored(movie) => (movie, false),
            Added::Collided => return Ok(Err(ScanReviewError::Conflict(MOVIE_ADD_VANISHED))),
        };
        let notifiers = bundle.notifiers();
        let pipeline = ImportPipeline::new(
            &self.storage,
            &self.events,
            notifiers,
            self.adoptions.clone(),
        );
        let adopted = pipeline
            .adopt_in_place(&movie, Path::new(file), now)
            .await
            .map(|outcome| movie_answer(&outcome))
            .map_err(ScanError::from);
        let landed = matches!(adopted, Ok(Ok(_)));
        self.tell(MediaType::Movies, movie.id, Adoption { is_new, landed });
        adopted
    }

    async fn records_another_movie(&self, tmdb_id: TmdbId, file: &str) -> Result<bool, ScanError> {
        let Some(recorded) = self.storage.movie_files().by_path(file).await? else {
            return Ok(false);
        };
        let candidate = self.storage.movies().by_tmdb_id(tmdb_id).await?;
        Ok(candidate.is_none_or(|movie| movie.id != recorded.movie_id))
    }

    // One a manual add stored since the adoption looked is taken as it is.
    async fn movie_for(
        &self,
        bundle: &MovieCollaborators,
        tmdb_id: TmdbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Added<Movie>, ScanError> {
        if let Some(movie) = self.storage.movies().by_tmdb_id(tmdb_id).await? {
            return Ok(Added::Stored(movie));
        }
        let request = AddMovie {
            tmdb_id,
            root_folder_id,
            quality_profile_id: self.default_quality_profile(MediaType::Movies).await?,
            monitored: false,
        };
        created_else_stored(
            MovieLibrary::add(bundle, &request, now).await,
            self.storage.movies().by_tmdb_id(tmdb_id),
        )
        .await
    }

    pub(super) async fn adopt_series_in_place(
        &self,
        bundle: &TvCollaborators,
        tvdb_id: TvdbId,
        root_folder_id: i64,
        unit: &ScanUnit,
        now: Timestamp,
    ) -> Result<Result<AdoptionOutcome, ScanReviewError>, ScanError> {
        let _adopting = self.adoptions.turn().await;
        let (series, is_new) = match self
            .series_for(bundle, tvdb_id, root_folder_id, now)
            .await?
        {
            Added::Created(series) => (series, true),
            Added::Stored(series) => (series, false),
            Added::Collided => return Ok(Err(ScanReviewError::Conflict(SERIES_ADD_COLLIDES))),
        };
        let notifiers = bundle.notifiers();
        let pipeline = TvImportPipeline::new(
            &self.storage,
            &self.events,
            notifiers,
            self.adoptions.clone(),
        );
        let adopted = pipeline
            .adopt_in_place(&series, unit.key_path(), &unit.file_paths(), now)
            .await
            .map(|outcomes| series_answer(&outcomes))
            .map_err(ScanError::from);
        let landed = matches!(adopted, Ok(Ok(_)));
        self.tell(MediaType::Tv, series.id, Adoption { is_new, landed });
        adopted
    }

    // One a manual add stored since the adoption looked is taken as it is.
    async fn series_for(
        &self,
        bundle: &TvCollaborators,
        tvdb_id: TvdbId,
        root_folder_id: i64,
        now: Timestamp,
    ) -> Result<Added<Series>, ScanError> {
        if let Some(series) = self.storage.series().by_tvdb_id(tvdb_id).await? {
            return Ok(Added::Stored(series));
        }
        let request = AddSeries {
            source: SeriesSource::Tvdb(tvdb_id),
            root_folder_id,
            quality_profile_id: self.default_quality_profile(MediaType::Tv).await?,
            monitored: false,
            season_monitor: SeasonMonitor::None,
        };
        created_else_stored(
            SeriesLibrary::add(bundle, &request, now).await,
            self.storage.series().by_tvdb_id(tvdb_id),
        )
        .await
    }
}

// A collision no stored row explains is the unit's outcome, not the run's.
enum Added<T> {
    Created(T),
    Stored(T),
    Collided,
}

// A create that collides takes the row a manual add stored meanwhile.
async fn created_else_stored<T, F>(
    created: Result<T, ImportError>,
    stored_meanwhile: F,
) -> Result<Added<T>, ScanError>
where
    F: Future<Output = Result<Option<T>, StorageError>>,
{
    match created {
        Ok(row) => Ok(Added::Created(row)),
        Err(ImportError::Storage(StorageError::AlreadyExists(_))) => Ok(stored_meanwhile
            .await?
            .map_or(Added::Collided, Added::Stored)),
        Err(err) => Err(ScanError::from(err)),
    }
}

fn series_answer(outcomes: &[TvImportOutcome]) -> Result<AdoptionOutcome, ScanReviewError> {
    let landed = |outcome: &TvImportOutcome| {
        matches!(
            outcome,
            TvImportOutcome::Imported { .. }
                | TvImportOutcome::Upgraded { .. }
                | TvImportOutcome::SkippedIdentical { .. }
                | TvImportOutcome::RemovedAsCopy { .. }
        )
    };
    let elsewhere = |outcome: &TvImportOutcome| matches!(outcome, TvImportOutcome::Conflict { .. });
    let unsettled =
        |outcome: &TvImportOutcome| matches!(outcome, TvImportOutcome::Unsettled { .. });
    if outcomes.iter().any(landed) {
        Ok(AdoptionOutcome::Recorded)
    } else if !outcomes.is_empty() && outcomes.iter().all(elsewhere) {
        Err(answers::no_file(RECORDED_FOR_ANOTHER_EPISODE))
    } else if outcomes.iter().any(unsettled) {
        Err(answers::no_file(EPISODE_COPIES_UNSETTLED))
    } else {
        Err(answers::no_file(NO_EPISODE_MATCHED))
    }
}

fn movie_answer(outcome: &ImportOutcome) -> Result<AdoptionOutcome, ScanReviewError> {
    match outcome {
        ImportOutcome::Conflict { .. } => Err(answers::no_file(RECORDED_FOR_ANOTHER_MOVIE)),
        ImportOutcome::Unsettled { .. } => Err(answers::no_file(MOVIE_COPY_UNSETTLED)),
        ImportOutcome::Imported { .. }
        | ImportOutcome::Upgraded { .. }
        | ImportOutcome::SkippedIdentical { .. }
        | ImportOutcome::RemovedAsCopy { .. } => Ok(AdoptionOutcome::Recorded),
    }
}

pub enum SeriesKeying {
    Keyed(Vec<Candidate<TvdbId>>),
    ProviderFailed(MetadataError),
}

pub async fn keyed_series_candidates(
    service: &dyn SeriesMetadataProviderCore,
    series_title: &str,
) -> SeriesKeying {
    let raw = match service.search_series(series_title, None).await {
        Ok(raw) => raw,
        Err(err) => return SeriesKeying::ProviderFailed(err),
    };
    let mut scored: Vec<(f64, SeriesCandidate)> = raw
        .into_iter()
        .map(|candidate| {
            (
                matcher::title_score(series_title, &candidate.title),
                candidate,
            )
        })
        // `decide` drops these anyway, so no lookup is spent resolving them.
        .filter(|(title_score, _)| matcher::REVIEW_FLOOR <= *title_score)
        .collect();
    scored.sort_by(|(left, _), (right, _)| right.total_cmp(left));

    let mut candidates: Vec<Candidate<TvdbId>> = Vec::with_capacity(KEYED_CANDIDATES_PER_UNIT);
    let mut unkeyable = 0usize;
    let mut attempts = 0usize;
    for (title_score, candidate) in scored {
        if KEYED_CANDIDATES_PER_UNIT <= candidates.len()
            || MAX_RESOLVE_ATTEMPTS_PER_UNIT <= attempts
        {
            break;
        }
        let keyed = match candidate.tmdb_id {
            Some(tmdb_id) => {
                attempts += 1;
                match service.resolve_tvdb_from_tmdb(tmdb_id).await {
                    Ok(keyed) => keyed,
                    Err(err) => return SeriesKeying::ProviderFailed(err),
                }
            }
            None => None,
        };
        let Some(tvdb_id) = keyed else {
            unkeyable += 1;
            tracing::debug!(
                candidate = %super::sanitized(&candidate.title),
                series = %super::sanitized(series_title),
                "[scan] series candidate has no tvdb cross-reference; dropped from the verdict",
            );
            continue;
        };
        keep_first(
            &mut candidates,
            Candidate {
                id: tvdb_id,
                title_score,
                numbers_agree: matcher::numbers_agree(series_title, &candidate.title),
                title: candidate.title,
                year: candidate.year,
                poster_url: candidate.poster_url.map(Box::new),
                facts: CandidateFacts::titled(title_score),
            },
        );
    }
    if candidates.is_empty() && 0 < unkeyable {
        tracing::warn!(
            series = %super::sanitized(series_title),
            unkeyable,
            "[scan] no series candidate carries a tvdb id; the unit goes to review",
        );
    }
    SeriesKeying::Keyed(candidates)
}

// The caller walks its rows best score first, so the first row kept for a series
// is its best-scoring one.
fn keep_first(candidates: &mut Vec<Candidate<TvdbId>>, kept: Candidate<TvdbId>) {
    if !candidates.iter().any(|seen| seen.id == kept.id) {
        candidates.push(kept);
    }
}

#[cfg(test)]
mod test;
