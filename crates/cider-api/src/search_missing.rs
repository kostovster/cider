//! The on-demand "search missing" auto-grab summary, shared by the movie,
//! series and artist Search missing routes.
//!
//! It is NOT the ranked-release picker — that stays on the
//! `.../search` routes (season/episode/album scope) — and it deliberately avoids
//! the interactive movie fan-out that can hang; it
//! reuses the loop's own per-item search+grab, which is production-proven.

use std::future::Future;

use cider_core::MediaType;
use cider_import::ImportError;
use serde::{Deserialize, Serialize};
use tracing::Instrument as _;
use utoipa::ToSchema;

use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// The port-level outcome of a `search-missing` run over one library entity.
///
/// Counts are over the wanted children the run examined.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchMissingSummary {
    /// Wanted searches taken up, for a file or for a better copy. One per
    /// movie, album, season pack or episode, so a season pack and the episodes
    /// it covers each count; one of a title not released yet counts without
    /// asking an indexer.
    pub considered: u32,
    /// Releases sent to the download client.
    pub grabbed: u32,
    /// Children with no acceptable release (or already grabbed / awaiting import).
    pub rejected: u32,
    /// Per-item search / grab failures (counted, never aborting the run).
    pub errored: u32,
    /// Releases seen on an indexer but dropped for a reason worth surfacing: a
    /// parser-gap suspect, a rejected Soulseek album folder, promo or companion
    /// content, or language tags naming only languages the profile refuses.
    pub unmatched: u32,
    /// Wanted searches the request's search budget ran out before reaching; the
    /// background loop runs them. One per movie, album, season pack or episode,
    /// so a season pack and the episodes it covers each count.
    pub unreached: u32,
}

impl SearchMissingSummary {
    /// The summary of a run that failed as a whole: one error, nothing else.
    #[must_use]
    pub fn errored() -> Self {
        Self {
            errored: 1,
            ..Self::default()
        }
    }
}

/// Wire view of a `SearchMissingSummary` — the `POST .../search-missing`
/// response body across all three media types.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SearchMissingView {
    /// Wanted searches taken up, for a file or for a better copy. One per
    /// movie, album, season pack or episode, so a season pack and the episodes
    /// it covers each count; one of a title not released yet counts without
    /// asking an indexer.
    pub considered: u32,
    /// Releases sent to the download client.
    pub grabbed: u32,
    /// Children with no acceptable release (or already grabbed / awaiting import).
    pub rejected: u32,
    /// Per-item search / grab failures (counted, never aborting the run).
    pub errored: u32,
    /// Releases seen on an indexer but dropped for a reason worth surfacing: a
    /// parser-gap suspect, a rejected Soulseek album folder, promo or companion
    /// content, or language tags naming only languages the profile refuses.
    pub unmatched: u32,
    /// Wanted searches the request's search budget ran out before reaching; the
    /// background loop runs them. One per movie, album, season pack or episode,
    /// so a season pack and the episodes it covers each count.
    pub unreached: u32,
}

impl SearchMissingView {
    const fn plus(self, other: Self) -> Self {
        Self {
            considered: self.considered.strict_add(other.considered),
            grabbed: self.grabbed.strict_add(other.grabbed),
            rejected: self.rejected.strict_add(other.rejected),
            errored: self.errored.strict_add(other.errored),
            unmatched: self.unmatched.strict_add(other.unmatched),
            unreached: self.unreached.strict_add(other.unreached),
        }
    }
}

impl From<SearchMissingSummary> for SearchMissingView {
    fn from(summary: SearchMissingSummary) -> Self {
        Self {
            considered: summary.considered,
            grabbed: summary.grabbed,
            rejected: summary.rejected,
            errored: summary.errored,
            unmatched: summary.unmatched,
            unreached: summary.unreached,
        }
    }
}

/// How far a search of every missing album has got: the artists it has
/// searched of those it walks, and their search-missing counts added up. The
/// run is over once `artists_done` reaches `artists_total`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MissingSearchProgress {
    artists_total: usize,
    artists_done: usize,
    tally: SearchMissingView,
}

impl MissingSearchProgress {
    /// A run over `artists_total` artists, none searched yet.
    #[must_use]
    pub(crate) fn start(artists_total: usize) -> Self {
        Self {
            artists_total,
            artists_done: 0,
            tally: SearchMissingSummary::default().into(),
        }
    }

    /// The run once one more artist's search-missing ended with `summary`.
    #[must_use]
    pub(crate) fn artist_done(self, summary: SearchMissingSummary) -> Self {
        debug_assert!(
            self.artists_done < self.artists_total,
            "an artist past the walk"
        );
        Self {
            artists_total: self.artists_total,
            artists_done: self.artists_done.strict_add(1),
            tally: self.tally.plus(summary.into()),
        }
    }

    /// Whether every artist of the walk has been searched.
    #[must_use]
    pub(crate) const fn is_finished(&self) -> bool {
        self.artists_total <= self.artists_done
    }
}

/// Start the search-missing of the `media` title `id` just added, got, given a
/// new release name or asked for another copy, on a task of its own. `id` is the
/// artist's for music.
///
/// The write never waits for it nor fails with it, and a failed search is logged
/// at WARN. However it ended, `hub` then tells open pages that the title changed:
/// they poll nothing.
pub fn start_after_add<F>(hub: EventHub, media: MediaType, id: i64, search: F)
where
    F: Future<Output = Result<Option<SearchMissingSummary>, ImportError>> + Send + 'static,
{
    tokio::spawn(
        async move {
            if let Err(err) = search.await {
                tracing::warn!(media = %media, id, error = %err, "the search of a title just added, got, given a new release name or asked for another copy failed");
            }
            hub.publish_library(LibraryChange::new(media, LibraryAction::Changed, id));
        }
        .in_current_span(),
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use std::time::Duration;

    use cider_core::MediaType;
    use cider_import::ImportError;

    use crate::ws::{EventHub, LibraryAction, LibraryChange, ServerEvent};

    use super::{MissingSearchProgress, SearchMissingSummary, start_after_add};

    #[tokio::test]
    async fn open_pages_are_told_once_the_search_of_an_add_ended_a_failed_one_too() {
        for ended in [Ok(None), Err(ImportError::SeriesNotFound { id: 7 })] {
            let hub = EventHub::new();
            let mut frames = hub.subscribe();

            start_after_add(hub, MediaType::Tv, 7, async move { ended });

            let told = tokio::time::timeout(Duration::from_secs(10), frames.recv())
                .await
                .expect("a frame is sent");
            assert_eq!(
                Ok(ServerEvent::LibraryUpdate(LibraryChange::new(
                    MediaType::Tv,
                    LibraryAction::Changed,
                    7,
                ))),
                told,
            );
        }
    }

    #[test]
    fn a_run_adds_each_artists_counts_and_ends_at_its_last_artist() {
        let summary = SearchMissingSummary {
            considered: 3,
            grabbed: 1,
            unreached: 2,
            ..SearchMissingSummary::default()
        };
        let once = MissingSearchProgress::start(2).artist_done(summary);
        let twice = once.artist_done(summary);

        assert_eq!(
            (
                false,
                true,
                serde_json::json!({
                    "artists_total": 2,
                    "artists_done": 2,
                    "tally": {
                        "considered": 6, "grabbed": 2, "rejected": 0, "errored": 0,
                        "unmatched": 0, "unreached": 4,
                    },
                }),
            ),
            (
                once.is_finished(),
                twice.is_finished(),
                serde_json::to_value(twice).expect("json"),
            ),
            "the first artist leaves the run going, the second ends it with both tallies added",
        );
    }

    #[test]
    fn a_run_over_no_artist_is_over_at_its_start() {
        assert!(
            MissingSearchProgress::start(0).is_finished(),
            "a walk with no artist is over before any search"
        );
    }
}
