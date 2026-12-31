use std::path::{Path, PathBuf};
use std::sync::Arc;

use cider_core::{
    GrabTargetKind, ImdbId, LanguageCode, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    TrackerKind,
};
use cider_events::{BusConfig, EventBus};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{GrabTarget, NewMovie, NewMovieFile, Storage};
use wiremock::MockServer;

use crate::acquire::test_support::dialling_cache;

use super::MovieCollaborators;

pub(super) const UHD_COPY: &str = "Test.Movie.2024.2160p.WEB-DL.x265-GRP";
pub(super) const FOUR_K_ORDER: [QualityTier; 4] = [
    QualityTier::WebDl2160p,
    QualityTier::BluRay1080p,
    QualityTier::WebDl1080p,
    QualityTier::WebDl720p,
];
pub(super) const ROUTED_RELEASE_TITLE: &str = "Deadpool.Wolverine.2024.1080p.WEB-DL.x264-GROUP";
// Its `btih` is no info-hash, so the grab adds it without asking qBittorrent for it first.
pub(super) const ROUTED_MAGNET: &str = "magnet:?xt=urn:btih:fightclubdeadbeef";

pub(super) async fn seed_movie(storage: &Storage) -> i64 {
    seed_movie_with_imdb(storage, None).await
}

pub(super) async fn seed_movie_with_imdb(storage: &Storage, imdb_id: Option<ImdbId>) -> i64 {
    seed_movie_in(storage, imdb_id, ProfileLanguage::Any, None).await
}

pub(super) async fn seed_movie_in(
    storage: &Storage,
    imdb_id: Option<ImdbId>,
    language: ProfileLanguage,
    original_language: Option<LanguageCode>,
) -> i64 {
    let placement = Placement::seed(
        storage,
        "/data/movies",
        QualityProfile {
            language,
            ..test_util::quality_profile(
                "Test",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            )
        },
    )
    .await;
    let movie = storage
        .movies()
        .create(&NewMovie {
            imdb_id,
            original_language,
            year: Some(2024),
            runtime_minutes: Some(128),
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(533_535, "Deadpool & Wolverine", placement)
        })
        .await
        .expect("create movie");
    movie.id
}

pub(super) fn quiet_collaborators(storage: &Storage) -> Arc<MovieCollaborators> {
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let metadata = TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
        .expect("provider");
    Arc::new(MovieCollaborators::from_parts(
        storage.clone(),
        metadata,
        Arc::new(bus),
        dialling_cache(),
    ))
}

pub(super) async fn seed_indexer(storage: &Storage, server: &MockServer) {
    seed_named_indexer(storage, "primary", server).await;
}

pub(super) async fn seed_named_indexer(storage: &Storage, name: &str, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            name,
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("indexer");
}

pub(super) const fn movie_target(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Movie,
        id,
    }
}

pub(super) async fn seed_movie_wanting(
    storage: &Storage,
    root_path: &str,
    tiers: &[QualityTier],
    runtime_minutes: Option<u16>,
) -> i64 {
    let placement = Placement::seed(
        storage,
        root_path,
        test_util::quality_profile("Test", MediaType::Movies, tiers, QualityTier::WebDl1080p),
    )
    .await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(2024),
            runtime_minutes,
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(603, "Test Movie", placement)
        })
        .await
        .expect("create movie")
        .id
}

// Production's movie profile: upgrades on, up to its 4K cutoff.
pub(super) async fn seed_four_k_movie(storage: &Storage, root_path: &str) -> i64 {
    let placement = Placement::seed(
        storage,
        root_path,
        test_util::quality_profile(
            "4K",
            MediaType::Movies,
            &FOUR_K_ORDER,
            QualityTier::WebDl2160p,
        ),
    )
    .await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(2024),
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(603, "Test Movie", placement)
        })
        .await
        .expect("create movie")
        .id
}

// A file of `tier` the movie holds on disk, under a name no import gives a file.
pub(super) async fn hold_file(
    storage: &Storage,
    lib: &Path,
    movie_id: i64,
    tier: QualityTier,
) -> PathBuf {
    hold_file_as(storage, lib, movie_id, tier, "mkv").await
}

pub(super) async fn hold_file_as(
    storage: &Storage,
    lib: &Path,
    movie_id: i64,
    tier: QualityTier,
    extension: &str,
) -> PathBuf {
    let name = format!("Test Movie (2024)/Test Movie (2024) {tier:?}.{extension}");
    hold_file_named(storage, lib, movie_id, tier, &name).await
}

pub(super) async fn hold_file_named(
    storage: &Storage,
    lib: &Path,
    movie_id: i64,
    tier: QualityTier,
    name: &str,
) -> PathBuf {
    let held = lib.join(name);
    std::fs::create_dir_all(held.parent().expect("a folder")).expect("mkdir");
    std::fs::write(&held, b"the held copy").expect("write the held file");
    storage
        .movie_files()
        .insert(&NewMovieFile {
            movie_id,
            path: held.display().to_string(),
            size_bytes: 13,
            quality: tier,
            added_at: at(3_000),
            grab_id: None,
        })
        .await
        .expect("the held row");
    held
}

pub(super) async fn seed_usenet_indexer(storage: &Storage, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Newznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("indexer");
}

pub(super) async fn unfetched_nzb_host() -> MockServer {
    use wiremock::{Mock, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"<?xml version=\"1.0\"?><nzb></nzb>".as_slice(),
            "application/x-nzb",
        ))
        .expect(0)
        .mount(&server)
        .await;
    server
}
