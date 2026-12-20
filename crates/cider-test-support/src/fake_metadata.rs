//! A configurable [`MovieMetadataProviderCore`].
//!
//! `get_movie` answers the [`MovieDetail`] seeded for a [`TmdbId`] (else
//! [`MetadataError::NotFound`]), a search the seeded titles containing it in the
//! year asked, an IMDb lookup the detail linking that [`ImdbId`]. A call can
//! fail by script, be counted and be preceded by a hook.

use std::collections::HashMap;

use async_trait::async_trait;

use cider_core::{ImdbId, MovieCandidate, MovieDetail, TmdbId};
use cider_metadata::{Freshness, MetadataError, MovieMetadataProviderCore};

use crate::fake_script::{BeforeCall, FakeFailure, Script};

const PROVIDER_NAME: &str = "fake-metadata";

/// A [`MovieMetadataProviderCore`] method, as a script or a count names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MovieCall {
    Search,
    Movie,
    MovieByImdb,
    Find,
}

/// An in-memory movie metadata provider seeded with fixed records.
#[derive(Clone, Default)]
pub struct FakeMetadataProvider {
    by_tmdb: HashMap<u32, MovieDetail>,
    failing_movies: HashMap<u32, FakeFailure>,
    script: Script<MovieCall>,
}

impl FakeMetadataProvider {
    /// An empty provider with no seeded movies.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed (or replace) the [`MovieDetail`] returned for `tmdb_id`. Returns
    /// `self` so seeds can be chained at construction.
    #[must_use]
    pub fn with_movie(mut self, tmdb_id: TmdbId, detail: MovieDetail) -> Self {
        self.by_tmdb.insert(tmdb_id.get(), detail);
        self
    }

    /// Answer every `call` with `failure`.
    #[must_use]
    pub fn failing(mut self, call: MovieCall, failure: FakeFailure) -> Self {
        self.script.fail(call, failure);
        self
    }

    /// Answer `get_movie` for `tmdb_id` with `failure`.
    #[must_use]
    pub fn failing_movie(mut self, tmdb_id: TmdbId, failure: FakeFailure) -> Self {
        self.failing_movies.insert(tmdb_id.get(), failure);
        self
    }

    /// Await `hook` before answering each call.
    #[must_use]
    pub fn before_each_call(mut self, hook: BeforeCall<MovieCall>) -> Self {
        self.script.run_before_each_call(hook);
        self
    }

    /// How many times `call` was made.
    #[must_use]
    pub fn calls(&self, call: MovieCall) -> usize {
        self.script.calls(call)
    }
}

#[async_trait]
impl MovieMetadataProviderCore for FakeMetadataProvider {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    async fn search_movie(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<MovieCandidate>, MetadataError> {
        self.script.enter(MovieCall::Search).await?;
        let needle = query.to_ascii_lowercase();
        let mut candidates: Vec<MovieCandidate> = self
            .by_tmdb
            .iter()
            .filter(|(_, detail)| detail.title.to_ascii_lowercase().contains(&needle))
            .filter(|(_, detail)| year.is_none() || detail.year == year)
            .filter_map(|(id, detail)| {
                TmdbId::try_from(*id).ok().map(|tmdb_id| MovieCandidate {
                    tmdb_id,
                    title: detail.title.clone(),
                    year: detail.year,
                    overview: detail.overview.clone(),
                    poster_url: detail.poster_url.clone(),
                })
            })
            .collect();
        candidates.sort_by_key(|candidate| candidate.tmdb_id.get());
        Ok(candidates)
    }

    async fn get_movie(
        &self,
        tmdb_id: TmdbId,
        _freshness: Freshness,
    ) -> Result<MovieDetail, MetadataError> {
        self.script.enter(MovieCall::Movie).await?;
        self.failing_movies.get(&tmdb_id.get()).map_or_else(
            || {
                self.by_tmdb
                    .get(&tmdb_id.get())
                    .cloned()
                    .ok_or(MetadataError::NotFound)
            },
            |failure| Err(failure.error()),
        )
    }

    async fn get_movie_by_imdb(
        &self,
        imdb_id: &ImdbId,
    ) -> Result<Option<MovieDetail>, MetadataError> {
        self.script.enter(MovieCall::MovieByImdb).await?;
        Ok(self
            .by_tmdb
            .values()
            .find(|detail| detail.imdb_id.as_ref().is_some_and(|id| id == imdb_id))
            .cloned())
    }

    async fn find_movie(&self, imdb_id: &ImdbId) -> Result<Option<MovieCandidate>, MetadataError> {
        self.script.enter(MovieCall::Find).await?;
        Ok(self
            .by_tmdb
            .iter()
            .find(|(_id, detail)| detail.imdb_id.as_ref().is_some_and(|id| id == imdb_id))
            .and_then(|(id, detail)| {
                TmdbId::try_from(*id).ok().map(|tmdb_id| MovieCandidate {
                    tmdb_id,
                    title: detail.title.clone(),
                    year: detail.year,
                    overview: detail.overview.clone(),
                    poster_url: detail.poster_url.clone(),
                })
            }))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::sync::{Arc, Mutex};

    use cider_core::{ImdbId, MovieDetail, TmdbId};
    use cider_metadata::{Freshness, MetadataError, MovieMetadataProviderCore};

    use super::{FakeMetadataProvider, MovieCall};
    use crate::fake_script::FakeFailure;

    fn detail(title: &str, year: u16, imdb: Option<&str>) -> MovieDetail {
        MovieDetail {
            title: title.to_owned(),
            original_title: None,
            year: Some(year),
            runtime_minutes: None,
            imdb_id: imdb.map(|raw| ImdbId::try_from(raw).expect("imdb")),
            overview: None,
            genres: Vec::new(),
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            poster_url: None,
            backdrop_url: None,
            language: None,
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        }
    }

    fn provider() -> FakeMetadataProvider {
        FakeMetadataProvider::new()
            .with_movie(
                TmdbId::try_from(550_u32).expect("id"),
                detail("Fight Club", 1999, Some("tt0137523")),
            )
            .with_movie(
                TmdbId::try_from(603_u32).expect("id"),
                detail("The Matrix", 1999, Some("tt0133093")),
            )
    }

    #[tokio::test]
    async fn get_movie_returns_the_seeded_detail() {
        let detail = provider()
            .get_movie(TmdbId::try_from(550_u32).expect("id"), Freshness::Cached)
            .await
            .expect("get");
        assert_eq!("Fight Club", detail.title);
    }

    #[tokio::test]
    async fn get_movie_unknown_id_is_not_found() {
        let err = provider()
            .get_movie(TmdbId::try_from(1_u32).expect("id"), Freshness::Cached)
            .await
            .expect_err("unknown id");
        assert!(matches!(err, MetadataError::NotFound));
    }

    #[tokio::test]
    async fn search_filters_by_title_substring_and_year() {
        let candidates = provider()
            .search_movie("matrix", Some(1999))
            .await
            .expect("search");
        assert_eq!(1, candidates.len());
        assert_eq!("The Matrix", candidates[0].title);

        let none = provider()
            .search_movie("matrix", Some(2000))
            .await
            .expect("search");
        assert!(none.is_empty(), "year mismatch yields no candidate");
    }

    #[tokio::test]
    async fn get_movie_by_imdb_resolves_the_linked_record() {
        let imdb = ImdbId::try_from("tt0133093").expect("imdb");
        let found = provider()
            .get_movie_by_imdb(&imdb)
            .await
            .expect("lookup")
            .expect("movie present");
        assert_eq!("The Matrix", found.title);
    }

    #[tokio::test]
    async fn a_scripted_failure_answers_every_call_of_its_method() {
        let provider = provider().failing(MovieCall::Search, FakeFailure::RateLimited);
        let err = provider
            .search_movie("matrix", None)
            .await
            .expect_err("scripted failure");
        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
        assert!(
            provider
                .get_movie(TmdbId::try_from(550_u32).expect("id"), Freshness::Cached)
                .await
                .is_ok(),
            "another method still answers"
        );
    }

    #[tokio::test]
    async fn a_movie_failure_answers_only_its_id() {
        let provider = provider().failing_movie(
            TmdbId::try_from(550_u32).expect("id"),
            FakeFailure::Malformed("truncated body".to_owned()),
        );
        let err = provider
            .get_movie(TmdbId::try_from(550_u32).expect("id"), Freshness::Cached)
            .await
            .expect_err("scripted failure");
        assert!(
            matches!(err, MetadataError::Malformed { .. }),
            "got {err:?}"
        );
        assert!(
            provider
                .get_movie(TmdbId::try_from(603_u32).expect("id"), Freshness::Cached)
                .await
                .is_ok(),
            "another movie still answers"
        );
    }

    #[tokio::test]
    async fn clones_share_their_call_counts() {
        let provider = provider();
        let handle = provider.clone();
        provider
            .get_movie(TmdbId::try_from(550_u32).expect("id"), Freshness::Cached)
            .await
            .expect("get");
        provider
            .get_movie(TmdbId::try_from(1_u32).expect("id"), Freshness::Cached)
            .await
            .expect_err("unknown id");
        assert_eq!(
            (2, 0),
            (
                handle.calls(MovieCall::Movie),
                handle.calls(MovieCall::Search)
            ),
            "a clone counts the original's calls"
        );
    }

    #[tokio::test]
    async fn the_hook_runs_before_each_call() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let provider = provider().before_each_call(Arc::new(move |call| {
            let recorder = Arc::clone(&recorder);
            Box::pin(async move {
                recorder.lock().expect("calls").push(call);
            })
        }));
        provider.search_movie("fight", None).await.expect("search");
        provider
            .get_movie_by_imdb(&ImdbId::try_from("tt0137523").expect("imdb"))
            .await
            .expect("lookup");
        assert_eq!(
            vec![MovieCall::Search, MovieCall::MovieByImdb],
            *seen.lock().expect("calls"),
            "the hook saw each call in order"
        );
    }

    #[tokio::test]
    async fn get_movie_by_imdb_unknown_is_none() {
        let imdb = ImdbId::try_from("tt9999999").expect("imdb");
        let result = provider().get_movie_by_imdb(&imdb).await.expect("lookup");
        assert!(result.is_none());
    }
}
