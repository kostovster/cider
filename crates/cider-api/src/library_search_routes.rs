//! `GET /api/library/search` — the library's own titles by a typed name.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, NameMatch, NameQuery};
use cider_search::AdapterCache;
use cider_storage::{LibraryTitleKind, MovieFilter, SeriesFilter, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::config_routes::time;
use crate::library_state::{downloading_targets, in_flight_handles};
use crate::movie_routes::error::map_import_error;
use crate::movie_routes::view::MovieView;
use crate::movie_routes::{self, MovieLibrary};
use crate::music_routes::view::{AlbumListItemView, ArtistView};
use crate::music_routes::{self, ArtistLibrary};
use crate::series_routes::view::SeriesView;
use crate::series_routes::{self, SeriesLibrary};
use crate::ws::EventHub;

const HITS_PER_KIND: usize = 6;

/// Query parameters for `GET /api/library/search`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LibrarySearchParams {
    /// The name, or part of it, to look for. Accents, case, punctuation and
    /// apostrophes never count.
    pub q: String,
}

/// How well a title's name matches the words searched for, the best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NameMatchView {
    /// The words are its title, its original title, or an album's title and
    /// artist together.
    Exact,
    /// Its title starts with the words, a leading "The" aside.
    Starts,
    /// Each word stands in its names.
    Words,
}

impl From<NameMatch> for NameMatchView {
    fn from(matched: NameMatch) -> Self {
        match matched {
            NameMatch::Exact => Self::Exact,
            NameMatch::Starts => Self::Starts,
            NameMatch::Words => Self::Words,
        }
    }
}

/// A library title, served as its own list serves it.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LibraryTitleView {
    Movie(MovieView),
    Series(SeriesView),
    Artist(ArtistView),
    Album(AlbumListItemView),
}

/// One title the library has under the words searched for.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct LibraryHitView {
    /// How well its name matches.
    pub r#match: NameMatchView,
    /// Whether something of it is on disk, as its list counts it.
    pub held: bool,
    pub title: LibraryTitleView,
}

/// `GET /api/library/search` — the library's titles whose name matches `q`.
///
/// At most six movies, six series, six artists and six albums, the best match
/// first; among equal ones movies, series, artists, then albums, those with
/// something on disk first, then by name. Blank words match nothing, and a
/// library that is switched off adds nothing.
#[utoipa::path(
    get,
    path = "/api/library/search",
    tag = "library",
    params(LibrarySearchParams),
    responses((status = 200, description = "The matching titles", body = [LibraryHitView])),
    security(("api_key" = []))
)]
pub async fn search_library(
    State(movies): State<Option<Arc<dyn MovieLibrary>>>,
    State(series): State<Option<Arc<dyn SeriesLibrary>>>,
    State(artists): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<AdapterCache>,
    params: AppQuery<LibrarySearchParams>,
) -> Result<Json<Vec<LibraryHitView>>, CiderError> {
    let Some(query) = NameQuery::parse(&params.into_inner().q) else {
        return Ok(Json(Vec::new()));
    };
    let shelves = [
        movies.as_ref().map(|_library| Shelf::Movies),
        series.as_deref().map(Shelf::Series),
        artists.as_deref().map(Shelf::Artists),
        artists.as_ref().map(|_library| Shelf::Albums),
    ];
    let mut best = Vec::new();
    for shelf in shelves.into_iter().flatten() {
        let hits = best_hits(&storage, shelf.kind(), &query).await?;
        if !hits.is_empty() {
            best.push((shelf, hits));
        }
    }
    if best.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let handles = in_flight_handles(&storage, &clients, &hub).await;
    let downloading = Downloading {
        targets: downloading_targets(&storage, &handles).await?,
        handles,
    };
    let now = time::now_whole_second();
    let mut found = Vec::new();
    for (shelf, hits) in best {
        let ids = hits.iter().map(|hit| hit.id).collect();
        let mut titles = shelf.views(&storage, ids, &downloading, now).await?;
        found.extend(
            hits.into_iter()
                .filter_map(|hit| titles.remove(&hit.id).map(|title| (hit, title))),
        );
    }
    found.sort_by(|(a, _), (b, _)| a.order().cmp(&b.order()));
    Ok(Json(
        found
            .into_iter()
            .map(|(hit, title)| LibraryHitView {
                r#match: hit.matched.into(),
                held: hit.held,
                title,
            })
            .collect(),
    ))
}

struct Hit {
    kind: LibraryTitleKind,
    id: i64,
    matched: NameMatch,
    held: bool,
    folded_title: String,
}

impl Hit {
    fn order(&self) -> impl Ord + use<'_> {
        (
            self.matched,
            self.kind,
            !self.held,
            self.folded_title.as_str(),
            self.id,
        )
    }
}

async fn best_hits(
    storage: &Storage,
    kind: LibraryTitleKind,
    query: &NameQuery,
) -> Result<Vec<Hit>, CiderError> {
    let titles = storage.library_titles();
    let mut hits: Vec<Hit> = titles
        .names(kind)
        .await?
        .into_iter()
        .filter_map(|title| {
            query.rank(&title.name).map(|matched| Hit {
                kind,
                id: title.id,
                matched,
                held: false,
                folded_title: title.name.folded_title().to_owned(),
            })
        })
        .collect();
    // A name matching no better than others is served only when too few match
    // better, so what is on disk is read for the ones that can be served.
    hits.sort_by_key(|hit| hit.matched);
    if let Some(last) = hits.get(HITS_PER_KIND - 1).map(|hit| hit.matched) {
        hits.retain(|hit| hit.matched <= last);
    }
    let ids: Vec<i64> = hits.iter().map(|hit| hit.id).collect();
    let held = titles.held(kind, &ids).await?;
    for hit in &mut hits {
        hit.held = held.contains(&hit.id);
    }
    hits.sort_by(|a, b| a.order().cmp(&b.order()));
    hits.truncate(HITS_PER_KIND);
    Ok(hits)
}

struct Downloading {
    handles: HashMap<String, f32>,
    targets: HashSet<(GrabTargetKind, i64)>,
}

// One of the library's lists, with the library its views need when it is switched on.
enum Shelf<'library> {
    Movies,
    Series(&'library dyn SeriesLibrary),
    Artists(&'library dyn ArtistLibrary),
    Albums,
}

impl Shelf<'_> {
    const fn kind(&self) -> LibraryTitleKind {
        match self {
            Self::Movies => LibraryTitleKind::Movie,
            Self::Series(_) => LibraryTitleKind::Series,
            Self::Artists(_) => LibraryTitleKind::Artist,
            Self::Albums => LibraryTitleKind::Album,
        }
    }

    async fn views(
        &self,
        storage: &Storage,
        ids: Vec<i64>,
        downloading: &Downloading,
        now: Timestamp,
    ) -> Result<HashMap<i64, LibraryTitleView>, CiderError> {
        match self {
            Self::Movies => {
                let filter = MovieFilter {
                    ids: Some(ids),
                    ..MovieFilter::default()
                };
                let movies = storage.movies().list(&filter).await?;
                let views =
                    movie_routes::handlers::movie_views(storage, movies, &downloading.targets, now)
                        .await?;
                Ok(by_id(views, |view| view.id, LibraryTitleView::Movie))
            }
            Self::Series(library) => {
                let filter = SeriesFilter {
                    ids: Some(ids),
                    ..SeriesFilter::default()
                };
                let series = library.list(&filter).await.map_err(map_import_error)?;
                let views = series_routes::handlers::series_views(
                    storage,
                    series,
                    &downloading.handles,
                    &downloading.targets,
                    now,
                )
                .await?;
                Ok(by_id(views, |view| view.id, LibraryTitleView::Series))
            }
            Self::Artists(library) => {
                let artists = storage.artists().by_ids(&ids).await?;
                let (downloading_artists, downloading_albums) =
                    music_routes::handlers::music_targets(storage, &downloading.targets).await?;
                let views = music_routes::handlers::artist_views(
                    storage,
                    *library,
                    artists,
                    &downloading_artists,
                    &downloading_albums,
                    now,
                )
                .await?;
                Ok(by_id(views, |view| view.id, LibraryTitleView::Artist))
            }
            Self::Albums => {
                let albums = storage.albums().list_with_artist(&ids).await?;
                let (_, downloading_albums) =
                    music_routes::handlers::music_targets(storage, &downloading.targets).await?;
                let views =
                    music_routes::handlers::album_views(storage, albums, &downloading_albums, now)
                        .await?;
                Ok(by_id(views, |view| view.id, LibraryTitleView::Album))
            }
        }
    }
}

fn by_id<V, I, T>(views: Vec<V>, id: I, title: T) -> HashMap<i64, LibraryTitleView>
where
    I: Fn(&V) -> i64,
    T: Fn(V) -> LibraryTitleView,
{
    views
        .into_iter()
        .map(|view| (id(&view), title(view)))
        .collect()
}
