//! Art / metadata backfill loop — the runtime pass that fills in
//! artwork for library rows the add path left poster-less, and keeps the
//! release dates of the movies cider still hunts current.
//!
//! A movie's release dates are otherwise stored once, at add.

use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};

use cider_core::{MediaType, Movie};
use cider_events::LibraryPublisher;
use cider_import::ImportError;
use cider_metadata::{Freshness, MetadataError, MovieMetadataProviderCore};
use cider_storage::{MovieMetadataPatch, Storage, WebhooksSettings};

use crate::library_publisher;
use crate::movies::MovieCollaborators;
use crate::tv::TvCollaborators;

// How old a wanted movie's stored release dates may get before the tick
// re-fetches them. A day is the TMDB provider's default detail-cache TTL:
// refreshing sooner would only re-read that cache, and a longer window lets a
// delay or a newly announced date go unseen for longer — an unseen change opens
// searching early or late, or ends the prerelease cliff early. At one TMDB call per
// wanted movie per day the load is noise.
const RELEASE_DATES_REFRESH_TTL: SignedDuration = SignedDuration::from_hours(24);

// Most stale-dated movies one tick re-fetches, stalest first; the rest wait for
// the next tick. Each is one call under the provider's rate limiter, so a tick
// stays short even when an outage has left every wanted movie stale at once.
const RELEASE_DATES_REFRESH_BATCH: u32 = 50;

// How many failed movie ids the tick's single warning names; its count covers
// the rest, so an outage or a revoked key cannot flood the log.
const FAILED_LOOKUP_LOG_SAMPLE: usize = 5;

/// What one backfill tick observed, logged at tick end.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BackfillMetrics {
    /// The titles whose stored metadata is another than before.
    pub changed: BTreeSet<i64>,
    /// Candidates examined this tick: poster-less, never-refreshed rows plus
    /// wanted movies whose release dates are stale.
    pub considered: usize,
    /// Candidates the provider had metadata for → refreshed + stamped.
    pub refreshed: usize,
    /// Candidates the provider terminally did not know → stamped only.
    pub stamped_not_found: usize,
    /// Candidates whose lookup or persist failed → stored metadata kept; a
    /// poster-less row stays unstamped to retry, a stale-dates row is stamped
    /// to wait a day.
    pub errored: usize,
}

#[derive(Debug, Default)]
struct FailedLookups {
    count: usize,
    sample_movie_ids: Vec<i64>,
    first_error: Option<String>,
}

impl FailedLookups {
    fn record(mut self, movie_id: i64, err: &MetadataError) -> Self {
        self.count += 1;
        if self.sample_movie_ids.len() < FAILED_LOOKUP_LOG_SAMPLE {
            self.sample_movie_ids.push(movie_id);
        }
        self.first_error.get_or_insert_with(|| err.to_string());
        self
    }

    fn warn(&self) {
        if let Some(first_error) = &self.first_error {
            tracing::warn!(
                failed = self.count,
                sample_movie_ids = ?self.sample_movie_ids,
                first_error = %first_error,
                "movie metadata refresh: provider lookups failed this tick; stored metadata kept",
            );
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum RefreshSet {
    // Poster-less and never refreshed: a failed lookup leaves it unstamped, so the art backfill retries it next tick.
    MissingArt,
    // Wanted, with stale release dates: a failed lookup stamps it, so it waits a day behind the other stale rows.
    StaleDates,
}

/// Run the movie art-backfill loop forever. Each cycle re-reads its cadence from
/// the `webhooks_settings` row, so a change
/// applies without a restart. It tells `library` about each movie it changed.
pub async fn run_art_backfill_loop(
    collaborators: Arc<MovieCollaborators>,
    library: Arc<dyn LibraryPublisher>,
) {
    let (collaborators, library) = (&collaborators, library.as_ref());
    crate::reload::every(
        || crate::reload::webhooks(collaborators.storage()),
        |settings: &WebhooksSettings| settings.rss_sync_secs.duration(),
        (),
        move |_settings: WebhooksSettings, ()| async move {
            let metadata = collaborators.tmdb();
            let metrics =
                backfill_once(collaborators.storage(), &*metadata, Timestamp::now()).await;
            library_publisher::publish_changed(library, MediaType::Movies, &metrics.changed);
        },
    )
    .await;
}

/// One movie art-backfill tick over `provider` at `now`, returning the per-tick
/// metrics (also logged). A failed refresh keeps the movie's
/// stored metadata and never stops the tick, and a set that cannot be listed
/// is skipped for the tick while the other is still refreshed.
pub async fn backfill_once(
    storage: &Storage,
    provider: &dyn MovieMetadataProviderCore,
    now: Timestamp,
) -> BackfillMetrics {
    let mut metrics = BackfillMetrics::default();
    let mut failed = FailedLookups::default();
    let candidates = movie_candidates(storage, now).await;
    metrics.considered = candidates.len();
    for (movie, set) in candidates {
        match provider.get_movie(movie.tmdb_id, Freshness::Cached).await {
            Ok(detail) => {
                let patch = MovieMetadataPatch::from(detail);
                match storage
                    .movies()
                    .update_metadata(movie.id, &patch, now)
                    .await
                {
                    Ok(stored) => {
                        metrics.refreshed += 1;
                        if stored.is_some_and(|stored| stored != movie) {
                            metrics.changed.insert(movie.id);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(movie_id = movie.id, error = %err, "movie metadata refresh: persisting a refresh failed");
                        metrics.errored += 1;
                    }
                }
            }
            // The provider terminally does not know the id → stamp only, so the
            // row stops being retried every tick.
            Err(MetadataError::NotFound) => {
                match storage
                    .movies()
                    .mark_metadata_refreshed(movie.id, now)
                    .await
                {
                    Ok(()) => metrics.stamped_not_found += 1,
                    Err(err) => {
                        tracing::warn!(movie_id = movie.id, error = %err, "movie metadata refresh: stamping a not-found failed");
                        metrics.errored += 1;
                    }
                }
            }
            // A transport / other error keeps the stored metadata. A poster-less
            // row stays unstamped and is retried next tick; a stale-dates row is
            // stamped, so it goes behind the other stale rows for a day.
            Err(err) => {
                failed = failed.record(movie.id, &err);
                metrics.errored += 1;
                if matches!(set, RefreshSet::StaleDates) {
                    stamp_failed_attempt(storage, movie.id, now).await;
                }
            }
        }
    }
    failed.warn();
    tracing::debug!(?metrics, "movie art-backfill tick");
    metrics
}

// The two sets never overlap.
async fn movie_candidates(storage: &Storage, now: Timestamp) -> Vec<(Movie, RefreshSet)> {
    let art = storage
        .movies()
        .list_art_backfill_candidates()
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "movie metadata refresh: could not list poster-less movies; refreshing the stale-dated ones only");
            Vec::new()
        });
    let stale = storage
        .movies()
        .list_release_refresh_candidates(
            now - RELEASE_DATES_REFRESH_TTL,
            RELEASE_DATES_REFRESH_BATCH,
        )
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "movie metadata refresh: could not list stale-dated movies; refreshing the poster-less ones only");
            Vec::new()
        });
    art.into_iter()
        .map(|movie| (movie, RefreshSet::MissingArt))
        .chain(
            stale
                .into_iter()
                .map(|movie| (movie, RefreshSet::StaleDates)),
        )
        .collect()
}

// Stamp a stale-dates movie whose lookup failed, so it waits a day before its next attempt.
async fn stamp_failed_attempt(storage: &Storage, movie_id: i64, now: Timestamp) {
    if let Err(err) = storage
        .movies()
        .mark_metadata_refreshed(movie_id, now)
        .await
    {
        tracing::warn!(movie_id, error = %err, "movie metadata refresh: marking a failed attempt failed");
    }
}

/// Run the series art-backfill loop forever. Each cycle re-reads its cadence from
/// the `webhooks_settings` row, so a change
/// applies without a restart. It tells `library` about each series it changed.
pub async fn run_series_art_backfill_loop(
    collaborators: Arc<TvCollaborators>,
    library: Arc<dyn LibraryPublisher>,
) {
    let (collaborators, library) = (&collaborators, library.as_ref());
    crate::reload::every(
        || crate::reload::webhooks(collaborators.storage()),
        |settings: &WebhooksSettings| settings.rss_sync_secs.duration(),
        (),
        move |_settings: WebhooksSettings, ()| async move {
            let metrics = series_backfill_once(collaborators, Timestamp::now()).await;
            library_publisher::publish_changed(library, MediaType::Tv, &metrics.changed);
        },
    )
    .await;
}

/// One series art-backfill tick at `now`, a whole refresh of each candidate,
/// returning the per-tick metrics (also logged).
pub async fn series_backfill_once(
    collaborators: &TvCollaborators,
    now: Timestamp,
) -> BackfillMetrics {
    let storage = collaborators.storage();
    let mut metrics = BackfillMetrics::default();
    let candidates = match storage.series().list_art_backfill_candidates().await {
        Ok(candidates) => candidates,
        Err(err) => {
            tracing::warn!(error = %err, "art backfill: could not list series candidates; skipping tick");
            return metrics;
        }
    };
    metrics.considered = candidates.len();
    for series in candidates {
        match collaborators
            .refresh_series_from(series.id, now, Freshness::Cached)
            .await
        {
            Ok(refresh) => {
                metrics.refreshed += 1;
                if refresh.series != series {
                    metrics.changed.insert(series.id);
                }
            }
            Err(ImportError::Metadata(MetadataError::NotFound)) => {
                match storage
                    .series()
                    .mark_metadata_refreshed(series.id, now)
                    .await
                {
                    Ok(()) => metrics.stamped_not_found += 1,
                    Err(err) => {
                        tracing::warn!(series_id = series.id, error = %err, "art backfill: series stamp failed");
                        metrics.errored += 1;
                    }
                }
            }
            Err(err @ ImportError::Storage(_)) => {
                tracing::warn!(series_id = series.id, error = %err, "art backfill: series refresh persist failed");
                metrics.errored += 1;
            }
            Err(err) => {
                tracing::debug!(series_id = series.id, error = %err, "art backfill: series provider error; leaving candidate to retry");
                metrics.errored += 1;
            }
        }
    }
    tracing::debug!(?metrics, "series art-backfill tick");
    metrics
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod series_test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::sync::Arc;

    use cider_core::{
        EpisodeDetail, MediaType, QualityTier, Series, SeriesDetail, SeriesStatus, TvdbId,
    };
    use cider_events::{BusConfig, EventBus};
    use cider_search::AdapterCache;
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{NewSeries, Storage};
    use cider_test_support::FakeFailure;
    use cider_test_support::fake_series_metadata::{FakeSeriesMetadataProvider, SeriesCall};

    use super::series_backfill_once;
    use crate::tv::TvCollaborators;

    const SERIES_TVDB: u32 = 81_189;

    async fn fixtures(storage: &Storage) -> (i64, i64) {
        let Placement {
            root_folder_id,
            quality_profile_id,
        } = Placement::seed(
            storage,
            "/tv",
            test_util::quality_profile(
                "HD",
                MediaType::Tv,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        (root_folder_id, quality_profile_id)
    }

    async fn seed_series(
        storage: &Storage,
        tvdb: u32,
        poster_url: Option<url::Url>,
        root_folder_id: i64,
        quality_profile_id: i64,
    ) -> Series {
        let placement = Placement {
            root_folder_id,
            quality_profile_id,
        };
        storage
            .series()
            .create(&NewSeries {
                year: Some(2008),
                status: SeriesStatus::Ended,
                network: Some("AMC".to_owned()),
                poster_url,
                added_at: at(2),
                ..test_util::new_series(tvdb, &format!("Series {tvdb}"), placement)
            })
            .await
            .expect("series")
    }

    #[derive(Clone, Copy)]
    enum StubOutcome {
        Poster,
        NotFound,
        Transport,
    }

    fn collaborators(storage: &Storage, outcome: StubOutcome) -> TvCollaborators {
        let id = TvdbId::try_from(SERIES_TVDB).expect("tvdb");
        let fake = FakeSeriesMetadataProvider::new();
        let provider = match outcome {
            StubOutcome::Poster => fake
                .with_episodes(
                    id,
                    vec![EpisodeDetail {
                        season_number: 6,
                        episode_number: 1,
                        absolute_number: None,
                        title: None,
                        aired_at: None,
                        overview: None,
                    }],
                )
                .with_series(
                    id,
                    SeriesDetail {
                        title: "Breaking Bad (Remastered)".to_owned(),
                        original_title: None,
                        year: Some(2008),
                        status: SeriesStatus::Continuing,
                        overview: Some("Refreshed synopsis.".to_owned()),
                        imdb_id: None,
                        tmdb_id: None,
                        tvdb_id: Some(id),
                        genres: Vec::new(),
                        network: Some("Netflix".to_owned()),
                        poster_url: url::Url::parse("https://image.example/new-poster.jpg").ok(),
                        backdrop_url: None,
                        original_language: None,
                        trailer_key: None,
                        cast: Vec::new(),
                        certification: None,
                    },
                ),
            StubOutcome::NotFound => fake,
            StubOutcome::Transport => fake.failing(SeriesCall::Series, FakeFailure::RateLimited),
        };
        let (bus, _handles) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        TvCollaborators::from_parts(
            storage.clone(),
            Arc::new(provider),
            Arc::new(bus),
            AdapterCache::default(),
        )
    }

    async fn is_candidate(storage: &Storage, series_id: i64) -> bool {
        storage
            .series()
            .list_art_backfill_candidates()
            .await
            .expect("candidates")
            .iter()
            .any(|series| series.id == series_id)
    }

    #[tokio::test]
    async fn series_candidates_are_only_the_poster_less_rows() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let poster_less = seed_series(&storage, 1, None, root, profile).await;
        let with_poster = seed_series(
            &storage,
            2,
            url::Url::parse("https://image.example/have.jpg").ok(),
            root,
            profile,
        )
        .await;

        let ids: Vec<i64> = storage
            .series()
            .list_art_backfill_candidates()
            .await
            .expect("candidates")
            .iter()
            .map(|series| series.id)
            .collect();
        assert_eq!(
            vec![poster_less.id],
            ids,
            "only the poster-less row is a candidate"
        );
        assert!(
            !ids.contains(&with_poster.id),
            "a series that already has art is never a candidate",
        );
    }

    #[tokio::test]
    async fn series_backfill_refreshes_and_stamps_on_provider_success() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let series = seed_series(&storage, SERIES_TVDB, None, root, profile).await;

        let metrics =
            series_backfill_once(&collaborators(&storage, StubOutcome::Poster), at(9_000)).await;

        assert_eq!(1, metrics.refreshed, "the candidate was refreshed");
        assert!(
            !is_candidate(&storage, series.id).await,
            "a refreshed + stamped series leaves the candidate set",
        );
    }

    #[tokio::test]
    async fn a_series_the_backfill_brings_back_from_ended_follows_its_new_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let series = seed_series(&storage, SERIES_TVDB, None, root, profile).await;
        storage
            .series()
            .set_new_seasons_monitored(series.id, true, at(3))
            .await
            .expect("the switch goes on");

        series_backfill_once(&collaborators(&storage, StubOutcome::Poster), at(9_000)).await;

        let seasons: Vec<(u16, bool)> = storage
            .seasons()
            .by_series(series.id)
            .await
            .expect("seasons")
            .iter()
            .map(|season| (season.number, season.monitored))
            .collect();
        assert_eq!(vec![(6, true)], seasons);
    }

    #[tokio::test]
    async fn series_backfill_stamps_terminally_on_provider_not_found() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let series = seed_series(&storage, SERIES_TVDB, None, root, profile).await;

        let metrics =
            series_backfill_once(&collaborators(&storage, StubOutcome::NotFound), at(9_000)).await;

        assert_eq!(
            1, metrics.stamped_not_found,
            "a not-found is stamped, not errored"
        );
        assert_eq!(0, metrics.errored);
        assert!(
            !is_candidate(&storage, series.id).await,
            "a terminally-not-found series is stamped and leaves the candidate set",
        );
    }

    #[tokio::test]
    async fn series_backfill_does_not_stamp_on_transport_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let series = seed_series(&storage, SERIES_TVDB, None, root, profile).await;

        let metrics =
            series_backfill_once(&collaborators(&storage, StubOutcome::Transport), at(9_000)).await;

        assert_eq!(1, metrics.errored, "a transport error is counted");
        assert_eq!(0, metrics.refreshed);
        assert_eq!(0, metrics.stamped_not_found);
        assert!(
            is_candidate(&storage, series.id).await,
            "a transport-errored series is left a candidate to retry",
        );
    }
}
