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
