//! `/api/artists` + `/api/metadata-profiles` — the music-library REST surface.
//!
//! Artist CRUD + lookup + album monitor / search / history go through the
//! [`ArtistLibrary`] port, the object-safe seam the composition root wires a
//! `MusicCollaborators` behind (the API may not name the metadata / download
//! adapter crates).

// Each module path is the canonical name of its handlers and views: openapi.rs
// lists them by it, and ciderd and the tests reach `port`, `handlers` and `view`
// the same way.
pub mod files;
pub mod handlers;
pub mod layout;
pub(crate) mod lists;
pub mod manual_import;
pub mod port;
pub mod request;
pub mod search_all;
pub(crate) mod shelf;
pub mod view;

#[cfg(any(test, feature = "test-util"))]
pub mod test_fake;

use axum::routing::{delete, get, patch, post};

use crate::acquisition_routes::album::album_acquisition;
use crate::operator_routes::OperatorRoutes;

use handlers::{albums, artists, metadata_profiles};

pub use port::ArtistLibrary;

const ROUTE_ARTISTS: &str = "/api/artists";
const ROUTE_ARTIST_LOOKUP: &str = "/api/artists/lookup";
const ROUTE_ARTIST_BY_ID: &str = "/api/artists/{id}";
const ROUTE_ARTIST_HISTORY: &str = "/api/artists/{id}/history";
const ROUTE_ARTIST_SEARCH: &str = "/api/artists/{id}/search";
const ROUTE_ARTIST_SEARCH_MISSING: &str = "/api/artists/{id}/search-missing";
const ROUTE_ARTIST_ALBUMS: &str = "/api/artists/{id}/albums";
const ROUTE_ARTIST_STUDIO_ALBUMS: &str = "/api/artists/{id}/studio-albums";
const ROUTE_ARTIST_ALBUM: &str = "/api/artists/{id}/albums/{album_id}";
const ROUTE_ARTIST_ALBUM_TRACK: &str = "/api/artists/{id}/albums/{album_id}/tracks/{track_id}";
const ROUTE_ARTIST_ALBUM_SEARCH: &str = "/api/artists/{id}/albums/{album_id}/search";
const ROUTE_ARTIST_ALBUM_GRAB: &str = "/api/artists/{id}/albums/{album_id}/grab";
const ROUTE_ALBUMS: &str = "/api/albums";
const ROUTE_ALBUM_LOOKUP: &str = "/api/albums/lookup";
const ROUTE_ALBUMS_SEARCH_MISSING: &str = "/api/albums/search-missing";
const ROUTE_ALBUM_BY_ID: &str = "/api/albums/{id}";
const ROUTE_ALBUM_REFRESH: &str = "/api/albums/{id}/refresh";
const ROUTE_ALBUM_ACQUISITION: &str = "/api/albums/{id}/acquisition";
const ROUTE_ALBUM_SEARCH_MISSING: &str = "/api/albums/{id}/search-missing";
const ROUTE_ALBUM_MANUAL_IMPORT: &str = "/api/albums/{id}/manual-import";
const ROUTE_ALBUM_MANUAL_IMPORT_DOWNLOAD: &str = "/api/albums/{id}/manual-import/{grab_id}";
const ROUTE_ALBUM_FILES: &str = "/api/albums/{album_id}/files";
const ROUTE_ALBUM_FILE_BY_ID: &str = "/api/albums/{album_id}/files/{file_id}";
const ROUTE_LIBRARY_LAYOUT: &str = "/api/library/layout";
const ROUTE_METADATA_PROFILES: &str = "/api/metadata-profiles";
const ROUTE_METADATA_PROFILE_BY_ID: &str = "/api/metadata-profiles/{id}";

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_ARTISTS,
            get(artists::list_artists).post(artists::add_artist),
        )
        .route(ROUTE_ARTIST_LOOKUP, get(artists::lookup_artists))
        .route(
            ROUTE_ARTIST_BY_ID,
            get(artists::get_artist)
                .patch(artists::update_artist)
                .delete(artists::delete_artist),
        )
        .route(ROUTE_ARTIST_HISTORY, get(artists::artist_history))
        .route(ROUTE_ARTIST_SEARCH, post(artists::search_artist))
        .route(
            ROUTE_ARTIST_SEARCH_MISSING,
            post(artists::search_artist_missing),
        )
        .route(ROUTE_ARTIST_ALBUMS, post(artists::add_to_artist))
        .route(ROUTE_ARTIST_STUDIO_ALBUMS, post(artists::get_studio_albums))
        .route(ROUTE_ARTIST_ALBUM, patch(albums::set_album_monitored))
        .route(ROUTE_ARTIST_ALBUM_TRACK, patch(albums::set_track_monitored))
        .route(ROUTE_ARTIST_ALBUM_SEARCH, post(albums::search_album))
        .route(ROUTE_ARTIST_ALBUM_GRAB, post(albums::grab_album))
        .route(ROUTE_ALBUMS, get(albums::list_albums))
        .route(ROUTE_ALBUM_LOOKUP, get(albums::lookup_albums))
        .route(
            ROUTE_ALBUMS_SEARCH_MISSING,
            post(search_all::search_all_missing),
        )
        .route(
            ROUTE_ALBUM_BY_ID,
            get(albums::get_album).delete(albums::delete_album),
        )
        .route(ROUTE_ALBUM_REFRESH, post(albums::refresh_album))
        .route(ROUTE_ALBUM_ACQUISITION, get(album_acquisition))
        .route(
            ROUTE_ALBUM_SEARCH_MISSING,
            post(albums::search_album_missing),
        )
        .route(
            ROUTE_ALBUM_MANUAL_IMPORT,
            get(manual_import::list_manual_import_downloads),
        )
        .route(
            ROUTE_ALBUM_MANUAL_IMPORT_DOWNLOAD,
            get(manual_import::list_manual_import_files).post(manual_import::manual_import),
        )
        .route(ROUTE_ALBUM_FILES, get(files::list_album_files))
        .route(ROUTE_ALBUM_FILE_BY_ID, delete(files::delete_album_file))
        .route(ROUTE_LIBRARY_LAYOUT, get(layout::get_library_layout))
        .route(
            ROUTE_METADATA_PROFILES,
            get(metadata_profiles::list_metadata_profiles)
                .post(metadata_profiles::create_metadata_profile),
        )
        .route(
            ROUTE_METADATA_PROFILE_BY_ID,
            patch(metadata_profiles::update_metadata_profile)
                .delete(metadata_profiles::delete_metadata_profile),
        )
}
