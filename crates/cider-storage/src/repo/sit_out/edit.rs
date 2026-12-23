use sqlx::SqliteConnection;

use crate::error::StorageError;

use super::{SitOut, SourceCause};

/// Which of an indexer's dial settings an edit changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DialEdit {
    /// Its URL or its credential.
    pub address: bool,
    pub timeout: bool,
}

/// Record on the edit's own transaction that an operator's edit at `at` (Unix
/// seconds) changed `edit`'s dial settings of indexer `id`, which may make its
/// run due at once; an edit never ends a run.
///
/// # Errors
/// Returns [`StorageError::Query`] on a query failure, or
/// [`StorageError::MalformedData`] on a stored run that does not decode.
pub async fn note_edit(
    conn: &mut SqliteConnection,
    id: i64,
    at: i64,
    edit: DialEdit,
) -> Result<(), StorageError> {
    let due = super::ledger_row(conn, id)
        .await?
        .and_then(|row| row.sit_out)
        .filter(|run| run.is_made_due_by(edit));
    match due {
        Some(run) => super::write_run(conn, id, Some(&run.due_at(at))).await,
        None => Ok(()),
    }
}

impl SitOut {
    fn is_made_due_by(&self, edit: DialEdit) -> bool {
        match self.cause() {
            SourceCause::RateLimited | SourceCause::Blocked => false,
            SourceCause::TimedOut => edit.address || edit.timeout,
            SourceCause::Challenged
            | SourceCause::AuthRefused
            | SourceCause::Unreachable
            | SourceCause::Malformed
            | SourceCause::Failed => edit.address,
        }
    }

    fn due_at(self, at: i64) -> Self {
        Self {
            until: at.max(self.since),
            ..self
        }
    }
}
