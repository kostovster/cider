use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::{roots, write};

use super::{LinkRefusal, Linked, link, sync_folder};

fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let ino = |path: &Path| fs::symlink_metadata(path).expect("stat").ino();
    ino(a) == ino(b)
}

#[tokio::test]
async fn a_link_makes_the_folders_it_needs_and_names_them() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Artist/Old/01.flac");
    write(&from, b"audio");
    let album = root.path().join("Artist/New (2003)");
    let to = album.join("CD1/01 - Song.flac");

    let linked = link(roots(&[&root]), from.clone(), to.clone())
        .await
        .expect("links");

    assert_eq!(
        (
            Linked {
                made: Some(vec![album.clone(), album.join("CD1")]),
            },
            true,
        ),
        (linked, same_file(&from, &to)),
    );
    assert_eq!(
        Linked { made: None },
        link(roots(&[&root]), from, to).await.expect("stands"),
        "a name that links the file already stands as it is",
    );
}

#[tokio::test]
async fn a_name_another_file_holds_is_refused_and_that_file_kept() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("01.flac");
    let to = root.path().join("01 - Song.flac");
    write(&from, b"audio");
    write(&to, b"audio");

    let refusal = link(roots(&[&root]), from.clone(), to.clone()).await;

    assert!(
        matches!(refusal, Err(LinkRefusal::NameHeld)),
        "{refusal:?}: equal bytes in another file are another file",
    );
    assert!(!same_file(&from, &to), "neither file changed");
}

#[tokio::test]
async fn a_name_that_is_only_another_way_to_the_file_is_none_it_gained() {
    let root = TempDir::new().expect("root");
    let downloads = TempDir::new().expect("downloads");
    let from = root.path().join("New/01.flac");
    write(&from, b"audio");
    fs::hard_link(&from, downloads.path().join("seeding.flac")).expect("a second link");
    let linked = root.path().join("Linked");
    std::os::unix::fs::symlink(root.path().join("New"), &linked).expect("symlink");
    let to = linked.join("01.flac");

    let refusal = link(roots(&[&root]), from.clone(), to.clone()).await;

    assert!(
        matches!(
            &refusal,
            Err(LinkRefusal::Refused(FileOpError::DestinationExists { path }))
                if Path::new(path) == to
        ),
        "{refusal:?}",
    );
    assert!(from.exists(), "the file keeps its only name here");
}

#[tokio::test]
async fn a_source_that_is_gone_or_a_symlink_is_refused_with_no_folder_made() {
    let root = TempDir::new().expect("root");
    let file = root.path().join("real.flac");
    write(&file, b"audio");
    let symlink = root.path().join("link.flac");
    std::os::unix::fs::symlink(&file, &symlink).expect("symlink");
    let to = root.path().join("New/01.flac");

    let gone = link(roots(&[&root]), root.path().join("gone.flac"), to.clone()).await;
    let linked = link(roots(&[&root]), symlink, to).await;

    assert!(matches!(gone, Err(LinkRefusal::SourceGone)), "{gone:?}");
    assert!(
        matches!(linked, Err(LinkRefusal::SourceNotAFile)),
        "{linked:?}",
    );
    assert!(!root.path().join("New").exists(), "no folder is left");
}

#[tokio::test]
async fn a_name_outside_every_root_is_refused() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let from = root.path().join("01.flac");
    write(&from, b"audio");

    let refusal = link(roots(&[&root]), from, outside.path().join("01.flac")).await;

    assert!(
        matches!(
            refusal,
            Err(LinkRefusal::Refused(FileOpError::OutsideLibrary { .. }))
        ),
        "{refusal:?}",
    );
}

#[tokio::test]
async fn a_folder_syncs_and_one_the_disk_cannot_sync_is_an_error_that_names_it() {
    let folder = TempDir::new().expect("a folder");

    let synced = sync_folder(folder.path().to_path_buf()).await;
    // A folder of the kernel's own opens and refuses to be synced.
    let refused = sync_folder(PathBuf::from("/proc")).await;

    assert!(synced.is_ok(), "{synced:?}");
    assert!(
        matches!(&refused, Err(FileOpError::Io { path, .. }) if path == "/proc"),
        "{refused:?}",
    );
}

#[tokio::test]
async fn a_disk_that_refuses_the_link_gets_no_copy_and_no_folder() {
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let root = TempDir::new().expect("root");
    let other_disk = TempDir::new_in(shm).expect("a folder on another disk");
    let from = root.path().join("01.flac");
    write(&from, b"audio");
    if fs::hard_link(&from, other_disk.path().join("probe")).is_ok() {
        return;
    }

    let refusal = link(
        roots(&[&root, &other_disk]),
        from.clone(),
        other_disk.path().join("Artist/New/01.flac"),
    )
    .await;

    assert!(
        matches!(refusal, Err(LinkRefusal::Refused(FileOpError::Io { .. }))),
        "{refusal:?}",
    );
    assert_eq!(
        (true, false),
        (from.exists(), other_disk.path().join("Artist").exists()),
    );
}
