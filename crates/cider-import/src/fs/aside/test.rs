use std::fs;

use tempfile::TempDir;

use crate::fs::test::{roots, write};

use super::link_aside;

#[tokio::test]
async fn a_name_aside_already_linking_the_file_is_taken_and_another_file_s_is_not() {
    let root = TempDir::new().expect("root");
    let path = root.path().join("01 - Song.flac");
    write(&path, b"audio");
    let first = link_aside(roots(&[&root]), path.clone())
        .await
        .expect("the first link");
    let again = link_aside(roots(&[&root]), path.clone())
        .await
        .expect("the same link again");
    fs::remove_file(&first).expect("the name aside goes");
    write(&first, b"another file");
    let beside = link_aside(roots(&[&root]), path.clone())
        .await
        .expect("a counted link");

    assert_eq!(
        (
            root.path().join("01 - Song.flac.set-aside"),
            root.path().join("01 - Song.flac.set-aside"),
            root.path().join("01 - Song (1).flac.set-aside"),
            b"another file".to_vec(),
        ),
        (
            first.clone(),
            again,
            beside,
            fs::read(&first).expect("the name another file holds"),
        ),
        "a name aside that already links the file is its name aside; one another file \
             holds is left to it",
    );
}
