use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cider_core::{Album, ReleaseType};
use cider_storage::LeftBy;
use cider_storage::test_util::at;
use cider_test_support::media_files::{self, AudioTags};

use crate::fs::cut;

use super::super::{LibraryFolders, album as tidy_album, preview};
use super::shelf::{IN_PLACE, Shelf, moved, named};

const FIRST_RELEASE: &str = "eab4437c-b427-35ed-8cc6-60d364038b2f";
const SECOND_RELEASE: &str = "7a44cb00-8637-3545-ac71-627055754c71";

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

async fn swim(shelf: &Shelf, folder: &str) -> Album {
    let caribou = shelf.artist("Caribou").await;
    let album = shelf.album(caribou, "Swim", 2010).await;
    shelf
        .song(&album, 1, "Odessa", &format!("{folder}/01 Odessa.flac"))
        .await;
    shelf
        .song(&album, 2, "Sun", &format!("{folder}/02 - Sun.flac"))
        .await;
    album
}

#[tokio::test]
async fn an_album_takes_the_folder_and_names_of_a_new_download_and_leaves_nothing_behind() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "caribou/Caribou - Swim [FLAC]").await;
    shelf.file("caribou/.DS_Store", b"system");
    shelf.file("caribou/Caribou - Swim [FLAC]/Thumbs.DB", b"system");
    let rows = shelf.storage.track_files().by_album(album.id).await;
    let before = rows.expect("the files");

    assert_eq!(moved(2, 0), shelf.tidy(&album).await);

    assert_eq!(
        BTreeMap::from([
            (
                "Caribou/Swim (2010)/01 - Odessa.flac".to_owned(),
                b"song caribou/Caribou - Swim [FLAC]/01 Odessa.flac".to_vec(),
            ),
            (
                "Caribou/Swim (2010)/02 - Sun.flac".to_owned(),
                b"song caribou/Caribou - Swim [FLAC]/02 - Sun.flac".to_vec(),
            ),
        ]),
        shelf.files(),
    );
    assert_eq!(
        named(&["Caribou", "Caribou/Swim (2010)"]),
        shelf.subfolders(),
        "the old album folder and its artist's go, with their system files",
    );
    let mut expected = before;
    for (file, name) in expected.iter_mut().zip(["01 - Odessa", "02 - Sun"]) {
        let path = shelf.path(&format!("Caribou/Swim (2010)/{name}.flac"));
        file.path = path.display().to_string();
    }
    let rows = shelf.storage.track_files().by_album(album.id).await;
    assert_eq!(
        expected,
        rows.expect("the files"),
        "each song keeps its row, its dates, its size and its grab",
    );
    assert_eq!(
        vec![
            (
                LeftBy::Move,
                "caribou/Caribou - Swim [FLAC]/01 Odessa.flac".to_owned(),
                "Caribou/Swim (2010)/01 - Odessa.flac".to_owned(),
            ),
            (
                LeftBy::Move,
                "caribou/Caribou - Swim [FLAC]/02 - Sun.flac".to_owned(),
                "Caribou/Swim (2010)/02 - Sun.flac".to_owned(),
            ),
        ],
        shelf.left_names(&album).await,
        "one event a song",
    );
    let history = shelf.storage.track_history();
    for file in &expected {
        let rows = history.by_track(file.track_id).await.expect("history");
        assert_eq!(0, rows.len(), "a move reads as no import");
    }
}

#[tokio::test]
async fn a_second_run_moves_nothing_and_writes_nothing() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim").await;
    shelf.tidy(&album).await;
    let (files, events) = (shelf.files(), shelf.left_names(&album).await);

    assert_eq!(IN_PLACE, shelf.tidy(&album).await);

    assert_eq!(
        (files, events),
        (shelf.files(), shelf.left_names(&album).await)
    );
}

#[tokio::test]
async fn songs_of_several_discs_leave_their_disc_folders_and_other_files_keep_theirs() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Goldie").await;
    let album = shelf.album(artist, "Timeless", 1995).await;
    for (disc, title) in [(1, "Timeless"), (2, "Saint Angel")] {
        let below = format!("Goldie/Timeless/CD{disc}/01 {title}.flac");
        shelf.file(&below, title.as_bytes());
        let track = shelf.track(&album, disc, 1, title).await;
        shelf.record(track, &below).await;
    }
    shelf.file("Goldie/Timeless/CD2/back.jpg", b"art");

    assert_eq!(moved(2, 1), shelf.tidy(&album).await);

    assert_eq!(
        named(&[
            "Goldie/Timeless (1995)/01-01 - Timeless.flac",
            "Goldie/Timeless (1995)/02-01 - Saint Angel.flac",
            "Goldie/Timeless (1995)/CD2/back.jpg",
        ]),
        shelf.names(),
    );
    assert_eq!(
        named(&[
            "Goldie",
            "Goldie/Timeless (1995)",
            "Goldie/Timeless (1995)/CD2"
        ]),
        shelf.subfolders(),
    );
}

#[tokio::test]
async fn an_album_over_several_folders_is_gathered_in_one() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim").await;
    shelf
        .song(&album, 3, "Kaili", "Caribou/Swim (2010)/03 - Kaili.flac")
        .await;
    shelf
        .song(&album, 4, "Found Out", "Dan Snaith/Swim LP/04.flac")
        .await;

    assert_eq!(moved(3, 0), shelf.tidy(&album).await);

    assert_eq!(
        named(&[
            "Caribou/Swim (2010)/01 - Odessa.flac",
            "Caribou/Swim (2010)/02 - Sun.flac",
            "Caribou/Swim (2010)/03 - Kaili.flac",
            "Caribou/Swim (2010)/04 - Found Out.flac",
        ]),
        shelf.names(),
    );
    assert_eq!(
        named(&["Caribou", "Caribou/Swim (2010)"]),
        shelf.subfolders()
    );
}

#[tokio::test]
async fn whatever_else_lies_in_the_old_folder_goes_along_and_overwrites_nothing() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim").await;
    for (below, bytes) in [
        ("Caribou/Swim/cover.jpg", "new art"),
        ("Caribou/Swim/folder.jpg", "same art"),
        ("Caribou/Swim/empty.nfo", ""),
        ("Caribou/Swim/Scans/Inner/back.jpg", "scan"),
        ("Caribou/Swim/09 - Lost.flac.set-aside", "set aside"),
        ("Caribou/Swim/README", "no extension"),
        ("Caribou/Swim (2010)/cover.jpg", "old art"),
        ("Caribou/Swim (2010)/cover (1).jpg", "older art"),
        ("Caribou/Swim (2010)/folder.jpg", "same art"),
        ("Caribou/Swim (2010)/README/notes", "a folder of that name"),
    ] {
        shelf.file(below, bytes.as_bytes());
    }

    assert_eq!(moved(2, 6), shelf.tidy(&album).await);

    let songs = named(&[
        "Caribou/Swim (2010)/01 - Odessa.flac",
        "Caribou/Swim (2010)/02 - Sun.flac",
    ]);
    let others: Vec<(String, String)> = shelf
        .files()
        .into_iter()
        .filter(|(name, _)| !songs.contains(name))
        .map(|(name, bytes)| (name, String::from_utf8(bytes).expect("text")))
        .collect();
    assert_eq!(
        [
            ("Caribou/Swim (2010)/09 - Lost.flac.set-aside", "set aside"),
            ("Caribou/Swim (2010)/README (1)", "no extension"),
            ("Caribou/Swim (2010)/README/notes", "a folder of that name"),
            ("Caribou/Swim (2010)/Scans/Inner/back.jpg", "scan"),
            ("Caribou/Swim (2010)/cover (1).jpg", "older art"),
            ("Caribou/Swim (2010)/cover (2).jpg", "new art"),
            ("Caribou/Swim (2010)/cover.jpg", "old art"),
            ("Caribou/Swim (2010)/empty.nfo", ""),
            ("Caribou/Swim (2010)/folder.jpg", "same art"),
        ]
        .map(|(name, bytes)| (name.to_owned(), bytes.to_owned()))
        .to_vec(),
        others,
    );
    assert!(!shelf.path("Caribou/Swim").exists(), "the old folder goes");
    assert!(
        shelf.left_names(&album).await.contains(&(
            LeftBy::Copy,
            "Caribou/Swim/folder.jpg".to_owned(),
            "Caribou/Swim (2010)/folder.jpg".to_owned(),
        )),
        "the one the new folder held already is on record as a deleted copy",
    );
}

#[tokio::test]
async fn a_file_whose_name_is_no_text_goes_along_under_it() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim").await;
    let name = OsStr::from_bytes(b"pochette \xe9t\xe9.jpg");
    std::fs::write(shelf.path("Caribou/Swim").join(name), b"art").expect("a file");

    assert_eq!(moved(2, 1), shelf.tidy(&album).await);

    let kept = shelf.path("Caribou/Swim (2010)").join(name);
    assert_eq!(b"art".to_vec(), std::fs::read(kept).expect("the file"));
    assert!(!shelf.path("Caribou/Swim").exists());
}

#[tokio::test]
async fn files_of_one_name_from_two_old_folders_both_find_a_place() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim A").await;
    shelf
        .song(&album, 3, "Kaili", "Caribou/Swim B/03 Kaili.flac")
        .await;
    shelf
        .song(&album, 4, "Bowls", "Caribou/Swim C/04 Bowls.flac")
        .await;
    for (folder, art) in [("A", "front"), ("B", "back"), ("C", "front")] {
        shelf.file(&format!("Caribou/Swim {folder}/cover.jpg"), art.as_bytes());
    }

    assert_eq!(moved(4, 3), shelf.tidy(&album).await);

    let files = shelf.files();
    let art = |name: &str| files.get(&format!("Caribou/Swim (2010)/{name}")).cloned();
    assert_eq!(
        (Some(b"front".to_vec()), Some(b"back".to_vec()), None, 6),
        (
            art("cover.jpg"),
            art("cover (1).jpg"),
            art("cover (2).jpg"),
            files.len()
        ),
        "two that differ stand side by side, a third of equal bytes needs no place",
    );
}

#[tokio::test]
async fn a_file_named_as_a_folder_that_goes_along_too_stands_beside_it() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim A").await;
    shelf
        .song(&album, 3, "Kaili", "Caribou/Swim B/03 Kaili.flac")
        .await;
    shelf.file("Caribou/Swim A/README/notes", b"notes");
    shelf.file("Caribou/Swim B/README", b"read me");

    assert_eq!(moved(3, 2), shelf.tidy(&album).await);

    let names = shelf.names();
    assert!(
        names.contains("Caribou/Swim (2010)/README/notes")
            && names.contains("Caribou/Swim (2010)/README (1)"),
        "{names:?}",
    );
}

#[tokio::test]
async fn files_in_a_folder_two_albums_share_wait_for_the_last_to_leave() {
    let shelf = Shelf::new().await;
    let first = swim(&shelf, "Caribou/Mixed").await;
    let second = shelf.album(first.artist_id, "Andorra", 2007).await;
    shelf
        .song(&second, 1, "Melody Day", "Caribou/Mixed/11 Melody Day.flac")
        .await;
    shelf.file("Caribou/Mixed/cover.jpg", b"art");

    assert_eq!(moved(2, 0), shelf.tidy(&first).await);
    assert!(shelf.path("Caribou/Mixed/cover.jpg").exists());
    assert_eq!(moved(1, 1), shelf.tidy(&second).await);

    assert_eq!(
        named(&[
            "Caribou/Andorra (2007)/01 - Melody Day.flac",
            "Caribou/Andorra (2007)/cover.jpg",
            "Caribou/Swim (2010)/01 - Odessa.flac",
            "Caribou/Swim (2010)/02 - Sun.flac",
        ]),
        shelf.names(),
    );
    assert!(!shelf.path("Caribou/Mixed").exists());
}

#[tokio::test]
async fn a_library_folder_inside_the_folder_an_album_leaves_is_no_part_of_it() {
    for usable in [false, true] {
        let shelf = Shelf::new().await;
        let album = swim(&shelf, "Caribou/Swim").await;
        shelf.file("Caribou/Swim/cover.jpg", b"art");
        let air = shelf.artist("Air").await;
        let moon = shelf.album(air, "Moon Safari", 1998).await;
        let recorded = "Caribou/Swim/Archive/Air/Moon Safari (1998)/01 - La Femme.flac";
        shelf.song(&moon, 1, "La Femme", recorded).await;
        for other in ["scan.jpg", "Air/Moon Safari (1998)/02 Unknown.flac"] {
            shelf.file(
                &format!("Caribou/Swim/Archive/{other}"),
                b"another folder's",
            );
        }
        let archive = shelf.library_folder("Caribou/Swim/Archive").await;
        let mut open = vec![shelf.root.clone()];
        open.extend(usable.then_some(archive));
        let folders = LibraryFolders::judge(&shelf.storage, &open)
            .await
            .expect("the folders");

        let tidied = tidy_album(&shelf.storage, &folders, &album, at(9_000))
            .await
            .expect("the album is tidied");

        assert_eq!(
            (
                moved(2, 1),
                named(&[
                    "Caribou/Swim (2010)/01 - Odessa.flac",
                    "Caribou/Swim (2010)/02 - Sun.flac",
                    "Caribou/Swim (2010)/cover.jpg",
                    "Caribou/Swim/Archive/Air/Moon Safari (1998)/01 - La Femme.flac",
                    "Caribou/Swim/Archive/Air/Moon Safari (1998)/02 Unknown.flac",
                    "Caribou/Swim/Archive/scan.jpg",
                ]),
            ),
            (tidied, shelf.names()),
            "the inner folder is usable: {usable}",
        );
    }
}

#[tokio::test]
async fn new_names_in_the_right_folder_move_nothing_else_and_mind_no_unknown_song() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim (2010)").await;
    shelf
        .song(
            &album,
            3,
            "Kaili",
            "Caribou/Swim (2010)/Disc 1/03 - Kaili.flac",
        )
        .await;
    shelf.file("Caribou/Swim (2010)/Disc 1/.DS_Store", b"system");
    shelf.file("Caribou/Swim (2010)/Scans/cover.jpg", b"art");
    shelf.file("Caribou/Swim (2010)/99 Unknown.mp3", b"unknown");

    assert_eq!(moved(2, 0), shelf.tidy(&album).await);

    assert_eq!(
        named(&[
            "Caribou/Swim (2010)/01 - Odessa.flac",
            "Caribou/Swim (2010)/02 - Sun.flac",
            "Caribou/Swim (2010)/03 - Kaili.flac",
            "Caribou/Swim (2010)/99 Unknown.mp3",
            "Caribou/Swim (2010)/Scans/cover.jpg",
        ]),
        shelf.names(),
    );
    assert!(!shelf.path("Caribou/Swim (2010)/Disc 1").exists());
}

#[tokio::test]
async fn an_unknown_song_in_the_folder_an_album_moves_into_stops_nothing() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim").await;
    shelf.file("Caribou/Swim (2010)/99 Unknown.mp3", b"unknown");

    assert_eq!(moved(2, 0), shelf.tidy(&album).await);
}

#[tokio::test]
async fn songs_that_trade_names_keep_their_own_audio() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Scuba").await;
    let album = shelf.album(artist, "Triangulation", 2010).await;
    let folder = "Scuba/Triangulation (2010)";
    for (number, title, held) in [
        (1, "One", "02 - Two"),
        (2, "Two", "03 - Three"),
        (3, "Three", "01 - One"),
        (4, "Four", "05 - Five"),
        (5, "Five", "05"),
    ] {
        shelf
            .song(&album, number, title, &format!("{folder}/{held}.flac"))
            .await;
    }

    // Song 5 leaves the name song 4 leaves for its own, which is free.
    let tidied = shelf.tidy(&album).await;

    assert_eq!(moved(5, 0), tidied);
    let files = shelf.files();
    let songs: Vec<(String, String)> = shelf
        .recorded(&album)
        .await
        .into_iter()
        .map(|name| {
            let bytes = files.get(&name).expect("the song is on disk").clone();
            (name, String::from_utf8(bytes).expect("text"))
        })
        .collect();
    assert_eq!(
        [
            ("01 - One", "02 - Two"),
            ("02 - Two", "03 - Three"),
            ("03 - Three", "01 - One"),
            ("04 - Four", "05 - Five"),
            ("05 - Five", "05"),
        ]
        .map(|(name, first)| {
            (
                format!("{folder}/{name}.flac"),
                format!("song {folder}/{first}.flac"),
            )
        })
        .to_vec(),
        songs,
    );
    assert_eq!(5, files.len(), "no counted name is left");
}

#[tokio::test]
async fn a_second_name_of_a_recorded_song_is_no_unknown_song_and_goes() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim").await;
    std::fs::hard_link(
        shelf.path("Caribou/Swim/01 Odessa.flac"),
        shelf.path("Caribou/Swim/01 - Odessa (1).flac"),
    )
    .expect("a second name");

    assert_eq!(moved(2, 0), shelf.tidy(&album).await);

    assert_eq!(
        named(&[
            "Caribou/Swim (2010)/01 - Odessa.flac",
            "Caribou/Swim (2010)/02 - Sun.flac",
        ]),
        shelf.names(),
    );
    assert!(!shelf.path("Caribou/Swim").exists());
}

// A song and a picture that leave their folder for one holding an equal picture.
async fn swim_in_one_song() -> (Shelf, Album) {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    shelf
        .song(&album, 1, "Odessa", "Caribou/Swim/01.flac")
        .await;
    shelf.file("Caribou/Swim/cover.jpg", b"art");
    shelf.file("Caribou/Swim (2010)/cover.jpg", b"art");
    (shelf, album)
}

#[tokio::test]
async fn a_file_somebody_writes_anew_between_two_steps_is_never_deleted() {
    const ANEW: &[u8] = b"tagged by somebody";
    let (shelf, album) = swim_in_one_song().await;
    let steps = cut::steps_of(shelf.tidy(&album)).await;
    for old in ["Caribou/Swim/01.flac", "Caribou/Swim/cover.jpg"] {
        for step in 0..steps {
            let (shelf, album) = swim_in_one_song().await;
            let written = Arc::new(AtomicBool::new(false));
            // As a tagger writes: whole under another name, then renamed.
            let write_anew = {
                let (fresh, old) = (shelf.path("fresh"), shelf.path(old));
                let written = Arc::clone(&written);
                move || {
                    if old.exists() {
                        std::fs::write(&fresh, ANEW).expect("a file");
                        std::fs::rename(&fresh, &old).expect("the old name is taken over");
                        written.store(true, Ordering::Relaxed);
                    }
                }
            };

            cut::meanwhile(step, write_anew, shelf.tidy(&album)).await;

            assert_eq!(
                written.load(Ordering::Relaxed),
                shelf.files().values().any(|bytes| bytes == ANEW),
                "{old} written before step {step} of {steps}: {:?}",
                shelf.names(),
            );
        }
    }
}

#[tokio::test]
async fn a_song_outside_any_album_folder_moves_alone() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    shelf
        .song(&album, 1, "Odessa", "dan snaith/Odessa.flac")
        .await;
    shelf.song(&album, 2, "Sun", "Sun.flac").await;
    shelf.file("dan snaith/artist.jpg", b"portrait");
    shelf.file("dan snaith/Another.flac", b"unknown");
    shelf.file("Unknown.flac", b"unknown");

    assert_eq!(moved(2, 0), shelf.tidy(&album).await);

    assert_eq!(
        named(&[
            "Caribou/Swim (2010)/01 - Odessa.flac",
            "Caribou/Swim (2010)/02 - Sun.flac",
            "Unknown.flac",
            "dan snaith/Another.flac",
            "dan snaith/artist.jpg",
        ]),
        shelf.names(),
    );
}

#[tokio::test]
async fn an_album_alone_in_a_folder_of_its_own_keeps_it_as_same_named_albums_come_and_go() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Phuturistix").await;
    let plain = shelf
        .release(artist, "Feel It Out", 2003, ReleaseType::Album, None)
        .await;
    shelf
        .song(
            &plain,
            1,
            "Cohiba",
            "Phuturistix/Feel It Out (2003)/01 Cohiba.flac",
        )
        .await;
    let marked = shelf
        .release(
            artist,
            "Feel It Out",
            2003,
            ReleaseType::Single,
            Some(FIRST_RELEASE),
        )
        .await;
    shelf
        .song(
            &marked,
            1,
            "Feel It Out",
            "Phuturistix/Feel It Out (2003) [Single]/01 - Feel It Out.flac",
        )
        .await;

    assert_eq!(moved(1, 0), shelf.tidy(&plain).await);
    assert_eq!(
        owned(&["Phuturistix/Feel It Out (2003)/01 - Cohiba.flac"]),
        shelf.recorded(&plain).await,
        "only its song's name changes, though a new download's folder would be marked",
    );
    assert_eq!(IN_PLACE, shelf.tidy(&marked).await);

    shelf
        .release(
            artist,
            "Feel It Out",
            2003,
            ReleaseType::Single,
            Some(SECOND_RELEASE),
        )
        .await;
    assert_eq!(
        IN_PLACE,
        shelf.tidy(&marked).await,
        "a second single would lengthen a new download's mark",
    );
    let albums = shelf.storage.albums();
    for other in albums.by_artist(artist).await.expect("the albums") {
        if other.id != marked.id {
            let _downloads = albums.delete(other.id).await.expect("the others go");
        }
    }
    assert_eq!(
        IN_PLACE,
        shelf.tidy(&marked).await,
        "alone, a new download's folder would carry no mark",
    );
}

#[tokio::test]
async fn songs_in_a_library_folder_inside_an_album_s_own_folder_do_not_share_it() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Phuturistix").await;
    let own = "Phuturistix/Feel It Out (2003)";
    let release = async |kind| shelf.release(artist, "Feel It Out", 2003, kind, None).await;
    let album = release(ReleaseType::Album).await;
    let _same_named = release(ReleaseType::Single).await;
    shelf
        .song(&album, 1, "Cohiba", &format!("{own}/01 - Cohiba.flac"))
        .await;
    let other = shelf.album(artist, "Breathe Some Light", 2008).await;
    shelf
        .song(&other, 1, "Intro", &format!("{own}/Archive/01.flac"))
        .await;
    shelf.library_folder(&format!("{own}/Archive")).await;

    assert_eq!(IN_PLACE, shelf.tidy(&album).await);
}

#[tokio::test]
async fn an_album_sharing_the_unmarked_folder_moves_to_its_marked_one() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Phuturistix").await;
    let shared = "Phuturistix/Feel It Out (2003)";
    let album = shelf
        .release(artist, "Feel It Out", 2003, ReleaseType::Album, None)
        .await;
    let single = shelf
        .release(artist, "Feel It Out", 2003, ReleaseType::Single, None)
        .await;
    shelf
        .song(&album, 1, "Cohiba", &format!("{shared}/01 - Cohiba.flac"))
        .await;
    shelf
        .song(&single, 2, "Dub", &format!("{shared}/02 - Dub.flac"))
        .await;

    assert_eq!(moved(1, 0), shelf.tidy(&single).await);
    assert_eq!(IN_PLACE, shelf.tidy(&album).await);

    assert_eq!(
        named(&[
            "Phuturistix/Feel It Out (2003) [Single]/02 - Dub.flac",
            "Phuturistix/Feel It Out (2003)/01 - Cohiba.flac",
        ]),
        shelf.names(),
    );
}

#[tokio::test]
async fn the_preview_marks_an_album_s_folder_among_the_albums_of_its_own_artist() {
    let shelf = Shelf::new().await;
    for name in ["Air", "Bonobo", "Caribou"] {
        let artist = shelf.artist(name).await;
        let album = shelf.album(artist, "Live", 2001).await;
        shelf
            .song(&album, 1, "Intro", &format!("{name}/Old/01.flac"))
            .await;
        if name == "Bonobo" {
            shelf
                .release(artist, "Live", 2001, ReleaseType::Single, None)
                .await;
        }
    }

    let layout = preview(&shelf.storage, &shelf.folders().await)
        .await
        .expect("the preview");

    let folders: Vec<String> = layout
        .changes
        .iter()
        .map(|change| shelf.below(&change.folder))
        .collect();
    assert_eq!(
        owned(&[
            "Air/Live (2001)",
            "Bonobo/Live (2001) [Album]",
            "Caribou/Live (2001)",
        ]),
        folders,
    );
}

#[tokio::test]
async fn a_compilation_s_songs_take_the_artists_they_are_credited_to_into_their_names() {
    let shelf = Shelf::new().await;
    let various = shelf.various_artists().await;
    let album = shelf.album(various, "Late Night Tales", 2004).await;
    let folder = "Various Artists/Late Night Tales";
    media_files::write_tagged_flac(
        &shelf.path(&format!("{folder}/01.flac")),
        None,
        &AudioTags {
            title: Some("Nights Off"),
            artist: Some("Various Artists"),
            ..AudioTags::default()
        },
    );
    let tagged = shelf.track(&album, 1, 1, "Nights Off").await;
    shelf.record(tagged, &format!("{folder}/01.flac")).await;
    let untagged = shelf
        .song(&album, 2, "Rewind", &format!("{folder}/02 Rewind.flac"))
        .await;
    shelf.credit(&album, tagged, "Four Tet & Burial").await;
    // The name MusicBrainz itself gives a mix by many.
    shelf.credit(&album, untagged, "Various Artists").await;

    assert_eq!(moved(2, 0), shelf.tidy(&album).await);

    assert_eq!(
        owned(&[
            "Compilations/Late Night Tales (2004)/01 - Four Tet & Burial - Nights Off.flac",
            "Compilations/Late Night Tales (2004)/02 - Various Artists - Rewind.flac",
        ]),
        shelf.recorded(&album).await,
    );
}

#[tokio::test]
async fn a_size_on_record_that_disagrees_with_the_disk_refuses_nothing() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf, "Caribou/Swim").await;
    shelf.file("Caribou/Swim/01 Odessa.flac", b"retagged since");

    assert_eq!(moved(2, 0), shelf.tidy(&album).await);

    let files = shelf.storage.track_files().by_album(album.id).await;
    assert_eq!(14, files.expect("the files")[0].size_bytes);
}
