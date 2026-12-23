#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeSet;

use super::{ApprovedTitle, DecideOutcome, NewRequest, RequestDecision};
use crate::repo::GrabTarget;
use crate::storage::Storage;
use crate::test_util::{TestStorage, seed_title, storage};
use cider_core::{
    GrabTargetKind, Request, RequestStatus, RequestTarget, Role, SeasonPartial, TmdbId, TvdbId,
};
use tempfile::TempDir;

async fn storage_with_user() -> (Storage, TempDir, i64) {
    let TestStorage { storage, dir } = storage().await;
    let user = storage
        .users()
        .create("ivan", "!seed", Role::User, 1)
        .await
        .expect("create user");
    (storage, dir, user.id)
}

fn tmdb() -> TmdbId {
    TmdbId::try_from(550_u32).expect("valid tmdb id")
}

fn tvdb() -> TvdbId {
    TvdbId::try_from(81189_u32).expect("valid tvdb id")
}

fn movie_request(requester_id: i64) -> NewRequest {
    NewRequest {
        requester_id,
        target: RequestTarget::Movie { tmdb_id: tmdb() },
        target_title: "Fight Club".to_owned(),
        target_year: Some(1999),
        target_poster_url: Some("https://image.example/fc.jpg".to_owned()),
        partial: None,
        created_at: 100,
    }
}

fn series_request(requester_id: i64, cross_reference: Option<TmdbId>) -> NewRequest {
    NewRequest {
        requester_id,
        target: RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: cross_reference,
        },
        target_title: "Breaking Bad".to_owned(),
        target_year: Some(2008),
        target_poster_url: None,
        partial: None,
        created_at: 100,
    }
}

#[tokio::test]
async fn movie_request_round_trips() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(RequestTarget::Movie { tmdb_id: tmdb() }, loaded.target);
    assert_eq!(RequestStatus::Pending, loaded.status);
    assert_eq!(user_id, loaded.requester_id);
}

#[tokio::test]
async fn the_id_of_a_cancelled_request_is_given_to_no_other_and_names_nothing() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let cancelled = repo.create(&movie_request(user_id)).await.expect("create");
    repo.take_back(cancelled.id, user_id).await.expect("cancel");
    let next = repo
        .create(&series_request(user_id, None))
        .await
        .expect("create");
    let decline = RequestDecision {
        from: RequestStatus::Pending,
        status: RequestStatus::Declined,
        decided_at: 200,
        decided_by: None,
        decline_reason: None,
    };
    let title = ApprovedTitle { id: 1, added: true };

    let answers = [
        repo.approve(cancelled.id, title, 200, None).await,
        repo.decide(cancelled.id, &decline).await,
    ]
    .map(|answer| answer.expect("the decision reads"));

    assert_eq!(
        (
            [DecideOutcome::NotFound, DecideOutcome::NotFound],
            Some(next.clone())
        ),
        (answers, repo.by_id(next.id).await.expect("by_id")),
    );
    assert!(
        cancelled.id < next.id,
        "the next request has an id of its own"
    );
}

#[tokio::test]
async fn create_snapshots_the_target_metadata() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!("Fight Club", loaded.target_title);
    assert_eq!(Some(1999), loaded.target_year);
    assert_eq!(
        Some("https://image.example/fc.jpg".to_owned()),
        loaded.target_poster_url
    );
}

#[tokio::test]
async fn create_persists_a_null_year_and_poster() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let new = NewRequest {
        requester_id: user_id,
        target: RequestTarget::Movie { tmdb_id: tmdb() },
        target_title: "No Metadata".to_owned(),
        target_year: None,
        target_poster_url: None,
        partial: None,
        created_at: 100,
    };
    let created = repo.create(&new).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!("No Metadata", loaded.target_title);
    assert_eq!(None, loaded.target_year);
    assert_eq!(None, loaded.target_poster_url);
}

#[tokio::test]
async fn series_request_with_partial_round_trips() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let new = NewRequest {
        requester_id: user_id,
        target: RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: Some(tmdb()),
        },
        target_title: "Breaking Bad".to_owned(),
        target_year: Some(2008),
        target_poster_url: None,
        partial: Some(SeasonPartial {
            season_numbers: BTreeSet::from([1, 2, 5]),
        }),
        created_at: 100,
    };
    let created = repo.create(&new).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(
        RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: Some(tmdb()),
        },
        loaded.target
    );
    assert_eq!(
        Some(SeasonPartial {
            season_numbers: BTreeSet::from([1, 2, 5]),
        }),
        loaded.partial
    );
}

#[tokio::test]
async fn series_request_without_tmdb_cross_reference_round_trips() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let new = NewRequest {
        requester_id: user_id,
        target: RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: None,
        },
        target_title: "Breaking Bad".to_owned(),
        target_year: Some(2008),
        target_poster_url: None,
        partial: None,
        created_at: 100,
    };
    let created = repo.create(&new).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(
        RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: None,
        },
        loaded.target
    );
    assert_eq!(None, loaded.partial);
}

#[tokio::test]
async fn pending_lists_only_pending_oldest_first() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let mut first = movie_request(user_id);
    first.created_at = 100;
    let first = repo.create(&first).await.expect("first");
    let mut second = movie_request(user_id);
    second.target = RequestTarget::Series {
        tvdb_id: tvdb(),
        tmdb_id: None,
    };
    second.created_at = 200;
    let second = repo.create(&second).await.expect("second");

    // Decide the first away from pending.
    repo.decide(
        first.id,
        &RequestDecision {
            from: RequestStatus::Pending,
            status: RequestStatus::Approved,
            decided_at: 300,
            decided_by: Some(user_id),
            decline_reason: None,
        },
    )
    .await
    .expect("decide");

    let pending = repo.pending().await.expect("pending");
    assert_eq!(1, pending.len());
    assert_eq!(second.id, pending[0].id);
}

#[tokio::test]
async fn approved_lists_only_approved_oldest_first() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let mut older = movie_request(user_id);
    older.created_at = 100;
    let older = repo.create(&older).await.expect("older");
    let mut newer = movie_request(user_id);
    newer.target = RequestTarget::Series {
        tvdb_id: tvdb(),
        tmdb_id: None,
    };
    newer.created_at = 200;
    let newer = repo.create(&newer).await.expect("newer");

    for (id, at) in [(older.id, 300), (newer.id, 400)] {
        repo.decide(
            id,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Approved,
                decided_at: at,
                decided_by: Some(user_id),
                decline_reason: None,
            },
        )
        .await
        .expect("decide approved");
    }
    // A third request left pending must not appear.
    repo.create(&movie_request(user_id)).await.expect("pending");

    let approved = repo.approved().await.expect("approved");
    assert_eq!(
        vec![older.id, newer.id],
        approved.iter().map(|r| r.id).collect::<Vec<_>>()
    );
    assert!(approved.iter().all(|r| r.status == RequestStatus::Approved));
}

#[tokio::test]
async fn list_returns_every_request_newest_first() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    for created_at in [100, 200, 300] {
        let mut req = movie_request(user_id);
        req.created_at = created_at;
        repo.create(&req).await.expect("create");
    }
    let all = repo.list(None).await.expect("list all");
    assert_eq!(3, all.len());
    assert_eq!(300, all[0].created_at, "newest first");
    assert_eq!(100, all[2].created_at);
}

#[tokio::test]
async fn list_filters_by_status() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let pending = repo.create(&movie_request(user_id)).await.expect("pending");
    let to_decline = {
        let mut req = movie_request(user_id);
        req.target = RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: None,
        };
        repo.create(&req).await.expect("second")
    };
    repo.decide(
        to_decline.id,
        &RequestDecision {
            from: RequestStatus::Pending,
            status: RequestStatus::Declined,
            decided_at: 400,
            decided_by: None,
            decline_reason: Some("nope".to_owned()),
        },
    )
    .await
    .expect("decline");

    let only_pending = repo
        .list(Some(RequestStatus::Pending))
        .await
        .expect("list pending");
    assert_eq!(1, only_pending.len());
    assert_eq!(pending.id, only_pending[0].id);

    let only_declined = repo
        .list(Some(RequestStatus::Declined))
        .await
        .expect("list declined");
    assert_eq!(1, only_declined.len());
    assert_eq!(to_decline.id, only_declined[0].id);

    let approved = repo
        .list(Some(RequestStatus::Approved))
        .await
        .expect("list approved");
    assert!(approved.is_empty(), "no approved requests exist");
}

#[tokio::test]
async fn history_lists_newest_first_capped_at_limit() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    for created_at in [100, 200, 300] {
        let mut req = movie_request(user_id);
        req.created_at = created_at;
        repo.create(&req).await.expect("create");
    }
    let history = repo.history(user_id, 2).await.expect("history");
    assert_eq!(2, history.len());
    assert_eq!(300, history[0].created_at, "newest first");
    assert_eq!(200, history[1].created_at);
}

#[tokio::test]
async fn history_scopes_to_the_request_user() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let other = storage
        .users()
        .create("other", "!seed", Role::User, 1)
        .await
        .expect("other user");
    let repo = storage.requests();
    repo.create(&movie_request(user_id)).await.expect("mine");
    repo.create(&movie_request(other.id)).await.expect("theirs");

    let mine = repo.history(user_id, 10).await.expect("history");
    assert_eq!(1, mine.len());
    assert_eq!(user_id, mine[0].requester_id);
}

#[tokio::test]
async fn decide_records_the_decision() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    let outcome = repo
        .decide(
            created.id,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Declined,
                decided_at: 500,
                decided_by: Some(user_id),
                decline_reason: Some("not in scope".to_owned()),
            },
        )
        .await
        .expect("decide");
    let DecideOutcome::Decided(decided) = outcome else {
        panic!("expected Decided, got {outcome:?}");
    };
    assert_eq!(RequestStatus::Declined, decided.status);
    assert_eq!(Some(500), decided.decided_at);
    assert_eq!(Some(user_id), decided.decided_by);
    assert_eq!(Some("not in scope".to_owned()), decided.decline_reason);
}

#[tokio::test]
async fn decide_missing_row_is_not_found() {
    let (storage, _dir, _user_id) = storage_with_user().await;
    let repo = storage.requests();
    let outcome = repo
        .decide(
            9_999,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Approved,
                decided_at: 1,
                decided_by: None,
                decline_reason: None,
            },
        )
        .await
        .expect("decide");
    assert_eq!(DecideOutcome::NotFound, outcome);
}

#[tokio::test]
async fn decide_from_wrong_state_is_an_illegal_transition_and_does_not_flip() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    // Decline it so it is no longer Pending.
    repo.decide(
        created.id,
        &RequestDecision {
            from: RequestStatus::Pending,
            status: RequestStatus::Declined,
            decided_at: 200,
            decided_by: Some(user_id),
            decline_reason: Some("nope".to_owned()),
        },
    )
    .await
    .expect("decline");

    // An approve guarded on `from: Pending` must not flip the Declined row.
    let outcome = repo
        .decide(
            created.id,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Approved,
                decided_at: 300,
                decided_by: Some(user_id),
                decline_reason: None,
            },
        )
        .await
        .expect("decide");
    assert_eq!(
        DecideOutcome::IllegalTransition(RequestStatus::Declined),
        outcome,
        "the guard reports the actual current status",
    );
    let stored = repo
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        RequestStatus::Declined,
        stored.status,
        "the row stays Declined — the guard blocked the flip",
    );
}

#[tokio::test]
async fn reopen_returns_an_approved_request_to_pending_and_clears_its_decision() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo
        .create(&series_request(user_id, None))
        .await
        .expect("create");
    let series = GrabTarget {
        kind: GrabTargetKind::Series,
        id: 7,
    };
    seed_title(&storage, series).await;
    let title = ApprovedTitle {
        id: series.id,
        added: false,
    };
    assert_eq!(
        DecideOutcome::Decided(Request {
            status: RequestStatus::Approved,
            decided_at: Some(200),
            decided_by: Some(user_id),
            turned_on_new_seasons: true,
            ..created.clone()
        }),
        repo.approve(created.id, title, 200, Some(user_id))
            .await
            .expect("approve"),
        "the approved row says that approving it turned the new seasons on",
    );

    let outcome = repo.reopen(created.id).await.expect("reopen");

    assert_eq!(
        DecideOutcome::Decided(created.clone()),
        outcome,
        "the reopened row is Pending with no decision, as it was when created",
    );
    assert_eq!(
        Some(created.clone()),
        repo.by_id(created.id).await.expect("by_id"),
        "the stored row is the reopened one",
    );
}

#[tokio::test]
async fn reopen_leaves_a_request_that_is_not_approved_untouched() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    let outcome = repo
        .decide(
            created.id,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Declined,
                decided_at: 200,
                decided_by: Some(user_id),
                decline_reason: Some("nope".to_owned()),
            },
        )
        .await
        .expect("decline");
    let DecideOutcome::Decided(declined) = outcome else {
        panic!("expected Decided, got {outcome:?}");
    };

    assert_eq!(
        DecideOutcome::IllegalTransition(RequestStatus::Declined),
        repo.reopen(created.id).await.expect("reopen"),
        "only an Approved row is reopened",
    );
    assert_eq!(
        Some(declined),
        repo.by_id(created.id).await.expect("by_id"),
        "the declined row keeps its status and decision",
    );
    assert_eq!(
        DecideOutcome::NotFound,
        repo.reopen(9_999).await.expect("reopen missing"),
    );
}

#[tokio::test]
async fn request_cascades_when_request_user_deleted() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let created = storage
        .requests()
        .create(&movie_request(user_id))
        .await
        .expect("create");
    storage.users().delete(user_id).await.expect("delete user");
    assert_eq!(
        None,
        storage.requests().by_id(created.id).await.expect("by_id"),
        "request must cascade-delete with its request user",
    );
}

#[tokio::test]
async fn create_with_unknown_user_violates_fk() {
    let (storage, _dir, _user_id) = storage_with_user().await;
    let result = storage.requests().create(&movie_request(9_999)).await;
    assert!(result.is_err(), "an FK violation must surface as an error");
}

#[tokio::test]
async fn active_requests_is_empty_with_no_request() {
    let (storage, _dir, _user_id) = storage_with_user().await;
    let repo = storage.requests();
    assert!(
        repo.active_requests(RequestTarget::Movie { tmdb_id: tmdb() })
            .await
            .expect("active_requests")
            .is_empty(),
        "no request exists for this target",
    );
}

#[tokio::test]
async fn active_requests_includes_an_approved_request() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    repo.decide(
        created.id,
        &RequestDecision {
            from: RequestStatus::Pending,
            status: RequestStatus::Approved,
            decided_at: 200,
            decided_by: Some(user_id),
            decline_reason: None,
        },
    )
    .await
    .expect("approve");
    assert_eq!(
        1,
        repo.active_requests(RequestTarget::Movie { tmdb_id: tmdb() })
            .await
            .expect("active_requests")
            .len(),
        "an approved request is active",
    );
}

#[tokio::test]
async fn active_requests_excludes_a_declined_request() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    repo.decide(
        created.id,
        &RequestDecision {
            from: RequestStatus::Pending,
            status: RequestStatus::Declined,
            decided_at: 200,
            decided_by: Some(user_id),
            decline_reason: Some("nope".to_owned()),
        },
    )
    .await
    .expect("decline");
    assert!(
        repo.active_requests(RequestTarget::Movie { tmdb_id: tmdb() })
            .await
            .expect("active_requests")
            .is_empty(),
        "a declined request is not active",
    );
}

#[tokio::test]
async fn active_requests_excludes_a_completed_request() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    let created = repo.create(&movie_request(user_id)).await.expect("create");
    repo.decide(
        created.id,
        &RequestDecision {
            from: RequestStatus::Pending,
            status: RequestStatus::Approved,
            decided_at: 200,
            decided_by: Some(user_id),
            decline_reason: None,
        },
    )
    .await
    .expect("approve");
    repo.decide(
        created.id,
        &RequestDecision {
            from: RequestStatus::Approved,
            status: RequestStatus::Completed,
            decided_at: 300,
            decided_by: None,
            decline_reason: None,
        },
    )
    .await
    .expect("complete");
    assert!(
        repo.active_requests(RequestTarget::Movie { tmdb_id: tmdb() })
            .await
            .expect("active_requests")
            .is_empty(),
        "a completed request is not active",
    );
}

#[tokio::test]
async fn active_requests_is_global_across_users() {
    // A request by ANY user is visible in the target's
    // active-request set, so the browse surface reads a title requested by
    // another household user as `requested` rather than requestable.
    let (storage, _dir, _user_id) = storage_with_user().await;
    let other = storage
        .users()
        .create("other", "!seed", Role::User, 1)
        .await
        .expect("other user");
    let repo = storage.requests();
    repo.create(&movie_request(other.id)).await.expect("theirs");
    let active = repo
        .active_requests(RequestTarget::Movie { tmdb_id: tmdb() })
        .await
        .expect("active_requests");
    assert_eq!(
        vec![other.id],
        active.iter().map(|r| r.requester_id).collect::<Vec<_>>(),
        "another user's active request is globally visible",
    );
}

#[tokio::test]
async fn active_requests_scopes_to_the_target() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    repo.create(&movie_request(user_id)).await.expect("create");
    let other_movie = TmdbId::try_from(551_u32).expect("valid tmdb id");
    assert!(
        repo.active_requests(RequestTarget::Movie {
            tmdb_id: other_movie,
        })
        .await
        .expect("active_requests")
        .is_empty(),
        "an active request for a different target does not count",
    );
}

#[tokio::test]
async fn active_requests_captures_the_partial_seasons() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    repo.create(&NewRequest {
        requester_id: user_id,
        target: RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: None,
        },
        target_title: "Breaking Bad".to_owned(),
        target_year: Some(2008),
        target_poster_url: None,
        partial: Some(SeasonPartial {
            season_numbers: BTreeSet::from([2, 4]),
        }),
        created_at: 100,
    })
    .await
    .expect("create series request");
    let active = repo
        .active_requests(RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: None,
        })
        .await
        .expect("active_requests");
    assert_eq!(1, active.len());
    assert_eq!(
        Some(SeasonPartial {
            season_numbers: BTreeSet::from([2, 4]),
        }),
        active[0].partial,
        "the requested season selection round-trips onto the active row",
    );
}

#[tokio::test]
async fn active_requests_match_a_series_target_by_tvdb() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    repo.create(&NewRequest {
        requester_id: user_id,
        target: RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: Some(tmdb()),
        },
        target_title: "Breaking Bad".to_owned(),
        target_year: Some(2008),
        target_poster_url: None,
        partial: None,
        created_at: 100,
    })
    .await
    .expect("create series request");
    // A series target keys on its TVDB id; the optional TMDB cross-reference
    // is not part of the active-request identity.
    assert_eq!(
        1,
        repo.active_requests(RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: None,
        })
        .await
        .expect("active_requests")
        .len(),
        "a series active request matches on tvdb id alone",
    );
}

#[tokio::test]
async fn active_requests_match_a_series_stored_without_a_cross_reference() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    repo.create(&series_request(user_id, None))
        .await
        .expect("create series request");
    assert_eq!(
        1,
        repo.active_requests(RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: Some(tmdb()),
        })
        .await
        .expect("active_requests")
        .len(),
        "a lookup carrying a cross-reference finds a series request stored without one",
    );
}

#[tokio::test]
async fn active_requests_match_a_series_stored_with_another_cross_reference() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    repo.create(&series_request(user_id, Some(tmdb())))
        .await
        .expect("create series request");
    let other_tmdb = TmdbId::try_from(1396_u32).expect("valid tmdb id");
    assert_eq!(
        1,
        repo.active_requests(RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: Some(other_tmdb),
        })
        .await
        .expect("active_requests")
        .len(),
        "a lookup carrying another cross-reference finds the series request",
    );
}

#[tokio::test]
async fn active_requests_scope_a_series_to_its_tvdb_id() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let repo = storage.requests();
    repo.create(&series_request(user_id, Some(tmdb())))
        .await
        .expect("create series request");
    let other_tvdb = TvdbId::try_from(81190_u32).expect("valid tvdb id");
    assert!(
        repo.active_requests(RequestTarget::Series {
            tvdb_id: other_tvdb,
            tmdb_id: Some(tmdb()),
        })
        .await
        .expect("active_requests")
        .is_empty(),
        "a series request for another tvdb id does not count, whatever cross-reference it shares",
    );
}
