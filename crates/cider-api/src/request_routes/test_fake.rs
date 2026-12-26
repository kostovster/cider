// Faking at the port drives the request / admin / browse handlers without standing up the real TMDB / library adapters.

#![cfg(test)]

use std::sync::Mutex;

use async_trait::async_trait;

use std::collections::BTreeSet;

use cider_core::{RequestTarget, SeasonPartial, TargetSummary, TmdbId, TvdbId};
use cider_events::{LibraryPublisher, NoopLibraryPublisher};
use cider_requests::{
    LibraryError, MetadataLookupError, RequestLibrary, RequestMetadata, SeriesListing, TitleHold,
};
use cider_storage::ApprovedTitle;
use tokio::sync::oneshot;

use super::ops::RequestOps;

const FAKE_LIBRARY_ROW: ApprovedTitle = ApprovedTitle {
    id: 1,
    added: false,
};

pub struct FakeRequestOps {
    inner: std::sync::Arc<FakeRequestInner>,
    publisher: NoopLibraryPublisher,
}

#[derive(Default)]
pub struct FakeRequestInner {
    absent_movies: Mutex<BTreeSet<u32>>,
    movie_adds: Mutex<Vec<TmdbId>>,
    series_adds: Mutex<Vec<(TvdbId, Option<SeasonPartial>)>>,
    held_add: Mutex<Option<HeldAdd>>,
    searched: Mutex<Option<oneshot::Sender<()>>>,
}

struct HeldAdd {
    begun: oneshot::Sender<()>,
    go: oneshot::Receiver<()>,
}

pub struct AddGate {
    pub begun: oneshot::Receiver<()>,
    pub go: oneshot::Sender<()>,
    pub searched: oneshot::Receiver<()>,
}

impl FakeRequestOps {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: std::sync::Arc::new(FakeRequestInner::default()),
            publisher: NoopLibraryPublisher,
        }
    }

    pub fn mark_movie_absent(&self, tmdb_id: u32) {
        self.inner
            .absent_movies
            .lock()
            .expect("absent_movies lock")
            .insert(tmdb_id);
    }

    // Makes the next movie add wait until the gate lets it go.
    #[must_use]
    pub fn hold_the_add(&self) -> AddGate {
        let (begun_tx, begun) = oneshot::channel();
        let (go, go_rx) = oneshot::channel();
        let (searched_tx, searched) = oneshot::channel();
        *self.inner.held_add.lock().expect("held_add lock") = Some(HeldAdd {
            begun: begun_tx,
            go: go_rx,
        });
        *self.inner.searched.lock().expect("searched lock") = Some(searched_tx);
        AddGate {
            begun,
            go,
            searched,
        }
    }

    #[must_use]
    pub fn movie_adds(&self) -> Vec<TmdbId> {
        self.inner
            .movie_adds
            .lock()
            .expect("movie_adds lock")
            .clone()
    }

    #[must_use]
    pub fn series_adds(&self) -> Vec<(TvdbId, Option<SeasonPartial>)> {
        self.inner
            .series_adds
            .lock()
            .expect("series_adds lock")
            .clone()
    }
}

impl Default for FakeRequestOps {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl RequestMetadata for FakeRequestInner {
    async fn movie_summary(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TargetSummary>, MetadataLookupError> {
        if self
            .absent_movies
            .lock()
            .expect("absent_movies lock")
            .contains(&tmdb_id.get())
        {
            return Ok(None);
        }
        Ok(Some(TargetSummary {
            title: "Fake Movie".to_owned(),
            year: Some(2001),
            poster_url: Some("https://image.example/fake.jpg".to_owned()),
        }))
    }
    async fn series_listing(
        &self,
        _tvdb_id: TvdbId,
    ) -> Result<Option<SeriesListing>, MetadataLookupError> {
        Ok(Some(SeriesListing {
            summary: TargetSummary {
                title: "Fake Series".to_owned(),
                year: Some(2008),
                poster_url: None,
            },
            seasons: BTreeSet::from([1, 2]),
        }))
    }
}

#[async_trait]
impl RequestLibrary for FakeRequestInner {
    async fn add_movie(&self, tmdb_id: TmdbId) -> Result<ApprovedTitle, LibraryError> {
        self.movie_adds
            .lock()
            .expect("movie_adds lock")
            .push(tmdb_id);
        let held = self.held_add.lock().expect("held_add lock").take();
        if let Some(HeldAdd { begun, go }) = held {
            begun.send(()).expect("the test awaits the add");
            go.await.expect("the test lets the add go");
        }
        Ok(FAKE_LIBRARY_ROW)
    }
    async fn add_series(
        &self,
        tvdb_id: TvdbId,
        partial: Option<&SeasonPartial>,
    ) -> Result<ApprovedTitle, LibraryError> {
        self.series_adds
            .lock()
            .expect("series_adds lock")
            .push((tvdb_id, partial.cloned()));
        Ok(FAKE_LIBRARY_ROW)
    }
    async fn hold(&self, _target: RequestTarget) -> Result<Box<dyn TitleHold + '_>, LibraryError> {
        Ok(Box::new(QuietTitle))
    }
    fn start_search(&self, _target: RequestTarget, _id: i64) {
        let searched = self.searched.lock().expect("searched lock").take();
        if let Some(searched) = searched {
            searched.send(()).expect("the test awaits the search");
        }
    }
}

struct QuietTitle;

impl TitleHold for QuietTitle {}

impl RequestOps for FakeRequestOps {
    fn metadata(&self) -> &dyn RequestMetadata {
        self.inner.as_ref()
    }
    fn library(&self) -> &dyn RequestLibrary {
        self.inner.as_ref()
    }
    fn library_publisher(&self) -> &dyn LibraryPublisher {
        &self.publisher
    }
}

use cider_core::{
    EpisodeDetail, MovieCandidate, MovieDetail, SeriesCandidate, SeriesDetail, SeriesFull,
    SeriesStatus,
};

use super::browse::{BrowseError, BrowseProvider, ResolvedSeries};

// The flags the handler computes from `Storage` are the real thing — only the metadata catalogue is faked.
#[derive(Default)]
pub struct FakeBrowseProvider {
    absent_movies: Mutex<BTreeSet<u32>>,
    absent_series: Mutex<BTreeSet<u32>>,
}

impl FakeBrowseProvider {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_movie_absent(&self, tmdb_id: u32) {
        self.absent_movies
            .lock()
            .expect("absent_movies lock")
            .insert(tmdb_id);
    }

    pub fn mark_series_absent(&self, tvdb_id: u32) {
        self.absent_series
            .lock()
            .expect("absent_series lock")
            .insert(tvdb_id);
    }
}

fn fake_movie_candidate() -> MovieCandidate {
    MovieCandidate {
        tmdb_id: TmdbId::try_from(550_u32).expect("tmdb id"),
        title: "Fight Club".to_owned(),
        year: Some(1999),
        overview: Some("An insomniac office worker...".to_owned()),
        poster_url: None,
    }
}

fn fake_series() -> ResolvedSeries {
    ResolvedSeries {
        candidate: fake_series_candidate(),
        tvdb_id: TvdbId::try_from(81189_u32).expect("tvdb id"),
    }
}

fn fake_series_candidate() -> SeriesCandidate {
    SeriesCandidate {
        title: "Breaking Bad".to_owned(),
        original_title: None,
        year: Some(2008),
        overview: Some("A chemistry teacher...".to_owned()),
        tmdb_id: Some(TmdbId::try_from(1396_u32).expect("tmdb id")),
        imdb_id: None,
        poster_url: None,
    }
}

#[async_trait]
impl BrowseProvider for FakeBrowseProvider {
    async fn search_movies(&self, _query: &str) -> Result<Vec<MovieCandidate>, BrowseError> {
        Ok(vec![fake_movie_candidate()])
    }

    async fn trending_movies(&self) -> Result<Vec<MovieCandidate>, BrowseError> {
        Ok(vec![fake_movie_candidate()])
    }

    async fn get_movie(&self, tmdb_id: TmdbId) -> Result<MovieDetail, BrowseError> {
        if self
            .absent_movies
            .lock()
            .expect("absent_movies lock")
            .contains(&tmdb_id.get())
        {
            return Err(BrowseError::NotFound);
        }
        Ok(MovieDetail {
            title: "Fight Club".to_owned(),
            original_title: Some("Fight Club".to_owned()),
            year: Some(1999),
            runtime_minutes: Some(139),
            imdb_id: None,
            overview: Some("An insomniac office worker...".to_owned()),
            genres: vec!["Drama".to_owned()],
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            poster_url: None,
            backdrop_url: None,
            language: Some("en".to_owned()),
            trailer_key: Some("dQw4w9WgXcQ".to_owned()),
            cast: vec!["Brad Pitt".to_owned(), "Edward Norton".to_owned()],
            certification: Some("R".to_owned()),
        })
    }

    async fn search_series(&self, _query: &str) -> Result<Vec<ResolvedSeries>, BrowseError> {
        Ok(vec![fake_series()])
    }

    async fn trending_series(&self) -> Result<Vec<ResolvedSeries>, BrowseError> {
        Ok(vec![fake_series()])
    }

    async fn get_series(&self, tvdb_id: TvdbId) -> Result<SeriesFull, BrowseError> {
        if self
            .absent_series
            .lock()
            .expect("absent_series lock")
            .contains(&tvdb_id.get())
        {
            return Err(BrowseError::NotFound);
        }
        let detail = SeriesDetail {
            title: "Breaking Bad".to_owned(),
            original_title: None,
            year: Some(2008),
            status: SeriesStatus::Ended,
            overview: Some("A chemistry teacher...".to_owned()),
            imdb_id: None,
            tmdb_id: Some(TmdbId::try_from(1396_u32).expect("tmdb id")),
            tvdb_id: Some(tvdb_id),
            genres: vec!["Drama".to_owned(), "Crime".to_owned()],
            network: Some("AMC".to_owned()),
            poster_url: None,
            backdrop_url: None,
            original_language: None,
            trailer_key: Some("bbTrailerKey".to_owned()),
            cast: vec!["Bryan Cranston".to_owned(), "Aaron Paul".to_owned()],
            certification: Some("TV-MA".to_owned()),
        };
        let episode = |season_number: u16, episode_number: u16| EpisodeDetail {
            season_number,
            episode_number,
            absolute_number: None,
            title: None,
            aired_at: None,
            overview: None,
        };
        // Two seasons (1, 2) plus a specials episode (season 0) — the detail view
        // derives the distinct ascending season-number list from this.
        Ok(SeriesFull {
            detail,
            episodes: vec![episode(1, 1), episode(1, 2), episode(2, 1), episode(0, 1)],
        })
    }
}
