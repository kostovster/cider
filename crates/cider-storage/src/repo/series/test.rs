use super::{
    AliasRefusal, AliasWrite, NewSeasonWithEpisodes, NewSeries, OwnedFiles, SeriesMetadataPatch,
    SeriesUpdate, StorageError, library_tx, series_by_id_tx,
};
use crate::pool::contention::run_against_a_held_write_lock;
use crate::repo::episode::NewEpisode;
use crate::repo::episode_file::NewEpisodeFile;
use crate::repo::quality_profile::NewQualityProfile;
use crate::repo::root_folder::NewRootFolder;
use crate::repo::season::NewSeason;
use crate::storage::Storage;
use crate::test_util::{self, TestStorage, at, grab_rows, storage};
use crate::where_builder::SeriesFilter;
use cider_core::{
    GrabTargetKind, ImdbId, LanguageCode, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    SeasonAirDates, Series, SeriesAlias, SeriesAliasError, SeriesDetail, SeriesStatus, TmdbId,
    TvdbId,
};
use std::collections::{BTreeSet, HashMap};

async fn relist(
    storage: &Storage,
    series_id: i64,
    children: &[NewSeasonWithEpisodes],
) -> (usize, usize) {
    let repo = storage.series();
    let stored = repo.by_id(series_id).await.expect("by_id").expect("series");
    let refreshed = repo
        .refresh(
            series_id,
            &test_util::metadata_of(&stored),
            children,
            at(2_000),
        )
        .await
        .expect("refresh")
        .expect("series");
    (refreshed.new_seasons, refreshed.new_episodes)
}

async fn rewrite(
    storage: &Storage,
    series_id: i64,
    patch: &SeriesMetadataPatch,
    secs: i64,
) -> Option<Series> {
    storage
        .series()
        .refresh(series_id, patch, &[], at(secs))
        .await
        .expect("refresh")
        .map(|refreshed| refreshed.series)
}

// Every series needs both to satisfy its foreign keys.
async fn fixtures(storage: &Storage) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/tv".to_owned(),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("root folder");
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
        .expect("quality profile");
    (root.id, profile.id)
}

fn url(raw: &str) -> url::Url {
    url::Url::parse(raw).expect("valid url")
}

fn sample(tvdb: u32, title: &str, root_folder_id: i64, quality_profile_id: i64) -> NewSeries {
    NewSeries {
        tvdb_id: TvdbId::try_from(tvdb).expect("valid tvdb id"),
        tmdb_id: Some(TmdbId::try_from(1396_u32).expect("valid tmdb id")),
        imdb_id: Some(ImdbId::try_from("tt0903747").expect("valid imdb id")),
        title: title.to_owned(),
        original_title: Some(title.to_owned()),
        original_language: None,
        year: Some(2008),
        status: SeriesStatus::Ended,
        overview: Some("A chemistry teacher...".to_owned()),
        network: Some("AMC".to_owned()),
        poster_url: Some(url("https://image.example/poster.jpg")),
        backdrop_url: Some(url("https://image.example/backdrop.jpg")),
        quality_profile_id,
        root_folder_id,
        path: Some("/data/tv/Breaking Bad".to_owned()),
        added_at: at(2_000),
    }
}

async fn add_season(storage: &Storage, series_id: i64, number: u16, monitored: bool) {
    storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number,
            monitored,
        })
        .await
        .expect("season");
}

fn episode_file(path: &str) -> NewEpisodeFile {
    test_util::episode_file(path.to_owned(), 1_000_000, None, None, at(1_000))
}

// Return `(series_id, episode_id)`.
async fn series_with_episode(storage: &Storage, tvdb: u32, root: i64, profile: i64) -> (i64, i64) {
    let mut new = sample(tvdb, "Show", root, profile);
    new.tmdb_id = None;
    let series = storage.series().create(&new).await.expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("episode");
    (series.id, episode.id)
}

#[tokio::test]
async fn create_round_trips_every_field_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let created = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(81189, loaded.tvdb_id.get());
    assert_eq!(Some(1396), loaded.tmdb_id.map(TmdbId::get));
    assert_eq!(
        Some("tt0903747"),
        loaded.imdb_id.as_ref().map(ImdbId::as_str)
    );
    assert_eq!(Some(2008), loaded.year);
    assert_eq!(SeriesStatus::Ended, loaded.status);
    assert_eq!(Some("AMC".to_owned()), loaded.network);
    assert_eq!(Some("/data/tv/Breaking Bad".to_owned()), loaded.path);
    assert_eq!(
        Some(url("https://image.example/poster.jpg")),
        loaded.poster_url,
    );
    assert_eq!(
        Some(url("https://image.example/backdrop.jpg")),
        loaded.backdrop_url,
    );
    assert_eq!(at(2_000), loaded.added_at);
    assert_eq!(None, loaded.last_search_at);
}

#[tokio::test]
async fn create_with_minimal_optional_fields() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let created = repo
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(1_u32).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: "Minimal".to_owned(),
            original_title: None,
            original_language: None,
            year: None,
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile,
            root_folder_id: root,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(None, loaded.tmdb_id);
    assert_eq!(None, loaded.imdb_id);
    assert_eq!(None, loaded.year);
    assert_eq!(None, loaded.network);
    assert_eq!(None, loaded.path);
    assert_eq!(None, loaded.poster_url);
    assert_eq!(None, loaded.backdrop_url);
    assert_eq!(SeriesStatus::Continuing, loaded.status);
}

#[tokio::test]
async fn by_tvdb_id_finds_the_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let created = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create");
    let id = TvdbId::try_from(81189_u32).expect("tvdb");
    let loaded = repo.by_tvdb_id(id).await.expect("by_tvdb").expect("some");
    assert_eq!(created.id, loaded.id);
    assert_eq!(
        None,
        repo.by_tvdb_id(TvdbId::try_from(7_u32).expect("tvdb"))
            .await
            .expect("absent"),
    );
}

#[tokio::test]
async fn count_covers_the_whole_library() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    assert_eq!(0, repo.count().await.expect("the empty count reads"));
    repo.create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("the first series is created");
    let mut second = sample(121_361, "Game of Thrones", root, profile);
    second.tmdb_id = None;
    repo.create(&second)
        .await
        .expect("the second series is created");
    assert_eq!(2, repo.count().await.expect("the series count reads"));
}

#[tokio::test]
async fn duplicate_tvdb_id_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    repo.create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("first");
    let mut dup = sample(81189, "Dup", root, profile);
    dup.tmdb_id = None;
    let err = repo
        .create(&dup)
        .await
        .expect_err("UNIQUE tvdb_id must reject a duplicate");
    assert!(
        matches!(err, StorageError::AlreadyExists(_)),
        "a duplicate tvdb_id must surface as AlreadyExists, got {err:?}",
    );
}

#[tokio::test]
async fn create_with_unknown_root_folder_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_root, profile) = fixtures(&storage).await;
    let err = storage
        .series()
        .create(&sample(81189, "Orphan", 9_999, profile))
        .await;
    assert!(err.is_err(), "unknown root_folder_id must violate the FK");
}

#[tokio::test]
async fn list_filters_by_monitored_and_status() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut watched = sample(1, "Alpha", root, profile);
    watched.status = SeriesStatus::Continuing;
    watched.tmdb_id = None;
    let alpha = repo.create(&watched).await.expect("alpha");
    // Derived monitored: a monitored season makes Alpha monitored; an
    // unmonitored season keeps Beta out of the monitored filter.
    add_season(&storage, alpha.id, 1, true).await;
    let mut ended = sample(2, "Beta", root, profile);
    ended.status = SeriesStatus::Ended;
    ended.tmdb_id = None;
    let beta = repo.create(&ended).await.expect("beta");
    add_season(&storage, beta.id, 1, false).await;

    let monitored = repo
        .list(&SeriesFilter {
            monitored: Some(true),
            ..SeriesFilter::default()
        })
        .await
        .expect("list monitored");
    assert_eq!(1, monitored.len());
    assert_eq!("Alpha", monitored[0].title);

    let continuing = repo
        .list(&SeriesFilter {
            status: Some("continuing".to_owned()),
            ..SeriesFilter::default()
        })
        .await
        .expect("list continuing");
    assert_eq!(1, continuing.len());
    assert_eq!(SeriesStatus::Continuing, continuing[0].status);
}

#[tokio::test]
async fn list_filters_by_title_contains_literally() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut a = sample(1, "Breaking Bad", root, profile);
    a.tmdb_id = None;
    repo.create(&a).await.expect("breaking bad");
    let mut b = sample(2, "Better Call Saul", root, profile);
    b.tmdb_id = None;
    repo.create(&b).await.expect("better call saul");

    let matched = repo
        .list(&SeriesFilter {
            title_contains: Some("Breaking".to_owned()),
            ..SeriesFilter::default()
        })
        .await
        .expect("list by title");
    assert_eq!(1, matched.len());
    assert_eq!("Breaking Bad", matched[0].title);

    let lowercase = repo
        .list(&SeriesFilter {
            title_contains: Some("breaking".to_owned()),
            ..SeriesFilter::default()
        })
        .await
        .expect("list by lowercase title");
    assert_eq!(1, lowercase.len(), "the title filter ignores ASCII case");

    // A wildcard char is matched literally, not as a LIKE metacharacter.
    let none = repo
        .list(&SeriesFilter {
            title_contains: Some("Break%".to_owned()),
            ..SeriesFilter::default()
        })
        .await
        .expect("list literal wildcard");
    assert!(none.is_empty(), "the % is escaped, so it matches nothing");
}

#[tokio::test]
async fn list_empty_filter_lists_all_sorted_by_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut z = sample(1, "Zeta", root, profile);
    z.tmdb_id = None;
    repo.create(&z).await.expect("zeta");
    let mut a = sample(2, "Aardvark", root, profile);
    a.tmdb_id = None;
    repo.create(&a).await.expect("aardvark");
    let all = repo.list(&SeriesFilter::default()).await.expect("list all");
    assert_eq!(2, all.len());
    assert_eq!("Aardvark", all[0].title);
    assert_eq!("Zeta", all[1].title);
}

#[tokio::test]
async fn list_monitored_orders_never_searched_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut s = sample(1, "Searched", root, profile);
    s.tmdb_id = None;
    let searched = repo.create(&s).await.expect("searched");
    add_season(&storage, searched.id, 1, true).await;
    repo.mark_searched(searched.id, at(5_000))
        .await
        .expect("mark");
    let mut n = sample(2, "Never", root, profile);
    n.tmdb_id = None;
    let never = repo.create(&n).await.expect("never");
    add_season(&storage, never.id, 1, true).await;
    // Derived monitored: an all-off show (an unmonitored season) is
    // excluded from list_monitored exactly as a stored monitored=false was.
    let mut u = sample(3, "Unmonitored", root, profile);
    u.tmdb_id = None;
    let unmonitored = repo.create(&u).await.expect("unmonitored");
    add_season(&storage, unmonitored.id, 1, false).await;

    let candidates = repo.list_monitored().await.expect("list monitored");
    assert_eq!(2, candidates.len(), "unmonitored excluded");
    assert_eq!(never.id, candidates[0].id, "never-searched sorts first");
    assert_eq!(searched.id, candidates[1].id);
}

// An episode switched on under a season left off is the state the
// per-episode switch leaves behind.
#[tokio::test]
async fn a_series_whose_only_monitored_row_is_an_episode_reads_monitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let new = NewSeries {
        tmdb_id: None,
        ..sample(1, "Leaf Only", root, profile)
    };
    let leaf = series_with_flags(&storage, &new, false, true).await;
    let repo = storage.series();

    assert_eq!(
        Some(true),
        repo.by_id(leaf)
            .await
            .expect("by_id")
            .map(|series| series.monitored),
        "a monitored episode makes the series monitored",
    );
    assert_eq!(
        vec![leaf],
        ids(repo.list_monitored().await.expect("list monitored")),
        "the search loop walks it",
    );
    assert_eq!(
        vec![leaf],
        ids(repo
            .list(&SeriesFilter {
                monitored: Some(true),
                ..SeriesFilter::default()
            })
            .await
            .expect("list monitored filter")),
        "the monitored filter lists it",
    );
}

#[tokio::test]
async fn a_series_with_no_monitored_row_reads_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let new = NewSeries {
        tmdb_id: None,
        ..sample(1, "All Off", root, profile)
    };
    let off = series_with_flags(&storage, &new, false, false).await;
    let repo = storage.series();

    assert_eq!(
        Some(false),
        repo.by_id(off)
            .await
            .expect("by_id")
            .map(|series| series.monitored),
        "nothing monitored, so the series is not",
    );
    assert!(
        repo.list_monitored()
            .await
            .expect("list monitored")
            .is_empty(),
        "the search loop does not walk it",
    );
    assert_eq!(
        vec![off],
        ids(repo
            .list(&SeriesFilter {
                monitored: Some(false),
                ..SeriesFilter::default()
            })
            .await
            .expect("list unmonitored filter")),
        "the unmonitored filter lists it",
    );
}

fn monitored_flags(series: Vec<Series>) -> Vec<(i64, bool)> {
    series
        .into_iter()
        .map(|series| (series.id, series.monitored))
        .collect()
}

#[tokio::test]
async fn every_series_read_derives_monitored_from_its_children() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let fresh = |tvdb: u32, title: &str| NewSeries {
        tmdb_id: None,
        imdb_id: None,
        poster_url: None,
        ..sample(tvdb, title, root, profile)
    };
    let leaf = series_with_flags(&storage, &fresh(1, "Leaf Only"), false, true).await;
    let bare = series_with_flags(&storage, &fresh(2, "Nothing Monitored"), false, false).await;
    let repo = storage.series();
    let childless = repo.create(&fresh(3, "Childless")).await.expect("create");
    let one = |series: Option<Series>| series.map(|series| series.monitored);
    let tvdb = |raw: u32| TvdbId::try_from(raw).expect("valid tvdb id");
    let placement = SeriesUpdate {
        status: Some(SeriesStatus::Continuing),
        ..SeriesUpdate::default()
    };
    let patch = SeriesMetadataPatch {
        imdb_id: None,
        ..refreshed_series_patch()
    };

    let reads = (
        childless.monitored,
        (
            one(repo.by_id(leaf).await.expect("by_id")),
            one(repo.by_id(bare).await.expect("by_id")),
        ),
        (
            one(repo.by_tvdb_id(tvdb(1)).await.expect("by_tvdb_id")),
            one(repo.by_tvdb_id(tvdb(2)).await.expect("by_tvdb_id")),
        ),
        monitored_flags(repo.list(&SeriesFilter::default()).await.expect("list")),
        monitored_flags(repo.list_monitored().await.expect("list_monitored")),
        monitored_flags(
            repo.list_art_backfill_candidates()
                .await
                .expect("list_art_backfill_candidates"),
        ),
    );
    let mut tx = storage.pool().begin_immediate().await.expect("begin");
    let mut library = monitored_flags(library_tx(&mut tx).await.expect("library_tx"));
    library.sort_unstable();
    let in_tx = (
        library,
        series_by_id_tx(&mut tx, leaf)
            .await
            .expect("series_by_id_tx")
            .monitored,
        series_by_id_tx(&mut tx, bare)
            .await
            .expect("series_by_id_tx")
            .monitored,
    );
    tx.rollback().await.expect("rollback");
    let writes = (
        one(repo.update(leaf, &placement).await.expect("update")),
        one(repo.update(bare, &placement).await.expect("update")),
        one(rewrite(&storage, leaf, &patch, 3_000).await),
        one(rewrite(&storage, bare, &patch, 3_000).await),
    );

    assert_eq!(
        (
            (
                false,
                (Some(true), Some(false)),
                (Some(true), Some(false)),
                vec![(childless.id, false), (leaf, true), (bare, false)],
                vec![(leaf, true)],
                vec![(leaf, true), (bare, false), (childless.id, false)],
            ),
            (
                vec![(leaf, true), (bare, false), (childless.id, false)],
                true,
                false,
            ),
            (Some(true), Some(false), Some(true), Some(false)),
        ),
        (reads, in_tx, writes),
        "a series monitored only through an episode reads monitored, and one with no \
             monitored child reads unmonitored, through every series read",
    );
}

#[tokio::test]
async fn update_patches_fields_and_leaves_rest() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let created = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &SeriesUpdate {
                status: Some(SeriesStatus::Continuing),
                ..SeriesUpdate::default()
            },
        )
        .await
        .expect("update")
        .expect("some");
    // `created` has no seasons, so its derived `monitored` is already
    // `false`; the placement PATCH leaves it untouched.
    let expected = Series {
        status: SeriesStatus::Continuing,
        ..created
    };
    assert_eq!(expected, updated);
}

#[tokio::test]
async fn set_series_monitored_fans_out_to_seasons_and_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, false, 2), season_group(2, false, 1)],
        )
        .await
        .expect("create");
    assert!(
        !series.monitored,
        "an all-off show starts derived-unmonitored"
    );

    let on = storage
        .series()
        .set_series_monitored(series.id, true)
        .await
        .expect("set true")
        .expect("some");
    assert!(
        on.monitored,
        "any monitored season makes the show monitored"
    );
    // The fan-out reached every season AND every episode (mirrors the
    // per-season toggle cascade).
    let seasons = storage
        .seasons()
        .by_series(series.id)
        .await
        .expect("seasons");
    assert!(seasons.iter().all(|s| s.monitored), "all seasons monitored");
    let episodes = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes");
    assert!(
        episodes.iter().all(|e| e.monitored),
        "all episodes monitored"
    );

    let off = storage
        .series()
        .set_series_monitored(series.id, false)
        .await
        .expect("set false")
        .expect("some");
    assert!(
        !off.monitored,
        "clearing every season clears the derived flag"
    );
    let episodes = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes");
    assert!(
        episodes.iter().all(|e| !e.monitored),
        "all episodes cleared"
    );
}

#[tokio::test]
async fn set_series_monitored_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert_eq!(
        None,
        storage
            .series()
            .set_series_monitored(9_999, true)
            .await
            .expect("set"),
    );
}

#[tokio::test]
async fn set_series_monitored_true_on_an_ended_childless_show_stays_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let created = storage
        .series()
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create");
    let after = storage
        .series()
        .set_series_monitored(created.id, true)
        .await
        .expect("set")
        .expect("some");
    assert!(
        !after.monitored,
        "a show with no seasons cannot be monitored — nothing to flip",
    );
}

#[tokio::test]
async fn set_series_monitored_waits_out_a_concurrent_writer() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, false, 2)],
        )
        .await
        .expect("create");

    let on = run_against_a_held_write_lock(
        storage.pool(),
        storage.series().set_series_monitored(series.id, true),
    )
    .await
    .expect("some");
    assert!(
        on.monitored,
        "the series is monitored once the other writer commits"
    );
    let seasons = storage
        .seasons()
        .by_series(series.id)
        .await
        .expect("seasons");
    assert!(
        !seasons.is_empty() && seasons.iter().all(|s| s.monitored),
        "the season fan-out lands once the other writer commits"
    );
    let episodes = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes");
    assert!(
        !episodes.is_empty() && episodes.iter().all(|e| e.monitored),
        "the episode fan-out lands once the other writer commits"
    );
}

#[tokio::test]
async fn a_refresh_waits_out_a_concurrent_writer() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, true, 1)],
        )
        .await
        .expect("create");

    let refreshed = run_against_a_held_write_lock(
        storage.pool(),
        storage.series().refresh(
            series.id,
            &test_util::metadata_of(&series),
            &[season_group(1, true, 2)],
            at(2_000),
        ),
    )
    .await
    .expect("series");
    assert_eq!((0, 1), (refreshed.new_seasons, refreshed.new_episodes));
}

#[tokio::test]
async fn update_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let result = storage
        .series()
        .update(9_999, &SeriesUpdate::default())
        .await
        .expect("update");
    assert_eq!(None, result);
}

#[tokio::test]
async fn mark_searched_stamps_last_search_at() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let created = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create");
    repo.mark_searched(created.id, at(4_242))
        .await
        .expect("mark");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(at(4_242)), loaded.last_search_at);
}

#[tokio::test]
async fn delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let created = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create");
    let _ = repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

async fn series_with_grabs(storage: &Storage) -> (i64, grab_rows::GrabRows) {
    let (root, profile) = fixtures(storage).await;
    let repo = storage.series();
    let doomed = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create the deleted series")
        .id;
    let bystander = repo
        .create(&NewSeries {
            tmdb_id: None,
            ..sample(121_361, "Game of Thrones", root, profile)
        })
        .await
        .expect("create the bystander series")
        .id;
    let rows = grab_rows::seed(
        storage,
        &[
            grab_rows::target(GrabTargetKind::Series, doomed),
            grab_rows::target(GrabTargetKind::Series, bystander),
            grab_rows::target(GrabTargetKind::Movie, doomed),
        ],
    )
    .await;
    (doomed, rows)
}

#[tokio::test]
async fn a_series_delete_that_fails_leaves_its_grabs_and_blocklist_rows_as_they_were() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (doomed, seeded) = series_with_grabs(&storage).await;
    grab_rows::arm_delete_fault(&storage, "series").await;
    let failed = storage.series().delete(doomed).await.is_err();
    let after_failure = grab_rows::read_back(&storage).await;
    grab_rows::clear_delete_fault(&storage, "series").await;

    let _ = storage
        .series()
        .delete(doomed)
        .await
        .expect("the retried delete");

    assert_eq!(
        (
            true,
            seeded.clone(),
            grab_rows::after_delete(seeded, &[grab_rows::target(GrabTargetKind::Series, doomed)]),
        ),
        (failed, after_failure, grab_rows::read_back(&storage).await),
        "a series delete whose row delete fails retires and detaches nothing, in one \
             transaction with the delete; the retry does both",
    );
}

#[tokio::test]
async fn delete_sweeps_exclusively_owned_episode_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let (series_id, episode_id) = series_with_episode(&storage, 1, root, profile).await;
    let file = storage
        .episode_files()
        .create(&episode_file("/data/tv/s01e01.mkv"))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[episode_id])
        .await
        .expect("attach");

    let _ = storage.series().delete(series_id).await.expect("delete");

    assert_eq!(
        None,
        storage.episode_files().by_id(file.id).await.expect("by_id"),
        "a file backing only the deleted series' episode is swept away",
    );
}

#[tokio::test]
async fn delete_keeps_a_file_shared_with_another_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let (series_a, episode_a) = series_with_episode(&storage, 1, root, profile).await;
    let (_series_b, episode_b) = series_with_episode(&storage, 2, root, profile).await;
    let file = storage
        .episode_files()
        .create(&episode_file("/data/tv/shared.mkv"))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[episode_a, episode_b])
        .await
        .expect("attach");

    let _ = storage.series().delete(series_a).await.expect("delete");

    assert!(
        storage
            .episode_files()
            .by_id(file.id)
            .await
            .expect("by_id")
            .is_some(),
        "a file still backing another series' episode survives the sweep",
    );
}

#[tokio::test]
async fn owned_file_paths_lists_the_files_a_delete_would_sweep() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let (series_a, episode_a) = series_with_episode(&storage, 1, root, profile).await;
    let (_series_b, episode_b) = series_with_episode(&storage, 2, root, profile).await;
    for (path, episodes) in [
        ("/data/tv/owned.mkv", vec![episode_a]),
        ("/data/tv/shared.mkv", vec![episode_a, episode_b]),
        ("/data/tv/other.mkv", vec![episode_b]),
    ] {
        let file = storage
            .episode_files()
            .create(&episode_file(path))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &episodes)
            .await
            .expect("attach");
    }

    assert_eq!(
        vec!["/data/tv/owned.mkv".to_owned()],
        storage
            .series()
            .owned_file_paths(series_a)
            .await
            .expect("owned paths"),
        "only a file backing no other series' episode goes with the series",
    );
}

#[tokio::test]
async fn owned_files_counts_and_sums_only_what_a_delete_would_sweep() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let (series_a, episode_a) = series_with_episode(&storage, 1, root, profile).await;
    let (_series_b, episode_b) = series_with_episode(&storage, 2, root, profile).await;
    for (path, episodes) in [
        ("/data/tv/owned.mkv", vec![episode_a]),
        ("/data/tv/shared.mkv", vec![episode_a, episode_b]),
        ("/data/tv/other.mkv", vec![episode_b]),
    ] {
        let file = storage
            .episode_files()
            .create(&episode_file(path))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &episodes)
            .await
            .expect("attach");
    }

    assert_eq!(
        OwnedFiles {
            count: 1,
            size_bytes: 1_000_000,
        },
        storage
            .series()
            .owned_files(series_a)
            .await
            .expect("owned files"),
        "the file shared with another series is neither counted nor summed",
    );
}

#[tokio::test]
async fn owned_files_of_a_series_with_no_file_is_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let (series_id, _episode) = series_with_episode(&storage, 1, root, profile).await;

    assert_eq!(
        OwnedFiles {
            count: 0,
            size_bytes: 0,
        },
        storage
            .series()
            .owned_files(series_id)
            .await
            .expect("owned files"),
    );
}

#[tokio::test]
async fn delete_leaves_a_preexisting_orphan_untouched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let (series_id, _episode) = series_with_episode(&storage, 1, root, profile).await;
    // A linkless orphan. The per-delete sweep targets only the deleted series' files,
    // so an unrelated orphan is untouched by an unrelated series delete.
    let orphan = storage
        .episode_files()
        .create(&episode_file("/data/tv/orphan.mkv"))
        .await
        .expect("orphan");

    let _ = storage.series().delete(series_id).await.expect("delete");

    assert!(
        storage
            .episode_files()
            .by_id(orphan.id)
            .await
            .expect("by_id")
            .is_some(),
        "a pre-existing linkless orphan is not swept by an unrelated series delete",
    );
}

// The `season_id` carried on each episode is a placeholder the atomic insert ignores (it keys to the freshly-inserted season id).
fn season_group(number: u16, monitored: bool, episodes: u16) -> NewSeasonWithEpisodes {
    NewSeasonWithEpisodes {
        season: NewSeason {
            series_id: 0,
            number,
            monitored,
        },
        episodes: (1..=episodes)
            .map(|n| NewEpisode {
                series_id: 0,
                season_id: 0,
                number: n,
                absolute_number: Some(n),
                title: Some(format!("S{number:02}E{n:02}")),
                aired_at: Some(at(1_000)),
                monitored,
            })
            .collect(),
    }
}

#[tokio::test]
async fn create_with_children_persists_series_seasons_and_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let groups = vec![season_group(1, false, 2), season_group(2, true, 3)];
    let series = storage
        .series()
        .create_with_children(&sample(81189, "Breaking Bad", root, profile), &groups)
        .await
        .expect("atomic add");
    assert_eq!(81189, series.tvdb_id.get());
    // Artwork round-trips through the atomic create + read-back.
    assert_eq!(
        Some(url("https://image.example/poster.jpg")),
        series.poster_url,
    );
    let reloaded = storage
        .series()
        .by_id(series.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(series.poster_url, reloaded.poster_url);
    assert_eq!(series.backdrop_url, reloaded.backdrop_url);

    let seasons = storage
        .seasons()
        .by_series(series.id)
        .await
        .expect("seasons");
    assert_eq!(
        vec![1, 2],
        seasons.iter().map(|s| s.number).collect::<Vec<_>>()
    );
    // The per-season monitor flag carried through.
    assert!(!seasons[0].monitored, "season 1 is unmonitored");
    assert!(seasons[1].monitored, "season 2 is monitored");

    let episodes = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes");
    assert_eq!(5, episodes.len(), "2 + 3 episodes landed");
    // Each episode is keyed to the surrogate id of its own inserted season,
    // not the placeholder the caller passed in.
    for episode in &episodes {
        assert!(
            seasons.iter().any(|s| s.id == episode.season_id),
            "every episode keys to one of the inserted seasons",
        );
    }
}

#[tokio::test]
async fn create_with_children_rolls_back_fully_on_a_mid_sequence_failure() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    // Force a constraint violation deep in the sequence: the second episode
    // of season 1 duplicates the first's `(season_id, number)`. The series
    // row and the season row are inserted first, so a non-atomic add would
    // leave them orphaned.
    let mut bad = season_group(1, true, 1);
    let dup = bad.episodes[0].clone();
    bad.episodes.push(dup);

    let err = storage
        .series()
        .create_with_children(&sample(81189, "Breaking Bad", root, profile), &[bad])
        .await
        .expect_err("a duplicate episode number must abort the add");
    assert!(
        matches!(err, StorageError::AlreadyExists(_)),
        "expected AlreadyExists, got {err:?}",
    );

    // The whole add rolled back: NO series row survives, so nothing was
    // committed and the unique tvdb_id is free for a retry.
    assert_eq!(
        None,
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(81189_u32).expect("tvdb"))
            .await
            .expect("by_tvdb_id"),
        "the orphaned series row must have rolled back",
    );

    // The retry on the same tvdb_id now succeeds (proving no orphan blocks it).
    let retried = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, true, 2)],
        )
        .await
        .expect("retry after rollback succeeds");
    assert_eq!(81189, retried.tvdb_id.get());
    assert_eq!(
        2,
        storage
            .episodes()
            .by_series(retried.id)
            .await
            .expect("episodes")
            .len(),
    );
}

#[tokio::test]
async fn create_with_children_names_the_season_it_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = sample(81189, "Breaking Bad", root, profile);

    let err = storage
        .series()
        .create_with_children(
            &series,
            &[season_group(1, true, 1), season_group(1, true, 1)],
        )
        .await
        .expect_err("a second season 1 must abort the add");
    // The add rolled back, so the retry's series takes the id the refused add had.
    let retried = storage
        .series()
        .create_with_children(&series, &[season_group(1, true, 1)])
        .await
        .expect("retry after rollback succeeds");

    let StorageError::AlreadyExists(entity) = err else {
        panic!("expected AlreadyExists, got {err:?}");
    };
    assert_eq!(
        format!("season series {} number 1", retried.id),
        entity,
        "the refusal names the inserted series and the season number",
    );
}

#[tokio::test]
async fn create_with_children_names_the_episode_it_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = sample(81189, "Breaking Bad", root, profile);
    let mut bad = season_group(1, true, 1);
    let dup = bad.episodes[0].clone();
    bad.episodes.push(dup);

    let err = storage
        .series()
        .create_with_children(&series, &[bad])
        .await
        .expect_err("a duplicate episode number must abort the add");
    // The add rolled back, so the retry's season takes the id the refused add had.
    let retried = storage
        .series()
        .create_with_children(&series, &[season_group(1, true, 1)])
        .await
        .expect("retry after rollback succeeds");
    let season = storage
        .seasons()
        .by_series(retried.id)
        .await
        .expect("seasons")
        .remove(0);

    let StorageError::AlreadyExists(entity) = err else {
        panic!("expected AlreadyExists, got {err:?}");
    };
    assert_eq!(
        format!("episode season {} number 1", season.id),
        entity,
        "the refusal names the inserted season and the episode number",
    );
}

#[tokio::test]
async fn titles_for_names_only_the_series_asked_for() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut ids = Vec::new();
    for (tvdb_id, title) in [(1, "Severance"), (2, "Dark"), (3, "Andor")] {
        let series = NewSeries {
            tmdb_id: None,
            imdb_id: None,
            ..sample(tvdb_id, title, root, profile)
        };
        ids.push(repo.create(&series).await.expect("series").id);
    }

    let titles = repo
        .titles_for(&[ids[2], ids[0], 9_999])
        .await
        .expect("titles_for");

    assert_eq!(
        HashMap::from([
            (ids[0], "Severance".to_owned()),
            (ids[2], "Andor".to_owned()),
        ]),
        titles,
        "a series not asked for and an id of no series have no entry",
    );
}

#[tokio::test]
async fn posters_for_returns_posters_only_for_series_that_have_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let with_poster = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("with poster");
    let mut bare = sample(1399, "Game of Thrones", root, profile);
    bare.poster_url = None;
    bare.tmdb_id = None;
    bare.imdb_id = None;
    let bare = repo.create(&bare).await.expect("no poster");

    let posters = repo
        .posters_for(&[with_poster.id, bare.id, 9_999])
        .await
        .expect("posters_for");
    assert_eq!(
        Some(&"https://image.example/poster.jpg".to_owned()),
        posters.get(&with_poster.id),
    );
    assert!(
        !posters.contains_key(&bare.id),
        "a series with no stored poster is absent from the map",
    );
    assert!(
        !posters.contains_key(&9_999),
        "an absent series id is absent from the map",
    );
    assert_eq!(1, posters.len());
}

#[tokio::test]
async fn posters_for_empty_slice_touches_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        storage
            .series()
            .posters_for(&[])
            .await
            .expect("posters_for")
            .is_empty()
    );
}

// A metadata patch that differs from `sample` in every metadata column — including `status` and `network`, which ARE provider-derived.
fn refreshed_series_patch() -> SeriesMetadataPatch {
    SeriesMetadataPatch {
        imdb_id: Some(ImdbId::try_from("tt1111111").expect("valid imdb id")),
        title: "Breaking Bad (Remastered)".to_owned(),
        original_title: Some("Breaking Bad OG".to_owned()),
        original_language: None,
        year: Some(2009),
        status: SeriesStatus::Continuing,
        overview: Some("A refreshed synopsis.".to_owned()),
        network: Some("Netflix".to_owned()),
        poster_url: Some(url("https://image.example/new-poster.jpg")),
        backdrop_url: Some(url("https://image.example/new-backdrop.jpg")),
    }
}

fn code(raw: &str) -> LanguageCode {
    LanguageCode::parse(raw).expect("valid language code")
}

async fn series_in(storage: &Storage, original_language: Option<&str>) -> NewSeries {
    let (root, profile) = fixtures(storage).await;
    NewSeries {
        original_language: original_language.map(code),
        ..sample(81189, "Breaking Bad", root, profile)
    }
}

async fn stored_language(storage: &Storage, id: i64) -> Option<LanguageCode> {
    storage
        .series()
        .by_id(id)
        .await
        .expect("read the series")
        .expect("the series exists")
        .original_language
}

#[tokio::test]
async fn create_round_trips_the_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = series_in(&storage, Some("ko")).await;

    let created = storage
        .series()
        .create(&series)
        .await
        .expect("create the series");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `a_refresh_overwrites_the_metadata_and_preserves_the_placement`.
    assert_eq!(
        (Some(code("ko")), Some(code("ko"))),
        (
            created.original_language,
            stored_language(&storage, created.id).await
        ),
        "create stores the original language and a read returns it",
    );
}

#[tokio::test]
async fn create_with_children_round_trips_the_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = series_in(&storage, Some("ko")).await;

    let created = storage
        .series()
        .create_with_children(&series, &[season_group(1, true, 2)])
        .await
        .expect("add the series with its children");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `a_refresh_overwrites_the_metadata_and_preserves_the_placement`.
    assert_eq!(
        (Some(code("ko")), Some(code("ko"))),
        (
            created.original_language,
            stored_language(&storage, created.id).await
        ),
        "the atomic add stores the original language and a read returns it",
    );
}

#[tokio::test]
async fn list_returns_the_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = series_in(&storage, Some("it")).await;
    let id = storage
        .series()
        .create(&series)
        .await
        .expect("create the series")
        .id;

    let listed = storage
        .series()
        .list(&SeriesFilter::default())
        .await
        .expect("list the series");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `a_refresh_overwrites_the_metadata_and_preserves_the_placement`.
    assert_eq!(
        vec![(id, Some(code("it")))],
        listed
            .into_iter()
            .map(|series| (series.id, series.original_language))
            .collect::<Vec<_>>(),
        "the dynamic list read returns the stored original language",
    );
}

#[tokio::test]
async fn a_refresh_writes_a_supplied_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = series_in(&storage, Some("it")).await;
    let id = storage
        .series()
        .create(&series)
        .await
        .expect("create the series")
        .id;
    let patch = SeriesMetadataPatch {
        original_language: Some(code("en")),
        ..refreshed_series_patch()
    };

    let updated = rewrite(&storage, id, &patch, 9_000)
        .await
        .expect("the refreshed series exists");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `a_refresh_overwrites_the_metadata_and_preserves_the_placement`.
    assert_eq!(
        (Some(code("en")), Some(code("en"))),
        (
            updated.original_language,
            stored_language(&storage, id).await
        ),
        "a refresh whose provider supplies an original language overwrites the stored one",
    );
}

#[tokio::test]
async fn a_refresh_keeps_the_stored_language_when_the_provider_has_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = series_in(&storage, Some("en")).await;
    let id = storage
        .series()
        .create(&series)
        .await
        .expect("create the series")
        .id;
    let patch = SeriesMetadataPatch {
        original_language: None,
        ..refreshed_series_patch()
    };

    let updated = rewrite(&storage, id, &patch, 9_000)
        .await
        .expect("the refreshed series exists");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `a_refresh_overwrites_the_metadata_and_preserves_the_placement`.
    assert_eq!(
        (Some(code("en")), Some(code("en"))),
        (
            updated.original_language,
            stored_language(&storage, id).await
        ),
        "a refresh whose provider has no original language keeps the stored one",
    );
}

#[tokio::test]
async fn an_unreadable_stored_original_language_is_malformed_data() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = series_in(&storage, None).await;
    let id = storage
        .series()
        .create(&series)
        .await
        .expect("create the series")
        .id;
    sqlx::query("UPDATE series SET original_language = 'kor' WHERE id = ?1")
        .bind(id)
        .execute(storage.pool().write())
        .await
        .expect("store an unreadable original language");

    let read = storage.series().by_id(id).await;

    assert!(
        matches!(read, Err(StorageError::MalformedData(ref message)) if message.contains("kor")),
        "a stored original language that is not two letters is malformed data, got {read:?}",
    );
}

#[tokio::test]
async fn a_title_that_is_not_utf8_fails_the_list_not_the_task() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = series_in(&storage, None).await;
    let id = storage
        .series()
        .create(&series)
        .await
        .expect("create the series")
        .id;
    sqlx::query("UPDATE series SET title = CAST(X'FF' AS TEXT) WHERE id = ?1")
        .bind(id)
        .execute(storage.pool().write())
        .await
        .expect("store a title that is not UTF-8");

    let read = storage.series().list(&SeriesFilter::default()).await;

    assert!(
        matches!(
            read,
            Err(StorageError::Query {
                source: sqlx::Error::ColumnDecode { .. }
            })
        ),
        "a stored title that is not UTF-8 fails the list with a decode error, got {read:?}",
    );
}

fn detail_in(language: &str) -> SeriesDetail {
    SeriesDetail {
        title: "Squid Game".to_owned(),
        original_title: Some("오징어 게임".to_owned()),
        year: Some(2021),
        status: SeriesStatus::Continuing,
        overview: None,
        imdb_id: None,
        tmdb_id: None,
        tvdb_id: None,
        genres: Vec::new(),
        network: None,
        poster_url: None,
        backdrop_url: None,
        original_language: Some(language.to_owned()),
        trailer_key: None,
        cast: Vec::new(),
        certification: None,
    }
}

#[test]
fn the_metadata_patch_parses_the_detail_language() {
    // Only `original_language` is compared; the other patch fields are copied
    // from the detail unchanged.
    assert_eq!(
        (Some(code("ko")), None),
        (
            SeriesMetadataPatch::from(&detail_in("ko")).original_language,
            SeriesMetadataPatch::from(&detail_in("kor")).original_language,
        ),
        "the patch carries a two-letter detail language as a code and an unreadable one \
             as unknown",
    );
}

// Episode-sync candidates are the monitored, not-ended series due as
// of the cutoff, least-recently-refreshed first (never-refreshed rows lead),
// capped at the limit.
#[tokio::test]
async fn episode_sync_candidates_filter_order_and_cap() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let continuing = |tvdb: u32, title: &str| {
        let mut series = sample(tvdb, title, root, profile);
        series.status = SeriesStatus::Continuing;
        series.tmdb_id = None;
        series.imdb_id = None;
        series
    };
    let never = repo.create(&continuing(1, "Never")).await.expect("never");
    let stale = repo.create(&continuing(2, "Stale")).await.expect("stale");
    let fresh = repo.create(&continuing(3, "Fresh")).await.expect("fresh");
    let ended = repo
        .create(&sample(4, "Ended", root, profile))
        .await
        .expect("ended");
    let unmonitored = repo
        .create(&continuing(5, "Unmonitored"))
        .await
        .expect("unmonitored");
    // Derived monitored: every candidate that must be monitored gets a
    // monitored season; the `unmonitored` show gets an unmonitored one, and
    // `ended` (excluded by status) an unmonitored one too. `fresh` is monitored
    // but excluded by recency.
    for series_id in [never.id, stale.id, fresh.id] {
        add_season(&storage, series_id, 1, true).await;
    }
    add_season(&storage, ended.id, 1, false).await;
    add_season(&storage, unmonitored.id, 1, false).await;
    // `stale` refreshed long before the cutoff, `fresh` after it. The patch
    // keeps status continuing so only recency separates them.
    rewrite(&storage, stale.id, &refreshed_series_patch(), 1_000).await;
    rewrite(&storage, fresh.id, &refreshed_series_patch(), 9_000).await;

    let due = repo
        .list_episode_sync_candidates(at(5_000), 10)
        .await
        .expect("candidates");
    let ids: Vec<i64> = due.iter().map(|series| series.id).collect();
    assert_eq!(
        vec![never.id, stale.id],
        ids,
        "never-refreshed leads, then least-recently-refreshed; fresh/ended/unmonitored excluded",
    );
    assert!(!ids.contains(&fresh.id));
    assert!(!ids.contains(&ended.id));
    assert!(!ids.contains(&unmonitored.id));

    let capped = repo
        .list_episode_sync_candidates(at(5_000), 1)
        .await
        .expect("capped candidates");
    assert_eq!(
        vec![never.id],
        capped.iter().map(|series| series.id).collect::<Vec<_>>(),
        "the cap keeps the head of the ordering",
    );
}

// A continuing series monitored only by an episode switched on
// under a season left off is a monitored series, so episode sync keeps its
// list fresh; one with nothing monitored is not synced.
#[tokio::test]
async fn episode_sync_candidates_admit_a_series_monitored_only_by_an_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let continuing = |tvdb: u32, title: &str| NewSeries {
        status: SeriesStatus::Continuing,
        tmdb_id: None,
        imdb_id: None,
        ..sample(tvdb, title, root, profile)
    };
    let leaf = series_with_flags(&storage, &continuing(1, "Leaf Only"), false, true).await;
    series_with_flags(&storage, &continuing(2, "All Off"), false, false).await;

    assert_eq!(
        vec![leaf],
        ids(storage
            .series()
            .list_episode_sync_candidates(at(5_000), 10)
            .await
            .expect("candidates")),
        "the episode-monitored series is due; the all-off one is not",
    );
}

// A monitored upcoming series is still having its schedule filled in and will
// turn continuing at its premiere, so episode sync refreshes it; a monitored
// ended one is excluded by its status alone.
#[tokio::test]
async fn episode_sync_candidates_admit_an_upcoming_series_and_exclude_an_ended_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let with_status = |tvdb: u32, title: &str, status: SeriesStatus| NewSeries {
        status,
        tmdb_id: None,
        imdb_id: None,
        ..sample(tvdb, title, root, profile)
    };
    let upcoming = series_with_flags(
        &storage,
        &with_status(1, "Upcoming", SeriesStatus::Upcoming),
        true,
        true,
    )
    .await;
    series_with_flags(
        &storage,
        &with_status(2, "Ended", SeriesStatus::Ended),
        true,
        true,
    )
    .await;

    assert_eq!(
        vec![upcoming],
        ids(storage
            .series()
            .list_episode_sync_candidates(at(5_000), 10)
            .await
            .expect("candidates")),
        "the monitored upcoming series is due; the monitored ended one is not",
    );
}

// A refresh overwrites exactly the metadata columns (status and
// network included) and preserves the operator-owned placement + identity.
// The whole-value assertion proves both halves — every metadata field equals
// the patch, every other field (tvdb_id / tmdb_id / monitored / placement /
// path / added_at) equals the created series via the `..created` remainder.
#[tokio::test]
async fn a_refresh_overwrites_the_metadata_and_preserves_the_placement() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let created = repo
        .create(&sample(81189, "Breaking Bad", root, profile))
        .await
        .expect("create");
    let patch = refreshed_series_patch();
    let updated = rewrite(&storage, created.id, &patch, 9_000)
        .await
        .expect("some");
    let expected = Series {
        imdb_id: patch.imdb_id.clone(),
        title: patch.title.clone(),
        original_title: patch.original_title.clone(),
        year: patch.year,
        status: patch.status,
        overview: patch.overview.clone(),
        network: patch.network.clone(),
        poster_url: patch.poster_url.clone(),
        backdrop_url: patch.backdrop_url.clone(),
        ..created
    };
    assert_eq!(expected, updated);
}

// The metadata_refreshed_at stamp is what removes a poster-less series
// from the art-backfill candidate set — the patch keeps poster NULL, so only
// the stamp can drop it.
#[tokio::test]
async fn a_refresh_s_stamp_removes_the_backfill_candidate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut bare = sample(81189, "Breaking Bad", root, profile);
    bare.poster_url = None;
    let created = repo.create(&bare).await.expect("create");
    assert!(
        repo.list_art_backfill_candidates()
            .await
            .expect("candidates")
            .iter()
            .any(|series| series.id == created.id),
        "a poster-less, never-refreshed series starts as a backfill candidate",
    );

    let mut patch = refreshed_series_patch();
    patch.poster_url = None;
    rewrite(&storage, created.id, &patch, 9_000)
        .await
        .expect("some");

    assert!(
        !repo
            .list_art_backfill_candidates()
            .await
            .expect("candidates")
            .iter()
            .any(|series| series.id == created.id),
        "the metadata_refreshed_at stamp removes the series from the candidate set",
    );
}

// A second run over an already-present season/episode tree inserts
// nothing and reports zero counts (idempotent) — no duplicate rows.
#[tokio::test]
async fn a_second_overlapping_refresh_inserts_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, true, 2)],
        )
        .await
        .expect("create");

    assert_eq!(
        (0, 0),
        relist(&storage, series.id, &[season_group(1, true, 2)]).await,
    );
    assert_eq!(
        1,
        storage
            .seasons()
            .by_series(series.id)
            .await
            .expect("seasons")
            .len(),
        "no duplicate season rows",
    );
    assert_eq!(
        2,
        storage
            .episodes()
            .by_series(series.id)
            .await
            .expect("episodes")
            .len(),
        "no duplicate episode rows",
    );
}

fn dated_group(number: u16, monitored: bool, aired_at: &[Option<i64>]) -> NewSeasonWithEpisodes {
    let mut group = season_group(number, monitored, 1);
    let episode = group.episodes[0].clone();
    group.episodes = (1..)
        .zip(aired_at)
        .map(|(number, aired_at)| NewEpisode {
            number,
            aired_at: aired_at.map(at),
            ..episode.clone()
        })
        .collect();
    group
}

async fn season_flags(storage: &Storage, series_id: i64) -> Vec<(u16, bool, Vec<bool>)> {
    let episodes = storage
        .episodes()
        .by_series(series_id)
        .await
        .expect("episodes");
    storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons")
        .into_iter()
        .map(|season| {
            let flags = episodes
                .iter()
                .filter(|episode| episode.season_id == season.id)
                .map(|episode| episode.monitored)
                .collect();
            (season.number, season.monitored, flags)
        })
        .collect()
}

fn continuing(tvdb: u32, title: &str, root: i64, profile: i64) -> NewSeries {
    NewSeries {
        status: SeriesStatus::Continuing,
        tmdb_id: None,
        imdb_id: None,
        ..sample(tvdb, title, root, profile)
    }
}

#[tokio::test]
async fn a_new_season_takes_the_switch_not_the_other_seasons() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut flags = Vec::new();
    for (tvdb, held_monitored, switch) in [(1, true, false), (2, false, true)] {
        let series = repo
            .create_with_children(
                &continuing(tvdb, &format!("Series {tvdb}"), root, profile),
                &[season_group(1, held_monitored, 1)],
            )
            .await
            .expect("create");
        repo.set_new_seasons_monitored(series.id, switch, at(2_000))
            .await
            .expect("set the switch");
        assert_eq!(
            (1, 2),
            relist(
                &storage,
                series.id,
                &[season_group(1, !switch, 2), season_group(2, !switch, 1)],
            )
            .await,
        );
        flags.push(season_flags(&storage, series.id).await);
    }

    assert_eq!(
        vec![
            vec![(1, true, vec![true, true]), (2, false, vec![false])],
            vec![(1, false, vec![false, false]), (2, true, vec![true])],
        ],
        flags,
        "a new season follows the switch alone, whatever the held season and the input say, \
             and a new episode of a held season follows that season",
    );
}

#[tokio::test]
async fn a_new_specials_season_arrives_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let series = repo
        .create_with_new_seasons(&continuing(1, "Show", root, profile), &[])
        .await
        .expect("create");
    relist(
        &storage,
        series.id,
        &[season_group(0, true, 1), season_group(1, false, 1)],
    )
    .await;

    assert_eq!(
        vec![(0, false, vec![false]), (1, true, vec![true])],
        season_flags(&storage, series.id).await,
    );
}

const NOW: i64 = 5_000;

// The specials, a season that started with one episode still to air, one that
// starts later, and one with no date.
fn started_dated_and_undated(monitored: bool) -> Vec<NewSeasonWithEpisodes> {
    vec![
        dated_group(0, monitored, &[Some(NOW + 1), None]),
        dated_group(1, monitored, &[Some(NOW), Some(NOW + 1), None]),
        dated_group(2, monitored, &[Some(NOW + 1), None]),
        dated_group(3, monitored, &[None]),
    ]
}

#[tokio::test]
async fn the_switch_sets_only_the_seasons_yet_to_start() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let mut flags = Vec::new();
    for (tvdb, switch) in [(1, true), (2, false)] {
        let series = repo
            .create_with_children(
                &continuing(tvdb, &format!("Series {tvdb}"), root, profile),
                &started_dated_and_undated(!switch),
            )
            .await
            .expect("create");
        repo.set_new_seasons_monitored(series.id, switch, at(NOW))
            .await
            .expect("set the switch");
        flags.push((
            repo.monitors_new_seasons(series.id).await.expect("read"),
            season_flags(&storage, series.id).await,
        ));
    }

    let after = |switch: bool| {
        (
            Some(switch),
            vec![
                (0, !switch, vec![!switch; 2]),
                (1, !switch, vec![!switch; 3]),
                (2, switch, vec![switch; 2]),
                (3, switch, vec![switch]),
            ],
        )
    };
    assert_eq!(
        vec![after(true), after(false)],
        flags,
        "either way a season that has started and the specials keep every flag",
    );
}

#[tokio::test]
async fn yet_to_start_reads_as_the_air_dates_do() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let series = repo
        .create_with_children(
            &continuing(1, "Show", root, profile),
            &started_dated_and_undated(false),
        )
        .await
        .expect("create");
    repo.set_new_seasons_monitored(series.id, true, at(NOW))
        .await
        .expect("set the switch");

    let episodes = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes");
    let dates = SeasonAirDates::from_episodes(&episodes);
    let seasons = storage
        .seasons()
        .by_series(series.id)
        .await
        .expect("seasons");
    assert_eq!(
        seasons
            .iter()
            .map(|season| season.number != 0 && !dates.airing(season.id, None).has_aired(at(NOW)))
            .collect::<Vec<_>>(),
        seasons
            .iter()
            .map(|season| season.monitored)
            .collect::<Vec<_>>(),
        "the switch sets the seasons the page calls yet to start, and no other",
    );
}

#[tokio::test]
async fn a_series_created_with_its_new_seasons_monitors_those_yet_to_start() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let series = repo
        .create_with_new_seasons(
            &NewSeries {
                added_at: at(NOW),
                ..continuing(1, "Show", root, profile)
            },
            &started_dated_and_undated(false),
        )
        .await
        .expect("create");

    assert_eq!(
        (
            true,
            Some(true),
            vec![
                (0, false, vec![false; 2]),
                (1, false, vec![false; 3]),
                (2, true, vec![true; 2]),
                (3, true, vec![true]),
            ],
        ),
        (
            series.monitored,
            repo.monitors_new_seasons(series.id).await.expect("read"),
            season_flags(&storage, series.id).await,
        ),
    );
}

#[tokio::test]
async fn a_followed_series_is_monitored_and_due_a_sync_with_no_season_on() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let followed = series_with_flags(
        &storage,
        &continuing(1, "Followed", root, profile),
        false,
        false,
    )
    .await;
    series_with_flags(&storage, &continuing(2, "Not", root, profile), false, false).await;
    repo.set_new_seasons_monitored(followed, true, at(NOW))
        .await
        .expect("set the switch");

    let filtered = SeriesFilter {
        monitored: Some(true),
        ..SeriesFilter::default()
    };
    assert_eq!(
        [vec![followed], vec![followed], vec![followed]],
        [
            ids(repo.list_monitored().await.expect("list_monitored")),
            ids(repo.list(&filtered).await.expect("list")),
            ids(repo
                .list_episode_sync_candidates(at(NOW), 10)
                .await
                .expect("candidates")),
        ],
    );
}

#[tokio::test]
async fn an_ended_series_ignores_the_switch() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let ended = series_with_flags(&storage, &sample(1, "Ended", root, profile), false, false).await;
    repo.set_new_seasons_monitored(ended, true, at(NOW))
        .await
        .expect("set the switch");

    assert_eq!(
        (Some(false), Vec::new()),
        (
            repo.by_id(ended)
                .await
                .expect("by_id")
                .map(|series| series.monitored),
            ids(repo.list_monitored().await.expect("list_monitored")),
        ),
    );
}

#[tokio::test]
async fn unmonitoring_a_series_turns_its_new_seasons_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.series();
    let series = repo
        .create_with_new_seasons(
            &continuing(1, "Show", root, profile),
            &[season_group(1, true, 1)],
        )
        .await
        .expect("create");
    let off = repo
        .set_series_monitored(series.id, false)
        .await
        .expect("unmonitor")
        .expect("the series");
    let off = (
        off.monitored,
        repo.monitors_new_seasons(series.id).await.expect("read"),
    );
    repo.set_series_monitored(series.id, true)
        .await
        .expect("monitor");

    assert_eq!(
        ((false, Some(false)), Some(true)),
        (
            off,
            repo.monitors_new_seasons(series.id).await.expect("read")
        ),
    );
}

#[tokio::test]
async fn the_switch_of_an_unknown_series_reads_and_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.series();
    repo.set_new_seasons_monitored(9_999, true, at(NOW))
        .await
        .expect("a no-op");
    assert_eq!(None, repo.monitors_new_seasons(9_999).await.expect("read"));
}

// An episode already in the library has its title / aired_at /
// absolute_number updated IN PLACE. Its surrogate id never changes, so its
// episode_file_episodes link survives.
#[tokio::test]
async fn a_refresh_updates_an_existing_episode_in_place_keeping_id_and_file_link() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, true, 1)],
        )
        .await
        .expect("create");
    let original = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes")
        .into_iter()
        .next()
        .expect("one episode");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/Breaking Bad/S01E01.mkv".to_owned(),
            1_000_000,
            Some(QualityTier::WebDl1080p),
            None,
            at(3_000),
        ))
        .await
        .expect("episode file");
    storage
        .episode_files()
        .attach(file.id, &[original.id])
        .await
        .expect("attach");

    // Same (season, number) identity, but renamed / re-dated / re-numbered.
    let renamed = NewSeasonWithEpisodes {
        season: NewSeason {
            series_id: 0,
            number: 1,
            monitored: true,
        },
        episodes: vec![NewEpisode {
            series_id: 0,
            season_id: 0,
            number: original.number,
            absolute_number: Some(42),
            title: Some("Pilot (Remastered)".to_owned()),
            aired_at: Some(at(5_000)),
            monitored: false,
        }],
    };
    assert_eq!(
        (0, 0),
        relist(&storage, series.id, &[renamed]).await,
        "an existing episode is updated in place, not inserted",
    );

    let reloaded = storage
        .episodes()
        .by_id(original.id)
        .await
        .expect("by_id")
        .expect("still present under its original id");
    assert_eq!(original.id, reloaded.id, "the surrogate id is stable");
    assert_eq!(Some("Pilot (Remastered)".to_owned()), reloaded.title);
    assert_eq!(Some(at(5_000)), reloaded.aired_at);
    assert_eq!(Some(42), reloaded.absolute_number);

    let backing = storage
        .episode_files()
        .for_episode(original.id)
        .await
        .expect("for_episode");
    assert_eq!(
        1,
        backing.len(),
        "the episode_file_episodes link survives the in-place update",
    );
    assert_eq!(file.id, backing[0].id);
}

// An in-place update never touches an existing row's monitored flag —
// neither the input rows' monitored nor the series' switch, off here, may flip
// the stored season / episode flags.
#[tokio::test]
async fn a_refresh_never_touches_existing_monitored_flags() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, true, 1)],
        )
        .await
        .expect("create");
    let original = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes")
        .into_iter()
        .next()
        .expect("one episode");

    relist(&storage, series.id, &[season_group(1, false, 1)]).await;

    let season = storage
        .seasons()
        .by_series(series.id)
        .await
        .expect("seasons")
        .into_iter()
        .next()
        .expect("season");
    assert!(
        season.monitored,
        "an existing season's monitored flag is never touched",
    );
    let reloaded = storage
        .episodes()
        .by_id(original.id)
        .await
        .expect("by_id")
        .expect("present");
    assert!(
        reloaded.monitored,
        "an existing episode's monitored flag is never touched",
    );
}

#[tokio::test]
async fn a_refresh_never_deletes_rows_absent_from_the_input() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, true, 2), season_group(2, true, 2)],
        )
        .await
        .expect("create");

    // Reconcile against ONLY season 1's first episode.
    relist(&storage, series.id, &[season_group(1, true, 1)]).await;

    assert_eq!(
        2,
        storage
            .seasons()
            .by_series(series.id)
            .await
            .expect("seasons")
            .len(),
        "season 2 was not deleted",
    );
    assert_eq!(
        4,
        storage
            .episodes()
            .by_series(series.id)
            .await
            .expect("episodes")
            .len(),
        "no episode was deleted",
    );
}

// The repo dedups a duplicate-containing input defensively —
// a malformed provider payload that lists the same (season, episode) twice is
// absorbed by ON CONFLICT DO NOTHING rather than aborting the run.
#[tokio::test]
async fn a_refresh_absorbs_a_duplicate_input_episode_without_aborting() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = storage
        .series()
        .create_with_children(&sample(81189, "Breaking Bad", root, profile), &[])
        .await
        .expect("create");

    let mut dupey = season_group(1, true, 1);
    let dup = dupey.episodes[0].clone();
    dupey.episodes.push(dup);

    assert_eq!(
        (1, 1),
        relist(&storage, series.id, &[dupey]).await,
        "the duplicate collapses to one inserted episode",
    );
    assert_eq!(
        1,
        storage
            .episodes()
            .by_series(series.id)
            .await
            .expect("episodes")
            .len(),
        "exactly one episode landed despite the duplicate input",
    );
}

async fn series_with_flags(
    storage: &Storage,
    new: &NewSeries,
    season_monitored: bool,
    episode_monitored: bool,
) -> i64 {
    let series = storage.series().create(new).await.expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: season_monitored,
        })
        .await
        .expect("season");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(at(100)),
            monitored: episode_monitored,
        })
        .await
        .expect("episode");
    series.id
}

fn ids(series: Vec<Series>) -> Vec<i64> {
    series.into_iter().map(|series| series.id).collect()
}

fn alias(title: &str, year: Option<u16>) -> SeriesAlias {
    SeriesAlias::new(title, year).expect("a valid alias")
}

fn iliad() -> SeriesAlias {
    alias("Great Greek Myths The Iliad", Some(2019))
}

fn myths_aliases() -> Vec<SeriesAlias> {
    vec![iliad(), alias("Great Greek Myths The Odyssey", Some(2020))]
}

async fn library(storage: &Storage, shows: &[(&str, Option<u16>)]) -> Vec<Series> {
    let (root, profile) = fixtures(storage).await;
    let mut added = Vec::new();
    for (tvdb, (title, year)) in (7001_u32..).zip(shows) {
        let mut new = sample(tvdb, title, root, profile);
        new.tmdb_id = None;
        new.imdb_id = None;
        new.original_title = None;
        new.year = *year;
        added.push(storage.series().create(&new).await.expect("series"));
    }
    added
}

async fn great_greek_myths(storage: &Storage) -> Series {
    library(storage, &[("Great Greek Myths", Some(2016))])
        .await
        .remove(0)
}

async fn stored_aliases(storage: &Storage, id: i64) -> Vec<SeriesAlias> {
    storage
        .series()
        .by_id(id)
        .await
        .expect("by_id")
        .expect("the series")
        .aliases
}

async fn set_original_title(storage: &Storage, id: i64, original_title: &str) {
    sqlx::query("UPDATE series SET original_title = ?1 WHERE id = ?2")
        .bind(original_title)
        .bind(id)
        .execute(storage.pool().write())
        .await
        .expect("the original title is stored");
}

const fn widened(write: &AliasWrite) -> Option<bool> {
    match write {
        AliasWrite::Saved { widened, .. } => Some(*widened),
        AliasWrite::NoSeries | AliasWrite::Refused(_) => None,
    }
}

#[tokio::test]
async fn aliases_round_trip_in_order_through_every_series_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let myths = great_greek_myths(&storage).await;
    add_season(&storage, myths.id, 1, true).await;
    let repo = storage.series();

    let write = repo
        .set_aliases(myths.id, &myths_aliases())
        .await
        .expect("the aliases are set");
    let saved = repo.by_id(myths.id).await.expect("by_id").expect("some");
    let reads = (
        saved.aliases.clone(),
        repo.by_tvdb_id(myths.tvdb_id)
            .await
            .expect("by_tvdb_id")
            .map(|series| series.aliases),
        repo.list(&SeriesFilter::default())
            .await
            .expect("list")
            .into_iter()
            .map(|series| series.aliases)
            .collect::<Vec<_>>(),
        repo.list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .map(|series| series.aliases)
            .collect::<Vec<_>>(),
    );

    assert_eq!(
        (
            AliasWrite::Saved {
                series: Box::new(saved),
                widened: true,
            },
            (
                myths_aliases(),
                Some(myths_aliases()),
                vec![myths_aliases()],
                vec![myths_aliases()],
            ),
        ),
        (write, reads),
        "the save answers the stored series, and by id, by TVDB id, the list and the \
             monitored list read both aliases in the order set",
    );
}

#[tokio::test]
async fn a_series_added_with_its_seasons_reads_no_alias() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;

    let created = storage
        .series()
        .create_with_children(
            &sample(81189, "Breaking Bad", root, profile),
            &[season_group(1, true, 2)],
        )
        .await
        .expect("create");

    assert_eq!(
        (Vec::<SeriesAlias>::new(), Vec::<SeriesAlias>::new()),
        (created.aliases, stored_aliases(&storage, created.id).await),
        "a series added with its seasons has no alias",
    );
}

#[tokio::test]
async fn the_writes_that_answer_a_series_answer_its_aliases() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let myths = great_greek_myths(&storage).await;
    add_season(&storage, myths.id, 1, false).await;
    let repo = storage.series();
    repo.set_aliases(myths.id, &myths_aliases())
        .await
        .expect("the aliases are set");

    let answered = (
        repo.update(
            myths.id,
            &SeriesUpdate {
                status: Some(SeriesStatus::Continuing),
                ..SeriesUpdate::default()
            },
        )
        .await
        .expect("update")
        .map(|series| series.aliases),
        rewrite(&storage, myths.id, &refreshed_series_patch(), 9_000)
            .await
            .map(|series| series.aliases),
        repo.set_series_monitored(myths.id, true)
            .await
            .expect("set_series_monitored")
            .map(|series| series.aliases),
    );

    assert_eq!(
        (
            Some(myths_aliases()),
            Some(myths_aliases()),
            Some(myths_aliases()),
        ),
        answered,
        "a placement update, a metadata refresh and a monitored fan-out answer the stored \
             aliases",
    );
}

#[tokio::test]
async fn an_empty_list_clears_the_aliases() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let myths = great_greek_myths(&storage).await;
    let repo = storage.series();
    repo.set_aliases(myths.id, &myths_aliases())
        .await
        .expect("the aliases are set");

    let cleared = repo
        .set_aliases(myths.id, &[])
        .await
        .expect("the aliases are cleared");

    assert_eq!(
        (Some(false), Vec::<SeriesAlias>::new()),
        (widened(&cleared), stored_aliases(&storage, myths.id).await),
        "an empty list clears the aliases and widens nothing",
    );
}

#[tokio::test]
async fn a_save_widens_only_with_an_alias_or_year_the_stored_list_lacked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let myths = great_greek_myths(&storage).await;
    let repo = storage.series();
    let yearless = alias("Great Greek Myths The Iliad", None);
    let odyssey = alias("Great Greek Myths The Odyssey", Some(2020));
    let mut flags = Vec::new();

    for list in [
        vec![iliad()],
        vec![iliad()],
        vec![yearless.clone()],
        vec![yearless, odyssey.clone()],
        vec![odyssey],
    ] {
        flags.push(widened(
            &repo
                .set_aliases(myths.id, &list)
                .await
                .expect("the aliases are set"),
        ));
    }

    assert_eq!(
        vec![Some(true), Some(false), Some(true), Some(true), Some(false)],
        flags,
        "a new alias and a cleared year widen the list; the same list and a removal do not",
    );
}

#[tokio::test]
async fn an_alias_another_series_holds_is_taken_and_nothing_is_stored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let shows = library(
        &storage,
        &[("Great Greek Myths", Some(2016)), ("Myths", None)],
    )
    .await;
    let repo = storage.series();
    repo.set_aliases(
        shows[1].id,
        &[alias("Great Greek Myths The Iliad", Some(2016))],
    )
    .await
    .expect("the other series holds the alias");

    let write = repo
        .set_aliases(shows[0].id, &myths_aliases())
        .await
        .expect("the write is judged");

    assert_eq!(
        (
            AliasWrite::Refused(AliasRefusal::Taken {
                alias: iliad(),
                series_id: shows[1].id,
                series_title: "Myths".to_owned(),
            }),
            Vec::<SeriesAlias>::new(),
        ),
        (write, stored_aliases(&storage, shows[0].id).await),
        "an alias another series holds, whatever its year, is taken by that series and the \
             list is not stored",
    );
}

#[tokio::test]
async fn an_alias_naming_another_series_title_either_way_is_taken() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let shows = library(
        &storage,
        &[
            ("Great Greek Myths", Some(2016)),
            ("The Office (US)", None),
            ("Doctor Who", Some(2005)),
            ("Money Heist", Some(2017)),
        ],
    )
    .await;
    set_original_title(&storage, shows[3].id, "La casa de papel").await;
    let repo = storage.series();
    let mut refusals = Vec::new();

    for taken in [
        alias("The Office US", None),
        alias("Office", None),
        alias("Doctor Who 2005", None),
        alias("La Casa de Papel", None),
    ] {
        refusals.push(
            repo.set_aliases(shows[0].id, std::slice::from_ref(&taken))
                .await
                .expect("the write is judged"),
        );
    }

    let taken_by = |alias: SeriesAlias, owner: &Series| {
        AliasWrite::Refused(AliasRefusal::Taken {
            alias,
            series_id: owner.id,
            series_title: owner.title.clone(),
        })
    };
    assert_eq!(
        vec![
            taken_by(alias("The Office US", None), &shows[1]),
            taken_by(alias("Office", None), &shows[1]),
            taken_by(alias("Doctor Who 2005", None), &shows[2]),
            taken_by(alias("La Casa de Papel", None), &shows[3]),
        ],
        refusals,
        "an alias that names another series' release, or that another series' title or \
             original title names, is taken by that series",
    );
}

#[tokio::test]
async fn an_alias_that_is_the_series_own_title_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let myths = great_greek_myths(&storage).await;
    set_original_title(&storage, myths.id, "Mythes grecs").await;
    let repo = storage.series();
    let mut refusals = Vec::new();

    for own in [
        alias("The Great Greek Myths", None),
        alias("MYTHES GRECS", Some(2016)),
    ] {
        refusals.push(
            repo.set_aliases(myths.id, std::slice::from_ref(&own))
                .await
                .expect("the write is judged"),
        );
    }

    assert_eq!(
        vec![
            AliasWrite::Refused(AliasRefusal::OwnTitle {
                alias: alias("The Great Greek Myths", None),
            }),
            AliasWrite::Refused(AliasRefusal::OwnTitle {
                alias: alias("MYTHES GRECS", Some(2016)),
            }),
        ],
        refusals,
        "an alias folding to the series' own title or original title is refused",
    );
}

#[tokio::test]
async fn an_alias_repeated_in_the_list_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let myths = great_greek_myths(&storage).await;
    let repeat = alias("great greek myths  the iliad", None);

    let write = storage
        .series()
        .set_aliases(myths.id, &[iliad(), repeat.clone()])
        .await
        .expect("the write is judged");

    assert_eq!(
        AliasWrite::Refused(AliasRefusal::DuplicateInList { alias: repeat }),
        write,
        "a second alias folding to the first's title is refused",
    );
}

#[tokio::test]
async fn aliases_for_no_series_answer_no_series() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let write = storage
        .series()
        .set_aliases(4242, &myths_aliases())
        .await
        .expect("the write is judged");

    assert_eq!(AliasWrite::NoSeries, write, "no series has id 4242");
}

#[tokio::test]
async fn two_series_claiming_one_alias_at_once_store_it_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let shows = library(
        &storage,
        &[("Great Greek Myths", Some(2016)), ("Myths", None)],
    )
    .await;
    let (first, second) = (storage.series(), storage.series());
    let claim = [iliad()];

    let writes = tokio::join!(
        first.set_aliases(shows[0].id, &claim),
        second.set_aliases(shows[1].id, &claim),
    );
    let writes = [
        writes.0.expect("the first write is judged"),
        writes.1.expect("the second write is judged"),
    ];
    let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM series_aliases")
        .fetch_one(storage.pool().read())
        .await
        .expect("the aliases count");

    assert_eq!(
        (1, 1, 1),
        (
            writes
                .iter()
                .filter(|write| matches!(write, AliasWrite::Saved { .. }))
                .count(),
            writes
                .iter()
                .filter(|write| matches!(write, AliasWrite::Refused(AliasRefusal::Taken { .. })))
                .count(),
            rows,
        ),
        "of two series claiming one alias at once, one stores it and the other is refused",
    );
}

#[tokio::test]
async fn a_stored_alias_the_constructor_refuses_names_its_series_and_keeps_the_refusal() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let myths = great_greek_myths(&storage).await;
    storage
        .series()
        .set_aliases(myths.id, &[iliad()])
        .await
        .expect("the alias is set");
    sqlx::query("UPDATE series_aliases SET title = 'Great Greek Myths The Iliad (2019)'")
        .execute(storage.pool().write())
        .await
        .expect("an unreadable alias is stored");

    let read = storage.series().by_id(myths.id).await;

    assert!(
        matches!(
            read,
            Err(StorageError::DecodeSeriesAlias {
                series_id,
                ref title,
                source: SeriesAliasError::CarriesQualifier,
            }) if series_id == myths.id && title == "Great Greek Myths The Iliad (2019)"
        ),
        "a stored alias the constructor refuses names the series and the alias and keeps \
             the refusal as its source, got {read:?}",
    );
}
