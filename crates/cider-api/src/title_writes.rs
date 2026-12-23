//! Tells open pages of a title that a route changed it.

use axum::extract::{MatchedPath, RawPathParams, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use cider_core::MediaType;
use cider_storage::Storage;

use crate::ws::{EventHub, LibraryAction, LibraryChange};

// What the `{id}` of a route names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    Movie,
    Series,
    Artist,
    Album,
}

// The routes whose success changes what a title's page shows: an edit, a monitor
// switch, a re-read of its metadata or its files, and a search of it that ended.
const TELLING: [(Method, &str, Named); 15] = [
    (Method::PATCH, "/api/movies/{id}", Named::Movie),
    (Method::POST, "/api/movies/{id}/refresh", Named::Movie),
    (
        Method::POST,
        "/api/movies/{id}/search-missing",
        Named::Movie,
    ),
    (Method::PATCH, "/api/series/{id}", Named::Series),
    (
        Method::PATCH,
        "/api/series/{id}/seasons/{number}",
        Named::Series,
    ),
    (
        Method::PATCH,
        "/api/series/{id}/episodes/{episode_id}",
        Named::Series,
    ),
    (Method::POST, "/api/series/{id}/refresh", Named::Series),
    (Method::PUT, "/api/series/{id}/aliases", Named::Series),
    (
        Method::POST,
        "/api/series/{id}/search-missing",
        Named::Series,
    ),
    (Method::PATCH, "/api/artists/{id}", Named::Artist),
    (
        Method::PATCH,
        "/api/artists/{id}/albums/{album_id}",
        Named::Artist,
    ),
    (
        Method::PATCH,
        "/api/artists/{id}/albums/{album_id}/tracks/{track_id}",
        Named::Artist,
    ),
    (
        Method::POST,
        "/api/artists/{id}/search-missing",
        Named::Artist,
    ),
    (Method::POST, "/api/albums/{id}/refresh", Named::Album),
    (
        Method::POST,
        "/api/albums/{id}/search-missing",
        Named::Album,
    ),
];

fn named_by(method: &Method, path: &str) -> Option<Named> {
    TELLING
        .iter()
        .find(|(telling, route, _named)| telling == method && *route == path)
        .map(|&(_, _route, named)| named)
}

/// Run `request`, then publish `library.update` `changed` for the title it
/// changed.
pub async fn tell(
    State(hub): State<EventHub>,
    State(storage): State<Storage>,
    path: MatchedPath,
    params: RawPathParams,
    request: Request,
    next: Next,
) -> Response {
    let named = named_by(request.method(), path.as_str());
    let id = params
        .iter()
        .find(|(name, _value)| *name == "id")
        .and_then(|(_name, value)| value.parse().ok());
    let response = next.run(request).await;
    if let (Some(named), Some(id)) = (named, id)
        && response.status().is_success()
        && let Some((media, title)) = title_of(&storage, named, id).await
    {
        hub.publish_library(LibraryChange::new(media, LibraryAction::Changed, title));
    }
    response
}

// A music page is told of its artist.
async fn title_of(storage: &Storage, named: Named, id: i64) -> Option<(MediaType, i64)> {
    match named {
        Named::Movie => Some((MediaType::Movies, id)),
        Named::Series => Some((MediaType::Tv, id)),
        Named::Artist => Some((MediaType::Music, id)),
        Named::Album => match storage.albums().by_id(id).await {
            Ok(album) => album.map(|album| (MediaType::Music, album.artist_id)),
            Err(err) => {
                tracing::warn!(album_id = id, error = %err, "a changed album could not be read back; open pages are not told");
                None
            }
        },
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use axum::http::Method;

    use crate::openapi::OPENAPI_JSON;

    use super::TELLING;

    // The writes to a title the rows above leave out: they publish their own
    // frame, are told by the queue poll once their download is recorded, or
    // change nothing of the title.
    const TOLD_ELSEWHERE: [(Method, &str); 21] = [
        (Method::DELETE, "/api/movies/{id}"),
        (Method::DELETE, "/api/movies/{id}/files/{file_id}"),
        (Method::POST, "/api/movies/{id}/grab"),
        (Method::POST, "/api/movies/{id}/search"),
        (Method::DELETE, "/api/series/{id}"),
        (
            Method::DELETE,
            "/api/series/{id}/episodes/{episode_id}/files/{file_id}",
        ),
        (Method::POST, "/api/series/{id}/grab"),
        (Method::POST, "/api/series/{id}/search"),
        (Method::POST, "/api/series/{id}/seasons/{number}/grab"),
        (Method::POST, "/api/series/{id}/seasons/{number}/search"),
        (Method::POST, "/api/series/{id}/episodes/{episode_id}/grab"),
        (
            Method::POST,
            "/api/series/{id}/episodes/{episode_id}/search",
        ),
        (Method::DELETE, "/api/artists/{id}"),
        (Method::POST, "/api/artists/{id}/albums"),
        (Method::POST, "/api/artists/{id}/studio-albums"),
        (Method::POST, "/api/artists/{id}/search"),
        (Method::POST, "/api/artists/{id}/albums/{album_id}/grab"),
        (Method::POST, "/api/artists/{id}/albums/{album_id}/search"),
        (Method::DELETE, "/api/albums/{id}"),
        (Method::DELETE, "/api/albums/{album_id}/files/{file_id}"),
        (Method::POST, "/api/albums/{id}/manual-import/{grab_id}"),
    ];

    #[test]
    fn every_write_to_a_title_is_told_here_or_elsewhere() {
        let decided: BTreeSet<(String, String)> = TELLING
            .iter()
            .map(|(method, path, _named)| (method, path))
            .chain(TOLD_ELSEWHERE.iter().map(|(method, path)| (method, path)))
            .map(|(method, path)| (method.as_str().to_lowercase(), (*path).to_owned()))
            .collect();
        let served: BTreeSet<(String, String)> = OPENAPI_JSON["paths"]
            .as_object()
            .expect("the description lists the routes")
            .iter()
            .filter(|(path, _routes)| {
                ["movies", "series", "artists", "albums"]
                    .iter()
                    .any(|titles| path.starts_with(&format!("/api/{titles}/{{")))
            })
            .flat_map(|(path, routes)| {
                routes
                    .as_object()
                    .expect("a path lists its methods")
                    .keys()
                    .filter(|method| *method != "get")
                    .map(|method| (method.clone(), path.clone()))
            })
            .collect();

        assert_eq!(decided, served);
    }
}
