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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::HashSet;
    use std::time::Duration;

    use cider_common::error::CiderError;
    use cider_common::rfc3339;
    use cider_core::{
        GrabStatus, GrabTargetKind, MediaType, MovieHistoryKind, NextSearch, QualityTier,
        SearchTier, TmdbId, TrackerKind,
    };
    use cider_search::{QueueItemView, QueueStateView};
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        ActivitySubject, GrabTarget, IndexerSearchOutcome, NewGrab, NewMovie, NewMovieFile,
        NewMovieHistory, SearchDial, SearchEnd, SearchOutcomeKind, SourceNames, Storage,
        TargetSearchOutcome, TrackedMovie,
    };
    use jiff::Timestamp;

    use super::{MovieSchedule, movie_status};
    use crate::acquisition_routes::fixtures::{HOUR, blocklist, dead_post, grab, indexer};
    use crate::acquisition_routes::view::{
        AcquisitionGate, AcquisitionStatusView, AcquisitionVerdict, AwaitedReleaseView,
        BlocklistedReleaseView, FailedGrabView, LastSearchOutcomeView, ReleaseGateView,
        SearchResultView, SearchTierView, SkippedIndexerView,
    };
    use crate::client_queues::ClientQueue;
    use crate::ws::EventHub;

    async fn movie(storage: &Storage, in_cinemas_at: Option<Timestamp>) -> i64 {
        let Placement {
            root_folder_id,
            quality_profile_id,
        } = Placement::on_seeded_profile(storage, MediaType::Movies, "/data/movies").await;
        storage
            .movies()
            .create(&NewMovie {
                tmdb_id: TmdbId::try_from(603_u32).expect("tmdb"),
                imdb_id: None,
                title: "The Matrix".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(1999),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id,
                quality_profile_id,
                in_cinemas_at,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at(1),
            })
            .await
            .expect("movie")
            .id
    }

    async fn status_of_movie(storage: &Storage, id: i64, now: i64) -> AcquisitionStatusView {
        movie_status(storage, &EventHub::new(), id, at(now))
            .await
            .expect("movie status")
    }

    #[tokio::test]
    async fn an_unknown_movie_is_not_found() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = movie_status(&storage, &EventHub::new(), 999, at(HOUR)).await;
        assert!(matches!(result, Err(CiderError::NotFound)), "{result:?}");
    }

    #[tokio::test]
    async fn a_throttled_indexer_is_listed_as_skipped_with_its_wait_while_it_holds() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        let slowed = indexer(&storage, "slowed", TrackerKind::Torznab, true, "healthy").await;
        storage
            .sit_outs()
            .note_search(
                10 * HOUR,
                &[SearchDial {
                    outcome: IndexerSearchOutcome {
                        indexer_id: slowed,
                        kind: SearchOutcomeKind::RateLimited,
                        cache: None,
                        duration: Duration::from_secs(1),
                    },
                    reason: "indexer rate limited".to_owned(),
                    retry_after: Some(Duration::from_hours(4)),
                }],
            )
            .await
            .expect("throttle");

        let skipped = |status: AcquisitionStatusView| {
            status
                .skipped_sources
                .into_iter()
                .map(|indexer| (indexer.name, indexer.cause, indexer.until))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            (
                vec![(
                    "slowed".to_owned(),
                    cider_search::SourceCauseView::RateLimited,
                    14 * HOUR
                )],
                Vec::new()
            ),
            (
                skipped(status_of_movie(&storage, id, 13 * HOUR).await),
                skipped(status_of_movie(&storage, id, 14 * HOUR).await),
            ),
            "the search skips it until its wait is over, and the read says so",
        );
    }

    #[tokio::test]
    async fn a_movie_in_backoff_lists_its_own_failures_blocklist_and_the_skipped_sources() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        let target = GrabTarget {
            kind: GrabTargetKind::Movie,
            id,
        };
        let bystander = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: id + 1,
        };
        storage
            .movies()
            .mark_searched(id, at(10 * HOUR))
            .await
            .expect("stamp the search");
        storage
            .grab_history()
            .mark_status(
                grab(&storage, "rid-landed", target, 3 * HOUR, None).await,
                GrabStatus::Imported,
                1_000,
            )
            .await
            .expect("imported grab");
        let stalled = grab(
            &storage,
            "rid-stalled",
            target,
            4 * HOUR,
            Some("stalled: no progress"),
        )
        .await;
        grab(
            &storage,
            "rid-elsewhere",
            bystander,
            5 * HOUR,
            Some("vanished"),
        )
        .await;
        let blocked = blocklist(&storage, "rid-stalled", target, 6 * HOUR).await;
        blocklist(&storage, "rid-elsewhere", bystander, 7 * HOUR).await;
        storage
            .movie_history()
            .insert(&NewMovieHistory {
                movie_id: id,
                event: MovieHistoryKind::Failed,
                detail: None,
                created_at: at(12 * HOUR),
            })
            .await
            .expect("failure history");
        let down = indexer(&storage, "down", TrackerKind::Torznab, true, "unhealthy").await;
        indexer(&storage, "off", TrackerKind::Torznab, false, "unhealthy").await;
        indexer(&storage, "fine", TrackerKind::Torznab, true, "healthy").await;
        indexer(&storage, "slskd", TrackerKind::Soulseek, true, "unhealthy").await;

        // One failure at hour 12 backs the movie off until hour 16, later than
        // its re-search at hour 14 (searched at 10, every four hours).
        assert_eq!(
            AcquisitionStatusView {
                verdict: AcquisitionVerdict::Waiting,
                gates: vec![AcquisitionGate::FailureBackoff {
                    consecutive_failures: 1,
                    last_failed_at: rfc3339::print(at(12 * HOUR)),
                    until: rfc3339::print(at(16 * HOUR)),
                }],
                last_search_at: Some(rfc3339::print(at(10 * HOUR))),
                next_search_at: Some(rfc3339::print(at(16 * HOUR))),
                search_tier: Some(SearchTierView::Regular),
                recent_failures: vec![FailedGrabView {
                    id: stalled,
                    release_title: "rid-stalled.1080p".to_owned(),
                    indexer: Some("tracker".to_owned()),
                    grabbed_at: 4 * HOUR,
                    failure_reason: Some("stalled: no progress".to_owned()),
                }],
                failures_total: 1,
                blocklisted: vec![BlocklistedReleaseView {
                    id: blocked,
                    release_id: "rid-stalled".to_owned(),
                    release_title: Some("rid-stalled.1080p".to_owned()),
                    reason: "stalled".to_owned(),
                    indexer: Some("tracker".to_owned()),
                    blocklisted_at: 6 * HOUR,
                }],
                blocklisted_total: 1,
                judged: Vec::new(),
                judged_total: 0,
                skipped_sources: vec![SkippedIndexerView {
                    id: down,
                    name: "down".to_owned(),
                    cause: cider_search::SourceCauseView::Unreachable,
                    until: 9 * HOUR + 900,
                    detail: "down timed out".to_owned(),
                }],
                season: None,
                last_outcome: None,
            },
            status_of_movie(&storage, id, 13 * HOUR).await,
        );
    }

    #[tokio::test]
    async fn a_movie_says_how_its_last_search_ended() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        storage
            .activity_events()
            .record_search_outcome(
                ActivitySubject::Movie(id),
                &SearchEnd::new(
                    TargetSearchOutcome::AllIdentityRejected {
                        candidates: 4,
                        sample_titles: vec!["The Matrix Revisited 2001".to_owned()],
                    },
                    SourceNames::new(["The Pirate Bay"]),
                ),
                at(11 * HOUR),
            )
            .await
            .expect("record the outcome");

        assert_eq!(
            Some(LastSearchOutcomeView {
                since: rfc3339::print(at(11 * HOUR)),
                season_pack: false,
                result: SearchResultView::AllIdentityRejected {
                    candidates: 4,
                    sample_titles: vec!["The Matrix Revisited 2001".to_owned()],
                    missed_sources: vec!["The Pirate Bay".to_owned()],
                },
            }),
            status_of_movie(&storage, id, 13 * HOUR).await.last_outcome,
        );
    }

    #[tokio::test]
    async fn the_acquisition_view_reports_no_capable_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        storage
            .activity_events()
            .record_search_outcome(
                ActivitySubject::Movie(id),
                &TargetSearchOutcome::NoCapableClient { candidates: 3 }.into(),
                at(11 * HOUR),
            )
            .await
            .expect("record the outcome");

        let view = status_of_movie(&storage, id, 13 * HOUR).await;

        assert_eq!(
            (
                AcquisitionVerdict::Searching,
                Some(LastSearchOutcomeView {
                    since: rfc3339::print(at(11 * HOUR)),
                    season_pack: false,
                    result: SearchResultView::NoCapableClient { candidates: 3 },
                }),
            ),
            (view.verdict, view.last_outcome),
            "a search no client could take holds nothing back: the item keeps searching",
        );
    }

    #[tokio::test]
    async fn a_movie_missing_for_over_thirty_days_is_searched_daily() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        let searched = 40 * 24 * HOUR;
        storage
            .movies()
            .mark_searched(id, at(searched))
            .await
            .expect("stamp the search");

        let view = status_of_movie(&storage, id, searched + HOUR).await;

        assert_eq!(
            Some(rfc3339::print(at(searched + 24 * HOUR))),
            view.next_search_at,
            "a movie wanted since its add 40 days ago is searched again a day later",
        );
    }

    #[tokio::test]
    async fn a_movie_whose_usenet_post_died_is_tried_now_on_its_page_and_in_the_list() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        storage
            .movies()
            .mark_searched(id, at(10 * HOUR))
            .await
            .expect("stamp the search");
        dead_post(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id,
            },
            11 * HOUR,
        )
        .await;

        let now = at(12 * HOUR);
        let tracked = storage
            .movies()
            .by_id(id)
            .await
            .expect("movie lookup")
            .expect("the movie");
        let listed = listed(&storage, &tracked, &HashSet::new(), 12 * HOUR).await;
        let view = status_of_movie(&storage, id, 12 * HOUR).await;
        assert_eq!(
            (
                AcquisitionVerdict::Searching,
                Some(rfc3339::print(at(10 * HOUR))),
                Some(rfc3339::print(now)),
                Some(now),
            ),
            (
                view.verdict,
                view.last_search_at,
                view.next_search_at,
                listed.and_then(|schedule| schedule.next_search.map(|next| next.at)),
            ),
        );
    }

    #[tokio::test]
    async fn an_undated_movie_names_the_gate_not_its_last_search() {
        // The loop stamps a blocked movie's search without asking any indexer
        // (behaviour kept); the view shows the gate instead of that stamp.
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, None).await;
        storage
            .movies()
            .mark_searched(id, at(10 * HOUR))
            .await
            .expect("stamp the search");

        let view = status_of_movie(&storage, id, 13 * HOUR).await;
        assert_eq!(AcquisitionVerdict::Waiting, view.verdict);
        assert_eq!(
            vec![AcquisitionGate::WaitingForRelease(ReleaseGateView {
                release: None,
                opens_at: None,
            })],
            view.gates,
        );
        assert_eq!((None, None), (view.last_search_at, view.next_search_at));
    }

    #[tokio::test]
    async fn a_movie_whose_open_grab_is_not_in_the_queue_reads_open_grab() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        grab(
            &storage,
            "rid-open",
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id,
            },
            2 * HOUR,
            None,
        )
        .await;

        let view = status_of_movie(&storage, id, 13 * HOUR).await;
        assert_eq!(
            (AcquisitionVerdict::Waiting, vec![AcquisitionGate::OpenGrab]),
            (view.verdict, view.gates),
        );
    }

    // A movie out since second 1 under production's movie profile (upgrades on, up to its 4K cutoff), holding a file of `held`.
    async fn held_movie(storage: &Storage, held: QualityTier) -> TrackedMovie {
        held_movie_in_cinemas(storage, held, Some(at(1))).await
    }

    async fn held_movie_in_cinemas(
        storage: &Storage,
        held: QualityTier,
        in_cinemas_at: Option<Timestamp>,
    ) -> TrackedMovie {
        held_movie_as(storage, held, in_cinemas_at, "mkv", None).await
    }

    async fn held_movie_as(
        storage: &Storage,
        held: QualityTier,
        in_cinemas_at: Option<Timestamp>,
        extension: &str,
        runtime_minutes: Option<u16>,
    ) -> TrackedMovie {
        let placement = Placement::seed(
            storage,
            "/data/movies",
            test_util::quality_profile(
                "4K",
                MediaType::Movies,
                &[
                    QualityTier::WebDl2160p,
                    QualityTier::BluRay1080p,
                    QualityTier::WebDl1080p,
                ],
                QualityTier::WebDl2160p,
            ),
        )
        .await;
        let id = storage
            .movies()
            .create(&NewMovie {
                in_cinemas_at,
                runtime_minutes,
                ..test_util::new_movie(603, "The Matrix", placement)
            })
            .await
            .expect("movie")
            .id;
        storage
            .movie_files()
            .insert(&NewMovieFile {
                movie_id: id,
                path: format!("/data/movies/The Matrix (1999)/The Matrix (1999).{extension}"),
                size_bytes: 13,
                quality: held,
                added_at: at(2),
                grab_id: None,
            })
            .await
            .expect("the held file");
        storage
            .movies()
            .mark_searched(id, at(10 * HOUR))
            .await
            .expect("stamp the search");
        storage
            .movies()
            .by_id(id)
            .await
            .expect("movie lookup")
            .expect("the movie")
    }

    async fn listed(
        storage: &Storage,
        tracked: &TrackedMovie,
        downloading: &HashSet<(GrabTargetKind, i64)>,
        now: i64,
    ) -> Option<MovieSchedule> {
        super::schedules(storage, [tracked], downloading, at(now))
            .await
            .expect("the list's schedules")
            .remove(&tracked.movie.id)
    }

    #[tokio::test]
    async fn a_held_movie_below_its_cutoff_reads_upgrading_with_a_daily_next_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracked = held_movie(&storage, QualityTier::BluRay1080p).await;
        let next = at(34 * HOUR);

        assert_eq!(
            (
                AcquisitionStatusView {
                    verdict: AcquisitionVerdict::Upgrading,
                    gates: Vec::new(),
                    last_search_at: Some(rfc3339::print(at(10 * HOUR))),
                    next_search_at: Some(rfc3339::print(next)),
                    search_tier: Some(SearchTierView::Daily),
                    recent_failures: Vec::new(),
                    failures_total: 0,
                    blocklisted: Vec::new(),
                    blocklisted_total: 0,
                    judged: Vec::new(),
                    judged_total: 0,
                    skipped_sources: Vec::new(),
                    season: None,
                    last_outcome: None,
                },
                Some(MovieSchedule {
                    next_search: Some(NextSearch {
                        at: next,
                        tier: SearchTier::Daily,
                    }),
                    seeks_better_copy: true,
                }),
            ),
            (
                status_of_movie(&storage, tracked.movie.id, 13 * HOUR).await,
                listed(&storage, &tracked, &HashSet::new(), 13 * HOUR).await,
            ),
            "a Blu-ray 1080p file under a 4K cutoff is searched for a better copy a day after \
             its last search, on its page and in the list alike",
        );
    }

    // A movie with a stored runtime is held to that, whatever file it holds.
    #[tokio::test]
    async fn a_held_movie_whose_container_states_no_length_seeks_a_better_copy_only_by_its_runtime()
    {
        for (extension, runtime, seeks) in [
            ("avi", None, false),
            ("WMV", None, false),
            ("ts", None, false),
            ("m2ts", None, false),
            ("mov", None, false),
            ("avi", Some(136), true),
            ("mkv", None, true),
            ("mp4", None, true),
            ("M4V", None, true),
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let below_cutoff = QualityTier::BluRay1080p;
            let tracked =
                held_movie_as(&storage, below_cutoff, Some(at(1)), extension, runtime).await;

            let view = status_of_movie(&storage, tracked.movie.id, 13 * HOUR).await;
            let schedule = listed(&storage, &tracked, &HashSet::new(), 13 * HOUR)
                .await
                .expect("a monitored movie is listed");

            let verdict = if seeks {
                AcquisitionVerdict::Upgrading
            } else {
                AcquisitionVerdict::Complete
            };
            assert_eq!(
                (verdict, seeks, seeks, seeks),
                (
                    view.verdict,
                    view.next_search_at.is_some(),
                    schedule.next_search.is_some(),
                    schedule.seeks_better_copy,
                ),
                "{extension}, {runtime:?}",
            );
        }
    }

    #[tokio::test]
    async fn a_held_movie_at_its_cutoff_is_complete_and_seeks_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracked = held_movie(&storage, QualityTier::WebDl2160p).await;

        let view = status_of_movie(&storage, tracked.movie.id, 13 * HOUR).await;
        assert_eq!(
            (
                AcquisitionVerdict::Complete,
                None,
                Some(MovieSchedule::default())
            ),
            (
                view.verdict,
                view.next_search_at,
                listed(&storage, &tracked, &HashSet::new(), 13 * HOUR).await,
            ),
        );
    }

    // The loop's search of a movie whose release gate is shut asks no indexer, a held one's better-copy search included.
    async fn waits_for_its_release(in_cinemas_at: Option<Timestamp>, gate: ReleaseGateView) {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracked =
            held_movie_in_cinemas(&storage, QualityTier::BluRay1080p, in_cinemas_at).await;

        let view = status_of_movie(&storage, tracked.movie.id, 13 * HOUR).await;
        assert_eq!(
            (
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::WaitingForRelease(gate)],
                None,
                None,
                Some(MovieSchedule::default()),
            ),
            (
                view.verdict,
                view.gates,
                view.last_search_at,
                view.next_search_at,
                listed(&storage, &tracked, &HashSet::new(), 13 * HOUR).await,
            ),
            "a held movie its release gate holds waits on that gate, seeks no better copy and \
             has no next search",
        );
    }

    #[tokio::test]
    async fn an_undated_held_movie_waits_for_a_release_date_and_seeks_no_better_copy() {
        waits_for_its_release(
            None,
            ReleaseGateView {
                release: None,
                opens_at: None,
            },
        )
        .await;
    }

    #[tokio::test]
    async fn a_held_movie_not_out_yet_waits_for_its_release_and_seeks_no_better_copy() {
        waits_for_its_release(
            Some(at(30 * HOUR)),
            ReleaseGateView {
                release: Some(AwaitedReleaseView::Cinema),
                opens_at: Some(rfc3339::print(at(30 * HOUR))),
            },
        )
        .await;
    }

    #[tokio::test]
    async fn a_held_movie_whose_better_copy_downloads_waits_on_its_download() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tracked = held_movie(&storage, QualityTier::BluRay1080p).await;
        let id = tracked.movie.id;
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("better-copy".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id,
                }),
                ..test_util::new_grab("rid-2160p", "The.Matrix.1999.2160p.WEB-DL", 11 * HOUR)
            })
            .await
            .expect("the better copy's grab");
        let hub = EventHub::new();
        hub.publish_client_queue(
            1,
            ClientQueue::answering(vec![downloading_item("better-copy")]),
        );

        let view = movie_status(&storage, &hub, id, at(13 * HOUR))
            .await
            .expect("movie status");
        assert_eq!(
            (
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::Downloading],
                None,
                Some(MovieSchedule {
                    next_search: None,
                    seeks_better_copy: true,
                }),
            ),
            (
                view.verdict,
                view.gates,
                view.next_search_at,
                listed(
                    &storage,
                    &tracked,
                    &HashSet::from([(GrabTargetKind::Movie, id)]),
                    13 * HOUR
                )
                .await,
            ),
            "the movie waits on its better copy's download and is not searched meanwhile",
        );
    }

    fn downloading_item(handle: &str) -> QueueItemView {
        QueueItemView {
            id: handle.to_owned(),
            client_id: 1,
            name: handle.to_owned(),
            client: "qbittorrent".to_owned(),
            category: "movies".to_owned(),
            progress: 0.45,
            state: QueueStateView::Downloading,
            size_bytes: 1000,
            downloaded_bytes: 450,
            speed_bytes_per_sec: 0,
            eta_secs: None,
            save_path: "/dl".to_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }
    }

    #[tokio::test]
    async fn an_unmonitored_movie_is_not_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie(&storage, Some(at(1))).await;
        storage
            .movies()
            .set_monitored(id, false)
            .await
            .expect("unmonitor");

        let view = status_of_movie(&storage, id, 13 * HOUR).await;
        assert_eq!(
            (AcquisitionVerdict::NotMonitored, Vec::new()),
            (view.verdict, view.gates),
        );
    }
}
