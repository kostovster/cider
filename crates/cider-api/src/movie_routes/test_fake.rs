//! A seedable [`MovieLibrary`] for route tests: empty by default, with builders
//! for the rows, answers, refusals and gates a test needs.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{ImdbId, Movie, MovieCandidate, MovieDetail, MovieHistory, TmdbId};
use cider_import::{AddMovie, ImportError, MoviePatch, SearchResult};
use cider_search::ReleaseSearchView;
use cider_storage::{MovieFilter, TrackedMovie};

use crate::movie_routes::MovieLibrary;

/// A root-folder id `update` refuses as an invalid reference.
pub const BAD_REFERENCE_ID: i64 = -42;

#[derive(Default)]
pub struct FakeMovieLibrary {
    movies: Mutex<Vec<Movie>>,
    last_imported: Mutex<HashMap<i64, Timestamp>>,
    candidates: Mutex<Vec<MovieCandidate>>,
    detail: Mutex<Option<MovieDetail>>,
    history: Mutex<Vec<MovieHistory>>,
    search: Mutex<Option<ReleaseSearchView>>,
    grab_handle: Mutex<Option<String>>,
    grab_refusal: Mutex<Option<String>>,
    copy_downloading: Mutex<bool>,
    last_delete_from_disk: Mutex<Option<bool>>,
    // A search-missing waits for a permit; each start and end is reported as `search 1`, `done 1`.
    search_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    search_failing: Mutex<bool>,
    steps: Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>,
}

impl FakeMovieLibrary {
    #[must_use]
    pub fn gate_searches(self, gate: Arc<tokio::sync::Semaphore>) -> Self {
        *self.search_gate.lock().expect("lock") = Some(gate);
        self
    }
    #[must_use]
    pub fn fail_searches(self) -> Self {
        *self.search_failing.lock().expect("lock") = true;
        self
    }
    #[must_use]
    pub fn report_steps(self, steps: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        *self.steps.lock().expect("lock") = Some(steps);
        self
    }
    fn step(&self, step: String) {
        if let Some(steps) = self.steps.lock().expect("lock").as_ref() {
            steps.send(step).expect("the test still listens");
        }
    }
    #[must_use]
    pub fn seed_movie(self, movie: Movie) -> Self {
        self.movies.lock().expect("lock").push(movie);
        self
    }
    #[must_use]
    pub fn seed_last_imported(self, movie_id: i64, at: Timestamp) -> Self {
        self.last_imported
            .lock()
            .expect("lock")
            .insert(movie_id, at);
        self
    }
    #[must_use]
    pub fn seed_candidates(self, candidates: Vec<MovieCandidate>) -> Self {
        *self.candidates.lock().expect("lock") = candidates;
        self
    }
    #[must_use]
    pub fn seed_detail(self, detail: MovieDetail) -> Self {
        *self.detail.lock().expect("lock") = Some(detail);
        self
    }
    #[must_use]
    pub fn seed_history(self, rows: Vec<MovieHistory>) -> Self {
        *self.history.lock().expect("lock") = rows;
        self
    }
    #[must_use]
    pub fn seed_search(self, outcome: ReleaseSearchView) -> Self {
        *self.search.lock().expect("lock") = Some(outcome);
        self
    }
    #[must_use]
    pub fn refuse_grabs(self, detail: String) -> Self {
        *self.grab_refusal.lock().expect("lock") = Some(detail);
        self
    }
    #[must_use]
    pub fn refuse_grabs_as_downloading(self) -> Self {
        *self.copy_downloading.lock().expect("lock") = true;
        self
    }
    #[must_use]
    pub fn seed_grab(self, handle: Option<String>) -> Self {
        *self.grab_handle.lock().expect("lock") = handle;
        self
    }
    fn find(&self, id: i64) -> Option<TrackedMovie> {
        self.movies
            .lock()
            .expect("lock")
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .map(|movie| self.track(movie))
    }
    fn track(&self, movie: Movie) -> TrackedMovie {
        let last_imported_at = self
            .last_imported
            .lock()
            .expect("lock")
            .get(&movie.id)
            .copied();
        TrackedMovie {
            movie,
            last_imported_at,
            total_size_bytes: None,
            quality: None,
        }
    }
    pub fn delete_from_disk_flag(&self) -> Option<bool> {
        *self.last_delete_from_disk.lock().expect("lock")
    }
}

#[async_trait]
impl MovieLibrary for FakeMovieLibrary {
    async fn lookup(&self, _q: &str, _y: Option<u16>) -> Result<Vec<MovieCandidate>, ImportError> {
        Ok(self.candidates.lock().expect("lock").clone())
    }
    async fn detail(&self, tmdb_id: TmdbId) -> Result<MovieDetail, ImportError> {
        self.detail
            .lock()
            .expect("lock")
            .clone()
            .ok_or(ImportError::MetadataNotFound {
                query: tmdb_id.to_string(),
            })
    }
    async fn detail_by_imdb(&self, _id: &ImdbId) -> Result<Option<MovieDetail>, ImportError> {
        Ok(self.detail.lock().expect("lock").clone())
    }
    async fn add(&self, request: &AddMovie, now: Timestamp) -> Result<Movie, ImportError> {
        let detail =
            self.detail
                .lock()
                .expect("lock")
                .clone()
                .ok_or(ImportError::MetadataNotFound {
                    query: request.tmdb_id.to_string(),
                })?;
        let movie = Movie {
            id: 1,
            tmdb_id: request.tmdb_id,
            imdb_id: detail.imdb_id,
            title: detail.title,
            original_title: detail.original_title,
            original_language: None,
            year: detail.year,
            runtime_minutes: detail.runtime_minutes,
            overview: detail.overview,
            genres: detail.genres,
            poster_url: detail.poster_url,
            backdrop_url: detail.backdrop_url,
            monitored: request.monitored,
            root_folder_id: request.root_folder_id,
            quality_profile_id: request.quality_profile_id,
            in_cinemas_at: detail.in_cinemas_at,
            digital_release_at: detail.digital_release_at,
            physical_release_at: detail.physical_release_at,
            added_at: now,
            last_search_at: None,
        };
        self.movies.lock().expect("lock").push(movie.clone());
        Ok(movie)
    }
    async fn get(&self, id: i64) -> Result<Option<TrackedMovie>, ImportError> {
        Ok(self.find(id))
    }
    async fn list(&self, _f: &MovieFilter) -> Result<Vec<TrackedMovie>, ImportError> {
        Ok(self
            .movies
            .lock()
            .expect("lock")
            .iter()
            .cloned()
            .map(|movie| self.track(movie))
            .collect())
    }
    async fn update(&self, id: i64, patch: &MoviePatch) -> Result<Option<Movie>, ImportError> {
        // Model the orchestrator's reference validation: a patch naming the
        // sentinel root folder is rejected as an invalid reference (the real
        // `MovieService` checks existence + media type against storage).
        if patch.root_folder_id == Some(BAD_REFERENCE_ID) {
            return Err(ImportError::InvalidReference {
                kind: "root_folder",
                detail: format!("root folder {BAD_REFERENCE_ID} does not exist"),
            });
        }
        let mut movies = self.movies.lock().expect("lock");
        Ok(movies.iter_mut().find(|movie| movie.id == id).map(|movie| {
            if let Some(m) = patch.monitored {
                movie.monitored = m;
            }
            if let Some(root_folder_id) = patch.root_folder_id {
                movie.root_folder_id = root_folder_id;
            }
            if let Some(quality_profile_id) = patch.quality_profile_id {
                movie.quality_profile_id = quality_profile_id;
            }
            movie.clone()
        }))
    }
    async fn history(&self, id: i64) -> Result<Vec<MovieHistory>, ImportError> {
        let rows: Vec<MovieHistory> = self
            .history
            .lock()
            .expect("lock")
            .iter()
            .filter(|row| row.movie_id == id)
            .cloned()
            .collect();
        let tracked = self
            .movies
            .lock()
            .expect("lock")
            .iter()
            .any(|movie| movie.id == id);
        if rows.is_empty() && !tracked {
            return Err(ImportError::MovieNotFound { id });
        }
        Ok(rows)
    }
    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError> {
        let removed = {
            let mut movies = self.movies.lock().expect("lock");
            movies
                .iter()
                .position(|m| m.id == id)
                .map(|pos| movies.remove(pos))
        };
        if removed.is_some() {
            self.last_delete_from_disk
                .lock()
                .expect("lock")
                .replace(delete_from_disk);
            Ok(())
        } else {
            Err(ImportError::MovieNotFound { id })
        }
    }
    async fn search(&self, id: i64, _now: Timestamp) -> Result<ReleaseSearchView, ImportError> {
        self.search
            .lock()
            .expect("lock")
            .clone()
            .ok_or(ImportError::MovieNotFound { id })
    }
    async fn grab(
        &self,
        id: i64,
        _r: &SearchResult,
        _now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        if *self.copy_downloading.lock().expect("lock") {
            return Err(ImportError::AlreadyDownloading);
        }
        let refusal = self.grab_refusal.lock().expect("lock").clone();
        match refusal {
            Some(detail) => Err(ImportError::NoCapableClient { detail }),
            None if self.find(id).is_some() => Ok(self.grab_handle.lock().expect("lock").clone()),
            None => Err(ImportError::MovieNotFound { id }),
        }
    }

    async fn refresh_movie(&self, id: i64, _now: Timestamp) -> Result<Movie, ImportError> {
        // A seeded movie refreshes to itself (the handler projects it onto the
        // wire view); an unknown id is MovieNotFound → 404.
        self.movies
            .lock()
            .expect("lock")
            .iter()
            .find(|movie| movie.id == id)
            .cloned()
            .ok_or(ImportError::MovieNotFound { id })
    }

    async fn search_missing(
        &self,
        id: i64,
        _now: Timestamp,
    ) -> Result<Option<crate::search_missing::SearchMissingSummary>, ImportError> {
        self.step(format!("search {id}"));
        let gate = self.search_gate.lock().expect("lock").clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("gate").forget();
        }
        self.step(format!("done {id}"));
        if *self.search_failing.lock().expect("lock") {
            return Err(ImportError::MovieNotFound { id });
        }
        if self.find(id).is_some() {
            Ok(Some(crate::search_missing::SearchMissingSummary {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            }))
        } else {
            Ok(None)
        }
    }
}
