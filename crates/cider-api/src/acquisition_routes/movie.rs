//! `GET /api/movies/{id}/acquisition` — why a movie is or is not downloading.
//!
//! The loop's own decisions, read rather than re-derived.

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Path, State};
use cider_common::error::CiderError;
use cider_core::{
    BetterCopy, GrabTargetKind, Movie, NextSearch, SearchCadence, SearchedItem, Sought,
};
use cider_import::settle;
use cider_storage::{ActivitySubject, ConsecutiveFailures, RetryScope, Storage, TrackedMovie};
use jiff::Timestamp;

use crate::acquisition_routes::shared::{self, ItemRows};
use crate::acquisition_routes::view::{
    AcquisitionFacts, AcquisitionGate, AcquisitionStatusView, ReleaseGateView,
};
use crate::config_routes::time;
use crate::ws::EventHub;

/// `GET /api/movies/{id}/acquisition` — why a movie is or is not downloading.
#[utoipa::path(
    get,
    path = "/api/movies/{id}/acquisition",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "The movie's acquisition status", body = AcquisitionStatusView),
        (status = 404, description = "No such movie")
    ),
    security(("api_key" = []))
)]
pub async fn movie_acquisition(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
) -> Result<Json<AcquisitionStatusView>, CiderError> {
    movie_status(&storage, &hub, id, time::now_whole_second())
        .await
        .map(Json)
}

/// Movie `id`'s acquisition status as of `now`.
///
/// # Errors
/// [`CiderError::NotFound`] when no movie has `id`; a storage error otherwise.
pub(crate) async fn movie_status(
    storage: &Storage,
    hub: &EventHub,
    id: i64,
    now: Timestamp,
) -> Result<AcquisitionStatusView, CiderError> {
    let Some(tracked) = storage.movies().by_id(id).await? else {
        return Err(CiderError::NotFound);
    };
    let open = storage
        .grab_history()
        .has_open_grab(GrabTargetKind::Movie, id)
        .await?;
    let facts = movie_facts(
        &tracked.movie,
        MovieRecords {
            has_file: tracked.last_imported_at.is_some(),
            open,
            in_flight: open
                && shared::target_in_flight(storage, hub, GrabTargetKind::Movie, id).await?,
            failures: storage.movie_history().consecutive_failures(id).await?,
            searched: searched_item(storage, &tracked, now).await?,
            better_copy: better_copy(storage, &tracked).await?,
        },
        shared::cadence(storage).await?,
        now,
    );
    let grabs = storage
        .grab_history()
        .for_target(GrabTargetKind::Movie, id)
        .await?;
    let blocklisted = storage
        .blocklist()
        .for_target(GrabTargetKind::Movie, id)
        .await?;
    let records = shared::records(
        storage,
        GrabTargetKind::Movie,
        ItemRows {
            grabs,
            blocklisted,
            judged: Vec::new(),
            outcome_subjects: vec![ActivitySubject::Movie(id)],
        },
        now,
    )
    .await?;
    Ok(AcquisitionStatusView::assemble(&facts, records, None, now))
}

/// What the acquisition read says of a movie's automatic search, for its view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MovieSchedule {
    /// When it next searches the movie, and on which tier.
    pub next_search: Option<NextSearch>,
    /// Whether it seeks a copy better than the file the movie holds.
    pub seeks_better_copy: bool,
}

struct MovieRecords {
    has_file: bool,
    open: bool,
    in_flight: bool,
    failures: ConsecutiveFailures,
    searched: SearchedItem,
    better_copy: Option<BetterCopy>,
}

// The better copy the loop's search weighs, read whatever grab is open.
async fn better_copy(
    storage: &Storage,
    tracked: &TrackedMovie,
) -> Result<Option<BetterCopy>, CiderError> {
    let movie = &tracked.movie;
    if tracked.last_imported_at.is_none() {
        return Ok(None);
    }
    let profile = storage
        .quality_profiles()
        .by_id(movie.quality_profile_id)
        .await?
        .ok_or_else(|| {
            CiderError::Internal(format!(
                "movie {} names quality profile {}, which does not exist",
                movie.id, movie.quality_profile_id
            ))
        })?
        .profile;
    let files = storage.movie_files().by_movie(movie.id).await?;
    Ok(settle::movie_better_copy(&profile, &files, movie))
}

// A movie holding a file is sought only for a better copy, which is owed no
// search at once.
async fn searched_item(
    storage: &Storage,
    tracked: &TrackedMovie,
    now: Timestamp,
) -> Result<SearchedItem, CiderError> {
    let movie = &tracked.movie;
    if tracked.last_imported_at.is_some() {
        return Ok(SearchedItem {
            last_search_at: movie.last_search_at,
            sought: Sought::BetterCopy,
            owes_retry: false,
        });
    }
    let owed = storage
        .grab_history()
        .retries_owed(RetryScope::Movie(movie.id), now)
        .await?;
    Ok(SearchedItem {
        last_search_at: movie.last_search_at,
        sought: Sought::Missing {
            since: movie.missing_since(now),
        },
        owes_retry: !owed.is_empty(),
    })
}

fn movie_facts(
    movie: &Movie,
    records: MovieRecords,
    cadence: SearchCadence,
    now: Timestamp,
) -> AcquisitionFacts {
    let upcoming: Vec<_> = ReleaseGateView::of(movie, now)
        .map(AcquisitionGate::WaitingForRelease)
        .into_iter()
        .collect();
    AcquisitionFacts {
        monitored: movie.monitored,
        state: cider_core::movie_state(records.has_file, records.open, upcoming.is_empty()),
        upcoming,
        open_grab: records.open,
        in_flight: records.in_flight,
        better_copy: records.better_copy,
        optional_missing: 0,
        failures: records.failures,
        searched: records.searched,
        scope_last_search_at: movie.last_search_at,
        cadence,
    }
}

/// What the acquisition read says of the automatic search of each monitored
/// movie of `movies`, keyed by id; `downloading` holds the in-flight grab
/// targets.
///
/// # Errors
/// A storage error from the grab, file, profile, history or settings reads.
pub(crate) async fn schedules<'movie, I>(
    storage: &Storage,
    movies: I,
    downloading: &HashSet<(GrabTargetKind, i64)>,
    now: Timestamp,
) -> Result<HashMap<i64, MovieSchedule>, CiderError>
where
    I: IntoIterator<Item = &'movie TrackedMovie>,
{
    let monitored: Vec<&TrackedMovie> = movies
        .into_iter()
        .filter(|tracked| tracked.movie.monitored)
        .collect();
    let open: HashSet<i64> = storage
        .grab_history()
        .open_grab_targets()
        .await?
        .into_iter()
        .filter(|target| target.kind == GrabTargetKind::Movie)
        .map(|target| target.target_id)
        .collect();
    let cadence = shared::cadence(storage).await?;
    let mut schedules = HashMap::new();
    for tracked in monitored {
        let id = tracked.movie.id;
        let open = open.contains(&id);
        let facts = movie_facts(
            &tracked.movie,
            MovieRecords {
                has_file: tracked.last_imported_at.is_some(),
                open,
                in_flight: open && downloading.contains(&(GrabTargetKind::Movie, id)),
                failures: storage.movie_history().consecutive_failures(id).await?,
                searched: searched_item(storage, tracked, now).await?,
                better_copy: better_copy(storage, tracked).await?,
            },
            cadence,
            now,
        );
        schedules.insert(
            id,
            MovieSchedule {
                next_search: facts.next_search(now),
                seeks_better_copy: facts.seeks_better_copy(),
            },
        );
    }
    Ok(schedules)
}

#[cfg(test)]
mod tests;
