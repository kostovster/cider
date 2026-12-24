use std::path::PathBuf;

use super::{
    STAGING_SUFFIX_MAX_BYTES, TMP_MARKER, TMP_RAND_HEX_DIGITS, TMP_SEPARATOR, temp_path_for,
};

#[test]
fn mint_temp_name_matches_only_the_exact_suffix() {
    // Positive: the real `temp_path_for` shape (16 lowercase hex, digit pid).
    assert!(super::is_mint_temp_name(
        "Movie.mkv.tmp.99.deadbeefdeadbeef"
    ));
    assert!(super::is_mint_temp_name("A.tmp.1.0123456789abcdef"));
    // Decoys: a bare `.tmp.` substring inside a real library name.
    assert!(!super::is_mint_temp_name("Film.2024.tmp.1080p.mkv"));
    assert!(!super::is_mint_temp_name("Movie.tmp.backup.mkv"));
    // Near-misses on each field.
    assert!(!super::is_mint_temp_name("X.tmp.99.notahexstring"));
    assert!(
        !super::is_mint_temp_name("X.tmp.99.deadbeefdeadbee"),
        "15 hex is too short"
    );
    assert!(
        !super::is_mint_temp_name("X.tmp.99.deadbeefdeadbeef0"),
        "17 hex is too long"
    );
    assert!(
        !super::is_mint_temp_name("X.tmp.abc.deadbeefdeadbeef"),
        "pid must be digits"
    );
    assert!(
        !super::is_mint_temp_name("X.tmp.99.DEADBEEFDEADBEEF"),
        "hex mint is lowercase"
    );
    assert!(
        !super::is_mint_temp_name(".tmp.99.deadbeefdeadbeef"),
        "original name is empty"
    );
    assert!(!super::is_mint_temp_name("no-marker-at-all.mkv"));
}

#[test]
fn temp_path_carries_marker_and_keeps_directory() {
    let final_path = PathBuf::from("/lib/Movie (2024)/Movie.mkv");
    let tmp = temp_path_for(&final_path);
    assert_eq!(final_path.parent(), tmp.parent(), "stays in final dir");
    let name = tmp
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with("Movie.mkv.tmp."), "marker present: {name}");
}

#[test]
fn a_temp_suffix_never_outgrows_its_bound() {
    let tmp = temp_path_for(&PathBuf::from("/lib/x.mkv"));
    let name = tmp.file_name().expect("name").len();
    assert!(
        name - "x.mkv".len() <= STAGING_SUFFIX_MAX_BYTES,
        "the suffix of {tmp:?} fits"
    );
    assert_eq!(
        STAGING_SUFFIX_MAX_BYTES,
        format!(
            "{TMP_MARKER}{}{TMP_SEPARATOR}{:0TMP_RAND_HEX_DIGITS$x}",
            u32::MAX,
            u64::MAX
        )
        .len(),
        "the bound is the longest pid and counter the suffix can carry"
    );
}

#[test]
fn temp_paths_are_unique_per_call() {
    let final_path = PathBuf::from("/lib/x.mkv");
    let a = temp_path_for(&final_path);
    let b = temp_path_for(&final_path);
    assert_ne!(a, b, "two staged temps for one final path must differ");
}
