use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::{Album, MediaType, ReleaseType};
use cider_storage::test_util::{self, at};
use cider_test_support::media_files::{self, AudioTags};
use tempfile::TempDir;

use crate::fs::cut;

use super::super::planning::{Plan, Planned};
use super::super::{
    LibraryFolders, Names, StayReason, Staying, StayingAlbum, Tidied, TidiedAlbum,
    album as tidy_album, carry_out, preview,
};
use super::shelf::{IN_PLACE, Shelf, moved, named};

const OLD: &str = "Caribou/Swim";

async fn swim(shelf: &Shelf) -> Album {
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    for (number, title) in [(1, "Odessa"), (2, "Sun")] {
        shelf
            .song(
                &album,
                number,
                title,
                &format!("{OLD}/0{number} {title}.flac"),
            )
            .await;
    }
    album
}

// Tidies the album, checks that it stays for `reason` about its old folder, as
// the preview said, and that nothing of it, on disk or on record, changed.
async fn assert_stays(shelf: &Shelf, album: &Album, reason: StayReason) {
    let before = (
        shelf.files(),
        shelf.subfolders(),
        shelf.recorded(album).await,
    );
    let expected = shelf.stays(OLD, reason);
    let foreseen: Vec<Tidied> = preview(&shelf.storage, &shelf.folders().await)
        .await
        .expect("the preview")
        .stays
        .into_iter()
        .filter(|staying| staying.album_id == album.id)
        .map(|staying| Tidied::Stays(staying.staying))
        .collect();

    assert_eq!(vec![expected.outcome.clone()], foreseen);
    assert_eq!(expected, shelf.tidy(album).await);

    let after = (
        shelf.files(),
        shelf.subfolders(),
        shelf.recorded(album).await,
    );
    assert_eq!(before, after, "an album that stays is untouched");
    assert!(
        shelf.left_names(album).await.is_empty(),
        "nothing is on record"
    );
}

fn one(name: &str) -> Names {
    Names {
        first: name.to_owned(),
        more: 0,
    }
}

#[tokio::test]
async fn an_album_leaves_no_song_behind_that_cider_does_not_know() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim/CD2/01 Live.APE", b"unknown");
    shelf.file("Caribou/Swim/03 Kaili.mp3", b"unknown");
    shelf.file("Caribou/Swim/clip.mkv", b"unknown");
    shelf.file("Caribou/Swim/cover.jpg", b"art");

    let reason = StayReason::UnknownSongs(Names {
        first: "03 Kaili.mp3".to_owned(),
        more: 2,
    });

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn an_unknown_song_holds_an_album_in_a_folder_it_shares() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let other = shelf.album(album.artist_id, "Andorra", 2007).await;
    shelf
        .song(&other, 1, "Melody Day", "Caribou/Swim/11 Melody Day.flac")
        .await;
    shelf.file("Caribou/Swim/12.mp3", b"unknown");

    assert_stays(&shelf, &album, StayReason::UnknownSongs(one("12.mp3"))).await;
}

async fn tagged_song(
    shelf: &Shelf,
    album: &Album,
    number: u16,
    title: &str,
    file: &str,
    tag: &str,
) {
    let below = format!("{OLD}/{file}");
    media_files::write_tagged_flac(
        &shelf.path(&below),
        None,
        &AudioTags {
            title: Some(tag),
            ..AudioTags::default()
        },
    );
    let track = shelf.track(album, 1, number, title).await;
    shelf.record(track, &below).await;
}

#[tokio::test]
async fn a_song_carrying_the_title_of_another_of_its_album_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    tagged_song(&shelf, &album, 3, "Kaili", "03.flac", "Bowls").await;
    tagged_song(&shelf, &album, 4, "Bowls", "04.flac", "Kaili").await;

    let reason = StayReason::OtherTitles(Names {
        first: "03.flac".to_owned(),
        more: 1,
    });

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_title_that_names_its_own_song_or_no_song_of_the_album_stops_nothing() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    for (number, title, file, tag) in [
        // The old file name names its own song, so its tag is never read.
        (3, "Kaili", "03 Kaili.flac", "Bowls"),
        (4, "Bowls", "04.flac", "Bowls (Remastered)"),
        (5, "Leave House", "05.flac", "Something Else"),
        (6, "Hannibal", "06.flac", "Bowls (Live)"),
        (7, "Lalibela", "07.flac", "07. Lalibela"),
        (8, "[untitled]", "08.flac", "[untitled]"),
        (9, "Jamelia", "09.flac", "[untitled]"),
    ] {
        tagged_song(&shelf, &album, number, title, file, tag).await;
    }

    assert_eq!(moved(9, 0), shelf.tidy(&album).await);
}

#[tokio::test]
async fn a_compilation_waits_until_the_artists_of_its_songs_are_known() {
    let shelf = Shelf::new().await;
    let various = shelf.various_artists().await;
    let album = shelf.album(various, "Late Night Tales", 2004).await;
    // The tag names an artist, yet the credit alone decides.
    media_files::write_tagged_flac(
        &shelf.path(&format!("{OLD}/02.flac")),
        None,
        &AudioTags {
            title: Some("Rewind"),
            artist: Some("Burial"),
            ..AudioTags::default()
        },
    );
    let first = shelf
        .song(&album, 1, "Nights Off", &format!("{OLD}/01.flac"))
        .await;
    let second = shelf.track(&album, 1, 2, "Rewind").await;
    shelf.record(second, &format!("{OLD}/02.flac")).await;
    let third = shelf
        .song(&album, 3, "Teardrop", &format!("{OLD}/CD1/03.flac"))
        .await;
    let _holds_no_file = shelf.track(&album, 1, 4, "Paint It Black").await;
    let waits = |first: &str, more| {
        StayReason::UnknownArtists(Names {
            first: first.to_owned(),
            more,
        })
    };

    assert_stays(&shelf, &album, waits("01.flac", 2)).await;
    shelf.credit(&album, first, "Four Tet").await;
    shelf.credit(&album, second, "Burial & Four Tet").await;
    assert_stays(&shelf, &album, waits("CD1/03.flac", 0)).await;
    shelf.credit(&album, third, "José González").await;

    assert_eq!(moved(3, 0), shelf.tidy(&album).await);
    assert_eq!(
        [
            "01 - Four Tet - Nights Off",
            "02 - Burial & Four Tet - Rewind",
            "03 - José González - Teardrop",
        ]
        .map(|name| format!("Compilations/Late Night Tales (2004)/{name}.flac"))
        .to_vec(),
        shelf.recorded(&album).await,
    );
}

#[tokio::test]
async fn two_songs_that_want_one_name_hold_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let tracks = shelf.storage.tracks().by_album(album.id).await;
    shelf.file("Caribou/Swim/01 Odessa (copy).flac", b"a second file");
    shelf
        .record(
            tracks.expect("the tracks")[0].id,
            "Caribou/Swim/01 Odessa (copy).flac",
        )
        .await;

    let reason = StayReason::NameWantedTwice("01 - Odessa.flac".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_new_name_another_file_holds_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim (2010)/02 - Sun.flac", b"another file");

    let reason = StayReason::NameHeld("02 - Sun.flac".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_new_name_another_album_records_holds_the_album_though_its_file_is_gone() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let other = shelf.album(album.artist_id, "Andorra", 2007).await;
    let track = shelf.track(&other, 1, 1, "Melody Day").await;
    shelf
        .record(track, "Caribou/Swim (2010)/02 - Sun.flac")
        .await;

    let reason = StayReason::NameHeld("02 - Sun.flac".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_song_that_is_not_on_the_disk_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    std::fs::remove_file(shelf.path("Caribou/Swim/02 Sun.flac")).expect("the song goes");

    let reason = StayReason::SongMissing("02 Sun.flac".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_symbolic_link_in_the_old_folder_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    std::os::unix::fs::symlink(
        shelf.path("elsewhere.jpg"),
        shelf.path("Caribou/Swim/cover.jpg"),
    )
    .expect("a link");

    let reason = StayReason::NoPlainFile("cover.jpg".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_song_that_is_a_symbolic_link_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let song = shelf.path("Caribou/Swim/02 Sun.flac");
    std::fs::rename(&song, shelf.path("Sun.flac")).expect("the song moves away");
    std::os::unix::fs::symlink(shelf.path("Sun.flac"), &song).expect("a link");

    let reason = StayReason::NoPlainFile("02 Sun.flac".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_folder_reached_through_a_symbolic_link_holds_the_album() {
    for (linked, name) in [("Caribou/Swim (2010)", "Swim (2010)"), (OLD, "Swim")] {
        let shelf = Shelf::new().await;
        let album = swim(&shelf).await;
        let elsewhere = shelf.path("elsewhere");
        if linked == OLD {
            std::fs::rename(shelf.path(OLD), &elsewhere).expect("the folder moves away");
        } else {
            std::fs::create_dir(&elsewhere).expect("mkdir");
        }
        std::os::unix::fs::symlink(&elsewhere, shelf.path(linked)).expect("a link");

        assert_stays(&shelf, &album, StayReason::NoPlainFile(name.to_owned())).await;
    }
}

#[tokio::test]
async fn a_file_where_the_album_s_folder_belongs_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim (2010)", b"a file");

    let reason = StayReason::NameHeld("Swim (2010)".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_file_where_a_folder_that_goes_along_belongs_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim/Scans/back.jpg", b"art");
    shelf.file("Caribou/Swim (2010)/Scans", b"a file");

    let reason = StayReason::NameHeld("Scans".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn a_disk_that_refuses_the_link_holds_the_album() {
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let other_disk = TempDir::new_in(shm).expect("a folder on another disk");
    let probe = other_disk.path().join("probe");
    if std::fs::hard_link(shelf.path("Caribou/Swim/02 Sun.flac"), probe).is_ok() {
        return;
    }
    let disk = other_disk.path().display().to_string();
    test_util::seed_root_folder(&shelf.storage, &disk, MediaType::Music).await;
    let usable = [shelf.root.clone(), other_disk.path().to_path_buf()];
    let folders = LibraryFolders::judge(&shelf.storage, &usable)
        .await
        .expect("the folders");
    let Plan::Moves(moves) = Planned::read(&shelf.storage, &folders, &album)
        .await
        .expect("the plan")
        .plan
    else {
        panic!("the album has moves");
    };
    // A plan sees no such folder; a pooled disk refuses a link just the same.
    std::os::unix::fs::symlink(other_disk.path(), shelf.path("Caribou/Swim (2010)"))
        .expect("a link");
    let before = shelf.state().await;

    let refused = carry_out(&shelf.storage, &folders, &moves, at(9_000))
        .await
        .expect("no write fails");

    assert_eq!(
        Tidied::Stays(Staying {
            folder: shelf.path(OLD),
            reason: StayReason::LinkRefused("01 - Odessa.flac".to_owned()),
        }),
        refused,
    );
    assert_eq!(before, shelf.state().await);
    let copied = std::fs::read_dir(other_disk.path()).expect("the disk reads");
    assert_eq!(0, copied.count(), "nothing is copied there");
}

#[tokio::test]
async fn a_song_outside_every_library_folder_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let outside = TempDir::new().expect("a folder outside");
    let song = outside.path().join("03 Kaili.flac");
    std::fs::write(&song, b"song").expect("a song");
    let track = shelf.track(&album, 1, 3, "Kaili").await;
    shelf
        .storage
        .track_files()
        .insert(&test_util::track_file(
            track,
            song.display().to_string(),
            4,
            None,
            None,
            at(2),
        ))
        .await
        .expect("a recorded file");

    let reason = StayReason::OutsideLibrary(song.display().to_string());

    assert_eq!(shelf.stays(OLD, reason), shelf.tidy(&album).await);
    assert!(shelf.path("Caribou/Swim/01 Odessa.flac").exists());
}

// A second library folder, on its own disk path, and both as the caller hands
// them over.
async fn second_folder(shelf: &Shelf) -> (TempDir, Vec<PathBuf>) {
    let second = TempDir::new().expect("a second folder");
    let path = second.path().to_path_buf();
    test_util::seed_root_folder(
        &shelf.storage,
        &path.display().to_string(),
        MediaType::Music,
    )
    .await;
    (second, vec![shelf.root.clone(), path])
}

#[tokio::test]
async fn an_album_with_a_song_in_a_library_folder_that_is_shut_is_left_out() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let (second, both) = second_folder(&shelf).await;
    let song = second.path().join("Caribou/Swim/03 Kaili.flac");
    std::fs::create_dir_all(song.parent().expect("a folder")).expect("mkdir");
    std::fs::write(&song, b"song").expect("a song");
    let track = shelf.track(&album, 1, 3, "Kaili").await;
    let row = test_util::track_file(track, song.display().to_string(), 4, None, None, at(2));
    let files = shelf.storage.track_files();
    files.insert(&row).await.expect("a recorded file");
    let before = shelf.files();
    let tidied = async |usable: &[PathBuf]| {
        let folders = LibraryFolders::judge(&shelf.storage, usable)
            .await
            .expect("the folders");
        tidy_album(&shelf.storage, &folders, &album, at(9_000))
            .await
            .expect("the album is judged")
    };

    let shut = tidied(&both[..1]).await;
    let open = tidied(&both).await;

    assert_eq!(
        TidiedAlbum {
            leftovers: 0,
            outcome: Tidied::LeftOut,
        },
        shut,
        "a folder that is shut is no reason for anything",
    );
    let Tidied::Stays(staying) = open.outcome else {
        panic!("{open:?}");
    };
    assert_eq!(
        StayReason::OtherLibraryFolder(song.display().to_string()),
        staying.reason,
    );
    assert_eq!((before, true), (shelf.files(), song.exists()));
}

#[tokio::test]
async fn a_new_folder_inside_another_library_folder_holds_the_album_or_leaves_it_out() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    shelf.song(&album, 1, "Odessa", "dan/Swim/01.flac").await;
    let nested = shelf.path("Caribou");
    std::fs::create_dir(&nested).expect("mkdir");
    test_util::seed_root_folder(
        &shelf.storage,
        &nested.display().to_string(),
        MediaType::Music,
    )
    .await;
    let mut ended = Vec::new();
    for usable in [vec![shelf.root.clone()], vec![shelf.root.clone(), nested]] {
        let folders = LibraryFolders::judge(&shelf.storage, &usable)
            .await
            .expect("the folders");
        ended.push(
            tidy_album(&shelf.storage, &folders, &album, at(9_000))
                .await
                .expect("the album is judged")
                .outcome,
        );
    }

    let song = shelf.path("dan/Swim/01.flac");
    assert_eq!(
        vec![
            Tidied::LeftOut,
            Tidied::Stays(Staying {
                folder: shelf.path("dan/Swim"),
                reason: StayReason::OtherLibraryFolder(song.display().to_string()),
            }),
        ],
        ended,
    );
    assert!(song.exists());
}

#[tokio::test]
async fn a_file_whose_new_place_lies_in_another_library_folder_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim/Scans/back.jpg", b"art");
    shelf.library_folder("Caribou/Swim (2010)/Scans").await;

    let reason = StayReason::NameHeld("Scans/back.jpg".to_owned());

    assert_stays(&shelf, &album, reason).await;
}

#[tokio::test]
async fn an_album_whose_files_the_disk_does_not_let_cider_read_stays() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    for folder in [OLD, "Caribou/Swim (2010)"] {
        shelf.file(&format!("{folder}/Scans/back.jpg"), b"art");
    }
    let (before, folders) = (shelf.state().await, shelf.folders().await);
    let steps = cut::trace_of(preview(&shelf.storage, &folders)).await;
    let unreadable = vec![StayingAlbum {
        album_id: album.id,
        staying: Staying {
            folder: shelf.path(OLD),
            reason: StayReason::Unreadable,
        },
    }];

    for (step, path) in steps.iter().enumerate() {
        let layout = cut::failing(step, preview(&shelf.storage, &folders))
            .await
            .expect("a disk that fails is no error of the plan");

        assert_eq!(unreadable, layout.stays, "{} does not read", path.display());
    }

    let looked_at: BTreeSet<String> = steps.iter().map(|path| shelf.below(path)).collect();
    assert_eq!(
        named(&[
            "Caribou",
            "Caribou/Swim",
            "Caribou/Swim (2010)",
            "Caribou/Swim (2010)/01 - Odessa.flac",
            "Caribou/Swim (2010)/02 - Sun.flac",
            "Caribou/Swim (2010)/Scans",
            "Caribou/Swim (2010)/Scans/back.jpg",
            "Caribou/Swim/01 Odessa.flac",
            "Caribou/Swim/02 Sun.flac",
            "Caribou/Swim/Scans/back.jpg",
        ]),
        looked_at,
        "the songs, the way to their new names, both folders and the equal picture",
    );
    assert_eq!(before, shelf.state().await);
}

#[tokio::test]
async fn a_folder_on_a_disk_blind_to_case_is_left_out_and_named() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    // No disk of a test machine is one, so the judgement itself is made up.
    let folders = LibraryFolders {
        all: vec![shelf.root.clone()],
        open: Vec::new(),
        case_blind: vec![shelf.root.clone()],
    };

    let tidied = tidy_album(&shelf.storage, &folders, &album, at(9_000))
        .await
        .expect("the album is judged");

    assert_eq!(
        (Tidied::LeftOut, [shelf.root.clone()].as_slice()),
        (tidied.outcome, folders.case_blind()),
    );
    assert!(shelf.path("Caribou/Swim/01 Odessa.flac").exists());
}

#[tokio::test]
async fn a_new_name_over_the_length_limit_holds_the_album() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    // A cover whose counted name, beside the one the new folder holds, is
    // longer than a disk takes.
    let cover = format!("{}.jpg", "c".repeat(251));
    shelf.file(&format!("{OLD}/{cover}"), b"art");
    shelf.file(&format!("Caribou/Swim (2010)/{cover}"), b"other art");

    assert_stays(&shelf, &album, StayReason::NameTooLong(cover)).await;
}

#[tokio::test]
async fn an_album_whose_record_fails_is_as_it_was() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim/cover.jpg", b"art");
    sqlx::query(
        "CREATE TRIGGER refuse_move BEFORE UPDATE ON track_files \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(shelf.storage.pool().write())
    .await
    .expect("trigger");
    let before = (
        shelf.files(),
        shelf.subfolders(),
        shelf.recorded(&album).await,
    );

    let failed = tidy_album(&shelf.storage, &shelf.folders().await, &album, at(9_000)).await;

    assert!(failed.is_err(), "{failed:?}: a failed write is no reason");
    assert_eq!(
        before,
        (
            shelf.files(),
            shelf.subfolders(),
            shelf.recorded(&album).await
        ),
        "every new name and the folder made for them go again",
    );
}

#[tokio::test]
async fn an_album_holding_no_file_is_in_place() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf
        .release(artist, "Swim", 2010, ReleaseType::Album, None)
        .await;

    assert_eq!(IN_PLACE, shelf.tidy(&album).await);
}
