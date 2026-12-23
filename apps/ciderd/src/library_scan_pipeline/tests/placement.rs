use cider_core::SeriesExternalId;
use serde_json::Value;

use super::*;

const GANJA_WHITE_NIGHT_MB: &str = "0bfba3d3-6a04-4779-bb0a-df07df5b0558";
const CHAK_CHEL_RELEASE_GROUP_MB: &str = "4d3e1c7b-8c4d-4a55-9b0e-2f0b7f1a6c11";
const CHAK_CHEL: &str = "Chak Chel (CloZee Remix)";
const KAYTRANADA_MB: &str = "5c3e8f7a-3a1f-4a4f-9d50-1d2b6b0a7f21";
const TIMELESS_RELEASE_GROUP_MB: &str = "9a1b2c3d-4e5f-4061-8a7b-1c2d3e4f5a6b";
const BROCK_BERRIGAN_MB: &str = "c10c7e25-78db-494d-91b8-3e66fb0fa021";
const BEAT_TAPE_RELEASE_GROUP_MB: &str = "156cbe76-aba2-487c-a88c-55c26b23961f";
const NFO_IMDB: &str = "tt0137523";

fn artist_record(mb_id: &str, name: &str) -> ArtistMetadata {
    ArtistMetadata {
        mb_id: mbid(mb_id),
        name: name.to_owned(),
        sort_name: None,
        disambiguation: None,
        country: None,
        genres: Vec::new(),
        wikidata_qid: None,
    }
}

fn credited_hit(
    mb_id: &str,
    title: &str,
    year: u16,
    artist_mb: &str,
    artist: &str,
    kind: ReleaseType,
) -> AlbumMetadataSearchResult {
    AlbumMetadataSearchResult {
        mb_id: mbid(mb_id),
        title: title.to_owned(),
        release_type: kind,
        year: Some(year),
        credit: AlbumCredit::new(
            artist.to_owned(),
            vec![CreditedArtist {
                mb_id: mbid(artist_mb),
                name: artist.to_owned(),
            }],
        ),
    }
}

fn listed(disc: u16, track: u16, title: &str, artist: &str) -> TrackMetadata {
    TrackMetadata {
        mb_id: None,
        disc_number: disc,
        track_number: track,
        title: title.to_owned(),
        artist_credit: artist.to_owned(),
        duration_ms: None,
    }
}

// One release group, its artist, its lookup and its tracklist, served whatever the search asks.
fn one_album_music(
    artist: (&str, &str),
    album: (&str, &str, u16, ReleaseType),
    tracks: Vec<TrackMetadata>,
) -> FakeMusicMetadataProvider {
    let (artist_mb, artist_name) = artist;
    let (release_group, title, year, kind) = album;
    FakeMusicMetadataProvider::new()
        .with_artist(artist_record(artist_mb, artist_name))
        .with_release_group_hits(vec![credited_hit(
            release_group,
            title,
            year,
            artist_mb,
            artist_name,
            kind,
        )])
        .with_release_group(
            &mbid(release_group),
            AlbumMetadata {
                mb_id: mbid(release_group),
                title: title.to_owned(),
                release_type: kind,
                year: Some(year),
            },
        )
        .with_tracks(&mbid(release_group), tracks)
}

fn music_unit(
    dir: &TempDir,
    artist: &str,
    album: &str,
    files: &[(&str, AudioTags<'_>)],
) -> ScanUnit {
    let key = dir.path().join("music").join(artist).join(album);
    let mut paths: Vec<PathBuf> = files
        .iter()
        .map(|(name, tags)| {
            let path = key.join(name);
            media_files::write_tagged_flac(&path, None, tags);
            path
        })
        .collect();
    paths.sort();
    ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&key),
        files: paths.iter().map(|path| utf8(path)).collect(),
    }
}

async fn review_row_of(storage: &Storage, unit: &ScanUnit) -> Option<ScanReviewItem> {
    storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("review row lookup")
}

async fn review_guess(storage: &Storage, unit: &ScanUnit) -> Option<Value> {
    review_row_of(storage, unit)
        .await?
        .parsed_guess
        .map(|guess| serde_json::to_value(guess).expect("a stored guess encodes"))
}

async fn every_file_recorded_under(storage: &Storage, unit: &ScanUnit, artist_mb: &str) -> bool {
    let Some(artist) = storage
        .artists()
        .by_mb_id(&mbid(artist_mb))
        .await
        .expect("artist lookup")
    else {
        return false;
    };
    for file in &unit.files {
        let recorded = storage
            .track_files()
            .by_path(file)
            .await
            .expect("file lookup");
        let Some(recorded) = recorded else {
            return false;
        };
        let track = storage
            .tracks()
            .by_id(recorded.track_id)
            .await
            .expect("track lookup")
            .expect("a recorded file's track exists");
        let album = storage
            .albums()
            .by_id(track.album_id)
            .await
            .expect("album lookup")
            .expect("a track's album exists");
        if album.artist_id != artist.id {
            return false;
        }
    }
    true
}

fn timeless_files() -> Vec<(&'static str, AudioTags<'static>)> {
    vec![
        (
            "Digital Media 01/KAYTRANADA - TIMELESS - 01 - Intro.flac",
            AudioTags {
                disc: Some(1),
                track: Some(1),
                title: Some("Intro"),
                artist: Some("KAYTRANADA"),
                album: Some("TIMELESS"),
                album_artist: Some("KAYTRANADA"),
                ..AudioTags::default()
            },
        ),
        (
            "Digital Media 02/KAYTRANADA - TIMELESS - 01 - Outro.flac",
            AudioTags {
                disc: Some(2),
                track: Some(1),
                title: Some("Outro"),
                artist: Some("KAYTRANADA"),
                album: Some("TIMELESS"),
                album_artist: Some("KAYTRANADA"),
                ..AudioTags::default()
            },
        ),
    ]
}

#[tokio::test]
async fn an_album_in_digital_media_part_folders_is_one_album() {
    let music = one_album_music(
        (KAYTRANADA_MB, "KAYTRANADA"),
        (
            TIMELESS_RELEASE_GROUP_MB,
            "TIMELESS",
            2024,
            ReleaseType::Album,
        ),
        vec![
            listed(1, 1, "Intro", "KAYTRANADA"),
            listed(2, 1, "Outro", "KAYTRANADA"),
        ],
    );
    let (pipeline, storage, dir) = music_harness_with(Box::new(music)).await;
    let unit = music_unit(&dir, "KAYTRANADA", "TIMELESS (2024)", &timeless_files());

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, true),
        (
            verdict,
            every_file_recorded_under(&storage, &unit, KAYTRANADA_MB).await
        ),
        "both part folders' files land on the one album the folder above them names",
    );
}

#[tokio::test]
async fn an_unplaced_album_in_part_folders_reads_the_album_above_them() {
    let music = FakeMusicMetadataProvider::new().with_release_group_hits(Vec::new());
    let (pipeline, storage, dir) = music_harness_with(Box::new(music)).await;
    let untagged = || AudioTags {
        track: Some(1),
        title: Some("Untitled"),
        artist: Some(""),
        album: Some(""),
        album_artist: Some(""),
        ..AudioTags::default()
    };
    let unit = music_unit(
        &dir,
        "KAYTRANADA",
        "TIMELESS (2024)",
        &[
            ("Digital Media 01/01.flac", untagged()),
            ("Digital Media 02/01.flac", untagged()),
        ],
    );

    pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        Some(serde_json::json!({
            "type": "track",
            "artist": "KAYTRANADA",
            "album": "TIMELESS",
            "album_year": 2024,
            "track_number": 1,
        })),
        review_guess(&storage, &unit).await,
        "the review row reads the artist and album folders, never a part folder",
    );
}

#[tokio::test]
async fn a_remix_filed_under_its_remixer_is_placed_under_the_credited_artist() {
    let music = one_album_music(
        (GANJA_WHITE_NIGHT_MB, "Ganja White Night"),
        (
            CHAK_CHEL_RELEASE_GROUP_MB,
            CHAK_CHEL,
            2019,
            ReleaseType::Single,
        ),
        vec![listed(1, 1, CHAK_CHEL, "Ganja White Night")],
    );
    let (pipeline, storage, dir) = music_harness_with(Box::new(music)).await;
    let unit = music_unit(
        &dir,
        "CloZee",
        "[2019] Ganja White Night - Chak Chel (CloZee Remix)",
        &[(
            "01. Ganja White Night - Chak Chel (CloZee Remix).flac",
            AudioTags {
                disc: Some(1),
                track: Some(1),
                title: Some(CHAK_CHEL),
                artist: Some("Ganja White Night"),
                album: Some(CHAK_CHEL),
                album_artist: Some("Ganja White Night"),
                ..AudioTags::default()
            },
        )],
    );

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, true),
        (
            verdict,
            every_file_recorded_under(&storage, &unit, GANJA_WHITE_NIGHT_MB).await
        ),
        "the single its files credit is proven by its tracklist and adopted under its credited artist",
    );
}

fn beat_tape_files() -> Vec<(&'static str, AudioTags<'static>)> {
    vec![(
        "01 - Credo’s Roach Clip.flac",
        AudioTags {
            track: Some(1),
            title: Some("Credo’s Roach Clip"),
            artist: Some("Brock Berrigan"),
            album: Some("2011 Beat Tape"),
            album_artist: Some("Brock Berrigan"),
            release_group: Some(BEAT_TAPE_RELEASE_GROUP_MB),
            ..AudioTags::default()
        },
    )]
}

fn beat_tape_music() -> FakeMusicMetadataProvider {
    one_album_music(
        (BROCK_BERRIGAN_MB, "Brock Berrigan"),
        (
            BEAT_TAPE_RELEASE_GROUP_MB,
            "2011 Beat Tape",
            2011,
            ReleaseType::Album,
        ),
        vec![listed(1, 1, "Credo’s Roach Clip", "Brock Berrigan")],
    )
}

#[tokio::test]
async fn an_album_with_its_year_at_both_ends_is_placed_by_its_release_group_tag() {
    let (pipeline, storage, dir) = music_harness_with(Box::new(beat_tape_music())).await;
    let unit = music_unit(
        &dir,
        "Brock Berrigan",
        "2011 Beat Tape (2011)",
        &beat_tape_files(),
    );

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, true),
        (
            verdict,
            every_file_recorded_under(&storage, &unit, BROCK_BERRIGAN_MB).await
        ),
        "the folder reads its album between the two years and its release-group tag places it",
    );
}

#[tokio::test]
async fn a_folder_that_does_not_read_is_placed_by_its_files_release_group() {
    let (pipeline, storage, dir) = music_harness_with(Box::new(beat_tape_music())).await;
    let unit = music_unit(&dir, "Brock Berrigan", "(2011) [FLAC]", &beat_tape_files());

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, true),
        (
            verdict,
            every_file_recorded_under(&storage, &unit, BROCK_BERRIGAN_MB).await
        ),
        "the release group its files are tagged with is proven by their titles and adopted",
    );
}

async fn movie_files_of(storage: &Storage, files: &[PathBuf]) -> Vec<Option<i64>> {
    let mut movies = Vec::with_capacity(files.len());
    for file in files {
        movies.push(
            storage
                .movie_files()
                .by_path(file.to_str().expect("utf8 path"))
                .await
                .expect("file lookup")
                .map(|recorded| recorded.movie_id),
        );
    }
    movies
}

fn movie_file(dir: &TempDir, relative: &str) -> ScanUnit {
    let file = dir.path().join("movies").join(relative);
    fs::create_dir_all(file.parent().expect("a file has a folder")).expect("mkdir");
    fs::write(&file, b"x").expect("write movie file");
    ScanUnit {
        media_type: MediaType::Movies,
        key: utf8(&file),
        files: vec![utf8(&file)],
    }
}

#[tokio::test]
async fn a_movie_split_into_disc_folders_lands_on_one_movie() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let parts = [
        movie_file(&dir, "Film (2020)/CD1/film.cd1.mkv"),
        movie_file(&dir, "Film (2020)/CD2/film.cd2.mkv"),
    ];

    let mut verdicts = Vec::new();
    for part in &parts {
        verdicts.push(pipeline.process(part, 1_000).await.expect("movie pass"));
    }
    let movie = storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb"))
        .await
        .expect("movie lookup")
        .map(|movie| movie.id);
    let files: Vec<PathBuf> = parts.iter().map(|part| PathBuf::from(&part.key)).collect();

    assert_eq!(
        (vec![UnitVerdict::Confident; 2], vec![movie; 2]),
        (verdicts, movie_files_of(&storage, &files).await),
        "each part reads the title above its disc folder and records on that one movie",
    );
    assert!(movie.is_some(), "the movie was added");
}

async fn mount_imdb_find(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{NFO_IMDB}")))
        .and(query_param("external_source", "imdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [{
                "id": MOVIE_TMDB,
                "title": "Film",
                "release_date": "2020-10-15",
                "overview": "",
                "poster_path": null
            }],
            "tv_results": []
        })))
        .mount(server)
        .await;
}

fn movie_with_nfo(dir: &TempDir, folder: &str) -> ScanUnit {
    let unit = movie_file(dir, &format!("{folder}/rip.mkv"));
    fs::write(
        unit.key_path().with_file_name("movie.nfo"),
        format!(
            "<movie>\n  <title>Rip</title>\n  <uniqueid type=\"imdb\" default=\"true\">{NFO_IMDB}</uniqueid>\n</movie>\n"
        ),
    )
    .expect("write the sidecar");
    unit
}

#[tokio::test]
async fn a_movie_whose_sidecar_names_its_imdb_id_is_placed_by_it() {
    let server = MockServer::start().await;
    mount_imdb_find(&server).await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = movie_with_nfo(&dir, "Untitled Rip");

    let verdict = pipeline.process(&unit, 1_000).await.expect("movie pass");
    let movie = storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb"))
        .await
        .expect("movie lookup")
        .map(|movie| movie.id);

    assert_eq!(
        (UnitVerdict::Confident, vec![movie]),
        (
            verdict,
            movie_files_of(&storage, &[PathBuf::from(&unit.key)]).await
        ),
        "the movie its own sidecar names is adopted though its folder names another title",
    );
    assert!(movie.is_some(), "the movie was added");
}

#[tokio::test]
async fn a_sidecar_id_of_another_year_leads_the_review_row() {
    let server = MockServer::start().await;
    mount_imdb_find(&server).await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = movie_with_nfo(&dir, "Rip (1999)");

    let verdict = pipeline.process(&unit, 1_000).await.expect("movie pass");
    let row = review_row_of(&storage, &unit)
        .await
        .expect("the unit waits in review");
    let first: Option<String> = serde_json::from_str::<Vec<ReviewCandidate>>(&row.candidates)
        .expect("stored candidates decode")
        .first()
        .map(|candidate| candidate.id.to_string());

    assert_eq!(
        (UnitVerdict::NeedsReview, Some(format!("tmdb:{MOVIE_TMDB}"))),
        (verdict, first),
        "a sidecar id whose movie's year disagrees with the folder's leads the review row",
    );
}

#[tokio::test]
async fn a_series_filed_in_series_folders_reads_its_seasons() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(2, 4), episode(2, 5)]).await;
    let series_dir = dir.path().join("tv").join(SHOW_TITLE);
    let season_dir = series_dir.join("Series 2");
    fs::create_dir_all(&season_dir).expect("mkdir season");
    let mkv = season_dir.join("05 - Title.mkv");
    fs::write(&mkv, b"x").expect("write episode file");
    let unit = ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&series_dir),
        files: vec![utf8(&mkv)],
    };

    let verdict = pipeline.process(&unit, 1_000).await.expect("tv pass");
    let recorded = storage
        .episode_files()
        .by_path(mkv.to_str().expect("utf8 path"))
        .await
        .expect("file lookup")
        .is_some();
    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("series lookup")
        .expect("the series was added");

    assert_eq!(
        (UnitVerdict::Confident, true, Some(&true)),
        (
            verdict,
            recorded,
            monitored_flags(&storage, series.id).await.get("S02E05")
        ),
        "the file takes its season from its folder and its episode from its number",
    );
}

fn write_episode(series: &Path, name: &str) -> PathBuf {
    let season = series.join("Season 01");
    fs::create_dir_all(&season).expect("mkdir season");
    let mkv = season.join(name);
    fs::write(&mkv, b"x").expect("write episode file");
    mkv
}

fn series_unit(folder: &Path, files: &[&Path]) -> ScanUnit {
    ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(folder),
        files: files.iter().map(|file| utf8(file)).collect(),
    }
}

#[tokio::test]
async fn a_review_adopt_under_a_nested_root_adds_the_series_to_that_root() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let anime = dir.path().join("tv").join("anime");
    let inner = add_root(&storage, &anime, MediaType::Tv).await;
    let folder = anime.join("Show (2019)");
    let mkv = write_episode(&folder, "S01E01 - Title.mkv");
    let row = series_review_row(&storage, &series_unit(&folder, &[&mkv]), &[SHOW_TVDB]).await;

    pipeline
        .adopt(&row, &show_candidate(), Timestamp::now())
        .await
        .expect("review adopt");

    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("series lookup")
        .expect("the series was added");
    assert_eq!(
        inner, series.root_folder_id,
        "the series belongs to the deepest root holding its folder",
    );
}

#[tokio::test]
async fn a_review_row_holds_no_file_of_a_root_nested_in_its_folder() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1), episode(1, 2)]).await;
    let folder = dir.path().join("tv").join("Show (2019)");
    let nested = folder.join("Cartoons");
    add_root(&storage, &nested, MediaType::Tv).await;
    let own = write_episode(&folder, "S01E01 - Title.mkv");
    let other = write_episode(&nested.join("Bluey"), "S01E02 - Title.mkv");
    let row = series_review_row(&storage, &series_unit(&folder, &[&own]), &[SHOW_TVDB]).await;

    let shown: Vec<usize> = pipeline
        .folders(std::slice::from_ref(&row))
        .await
        .expect("the row's folder reads")
        .into_iter()
        .map(|folder| folder.file_count)
        .collect();
    let view = pipeline.files(&row).await.expect("the row's files read");
    let listed: Vec<Value> = serde_json::to_value(view).expect("a files view serializes")["files"]
        .as_array()
        .expect("a list of files")
        .iter()
        .map(|file| file["name"].clone())
        .collect();
    pipeline
        .adopt(&row, &show_candidate(), Timestamp::now())
        .await
        .expect("review adopt");

    assert_eq!(
        (
            vec![1],
            vec![Value::from("Season 01/S01E01 - Title.mkv")],
            true,
            false,
        ),
        (
            shown,
            listed,
            records_episode_file(&storage, &own).await,
            records_episode_file(&storage, &other).await,
        ),
        "the row shows and adopts its own file alone",
    );
}

#[tokio::test]
async fn review_adopt_of_a_row_naming_a_nested_root_that_is_unmounted_stays_retryable() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let anime = dir.path().join("tv").join("anime");
    add_root(&storage, &anime, MediaType::Tv).await;
    fs::create_dir(&anime).expect("the empty mount point");

    let refused = refused_adopt(
        pipeline,
        &storage,
        MediaType::Tv,
        &anime,
        &format!("tvdb:{SHOW_TVDB}"),
    )
    .await;

    assert_eq!(
        RefusedAdopt::unread(&anime, super::super::review::REVIEW_ROOT_UNMOUNTED),
        refused,
        "the mount point reads as an empty folder, which says nothing of its files",
    );
}

#[tokio::test]
async fn a_row_whose_folder_holds_only_a_nested_root_settles() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let folder = dir.path().join("tv").join("Kids");
    let nested = folder.join("Cartoons");
    add_root(&storage, &nested, MediaType::Tv).await;
    write_episode(&nested.join("Bluey"), "S01E01 - Title.mkv");
    let row = row_at(&storage, MediaType::Tv, folder).await;

    rejudge(pipeline).await;

    assert_eq!(
        ReviewStatus::Skipped,
        review_state_of(&storage, row).await,
        "the folder holds no file of its own root",
    );
}

#[tokio::test]
async fn a_series_whose_sidecar_names_its_tvdb_id_is_placed_by_it() {
    let show = TvdbId::try_from(SHOW_TVDB).expect("tvdb");
    let provider = confident(vec![episode(1, 1)]).with_found(
        SeriesExternalId::Tvdb(show),
        tmdb_row(SHOW_TITLE, SHOW_TMDB),
    );
    let (pipeline, storage, dir) = tv_harness_over(Box::new(provider)).await;
    let series_dir = dir.path().join("tv").join("Untitled Rip");
    fs::create_dir_all(&series_dir).expect("mkdir series");
    fs::write(
        series_dir.join("tvshow.nfo"),
        format!("<tvshow><uniqueid type=\"tvdb\" default=\"true\">{SHOW_TVDB}</uniqueid></tvshow>"),
    )
    .expect("write the sidecar");
    let mkv = series_dir.join("S01E01.mkv");
    fs::write(&mkv, b"x").expect("write episode file");
    let unit = ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&series_dir),
        files: vec![utf8(&mkv)],
    };

    let verdict = pipeline.process(&unit, 1_000).await.expect("tv pass");
    let recorded = storage
        .episode_files()
        .by_path(mkv.to_str().expect("utf8 path"))
        .await
        .expect("file lookup")
        .is_some();

    assert_eq!(
        (UnitVerdict::Confident, true),
        (verdict, recorded),
        "the series its own tvshow.nfo names is adopted though its folder names another title",
    );
}
