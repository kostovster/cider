use std::fs;

use tempfile::TempDir;

use crate::fs::test::{roots, write};

use super::{EmptiedFolder, prune_emptied_folders, remove_left_folder};

#[tokio::test]
async fn a_left_folder_goes_with_its_system_files_and_empty_folders() {
    let root = TempDir::new().expect("root");
    let left = root.path().join("Artist/Album");
    for below in [".DS_Store", "CD1/thumbs.DB", "Scans/Desktop.ini"] {
        write(&left.join(below), b"system");
    }
    fs::create_dir_all(left.join("CD2/Bonus")).expect("an empty folder");

    let gone = remove_left_folder(roots(&[&root]), left.clone())
        .await
        .expect("the folder is judged");
    let again = remove_left_folder(roots(&[&root]), left.clone())
        .await
        .expect("a folder that is gone is no error");

    assert_eq!(
        (true, true, false, true),
        (
            gone,
            again,
            left.exists(),
            root.path().join("Artist").exists()
        ),
    );
}

#[tokio::test]
async fn a_folder_holding_anything_else_or_a_library_folder_stays_untouched() {
    let root = TempDir::new().expect("root");
    let nested = root.path().join("Label/Library");
    fs::create_dir_all(&nested).expect("a library folder below another");
    write(&root.path().join("Label/.DS_Store"), b"system");
    let with_file = root.path().join("Artist/Album");
    write(&with_file.join(".DS_Store"), b"system");
    write(&with_file.join("Scans/back.jpg"), b"art");
    let with_link = root.path().join("Artist/Linked");
    fs::create_dir_all(&with_link).expect("mkdir");
    std::os::unix::fs::symlink(&nested, with_link.join("away")).expect("symlink");
    let link = root.path().join("Artist/Away");
    std::os::unix::fs::symlink(&nested, &link).expect("symlink");
    let library = vec![root.path().to_path_buf(), nested.clone()];

    let mut gone = Vec::new();
    for folder in [
        root.path().join("Label"),
        nested.clone(),
        with_file.clone(),
        with_link.clone(),
        link.clone(),
        root.path().to_path_buf(),
    ] {
        gone.push(
            remove_left_folder(library.clone(), folder)
                .await
                .expect("the folder is judged"),
        );
    }

    assert_eq!(vec![false; 6], gone);
    assert!(
        root.path().join("Label/.DS_Store").exists()
            && with_file.join(".DS_Store").exists()
            && with_link.join("away").exists()
            && link.exists(),
        "a folder that stays keeps its system files too",
    );
}

#[tokio::test]
async fn a_folder_left_with_art_and_a_cue_is_removed() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album (2003)");
    let emptied = root.path().join("Artist/Album (2003) [copy]");
    write(&home.join("01 - Song.flac"), b"audio");
    write(&home.join("cover.jpg"), b"art");
    write(&emptied.join("cover.jpg"), b"art");
    write(&emptied.join("album.cue"), b"cue sheet");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (false, b"cue sheet".to_vec(), b"art".to_vec()),
        (
            emptied.exists(),
            fs::read(home.join("album.cue")).expect("the cue moved home"),
            fs::read(home.join("cover.jpg")).expect("home keeps its art"),
        ),
        "the copy of the art is deleted, the cue moves home, the folder goes",
    );
}

#[tokio::test]
async fn a_subtitle_cider_made_goes_with_its_emptied_folder_and_stays_beside_a_video() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Heat (1995)");
    let emptied = root.path().join("Heat.1995");
    let kept = root.path().join("Heat.1995.Extended");
    write(&home.join("Heat (1995).mkv"), b"video");
    write(
        &emptied.join("Heat (1995).cider.bg.srt"),
        b"of a video gone",
    );
    write(&emptied.join("Heat (1995).de.srt"), b"somebody's");
    write(&kept.join("Heat.mkv"), b"another video");
    write(&kept.join("Heat.cider.bg.srt"), b"of that video");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        [&emptied, &kept]
            .map(|folder| EmptiedFolder::new(folder.clone(), folder.clone()))
            .into(),
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (false, false, true, true),
        (
            emptied.exists(),
            home.join("Heat (1995).cider.bg.srt").exists(),
            home.join("Heat (1995).de.srt").exists(),
            kept.join("Heat.cider.bg.srt").exists(),
        ),
        "(the folder, cider's own beside the film, somebody's beside it, that of a standing video)",
    );
}

#[tokio::test]
async fn a_folder_holding_an_ape_file_is_kept() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album");
    let emptied = root.path().join("Artist/Album [APE]");
    fs::create_dir_all(&home).expect("home");
    write(&emptied.join("01 - Song.ape"), b"monkey's audio");
    write(&emptied.join("notes.txt"), b"notes");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (true, true, false),
        (
            emptied.join("01 - Song.ape").exists(),
            emptied.join("notes.txt").exists(),
            home.join("notes.txt").exists(),
        ),
        "media cider does not import keeps its folder, and nothing in it moves",
    );
}

#[tokio::test]
async fn a_leftover_whose_name_home_holds_with_other_bytes_keeps_the_folder() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album");
    let emptied = root.path().join("Artist/Album [Deluxe]");
    write(&home.join("cover.jpg"), b"standard art");
    write(&emptied.join("cover.jpg"), b"deluxe art");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (b"deluxe art".to_vec(), b"standard art".to_vec()),
        (
            fs::read(emptied.join("cover.jpg")).expect("kept"),
            fs::read(home.join("cover.jpg")).expect("home's own"),
        ),
        "a different file under a taken name is never deleted or moved",
    );
}

#[tokio::test]
async fn a_plexmatch_keeps_its_folder() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Show");
    let emptied = root.path().join("Show (copy)");
    fs::create_dir_all(&home).expect("home");
    write(&emptied.join(".plexmatch"), b"tvdbid: 1");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (true, false),
        (
            emptied.join(".plexmatch").exists(),
            home.join(".plexmatch").exists()
        ),
        "Plex's match hint stays where it was",
    );
}

#[tokio::test]
async fn pruning_walks_up_to_the_title_folder_and_no_further() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album");
    let title = root.path().join("Artist/Album [2CD]");
    let disc = title.join("CD1");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&disc).expect("disc folder");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(disc.clone(), title.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (false, false, true),
        (
            disc.exists(),
            title.exists(),
            root.path().join("Artist").exists()
        ),
        "the disc folder and its title folder go, the artist folder stays",
    );
}

#[tokio::test]
async fn pruning_stops_below_the_root() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Movie (2001)");
    fs::create_dir_all(&home).expect("home");
    let top = root.path().to_path_buf();

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(top.clone(), top.clone())],
    )
    .await
    .expect("the prune runs");

    assert!(top.exists(), "a root folder is never removed, empty or not");
}

#[tokio::test]
async fn pruning_never_follows_a_symlinked_folder() {
    let root = TempDir::new().expect("root");
    let elsewhere = TempDir::new().expect("elsewhere");
    let home = root.path().join("Artist/Album");
    let linked = root.path().join("Artist/Linked");
    fs::create_dir_all(&home).expect("home");
    write(&elsewhere.path().join("notes.txt"), b"not the library's");
    std::os::unix::fs::symlink(elsewhere.path(), &linked).expect("symlink");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(linked.clone(), linked.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (true, false),
        (
            elsewhere.path().join("notes.txt").exists(),
            home.join("notes.txt").exists()
        ),
        "a folder that resolves outside the roots is left alone",
    );
}
