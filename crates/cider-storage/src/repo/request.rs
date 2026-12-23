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
        let columns = encode_target(target.by_own_id());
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
mod test;
