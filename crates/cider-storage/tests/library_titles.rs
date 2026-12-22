#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{HashMap, HashSet};

use cider_core::{
    MbId, MediaType, NameMatch, NameQuery, QualityTier, ReleaseType, SPECIALS_SEASON_NUMBER, TmdbId,
};
use cider_storage::repo::{NewEpisode, NewSeason};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    AlbumMerge, HoldingAlbum, LibraryTitleKind, MovieFilter, NewAlbum, NewArtist, NewMovie,
    NewSeries, NewTrack, SeriesFilter, Storage,
};

const SEEDED_METADATA_PROFILE: i64 = 1;
const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const ALBUM_MB: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const MERGED_MB: &str = "f22942a1-6f70-4f48-866e-000000000002";
const UNKNOWN_MB: &str = "f22942a1-6f70-4f48-866e-000000000003";
const NO_SUCH_TITLE: i64 = 9_999;

#[tokio::test]
async fn each_kind_is_searched_by_the_names_it_goes_by() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = movie(&storage, 194, "Amélie", Some("Le Fabuleux Destin")).await;
    let series = series(&storage, 1, "Great Greek Myths", Some("Les Grands Mythes")).await;
    let artist = artist(&storage, "Kaskade").await;
    let album = album(&storage, artist, None, "Strobelite Seduction").await;

    let mut found = Vec::new();
    for (kind, typed) in [
        (LibraryTitleKind::Movie, "amelie"),
        (LibraryTitleKind::Movie, "le fabuleux destin"),
        (LibraryTitleKind::Series, "les grands mythes"),
        (LibraryTitleKind::Artist, "kaskade"),
        (LibraryTitleKind::Album, "kaskade strobelite seduction"),
    ] {
        let query = NameQuery::parse(typed).expect("a query");
        for title in storage.library_titles().names(kind).await.expect("names") {
            found.push((title.id, query.rank(&title.name)));
        }
    }

    assert_eq!(
        vec![
            (movie, Some(NameMatch::Exact)),
            (movie, Some(NameMatch::Exact)),
            (series, Some(NameMatch::Exact)),
            (artist, Some(NameMatch::Exact)),
            (album, Some(NameMatch::Exact)),
        ],
        found,
    );
}

#[tokio::test]
async fn a_movie_is_held_by_its_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let held = movie(&storage, 550, "Fight Club", None).await;
    let listed = movie(&storage, 551, "The Game", None).await;
    let asked_elsewhere = movie(&storage, 552, "Seven", None).await;
    for movie in [held, asked_elsewhere] {
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie,
                format!("/data/movies/{movie}.mkv"),
                1_024,
                QualityTier::BluRay1080p,
                at(2),
            ))
            .await
            .expect("a movie file");
    }

    assert_eq!(
        HashSet::from([held]),
        held_of(&storage, LibraryTitleKind::Movie, &[held, listed]).await,
    );
}

#[tokio::test]
async fn a_series_is_held_by_a_regular_episode_s_file_never_by_a_special_s() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mut ids = Vec::new();
    for (tvdb, season) in [(1, 1), (2, SPECIALS_SEASON_NUMBER)] {
        let series = series(&storage, tvdb, "Severance", None).await;
        episode_with_file(&storage, series, season).await;
        ids.push(series);
    }

    assert_eq!(
        HashSet::from([ids[0]]),
        held_of(&storage, LibraryTitleKind::Series, &ids).await,
    );
}

#[tokio::test]
async fn an_album_and_its_artist_are_held_by_a_counted_track_s_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let holding = artist(&storage, "Holding").await;
    let extras_alone = artist(&storage, "Extras alone").await;
    let whole = album(&storage, holding, None, "Whole").await;
    let extra_of_a_standard = album(&storage, extras_alone, None, "Extra of a standard").await;
    let listed = album(&storage, holding, None, "Listed").await;
    let counted = track(&storage, whole, 1).await;
    track(&storage, listed, 1).await;
    track(&storage, extra_of_a_standard, 1).await;
    let extra = track(&storage, extra_of_a_standard, 2).await;
    storage
        .tracks()
        .mark_edition_extras(extra_of_a_standard, &[extra], at(10))
        .await
        .expect("an optional track");
    for track in [counted, extra] {
        file(&storage, track).await;
    }

    assert_eq!(
        (HashSet::from([whole]), HashSet::from([holding])),
        (
            held_of(
                &storage,
                LibraryTitleKind::Album,
                &[whole, listed, extra_of_a_standard],
            )
            .await,
            held_of(&storage, LibraryTitleKind::Artist, &[holding, extras_alone]).await,
        ),
    );
}

#[tokio::test]
async fn a_title_s_newest_landing_is_its_newest_file_s() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let films = [
        movie(&storage, 550, "Fight Club", None).await,
        movie(&storage, 551, "The Game", None).await,
    ];
    for (landed, path) in [(20, "new"), (10, "old")] {
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                films[0],
                format!("/data/movies/{path}.mkv"),
                1_024,
                QualityTier::BluRay1080p,
                at(landed),
            ))
            .await
            .expect("a movie file");
    }
    let shows = [
        series(&storage, 1, "MobLand", None).await,
        series(&storage, 2, "Slow Horses", None).await,
    ];
    episode_with_file(&storage, shows[0], 1).await;
    let artists = [
        artist(&storage, "Kaskade").await,
        artist(&storage, "Burial").await,
    ];
    let albums = [
        album(&storage, artists[0], None, "Atmosphere").await,
        album(&storage, artists[0], None, "Dynasty").await,
    ];
    let filed = track(&storage, albums[0], 1).await;
    file(&storage, filed).await;

    for (kind, [held, empty], landed) in [
        (LibraryTitleKind::Movie, films, at(20)),
        (LibraryTitleKind::Series, shows, at(2)),
        (LibraryTitleKind::Artist, artists, at(2)),
        (LibraryTitleKind::Album, albums, at(2)),
    ] {
        let titles = storage.library_titles();
        assert_eq!(
            (Some(landed), None),
            (
                titles.newest_landing(kind, held).await.expect("a read"),
                titles.newest_landing(kind, empty).await.expect("a read"),
            ),
            "{kind:?}",
        );
    }
}

#[tokio::test]
async fn titles_are_found_by_their_providers_ids() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = movie(&storage, 550, "Fight Club", None).await;
    let series = series(&storage, 95_396, "Severance", None).await;
    let artist = artist(&storage, "Kaskade").await;
    let (known, unknown) = (tmdb(550), tmdb(551));
    let titles = storage.library_titles();

    assert_eq!(
        (
            HashMap::from([(known, movie)]),
            HashMap::from([(tmdb(95_396), series)]),
            HashMap::from([(mbid(ARTIST_MB), artist)]),
        ),
        (
            titles.movies_of(&[known, unknown]).await.expect("movies"),
            titles
                .series_of(&[tmdb(95_396), known])
                .await
                .expect("series"),
            titles
                .artists_of(&[&mbid(ARTIST_MB), &mbid(UNKNOWN_MB)])
                .await
                .expect("artists"),
        ),
    );
}

#[tokio::test]
async fn a_merged_release_group_is_held_by_the_album_kept_in_its_place() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = artist(&storage, "6th Borough Project").await;
    let kept = album(&storage, artist, Some(ALBUM_MB), "Find Your Rhythm").await;
    let removed = album(&storage, artist, Some(MERGED_MB), "Find Your Rhythm").await;
    storage
        .albums()
        .merge_into(AlbumMerge { kept, removed })
        .await
        .expect("the merge runs");
    storage
        .albums()
        .set_monitored(kept, false)
        .await
        .expect("the kept album is unmonitored");

    let holding = HoldingAlbum {
        id: kept,
        artist_id: artist,
        monitored: false,
    };
    assert_eq!(
        HashMap::from([(mbid(ALBUM_MB), holding), (mbid(MERGED_MB), holding)]),
        storage
            .albums()
            .holding_each(&[&mbid(ALBUM_MB), &mbid(MERGED_MB), &mbid(UNKNOWN_MB)])
            .await
            .expect("the albums"),
    );
}

#[tokio::test]
async fn a_list_narrowed_to_ids_leaves_out_every_other_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movies = [
        movie(&storage, 1, "Arrival", None).await,
        movie(&storage, 2, "Blade Runner", None).await,
    ];
    let series = [
        series(&storage, 1, "Andor", None).await,
        series(&storage, 2, "Barry", None).await,
    ];
    let artists = [
        artist_of(&storage, None, "Air").await,
        artist_of(&storage, None, "Bonobo").await,
    ];
    let albums = [
        album(&storage, artists[0], None, "Moon Safari").await,
        album(&storage, artists[1], None, "Migration").await,
    ];

    let listed_movies = storage
        .movies()
        .list(&MovieFilter {
            ids: Some(vec![movies[1], NO_SUCH_TITLE]),
            ..MovieFilter::default()
        })
        .await
        .expect("movies");
    let listed_series = storage
        .series()
        .list(&SeriesFilter {
            ids: Some(vec![series[0]]),
            ..SeriesFilter::default()
        })
        .await
        .expect("series");
    let no_movie = storage
        .movies()
        .list(&MovieFilter {
            ids: Some(Vec::new()),
            ..MovieFilter::default()
        })
        .await
        .expect("no movie");
    let artist_rows = storage
        .artists()
        .by_ids(&[artists[1], NO_SUCH_TITLE])
        .await
        .expect("artists");
    let album_rows = storage
        .albums()
        .list_with_artist(&[albums[0], NO_SUCH_TITLE])
        .await
        .expect("albums");
    let monitored = storage
        .albums()
        .monitored_of(&[artists[1]])
        .await
        .expect("the artist's monitored albums");

    assert_eq!(
        (
            vec![movies[1]],
            vec![series[0]],
            Vec::<i64>::new(),
            vec![artists[1]],
            vec![(albums[0], "Air".to_owned())],
            vec![albums[1]],
        ),
        (
            listed_movies.iter().map(|row| row.movie.id).collect(),
            listed_series.iter().map(|row| row.id).collect(),
            no_movie.iter().map(|row| row.movie.id).collect(),
            artist_rows.iter().map(|row| row.id).collect(),
            album_rows
                .iter()
                .map(|row| (row.album.id, row.artist_name.clone()))
                .collect(),
            monitored.iter().map(|row| row.id).collect(),
        ),
    );
}

fn tmdb(id: u32) -> TmdbId {
    TmdbId::try_from(id).expect("a TMDB id")
}

fn mbid(id: &str) -> MbId {
    MbId::try_from(id).expect("a MusicBrainz id")
}

async fn held_of(storage: &Storage, kind: LibraryTitleKind, ids: &[i64]) -> HashSet<i64> {
    storage
        .library_titles()
        .held(kind, ids)
        .await
        .expect("the held titles")
}

async fn placement(storage: &Storage, media_type: MediaType, name: &str) -> Placement {
    Placement::on_seeded_profile(storage, media_type, &format!("/library/{name}")).await
}

async fn movie(storage: &Storage, id: u32, title: &str, original: Option<&str>) -> i64 {
    let placement = placement(storage, MediaType::Movies, &format!("movie-{id}")).await;
    storage
        .movies()
        .create(&NewMovie {
            original_title: original.map(str::to_owned),
            ..test_util::new_movie(id, title, placement)
        })
        .await
        .expect("a movie")
        .id
}

async fn series(storage: &Storage, id: u32, title: &str, original: Option<&str>) -> i64 {
    let placement = placement(storage, MediaType::Tv, &format!("series-{id}")).await;
    storage
        .series()
        .create(&NewSeries {
            tmdb_id: Some(tmdb(id)),
            original_title: original.map(str::to_owned),
            ..test_util::new_series(id, title, placement)
        })
        .await
        .expect("a series")
        .id
}

async fn episode_with_file(storage: &Storage, series_id: i64, season: u16) {
    let season_id = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: season,
            monitored: false,
        })
        .await
        .expect("a season")
        .id;
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id,
            number: 1,
            absolute_number: None,
            title: None,
            aired_at: Some(at(1)),
            monitored: false,
        })
        .await
        .expect("an episode");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            format!("/library/tv/{season_id}.mkv"),
            1_024,
            None,
            None,
            at(2),
        ))
        .await
        .expect("an episode file");
    storage
        .episode_files()
        .attach(file.id, &[episode.id])
        .await
        .expect("the file backs its episode");
}

async fn artist(storage: &Storage, name: &str) -> i64 {
    let first = storage.artists().count().await.expect("a count") == 0;
    artist_of(storage, first.then_some(ARTIST_MB), name).await
}

async fn artist_of(storage: &Storage, mb_id: Option<&str>, name: &str) -> i64 {
    let placement = placement(storage, MediaType::Music, name).await;
    storage
        .artists()
        .create(&NewArtist {
            mb_id: mb_id.map(mbid),
            ..test_util::new_artist(name, placement, SEEDED_METADATA_PROFILE)
        })
        .await
        .expect("an artist")
        .id
}

async fn album(storage: &Storage, artist_id: i64, mb_id: Option<&str>, title: &str) -> i64 {
    storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: mb_id.map(mbid),
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(1)),
            monitored: true,
        })
        .await
        .expect("an album")
        .id
}

async fn track(storage: &Storage, album_id: i64, number: u16) -> i64 {
    storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: number,
            title: format!("Track {number}"),
            duration_ms: None,
        })
        .await
        .expect("a track")
        .id
}

async fn file(storage: &Storage, track_id: i64) {
    storage
        .track_files()
        .insert(&test_util::track_file(
            track_id,
            format!("/library/music/{track_id}.flac"),
            1_024,
            None,
            None,
            at(2),
        ))
        .await
        .expect("a track file");
}
