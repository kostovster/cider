//! Wire views of `GET /api/calendar`.

use std::sync::Arc;

use cider_common::rfc3339;
use cider_core::{MovieRelease, SearchOpening};
use jiff::Timestamp;
use serde::Serialize;
use utoipa::ToSchema;

use crate::acquisition_routes::view::AwaitedReleaseView;
use crate::calendar_routes::items::{AlbumDay, CalendarItem, Downloading, MovieDay};
use crate::library_state::LibraryStateView;
use crate::movie_routes::view::{MovieView, Searches};
use crate::music_routes::view;
use crate::series_routes::view::CalendarEntryView;

/// One release on the calendar.
#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CalendarItemView {
    Episode(CalendarEntryView),
    Movie(CalendarMovieView),
    Album(CalendarAlbumView),
}

impl CalendarItemView {
    pub(crate) fn new(item: CalendarItem, downloading: &Downloading, now: Timestamp) -> Self {
        let is_downloading = downloading.holds(&item);
        match item {
            CalendarItem::Episode(entry) => {
                Self::Episode(CalendarEntryView::new(*entry, is_downloading, now))
            }
            CalendarItem::Movie(day) => {
                Self::Movie(CalendarMovieView::new(day, is_downloading, now))
            }
            CalendarItem::Album(AlbumDay { release, facets }) => Self::Album(CalendarAlbumView {
                state: view::album_library_state(&release.album, facets, is_downloading, now)
                    .into(),
                id: release.album.id,
                title: release.album.title,
                release_type: release.album.release_type.as_str().to_owned(),
                cover_art_url: release.album.cover_art_url,
                monitored: release.album.monitored,
                artist_id: release.album.artist_id,
                artist_name: release.artist_name,
                date: rfc3339::print(release.released_at),
                track_count: facets.total,
            }),
        }
    }
}

/// A movie's cinema release or its first home release.
#[derive(Debug, Serialize, ToSchema)]
pub struct CalendarMovieView {
    /// The movie. Its `best_quality_reached` is `false`, and its
    /// `next_search_at` and `search_tier` are `null`.
    pub movie: MovieView,
    /// The release that comes out.
    pub release: CalendarReleaseView,
    /// The day it comes out (RFC3339).
    pub date: String,
    /// When cider's search for the movie opens; `null` once cider holds the
    /// movie's file, as it searches no further.
    #[schema(required = true)]
    pub search: Option<SearchOpeningView>,
}

impl CalendarMovieView {
    fn new(day: MovieDay, is_downloading: bool, now: Timestamp) -> Self {
        let opening = day.search_opening(now);
        let has_file = day.has_file();
        let tracked = Arc::unwrap_or_clone(day.movie);
        let state = cider_core::movie_state(
            has_file,
            is_downloading,
            matches!(opening, Some(SearchOpening::Open)),
        );
        Self {
            movie: MovieView::from_tracked(tracked, state.into(), Searches::default(), now),
            release: day.day.release.into(),
            date: rfc3339::print(day.day.at),
            search: opening.map(Into::into),
        }
    }
}

/// A release a movie comes out with on a day of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CalendarReleaseView {
    /// Its cinema release.
    Cinema,
    /// Its digital release.
    Digital,
    /// Its physical (disc) release.
    Physical,
    /// Its digital and physical releases, out on the same day.
    DigitalAndPhysical,
}

impl From<MovieRelease> for CalendarReleaseView {
    fn from(release: MovieRelease) -> Self {
        match release {
            MovieRelease::Cinema => Self::Cinema,
            MovieRelease::Digital => Self::Digital,
            MovieRelease::Physical => Self::Physical,
            MovieRelease::DigitalAndPhysical => Self::DigitalAndPhysical,
        }
    }
}

/// When cider's search for a movie opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SearchOpeningView {
    /// The movie's first release has come out: cider searches for it while it
    /// is monitored.
    Open,
    /// The search opens when `release`, the movie's first, comes out.
    On {
        /// The release that opens it.
        release: AwaitedReleaseView,
        /// When (RFC3339).
        at: String,
    },
    /// No release date of the movie is known yet.
    Undated,
}

impl From<SearchOpening> for SearchOpeningView {
    fn from(opening: SearchOpening) -> Self {
        match opening {
            SearchOpening::Open => Self::Open,
            SearchOpening::On(date) => Self::On {
                release: date.release.into(),
                at: rfc3339::print(date.at),
            },
            SearchOpening::Undated => Self::Undated,
        }
    }
}

/// An album's release.
#[derive(Debug, Serialize, ToSchema)]
pub struct CalendarAlbumView {
    /// The album's id.
    pub id: i64,
    /// Its title.
    pub title: String,
    /// Its release type (`Album`, `Ep`, `Single`, `Compilation`, `Live`,
    /// `Soundtrack`, `Other`).
    pub release_type: String,
    /// Its Cover Art Archive front-cover URL, when known.
    pub cover_art_url: Option<String>,
    /// Whether the search loop includes it.
    pub monitored: bool,
    /// Its artist's id.
    pub artist_id: i64,
    /// Its artist's name.
    pub artist_name: String,
    /// The day it releases (RFC3339).
    pub date: String,
    /// Its tracks, an optional one (not on the standard edition) not counted
    /// unless every track is one.
    pub track_count: u32,
    /// Its library state.
    pub state: LibraryStateView,
}
