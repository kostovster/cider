use cider_common::auth::LAST_USE_RESOLUTION_SECS;

use crate::error::StorageError;

/// Which stored credential a use belongs to: its kind and its row id.
#[derive(Debug, Clone, Copy)]
pub struct Identity {
    pub kind: &'static str,
    pub id: i64,
}

/// The last of `candidates` that `matches` and is `usable`; every candidate is
/// judged, whichever matches.
pub fn verified<C, M, U>(candidates: Vec<C>, mut matches: M, mut usable: U) -> Option<C>
where
    M: FnMut(&C) -> bool,
    U: FnMut(&C) -> bool,
{
    // No early exit: every candidate's constant-time compare runs, so the time
    // taken does not show which candidate, if any, matched.
    candidates.into_iter().fold(None, |kept, candidate| {
        let hash_matches = matches(&candidate);
        let live = usable(&candidate);
        if hash_matches && live {
            Some(candidate)
        } else {
            kept
        }
    })
}

/// Whether a use at `now` is due to be recorded over the `stored` last use:
/// none is stored, or it is at least [`LAST_USE_RESOLUTION_SECS`] older.
pub fn last_use_due(stored: Option<i64>, now: i64) -> bool {
    stored.is_none_or(|stored| stored <= now - LAST_USE_RESOLUTION_SECS)
}

/// The `last_used_at` a verified credential carries once its use at `now` was
/// recorded: `now` when the write landed, else `stored`. A failed write is
/// logged, naming the credential, and never fails the verify.
pub fn last_used_at(
    recorded: Result<bool, StorageError>,
    now: i64,
    stored: Option<i64>,
    credential: Identity,
) -> Option<i64> {
    match recorded {
        Ok(true) => Some(now),
        Ok(false) => stored,
        Err(err) => {
            tracing::warn!(
                error = %err,
                credential = credential.kind,
                id = credential.id,
                "failed to record a credential's last use",
            );
            stored
        }
    }
}

#[cfg(test)]
mod test {
    use super::{last_use_due, verified};

    #[test]
    fn verified_judges_every_candidate_and_keeps_the_last_usable_match() {
        let mut judged = 0;
        let kept = verified(
            vec![
                (1, true, true),
                (2, true, true),
                (3, true, false),
                (4, false, true),
            ],
            |&(_id, matches, _usable)| {
                judged += 1;
                matches
            },
            |&(_id, _matches, usable)| usable,
        );
        assert_eq!(
            (Some(2), 4),
            (kept.map(|(id, _matches, _usable)| id), judged),
            "the last usable match wins after all four candidates are compared",
        );
    }

    #[test]
    fn a_use_is_due_when_none_is_stored_or_the_stored_one_is_a_minute_old() {
        assert_eq!(
            [true, true, false],
            [
                last_use_due(None, 1_000),
                last_use_due(Some(940), 1_000),
                last_use_due(Some(941), 1_000),
            ],
        );
    }

    #[test]
    fn verified_is_none_when_no_candidate_matches() {
        assert_eq!(
            None,
            verified(vec![1, 2], |_candidate| false, |_candidate| true),
        );
    }
}
