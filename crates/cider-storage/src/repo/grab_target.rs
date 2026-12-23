//! The movie, series or album a grab, blocklist entry or refusal names, and the
//! three title columns those tables store it in, at most one of them set.

use cider_core::GrabTargetKind;

use crate::error::StorageError;

/// The library entity a grab was recorded for: the typed link between a
/// download's `external_id` and the movie / series / album it lands into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrabTarget {
    /// Which library entity kind the grab targets.
    pub kind: GrabTargetKind,
    /// The library row id of that entity.
    pub id: i64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TitleColumns {
    pub movie: Option<i64>,
    pub series: Option<i64>,
    pub album: Option<i64>,
}

impl TitleColumns {
    pub(super) const fn of(target: Option<GrabTarget>) -> Self {
        let none = Self {
            movie: None,
            series: None,
            album: None,
        };
        match target {
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id,
            }) => Self {
                movie: Some(id),
                ..none
            },
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id,
            }) => Self {
                series: Some(id),
                ..none
            },
            Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id,
            }) => Self {
                album: Some(id),
                ..none
            },
            None => none,
        }
    }

    pub(super) const fn of_title(kind: GrabTargetKind, id: i64) -> Self {
        Self::of(Some(GrabTarget { kind, id }))
    }

    pub(super) fn target(self, table: &str, row: i64) -> Result<Option<GrabTarget>, StorageError> {
        let named = |kind, id| Ok(Some(GrabTarget { kind, id }));
        match (self.movie, self.series, self.album) {
            (None, None, None) => Ok(None),
            (Some(id), None, None) => named(GrabTargetKind::Movie, id),
            (None, Some(id), None) => named(GrabTargetKind::Series, id),
            (None, None, Some(id)) => named(GrabTargetKind::Album, id),
            _ => Err(StorageError::MalformedData(format!(
                "{table} row {row} names more than one title"
            ))),
        }
    }
}

#[cfg(test)]
mod test {
    use cider_core::GrabTargetKind;

    use super::GrabTarget;
    use crate::test_util::{TestStorage, seed_title, storage};

    #[tokio::test]
    async fn a_grab_row_cannot_name_two_titles() {
        let TestStorage { storage, dir: _dir } = storage().await;
        for (kind, id) in [(GrabTargetKind::Movie, 7), (GrabTargetKind::Album, 5)] {
            seed_title(&storage, GrabTarget { kind, id }).await;
        }
        let mut refusals = Vec::new();
        for (table, row) in [
            (
                "grab_history",
                "INSERT INTO grab_history
                     (release_id, title, download_client, status, grabbed_at, movie_id, album_id)
                 VALUES ('rid', 'Release', 1, 'grabbed', 1, 7, 5)",
            ),
            (
                "download_blocklist",
                "INSERT INTO download_blocklist
                     (release_id, reason, blocklisted_at, movie_id, album_id)
                 VALUES ('rid', 'unusable', 1, 7, 5)",
            ),
            (
                "grab_refusal",
                "INSERT INTO grab_refusal (release_id, reason, refused_at, movie_id, album_id)
                 VALUES ('rid', 'refused', 1, 7, 5)",
            ),
        ] {
            let refused = sqlx::query(row)
                .execute(storage.pool().write())
                .await
                .expect_err("a row naming a movie and an album is refused");
            refusals.push(refused.to_string().contains(&format!("{table}_one_target")));
        }
        assert_eq!(
            vec![true; 3],
            refusals,
            "each table's CHECK refuses a row naming two titles",
        );
    }
}
