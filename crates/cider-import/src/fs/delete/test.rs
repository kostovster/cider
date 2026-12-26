use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::{outside_path, roots, write};

use super::{
    Duplicate, delete_copy_within_roots, delete_equal_copy, delete_partial_within_roots,
    delete_second_name, delete_within_roots,
};

#[tokio::test]
async fn a_delete_within_roots_removes_a_file_in_any_root() {
    let first = TempDir::new().expect("first root");
    let second = TempDir::new().expect("second root");
    let folder = second.path().join("Show/Season 01");
    fs::create_dir_all(&folder).expect("mkdir folder");
    let file = folder.join("Show.S01E01.mkv");
    write(&file, b"bytes");

    delete_within_roots(roots(&[&first, &second]), vec![file.clone()])
        .await
        .expect("delete within the roots");

    assert!(!file.exists(), "a file under the second root is deleted");
}

#[tokio::test]
async fn a_copy_is_deleted_only_while_the_file_it_copies_stands() {
    let root = TempDir::new().expect("root");
    let kept = root.path().join("Artist/Album/01 - Song.flac");
    let copy = root.path().join("Artist/Album (2018)/01 Song.flac");
    for (path, bytes) in [(&kept, &b"audio"[..]), (&copy, &b"audio"[..])] {
        fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir folder");
        write(path, bytes);
    }
    let empty = root.path().join("Artist/Album/02 - Empty.flac");
    write(&empty, b"");
    let gone = root.path().join("Artist/Album/03 - Gone.flac");
    let delete = |kept: &Path| {
        delete_copy_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: copy.clone(),
                kept: kept.to_path_buf(),
            },
        )
    };

    let while_gone = delete(&gone).await.expect("a gone kept file is no error");
    let while_empty = delete(&empty)
        .await
        .expect("an empty kept file is no error");
    let while_itself = delete(&copy).await.expect("the copy as its own kept file");
    let standing = (copy.exists(), kept.exists());
    let deleted = delete(&kept).await.expect("the copy is deleted");

    assert_eq!(
        ((false, false, false), (true, true), (true, false, true)),
        (
            (while_gone, while_empty, while_itself),
            standing,
            (deleted, copy.exists(), kept.exists()),
        ),
        "the copy stays while its kept file is gone, empty or itself, and goes once \
             the kept file stands",
    );
}

#[tokio::test]
async fn a_copy_linked_to_a_download_is_deleted_by_name_and_the_download_keeps_its_bytes() {
    let root = TempDir::new().expect("root");
    let downloads = TempDir::new().expect("downloads");
    let seeding = downloads.path().join("01 Song.flac");
    write(&seeding, b"audio");
    let kept = root.path().join("Artist/Album/01 - Song.flac");
    let copy = root.path().join("Artist/Album (2018)/01 Song.flac");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    fs::create_dir_all(copy.parent().expect("a folder")).expect("mkdir folder");
    write(&kept, b"audio");
    fs::hard_link(&seeding, &copy).expect("the copy links the download");

    let deleted = delete_copy_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: copy.clone(),
            kept: kept.clone(),
        },
    )
    .await
    .expect("the copy is deleted");

    assert_eq!(
        (true, false, b"audio".to_vec()),
        (
            deleted,
            copy.exists(),
            fs::read(&seeding).expect("the download reads")
        ),
        "only the library name goes; the seeding download keeps its bytes",
    );
}

#[tokio::test]
async fn a_second_name_goes_only_while_it_links_the_kept_file() {
    let root = TempDir::new().expect("root");
    let kept = root.path().join("Artist/Album [Single]/01 - Song.flac");
    let linked = root.path().join("Artist/Album/01 - Song.flac");
    let twin = root.path().join("Artist/Album/02 - Song.flac");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    fs::create_dir_all(linked.parent().expect("a folder")).expect("mkdir folder");
    write(&kept, b"audio");
    write(&twin, b"audio");
    fs::hard_link(&kept, &linked).expect("a second name");

    let twin_deleted = delete_second_name(roots(&[&root]), twin.clone(), kept.clone())
        .await
        .expect("equal bytes in another file are no error");
    let linked_deleted = delete_second_name(roots(&[&root]), linked.clone(), kept.clone())
        .await
        .expect("the second name is deleted");

    assert_eq!(
        ((false, true), (true, false), true),
        (
            (twin_deleted, twin.exists()),
            (linked_deleted, linked.exists()),
            kept.exists(),
        ),
        "a file of equal bytes is another file and stays; a second name of the kept \
             file goes",
    );
}

#[tokio::test]
async fn another_way_to_the_kept_file_is_no_second_name_of_it() {
    let root = TempDir::new().expect("root");
    let downloads = TempDir::new().expect("downloads");
    let kept = root.path().join("New/01 - Song.flac");
    write(&kept, b"audio");
    fs::hard_link(&kept, downloads.path().join("seeding.flac")).expect("a second link");
    let linked_folder = root.path().join("Linked");
    std::os::unix::fs::symlink(root.path().join("New"), &linked_folder).expect("symlink");

    let deleted = delete_second_name(
        roots(&[&root]),
        linked_folder.join("01 - Song.flac"),
        kept.clone(),
    )
    .await
    .expect("the pair is judged");

    assert_eq!(
        (false, true),
        (deleted, kept.exists()),
        "the file's only name here stays, though its inode has another elsewhere",
    );
}

#[tokio::test]
async fn a_second_name_of_an_empty_file_goes_too() {
    let root = TempDir::new().expect("root");
    let kept = root.path().join("new.nfo");
    let linked = root.path().join("old.nfo");
    write(&kept, b"");
    fs::hard_link(&kept, &linked).expect("a second name");

    let deleted = delete_second_name(roots(&[&root]), linked.clone(), kept.clone())
        .await
        .expect("the second name is deleted");

    assert_eq!(
        (true, false, true),
        (deleted, linked.exists(), kept.exists()),
        "one file needs no bytes to be known as itself",
    );
}

#[tokio::test]
async fn an_equal_copy_goes_and_one_of_other_bytes_or_the_file_itself_stays() {
    let root = TempDir::new().expect("root");
    let kept = root.path().join("New/cover.jpg");
    let empty_kept = root.path().join("New/empty.nfo");
    let equal = root.path().join("Old/cover.jpg");
    let other = root.path().join("Old/back.jpg");
    let empty = root.path().join("Old/empty.nfo");
    for (path, bytes) in [
        (&kept, &b"art"[..]),
        (&empty_kept, b""),
        (&equal, b"art"),
        (&other, b"tra"),
        (&empty, b""),
    ] {
        fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir folder");
        write(path, bytes);
    }
    let linked_folder = root.path().join("Linked");
    std::os::unix::fs::symlink(root.path().join("New"), &linked_folder).expect("symlink");
    let mut deleted = Vec::new();
    for (copy, kept) in [
        (&equal, &kept),
        (&other, &kept),
        (&empty, &empty_kept),
        (&linked_folder.join("cover.jpg"), &kept),
        (&root.path().join("Old/gone.jpg"), &kept),
    ] {
        deleted.push(
            delete_equal_copy(
                roots(&[&root]),
                Duplicate {
                    copy: copy.clone(),
                    kept: kept.clone(),
                },
            )
            .await
            .expect("the pair is judged"),
        );
    }

    assert_eq!(
        (
            vec![true, false, true, false, false],
            (false, true, false, true),
        ),
        (
            deleted,
            (
                equal.exists(),
                other.exists(),
                empty.exists(),
                kept.exists()
            ),
        ),
        "the kept file reached through a linked folder is the file itself",
    );
}

#[tokio::test]
async fn a_copy_that_is_the_kept_file_itself_is_never_deleted() {
    let root = TempDir::new().expect("root");
    let downloads = TempDir::new().expect("downloads");
    let seeding = downloads.path().join("01 Song.flac");
    write(&seeding, b"audio");
    let kept = root.path().join("Artist/Album/01 - Song.flac");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    fs::hard_link(&seeding, &kept).expect("the kept file links the download");
    let spelled_again = root.path().join("Artist/Album/../Album/01 - Song.flac");

    let deleted = delete_copy_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: spelled_again,
            kept: kept.clone(),
        },
    )
    .await
    .expect("the same file named twice is no error");

    assert_eq!(
        (false, true),
        (deleted, kept.exists()),
        "a copy naming the kept file itself is refused, though its inode has a second \
             name",
    );
}

#[tokio::test]
async fn a_copy_outside_every_root_is_refused() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let kept = root.path().join("01 - Song.flac");
    write(&kept, b"audio");
    let copy = outside.path().join("01 Song.flac");
    write(&copy, b"audio");

    let err = delete_copy_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: copy.clone(),
            kept,
        },
    )
    .await
    .expect_err("a copy outside every root is refused");

    assert_eq!(
        (true, copy.display().to_string()),
        (copy.exists(), outside_path(err)),
    );
}

#[tokio::test]
async fn a_partial_download_is_deleted_only_while_the_file_its_twins_track_keeps_stands() {
    let root = TempDir::new().expect("root");
    let folder = root.path().join("Onra/Swing Convention");
    fs::create_dir_all(&folder).expect("mkdir folder");
    let partial = folder.join("01 - Intro.m4a");
    write(&partial, b"ftyp, no moov");
    let kept = root
        .path()
        .join("OXP/Swing Convention (2020)/01 - Intro.m4a");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    write(&kept, b"audio");
    let gone = folder.join("01 - Intro(1).m4a");
    let delete = |kept: &Path| {
        delete_partial_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: partial.clone(),
                kept: kept.to_path_buf(),
            },
        )
    };

    let while_gone = delete(&gone).await.expect("a gone kept file is no error");
    let while_itself = delete(&partial)
        .await
        .expect("the partial as its own kept file");
    let standing = partial.exists();
    let deleted = delete(&kept).await.expect("the partial is deleted");

    assert_eq!(
        ((false, false), true, (true, false, true)),
        (
            (while_gone, while_itself),
            standing,
            (deleted, partial.exists(), kept.exists()),
        ),
        "the partial stays while the kept file is gone or itself, and goes once it stands",
    );
}

#[tokio::test]
async fn a_partial_download_outside_every_root_is_refused() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let kept = root.path().join("01 - Intro.m4a");
    write(&kept, b"audio");
    let partial = outside.path().join("01 - Intro.m4a");
    write(&partial, b"ftyp, no moov");

    let err = delete_partial_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: partial.clone(),
            kept,
        },
    )
    .await
    .expect_err("a partial outside every root is refused");

    assert_eq!(
        (true, partial.display().to_string()),
        (partial.exists(), outside_path(err)),
        "the partial outside every root stays, and the refusal names it",
    );
}

#[tokio::test]
async fn a_delete_within_roots_counts_a_file_already_gone_as_deleted() {
    let root = TempDir::new().expect("root");
    let kept_folder = root.path().join("Show/Season 02");
    fs::create_dir_all(&kept_folder).expect("mkdir folder");
    let other = kept_folder.join("Show.S02E01.mkv");
    write(&other, b"bytes");

    delete_within_roots(
        roots(&[&root]),
        vec![
            root.path().join("gone.mkv"),
            root.path().join("Show/Season 01/Show.S01E01.mkv"),
            other.clone(),
        ],
    )
    .await
    .expect("a file or folder already gone is the delete done");

    assert!(!other.exists(), "the file still on disk is deleted");
}

#[tokio::test]
async fn a_delete_within_roots_refuses_every_file_when_one_lies_outside_them() {
    let root = TempDir::new().expect("root");
    let inside = root.path().join("Show.S01E01.mkv");
    write(&inside, b"bytes");
    let outside = TempDir::new().expect("outside");
    let elsewhere = outside.path().join("Show.S01E02.mkv");
    write(&elsewhere, b"bytes");

    let err = delete_within_roots(roots(&[&root]), vec![inside.clone(), elsewhere.clone()])
        .await
        .expect_err("a file outside every root refuses the delete");

    assert_eq!(
        (true, true, elsewhere.display().to_string()),
        (inside.exists(), elsewhere.exists(), outside_path(err)),
        "nothing is deleted and the refusal names the file outside",
    );
}

#[tokio::test]
async fn a_delete_within_roots_follows_no_symlinked_folder_out_of_them() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let file = outside.path().join("Show.S01E01.mkv");
    write(&file, b"bytes");
    let link = root.path().join("Show");
    std::os::unix::fs::symlink(outside.path(), &link).expect("symlinked folder");
    let through = link.join("Show.S01E01.mkv");

    let err = delete_within_roots(roots(&[&root]), vec![through.clone()])
        .await
        .expect_err("a path leaving the root through a symlinked folder is refused");

    assert_eq!(
        (true, through.display().to_string()),
        (file.exists(), outside_path(err)),
        "the file the link leads to stays",
    );
}

#[tokio::test]
async fn a_delete_within_roots_unlinks_a_symlinked_file_not_its_target() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let target = outside.path().join("real.mkv");
    write(&target, b"bytes");
    let link = root.path().join("Show.S01E01.mkv");
    std::os::unix::fs::symlink(&target, &link).expect("symlinked file");

    delete_within_roots(roots(&[&root]), vec![link.clone()])
        .await
        .expect("delete the link");

    assert_eq!(
        (false, true),
        (link.symlink_metadata().is_ok(), target.exists()),
        "the link inside the root goes and the file it points at stays",
    );
}

#[tokio::test]
async fn a_delete_under_a_root_that_cannot_be_resolved_is_refused() {
    let parent = TempDir::new().expect("parent");
    let unmounted = parent.path().join("unmounted");
    let recorded = unmounted.join("Show/Show.S01E01.mkv");

    let err = delete_within_roots(vec![unmounted], vec![recorded.clone()])
        .await
        .expect_err("a file under an unreachable root is not taken as gone");

    assert_eq!(recorded.display().to_string(), outside_path(err));
}

#[tokio::test]
async fn a_delete_within_roots_fails_on_a_file_it_cannot_remove() {
    let root = TempDir::new().expect("root");
    let folder = root.path().join("Show.S01E01.mkv");
    fs::create_dir_all(&folder).expect("a folder where the file should be");

    let err = delete_within_roots(roots(&[&root]), vec![folder])
        .await
        .expect_err("a path that is a folder cannot be removed as a file");

    assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
}

#[tokio::test]
async fn a_delete_of_no_files_is_done() {
    delete_within_roots(Vec::new(), Vec::new())
        .await
        .expect("nothing to delete");
}
