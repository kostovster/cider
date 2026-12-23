//! `/api/series/{id}/episodes/{episode_id}/files` — the imported-file surface
//! for episodes.
//!
//! Deleting a multi-episode file removes it for every
//! episode it backs (one file on disk cannot be removed for one episode
//! only); each backed episode gets a `deleted` history row so the audit trail
//! explains the vanished file on every sibling.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{EpisodeHistoryKind, MediaType};
use cider_storage::{NewEpisodeHistory, Storage};

use crate::config_routes::time;
use crate::file_delete::{self, DeleteFileOutcome, DeleteFileParams};
use crate::search_missing;
use crate::series_routes::handlers;
use crate::series_routes::port::SeriesLibrary;
use crate::series_routes::view::{EpisodeFileView, SeriesOwnedFilesView};
use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// `GET /api/series/{id}/episodes/{episode_id}/files` — list the imported
/// files backing an episode.
#[utoipa::path(
    get,
    path = "/api/series/{id}/episodes/{episode_id}/files",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("episode_id" = i64, Path, description = "Episode id")
    ),
    responses(
        (status = 200, description = "Files backing the episode", body = [EpisodeFileView]),
        (status = 404, description = "No such series or episode")
    ),
    security(("api_key" = []))
)]
pub async fn list_episode_files(
    State(storage): State<Storage>,
    Path((id, episode_id)): Path<(i64, i64)>,
) -> Result<Json<Vec<EpisodeFileView>>, CiderError> {
    require_episode_in_series(&storage, id, episode_id).await?;
    let files = storage.episode_files();
    let backing = files.for_episode(episode_id).await?;
    let mut views = Vec::with_capacity(backing.len());
    for file in backing {
        let episode_ids = files.episode_ids(file.id).await?;
        views.push(EpisodeFileView::new(file, episode_ids));
    }
    Ok(Json(views))
}

/// `GET /api/series/{id}/owned-files` — how many files, and how many bytes, a
/// delete of the series with `delete_files` would remove.
#[utoipa::path(
    get,
    path = "/api/series/{id}/owned-files",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "The files the series delete would remove", body = SeriesOwnedFilesView),
        (status = 404, description = "No such series")
    ),
    security(("api_key" = []))
)]
pub async fn series_owned_files(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<Json<SeriesOwnedFilesView>, CiderError> {
    let series = storage.series();
    series.by_id(id).await?.ok_or(CiderError::NotFound)?;
    let owned = series.owned_files(id).await?;
    Ok(Json(owned.into()))
}

/// `DELETE /api/series/{id}/episodes/{episode_id}/files/{file_id}` — remove
/// one imported file.
///
/// 404 when the series, episode, or file does not exist, when the episode
/// belongs to a different series, when the file is not the echoed one (the id
/// now names another file), when it does not back
/// the addressed episode, or when it is removed or replaced while the delete
/// runs. With `delete_from_disk=true` the on-disk file is removed first, only
/// when it lies in a TV root folder (409 with nothing removed otherwise; a file
/// already gone counts as removed). The row delete (its episode links cascade
/// away), a `deleted` history row for **every** episode the file backed — a
/// multi-episode file disappears for its siblings too, and their trails must
/// say why — and any blocklist entry then commit together or not at all. A
/// storage failure therefore leaves the database unchanged, though with
/// `delete_from_disk=true` the file may already be gone from disk; retrying
/// completes the delete.
///
/// `get_another_copy=true` monitors every episode the file backed, never its
/// season, in that same commit and then searches the series' missing episodes on
/// a task of its own, which the answer does not wait for.
#[utoipa::path(
    delete,
    path = "/api/series/{id}/episodes/{episode_id}/files/{file_id}",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("episode_id" = i64, Path, description = "Episode id"),
        ("file_id" = i64, Path, description = "Episode-file id"),
        DeleteFileParams
    ),
    responses(
        (status = 200, description = "Deleted", body = DeleteFileOutcome),
        (status = 400, description = "Missing or malformed query (path and size_bytes are required)"),
        (status = 404, description = "No such series, episode, or file"),
        (status = 409, description = "The file lies outside every reachable TV root folder; nothing deleted"),
        (status = 503, description = "Another copy was asked for and the TV library is not configured; nothing deleted")
    ),
    security(("api_key" = []))
)]
pub async fn delete_episode_file(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path((id, episode_id, file_id)): Path<(i64, i64, i64)>,
    params: AppQuery<DeleteFileParams>,
) -> Result<Json<DeleteFileOutcome>, CiderError> {
    let params = params.into_inner();
    let purpose = params.purpose();
    let searched_by = purpose
        .gets_another()
        .then(|| handlers::require(library))
        .transpose()?;
    require_episode_in_series(&storage, id, episode_id).await?;
    let files = storage.episode_files();
    let file = files
        .by_id(file_id)
        .await?
        .filter(|file| params.echo(&file.path, file.size_bytes))
        .ok_or(CiderError::NotFound)?;
    let backed = files.episode_ids(file_id).await?;
    if !backed.contains(&episode_id) {
        return Err(CiderError::NotFound);
    }
    let origin = file_delete::resolve_origin(&storage, purpose, file.grab_id).await?;
    let outcome = file_delete::commit(
        &storage,
        MediaType::Tv,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
        async |now, asked| {
            let history: Vec<NewEpisodeHistory> = backed
                .iter()
                .map(|&backed_episode| NewEpisodeHistory {
                    episode_id: backed_episode,
                    kind: EpisodeHistoryKind::Deleted,
                    release_title: None,
                    quality: file.quality,
                    error: None,
                    created_at: now,
                    grab_id: None,
                })
                .collect();
            files
                .delete_recorded(file_id, &file.path, file.grab_id, &history, asked)
                .await
        },
    )
    .await?;
    file_delete::trace(
        "episode",
        episode_id,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
    );
    hub.publish_library(LibraryChange::new(
        MediaType::Tv,
        LibraryAction::Changed,
        id,
    ));
    if let Some(library) = searched_by {
        search_missing::start_after_add(hub, MediaType::Tv, id, async move {
            library.search_missing(id, time::now_whole_second()).await
        });
    }
    Ok(Json(outcome))
}

async fn require_episode_in_series(
    storage: &Storage,
    id: i64,
    episode_id: i64,
) -> Result<(), CiderError> {
    storage
        .episodes()
        .by_id(episode_id)
        .await?
        .filter(|episode| episode.series_id == id)
        .map(|_episode| ())
        .ok_or(CiderError::NotFound)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use axum::Json;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use cider_common::api::AppQuery;
    use cider_common::error::CiderError;
    use cider_core::{
        EpisodeFile, EpisodeHistory, EpisodeHistoryKind, MediaType, ProfileLanguage,
        QualityProfile, QualityTier, SeriesStatus,
    };
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        BlocklistEntry, NewEpisode, NewQualityProfile, NewRootFolder, NewSeason, NewSeries, Storage,
    };
    use std::collections::BTreeSet;
    use tempfile::TempDir;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::{
        Arc, DeleteFileOutcome, DeleteFileParams, EventHub, LibraryAction, LibraryChange,
        SeriesLibrary, list_episode_files, series_owned_files,
    };
    use crate::series_routes::test_fake::FakeSeriesLibrary;
    use crate::series_routes::view::SeriesOwnedFilesView;
    use crate::ws::ServerEvent;

    const NOT_OPTED_IN: DeleteFileOutcome = DeleteFileOutcome {
        blocklisted: false,
        blocklist_unresolved: false,
    };

    pub(super) async fn seeded_series(storage: &Storage) -> (i64, i64, i64) {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Test".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: cider_core::TvdbId::try_from(1_u32).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Series".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2020),
                status: SeriesStatus::Continuing,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let mut episode_ids = Vec::new();
        for number in [1_u16, 2] {
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: None,
                    aired_at: None,
                    monitored: true,
                })
                .await
                .expect("episode");
            episode_ids.push(episode.id);
        }
        (series.id, episode_ids[0], episode_ids[1])
    }

    pub(super) async fn seeded_file(
        storage: &Storage,
        dir: &TempDir,
        name: &str,
        episodes: &[i64],
    ) -> (i64, std::path::PathBuf) {
        let path = dir.path().join(name);
        std::fs::write(&path, b"video").expect("write fixture file");
        let files = storage.episode_files();
        let file = files
            .create(&cider_storage::test_util::episode_file(
                path.to_string_lossy().into_owned(),
                5,
                Some(QualityTier::WebDl1080p),
                None,
                at(1_000),
            ))
            .await
            .expect("create file");
        files.attach(file.id, episodes).await.expect("attach");
        (file.id, path)
    }

    // The seeded files live in `dir`; a delete removes a file from disk only
    // from a root folder.
    pub(super) async fn library_root(storage: &Storage, dir: &TempDir) {
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: dir.path().to_string_lossy().into_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root folder over the seeded files");
    }

    fn keep_on_disk(listed: &std::path::Path) -> AppQuery<DeleteFileParams> {
        DeleteFileParams::echoing(false, false, &listed.to_string_lossy())
    }

    // Its steps end once the delete dropped the library without searching it.
    pub(super) fn searching_library() -> (Arc<dyn SeriesLibrary>, UnboundedReceiver<String>) {
        let (steps_tx, steps) = unbounded_channel();
        (
            Arc::new(FakeSeriesLibrary::default().report_steps(steps_tx)),
            steps,
        )
    }

    async fn unmonitor_season_of(storage: &Storage, episode_id: i64) -> i64 {
        let season = storage
            .episodes()
            .by_id(episode_id)
            .await
            .expect("by_id")
            .expect("the episode")
            .season_id;
        storage
            .seasons()
            .set_monitored_with_episodes(season, false)
            .await
            .expect("unmonitor");
        season
    }

    async fn is_monitored(storage: &Storage, episode_id: i64) -> bool {
        storage
            .episodes()
            .by_id(episode_id)
            .await
            .expect("by_id")
            .expect("the episode")
            .monitored
    }

    // A delete that asks for no other copy needs no library configured.
    pub(super) async fn delete_episode_file(
        storage: State<Storage>,
        target: Path<(i64, i64, i64)>,
        params: AppQuery<DeleteFileParams>,
    ) -> Result<Json<DeleteFileOutcome>, CiderError> {
        super::delete_episode_file(State(None), storage, State(EventHub::new()), target, params)
            .await
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct DeleteFootprint {
        file: Option<EpisodeFile>,
        history: Vec<EpisodeHistory>,
        blocklist: Vec<BlocklistEntry>,
    }

    // Read back whole so "the delete applied nothing" is one comparison.
    pub(super) async fn delete_footprint(
        storage: &Storage,
        file_id: i64,
        episode_id: i64,
    ) -> DeleteFootprint {
        DeleteFootprint {
            file: storage
                .episode_files()
                .by_id(file_id)
                .await
                .expect("episode file reads back"),
            history: storage
                .episode_history()
                .by_episode(episode_id)
                .await
                .expect("episode history reads back"),
            blocklist: storage
                .blocklist()
                .list()
                .await
                .expect("blocklist reads back"),
        }
    }

    #[tokio::test]
    async fn getting_another_copy_of_a_double_file_wants_both_episodes_and_searches_the_series() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (series, e1, e2) = seeded_series(&storage).await;
        let season = unmonitor_season_of(&storage, e1).await;
        let (file_id, path) = seeded_file(&storage, &dir, "double.mkv", &[e1, e2]).await;
        let (library, mut steps) = searching_library();
        let hub = EventHub::new();
        let mut frames = hub.subscribe();

        let outcome = super::delete_episode_file(
            State(Some(library)),
            State(storage.clone()),
            State(hub),
            Path((series, e2, file_id)),
            DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
        )
        .await
        .expect("delete");

        assert_eq!(
            (
                DeleteFileOutcome {
                    blocklisted: false,
                    blocklist_unresolved: true,
                },
                false,
                None,
                [true, true],
                false,
                Some(format!("search {series}")),
                [changed(series), changed(series)],
            ),
            (
                outcome.0,
                path.exists(),
                storage.episode_files().by_id(file_id).await.expect("by_id"),
                [
                    is_monitored(&storage, e1).await,
                    is_monitored(&storage, e2).await,
                ],
                storage
                    .seasons()
                    .by_id(season)
                    .await
                    .expect("by_id")
                    .expect("the season")
                    .monitored,
                steps.recv().await,
                [
                    frames.recv().await.expect("a frame"),
                    frames.recv().await.expect("a frame"),
                ],
            ),
            "the one file goes for both its episodes, both are wanted again, their season stays \
             as it was, and open pages are told at once and when the series' search ended",
        );
    }

    fn changed(series: i64) -> ServerEvent {
        ServerEvent::LibraryUpdate(LibraryChange::new(
            MediaType::Tv,
            LibraryAction::Changed,
            series,
        ))
    }

    #[tokio::test]
    async fn deleting_a_file_tells_open_pages_of_its_series() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "one.mkv", &[e1]).await;
        let hub = EventHub::new();
        let mut frames = hub.subscribe();

        let _outcome = super::delete_episode_file(
            State(None),
            State(storage.clone()),
            State(hub),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(false, false, &path.to_string_lossy()),
        )
        .await
        .expect("delete");

        assert_eq!(Ok(changed(series)), frames.try_recv());
    }

    #[tokio::test]
    async fn getting_another_copy_with_no_tv_library_configured_deletes_nothing() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        unmonitor_season_of(&storage, e1).await;
        let (file_id, path) = seeded_file(&storage, &dir, "single.mkv", &[e1]).await;
        let before = delete_footprint(&storage, file_id, e1).await;

        let refused = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
        )
        .await
        .map(|outcome| outcome.0)
        .map_err(|err| err.status());

        assert_eq!(
            (Err(StatusCode::SERVICE_UNAVAILABLE), true, before, false),
            (
                refused,
                path.exists(),
                delete_footprint(&storage, file_id, e1).await,
                is_monitored(&storage, e1).await,
            ),
        );
    }

    #[tokio::test]
    async fn getting_another_copy_of_an_episode_file_changed_or_outside_every_root_does_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        unmonitor_season_of(&storage, e1).await;
        let (file_id, path) = seeded_file(&storage, &dir, "outside.mkv", &[e1]).await;
        let before = delete_footprint(&storage, file_id, e1).await;

        let mut answers = Vec::new();
        for listed_size in [9, 5] {
            let (library, mut steps) = searching_library();
            let answer = super::delete_episode_file(
                State(Some(library)),
                State(storage.clone()),
                State(EventHub::new()),
                Path((series, e1, file_id)),
                DeleteFileParams::getting_another(&path.to_string_lossy(), listed_size),
            )
            .await;
            answers.push((
                answer.err().map(|err| err.status()),
                steps.recv().await,
                is_monitored(&storage, e1).await,
            ));
        }

        assert_eq!(
            (
                vec![
                    (Some(StatusCode::NOT_FOUND), None, false),
                    (Some(StatusCode::CONFLICT), None, false),
                ],
                true,
                before,
            ),
            (
                answers,
                path.exists(),
                delete_footprint(&storage, file_id, e1).await,
            ),
        );
    }

    #[tokio::test]
    async fn a_stale_path_echo_on_a_reused_id_deletes_nothing_and_answers_404() {
        // An upgrade deletes the replaced row and inserts the new file under
        // the freed id, so a page still listing the replaced file sends an id that
        // now names the upgrade. Its path echo no longer matches the row.
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let (file_id, replacement) =
            seeded_file(&storage, &dir, "S01E01.1080p.WEB-DL.mkv", &[e1]).await;
        let listed = dir.path().join("S01E01.720p.HDTV.mkv");
        let before = delete_footprint(&storage, file_id, e1).await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(true, true, &listed.to_string_lossy()),
        )
        .await;

        assert_eq!(
            (Err(StatusCode::NOT_FOUND), true, before),
            (
                outcome.map(|_| ()).map_err(|err| err.status()),
                replacement.exists(),
                delete_footprint(&storage, file_id, e1).await,
            ),
            "a delete echoing a path the row no longer holds answers 404, leaves the \
             replacement on disk, and writes no row",
        );
    }

    #[tokio::test]
    async fn a_stale_path_echo_answers_404_before_resolving_the_release_to_blocklist() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let (file_id, _path) = seeded_file(&storage, &dir, "S01E01.1080p.WEB-DL.mkv", &[e1]).await;
        let listed = dir.path().join("S01E01.720p.HDTV.mkv");
        cider_test_support::drop_table(&storage, "grab_history").await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(false, true, &listed.to_string_lossy()),
        )
        .await;

        assert_eq!(
            Err(StatusCode::NOT_FOUND),
            outcome.map(|_| ()).map_err(|err| err.status()),
            "a stale echo is refused before the blocklist resolution runs",
        );
    }

    #[tokio::test]
    async fn a_non_ascii_path_echo_deletes_only_on_a_byte_exact_match() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let name = "Caf\u{e9} \u{2014} \u{30c9}\u{30e9}\u{30de} S01E01.mkv";
        let (file_id, on_disk) = seeded_file(&storage, &dir, name, &[e1]).await;
        let decomposed = dir
            .path()
            .join("Cafe\u{301} \u{2014} \u{30c9}\u{30e9}\u{30de} S01E01.mkv");

        let mismatch = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(true, false, &decomposed.to_string_lossy()),
        )
        .await
        .map(|_| ())
        .map_err(|err| err.status());
        let kept = on_disk.exists();
        let exact = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(true, false, &on_disk.to_string_lossy()),
        )
        .await
        .map(|outcome| outcome.0)
        .map_err(|err| err.status());

        assert_eq!(
            (Err(StatusCode::NOT_FOUND), true, Ok(NOT_OPTED_IN), false),
            (mismatch, kept, exact, on_disk.exists()),
            "a decomposed echo of a precomposed path is refused and unlinks nothing; the \
             byte-exact echo, percent-encoded as the page sends it, deletes the file",
        );
    }

    #[tokio::test]
    async fn list_returns_files_with_their_episode_links() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, e2) = seeded_series(&storage).await;
        let (file_id, _path) = seeded_file(&storage, &dir, "pack.mkv", &[e1, e2]).await;

        let listed = list_episode_files(State(storage), Path((series, e1)))
            .await
            .expect("list");
        assert_eq!(1, listed.0.len());
        assert_eq!(file_id, listed.0[0].id);
        assert_eq!(
            vec![e1, e2],
            listed.0[0].episode_ids,
            "a season-pack file lists every episode it backs",
        );
    }

    #[tokio::test]
    async fn list_404s_when_episode_belongs_to_another_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let err = list_episode_files(State(storage), Path((series + 1, e1))).await;
        assert!(matches!(err, Err(CiderError::NotFound)));
    }

    #[tokio::test]
    async fn owned_files_counts_a_pack_once() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, e2) = seeded_series(&storage).await;
        seeded_file(&storage, &dir, "pack.mkv", &[e1, e2]).await;
        seeded_file(&storage, &dir, "single.mkv", &[e2]).await;

        let owned = series_owned_files(State(storage), Path(series))
            .await
            .expect("owned files");
        assert_eq!(
            SeriesOwnedFilesView {
                count: 2,
                size_bytes: 10,
            },
            owned.0,
            "the pack backing two episodes is one file",
        );
    }

    #[tokio::test]
    async fn owned_files_404s_on_an_unknown_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series, _e1, _e2) = seeded_series(&storage).await;
        let err = series_owned_files(State(storage), Path(series + 1)).await;
        assert!(matches!(err, Err(CiderError::NotFound)));
    }

    #[tokio::test]
    async fn delete_removes_row_and_records_history_for_every_backed_episode() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, e2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "pack.mkv", &[e1, e2]).await;

        let status = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            keep_on_disk(&path),
        )
        .await
        .expect("delete");
        assert_eq!(NOT_OPTED_IN, status.0);
        assert_eq!(
            None,
            storage.episode_files().by_id(file_id).await.expect("by_id"),
        );
        assert!(path.exists(), "delete_from_disk=false keeps the disk file");
        for episode in [e1, e2] {
            let trail = storage
                .episode_history()
                .by_episode(episode)
                .await
                .expect("history");
            assert_eq!(
                1,
                trail
                    .iter()
                    .filter(|row| row.kind == EpisodeHistoryKind::Deleted)
                    .count(),
                "every backed episode gets a deleted history row",
            );
        }
    }

    #[tokio::test]
    async fn delete_from_disk_removes_the_file() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "single.mkv", &[e1]).await;

        let status = delete_episode_file(
            State(storage),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(true, false, &path.to_string_lossy()),
        )
        .await
        .expect("delete");
        assert_eq!(NOT_OPTED_IN, status.0);
        assert!(
            !path.exists(),
            "delete_from_disk=true removes the disk file"
        );
    }

    #[tokio::test]
    async fn an_episode_file_deleted_from_disk_takes_the_season_and_series_folders_it_emptied() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let series_folder = dir.path().join("Series");
        std::fs::create_dir_all(series_folder.join("Season 01")).expect("season folder");
        let (file_id, path) =
            seeded_file(&storage, &dir, "Series/Season 01/Series.S01E01.mkv", &[e1]).await;

        let outcome = delete_episode_file(
            State(storage),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(true, false, &path.to_string_lossy()),
        )
        .await
        .map(|outcome| outcome.0);

        assert_eq!(
            (Ok(NOT_OPTED_IN), false, true),
            (
                outcome.map_err(|err| err.status()),
                series_folder.exists(),
                dir.path().is_dir(),
            ),
            "the series' only file goes with the season and series folders it emptied; the tv \
             root stays",
        );
    }

    #[tokio::test]
    async fn a_file_outside_every_tv_root_is_refused_and_kept() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "outside.mkv", &[e1]).await;
        let before = delete_footprint(&storage, file_id, e1).await;

        let refused = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            DeleteFileParams::echoing(true, false, &path.to_string_lossy()),
        )
        .await
        .map(|outcome| outcome.0);

        assert_eq!(
            (Some(StatusCode::CONFLICT), true, before),
            (
                refused.err().map(|err| err.status()),
                path.exists(),
                delete_footprint(&storage, file_id, e1).await,
            ),
            "a file outside every tv root answers 409 and keeps the file and its row",
        );
    }

    #[tokio::test]
    async fn delete_404s_when_file_backs_a_different_episode() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, e2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "e2-only.mkv", &[e2]).await;

        let err = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            keep_on_disk(&path),
        )
        .await;
        assert!(matches!(err, Err(CiderError::NotFound)));
        assert!(
            storage
                .episode_files()
                .by_id(file_id)
                .await
                .expect("by_id")
                .is_some(),
            "a 404 must not delete anything",
        );
        assert!(path.exists());
    }

    #[tokio::test]
    async fn delete_404s_on_unknown_file() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, _e2) = seeded_series(&storage).await;
        let err = delete_episode_file(
            State(storage),
            Path((series, e1, 9_999)),
            keep_on_disk(&dir.path().join("never-listed.mkv")),
        )
        .await;
        assert!(matches!(err, Err(CiderError::NotFound)));
    }

    #[tokio::test]
    async fn a_failed_history_write_for_any_backed_episode_applies_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (series, e1, e2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "pack.mkv", &[e1, e2]).await;
        let before = (
            storage.episode_files().by_id(file_id).await.expect("by_id"),
            storage
                .episode_history()
                .by_episode(e1)
                .await
                .expect("history"),
            storage
                .episode_history()
                .by_episode(e2)
                .await
                .expect("history"),
        );
        // Only the second backed episode's row fails, so the first one's history
        // write has already happened when the fault fires.
        cider_test_support::fail_inserts_matching(&storage, "episode_history", "episode_id", e2)
            .await;

        let err = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            keep_on_disk(&path),
        )
        .await
        .expect_err("a delete whose history write fails reports an error");
        assert!(
            err.status().is_server_error(),
            "a failed history write answers 5xx, got {}",
            err.status()
        );
        assert_eq!(
            before,
            (
                storage.episode_files().by_id(file_id).await.expect("by_id"),
                storage
                    .episode_history()
                    .by_episode(e1)
                    .await
                    .expect("history"),
                storage
                    .episode_history()
                    .by_episode(e2)
                    .await
                    .expect("history"),
            ),
            "a delete whose history write fails keeps the file row and adds history for no episode",
        );
        assert_eq!(
            vec![e1, e2],
            storage
                .episode_files()
                .episode_ids(file_id)
                .await
                .expect("links"),
            "the rolled-back delete keeps the file's episode links",
        );
    }

    #[tokio::test]
    async fn retrying_after_a_failed_history_write_completes_the_delete() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (series, e1, e2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "pack.mkv", &[e1, e2]).await;
        let from_disk = || DeleteFileParams::echoing(true, false, &path.to_string_lossy());
        cider_test_support::fail_inserts(&storage, "episode_history").await;
        delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            from_disk(),
        )
        .await
        .expect_err("the first attempt fails on the armed history fault");
        assert!(
            !path.exists(),
            "the disk delete runs before the database writes, so the retry finds the file already gone",
        );
        cider_test_support::clear_insert_fault(&storage, "episode_history").await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, e1, file_id)),
            from_disk(),
        )
        .await
        .expect("the retried delete succeeds once the fault clears");
        assert_eq!(
            NOT_OPTED_IN, outcome.0,
            "the retried delete did not opt in, so it blocklists nothing"
        );
        assert_eq!(
            None,
            storage.episode_files().by_id(file_id).await.expect("by_id"),
            "the retry removes the file row",
        );
        // Deliberately partial: history rows are compared by `kind` only; their
        // `id`, `episode_id`, `release_title`, `quality`, `error` and
        // `created_at` are not what the retry proves.
        for episode in [e1, e2] {
            let trail = storage
                .episode_history()
                .by_episode(episode)
                .await
                .expect("history");
            assert_eq!(
                vec![EpisodeHistoryKind::Deleted],
                trail.iter().map(|row| row.kind).collect::<Vec<_>>(),
                "the retry records exactly one delete for episode {episode}",
            );
        }
    }
}

#[cfg(test)]
mod blocklist_grain_test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use axum::extract::{Path, State};
    use cider_common::api::AppQuery;
    use cider_core::{EpisodeHistoryKind, GrabStatus, GrabTargetKind};
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{GrabTarget, GrabbedBy, NewEpisodeHistory, NewGrab, Storage};
    use cider_test_support::file_grab_link::FileTable;

    use super::test::{
        delete_episode_file, delete_footprint, library_root, searching_library, seeded_file,
        seeded_series,
    };
    use crate::file_delete::{DeleteFileOutcome, DeleteFileParams};
    use crate::ws::EventHub;

    const BLOCKLISTED: DeleteFileOutcome = DeleteFileOutcome {
        blocklisted: true,
        blocklist_unresolved: false,
    };
    const UNRESOLVED: DeleteFileOutcome = DeleteFileOutcome {
        blocklisted: false,
        blocklist_unresolved: true,
    };
    // A grab id no seeded `grab_history` row carries.
    const MISSING_GRAB_ID: i64 = 999;

    #[tokio::test]
    async fn deleting_an_episode_file_blocklists_that_episodes_release() {
        let TestStorage { storage, dir } = storage().await;
        let (series, episode_1, episode_2) = seeded_series(&storage).await;
        let landed = landed_grab(&storage, series, episode_1, "rid-episode-1", 1_000).await;
        landed_grab(&storage, series, episode_2, "rid-episode-2", 2_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
        link_file(&storage, file_id, Some(landed)).await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, episode_1, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert!(outcome.0.blocklisted);
        let listed = storage.blocklist().list().await.expect("blocklist");
        assert_eq!(1, listed.len());
        assert_eq!(
            "rid-episode-1", listed[0].release_id,
            "the deleted episode's own release is blocklisted, not the series' newest",
        );
        assert_eq!(Some("rutracker".to_owned()), listed[0].indexer);
    }

    #[tokio::test]
    async fn an_episode_with_no_landed_grab_reports_the_opt_in_found_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (series, episode_1, _episode_2) = seeded_series(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, episode_1, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert!(!outcome.0.blocklisted);
        assert!(
            outcome.0.blocklist_unresolved,
            "an opt-in that found nothing to act on must say so",
        );
        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_failed_blocklist_write_rolls_back_the_row_delete_and_history() {
        let TestStorage { storage, dir } = storage().await;
        let (series, episode_1, _episode_2) = seeded_series(&storage).await;
        let landed = landed_grab(&storage, series, episode_1, "rid-episode-1", 1_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
        link_file(&storage, file_id, Some(landed)).await;
        let before = delete_footprint(&storage, file_id, episode_1).await;
        cider_test_support::fail_inserts(&storage, "download_blocklist").await;

        let err = delete_episode_file(
            State(storage.clone()),
            Path((series, episode_1, file_id)),
            blocklisting(&path),
        )
        .await
        .expect_err("a delete whose blocklist write fails reports an error");
        assert!(
            err.status().is_server_error(),
            "a failed blocklist write answers 5xx, got {}",
            err.status()
        );
        assert_eq!(
            before,
            delete_footprint(&storage, file_id, episode_1).await,
            "a delete whose blocklist write fails keeps the file row and adds no history row",
        );
    }

    #[tokio::test]
    async fn deleting_one_of_two_files_backing_an_episode_blocklists_that_files_release() {
        // An episode backed by two files (a dual version, or an upgrade kept
        // beside the original) blocklisted the episode's newest landed release
        // whichever file the operator deleted.
        let TestStorage { storage, dir } = storage().await;
        let (series, episode_1, _episode_2) = seeded_series(&storage).await;
        let first = landed_grab(&storage, series, episode_1, "rid-first", 1_000).await;
        let second = landed_grab(&storage, series, episode_1, "rid-second", 2_000).await;
        let (first_file, path) = seeded_file(&storage, &dir, "e1-720p.mkv", &[episode_1]).await;
        let (second_file, _path) = seeded_file(&storage, &dir, "e1-1080p.mkv", &[episode_1]).await;
        link_file(&storage, first_file, Some(first)).await;
        link_file(&storage, second_file, Some(second)).await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, episode_1, first_file)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (BLOCKLISTED, vec!["rid-first".to_owned()]),
            (outcome.0, blocklisted_releases(&storage).await),
            "the deleted file's own release is blocklisted, not the episode's newest",
        );
    }

    #[tokio::test]
    async fn an_episode_file_that_names_no_grab_blocklists_nothing_the_episode_landed() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (series, episode_1, _episode_2) = seeded_series(&storage).await;
        landed_grab(&storage, series, episode_1, "rid-landed", 1_000).await;
        let (first, first_path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
        let (second, second_path) = seeded_file(&storage, &dir, "e1b.mkv", &[episode_1]).await;
        let (library, _steps) = searching_library();

        let plain = delete_episode_file(
            State(storage.clone()),
            Path((series, episode_1, first)),
            blocklisting(&first_path),
        )
        .await
        .expect("delete");
        let another = super::delete_episode_file(
            State(Some(library)),
            State(storage.clone()),
            State(EventHub::new()),
            Path((series, episode_1, second)),
            DeleteFileParams::getting_another(&second_path.to_string_lossy(), 5),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, UNRESOLVED, Vec::<String>::new()),
            (plain.0, another.0, blocklisted_releases(&storage).await),
            "the release the episode once landed is not blamed, and the caller is told",
        );
    }

    #[tokio::test]
    async fn an_episode_file_whose_grab_is_still_open_blocklists_nothing() {
        // Blocklisting a grab that is still open would let its download, still
        // present, import the file again on the next tick.
        let TestStorage { storage, dir } = storage().await;
        let (series, episode_1, _episode_2) = seeded_series(&storage).await;
        landed_grab(&storage, series, episode_1, "rid-landed", 1_000).await;
        let open = open_grab(&storage, series, episode_1, "rid-open", 2_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
        link_file(&storage, file_id, Some(open)).await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, episode_1, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, Vec::<String>::new()),
            (outcome.0, blocklisted_releases(&storage).await),
            "a file whose own grab is still open answers unresolved and blocklists nothing",
        );
    }

    #[tokio::test]
    async fn an_episode_file_linked_to_a_missing_grab_blocklists_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (series, episode_1, _episode_2) = seeded_series(&storage).await;
        landed_grab(&storage, series, episode_1, "rid-landed", 1_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
        cider_test_support::file_grab_link::link_file_to_missing_grab(
            &storage,
            FileTable::Episode,
            file_id,
            MISSING_GRAB_ID,
        )
        .await;

        let outcome = delete_episode_file(
            State(storage.clone()),
            Path((series, episode_1, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, Vec::<String>::new()),
            (outcome.0, blocklisted_releases(&storage).await),
            "a link to a grab row that is gone answers unresolved and never falls back \
             to the episode's newest landed release",
        );
    }

    async fn landed_grab(
        storage: &Storage,
        series_id: i64,
        episode_id: i64,
        release_id: &str,
        created_at: i64,
    ) -> i64 {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                release_id: release_id.to_owned(),
                title: format!("{release_id} title"),
                indexer: Some("rutracker".to_owned()),
                download_client: 1,
                external_id: Some(format!("hash-{release_id}")),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                by: GrabbedBy::Cider,
                status: GrabStatus::Imported,
                grabbed_at: created_at,
            })
            .await
            .expect("grab");
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: Some(format!("{release_id} title")),
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: at(created_at),
            })
            .await
            .expect("history");
        grab.id
    }

    async fn open_grab(
        storage: &Storage,
        series_id: i64,
        episode_id: i64,
        release_id: &str,
        created_at: i64,
    ) -> i64 {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                release_id: release_id.to_owned(),
                title: format!("{release_id} title"),
                indexer: Some("rutracker".to_owned()),
                download_client: 1,
                external_id: Some(format!("hash-{release_id}")),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: created_at,
            })
            .await
            .expect("grab");
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: Some(format!("{release_id} title")),
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: at(created_at),
            })
            .await
            .expect("history");
        grab.id
    }

    async fn link_file(storage: &Storage, file_id: i64, grab_id: Option<i64>) {
        cider_test_support::file_grab_link::link_file_to_grab(
            storage,
            FileTable::Episode,
            file_id,
            grab_id,
        )
        .await;
    }

    fn blocklisting(listed: &std::path::Path) -> AppQuery<DeleteFileParams> {
        DeleteFileParams::echoing(false, true, &listed.to_string_lossy())
    }

    async fn blocklisted_releases(storage: &Storage) -> Vec<String> {
        storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| entry.release_id)
            .collect()
    }
}
