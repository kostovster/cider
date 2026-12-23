use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::slice;

use cider_core::{MediaType, RootFolder};
use jiff::Timestamp;
use tempfile::TempDir;

use super::{ScanUnit, build_unit, walk_root};

pub struct Walked {
    pub units: Vec<ScanUnit>,
    non_utf8: Vec<PathBuf>,
}

// Every unit under `root`.
pub fn walk(root: &Path, media: MediaType) -> Walked {
    let root = RootFolder {
        id: 1,
        path: root.to_string_lossy().into_owned(),
        media_type: media,
        created_at: Timestamp::now(),
        copies_accepted_at: None,
    };
    let roots = slice::from_ref(&root);
    let walked = walk_root(&root, roots, Path::new(""));
    Walked {
        units: walked
            .left
            .into_iter()
            .map(|key| build_unit(key, media, roots))
            .collect(),
        non_utf8: walked.non_utf8,
    }
}

#[test]
fn walk_enumerates_a_movie_file_as_its_own_unit() {
    // Movie grain: the match unit key IS the movie file.
    let root = TempDir::new().expect("tempdir");
    let film = root.path().join("Film (2020)");
    fs::create_dir_all(&film).expect("mkdir");
    fs::write(film.join("Film (2020) Bluray-1080p.mkv"), b"x").expect("write");

    let result = walk(root.path(), MediaType::Movies);
    assert_eq!(1, result.units.len(), "one movie file is one match unit");
}

#[test]
fn walk_groups_a_series_directory_as_one_unit() {
    // TV grain: the series directory is one unit regardless of episode count
    // (a 24-episode series is searched once, not 24 times).
    let root = TempDir::new().expect("tempdir");
    let season = root.path().join("Show (2019)").join("Season 01");
    fs::create_dir_all(&season).expect("mkdir");
    for ep in 1..=3 {
        fs::write(season.join(format!("S01E0{ep} - Title.mkv")), b"x").expect("write");
    }

    let result = walk(root.path(), MediaType::Tv);
    assert_eq!(
        1,
        result.units.len(),
        "a multi-episode series directory is one match unit"
    );
}

#[test]
fn walk_collects_every_episode_file_under_the_series_unit() {
    let root = TempDir::new().expect("tempdir");
    let season = root.path().join("Show (2019)").join("Season 01");
    fs::create_dir_all(&season).expect("mkdir");
    for ep in 1..=3 {
        fs::write(season.join(format!("S01E0{ep} - Title.mkv")), b"x").expect("write");
    }

    let result = walk(root.path(), MediaType::Tv);
    let unit = result.units.first().expect("one unit");
    assert_eq!(
        3,
        unit.files.len(),
        "every leaf episode file is adopted under the series unit"
    );
}

#[test]
fn walk_excludes_non_media_files_from_a_unit() {
    // The walk pre-filters leaf files the same way the import
    // path does — a companion .nfo / .txt is not an importable leaf.
    let root = TempDir::new().expect("tempdir");
    let film = root.path().join("Film (2020)");
    fs::create_dir_all(&film).expect("mkdir");
    fs::write(film.join("Film (2020) Bluray-1080p.mkv"), b"x").expect("write");
    fs::write(film.join("Film (2020).nfo"), b"x").expect("write");

    let result = walk(root.path(), MediaType::Movies);
    let files: Vec<String> = result.units.into_iter().flat_map(|u| u.files).collect();
    assert!(
        !files
            .iter()
            .any(|p| Path::new(p).extension().is_some_and(|e| e == "nfo")),
        "the walk pre-filter drops non-media companion files",
    );
}

#[test]
fn walk_skips_and_counts_non_utf8_paths() {
    // A non-UTF-8 leaf name cannot be stored in the
    // TEXT path columns without a lossy-coercion UNIQUE hazard, so it is
    // skipped and counted at the walk, never adopted.
    let root = TempDir::new().expect("tempdir");
    let film = root.path().join("Film (2020)");
    fs::create_dir_all(&film).expect("mkdir");
    let mut bad = film.into_os_string();
    bad.push(std::ffi::OsStr::from_bytes(b"/\xff\xfe.mkv"));
    fs::write(PathBuf::from(&bad), b"x").expect("write non-utf8");

    let result = walk(root.path(), MediaType::Movies);
    assert_eq!(
        1,
        result.non_utf8.len(),
        "a non-UTF-8 leaf is skipped and counted, never adopted"
    );
}

#[test]
fn a_unit_lists_its_files_in_path_order() {
    let root = TempDir::new().expect("tempdir");
    let album = root.path().join("Artist").join("Album");
    for disc in ["CD1 Bonus", "CD1"] {
        fs::create_dir_all(album.join(disc)).expect("mkdir");
        fs::write(album.join(disc).join("01.flac"), b"x").expect("write");
    }

    let unit = build_unit(album.to_string_lossy().into_owned(), MediaType::Music, &[]);

    assert_eq!(
        vec![
            album.join("CD1").join("01.flac"),
            album.join("CD1 Bonus").join("01.flac")
        ],
        unit.file_paths(),
        "`CD1/01.flac` comes before `CD1 Bonus/01.flac`, by path component",
    );
}

#[test]
fn walk_survives_a_deep_directory_chain() {
    // The walk is iterative (explicit stack), so
    // a pathologically deep directory chain is traversed without one stack
    // frame per level — a recursive walk risks a stack-overflow abort that
    // would leave the run 'running' and crash-loop the daemon on restart.
    // Build as deep a chain as the platform's path limit allows and assert
    // the walk returns rather than aborting the thread.
    let root = TempDir::new().expect("tempdir");
    let mut deep = root.path().to_path_buf();
    let mut depth = 0;
    while depth < 3_000 {
        let next = deep.join("a");
        if fs::create_dir(&next).is_err() {
            break;
        }
        deep = next;
        depth += 1;
    }
    assert!(
        depth > 100,
        "expected a genuinely deep chain, built {depth}"
    );
    // May fail if the leaf path exceeds the path limit; the walk-returns
    // assertion below is the point, not that this specific leaf is found.
    let _ = fs::write(deep.join("Film (2020) Bluray-1080p.mkv"), b"x");

    let result = walk(root.path(), MediaType::Movies);
    assert!(
        result.units.len() <= 1,
        "the iterative walk completes over a deep chain without overflowing"
    );
}
