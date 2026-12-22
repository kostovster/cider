//! First-run library-scan e2e fixtures.
//!
//! The fixture titles/ids the staging tree writes and the responses the packs
//! serve MUST agree — they share the constants below, which are the single
//! source of truth for both sides.

// allow-reason: test-support fixture staging — a filesystem/tag setup failure is unrecoverable and panics loudly (documented in each `# Panics`), matching the sibling fixture builder `fault.rs` in this crate.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path as path_matcher, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::media_files::{self, AudioTags};

// Shared fixture identities — the staged tree and the provider packs agree on
// these. `title_score` scores a candidate whose title EQUALS the
// parsed title 1.0 (≥ CONFIDENT_THRESHOLD 0.92), and as the lone candidate it
// clears CONFIDENT_MARGIN → Confident.

/// Confident movie title (on disk as `Fight Club (1999)`, parsed to `Fight Club`).
///
/// The TMDB pack returns one candidate id [`CONFIDENT_MOVIE_TMDB`] titled
/// `Fight Club` (score 1.0, year agrees) → Confident, adopted in place.
pub const CONFIDENT_MOVIE_TITLE: &str = "Fight Club";
/// Confident movie release year (on disk and in the TMDB candidate).
pub const CONFIDENT_MOVIE_YEAR: u16 = 1999;
/// The TMDB id both the search hit and the `/3/movie/{id}` detail key on.
pub const CONFIDENT_MOVIE_TMDB: u32 = 550;

/// Unmatchable movie title (on disk as `Zephyr Nonesuch Qux (2099)`).
///
/// The TMDB pack returns an EMPTY `search/movie` for this title → `NoMatch`, so
/// it lands a review row with an empty candidate list.
pub const UNMATCHABLE_MOVIE_TITLE: &str = "Zephyr Nonesuch Qux";
/// Unmatchable movie year (on disk only; never matched).
pub const UNMATCHABLE_MOVIE_YEAR: u16 = 2099;

/// Confident series title (on disk as `Show (2019)`, series title parses to `Show`).
///
/// The TMDB pack returns one candidate titled `Show` that resolves to tvdb id
/// [`CONFIDENT_SERIES_TVDB`] → Confident. Its two episode files (S01E01/E02)
/// adopt in place and the seasons/episodes flip monitored.
pub const CONFIDENT_SERIES_TITLE: &str = "Show";
/// The TVDB id the confident series is keyed on.
pub const CONFIDENT_SERIES_TVDB: i64 = 121_361;
/// The TMDB id the confident series carries on [`tmdb_scan_mock`].
///
/// The bulk search row has no TVDB cross-reference: [`CONFIDENT_SERIES_TVDB`]
/// is reachable only through the per-id `external_ids` record.
pub const CONFIDENT_SERIES_TMDB: i64 = 1396;

/// Ambiguous series title (on disk as `Twins (2020)`, parsed to `Twins`).
///
/// The TMDB pack returns TWO candidates both titled `Twins`, resolving to tvdb
/// ids [`AMBIGUOUS_SERIES_TVDB_A`] / [`AMBIGUOUS_SERIES_TVDB_B`] (both score
/// 1.0), so the runner-up margin rule sends it to `NeedsReview` with two ranked
/// candidates — the row a review decision then adopts.
pub const AMBIGUOUS_SERIES_TITLE: &str = "Twins";
/// First ambiguous-series candidate id (the one the review test adopts).
///
/// Its TMDB record and season must be served so the pick adopts.
pub const AMBIGUOUS_SERIES_TVDB_A: i64 = 700_001;
/// Second ambiguous-series candidate id (the near-tie that forces review).
pub const AMBIGUOUS_SERIES_TVDB_B: i64 = 700_002;
/// The TMDB id the first ambiguous candidate carries.
pub const AMBIGUOUS_SERIES_TMDB_A: i64 = 800_001;
/// The TMDB id the second ambiguous candidate carries.
pub const AMBIGUOUS_SERIES_TMDB_B: i64 = 800_002;

/// Confident artist name (on disk as `Artist/Album (2020)`, parsed to `Artist`).
///
/// The MusicBrainz pack resolves `Artist`/`Album` to release group
/// [`CONFIDENT_RG_MBID`] credited to artist [`CONFIDENT_ARTIST_MBID`] (two-level
/// score 1.0 → Confident).
pub const CONFIDENT_MUSIC_ARTIST: &str = "Artist";
/// Confident album title (on disk and in the release-group candidate).
pub const CONFIDENT_MUSIC_ALBUM: &str = "Album";
/// Confident album year.
pub const CONFIDENT_MUSIC_YEAR: u16 = 2020;
/// The MusicBrainz artist MBID the scan adds the artist under.
pub const CONFIDENT_ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
/// The MusicBrainz release-group MBID the scan adds the album under.
pub const CONFIDENT_RG_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";

/// Unmatchable music artist name (on disk as `Nemo Ignotus/Nusquam Zzz (1901)`).
///
/// The MB pack returns an empty release-group search → `NoMatch`, so it lands a
/// text-only (music) review row with empty candidates.
pub const UNMATCHABLE_MUSIC_ARTIST: &str = "Nemo Ignotus";
/// Unmatchable album title.
pub const UNMATCHABLE_MUSIC_ALBUM: &str = "Nusquam Zzz";
/// Unmatchable album year.
pub const UNMATCHABLE_MUSIC_YEAR: u16 = 1901;

/// Out-of-roots decoy title (a movies-shaped tree OUTSIDE every registered root).
///
/// The walk is confined to `root_folders().list()`, so this
/// title must never be adopted or reviewed — the primary trust-boundary
/// assertion.
pub const OUTSIDE_MOVIE_TITLE: &str = "Sneaky";
/// Out-of-roots decoy year.
pub const OUTSIDE_MOVIE_YEAR: u16 = 2010;

/// The staged first-run library plus the paths the e2e asserts against.
///
/// All roots live under the harness tempdir so the binary (same user, same
/// filesystem) reads them; [`Self::outside_root`] is a sibling directory
/// deliberately NOT registered as a root folder.
#[derive(Debug, Clone)]
pub struct StagedScanLibrary {
    /// The movies root folder (registered via `POST /api/root-folders`).
    pub movies_root: PathBuf,
    /// The TV root folder.
    pub tv_root: PathBuf,
    /// The music root folder.
    pub music_root: PathBuf,
    /// A sibling directory holding a movies-shaped tree, NEVER registered as a
    /// root — the walk-confinement decoy.
    pub outside_root: PathBuf,

    /// The confident movie's leaf file (`Fight Club (1999)/…Bluray-1080p.mkv`).
    pub confident_movie_file: PathBuf,
    /// The unmatchable movie's leaf file → drives a no-match review row.
    pub unmatchable_movie_file: PathBuf,

    /// The confident series directory.
    pub confident_series_dir: PathBuf,
    /// The confident series' episode leaf files (S01E01, S01E02).
    pub confident_episode_files: Vec<PathBuf>,
    /// The ambiguous series directory → drives a needs-review row.
    pub ambiguous_series_dir: PathBuf,

    /// The confident album directory.
    pub confident_album_dir: PathBuf,
    /// The confident album's track leaf file(s) — real tagged FLAC(s).
    pub confident_track_files: Vec<PathBuf>,
    /// The unmatchable album directory → drives a no-match (text-only) row.
    pub unmatchable_album_dir: PathBuf,

    /// The decoy media file under [`Self::outside_root`].
    pub outside_movie_file: PathBuf,

    /// Whether a non-UTF-8-named leaf was staged under `movies_root`.
    ///
    /// `true` on platforms whose `OsStr` accepts arbitrary bytes (Unix); `false`
    /// where the harness cannot represent it. The scan skips such a leaf with a
    /// WARN, never adopting it and never writing it to a path column.
    pub non_utf8_staged: bool,
}

/// Stage the first-run library fixture tree under `base` and return its handles.
///
/// # Panics
/// Panics on any filesystem-setup failure (unrecoverable test setup), mirroring
/// the other builders in this crate.
#[must_use]
pub fn stage_scan_library(base: &Path) -> StagedScanLibrary {
    let movies_root = base.join("movies");
    let tv_root = base.join("tv");
    let music_root = base.join("music");
    let outside_root = base.join("outside");

    // Movies: one confident leaf, one unmatchable leaf, and (on Unix) a non-UTF-8
    // leaf the walk must skip without adopting.
    let confident_movie_file =
        write_movie(&movies_root, CONFIDENT_MOVIE_TITLE, CONFIDENT_MOVIE_YEAR);
    let unmatchable_movie_file = write_movie(
        &movies_root,
        UNMATCHABLE_MOVIE_TITLE,
        UNMATCHABLE_MOVIE_YEAR,
    );
    let non_utf8_staged = stage_non_utf8_leaf(&movies_root);

    // TV: a confident two-episode series and an ambiguous one-episode series.
    let confident_series_dir = movie_style_dir(&tv_root, CONFIDENT_SERIES_TITLE, 2019);
    let confident_episode_files = write_episodes(&confident_series_dir, &[1, 2]);
    let ambiguous_series_dir = movie_style_dir(&tv_root, AMBIGUOUS_SERIES_TITLE, 2020);
    let _ambiguous_episode_files = write_episodes(&ambiguous_series_dir, &[1]);

    // Music: a confident album and an unmatchable album, each one real FLAC leaf.
    let confident_album_dir = music_album_dir(
        &music_root,
        CONFIDENT_MUSIC_ARTIST,
        CONFIDENT_MUSIC_ALBUM,
        CONFIDENT_MUSIC_YEAR,
    );
    // The confident track carries the release-group tag so in-place adoption's
    // rescan-identity gate matches it to the just-materialised album.
    let confident_track_files = write_tracks(
        &confident_album_dir,
        1,
        CONFIDENT_MUSIC_ARTIST,
        CONFIDENT_MUSIC_ALBUM,
        Some(CONFIDENT_RG_MBID),
    );
    let unmatchable_album_dir = music_album_dir(
        &music_root,
        UNMATCHABLE_MUSIC_ARTIST,
        UNMATCHABLE_MUSIC_ALBUM,
        UNMATCHABLE_MUSIC_YEAR,
    );
    let _unmatchable_track_files = write_tracks(
        &unmatchable_album_dir,
        1,
        UNMATCHABLE_MUSIC_ARTIST,
        UNMATCHABLE_MUSIC_ALBUM,
        None,
    );

    // The out-of-roots decoy, NEVER registered as a root folder.
    let outside_movie_file = write_movie(&outside_root, OUTSIDE_MOVIE_TITLE, OUTSIDE_MOVIE_YEAR);

    StagedScanLibrary {
        movies_root,
        tv_root,
        music_root,
        outside_root,
        confident_movie_file,
        unmatchable_movie_file,
        confident_series_dir,
        confident_episode_files,
        ambiguous_series_dir,
        confident_album_dir,
        confident_track_files,
        unmatchable_album_dir,
        outside_movie_file,
        non_utf8_staged,
    }
}

/// Two copies of one album under `music_root`, each its own folder holding one
/// tagged FLAC of the same stated length: `Album (2020)` and `Album`.
///
/// # Panics
/// Panics on any filesystem-setup failure.
#[must_use]
pub fn stage_album_copies(music_root: &Path) -> Vec<PathBuf> {
    [
        format!("{CONFIDENT_MUSIC_ALBUM} ({CONFIDENT_MUSIC_YEAR})"),
        CONFIDENT_MUSIC_ALBUM.to_owned(),
    ]
    .iter()
    .flat_map(|folder| {
        let dir = music_root.join(CONFIDENT_MUSIC_ARTIST).join(folder);
        fs::create_dir_all(&dir).expect("mkdir album copy dir");
        write_tracks_lasting(
            &dir,
            1,
            CONFIDENT_MUSIC_ARTIST,
            CONFIDENT_MUSIC_ALBUM,
            Some(CONFIDENT_RG_MBID),
            Some(COPY_LENGTH_MS),
        )
    })
    .collect()
}

const COPY_LENGTH_MS: u64 = 200_000;

const MOVIE_COPY_LENGTH: Duration = Duration::from_mins(139);

/// Two copies of the confident movie under `movies_root`.
///
/// Each is a Matroska file of the same stated length and tier in its own
/// folder, told apart by its bytes: `Fight Club (1999)` and a scene-named one.
///
/// # Panics
/// Panics on any filesystem-setup failure.
#[must_use]
pub fn stage_movie_copies(movies_root: &Path) -> Vec<PathBuf> {
    let title = CONFIDENT_MOVIE_TITLE;
    let year = CONFIDENT_MOVIE_YEAR;
    let scene = format!("{}.{year}.1080p.WEB-DL", title.replace(' ', "."));
    [
        (
            format!("{title} ({year})"),
            format!("{title} ({year}) WEBDL-1080p.mkv"),
        ),
        (scene.clone(), format!("{scene}.mkv")),
    ]
    .iter()
    .map(|(folder, name)| {
        let dir = movies_root.join(folder);
        fs::create_dir_all(&dir).expect("mkdir movie copy dir");
        let file = dir.join(name);
        let mut bytes = media_files::mkv(MOVIE_COPY_LENGTH).expect("mkv bytes");
        bytes.extend_from_slice(folder.as_bytes());
        fs::write(&file, bytes).expect("write movie copy");
        file
    })
    .collect()
}

fn write_movie(root: &Path, title: &str, year: u16) -> PathBuf {
    let dir = root.join(format!("{title} ({year})"));
    fs::create_dir_all(&dir).expect("mkdir movie dir");
    let file = dir.join(format!("{title} ({year}) Bluray-1080p.mkv"));
    fs::write(&file, b"video bytes").expect("write movie leaf");
    file
}

fn movie_style_dir(root: &Path, title: &str, year: u16) -> PathBuf {
    let dir = root.join(format!("{title} ({year})"));
    fs::create_dir_all(&dir).expect("mkdir series dir");
    dir
}

fn write_episodes(series_dir: &Path, numbers: &[u16]) -> Vec<PathBuf> {
    let season = series_dir.join("Season 01");
    fs::create_dir_all(&season).expect("mkdir season");
    numbers
        .iter()
        .map(|n| {
            let file = season.join(format!("S01E{n:02} - Title.mkv"));
            fs::write(&file, b"video bytes").expect("write episode leaf");
            file
        })
        .collect()
}

fn music_album_dir(root: &Path, artist: &str, album: &str, year: u16) -> PathBuf {
    let dir = root.join(artist).join(format!("{album} ({year})"));
    fs::create_dir_all(&dir).expect("mkdir album dir");
    dir
}

// Each carries artist/album Vorbis tags (and, when `rg_mbid` is set, the MusicBrainz release-group id) so the import layer's rescan-identity gate and `(disc, track)` slotting both resolve.
fn write_tracks(
    album_dir: &Path,
    count: u16,
    artist: &str,
    album: &str,
    rg_mbid: Option<&str>,
) -> Vec<PathBuf> {
    write_tracks_lasting(album_dir, count, artist, album, rg_mbid, None)
}

fn write_tracks_lasting(
    album_dir: &Path,
    count: u16,
    artist: &str,
    album: &str,
    rg_mbid: Option<&str>,
    length_ms: Option<u64>,
) -> Vec<PathBuf> {
    (1..=count)
        .map(|n| {
            let file = album_dir.join(format!("{n:02} - Track.flac"));
            media_files::write_tagged_flac(
                &file,
                length_ms.map(Duration::from_millis),
                &AudioTags {
                    track: Some(u32::from(n)),
                    title: Some("Track"),
                    artist: Some(artist),
                    album: Some(album),
                    album_artist: Some(artist),
                    release_group: rg_mbid,
                    ..AudioTags::default()
                },
            );
            file
        })
        .collect()
}

fn stage_non_utf8_leaf(movies_root: &Path) -> bool {
    use std::ffi::OsStr;

    let dir = movies_root.join("Weird (2001)");
    fs::create_dir_all(&dir).expect("mkdir non-utf8 movie dir");
    // 0xFF is never valid UTF-8, so this filename cannot be represented as a
    // `str` — the walk must skip it rather than write it to a path column.
    let name = OsStr::from_bytes(b"Weird (2001) \xFF Bluray-1080p.mkv");
    fs::write(dir.join(name), b"video bytes").expect("write non-utf8 leaf");
    true
}

/// One file's identity + mutation-sensitive metadata: size, mtime, inode.
///
/// A move/rename/copy/hardlink of an adopted file changes at least one of these
/// (a copy/hardlink changes the inode; a rewrite changes mtime/len), so an
/// unchanged stamp per path is a positive proof the scan touched nothing on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    /// File length in bytes.
    pub len: u64,
    /// Modification time, nanoseconds since the Unix epoch.
    pub mtime_ns: i128,
    /// Inode number (a copy/hardlink lands a different inode).
    pub ino: u64,
}

/// A whole tree's fingerprint: every entry under the roots but a directory (a
/// file or a symlink) keyed by path.
///
/// Equality means every file is byte-for-byte in place with the same identity —
/// the zero-mutation invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFingerprint(pub BTreeMap<PathBuf, FileStamp>);

/// Fingerprint every entry but a directory under each of `roots` into one map.
///
/// # Panics
/// Panics on a walk/stat failure (unrecoverable test setup).
#[must_use]
pub fn fingerprint_tree(roots: &[&Path]) -> TreeFingerprint {
    let mut map = BTreeMap::new();
    for root in roots {
        stamp_dir(root, &mut map);
    }
    TreeFingerprint(map)
}

// A missing root is treated as empty (a decoy root the caller staged always exists, but a media root with no files is legitimate).
fn stamp_dir(dir: &Path, out: &mut BTreeMap<PathBuf, FileStamp>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let entry = entry.expect("read dir entry");
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).expect("stat entry");
        if meta.is_dir() {
            stamp_dir(&path, out);
        } else {
            out.insert(
                path,
                FileStamp {
                    len: meta.len(),
                    mtime_ns: i128::from(meta.mtime()) * 1_000_000_000
                        + i128::from(meta.mtime_nsec()),
                    ino: meta.ino(),
                },
            );
        }
    }
}

/// A wiremock TMDB pack for the scan's movie and TV legs, registered with
/// `[metadata.tmdb] base_url = "<uri>/3/"`.
///
/// [`CONFIDENT_MOVIE_TITLE`] and [`CONFIDENT_SERIES_TITLE`] each find one
/// candidate, [`AMBIGUOUS_SERIES_TITLE`] two, and every other title none; each
/// series resolves to its TVDB id and serves its season 1. Requests are
/// recorded, so a test can count them.
#[must_use]
pub async fn tmdb_scan_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_matcher("/3/search/movie"))
        .respond_with(|req: &Request| {
            let query = query_value(req, "query").unwrap_or_default().to_lowercase();
            if query.contains("fight") {
                ResponseTemplate::new(200).set_body_json(crate::mocks::tmdb_search_body())
            } else {
                ResponseTemplate::new(200).set_body_json(json!({ "page": 1, "results": [] }))
            }
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_matcher(format!("/3/movie/{CONFIDENT_MOVIE_TMDB}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(crate::mocks::tmdb_movie_body()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_matcher("/3/search/tv"))
        .respond_with(|req: &Request| {
            let query = query_value(req, "query").unwrap_or_default().to_lowercase();
            let rows = if query.contains("show") {
                vec![tmdb_tv_row(
                    CONFIDENT_SERIES_TMDB,
                    CONFIDENT_SERIES_TITLE,
                    2019,
                )]
            } else if query.contains("twins") {
                vec![
                    tmdb_tv_row(AMBIGUOUS_SERIES_TMDB_A, AMBIGUOUS_SERIES_TITLE, 2020),
                    tmdb_tv_row(AMBIGUOUS_SERIES_TMDB_B, AMBIGUOUS_SERIES_TITLE, 2020),
                ]
            } else {
                Vec::new()
            };
            ResponseTemplate::new(200).set_body_json(json!({ "page": 1, "results": rows }))
        })
        .mount(&server)
        .await;
    mount_tmdb_series(
        &server,
        TmdbSeries {
            tmdb_id: CONFIDENT_SERIES_TMDB,
            tvdb_id: CONFIDENT_SERIES_TVDB,
            title: CONFIDENT_SERIES_TITLE,
            year: 2019,
            episodes: &[1, 2],
        },
    )
    .await;
    mount_tmdb_series(
        &server,
        TmdbSeries {
            tmdb_id: AMBIGUOUS_SERIES_TMDB_A,
            tvdb_id: AMBIGUOUS_SERIES_TVDB_A,
            title: AMBIGUOUS_SERIES_TITLE,
            year: 2020,
            episodes: &[1],
        },
    )
    .await;
    mount_tmdb_series(
        &server,
        TmdbSeries {
            tmdb_id: AMBIGUOUS_SERIES_TMDB_B,
            tvdb_id: AMBIGUOUS_SERIES_TVDB_B,
            title: AMBIGUOUS_SERIES_TITLE,
            year: 2020,
            episodes: &[1],
        },
    )
    .await;
    server
}

struct TmdbSeries<'series> {
    tmdb_id: i64,
    tvdb_id: i64,
    title: &'series str,
    year: u16,
    episodes: &'series [u16],
}

fn tmdb_tv_row(tmdb_id: i64, title: &str, year: u16) -> serde_json::Value {
    json!({
        "id": tmdb_id,
        "name": title,
        "original_name": title,
        "first_air_date": format!("{year}-01-01"),
        "overview": "",
        "poster_path": null
    })
}

async fn mount_tmdb_series(server: &MockServer, series: TmdbSeries<'_>) {
    let aired = format!("{}-01-01", series.year);
    Mock::given(method("GET"))
        .and(path_matcher(format!("/3/tv/{}", series.tmdb_id)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": series.title,
            "original_name": series.title,
            "first_air_date": aired,
            "overview": "",
            "status": "Ended",
            "genres": [],
            "networks": [],
            "poster_path": null,
            "backdrop_path": null,
            "seasons": [{ "season_number": 1 }],
            "external_ids": { "imdb_id": null, "tvdb_id": series.tvdb_id }
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_matcher(format!(
            "/3/tv/{}/external_ids",
            series.tmdb_id
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": series.tmdb_id,
            "imdb_id": null,
            "tvdb_id": series.tvdb_id
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_matcher(format!("/3/find/{}", series.tvdb_id)))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tv_results": [tmdb_tv_row(series.tmdb_id, series.title, series.year)]
        })))
        .mount(server)
        .await;
    let episodes: Vec<serde_json::Value> = series
        .episodes
        .iter()
        .map(|number| {
            json!({
                "season_number": 1,
                "episode_number": number,
                "name": format!("Episode {number}"),
                "air_date": aired,
                "overview": ""
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path_matcher(format!("/3/tv/{}/season/1", series.tmdb_id)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "episodes": episodes })))
        .mount(server)
        .await;
}

fn query_value(req: &Request, key: &str) -> Option<String> {
    req.url
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

const CONFIDENT_RELEASE_MBID: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const CONFIDENT_RECORDING_MBID: &str = "f970f1e0-0be9-4fa8-9f3d-6a8d9c3f8e2a";

/// A wiremock MusicBrainz WS/2 pack for the scan's music leg.
///
/// Register with `[metadata.music] base_url = "<uri>/ws/2/"` and any non-empty
/// user_agent. Serves the confident search, the artist and release-group
/// lookups by id, the two-request `album_tracks` flow, and an empty
/// release-group list for the unmatchable album (`NoMatch`).
#[must_use]
pub async fn musicbrainz_scan_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_matcher("/ws/2/release-group"))
        .respond_with(|req: &Request| {
            let query = query_value(req, "query").unwrap_or_default().to_lowercase();
            if query.contains(&CONFIDENT_MUSIC_ALBUM.to_lowercase()) {
                ResponseTemplate::new(200).set_body_json(mb_release_group_search())
            } else {
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "count": 0, "offset": 0, "release-groups": [] }))
            }
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_matcher(format!(
            "/ws/2/artist/{CONFIDENT_ARTIST_MBID}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(mb_artist_lookup()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_matcher(format!(
            "/ws/2/release-group/{CONFIDENT_RG_MBID}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(mb_release_group_lookup()))
        .mount(&server)
        .await;
    // The two-request `album_tracks` flow: the release group's release browse →
    // the canonical release's media[].tracks[].
    Mock::given(method("GET"))
        .and(path_matcher("/ws/2/release"))
        .and(query_param("release-group", CONFIDENT_RG_MBID))
        .respond_with(ResponseTemplate::new(200).set_body_json(mb_release_group_releases()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_matcher(format!(
            "/ws/2/release/{CONFIDENT_RELEASE_MBID}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(mb_release_detail()))
        .mount(&server)
        .await;
    server
}

fn mb_release_group_search() -> serde_json::Value {
    json!({
        "count": 1,
        "offset": 0,
        "release-groups": [
            {
                "id": CONFIDENT_RG_MBID,
                "title": CONFIDENT_MUSIC_ALBUM,
                "primary-type": "Album",
                "first-release-date": "2020-01-01",
                "artist-credit": [
                    { "name": CONFIDENT_MUSIC_ARTIST, "artist": { "id": CONFIDENT_ARTIST_MBID, "name": CONFIDENT_MUSIC_ARTIST } }
                ],
                "score": 100
            }
        ]
    })
}

fn mb_release_group_lookup() -> serde_json::Value {
    json!({
        "id": CONFIDENT_RG_MBID,
        "title": CONFIDENT_MUSIC_ALBUM,
        "primary-type": "Album",
        "first-release-date": "2020-01-01",
        "releases": [{ "id": CONFIDENT_RELEASE_MBID, "status": "Official" }]
    })
}

fn mb_artist_lookup() -> serde_json::Value {
    json!({
        "id": CONFIDENT_ARTIST_MBID,
        "name": CONFIDENT_MUSIC_ARTIST,
        "sort-name": CONFIDENT_MUSIC_ARTIST,
        "type": "Group",
        "genres": []
    })
}

fn mb_release_group_releases() -> serde_json::Value {
    json!({
        "release-count": 1,
        "release-offset": 0,
        "releases": [
            {
                "id": CONFIDENT_RELEASE_MBID,
                "title": CONFIDENT_MUSIC_ALBUM,
                "status": "Official",
                "date": "2020-01-01",
                "media": [{ "position": 1, "format": "Digital Media", "track-count": 1 }],
                "release-group": { "id": CONFIDENT_RG_MBID, "title": CONFIDENT_MUSIC_ALBUM }
            }
        ]
    })
}

// A single disc-1 / track-1 recording so the on-demand track refresh populates exactly the slot the on-disk FLAC resolves to.
fn mb_release_detail() -> serde_json::Value {
    json!({
        "id": CONFIDENT_RELEASE_MBID,
        "title": CONFIDENT_MUSIC_ALBUM,
        "media": [
            {
                "position": 1,
                "tracks": [
                    {
                        "number": "1",
                        "position": 1,
                        "title": "Track",
                        "length": 180_000,
                        "recording": { "id": CONFIDENT_RECORDING_MBID, "title": "Track" },
                        "artist-credit": [{ "name": CONFIDENT_MUSIC_ARTIST, "joinphrase": "" }]
                    }
                ]
            }
        ]
    })
}
