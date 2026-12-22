//! Wire-format DTOs for the movie routes. None of these carries a secret.

use cider_common::rfc3339;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use cider_core::{Movie, MovieCandidate, MovieDetail, MovieFile, MovieHistory};
use cider_storage::{StoredSearchOutcome, TrackedMovie};

use crate::acquisition_routes::movie::MovieSchedule;
use crate::acquisition_routes::view::{LastSearchOutcomeView, ReleaseGateView, SearchTierView};
use crate::library_ref::LibraryRefView;
use crate::library_state::LibraryStateView;

/// Read view of a tracked movie.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MovieView {
    /// Surrogate primary key.
    pub id: i64,
    /// TMDB identifier.
    pub tmdb_id: u32,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<String>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Runtime in whole minutes, when known.
    pub runtime_minutes: Option<u16>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// TMDB genre names.
    pub genres: Vec<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<String>,
    /// Whether the search loop includes this movie.
    pub monitored: bool,
    /// When cider stopped watching the movie on its own because a grab's import
    /// brought it to its quality profile's cutoff (RFC3339), while that is why
    /// it is unmonitored; `null` for a monitored movie, one cider never
    /// unmonitored, one monitored again since, and one unmonitored before this
    /// was recorded. `null` on the add response.
    #[schema(required = true)]
    pub auto_unmonitored_at: Option<String>,
    /// Root folder the movie's files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Theatrical release date (RFC3339), when known.
    pub in_cinemas_at: Option<String>,
    /// Digital release date (RFC3339), when known.
    pub digital_release_at: Option<String>,
    /// Physical release date (RFC3339), when known.
    pub physical_release_at: Option<String>,
    /// When the movie was added (RFC3339).
    pub added_at: String,
    /// Last search-loop run (RFC3339), when ever.
    pub last_search_at: Option<String>,
    /// When the automatic search next tries the movie (RFC3339), as its
    /// acquisition read gives it; `null` unless it is monitored and missing,
    /// or sought for a better copy with no grab open.
    #[schema(required = true)]
    pub next_search_at: Option<String>,
    /// How often the automatic search tries the movie; `null` when
    /// `next_search_at` is.
    #[schema(required = true)]
    pub search_tier: Option<SearchTierView>,
    /// Whether the automatic search seeks a copy the movie's quality profile
    /// ranks above the file it holds, also while one downloads, as its
    /// acquisition read says; `false` on the add response and in the calendar.
    pub seeks_better_copy: bool,
    /// The release the automatic search waits for while the movie is not out
    /// yet; `null` once it is.
    #[schema(required = true)]
    pub release_gate: Option<ReleaseGateView>,
    /// Since when the movie, while its state is missing, is out in cinemas
    /// alone (RFC3339); `null` otherwise.
    #[schema(required = true)]
    pub only_in_cinemas_since: Option<String>,
    /// How the movie's last search ended; `null` when none is recorded, on the
    /// add response and in the calendar.
    #[schema(required = true)]
    pub last_outcome: Option<LastSearchOutcomeView>,
    /// When the movie last gained a file — the most recent imported-file time
    /// (RFC3339) — or `null` when it has no files.
    pub last_imported_at: Option<String>,
    /// Total on-disk size of the movie's files in bytes, or `null` when it has
    /// no files.
    pub size_bytes: Option<u64>,
    /// Quality tier of the movie's largest file (same discriminant shape as
    /// `MovieFileView::quality`), or `null` when it has no files.
    pub quality: Option<String>,
    /// The unified library state: `downloading > missing > upcoming >
    /// available`, computed by the handler from file presence, the in-flight-grab
    /// overlay, and the release gate. Distinct from `monitored` (an
    /// orthogonal wire flag).
    pub state: LibraryStateView,
}

impl MovieView {
    // The two constructors funnel through here so the derived timestamp's two sources name the value at the call site rather than defaulting silently.
    fn build(
        movie: Movie,
        last_imported_at: Option<Timestamp>,
        size_bytes: Option<u64>,
        quality: Option<String>,
        state: LibraryStateView,
        searches: Searches,
        now: Timestamp,
    ) -> Self {
        let Searches {
            auto_unmonitored_at,
            schedule:
                MovieSchedule {
                    next_search,
                    seeks_better_copy,
                },
            last_outcome,
        } = searches;
        let release_gate = ReleaseGateView::of(&movie, now);
        let only_in_cinemas_since = match state {
            LibraryStateView::Missing => movie.release_dates().only_in_cinemas_since(now),
            LibraryStateView::Available
            | LibraryStateView::Downloading
            | LibraryStateView::Upcoming => None,
        };
        Self {
            id: movie.id,
            tmdb_id: movie.tmdb_id.get(),
            imdb_id: movie.imdb_id.map(|id| id.as_str().to_owned()),
            title: movie.title,
            original_title: movie.original_title,
            year: movie.year,
            runtime_minutes: movie.runtime_minutes,
            overview: movie.overview,
            genres: movie.genres,
            poster_url: movie.poster_url.map(|u| u.to_string()),
            backdrop_url: movie.backdrop_url.map(|u| u.to_string()),
            monitored: movie.monitored,
            auto_unmonitored_at: auto_unmonitored_at.map(rfc3339::print),
            root_folder_id: movie.root_folder_id,
            quality_profile_id: movie.quality_profile_id,
            in_cinemas_at: movie.in_cinemas_at.map(rfc3339::print),
            digital_release_at: movie.digital_release_at.map(rfc3339::print),
            physical_release_at: movie.physical_release_at.map(rfc3339::print),
            added_at: rfc3339::print(movie.added_at),
            last_search_at: movie.last_search_at.map(rfc3339::print),
            next_search_at: next_search.map(|next| rfc3339::print(next.at)),
            search_tier: next_search.map(|next| next.tier.into()),
            seeks_better_copy,
            release_gate,
            only_in_cinemas_since: only_in_cinemas_since.map(rfc3339::print),
            last_outcome: last_outcome.map(LastSearchOutcomeView::from),
            last_imported_at: last_imported_at.map(rfc3339::print),
            size_bytes,
            quality,
            state,
        }
    }

    /// Project a read's [`TrackedMovie`] onto the wire view with its computed
    /// [`LibraryStateView`] and what its `searches` read, at `now`.
    pub(crate) fn from_tracked(
        tracked: TrackedMovie,
        state: LibraryStateView,
        searches: Searches,
        now: Timestamp,
    ) -> Self {
        Self::build(
            tracked.movie,
            tracked.last_imported_at,
            tracked.total_size_bytes,
            tracked.quality.map(|tier| tier.as_str().to_owned()),
            state,
            searches,
            now,
        )
    }

    /// Project a bare [`Movie`] (the add response) onto the wire view with
    /// `state` at `now`; the last-import time and every search fact are `null`.
    pub(crate) fn from_movie(movie: Movie, state: LibraryStateView, now: Timestamp) -> Self {
        Self::build(movie, None, None, None, state, Searches::default(), now)
    }
}

/// Read view of an imported file backing a movie.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MovieFileView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning movie.
    pub movie_id: i64,
    /// Absolute path of the imported file.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Quality tier the import resolved to.
    pub quality: String,
    /// When the file was imported (RFC3339).
    pub added_at: String,
}

impl From<MovieFile> for MovieFileView {
    fn from(file: MovieFile) -> Self {
        Self {
            id: file.id,
            movie_id: file.movie_id,
            path: file.path,
            size_bytes: file.size_bytes,
            quality: file.quality.as_str().to_owned(),
            added_at: rfc3339::print(file.added_at),
        }
    }
}

/// Read view of one movie-history row.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MovieHistoryView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning movie.
    pub movie_id: i64,
    /// What happened (`grabbed`, `imported`, `upgraded`, `failed`, `deleted`).
    pub event: String,
    /// Free-form human detail, when present.
    pub detail: Option<String>,
    /// When the event occurred (RFC3339).
    pub created_at: String,
}

impl From<MovieHistory> for MovieHistoryView {
    fn from(history: MovieHistory) -> Self {
        Self {
            id: history.id,
            movie_id: history.movie_id,
            event: history.event.as_str().to_owned(),
            detail: history.detail,
            created_at: rfc3339::print(history.created_at),
        }
    }
}

/// Read view of a metadata search candidate.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MovieCandidateView {
    /// TMDB identifier of this candidate.
    pub tmdb_id: u32,
    /// Display title.
    pub title: String,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Short synopsis, when present.
    pub overview: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// The library's movie of this TMDB id; `null` when it has none.
    #[schema(required = true)]
    pub library: Option<LibraryRefView>,
}

impl MovieCandidateView {
    pub(crate) fn new(candidate: MovieCandidate, library: Option<LibraryRefView>) -> Self {
        Self {
            tmdb_id: candidate.tmdb_id.get(),
            title: candidate.title,
            year: candidate.year,
            overview: candidate.overview,
            poster_url: candidate.poster_url.map(|u| u.to_string()),
            library,
        }
    }
}

/// Read view of a full metadata detail record.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MovieDetailView {
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Runtime in whole minutes, when known.
    pub runtime_minutes: Option<u16>,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<String>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// TMDB genre names.
    pub genres: Vec<String>,
    /// Theatrical release date (RFC3339), when known.
    pub in_cinemas_at: Option<String>,
    /// Digital release date (RFC3339), when known.
    pub digital_release_at: Option<String>,
    /// Physical release date (RFC3339), when known.
    pub physical_release_at: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<String>,
    /// ISO 639-1 original-language code, when known.
    pub language: Option<String>,
}

impl From<MovieDetail> for MovieDetailView {
    fn from(detail: MovieDetail) -> Self {
        Self {
            title: detail.title,
            original_title: detail.original_title,
            year: detail.year,
            runtime_minutes: detail.runtime_minutes,
            imdb_id: detail.imdb_id.map(|id| id.as_str().to_owned()),
            overview: detail.overview,
            genres: detail.genres,
            in_cinemas_at: detail.in_cinemas_at.map(rfc3339::print),
            digital_release_at: detail.digital_release_at.map(rfc3339::print),
            physical_release_at: detail.physical_release_at.map(rfc3339::print),
            poster_url: detail.poster_url.map(|u| u.to_string()),
            backdrop_url: detail.backdrop_url.map(|u| u.to_string()),
            language: detail.language,
        }
    }
}

/// What a movie's reads say about its searches, for its view.
#[derive(Debug, Default)]
pub(crate) struct Searches {
    /// When cider unmonitored it on its own, while that is why it is unmonitored.
    pub auto_unmonitored_at: Option<Timestamp>,
    /// What its acquisition read says of its automatic search.
    pub schedule: MovieSchedule,
    /// How its last search ended.
    pub last_outcome: Option<StoredSearchOutcome>,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::panic)]
    use super::{MovieView, Searches};
    use crate::acquisition_routes::movie::MovieSchedule;
    use crate::acquisition_routes::view::{AwaitedReleaseView, ReleaseGateView, SearchTierView};
    use crate::library_state::LibraryStateView;
    use cider_core::{ImdbId, Movie, NextSearch, QualityTier, SearchTier, TmdbId};
    use cider_storage::TrackedMovie;
    use cider_storage::test_util::at;
    use jiff::Timestamp;

    fn movie() -> Movie {
        Movie {
            id: 7,
            tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
            imdb_id: Some(ImdbId::try_from("tt0137523").expect("imdb")),
            title: "Fight Club".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(1999),
            runtime_minutes: Some(139),
            overview: None,
            genres: vec!["Drama".to_owned()],
            poster_url: Some(url::Url::parse("https://img.example/p.jpg").expect("url")),
            backdrop_url: None,
            monitored: true,
            root_folder_id: 1,
            quality_profile_id: 2,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: Timestamp::from_second(1_000).expect("ts"),
            last_search_at: None,
        }
    }

    #[test]
    fn movie_view_projects_newtypes_and_urls_to_scalars() {
        let view = MovieView::from_movie(movie(), LibraryStateView::Missing, at(2_000));
        assert_eq!(550, view.tmdb_id);
        assert_eq!(LibraryStateView::Missing, view.state);
        assert_eq!(Some("tt0137523".to_owned()), view.imdb_id);
        assert_eq!(
            Some("https://img.example/p.jpg".to_owned()),
            view.poster_url
        );
        assert_eq!("1970-01-01T00:16:40+00:00", view.added_at);
        // The `from_movie` (write) path carries no file aggregates and no note.
        assert_eq!(None, view.size_bytes);
        assert_eq!(None, view.quality);
        assert_eq!(None, view.auto_unmonitored_at);
        assert_eq!(None, view.last_outcome);
    }

    #[test]
    fn a_movie_not_out_yet_names_its_first_release() {
        let dated = Movie {
            in_cinemas_at: Some(at(5_000)),
            digital_release_at: Some(at(9_000)),
            ..movie()
        };

        let waiting = MovieView::from_movie(dated.clone(), LibraryStateView::Upcoming, at(2_000));
        let undated = MovieView::from_movie(movie(), LibraryStateView::Upcoming, at(2_000));
        let open = MovieView::from_movie(dated, LibraryStateView::Missing, at(6_000));

        assert_eq!(
            (
                Some(ReleaseGateView {
                    release: Some(AwaitedReleaseView::Cinema),
                    opens_at: Some("1970-01-01T01:23:20+00:00".to_owned()),
                }),
                Some(ReleaseGateView {
                    release: None,
                    opens_at: None,
                }),
                None,
            ),
            (
                waiting.release_gate,
                undated.release_gate,
                open.release_gate
            ),
            "the gate names its release and date, has neither while undated, and is gone once open",
        );
    }

    #[test]
    fn a_tracked_movies_quality_is_served_as_its_tier_word() {
        let tracked = TrackedMovie {
            movie: movie(),
            last_imported_at: Some(at(1_500)),
            total_size_bytes: Some(8_000_000_000),
            quality: Some(QualityTier::WebDl1080p),
        };

        let view = MovieView::from_tracked(
            tracked,
            LibraryStateView::Available,
            Searches::default(),
            at(2_000),
        );

        assert_eq!(Some("WebDl1080p".to_owned()), view.quality);
    }

    #[test]
    fn a_held_movie_sought_for_a_better_copy_says_so_with_its_next_search() {
        let tracked = TrackedMovie {
            movie: movie(),
            last_imported_at: Some(at(1_500)),
            total_size_bytes: Some(8_000_000_000),
            quality: Some(QualityTier::BluRay1080p),
        };
        let searches = Searches {
            schedule: MovieSchedule {
                next_search: Some(NextSearch {
                    at: at(90_000),
                    tier: SearchTier::Daily,
                }),
                seeks_better_copy: true,
            },
            ..Searches::default()
        };

        let view =
            MovieView::from_tracked(tracked, LibraryStateView::Available, searches, at(2_000));

        assert_eq!(
            (
                true,
                Some("1970-01-02T01:00:00+00:00".to_owned()),
                Some(SearchTierView::Daily),
            ),
            (
                view.seeks_better_copy,
                view.next_search_at,
                view.search_tier
            ),
        );
    }
}
