//! A configurable [`SeriesMetadataProviderCore`].
//!
//! Every search answers the seeded candidates and records its query; a series
//! and its episodes answer by TVDB id (else [`MetadataError::NotFound`]); a TMDB
//! id resolves to its seeded TVDB id or `None`. A call can fail by script, be
//! counted and be preceded by a hook.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use cider_core::{EpisodeDetail, SeriesCandidate, SeriesDetail, SeriesExternalId, TmdbId, TvdbId};
use cider_metadata::{Freshness, MetadataError, SeriesMetadataProviderCore};

use crate::fake_script::{BeforeCall, FakeFailure, Script};

/// A [`SeriesMetadataProviderCore`] method, as a script or a count names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeriesCall {
    Search,
    Series,
    Episodes,
    ResolveTvdb,
    Find,
}

/// An in-memory series metadata provider seeded with fixed records.
#[derive(Clone, Default)]
pub struct FakeSeriesMetadataProvider {
    candidates: Vec<SeriesCandidate>,
    found: Vec<(SeriesExternalId, SeriesCandidate)>,
    series: HashMap<u32, SeriesDetail>,
    episodes: HashMap<u32, Vec<EpisodeDetail>>,
    tvdb_ids: HashMap<u32, TvdbId>,
    resolve_failures: HashMap<u32, FakeFailure>,
    queries: Arc<Mutex<Vec<String>>>,
    script: Script<SeriesCall>,
}

// allow-reason: test-support fake; a poisoned query-log lock means a thread panicked holding it, which must fail the test, not read as no searches.
#[allow(clippy::expect_used)]
impl FakeSeriesMetadataProvider {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer every search with `candidates`.
    #[must_use]
    pub fn with_candidates(mut self, candidates: Vec<SeriesCandidate>) -> Self {
        self.candidates = candidates;
        self
    }

    /// Answer `find_series` for `id` with `candidate`.
    #[must_use]
    pub fn with_found(mut self, id: SeriesExternalId, candidate: SeriesCandidate) -> Self {
        self.found.push((id, candidate));
        self
    }

    /// Seed (or replace) the detail `get_series` answers for `tvdb_id`.
    #[must_use]
    pub fn with_series(mut self, tvdb_id: TvdbId, detail: SeriesDetail) -> Self {
        self.series.insert(tvdb_id.get(), detail);
        self
    }

    /// Seed (or replace) the episodes of the series seeded for `tvdb_id`.
    #[must_use]
    pub fn with_episodes(mut self, tvdb_id: TvdbId, episodes: Vec<EpisodeDetail>) -> Self {
        self.episodes.insert(tvdb_id.get(), episodes);
        self
    }

    /// Seed (or replace) the TVDB id `resolve_tvdb_from_tmdb` answers for
    /// `from`.
    #[must_use]
    pub fn with_tvdb_id(mut self, from: TmdbId, to: TvdbId) -> Self {
        self.tvdb_ids.insert(from.get(), to);
        self
    }

    /// Answer `resolve_tvdb_from_tmdb` for `from` with `failure`.
    #[must_use]
    pub fn failing_resolve(mut self, from: TmdbId, failure: FakeFailure) -> Self {
        self.resolve_failures.insert(from.get(), failure);
        self
    }

    /// Answer every `call` with `failure`.
    #[must_use]
    pub fn failing(mut self, call: SeriesCall, failure: FakeFailure) -> Self {
        self.script.fail(call, failure);
        self
    }

    /// Await `hook` before answering each call.
    #[must_use]
    pub fn before_each_call(mut self, hook: BeforeCall<SeriesCall>) -> Self {
        self.script.run_before_each_call(hook);
        self
    }

    /// How many times `call` was made.
    #[must_use]
    pub fn calls(&self, call: SeriesCall) -> usize {
        self.script.calls(call)
    }

    /// Every search query, in the order searched.
    #[must_use]
    pub fn queries(&self) -> Vec<String> {
        self.queries
            .lock()
            .expect("the query log is not poisoned")
            .clone()
    }
}

// allow-reason: test-support fake; a poisoned query-log lock means a thread panicked holding it, which must fail the test, not drop the query.
#[allow(clippy::expect_used)]
#[async_trait]
impl SeriesMetadataProviderCore for FakeSeriesMetadataProvider {
    async fn search_series(
        &self,
        query: &str,
        _year: Option<u16>,
    ) -> Result<Vec<SeriesCandidate>, MetadataError> {
        self.queries
            .lock()
            .expect("the query log is not poisoned")
            .push(query.to_owned());
        self.script.enter(SeriesCall::Search).await?;
        Ok(self.candidates.clone())
    }

    async fn get_series(
        &self,
        id: TvdbId,
        _freshness: Freshness,
    ) -> Result<SeriesDetail, MetadataError> {
        self.script.enter(SeriesCall::Series).await?;
        self.series
            .get(&id.get())
            .cloned()
            .ok_or(MetadataError::NotFound)
    }

    async fn get_series_episodes(
        &self,
        id: TvdbId,
        _freshness: Freshness,
    ) -> Result<Vec<EpisodeDetail>, MetadataError> {
        self.script.enter(SeriesCall::Episodes).await?;
        if self.series.contains_key(&id.get()) {
            Ok(self.episodes.get(&id.get()).cloned().unwrap_or_default())
        } else {
            Err(MetadataError::NotFound)
        }
    }

    async fn resolve_tvdb_from_tmdb(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TvdbId>, MetadataError> {
        self.script.enter(SeriesCall::ResolveTvdb).await?;
        self.resolve_failures.get(&tmdb_id.get()).map_or_else(
            || Ok(self.tvdb_ids.get(&tmdb_id.get()).copied()),
            |failure| Err(failure.error()),
        )
    }

    async fn find_series(
        &self,
        id: &SeriesExternalId,
    ) -> Result<Option<SeriesCandidate>, MetadataError> {
        self.script.enter(SeriesCall::Find).await?;
        Ok(self
            .found
            .iter()
            .find(|(seeded, _candidate)| seeded == id)
            .map(|(_seeded, candidate)| candidate.clone()))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{EpisodeDetail, SeriesCandidate, SeriesDetail, SeriesStatus, TmdbId, TvdbId};
    use cider_metadata::{Freshness, MetadataError, SeriesMetadataProviderCore};

    use super::{FakeSeriesMetadataProvider, SeriesCall};
    use crate::fake_script::FakeFailure;

    fn tvdb(id: u32) -> TvdbId {
        TvdbId::try_from(id).expect("tvdb")
    }

    fn tmdb(id: u32) -> TmdbId {
        TmdbId::try_from(id).expect("tmdb")
    }

    fn detail(title: &str) -> SeriesDetail {
        SeriesDetail {
            title: title.to_owned(),
            original_title: None,
            year: Some(2008),
            status: SeriesStatus::Ended,
            overview: None,
            imdb_id: None,
            tmdb_id: None,
            tvdb_id: None,
            genres: Vec::new(),
            network: None,
            poster_url: None,
            backdrop_url: None,
            original_language: None,
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        }
    }

    fn pilot() -> EpisodeDetail {
        EpisodeDetail {
            season_number: 1,
            episode_number: 1,
            absolute_number: Some(1),
            title: Some("Pilot".to_owned()),
            aired_at: None,
            overview: None,
        }
    }

    fn candidate(title: &str) -> SeriesCandidate {
        SeriesCandidate {
            title: title.to_owned(),
            original_title: None,
            year: None,
            overview: None,
            tmdb_id: Some(tmdb(1396)),
            imdb_id: None,
            poster_url: None,
        }
    }

    fn provider() -> FakeSeriesMetadataProvider {
        FakeSeriesMetadataProvider::new()
            .with_candidates(vec![candidate("Breaking Bad")])
            .with_series(tvdb(81_189), detail("Breaking Bad"))
            .with_episodes(tvdb(81_189), vec![pilot()])
            .with_series(tvdb(79_349), detail("Dexter"))
            .with_tvdb_id(tmdb(1396), tvdb(81_189))
    }

    #[tokio::test]
    async fn every_search_answers_the_seeded_candidates_and_is_recorded() {
        let provider = provider();
        let found = provider
            .search_series("anything", None)
            .await
            .expect("search");
        assert_eq!(
            vec![candidate("Breaking Bad")],
            found,
            "every search answers the seeded candidates"
        );
        assert_eq!(
            vec!["anything".to_owned()],
            provider.queries(),
            "the search query was recorded"
        );
    }

    #[tokio::test]
    async fn a_seeded_series_and_its_episodes_are_answered_by_id() {
        let provider = provider();
        assert_eq!(
            (detail("Breaking Bad"), vec![pilot()]),
            (
                provider
                    .get_series(tvdb(81_189), Freshness::Cached)
                    .await
                    .expect("series"),
                provider
                    .get_series_episodes(tvdb(81_189), Freshness::Cached)
                    .await
                    .expect("episodes"),
            ),
            "the seeded series and its episodes answer"
        );
    }

    #[tokio::test]
    async fn a_series_seeded_without_episodes_has_none() {
        let episodes = provider()
            .get_series_episodes(tvdb(79_349), Freshness::Cached)
            .await
            .expect("episodes");
        assert!(
            episodes.is_empty(),
            "a series seeded without episodes lists none"
        );
    }

    #[tokio::test]
    async fn an_unseeded_series_is_not_found() {
        let provider = provider();
        assert!(
            matches!(
                provider.get_series(tvdb(1), Freshness::Cached).await,
                Err(MetadataError::NotFound)
            ),
            "an unseeded series is not found"
        );
        assert!(
            matches!(
                provider
                    .get_series_episodes(tvdb(1), Freshness::Cached)
                    .await,
                Err(MetadataError::NotFound)
            ),
            "an unseeded series has no episodes to list"
        );
    }

    #[tokio::test]
    async fn a_tmdb_id_resolves_to_its_seeded_tvdb_id_or_none() {
        let provider = provider();
        assert_eq!(
            (Some(tvdb(81_189)), None),
            (
                provider
                    .resolve_tvdb_from_tmdb(tmdb(1396))
                    .await
                    .expect("resolve"),
                provider
                    .resolve_tvdb_from_tmdb(tmdb(2))
                    .await
                    .expect("resolve"),
            ),
            "a seeded TMDB id resolves and another does not"
        );
    }

    #[tokio::test]
    async fn a_resolve_failure_answers_only_its_tmdb_id() {
        let provider = provider().failing_resolve(tmdb(2), FakeFailure::NotFound);
        assert!(
            matches!(
                provider.resolve_tvdb_from_tmdb(tmdb(2)).await,
                Err(MetadataError::NotFound)
            ),
            "the scripted TMDB id fails"
        );
        assert_eq!(
            Some(tvdb(81_189)),
            provider
                .resolve_tvdb_from_tmdb(tmdb(1396))
                .await
                .expect("resolve"),
            "another TMDB id still resolves"
        );
    }

    #[tokio::test]
    async fn a_scripted_failure_answers_every_call_of_its_method_and_is_counted() {
        let provider = provider().failing(SeriesCall::ResolveTvdb, FakeFailure::RateLimited);
        let err = provider
            .resolve_tvdb_from_tmdb(tmdb(1396))
            .await
            .expect_err("scripted failure");
        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
        assert_eq!(
            1,
            provider.calls(SeriesCall::ResolveTvdb),
            "the failed resolve was counted"
        );
    }
}
