use sqlx::SqliteConnection;

use crate::error::StorageError;

use super::{SitOut, SourceCause};

/// Which of an indexer's dial settings an edit changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DialEdit {
    /// Its URL or its credential.
    pub address: bool,
    /// Its timeout.
    pub timeout: bool,
}

/// Record on the edit's own transaction that an operator's edit at `at` (Unix
/// seconds) changed `edit`'s dial settings of indexer `id`, which may make its
/// run due at once; an edit never ends a run.
///
/// # Errors
/// Returns [`StorageError::Query`] on a query failure, or
/// [`StorageError::MalformedData`] on a stored run that does not decode.
pub async fn note(
    conn: &mut SqliteConnection,
    id: i64,
    at: i64,
    edit: DialEdit,
) -> Result<(), StorageError> {
    let due = super::ledger_row(conn, id)
        .await?
        .and_then(|row| row.sit_out)
        .filter(|run| makes_due(run, edit));
    match due {
        Some(run) => super::write_run(conn, id, Some(&due_at(run, at))).await,
        None => Ok(()),
    }
}

fn makes_due(run: &SitOut, edit: DialEdit) -> bool {
    match run.cause() {
        SourceCause::RateLimited | SourceCause::Blocked => false,
        SourceCause::TimedOut => edit.address || edit.timeout,
        SourceCause::Challenged
        | SourceCause::AuthRefused
        | SourceCause::Unreachable
        | SourceCause::Malformed
        | SourceCause::Failed => edit.address,
    }
}

fn due_at(run: SitOut, at: i64) -> SitOut {
    SitOut {
        until: at.max(run.since),
        ..run
    }
}
