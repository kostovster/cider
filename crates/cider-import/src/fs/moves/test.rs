use std::borrow::Cow;
use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use lofty::file::TaggedFileExt as _;
use lofty::prelude::Accessor as _;
use tempfile::TempDir;

use crate::audio_fixtures;
use crate::fs::staging::FileStamp;
use crate::fs::temp_name::temp_path_for;
use crate::fs::test::{outside_path, roots, write};
use crate::fs::{FileOpError, identity};
use crate::music::tags::{SongTags, SourceRelease, TitleTags};

use super::{Move, StagedMoves, commit_replacements, discard_replacements, stage_moves};

#[tokio::test]
async fn a_move_lands_a_hardlink_of_its_source_inside_the_root() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/01 - Song.flac");
    let to = root.path().join("Artist/Album/01 - Song.flac");
    write(&from, b"audio");

    let pending = stage_moves(roots(&[&root]), vec![Move::new(from.clone(), to.clone())])
        .await
        .expect("the move lands");

    assert_eq!(
        (Vec::new(), true),
        (
            pending,
            cider_test_support::hard_link::is_hard_link_of(&from, &to)
        ),
        "the destination is a hardlink of the source, which stays",
    );
}

#[tokio::test]
async fn a_move_onto_an_existing_destination_is_refused_and_keeps_both() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"new copy");
    write(&to, b"held copy");

    let refused = stage_moves(roots(&[&root]), vec![Move::new(from.clone(), to.clone())]).await;

    assert_eq!(
        (true, b"new copy".to_vec(), b"held copy".to_vec(), 1),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            fs::read(&from).expect("source"),
            fs::read(&to).expect("destination"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "both files stay as they were and no staged copy is left",
    );
}

#[tokio::test]
async fn a_move_whose_destination_lies_outside_every_root_stages_nothing() {
    let root = TempDir::new().expect("root");
    let elsewhere = TempDir::new().expect("elsewhere");
    let from = root.path().join("Old/01 - Song.flac");
    let inside = root.path().join("Album/01 - Song.flac");
    let outside = elsewhere.path().join("Album/01 - Song.flac");
    write(&from, b"audio");

    let refused = stage_moves(
        roots(&[&root]),
        vec![
            Move::new(from.clone(), inside.clone()),
            Move::new(from.clone(), outside.clone()),
        ],
    )
    .await
    .expect_err("the second destination is outside the library");

    assert_eq!(
        (outside.display().to_string(), false, false),
        (outside_path(refused), inside.exists(), outside.exists()),
        "the move set is refused before any file is staged",
    );
}

#[tokio::test]
async fn a_same_path_replace_takes_the_name_only_once_committed() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Copy/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"better copy");
    write(&to, b"replaced copy");
    let replaced = identity(&to)
        .await
        .expect("stat")
        .expect("the replaced file");

    let pending = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
    )
    .await
    .expect("the replacement stages");
    let before_commit = fs::read(&to).expect("destination before");
    commit_replacements(pending)
        .await
        .expect("the replacement commits");

    assert_eq!(
        (b"replaced copy".to_vec(), b"better copy".to_vec(), 1,),
        (
            before_commit,
            fs::read(&to).expect("destination after"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "the replaced file keeps its name until the commit renames the copy over it",
    );
}

#[tokio::test]
async fn a_replacement_is_kept_out_when_another_file_took_its_destination() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Copy/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"better copy");
    write(&to, b"replaced copy");
    let replaced = identity(&to)
        .await
        .expect("stat")
        .expect("the replaced file");
    let pending = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
    )
    .await
    .expect("the replacement stages");
    fs::remove_file(&to).expect("the replaced file goes");
    write(&to, b"someone else's file");

    let refused = commit_replacements(pending).await;

    assert_eq!(
        (true, b"someone else's file".to_vec(), 1),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            fs::read(&to).expect("destination"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "the newcomer keeps the name and the staged copy is removed",
    );
}

#[tokio::test]
async fn a_retagged_move_never_writes_into_a_hardlinked_inode() {
    let downloads = TempDir::new().expect("downloads");
    let root = TempDir::new().expect("root");
    let download = downloads.path().join("Release/02 Sonic Bloom.flac");
    let from = root.path().join("Old/02 Sonic Bloom.flac");
    let to = root
        .path()
        .join("Blu Mar Ten/Album (2003)/02 - Sonic Bloom.flac");
    audio_fixtures::write_flac_blocking(&download, "Old Folder Name");
    fs::create_dir_all(from.parent().expect("folder")).expect("mkdir");
    fs::hard_link(&download, &from).expect("the library name links the download");
    let seeded = fs::read(&download).expect("download bytes");

    stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).retagged(title_tags("Album"))],
    )
    .await
    .expect("the retagged move lands");

    assert_eq!(
        (seeded, Some("Album".to_owned()), false),
        (
            fs::read(&download).expect("download bytes"),
            album_of(&to),
            cider_test_support::hard_link::is_hard_link_of(&from, &to),
        ),
        "the seeding download keeps its bytes; only a private copy is tagged",
    );
}

#[tokio::test]
async fn a_song_whose_tag_cannot_be_written_aborts_the_move() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/02 Sonic Bloom.m4a");
    let to = root.path().join("Album/02 - Sonic Bloom.m4a");
    let fragments = [
        audio_fixtures::minimal_m4a(&[b"first chunk"], true),
        audio_fixtures::atom(b"moof", b"a fragment"),
    ];
    write(&from, &fragments.concat());

    let refused = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).retagged(title_tags("Album"))],
    )
    .await;

    assert_eq!(
        (true, fragments.concat(), false),
        (
            matches!(refused, Err(FileOpError::Retag { .. })),
            fs::read(&from).expect("source bytes"),
            to.parent().expect("folder").exists(),
        ),
        "no copy is made of a layout cider does not write, and the source stays",
    );
}

#[tokio::test]
async fn a_song_renamed_in_place_takes_its_tags_owner_and_mode_with_it() {
    let root = TempDir::new().expect("root");
    let song = root.path().join("Album/02 - Sonic Bloom.flac");
    audio_fixtures::write_flac_blocking(&song, "Old Folder Name");
    fs::set_permissions(&song, fs::Permissions::from_mode(0o640)).expect("mode");
    let before = fs::metadata(&song).expect("stat");
    let retag = |held| {
        vec![
            Move::new(song.clone(), song.clone())
                .retagged(title_tags("Album"))
                .replacing(held),
        ]
    };
    let held = identity(&song).await.expect("stat").expect("the song");

    let pending = stage_moves(roots(&[&root]), retag(held))
        .await
        .expect("the song stages");
    let written = pending.len();
    commit_replacements(pending).await.expect("the song lands");
    let held = identity(&song).await.expect("stat").expect("the song");
    let second = stage_moves(roots(&[&root]), retag(held))
        .await
        .expect("nothing differs");

    let after = fs::metadata(&song).expect("stat");
    assert_eq!(
        (
            1,
            Vec::new(),
            Some("Album".to_owned()),
            (before.uid(), before.gid(), before.mode()),
            1,
        ),
        (
            written,
            second,
            album_of(&song),
            (after.uid(), after.gid(), after.mode()),
            fs::read_dir(song.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "the copy takes the song's name with its owner and mode, and a song that carries every \
         name already is not copied",
    );
}

#[tokio::test]
async fn a_retagged_move_of_a_file_that_carries_its_tags_links_it() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/02 Sonic Bloom.flac");
    let tagged = root.path().join("Album/02 - Sonic Bloom.flac");
    let again = root.path().join("Album/02 - Again.flac");
    audio_fixtures::write_flac_blocking(&from, "Old Folder Name");
    for (source, to) in [(&from, &tagged), (&tagged, &again)] {
        stage_moves(
            roots(&[&root]),
            vec![Move::new(source.clone(), to.clone()).retagged(title_tags("Album"))],
        )
        .await
        .expect("the move lands");
    }

    assert!(
        cider_test_support::hard_link::is_hard_link_of(&tagged, &again),
        "nothing differs, so nothing is copied",
    );
}

#[tokio::test]
async fn a_batch_naming_one_destination_twice_stages_nothing() {
    let root = TempDir::new().expect("root");
    let first = root.path().join("Copy A/01.flac");
    let second = root.path().join("Copy B/01.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&first, b"first copy");
    write(&second, b"second copy");

    let refused = stage_moves(
        roots(&[&root]),
        vec![
            Move::new(first.clone(), to.clone()),
            Move::new(second.clone(), to.clone()),
        ],
    )
    .await;

    assert_eq!(
        (true, false),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            to.parent().expect("folder").exists(),
        ),
        "the repeated destination is refused before anything is staged",
    );
}

#[tokio::test]
async fn a_batch_whose_staging_fails_part_way_leaves_no_staged_copy() {
    let root = TempDir::new().expect("root");
    let first = root.path().join("Copy/01.flac");
    let missing = root.path().join("Copy/02.flac");
    let album = root.path().join("Album");
    write(&first, b"first copy");

    let failed = stage_moves(
        roots(&[&root]),
        vec![
            Move::new(first.clone(), album.join("01 - Song.flac")),
            Move::new(missing, album.join("02 - Song.flac")),
        ],
    )
    .await;

    assert_eq!(
        (true, true, 0),
        (
            matches!(failed, Err(FileOpError::Io { .. })),
            first.exists(),
            fs::read_dir(&album).expect("list").count(),
        ),
        "the copy staged before the failure goes, its source stays: {failed:?}",
    );
}

#[test]
fn a_batch_whose_commit_fails_part_way_takes_back_the_names_it_landed() {
    let root = TempDir::new().expect("root");
    let first = root.path().join("Album/01 - Song.flac");
    let second = root.path().join("Album/02 - Song.flac");
    let staged: Vec<(PathBuf, PathBuf, Option<FileStamp>)> = [&first, &second]
        .into_iter()
        .map(|to| {
            let tmp = temp_path_for(to);
            write(&tmp, b"staged copy");
            (tmp, to.clone(), None)
        })
        .collect();
    write(&second, b"a writer took this name after the check");

    let refused = StagedMoves {
        items: staged,
        committed: false,
    }
    .commit_blocking();

    assert_eq!(
        (
            true,
            false,
            b"a writer took this name after the check".to_vec(),
            1
        ),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            first.exists(),
            fs::read(&second).expect("the other writer's file"),
            fs::read_dir(root.path().join("Album"))
                .expect("list")
                .count(),
        ),
        "the first name is taken back, no staged copy is left, the newcomer stays",
    );
}

#[tokio::test]
async fn a_discarded_replacement_leaves_the_replaced_file_alone() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Copy/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"better copy");
    write(&to, b"replaced copy");
    let replaced = identity(&to)
        .await
        .expect("stat")
        .expect("the replaced file");
    let pending = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
    )
    .await
    .expect("the replacement stages");

    discard_replacements(pending)
        .await
        .expect("the replacement is discarded");

    assert_eq!(
        (b"replaced copy".to_vec(), 1, true),
        (
            fs::read(&to).expect("the replaced file"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
            from.exists(),
        ),
        "the staged copy is gone and the replaced file keeps its name",
    );
}

fn album_of(path: &Path) -> Option<String> {
    lofty::read_from_path(path)
        .expect("tags")
        .primary_tag()
        .and_then(|tag| tag.album().map(Cow::into_owned))
}

fn title_tags(album: &str) -> TitleTags {
    TitleTags {
        album: album.to_owned(),
        album_artist: "Blu Mar Ten".to_owned(),
        year: Some(2003),
        song: Some(SongTags {
            title: None,
            disc: 1,
            disc_total: 1,
            track: 2,
            track_total: 12,
            recording: None,
        }),
        release_group: None,
        release: None,
        album_artist_id: None,
        source_release: SourceRelease::Kept,
    }
}
