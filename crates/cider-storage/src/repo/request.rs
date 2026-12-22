//! Request persistence.
//!
//! A [`Request`] is one user ask for a movie or series, moving through a
//! [`RequestStatus`] lifecycle. The record carries no secret, so
//! this repo needs no [`cider_common::crypto::Encryptor`].

use cider_core::{Request, RequestStatus, RequestTarget, RequestTargetKind, SeasonPartial};
use sqlx::SqliteConnection;

use crate::error::StorageError;
use crate::pool::Pool;
use crate::repo::convert::{
    i64_to_tmdb, i64_to_tmdb_opt, i64_to_tvdb, i64_to_u16, i64_to_u16_opt, tmdb_to_i64,
    tmdb_to_i64_opt, tvdb_to_i64, u16_to_i64_opt,
};

pub use self::approval::ApprovedTitle;
pub(super) use self::monitoring::{newest_event, record_gained};
pub use self::take_back::{TakeBack, TakenBack, TitleChange};

mod approval;
mod monitoring;
mod take_back;
#[cfg(test)]
mod take_back_test;

struct RequestRow {
    id: i64,
    request_user_id: i64,
    target_kind: String,
    target_tmdb_id: Option<i64>,
    target_tvdb_id: Option<i64>,
    target_title: String,
    target_year: Option<i64>,
    target_poster_url: Option<String>,
    status: String,
    season_partial: Option<String>,
    created_at: i64,
    decided_at: Option<i64>,
    decided_by: Option<i64>,
    decline_reason: Option<String>,
    turned_on_new_seasons: bool,
}

// `RequestRow`'s typed column list, spliced into its queries by `with_sql!`.
macro_rules! request_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* r#"id AS "id!: i64",
                   request_user_id AS "request_user_id!: i64",
                   target_kind,
                   target_tmdb_id AS "target_tmdb_id?: i64",
                   target_tvdb_id AS "target_tvdb_id?: i64",
                   target_title,
                   target_year AS "target_year?: i64",
                   target_poster_url AS "target_poster_url?: String",
                   status,
                   season_partial AS "season_partial?: String",
                   created_at AS "created_at!: i64",
                   decided_at AS "decided_at?: i64",
                   decided_by AS "decided_by?: i64",
                   decline_reason AS "decline_reason?: String",
                   turned_on_new_seasons AS "turned_on_new_seasons!: bool""#
        ] $($rest)*)
    };
}

/// Input to [`RequestRepo::create`]. Pure DTO — public fields per the DTO
/// exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRequest {
    /// The request user making the ask.
    pub requester_id: i64,
    /// What is being requested.
    pub target: RequestTarget,
    /// The target's title, snapshotted at create time.
    pub target_title: String,
    /// The target's year, snapshotted at create time, when known.
    pub target_year: Option<u16>,
    /// The target's poster URL, snapshotted at create time, when known.
    pub target_poster_url: Option<String>,
    /// The specific seasons asked for, or `None` for a whole-series / movie
    /// request.
    pub partial: Option<SeasonPartial>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
}

/// An admin decision applied to a request via [`RequestRepo::decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestDecision {
    /// The status the row must already be in for the transition to be legal.
    /// The guarded write only flips a row whose current status matches, so an
    /// already-decided row cannot be re-decided (e.g. a `Declined` row cannot
    /// be flipped back to `Approved`).
    pub from: RequestStatus,
    /// The new lifecycle status (`Approved` / `Declined` / `Completed`).
    pub status: RequestStatus,
    /// Time of the decision, Unix seconds.
    pub decided_at: i64,
    /// The deciding admin's request-user id, or `None` for a system action.
    pub decided_by: Option<i64>,
    /// Reason recorded on a decline, or `None`.
    pub decline_reason: Option<String>,
}

/// The outcome of a guarded [`RequestRepo::decide`] write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecideOutcome {
    /// The transition applied; carries the updated row.
    Decided(Request),
    /// No row has the given id.
    NotFound,
    /// The row exists but was not in the decision's `from` state; carries the
    /// row's actual current status so the caller can report it.
    IllegalTransition(RequestStatus),
}

struct EncodedTarget {
    kind: String,
    tmdb_id: Option<i64>,
    tvdb_id: Option<i64>,
}

/// One globally-scoped active (pending / approved) request for a target.
///
/// Pure DTO — public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRequest {
    /// The request user who made this ask.
    pub requester_id: i64,
    /// The requested seasons, or `None` for a whole-series / movie request.
    pub partial: Option<SeasonPartial>,
}

/// Persistence for the `requests` table.
#[derive(Debug)]
pub struct RequestRepo<'a> {
    pool: &'a Pool,
}

impl<'a> RequestRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a request in the `Pending` state and return the stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] if the partial seasons cannot be
    /// serialised, [`StorageError::MalformedData`] if a read-back row is
    /// inconsistent, or [`StorageError::Query`] on any query failure (e.g. an
    /// FK violation when `requester_id` does not exist).
    pub async fn create(&self, request: &NewRequest) -> Result<Request, StorageError> {
        let target = encode_target(request.target);
        let partial = encode_partial(request.partial.as_ref())?;
        let status = RequestStatus::Pending.as_str();
        let year = u16_to_i64_opt(request.target_year);
        let row = super::with_sql!(sqlx::query_as {
            RequestRow,
            r#"INSERT INTO requests
                   (request_user_id, target_kind, target_tmdb_id, target_tvdb_id,
                    target_title, target_year, target_poster_url,
                    status, season_partial, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
               RETURNING
                   "# + request_row!(),
            request.requester_id,
            target.kind,
            target.tmdb_id,
            target.tvdb_id,
            request.target_title,
            year,
            request.target_poster_url,
            status,
            partial,
            request.created_at,
        })
        .fetch_one(self.pool.write())
        .await?;
        decode_row(row)
    }

    /// Fetch a request by id, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] if a
    /// stored value cannot be decoded, or [`StorageError::Query`] on a query
    /// failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<Request>, StorageError> {
        let mut conn = self.pool.read().acquire().await?;
        by_id_with(&mut conn, id).await
    }

    /// List the pending requests, oldest first (the admin review queue order).
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] on a
    /// decode failure, or [`StorageError::Query`] on a query failure.
    pub async fn pending(&self) -> Result<Vec<Request>, StorageError> {
        let pending = RequestStatus::Pending.as_str();
        let rows = super::with_sql!(sqlx::query_as {
            RequestRow,
            r#"SELECT
                   "# + request_row!() + r#"
               FROM requests
               WHERE status = ?1
               ORDER BY created_at, id"#,
            pending,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(decode_row).collect()
    }

    /// List the approved requests, oldest first.
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] on a
    /// decode failure, or [`StorageError::Query`] on a query failure.
    pub async fn approved(&self) -> Result<Vec<Request>, StorageError> {
        let approved = RequestStatus::Approved.as_str();
        let rows = super::with_sql!(sqlx::query_as {
            RequestRow,
            r#"SELECT
                   "# + request_row!() + r#"
               FROM requests
               WHERE status = ?1
               ORDER BY created_at, id"#,
            approved,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(decode_row).collect()
    }

    /// List requests for the admin queue: every request when `status` is `None`,
    /// or only those in `status`, newest first.
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] on a
    /// decode failure, or [`StorageError::Query`] on a query failure.
    pub async fn list(&self, status: Option<RequestStatus>) -> Result<Vec<Request>, StorageError> {
        let status = status.map(|s| s.as_str().to_owned());
        let rows = super::with_sql!(sqlx::query_as {
            RequestRow,
            r#"SELECT
                   "# + request_row!() + r#"
               FROM requests
               WHERE (?1 IS NULL OR status = ?1)
               ORDER BY created_at DESC, id DESC"#,
            status,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(decode_row).collect()
    }

    /// List a request user's requests, newest first, capped at `limit`.
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] on a
    /// decode failure, or [`StorageError::Query`] on a query failure.
    pub async fn history(
        &self,
        request_user_id: i64,
        limit: i64,
    ) -> Result<Vec<Request>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            RequestRow,
            r#"SELECT
                   "# + request_row!() + r#"
               FROM requests
               WHERE request_user_id = ?1
               ORDER BY created_at DESC, id DESC
               LIMIT ?2"#,
            request_user_id,
            limit,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(decode_row).collect()
    }

    /// Apply an admin decision to a request, guarding the legal from-state so
    /// an illegal transition cannot flip a row.
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] on a
    /// decode failure, or [`StorageError::Query`] on a query failure.
    pub async fn decide(
        &self,
        id: i64,
        decision: &RequestDecision,
    ) -> Result<DecideOutcome, StorageError> {
        let from = decision.from.as_str();
        let status = decision.status.as_str();
        let row = super::with_sql!(sqlx::query_as {
            RequestRow,
            r#"UPDATE requests
                   SET status = ?3, decided_at = ?4, decided_by = ?5, decline_reason = ?6
                 WHERE id = ?1 AND status = ?2
               RETURNING
                   "# + request_row!(),
            id,
            from,
            status,
            decision.decided_at,
            decision.decided_by,
            decision.decline_reason,
        })
        .fetch_optional(self.pool.write())
        .await?;
        self.guarded_outcome(id, row).await
    }

    /// Approve the pending request `id` for the library title it resolved to:
    /// what it asks for is monitored, a movie holding a file excepted, and, for a
    /// whole series, the seasons it gains later too. A request that is not
    /// pending changes nothing and is reported by its actual status.
    ///
    /// # Errors
    /// Any [`StorageError`] of a read or write; nothing is written then.
    pub async fn approve(
        &self,
        id: i64,
        title: ApprovedTitle,
        decided_at: i64,
        decided_by: Option<i64>,
    ) -> Result<DecideOutcome, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        match by_id_with(&mut tx, id).await? {
            None => Ok(DecideOutcome::NotFound),
            Some(request) if matches!(request.status, RequestStatus::Pending) => {
                approval::switch_on(&mut tx, &request, title).await?;
                let approved = set_approved(&mut tx, id, decided_at, decided_by).await?;
                tx.commit().await?;
                Ok(DecideOutcome::Decided(approved))
            }
            Some(request) => Ok(DecideOutcome::IllegalTransition(request.status)),
        }
    }

    /// Whether anything the approved `request` asks for has arrived since it was
    /// approved: an import of a requested episode, or, for a movie, an import or
    /// any file. It cannot be taken back then.
    ///
    /// # Errors
    /// Returns [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn arrived(&self, request: &Request) -> Result<bool, StorageError> {
        let mut conn = self.pool.read().acquire().await?;
        take_back::arrived(&mut conn, request).await
    }

    /// Delete `requester_id`'s request `id` and undo what approving it changed in
    /// the library, until something it asks for has arrived. The title goes when
    /// the approval added it and nobody else has a part in it, else what the
    /// approval switched on goes off; the grabs made for it end as failed.
    ///
    /// # Errors
    /// Any [`StorageError`] of a read or write; nothing is written then.
    pub async fn take_back(&self, id: i64, requester_id: i64) -> Result<TakeBack, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let own = by_id_with(&mut tx, id)
            .await?
            .filter(|request| request.requester_id == requester_id);
        let outcome = match own {
            None => TakeBack::NotFound,
            Some(request) => take_back::end(&mut tx, &request).await?,
        };
        if matches!(outcome, TakeBack::TakenBack(_)) {
            tx.commit().await?;
        }
        Ok(outcome)
    }

    /// Return an `Approved` request to `Pending`, clearing its decision and what
    /// its approval turned on. Any other row is left alone and reported as
    /// [`DecideOutcome::IllegalTransition`] with its actual status, an absent id
    /// as [`DecideOutcome::NotFound`].
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] on a
    /// decode failure, or [`StorageError::Query`] on a query failure.
    pub async fn reopen(&self, id: i64) -> Result<DecideOutcome, StorageError> {
        let approved = RequestStatus::Approved.as_str();
        let pending = RequestStatus::Pending.as_str();
        let row = super::with_sql!(sqlx::query_as {
            RequestRow,
            r#"UPDATE requests
                   SET status = ?3, decided_at = NULL, decided_by = NULL, decline_reason = NULL,
                       turned_on_new_seasons = 0
                 WHERE id = ?1 AND status = ?2
               RETURNING
                   "# + request_row!(),
            id,
            approved,
            pending,
        })
        .fetch_optional(self.pool.write())
        .await?;
        self.guarded_outcome(id, row).await
    }

    /// The active (pending / approved) requests for `target`, across ALL users,
    /// oldest first.
    ///
    /// A movie target matches on its TMDB id; a series target on its TVDB id
    /// alone, whatever TMDB cross-reference the target or a stored request
    /// carries.
    ///
    /// # Errors
    /// Returns [`StorageError::Json`] / [`StorageError::MalformedData`] on a
    /// partial-decode failure, or [`StorageError::Query`] on a query failure.
    pub async fn active_requests(
        &self,
        target: RequestTarget,
    ) -> Result<Vec<ActiveRequest>, StorageError> {
        let pending = RequestStatus::Pending.as_str();
        let approved = RequestStatus::Approved.as_str();
        // The struct fields avoid the co-located `tmdb_id` / `tvdb_id` locals
        // the `similar_names` lint rejects.
        let columns = encode_target(natural_key(target));
        let rows = sqlx::query!(
            r#"SELECT
                   request_user_id AS "request_user_id!: i64",
                   season_partial AS "season_partial?: String"
               FROM requests
               WHERE target_kind = ?1
                 AND (?2 IS NULL OR target_tmdb_id = ?2)
                 AND (?3 IS NULL OR target_tvdb_id = ?3)
                 AND status IN (?4, ?5)
               ORDER BY created_at, id"#,
            columns.kind,
            columns.tmdb_id,
            columns.tvdb_id,
            pending,
            approved,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(ActiveRequest {
                    requester_id: row.request_user_id,
                    partial: decode_partial(row.season_partial)?,
                })
            })
            .collect()
    }

    async fn guarded_outcome(
        &self,
        id: i64,
        row: Option<RequestRow>,
    ) -> Result<DecideOutcome, StorageError> {
        match row {
            Some(row) => Ok(DecideOutcome::Decided(decode_row(row)?)),
            None => match self.by_id(id).await? {
                Some(existing) => Ok(DecideOutcome::IllegalTransition(existing.status)),
                None => Ok(DecideOutcome::NotFound),
            },
        }
    }
}

async fn by_id_with(conn: &mut SqliteConnection, id: i64) -> Result<Option<Request>, StorageError> {
    let row = super::with_sql!(sqlx::query_as {
        RequestRow,
        r#"SELECT
                   "# + request_row!() + r#"
               FROM requests WHERE id = ?1"#,
        id,
    })
    .fetch_optional(conn)
    .await?;
    row.map(decode_row).transpose()
}

async fn set_approved(
    conn: &mut SqliteConnection,
    id: i64,
    decided_at: i64,
    decided_by: Option<i64>,
) -> Result<Request, StorageError> {
    let approved = RequestStatus::Approved.as_str();
    let row = super::with_sql!(sqlx::query_as {
        RequestRow,
        r#"UPDATE requests
                   SET status = ?2, decided_at = ?3, decided_by = ?4
                 WHERE id = ?1
               RETURNING
                   "# + request_row!(),
        id,
        approved,
        decided_at,
        decided_by,
    })
    .fetch_one(conn)
    .await?;
    decode_row(row)
}

async fn season_ids<F>(
    conn: &mut SqliteConnection,
    series_id: i64,
    takes: F,
) -> Result<Vec<i64>, StorageError>
where
    F: Fn(u16) -> bool,
{
    let rows = sqlx::query!(
        r#"SELECT id AS "id!: i64", number AS "number!: i64" FROM seasons WHERE series_id = ?1"#,
        series_id,
    )
    .fetch_all(conn)
    .await?;
    let mut ids = Vec::with_capacity(rows.len());
    for row in rows {
        if takes(i64_to_u16(row.number, "number")?) {
            ids.push(row.id);
        }
    }
    Ok(ids)
}

async fn episode_ids(
    conn: &mut SqliteConnection,
    seasons: &[i64],
) -> Result<Vec<i64>, StorageError> {
    let seasons = serde_json::to_string(seasons)?;
    sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM episodes
            WHERE season_id IN (SELECT value FROM json_each(?1))"#,
        seasons,
    )
    .fetch_all(conn)
    .await
    .map_err(StorageError::from)
}

// A series is known by its TVDB id alone, whatever cross-reference a request
// carries.
const fn natural_key(target: RequestTarget) -> RequestTarget {
    match target {
        RequestTarget::Movie { .. } => target,
        RequestTarget::Series { tvdb_id, .. } => RequestTarget::Series {
            tvdb_id,
            tmdb_id: None,
        },
    }
}

fn encode_target(target: RequestTarget) -> EncodedTarget {
    let kind = target.kind().as_str().to_owned();
    match target {
        RequestTarget::Movie { tmdb_id } => EncodedTarget {
            kind,
            tmdb_id: Some(tmdb_to_i64(tmdb_id)),
            tvdb_id: None,
        },
        RequestTarget::Series { tvdb_id, tmdb_id } => EncodedTarget {
            kind,
            tmdb_id: tmdb_to_i64_opt(tmdb_id),
            tvdb_id: Some(tvdb_to_i64(tvdb_id)),
        },
    }
}

fn encode_partial(partial: Option<&SeasonPartial>) -> Result<Option<String>, StorageError> {
    partial
        .map(|partial| serde_json::to_string(&partial.season_numbers))
        .transpose()
        .map_err(StorageError::from)
}

// Reads the columns off `row` directly (rather than as separate `tmdb`/`tvdb` parameters) so the near-identical names stay struct fields, never co-located local bindings.
fn decode_target(row: &RequestRow) -> Result<RequestTarget, StorageError> {
    let kind = RequestTargetKind::parse(&row.target_kind).ok_or_else(|| {
        StorageError::MalformedData(format!("unknown request target_kind {:?}", row.target_kind))
    })?;
    match kind {
        RequestTargetKind::Movie => {
            let natural = row.target_tmdb_id.ok_or_else(|| {
                StorageError::MalformedData("movie request has no target_tmdb_id".to_owned())
            })?;
            Ok(RequestTarget::Movie {
                tmdb_id: i64_to_tmdb(natural)?,
            })
        }
        RequestTargetKind::Series => {
            let natural = row.target_tvdb_id.ok_or_else(|| {
                StorageError::MalformedData("series request has no target_tvdb_id".to_owned())
            })?;
            Ok(RequestTarget::Series {
                tvdb_id: i64_to_tvdb(natural)?,
                tmdb_id: i64_to_tmdb_opt(row.target_tmdb_id)?,
            })
        }
    }
}

fn decode_partial(season_partial: Option<String>) -> Result<Option<SeasonPartial>, StorageError> {
    season_partial
        .map(|json| {
            serde_json::from_str(&json)
                .map(|season_numbers| SeasonPartial { season_numbers })
                .map_err(StorageError::from)
        })
        .transpose()
}

fn decode_row(row: RequestRow) -> Result<Request, StorageError> {
    let target = decode_target(&row)?;
    let status = RequestStatus::parse(&row.status).ok_or_else(|| {
        StorageError::MalformedData(format!("unknown request status {:?}", row.status))
    })?;
    let partial = decode_partial(row.season_partial)?;
    let target_year = i64_to_u16_opt(row.target_year, "target_year")?;
    Ok(Request {
        id: row.id,
        requester_id: row.request_user_id,
        target,
        target_title: row.target_title,
        target_year,
        target_poster_url: row.target_poster_url,
        status,
        partial,
        created_at: row.created_at,
        decided_at: row.decided_at,
        decided_by: row.decided_by,
        decline_reason: row.decline_reason,
        turned_on_new_seasons: row.turned_on_new_seasons,
    })
}

#[cfg(test)]
mod test {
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
}
