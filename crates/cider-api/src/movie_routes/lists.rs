//! Movies as the movies list shows them, put together from what storage holds.

use std::collections::HashSet;

use cider_common::error::CiderError;
use cider_core::GrabTargetKind;
use cider_storage::{ActivitySubjectKind, Storage, TrackedMovie};
use jiff::Timestamp;

use crate::acquisition_routes::movie as acquisition;
use crate::library_state::{InFlight, LibraryStateView};
use crate::movie_routes::view::{MovieView, Searches};

/// The unified library state of one tracked movie, computed as-if
/// monitored: file → available; else an in-flight grab →
/// downloading; else the release gate decides missing (out) vs upcoming (not
/// out yet, unknown dates included).
pub fn movie_library_state(
    tracked: &TrackedMovie,
    in_flight: &InFlight,
    now: Timestamp,
) -> LibraryStateView {
    let movie = &tracked.movie;
    let has_file = tracked.last_imported_at.is_some();
    let is_downloading = in_flight.has(GrabTargetKind::Movie, movie.id);
    let gate_satisfied = movie.release_dates().is_open(now);
    cider_core::movie_state(has_file, is_downloading, gate_satisfied).into()
}

/// Each of `movies` as the movies list serves it, in their order.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn movie_views(
    storage: &Storage,
    movies: Vec<TrackedMovie>,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Vec<MovieView>, CiderError> {
    let ids: Vec<i64> = movies.iter().map(|tracked| tracked.movie.id).collect();
    let finished = best_quality_reached(storage, &movies).await?;
    let mut schedules = acquisition::schedules(storage, &movies, in_flight, now).await?;
    let mut outcomes = storage
        .activity_events()
        .search_outcomes(ActivitySubjectKind::Movie, &ids)
        .await?;
    Ok(movies
        .into_iter()
        .map(|tracked| {
            let state = movie_library_state(&tracked, in_flight, now);
            let id = tracked.movie.id;
            let searches = Searches {
                best_quality_reached: finished.contains(&id),
                schedule: schedules.remove(&id).unwrap_or_default(),
                last_outcome: outcomes.remove(&id),
            };
            MovieView::from_tracked(tracked, state, searches, now)
        })
        .collect())
}

pub(super) async fn best_quality_reached<'movie, I>(
    storage: &Storage,
    movies: I,
) -> Result<HashSet<i64>, CiderError>
where
    I: IntoIterator<Item = &'movie TrackedMovie>,
{
    let unmonitored: Vec<i64> = movies
        .into_iter()
        .filter(|tracked| !tracked.movie.monitored)
        .map(|tracked| tracked.movie.id)
        .collect();
    storage
        .cutoff()
        .best_quality_reached(ActivitySubjectKind::Movie, &unmonitored)
        .await
        .map_err(CiderError::from)
}
