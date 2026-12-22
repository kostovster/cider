//! `/api/blocklist` — operator admin view of the download blocklist.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::error::CiderError;
use cider_storage::{BlocklistEntry, BlocklistKind, Storage};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Read view of a download-blocklist entry.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct BlocklistEntryView {
    /// Surrogate primary key.
    pub id: i64,
    /// Stable content-derived release identifier — the blocklist key.
    pub release_id: String,
    /// Release title at blocklist time, or `None` when none was recorded.
    pub title: Option<String>,
    /// Library-target kind (`movie` / `series` / `album`) the release was
    /// grabbed for, or `None` for a release grabbed from the raw search surface.
    pub target_kind: Option<String>,
    /// Library row id of that target, or `None` when there is no target.
    pub target_id: Option<i64>,
    /// Title of the movie, series or album the target names, or `None` when
    /// there is no target or no library row holds it.
    pub target_title: Option<String>,
    /// The artist of the album the target names; `null` for any other target.
    #[schema(required = true)]
    pub target_artist: Option<String>,
    /// Why the release was blocklisted (e.g. the terminal download error).
    pub reason: String,
    /// The indexer the blocklisted grab came from, or `None` when the grab
    /// recorded none.
    pub indexer: Option<String>,
    /// Blocklist time, Unix seconds: when the release last failed.
    pub blocklisted_at: i64,
    /// How long the entry bars the release.
    pub kind: BlocklistKindView,
    /// When a `temporary` entry stops barring the release, Unix seconds;
    /// `None` for the other kinds.
    pub expires_at: Option<i64>,
}

/// How long a blocklist entry bars its release.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlocklistKindView {
    /// Until the operator removes it.
    Permanent,
    /// Until `expires_at`, 14 days after the release last failed.
    Temporary,
    /// Until a newer music matcher runs.
    Matcher,
}

impl From<BlocklistKind> for BlocklistKindView {
    fn from(kind: BlocklistKind) -> Self {
        match kind {
            BlocklistKind::Permanent => Self::Permanent,
            BlocklistKind::Temporary => Self::Temporary,
            BlocklistKind::Matcher { .. } => Self::Matcher,
        }
    }
}

impl From<BlocklistEntry> for BlocklistEntryView {
    fn from(entry: BlocklistEntry) -> Self {
        let expires_at = entry.expires_at();
        Self {
            id: entry.id,
            release_id: entry.release_id,
            title: entry.title,
            target_kind: entry.target.map(|target| target.kind.as_str().to_owned()),
            target_id: entry.target.map(|target| target.id),
            target_title: entry.target_title,
            target_artist: entry.target_artist,
            reason: entry.reason,
            indexer: entry.indexer,
            blocklisted_at: entry.blocklisted_at,
            kind: entry.kind.into(),
            expires_at,
        }
    }
}

/// `GET /api/blocklist` — list every blocklisted release, most recent first.
#[utoipa::path(
    get,
    path = "/api/blocklist",
    tag = "blocklist",
    responses((status = 200, description = "Blocklist entries", body = [BlocklistEntryView])),
    security(("api_key" = []))
)]
pub async fn list_blocklist(
    State(storage): State<Storage>,
) -> Result<Json<Vec<BlocklistEntryView>>, CiderError> {
    let entries = storage.blocklist().list().await?;
    Ok(Json(
        entries.into_iter().map(BlocklistEntryView::from).collect(),
    ))
}

/// `DELETE /api/blocklist/{release_id}` — clear one entry so a later search can
/// re-grab the release. Removing an absent release is a `404`.
///
/// A removal also forgets the release's refusals and every album's matcher
/// verdict on a failed grab of it; an imported verdict stays. A `404` changes
/// nothing.
#[utoipa::path(
    delete,
    path = "/api/blocklist/{release_id}",
    tag = "blocklist",
    params(("release_id" = String, Path, description = "Blocklisted release id")),
    responses(
        (status = 204, description = "Removed"),
        (status = 404, description = "No such blocklist entry")
    ),
    security(("api_key" = []))
)]
pub async fn delete_blocklist_entry(
    State(storage): State<Storage>,
    Path(release_id): Path<String>,
) -> Result<StatusCode, CiderError> {
    let removed = storage.blocklist().remove(&release_id).await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(CiderError::NotFound)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::{BlocklistEntryView, delete_blocklist_entry, list_blocklist};
    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use cider_core::{GrabTargetKind, MediaType, TmdbId};
    use cider_storage::test_util::{TestStorage, seed_title, storage};
    use cider_storage::{
        GrabTarget, NewBlocklistEntry, NewGrabRefusal, NewMovie, NewRootFolder, Storage,
    };
    use jiff::Timestamp;
    use tower::ServiceExt as _;

    // A temporary entry lasts 14 days after its release last failed.
    const FOURTEEN_DAYS_SECS: i64 = 14 * 24 * 60 * 60;

    fn app(storage: Storage) -> Router {
        Router::new()
            .route("/api/blocklist", get(list_blocklist))
            .route(
                "/api/blocklist/{release_id}",
                axum::routing::delete(delete_blocklist_entry),
            )
            .with_state(storage)
    }

    const MOVIE: GrabTarget = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 7,
    };

    fn seed(release_id: &str, at: i64) -> NewBlocklistEntry {
        NewBlocklistEntry {
            release_id: release_id.to_owned(),
            title: Some("The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned()),
            target: Some(MOVIE),
            reason: "stalled past the TTL".to_owned(),
            indexer: None,
            blocklisted_at: at,
        }
    }

    async fn send(app: &Router, req: Request<Body>) -> (StatusCode, String) {
        let resp = app.clone().oneshot(req).await.expect("response");
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.expect("body");
        (status, String::from_utf8(bytes.to_vec()).expect("utf8"))
    }

    #[tokio::test]
    async fn list_returns_seeded_entries_most_recent_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(&storage, MOVIE).await;
        storage
            .blocklist()
            .insert(&seed("rid-old", 100))
            .await
            .expect("seed old");
        storage
            .blocklist()
            .insert(&seed("rid-new", 200))
            .await
            .expect("seed new");
        let app = app(storage.clone());

        let (status, body) = send(
            &app,
            Request::builder()
                .uri("/api/blocklist")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        let entries: Vec<BlocklistEntryView> = serde_json::from_str(&body).expect("json");
        assert_eq!(2, entries.len());
        assert_eq!("rid-new", entries[0].release_id, "most recent first");
        assert_eq!("rid-old", entries[1].release_id);
        assert_eq!(Some("movie".to_owned()), entries[0].target_kind);
        assert_eq!(Some(7), entries[0].target_id);
        assert_eq!(
            Some("Seeded movie 7".to_owned()),
            entries[0].target_title,
            "the target carries the title of movie 7"
        );
        assert_eq!("stalled past the TTL", entries[0].reason);
        storage.close().await;
    }

    async fn library_movie(storage: &Storage, title: &str) -> i64 {
        let at = Timestamp::from_second(1).expect("valid timestamp");
        let root_folder_id = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: at,
            })
            .await
            .expect("root folder")
            .id;
        let quality_profile_id = storage
            .quality_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|profile| profile.profile.media_type == MediaType::Movies)
            .expect("seeded movie quality profile")
            .id;
        storage
            .movies()
            .create(&NewMovie {
                tmdb_id: TmdbId::try_from(603_u32).expect("tmdb"),
                imdb_id: None,
                title: title.to_owned(),
                original_title: None,
                original_language: None,
                year: Some(1999),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id,
                quality_profile_id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at,
            })
            .await
            .expect("movie")
            .id
    }

    #[tokio::test]
    async fn list_names_a_held_target_by_its_library_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = library_movie(&storage, "The Matrix").await;
        let mut entry = seed("rid-held", 100);
        entry.target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie_id,
        });
        storage.blocklist().insert(&entry).await.expect("seed held");
        let app = app(storage.clone());

        let (status, body) = send(
            &app,
            Request::builder()
                .uri("/api/blocklist")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        let entries: Vec<BlocklistEntryView> = serde_json::from_str(&body).expect("json");
        assert_eq!(
            vec![Some("The Matrix".to_owned())],
            entries
                .into_iter()
                .map(|entry| entry.target_title)
                .collect::<Vec<_>>(),
            "the view carries the title of the movie the entry targets",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_entry_names_its_artist() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album = GrabTarget {
            kind: GrabTargetKind::Album,
            id: 9,
        };
        seed_title(&storage, album).await;
        seed_title(&storage, MOVIE).await;
        for (release_id, target, at) in [("rid-album", album, 200), ("rid-movie", MOVIE, 100)] {
            let mut entry = seed(release_id, at);
            entry.target = Some(target);
            storage.blocklist().insert(&entry).await.expect("seed");
        }
        let artist = storage
            .artists()
            .list()
            .await
            .expect("artists")
            .into_iter()
            .next()
            .expect("the album's artist")
            .name;
        let app = app(storage.clone());

        let (status, body) = send(
            &app,
            Request::builder()
                .uri("/api/blocklist")
                .body(Body::empty())
                .expect("request"),
        )
        .await;

        assert_eq!(StatusCode::OK, status);
        let entries: Vec<serde_json::Value> = serde_json::from_str(&body).expect("json");
        assert_eq!(
            vec![
                serde_json::json!(["rid-album", artist]),
                serde_json::json!(["rid-movie", null]),
            ],
            entries
                .iter()
                .map(|entry| serde_json::json!([entry["release_id"], entry["target_artist"]]))
                .collect::<Vec<_>>(),
            "an album's entry carries its artist, and a movie's serves the key empty",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn list_serves_each_entrys_kind_and_when_a_temporary_one_expires() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(&storage, MOVIE).await;
        storage
            .blocklist()
            .insert(&seed("rid-deleted", 100))
            .await
            .expect("seed a permanent entry");
        for at in [200, 300] {
            storage
                .grab_refusals()
                .record(&NewGrabRefusal {
                    release_id: "rid-refused".to_owned(),
                    title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
                    target: None,
                    indexer: None,
                    reason: "the soulseek peer did not answer the folder listing".to_owned(),
                    refused_at: at,
                })
                .await
                .expect("a refusal");
        }
        let app = app(storage.clone());

        let (status, body) = send(
            &app,
            Request::builder()
                .uri("/api/blocklist")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        let entries: Vec<serde_json::Value> = serde_json::from_str(&body).expect("json");

        assert_eq!(
            (
                StatusCode::OK,
                vec![
                    (
                        serde_json::json!("temporary"),
                        serde_json::json!(300 + FOURTEEN_DAYS_SECS)
                    ),
                    (serde_json::json!("permanent"), serde_json::Value::Null),
                ],
            ),
            (
                status,
                entries
                    .iter()
                    .map(|entry| (entry["kind"].clone(), entry["expires_at"].clone()))
                    .collect::<Vec<_>>(),
            ),
            "the twice-refused copy expires 14 days after its last refusal; the delete never",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_removes_a_single_entry() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(&storage, MOVIE).await;
        storage
            .blocklist()
            .insert(&seed("rid-keep", 100))
            .await
            .expect("seed keep");
        storage
            .blocklist()
            .insert(&seed("rid-drop", 200))
            .await
            .expect("seed drop");
        let app = app(storage.clone());

        let (status, _body) = send(
            &app,
            Request::builder()
                .method("DELETE")
                .uri("/api/blocklist/rid-drop")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(StatusCode::NO_CONTENT, status);

        let remaining = storage.blocklist().list().await.expect("list");
        assert_eq!(1, remaining.len(), "exactly one entry survives");
        assert_eq!("rid-keep", remaining[0].release_id);
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_of_an_absent_release_is_404() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let app = app(storage.clone());

        let (status, _body) = send(
            &app,
            Request::builder()
                .method("DELETE")
                .uri("/api/blocklist/rid-missing")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(StatusCode::NOT_FOUND, status);
        storage.close().await;
    }
}
