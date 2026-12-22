//! What the calendar lists in a window: episodes airing, the cinema and first
//! home release of each movie, and albums releasing.

use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::sync::Arc;

use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, ReleaseDate, SearchOpening};
use cider_storage::{AlbumRelease, AlbumTrackFacets};
use cider_storage::{MovieFilter, Storage, TrackedMovie};
use jiff::Timestamp;

use crate::library_state;
use crate::movie_routes::error;
use crate::series_routes::port::{CalendarEntry, SeriesLibrary};
use crate::ws::EventHub;

/// One release on the calendar.
pub enum CalendarItem {
    Episode(Box<CalendarEntry>),
    Movie(MovieDay),
    Album(AlbumDay),
}

impl CalendarItem {
    fn date(&self) -> Option<Timestamp> {
        match self {
            Self::Episode(entry) => entry.episode.aired_at,
            Self::Movie(movie) => Some(movie.day.at),
            Self::Album(album) => Some(album.release.released_at),
        }
    }
}

/// A movie's cinema or first home release.
pub struct MovieDay {
    pub movie: Arc<TrackedMovie>,
    pub day: ReleaseDate,
}

impl MovieDay {
    /// When the movie's search opens, as of `now`; `None` once cider holds its
    /// file and searches for it no more.
    pub fn search_opening(&self, now: Timestamp) -> Option<SearchOpening> {
        let movie = &self.movie.movie;
        (!self.has_file()).then(|| movie.release_dates().opening(now))
    }

    /// Whether cider holds a file of the movie.
    pub fn has_file(&self) -> bool {
        holds_file(&self.movie)
    }
}

fn holds_file(movie: &TrackedMovie) -> bool {
    movie.last_imported_at.is_some()
}

pub struct AlbumDay {
    pub release: AlbumRelease,
    pub facets: AlbumTrackFacets,
}

/// Which of a window's releases download now.
pub struct Downloading {
    titles: HashSet<(GrabTargetKind, i64)>,
    episodes: HashSet<i64>,
}

impl Downloading {
    /// As the download clients were last read.
    ///
    /// # Errors
    /// [`CiderError`] on a storage failure.
    pub async fn among(
        items: &[CalendarItem],
        storage: &Storage,
        hub: &EventHub,
    ) -> Result<Self, CiderError> {
        let handles = library_state::in_flight_handles(storage, hub).await?;
        let titles = library_state::downloading_targets(storage, &handles).await?;
        let series: BTreeSet<i64> = items
            .iter()
            .filter_map(|item| match item {
                CalendarItem::Episode(entry) => Some(entry.series.id),
                CalendarItem::Movie(_) | CalendarItem::Album(_) => None,
            })
            .collect();
        let series: Vec<i64> = series.into_iter().collect();
        let episodes =
            library_state::downloading_episodes(storage, &handles, &titles, &series).await?;
        Ok(Self { titles, episodes })
    }

    /// Whether `item` is among them.
    pub fn holds(&self, item: &CalendarItem) -> bool {
        match item {
            CalendarItem::Episode(entry) => self.episodes.contains(&entry.episode.id),
            CalendarItem::Movie(day) => self
                .titles
                .contains(&(GrabTargetKind::Movie, day.movie.movie.id)),
            CalendarItem::Album(day) => self
                .titles
                .contains(&(GrabTargetKind::Album, day.release.album.id)),
        }
    }
}

/// The releases in `window`, ordered by date; when `monitored_only`, monitored
/// titles and the ones holding a file only. Episodes are listed only while the
/// series library is wired.
///
/// # Errors
/// [`CiderError`] on a storage or series-library read failure.
pub async fn in_window(
    storage: &Storage,
    library: Option<&dyn SeriesLibrary>,
    window: Range<Timestamp>,
    monitored_only: bool,
) -> Result<Vec<CalendarItem>, CiderError> {
    let episodes = match library {
        Some(library) => library
            .calendar(window.start, window.end, monitored_only)
            .await
            .map_err(error::map_import_error)?,
        None => Vec::new(),
    };
    let movies = storage
        .movies()
        .list(&MovieFilter {
            released_within: Some(window.clone()),
            ..MovieFilter::default()
        })
        .await?
        .into_iter()
        .filter(|movie| !monitored_only || movie.movie.monitored || holds_file(movie));
    let albums = album_days(storage, &window)
        .await?
        .into_iter()
        .filter(|album| !monitored_only || album.release.album.monitored || 0 < album.facets.have);
    let window = &window;
    let items = episodes
        .into_iter()
        .map(|entry| CalendarItem::Episode(Box::new(entry)))
        .chain(movies.map(Arc::new).flat_map(|movie| {
            movie
                .movie
                .release_dates()
                .days()
                .filter(move |day| window.contains(&day.at))
                .map(move |day| {
                    CalendarItem::Movie(MovieDay {
                        movie: Arc::clone(&movie),
                        day,
                    })
                })
        }));
    let items = items.chain(albums.map(CalendarItem::Album));
    let mut items: Vec<CalendarItem> = items.collect();
    items.sort_by_key(CalendarItem::date);
    Ok(items)
}

async fn album_days(
    storage: &Storage,
    window: &Range<Timestamp>,
) -> Result<Vec<AlbumDay>, CiderError> {
    let albums = storage.albums();
    let releases = albums.releases_between(window.start, window.end).await?;
    let ids: Vec<i64> = releases.iter().map(|release| release.album.id).collect();
    let facets = albums.list_track_facets_for_albums(&ids).await?;
    Ok(releases
        .into_iter()
        .map(|release| AlbumDay {
            facets: facets.get(&release.album.id).copied().unwrap_or_default(),
            release,
        })
        .collect())
}
