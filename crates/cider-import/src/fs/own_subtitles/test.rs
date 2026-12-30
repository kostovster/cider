use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use cider_core::SubtitleLanguage;
use cider_test_support::plain_user;
use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::{roots, write};

use super::{drop_orphaned_subtitles, drop_own_subtitles, video_stem, write_own_subtitle};

const NAMES: [&str; 4] = [
    "Harbor Lights.cider.en.srt",
    "Harbor Lights.cider.es.srt",
    "Harbor Lights.cider.de.srt",
    "Harbor Lights.cider.bg.srt",
];

#[tokio::test]
async fn every_subtitle_cider_made_of_a_video_goes_and_nothing_else() {
    let root = TempDir::new().expect("root");
    let video = root.path().join("Harbor Lights/Harbor Lights.mkv");
    let others = [
        "Harbor Lights.mkv",
        "Harbor Lights.en.srt",
        "Harbor Lights.cider.fr.srt",
        "Harbor Lights.Extended.cider.en.srt",
        "Harbor.cider.en.srt",
    ];
    for name in NAMES.into_iter().chain(others) {
        write(&video.with_file_name(name), b"text");
    }

    drop_own_subtitles(roots(&[&root]), vec![video.clone()])
        .await
        .expect("cider's own files go");

    assert_eq!(
        BTreeSet::from(others.map(str::to_owned)),
        names_in(video.parent().expect("the film's folder")),
    );
}

#[tokio::test]
async fn a_link_or_a_folder_under_cider_s_name_stays() {
    let root = TempDir::new().expect("root");
    let elsewhere = root.path().join("elsewhere.srt");
    write(&elsewhere, b"somebody's");
    let video = root.path().join("Harbor Lights.mkv");
    let (link, folder) = (
        video.with_file_name(NAMES[0]),
        video.with_file_name(NAMES[1]),
    );
    std::os::unix::fs::symlink(&elsewhere, &link).expect("a link");
    fs::create_dir(&folder).expect("a folder");

    drop_own_subtitles(roots(&[&root]), vec![video])
        .await
        .expect("neither is a file cider wrote");

    assert_eq!((true, true), (link.is_symlink(), folder.is_dir()));
}

#[tokio::test]
async fn a_video_outside_the_library_keeps_its_subtitles_and_holds_no_other_up() {
    let (root, outside) = (
        TempDir::new().expect("root"),
        TempDir::new().expect("outside"),
    );
    let [ours, theirs] = [&root, &outside].map(|folder| folder.path().join("Harbor Lights.mkv"));
    for video in [&ours, &theirs] {
        write(&video.with_file_name(NAMES[0]), b"text");
    }

    let refused = drop_own_subtitles(roots(&[&root]), vec![theirs.clone(), ours.clone()]).await;

    assert!(
        matches!(refused, Err(FileOpError::OutsideLibrary { .. })),
        "the video outside is told: {refused:?}",
    );
    assert_eq!(
        (true, false),
        (
            theirs.with_file_name(NAMES[0]).exists(),
            ours.with_file_name(NAMES[0]).exists(),
        ),
    );
}

#[tokio::test]
async fn a_video_of_the_stem_under_any_ending_keeps_the_subtitles() {
    for (standing, stays) in [
        ("Harbor Lights.MP4", true),
        ("Harbor Lights.Extended.mkv", false),
        ("Harbor Lights.nfo", false),
        ("harbor lights.mkv", false),
    ] {
        let root = TempDir::new().expect("root");
        let gone = root.path().join("Harbor Lights.mkv");
        let own = gone.with_file_name(NAMES[0]);
        write(&own, b"text");
        write(&gone.with_file_name(standing), b"beside");

        drop_orphaned_subtitles(roots(&[&root]), vec![gone])
            .await
            .expect("the folder reads");

        assert_eq!(stays, own.exists(), "beside {standing}");
    }
}

#[tokio::test]
async fn a_folder_that_is_gone_or_shut_drops_nothing() {
    let root = TempDir::new().expect("root");
    let library = roots(&[&root]);

    drop_orphaned_subtitles(
        library.clone(),
        vec![root.path().join("gone/Harbor Lights.mkv")],
    )
    .await
    .expect("a folder that is gone holds no subtitle");

    let shut = root.path().join("shut");
    let video = shut.join("Harbor Lights.mkv");
    let own = video.with_file_name(NAMES[0]);
    write(&own, b"text");
    let set_mode = |mode| {
        fs::set_permissions(&shut, fs::Permissions::from_mode(mode)).expect("the mode is set");
    };
    // It can be entered and written to, but not listed.
    set_mode(0o300);
    let refused = plain_user::as_plain_user(|| drop_orphaned_subtitles(library, vec![video]));
    set_mode(0o700);

    assert!(
        matches!(refused, Err(FileOpError::PermissionDenied { .. })),
        "nobody knows whether the video stands: {refused:?}",
    );
    assert!(own.exists());
}

#[tokio::test]
async fn a_subtitle_that_cannot_be_written_leaves_nothing_behind() {
    let (root, outside) = (
        TempDir::new().expect("root"),
        TempDir::new().expect("outside"),
    );
    let long = format!("{}.mkv", "n".repeat(250));
    let taken = root.path().join("Harbor Lights.mkv");
    write(&taken.with_file_name(NAMES[3]), b"already here");
    let write_beside = |video: &Path| {
        write_own_subtitle(
            roots(&[&root]),
            video.to_path_buf(),
            SubtitleLanguage::Bulgarian,
            "text".to_owned(),
        )
    };
    for video in [&taken, &root.path().join(&long)] {
        write(video, b"video");
    }
    let stranger = outside.path().join("Harbor Lights.mkv");
    write(&stranger, b"video");

    let refused = write_beside(&taken).await;
    assert!(
        matches!(refused, Err(FileOpError::DestinationExists { .. })),
        "a taken name: {refused:?}",
    );
    let refused = write_beside(&root.path().join(&long)).await;
    assert!(
        matches!(refused, Err(FileOpError::Io { .. })),
        "a name longer than a disk takes: {refused:?}",
    );
    let refused = write_beside(&root.path().join("Gone.mkv")).await;
    assert!(
        matches!(refused, Err(FileOpError::Io { .. })),
        "a video that is gone: {refused:?}",
    );
    let refused = write_beside(&stranger).await;
    assert!(
        matches!(refused, Err(FileOpError::OutsideLibrary { .. })),
        "a video outside the library: {refused:?}",
    );
    assert_eq!(
        (
            BTreeSet::from([long, "Harbor Lights.mkv".to_owned(), NAMES[3].to_owned()]),
            BTreeSet::from(["Harbor Lights.mkv".to_owned()]),
        ),
        (names_in(root.path()), names_in(outside.path())),
    );
}

#[test]
fn a_stem_is_read_from_a_video_s_name_alone() {
    for (name, stem) in [
        ("Harbor Lights.mkv", Some("Harbor Lights")),
        ("Harbor.Lights.2019.M4V", Some("Harbor.Lights.2019")),
        ("Harbor Lights.srt", None),
        ("Harbor Lights.mkv.tmp.1.deadbeefdeadbeef", None),
        (".mkv", None),
    ] {
        assert_eq!(stem, video_stem(OsStr::new(name)), "{name}");
    }
}

fn names_in(folder: &Path) -> BTreeSet<String> {
    fs::read_dir(folder)
        .expect("the folder lists")
        .map(|entry| {
            let name = entry.expect("an entry").file_name();
            name.into_string().expect("a name in UTF-8")
        })
        .collect()
}
