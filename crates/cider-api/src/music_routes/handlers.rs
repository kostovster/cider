//! `/api/artists` + `/api/metadata-profiles` — the music-library REST surface.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::{
    Album, Artist, GrabTargetKind, LibraryState, MbId, MediaType, MetadataProfile, MonitoredChild,
    ReleaseType,
};
use cider_search::ReleaseSearchView;
use cider_storage::{ActivitySubjectKind, AlbumWithArtist, NewMetadataProfile, Storage};
use jiff::Timestamp;

use crate::acquisition_routes::view::LastSearchOutcomeView;
use crate::config_routes::time;
use crate::file_delete::DeleteTitleParams;
use crate::grab;
use crate::library_ref;
use crate::library_state::{downloading_targets, in_flight_handles};
use crate::movie_routes::error::map_import_error;
use crate::music_routes::port::{AlbumAddition, ArtistLibrary, TrackWantOutcome};
use crate::music_routes::shelf::{self, ShelvedAlbum};
use crate::music_routes::view::album_library_state;
use crate::search_missing;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

use crate::music_routes::request::{
    AddArtistAlbumRequest, AddArtistRequest, AlbumListParams, AlbumLookupParams, ArtistListParams,
    ArtistLookupParams, GetStudioAlbumsRequest, GrabAlbumRequest, MetadataProfileRequest,
    SetAlbumMonitoredRequest, SetTrackMonitoredRequest, UpdateArtistRequest,
};
use crate::music_routes::view::{
    AlbumCandidateView, AlbumDetailView, AlbumListItemView, AlbumNotes, AlbumRescanView, AlbumView,
    ArtistCandidateView, ArtistDetailView, ArtistView, MetadataProfileView, MissingAlbumView,
    StudioAlbumsView, TrackHistoryView,
};

/// `POST /api/artists/{id}/albums/{album_id}/grab` acknowledgement: the
/// client-side handle id of the enqueued release, when the client reported one.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct GrabAck {
    /// Client-side handle id (a qBittorrent info-hash, a SABnzbd `nzo_id`, an
    /// NZBGet `<NZBID>:<digest>` or a Soulseek batch id), or `null` when the client reported none.
    pub external_id: Option<String>,
}

/// The ids of the three first seeded metadata profiles (Standard / None /
/// Compilations). They may be edited but not deleted.
pub const SEEDED_PROFILE_IDS: [i64; 3] = [1, 2, 3];

/// Whether `profile` is seeded: one of the first three seeds, or the default.
/// A seeded profile may be edited but not deleted, and its kind is fixed.
#[must_use]
pub fn is_seeded_profile(profile: &MetadataProfile) -> bool {
    SEEDED_PROFILE_IDS.contains(&profile.id) || profile.is_default
}

/// The reason every music surface refuses while no music-metadata provider is
/// configured, naming the setting that enables it.
pub const MUSIC_DISABLED: &str =
    "music library disabled: set a MusicBrainz contact email in Settings → Media servers";

// The artists and the albums downloading; both degrade to empty when the queue source is unavailable.
pub(crate) async fn downloading_music(
    storage: &Storage,
    clients: &cider_search::AdapterCache,
    hub: &EventHub,
) -> Result<(HashSet<i64>, HashSet<i64>), CiderError> {
    let handles = in_flight_handles(storage, clients, hub).await;
    music_targets(storage, &downloading_targets(storage, &handles).await?).await
}

/// The artists, then the albums, among the in-flight grab `targets`.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub(crate) async fn music_targets(
    storage: &Storage,
    targets: &HashSet<(GrabTargetKind, i64)>,
) -> Result<(HashSet<i64>, HashSet<i64>), CiderError> {
    let album_ids: HashSet<i64> = targets
        .iter()
        .copied()
        .filter(|(kind, _)| *kind == GrabTargetKind::Album)
        .map(|(_, id)| id)
        .collect();
    let id_slice: Vec<i64> = album_ids.iter().copied().collect();
    let artist_ids = storage
        .albums()
        .artists_for(&id_slice)
        .await?
        .into_values()
        .collect();
    Ok((artist_ids, album_ids))
}

async fn album_notes(storage: &Storage, albums: &[Album]) -> Result<AlbumNotes, CiderError> {
    let ids: Vec<i64> = albums.iter().map(|album| album.id).collect();
    let unmonitored: Vec<i64> = albums
        .iter()
        .filter(|album| !album.monitored)
        .map(|album| album.id)
        .collect();
    Ok(AlbumNotes {
        auto_unmonitored_at: storage
            .activity_events()
            .auto_unmonitored_at(ActivitySubjectKind::Album, &unmonitored)
            .await?,
        edition_judged_at: storage.albums().edition_judged_at(&ids).await?,
    })
}

/// Resolve the optional [`ArtistLibrary`] port, or a `503` when it is unwired.
/// The port is `None` exactly when no music-metadata provider is configured.
pub(crate) fn require(
    library: Option<Arc<dyn ArtistLibrary>>,
) -> Result<Arc<dyn ArtistLibrary>, CiderError> {
    library.ok_or(CiderError::Unavailable(MUSIC_DISABLED))
}

// The one artist-image rule the artists list and the artist page share: the
// enrichment portrait when one resolved, else the newest album cover from `covers`.
fn with_cover_fallback(mut artist: Artist, covers: &HashMap<i64, String>) -> Artist {
    if artist.image_url.is_none() {
        artist.image_url = covers.get(&artist.id).cloned();
    }
    artist
}

/// `GET /api/artists` — list tracked artists, optionally filtered.
#[utoipa::path(
    get,
    path = "/api/artists",
    tag = "artists",
    params(ArtistListParams),
    responses(
        (status = 200, description = "Tracked artists", body = [ArtistView]),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn list_artists(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    params: AppQuery<ArtistListParams>,
) -> Result<Json<Vec<ArtistView>>, CiderError> {
    let params = params.into_inner();
    let library = require(library)?;
    let filter = params.into();
    let artists = library.list(&filter).await.map_err(map_import_error)?;
    let (downloading_artists, downloading_albums) =
        downloading_music(&storage, &clients, &hub).await?;
    artist_views(
        &storage,
        library.as_ref(),
        artists,
        &downloading_artists,
        &downloading_albums,
        time::now_whole_second(),
    )
    .await
    .map(Json)
}

/// Each of `artists` as the artists list serves it, in their order;
/// `downloading_artists` and `downloading_albums` hold the ids of those a grab
/// is bringing.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub(crate) async fn artist_views(
    storage: &Storage,
    library: &dyn ArtistLibrary,
    artists: Vec<Artist>,
    downloading_artists: &HashSet<i64>,
    downloading_albums: &HashSet<i64>,
    now: Timestamp,
) -> Result<Vec<ArtistView>, CiderError> {
    let ids: Vec<i64> = artists.iter().map(|artist| artist.id).collect();
    let counts = library.album_counts(&ids).await.map_err(map_import_error)?;
    // Portrait enrichment (Wikidata P18) resolves for a minority of artists; the
    // rest fall back to their newest album's cover so the grid is not a sea of
    // placeholders. The real enrichment image, when present, always wins.
    let covers = library
        .album_cover_fallbacks(&ids)
        .await
        .map_err(map_import_error)?;
    let mut shelves: HashMap<i64, Vec<ShelvedAlbum>> = HashMap::new();
    for shelved in shelf::monitored_of(storage, &ids, downloading_albums, now).await? {
        shelves
            .entry(shelved.album.artist_id)
            .or_default()
            .push(shelved);
    }
    Ok(artists
        .into_iter()
        .map(|artist| {
            let shelf = shelves.remove(&artist.id).unwrap_or_default();
            let state = if downloading_artists.contains(&artist.id) {
                LibraryState::Downloading
            } else {
                cider_core::rollup(shelf.iter().map(|shelved| MonitoredChild {
                    state: shelved.state,
                    monitored: shelved.album.monitored,
                }))
            };
            let count = counts.get(&artist.id).copied().unwrap_or_default();
            let missing_albums = shelf
                .iter()
                .filter_map(|shelved| {
                    MissingAlbumView::of(&shelved.album, shelved.facets, shelved.state)
                })
                .collect();
            ArtistView::with_counts(
                with_cover_fallback(artist, &covers),
                count,
                missing_albums,
                state.into(),
            )
        })
        .collect())
}

/// `GET /api/artists/lookup` — search MusicBrainz for artist candidates.
#[utoipa::path(
    get,
    path = "/api/artists/lookup",
    tag = "artists",
    params(ArtistLookupParams),
    responses(
        (status = 200, description = "Metadata candidates", body = [ArtistCandidateView]),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn lookup_artists(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    params: AppQuery<ArtistLookupParams>,
) -> Result<Json<Vec<ArtistCandidateView>>, CiderError> {
    let params = params.into_inner();
    let candidates = require(library)?
        .lookup(&params.query)
        .await
        .map_err(map_import_error)?;
    let ids: Vec<&MbId> = candidates
        .iter()
        .map(|candidate| &candidate.mb_id)
        .collect();
    let held = library_ref::artists(&storage, &ids).await?;
    Ok(Json(
        candidates
            .into_iter()
            .map(|candidate| {
                let library = held.get(&candidate.mb_id).copied();
                ArtistCandidateView::new(candidate, library)
            })
            .collect(),
    ))
}

/// `GET /api/albums/lookup` — search MusicBrainz for album (release-group)
/// candidates, each carrying the artist-credit the add flow resolves the
/// parent artist from.
#[utoipa::path(
    get,
    path = "/api/albums/lookup",
    tag = "artists",
    params(AlbumLookupParams),
    responses(
        (status = 200, description = "Metadata candidates", body = [AlbumCandidateView]),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn lookup_albums(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    params: AppQuery<AlbumLookupParams>,
) -> Result<Json<Vec<AlbumCandidateView>>, CiderError> {
    let params = params.into_inner();
    let candidates = require(library)?
        .lookup_albums(&params.query)
        .await
        .map_err(map_import_error)?;
    let standings = library_ref::albums(&storage, &candidates).await?;
    Ok(Json(
        candidates
            .into_iter()
            .zip(standings)
            .map(|(candidate, standing)| AlbumCandidateView::new(candidate, standing))
            .collect(),
    ))
}

/// `GET /api/artists/{id}` — fetch one artist's full detail.
#[utoipa::path(
    get,
    path = "/api/artists/{id}",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "Artist detail", body = ArtistDetailView),
        (status = 404, description = "No such artist"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn get_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<ArtistDetailView>, CiderError> {
    let library = require(library)?;
    let Some(mut detail) = library.detail(id).await.map_err(map_import_error)? else {
        return Err(CiderError::NotFound);
    };
    let covers = library
        .album_cover_fallbacks(&[id])
        .await
        .map_err(map_import_error)?;
    detail.artist = with_cover_fallback(detail.artist, &covers);
    let (_, downloading_albums) = downloading_music(&storage, &clients, &hub).await?;
    let notes = album_notes(&storage, &detail.albums).await?;
    let new_release_types = new_release_types(&storage, &detail.artist).await?;
    Ok(Json(ArtistDetailView::assemble(
        detail,
        &downloading_albums,
        &notes,
        new_release_types,
        time::now_whole_second(),
    )))
}

async fn new_release_types(
    storage: &Storage,
    artist: &Artist,
) -> Result<Vec<ReleaseType>, CiderError> {
    // The discography re-check walks only the artists MusicBrainz knows.
    if artist.mb_id.is_none() {
        return Ok(Vec::new());
    }
    let profile = storage
        .metadata_profiles()
        .by_id(artist.metadata_profile_id)
        .await?;
    Ok(profile.map_or_else(Vec::new, |profile| profile.allowed_release_types))
}

/// `GET /api/albums/{id}` — fetch one album's full detail (tracks, file
/// roll-up, recent history), with the owning artist resolved from the album.
#[utoipa::path(
    get,
    path = "/api/albums/{id}",
    tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Album detail", body = AlbumDetailView),
        (status = 404, description = "No such album"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn get_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<AlbumDetailView>, CiderError> {
    let Some(detail) = require(library)?
        .album_detail(id)
        .await
        .map_err(map_import_error)?
    else {
        return Err(CiderError::NotFound);
    };
    let (_, downloading_albums) = downloading_music(&storage, &clients, &hub).await?;
    let album_is_downloading = downloading_albums.contains(&id);
    let notes = album_notes(&storage, std::slice::from_ref(&detail.album)).await?;
    Ok(Json(AlbumDetailView::assemble(
        detail,
        album_is_downloading,
        &notes,
        time::now_whole_second(),
    )))
}

/// `DELETE /api/albums/{id}` — remove an album and its tracks / files / history
/// (FKs cascade); the owning artist is untouched.
///
/// With `delete_files=true` the album's files are removed first, only when
/// every one lies in a music root folder (otherwise the delete fails with
/// nothing removed), then the rows. Absent or `false` removes only the rows.
#[utoipa::path(
    delete,
    path = "/api/albums/{id}",
    tag = "albums",
    params(
        ("id" = i64, Path, description = "Album id"),
        DeleteTitleParams
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "A query key other than delete_files"),
        (status = 404, description = "No such album"),
        (status = 409, description = "A file lies outside every reachable root folder; nothing deleted"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn delete_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
    params: AppQuery<DeleteTitleParams>,
) -> Result<StatusCode, CiderError> {
    require(library)?
        .delete_album(id, params.into_inner().delete_files)
        .await
        .map_err(map_import_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/albums/{id}/refresh` — reconcile the album's track files with its
/// folders on disk. Returns the rescan counts.
///
/// Duplicate copies are deleted, and files replaced or moved into the album's
/// folder, as the library scan settles them.
#[utoipa::path(post, path = "/api/albums/{id}/refresh", tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Rescan summary", body = AlbumRescanView),
        (status = 404, description = "No such album"),
        (status = 409, description = "Album folder unreadable; nothing pruned"),
        (status = 503, description = "Music library disabled")),
    security(("api_key" = [])))]
pub async fn refresh_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<AlbumRescanView>, CiderError> {
    let summary = require(library)?
        .refresh_album(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(AlbumRescanView::from(summary)))
}

/// `GET /api/albums` — every album across the library, each with its artist,
/// track counts, and dominant quality, optionally filtered by a case-insensitive
/// title substring and capped at `limit` albums.
///
/// Storage-direct (no orchestrator port), the read-only twin of the
/// metadata-profile listing: the album list needs only persisted rows, so it
/// reads storage rather than driving the `ArtistLibrary` port.
#[utoipa::path(
    get,
    path = "/api/albums",
    tag = "albums",
    params(AlbumListParams),
    responses((status = 200, description = "Albums across the library", body = [AlbumListItemView])),
    security(("api_key" = []))
)]
pub async fn list_albums(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    params: AppQuery<AlbumListParams>,
) -> Result<Json<Vec<AlbumListItemView>>, CiderError> {
    let params = params.into_inner();
    let albums = storage.albums().list_all_with_artist().await?;
    let filtered: Vec<_> = match params.q {
        Some(q) if !q.is_empty() => {
            let needle = q.to_lowercase();
            albums
                .into_iter()
                .filter(|entry| entry.album.title.to_lowercase().contains(&needle))
                .collect()
        }
        _ => albums,
    };
    let filtered: Vec<_> = filtered
        .into_iter()
        .take(params.limit.unwrap_or(usize::MAX))
        .collect();
    let (_, downloading_albums) = downloading_music(&storage, &clients, &hub).await?;
    album_views(
        &storage,
        filtered,
        &downloading_albums,
        time::now_whole_second(),
    )
    .await
    .map(Json)
}

/// Each of `albums` as the album list serves it, in their order;
/// `downloading_albums` holds the ids of those a grab is bringing.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub(crate) async fn album_views(
    storage: &Storage,
    albums: Vec<AlbumWithArtist>,
    downloading_albums: &HashSet<i64>,
    now: Timestamp,
) -> Result<Vec<AlbumListItemView>, CiderError> {
    let album_ids: Vec<i64> = albums.iter().map(|entry| entry.album.id).collect();
    let facets = storage
        .albums()
        .list_track_facets_for_albums(&album_ids)
        .await?;
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&album_ids)
        .await?;
    let mut outcomes = storage
        .activity_events()
        .search_outcomes(ActivitySubjectKind::Album, &album_ids)
        .await?;
    Ok(albums
        .into_iter()
        .map(|entry| {
            let facet = facets.get(&entry.album.id).copied().unwrap_or_default();
            let quality = aggregates
                .get(&entry.album.id)
                .and_then(|aggregate| aggregate.dominant_quality)
                .map(|tier| tier.as_str().to_owned());
            let state = album_library_state(
                &entry.album,
                facet,
                downloading_albums.contains(&entry.album.id),
                now,
            )
            .into();
            let last_outcome = outcomes
                .remove(&entry.album.id)
                .map(LastSearchOutcomeView::from);
            AlbumListItemView::from_parts(entry, facet, quality, state, last_outcome)
        })
        .collect())
}

/// `POST /api/artists` — add an artist from a MusicBrainz id, then fill its
/// monitored albums' tracklists and search it for missing on a task of its own,
/// which the answer does not wait for.
#[utoipa::path(
    post,
    path = "/api/artists",
    tag = "artists",
    request_body = AddArtistRequest,
    responses(
        (status = 201, description = "Added artist", body = ArtistView),
        (status = 400, description = "Invalid id or placement"),
        (status = 409, description = "Artist already tracked (add one of its albums with POST /api/artists/{id}/albums), or another artist's album holds the picked release group; nothing was added"),
        (status = 422, description = "The artist lists more release groups than cider adds, or MusicBrainz does not credit it with the picked one"),
        (status = 429, description = "Metadata provider rate limited; retry later"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn add_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(hub): State<EventHub>,
    body: AppJson<AddArtistRequest>,
) -> Result<(StatusCode, Json<ArtistView>), CiderError> {
    let library = require(library)?;
    let request = body.into_inner().into_domain()?;
    let artist = library
        .add(&request, time::now_whole_second())
        .await
        .map_err(map_import_error)?;
    hub.publish_library(LibraryChange::new(
        MediaType::Music,
        LibraryAction::Added,
        artist.id,
    ));
    start_fill_and_search(library, hub, artist.id, MissingOf::Artist);
    Ok((StatusCode::CREATED, Json(ArtistView::from(artist))))
}

#[derive(Clone, Copy)]
enum MissingOf {
    Artist,
    Album(i64),
}

// An album is added without its tracklist, so a search before the fill would find nothing to
// search for. An open page polls nothing: it learns of the tracklists and of the search's end,
// a failed one's too, from the frames.
fn start_fill_and_search(
    library: Arc<dyn ArtistLibrary>,
    hub: EventHub,
    artist_id: i64,
    searched: MissingOf,
) {
    let id = match searched {
        MissingOf::Artist => artist_id,
        MissingOf::Album(album_id) => album_id,
    };
    search_missing::start_after_add(MediaType::Music, id, async move {
        library
            .fill_tracklists(artist_id, time::now_whole_second())
            .await?;
        let changed = LibraryChange::new(MediaType::Music, LibraryAction::Changed, artist_id);
        hub.publish_library(changed.clone());
        let now = time::now_whole_second();
        let summary = match searched {
            MissingOf::Artist => library.search_missing(artist_id, now).await,
            MissingOf::Album(album_id) => library.search_album_missing(album_id, now).await,
        };
        hub.publish_library(changed);
        summary
    });
}

/// `POST /api/artists/{id}/albums` — add one album to an artist the library
/// holds.
///
/// The release group is stored as a monitored album, or the artist's album
/// already holding it is monitored; then the artist's tracklists are filled and
/// that album searched on a task of its own, which the answer does not wait for.
#[utoipa::path(
    post,
    path = "/api/artists/{id}/albums",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    request_body = AddArtistAlbumRequest,
    responses(
        (status = 201, description = "Album added, monitored", body = AlbumView),
        (status = 200, description = "The artist already held the album, now monitored", body = AlbumView),
        (status = 400, description = "Malformed release-group id or an unknown field"),
        (status = 404, description = "No such artist"),
        (status = 409, description = "Another artist's album holds the release group; nothing was added"),
        (status = 422, description = "MusicBrainz does not credit the artist with the release group, or does not know it; nothing was added"),
        (status = 429, description = "Metadata provider rate limited; retry later"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn add_to_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    body: AppJson<AddArtistAlbumRequest>,
) -> Result<(StatusCode, Json<AlbumView>), CiderError> {
    let library = require(library)?;
    let release_group = body.into_inner().into_domain()?;
    let addition = library
        .add_to_artist(id, &release_group)
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    let (status, album) = match addition {
        AlbumAddition::Added(album) => {
            hub.publish_library(LibraryChange::new(
                MediaType::Music,
                LibraryAction::Added,
                id,
            ));
            (StatusCode::CREATED, album)
        }
        AlbumAddition::Monitored(album) => (StatusCode::OK, album),
    };
    start_fill_and_search(library, hub, id, MissingOf::Album(album.id));
    Ok((status, Json(AlbumView::from(album))))
}

/// `POST /api/artists/{id}/studio-albums` — get every studio album (type
/// `Album`) the artist's discography lists that is not monitored and lacks a
/// track list or a wanted track's file.
///
/// The request names how many it expects to get; with any other number to get
/// nothing is monitored or started. Otherwise they are monitored in one write,
/// whatever the artist's metadata profile allows, and counted in the answer;
/// then their tracklists are filled and the artist searched for missing on a
/// task of its own, which the answer does not wait for. With none to get nothing
/// is started.
#[utoipa::path(
    post,
    path = "/api/artists/{id}/studio-albums",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    request_body = GetStudioAlbumsRequest,
    responses(
        (status = 200, description = "How many albums were monitored", body = StudioAlbumsView),
        (status = 400, description = "No number of albums or an unknown field"),
        (status = 404, description = "No such artist"),
        (status = 409, description = "The artist has another number of studio albums to get than the request names; nothing changed"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn get_studio_albums(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    body: AppJson<GetStudioAlbumsRequest>,
) -> Result<Json<StudioAlbumsView>, CiderError> {
    let library = require(library)?;
    let albums = library
        .monitor_studio_albums(id, body.into_inner().albums)
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    if 0 < albums {
        start_fill_and_search(library, hub, id, MissingOf::Artist);
    }
    Ok(Json(StudioAlbumsView { albums }))
}

/// `PATCH /api/artists/{id}` — partial update of an artist's editable placement.
#[utoipa::path(
    patch,
    path = "/api/artists/{id}",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    request_body = UpdateArtistRequest,
    responses(
        (status = 200, description = "Updated artist", body = ArtistView),
        (status = 400, description = "Invalid reference"),
        (status = 404, description = "No such artist"),
        (status = 409, description = "Monitoring asked for while the artist's metadata profile allows none of the albums its discography lists; nothing changed"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn update_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
    body: AppJson<UpdateArtistRequest>,
) -> Result<Json<ArtistView>, CiderError> {
    let library = require(library)?;
    let patch = body.into_inner().into();
    library
        .update(id, &patch)
        .await
        .map_err(map_import_error)?
        .map(|artist| Json(ArtistView::from(artist)))
        .ok_or(CiderError::NotFound)
}

/// `DELETE /api/artists/{id}` — remove an artist and its albums / tracks /
/// files / history (FKs cascade).
///
/// With `delete_files=true` every album's files are removed first, only when
/// every one lies in a music root folder.
#[utoipa::path(
    delete,
    path = "/api/artists/{id}",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        DeleteTitleParams
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "A query key other than delete_files"),
        (status = 404, description = "No such artist"),
        (status = 409, description = "A file lies outside every reachable root folder; nothing deleted"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn delete_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    params: AppQuery<DeleteTitleParams>,
) -> Result<StatusCode, CiderError> {
    require(library)?
        .delete(id, params.into_inner().delete_files)
        .await
        .map_err(map_import_error)?;
    hub.publish_library(LibraryChange::new(
        MediaType::Music,
        LibraryAction::Removed,
        id,
    ));
    Ok(StatusCode::NO_CONTENT)
}

/// `PATCH /api/artists/{id}/albums/{album_id}` — set an album's monitored flag.
#[utoipa::path(
    patch,
    path = "/api/artists/{id}/albums/{album_id}",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id")
    ),
    request_body = SetAlbumMonitoredRequest,
    responses(
        (status = 200, description = "Updated album", body = AlbumView),
        (status = 404, description = "No such artist or album"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn set_album_monitored(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id)): Path<(i64, i64)>,
    body: AppJson<SetAlbumMonitoredRequest>,
) -> Result<Json<AlbumView>, CiderError> {
    let library = require(library)?;
    let monitored = body.into_inner().monitored;
    library
        .set_album_monitored(id, album_id, monitored)
        .await
        .map_err(map_import_error)?
        .map(|album| Json(AlbumView::from(album)))
        .ok_or(CiderError::NotFound)
}

/// `PATCH /api/artists/{id}/albums/{album_id}/tracks/{track_id}` — set whether
/// a track that is not on the album's standard edition is wanted.
///
/// `monitored: true` wants it again, `false` leaves it optional. The operator's
/// choice sticks: the track refresh never makes a track the operator wanted
/// optional again. A track on the standard edition is always wanted, so `true`
/// is a no-op for it and `false` is refused.
#[utoipa::path(
    patch,
    path = "/api/artists/{id}/albums/{album_id}/tracks/{track_id}",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id"),
        ("track_id" = i64, Path, description = "Track id")
    ),
    request_body = SetTrackMonitoredRequest,
    responses(
        (status = 204, description = "The track stands as asked"),
        (status = 404, description = "No such artist, album or track"),
        (status = 409, description = "The track is on the standard edition and cannot be optional"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn set_track_monitored(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id, track_id)): Path<(i64, i64, i64)>,
    body: AppJson<SetTrackMonitoredRequest>,
) -> Result<StatusCode, CiderError> {
    let wanted = body.into_inner().monitored;
    match require(library)?
        .set_track_wanted(id, album_id, track_id, wanted)
        .await
        .map_err(map_import_error)?
    {
        TrackWantOutcome::Set => Ok(StatusCode::NO_CONTENT),
        TrackWantOutcome::OnStandardEdition => Err(CiderError::Conflict(
            "the track is on the album's standard edition, so it cannot be optional".to_owned(),
        )),
        TrackWantOutcome::NotFound => Err(CiderError::NotFound),
    }
}

/// `POST /api/artists/{id}/albums/{album_id}/search` — manual album search
/// (ranked releases, no grab).
#[utoipa::path(
    post,
    path = "/api/artists/{id}/albums/{album_id}/search",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id")
    ),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such artist or album"),
        (status = 502, description = "Indexer fan-out failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id)): Path<(i64, i64)>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search_album(id, album_id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/artists/{id}/search` — manual artist-scope search across the
/// artist's monitored albums (combined ranked releases, best first, no grab).
#[utoipa::path(
    post,
    path = "/api/artists/{id}/search",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such artist"),
        (status = 502, description = "Indexer fan-out failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search_artist(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/artists/{id}/search-missing` — auto-grab the artist's wanted albums.
///
/// Grabs every monitored, file-less album now (unlike `.../search`, which returns
/// a ranked picker), returning the run tally.
#[utoipa::path(
    post,
    path = "/api/artists/{id}/search-missing",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "Auto-grab run tally", body = crate::search_missing::SearchMissingView),
        (status = 404, description = "No such artist"),
        (status = 502, description = "No download client / grab failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_artist_missing(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::search_missing::SearchMissingView>, CiderError> {
    let summary = require(library)?
        .search_missing(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(summary.into()))
}

/// `POST /api/albums/{id}/search-missing` — auto-grab the album's missing
/// tracks now, with the artist route's machinery, returning the run tally.
#[utoipa::path(
    post,
    path = "/api/albums/{id}/search-missing",
    tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Auto-grab run tally", body = crate::search_missing::SearchMissingView),
        (status = 404, description = "No such album"),
        (status = 502, description = "No download client / grab failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_album_missing(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::search_missing::SearchMissingView>, CiderError> {
    let summary = require(library)?
        .search_album_missing(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(summary.into()))
}

/// `POST /api/artists/{id}/albums/{album_id}/grab` — grab a chosen release for
/// an album (pushes it to the download client, records the acquisition).
#[utoipa::path(
    post,
    path = "/api/artists/{id}/albums/{album_id}/grab",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id")
    ),
    request_body = GrabAlbumRequest,
    responses(
        (status = 201, description = "Release grabbed", body = GrabAck),
        (status = 404, description = "No such artist or album"),
        (status = 409, description = "The release is already downloading for this album"),
        (status = 502, description = "Download-client push failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn grab_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id)): Path<(i64, i64)>,
    body: AppJson<GrabAlbumRequest>,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    let library = require(library)?;
    let body = body.into_inner();
    let origin = body.origin();
    let release = body.into_release();
    grab::validate_download_url(&release.download_url)?;
    library
        .grab_album(id, album_id, &release, origin, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .map(|external_id| {
            (
                StatusCode::CREATED,
                Json(GrabAck {
                    external_id: Some(external_id),
                }),
            )
        })
        .ok_or(CiderError::NotFound)
}

/// `GET /api/artists/{id}/history` — an artist's track history, newest first.
#[utoipa::path(
    get,
    path = "/api/artists/{id}/history",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "History rows", body = [TrackHistoryView]),
        (status = 404, description = "No such artist"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn artist_history(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<TrackHistoryView>>, CiderError> {
    let history = require(library)?
        .history(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(
        history.into_iter().map(TrackHistoryView::from).collect(),
    ))
}

/// `GET /api/metadata-profiles` — list every metadata profile.
#[utoipa::path(
    get,
    path = "/api/metadata-profiles",
    tag = "metadata-profiles",
    responses((status = 200, description = "Metadata profiles", body = [MetadataProfileView])),
    security(("api_key" = []))
)]
pub async fn list_metadata_profiles(
    State(storage): State<Storage>,
) -> Result<Json<Vec<MetadataProfileView>>, CiderError> {
    let profiles = storage.metadata_profiles().list().await?;
    Ok(Json(
        profiles
            .into_iter()
            .map(MetadataProfileView::from)
            .collect(),
    ))
}

/// `POST /api/metadata-profiles` — create a metadata profile.
#[utoipa::path(
    post,
    path = "/api/metadata-profiles",
    tag = "metadata-profiles",
    request_body = MetadataProfileRequest,
    responses(
        (status = 201, description = "Created profile", body = MetadataProfileView),
        (status = 400, description = "Unknown kind"),
        (status = 422, description = "Unknown release type")
    ),
    security(("api_key" = []))
)]
pub async fn create_metadata_profile(
    State(storage): State<Storage>,
    body: AppJson<MetadataProfileRequest>,
) -> Result<(StatusCode, Json<MetadataProfileView>), CiderError> {
    let (name, kind, allowed_release_types) = body.into_inner().into_parts()?;
    let created_at = time::now_whole_second();
    let profile = storage
        .metadata_profiles()
        .create(&NewMetadataProfile {
            name,
            kind,
            allowed_release_types,
            created_at,
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(MetadataProfileView::from(profile)),
    ))
}

/// `PATCH /api/metadata-profiles/{id}` — replace a metadata profile's policy.
///
/// A seeded profile, the default among them, may be edited, but its kind is
/// fixed (`409`).
#[utoipa::path(
    patch,
    path = "/api/metadata-profiles/{id}",
    tag = "metadata-profiles",
    params(("id" = i64, Path, description = "Metadata profile id")),
    request_body = MetadataProfileRequest,
    responses(
        (status = 200, description = "Updated profile", body = MetadataProfileView),
        (status = 400, description = "Unknown kind"),
        (status = 404, description = "No such profile"),
        (status = 422, description = "Unknown release type")
    ),
    security(("api_key" = []))
)]
pub async fn update_metadata_profile(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
    body: AppJson<MetadataProfileRequest>,
) -> Result<Json<MetadataProfileView>, CiderError> {
    let existing = storage
        .metadata_profiles()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    // `created_at` is immutable; the validated request supplies the rest.
    let profile: MetadataProfile = body.into_inner().into_profile(&existing)?;
    // A seeded profile may be edited (name + allowed set), but its `kind` names
    // the template it is seeded from, so a kind change on one is rejected.
    if is_seeded_profile(&existing) && profile.kind != existing.kind {
        return Err(CiderError::Conflict(format!(
            "metadata profile {id} is a seeded profile; its kind ({}) cannot be changed",
            existing.kind.as_str()
        )));
    }
    storage
        .metadata_profiles()
        .update(id, &profile)
        .await?
        .map(|updated| Json(MetadataProfileView::from(updated)))
        .ok_or(CiderError::NotFound)
}

/// `DELETE /api/metadata-profiles/{id}` — delete a custom metadata profile.
///
/// A seeded profile, the default among them, cannot be deleted (`409`). A
/// custom profile still referenced by an artist cannot be deleted either: the
/// handler pre-checks the reference and returns a `409` rather than letting the
/// FK RESTRICT bubble a `500`.
#[utoipa::path(
    delete,
    path = "/api/metadata-profiles/{id}",
    tag = "metadata-profiles",
    params(("id" = i64, Path, description = "Metadata profile id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such profile"),
        (status = 409, description = "Seeded profile, or in use by an artist")
    ),
    security(("api_key" = []))
)]
pub async fn delete_metadata_profile(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    let profile = storage
        .metadata_profiles()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    if is_seeded_profile(&profile) {
        return Err(CiderError::Conflict(format!(
            "metadata profile {id} is a seeded profile and cannot be deleted (it may be edited)"
        )));
    }
    // Pre-check the FK reference: an artist still pointing at this profile would
    // hit the RESTRICT and surface as a bubbled 500. Detect it here and return a
    // clean 409 instead (the storage layer does not classify FK violations).
    let referenced = storage
        .artists()
        .list()
        .await?
        .iter()
        .any(|artist| artist.metadata_profile_id == id);
    if referenced {
        return Err(CiderError::Conflict(format!(
            "metadata profile {id} is in use by one or more artists and cannot be deleted"
        )));
    }
    storage.metadata_profiles().delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}
