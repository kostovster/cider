//! Movie-aware search over [`SearchService`]: the availability gate the
//! automatic searches apply, the operator's ungated search, and the
//! prerelease drop until a home release is out.

use std::collections::BTreeSet;

use jiff::Timestamp;

use cider_core::{IndexerCategory, Movie, QualityProfile, ReleaseDate, SearchOpening};

use crate::error::SearchServiceError;
use crate::orchestrator::SearchTarget;
use crate::service::{Diagnosed, IndexerFailures, ReleaseView, SearchService, TargetedSearch};

/// Whether a movie may be searched yet, and what opens its search when it may
/// not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovieAvailability {
    /// The movie's first release has come out — searching is allowed.
    Searchable,
    /// The movie is not out yet; the search is held.
    Blocked {
        /// The release that opens the search and its day; `None` while no
        /// release date is known.
        opens: Option<ReleaseDate>,
    },
}

impl MovieAvailability {
    /// Whether searching is allowed.
    #[must_use]
    pub const fn is_searchable(self) -> bool {
        matches!(self, Self::Searchable)
    }
}

/// Movie-aware search: the availability gate and the prerelease drop layered
/// over the media-agnostic [`SearchService`].
///
/// Cheap to construct (borrows [`SearchService`]); built per request.
pub struct MovieSearch<'a> {
    search: &'a SearchService<'a>,
}

impl<'a> MovieSearch<'a> {
    /// Bind a movie search to an underlying [`SearchService`].
    #[must_use]
    pub const fn new(search: &'a SearchService<'a>) -> Self {
        Self { search }
    }

    /// Whether `movie` may be searched as of `now`: once its first release has
    /// come out. A movie with no release date is held.
    #[must_use]
    pub fn availability(movie: &Movie, now: Timestamp) -> MovieAvailability {
        match movie.release_dates().opening(now) {
            SearchOpening::Open => MovieAvailability::Searchable,
            SearchOpening::On(date) => MovieAvailability::Blocked { opens: Some(date) },
            SearchOpening::Undated => MovieAvailability::Blocked { opens: None },
        }
    }

    /// The automatic search for `movie`: its kept releases ranked best first,
    /// or the hold when it is not out yet (no indexer is asked), with the
    /// releases dropped as unmatched and the failed indexers.
    ///
    /// # Errors
    /// Propagates any [`SearchServiceError`] from the underlying search.
    pub async fn search_diagnosed(
        &self,
        movie: &Movie,
        profile: QualityProfile,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        now: Timestamp,
    ) -> Result<Diagnosed<MovieSearchOutcome>, SearchServiceError> {
        if !Self::availability(movie, now).is_searchable() {
            return Ok(Diagnosed {
                value: MovieSearchOutcome::Blocked,
                unmatched: Vec::new(),
                failures: IndexerFailures::default(),
            });
        }
        let found = self
            .search_by_hand_diagnosed(movie, profile, categories, indexer_filter, now)
            .await?;
        Ok(found.map(|releases| MovieSearchOutcome::Searched { releases }))
    }

    /// The operator's search for `movie`: its kept releases ranked best first,
    /// whatever its release dates say, with the releases dropped as unmatched
    /// and the failed indexers.
    ///
    /// # Errors
    /// Propagates any [`SearchServiceError`] from the underlying search.
    pub async fn search_by_hand_diagnosed(
        &self,
        movie: &Movie,
        profile: QualityProfile,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        now: Timestamp,
    ) -> Result<Diagnosed<Vec<ReleaseView>>, SearchServiceError> {
        let before_home_release = !movie.release_dates().home_release_out(now);
        let TargetedSearch {
            kept,
            unmatched,
            failures,
            ..
        } = self
            .search
            .search_targeted_diagnosed(
                &movie_query_text(movie),
                categories,
                indexer_filter,
                profile,
                SearchTarget::for_library([movie.title.clone()])
                    .with_before_home_release(before_home_release)
                    .with_original_language(movie.original_language.clone()),
            )
            .await?;
        Ok(Diagnosed {
            value: kept,
            unmatched,
            failures,
        })
    }
}

/// The result of the automatic movie search: the ranked releases, or the hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MovieSearchOutcome {
    /// The gate allowed the search; carries the kept (non-disqualified)
    /// releases, ranked best → worst.
    Searched {
        /// Ranked releases that survived the prerelease drop.
        releases: Vec<ReleaseView>,
    },
    /// The movie is not out yet, so the gate held the search.
    Blocked,
}

// The title is folded to its scene form first, so a library title carrying an apostrophe or other scene-hostile punctuation (`Marvel's`, `Face/Off`) becomes the form the indexers key on.
fn movie_query_text(movie: &Movie) -> String {
    let title = cider_core::clean_title(&movie.title);
    match movie.year {
        Some(year) => format!("{title} ({year})"),
        None => title,
    }
}

#[cfg(test)]
mod test;
