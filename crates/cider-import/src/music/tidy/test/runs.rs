use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use cider_core::{MediaType, ReleaseType};
use cider_storage::test_util::{self, at};

use crate::AdoptionLock;

use super::super::{
    AlbumChange, Example, Layout, LibraryFolders, Names, Run, StayReason, Staying, StayingAlbum,
    preview,
};
use super::shelf::{IN_PLACE, Shelf, moved, named};

#[tokio::test]
async fn a_run_gives_every_album_holding_files_a_turn_artist_by_artist() {
    let shelf = Shelf::new().await;
    let (first, second) = (shelf.artist("Caribou").await, shelf.artist("Goldie").await);
    let timeless = shelf.album(second, "Timeless", 1995).await;
    shelf
        .song(&timeless, 1, "Timeless", "Goldie/Timeless/01.flac")
        .await;
    shelf.file("Goldie/Timeless/02 Unknown.mp3", b"unknown");
    let swim = shelf.album(first, "Swim", 2010).await;
    shelf.song(&swim, 1, "Odessa", "Caribou/Swim/01.flac").await;
    let andorra = shelf.album(first, "Andorra", 2007).await;
    shelf
        .song(
            &andorra,
            1,
            "Melody Day",
            "Caribou/Andorra (2007)/01 - Melody Day.flac",
        )
        .await;
    shelf.album(first, "Our Love", 2014).await;

    let staying = shelf.stays(
        "Goldie/Timeless",
        StayReason::UnknownSongs(Names {
            first: "02 Unknown.mp3".to_owned(),
            more: 0,
        }),
    );
    assert_eq!(
        vec![
            (swim.id, moved(1, 0)),
            (andorra.id, IN_PLACE),
            (timeless.id, staying.clone()),
        ],
        shelf.run().await,
        "an album with no file has none, and one that stays stops nobody",
    );
    let after = shelf.state().await;

    assert_eq!(
        vec![
            (swim.id, IN_PLACE),
            (andorra.id, IN_PLACE),
            (timeless.id, staying),
        ],
        shelf.run().await,
    );
    assert_eq!(after, shelf.state().await);
}

#[tokio::test]
async fn a_run_that_is_stopping_starts_no_album() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    for (title, year) in [("Swim", 2010), ("Andorra", 2007)] {
        let album = shelf.album(artist, title, year).await;
        shelf
            .song(&album, 1, "One", &format!("Caribou/{title}/01.flac"))
            .await;
    }
    let (folders, adoptions) = (shelf.folders().await, AdoptionLock::default());
    let stopping = AtomicBool::new(false);
    let mut run = Run::open(&shelf.storage, &folders, &adoptions, &stopping)
        .await
        .expect("the run opens");

    let first = run.next_album(at(9_000)).await.expect("the first album");
    stopping.store(true, Ordering::Release);
    let second = run.next_album(at(9_000)).await.expect("no album");

    assert!(first.is_some() && second.is_none(), "{first:?} {second:?}");
    assert_eq!(
        named(&[
            "Caribou/Andorra/01.flac",
            "Caribou/Swim (2010)/01 - One.flac"
        ]),
        shelf.names(),
        "the album at hand is moved whole, the next not at all",
    );
}

#[tokio::test]
async fn a_run_that_is_stopping_answers_no_album_that_waits() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let waits = shelf.album(artist, "Swim", 2010).await;
    shelf.song(&waits, 1, "One", "Caribou/Swim/01.flac").await;
    shelf.file("Caribou/Swim/02 Unknown.flac", b"unknown");
    let moves = shelf.album(artist, "Andorra", 2007).await;
    shelf
        .song(&moves, 1, "One", "Caribou/Andorra/01.flac")
        .await;
    let (folders, adoptions) = (shelf.folders().await, AdoptionLock::default());
    let stopping = AtomicBool::new(false);
    let mut run = Run::open(&shelf.storage, &folders, &adoptions, &stopping)
        .await
        .expect("the run opens");

    let first = run.next_album(at(9_000)).await.expect("the first album");
    stopping.store(true, Ordering::Release);
    let second = run.next_album(at(9_000)).await.expect("no album");

    assert_eq!(Some(moves.id), first.map(|turn| turn.album.id));
    assert!(
        second.is_none(),
        "a stop ends the run at once, not after every album that stays: {second:?}",
    );
}

// Two editions of one release, each folder with the same cover: the one moves
// out of the folder the other moves into.
#[tokio::test]
async fn a_second_run_leaves_the_cover_an_album_brought_where_another_left_its_equal() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let full = shelf
        .release(
            artist,
            "Swim",
            2010,
            ReleaseType::Album,
            Some("7a44cb00-0000-4000-8000-000000000001"),
        )
        .await;
    let single = shelf
        .release(
            artist,
            "Swim",
            2010,
            ReleaseType::Single,
            Some("7b44cb00-0000-4000-8000-000000000001"),
        )
        .await;
    for (album, number, title, below) in [
        (
            &full,
            1,
            "One",
            "Caribou/Swim (2010) [Single]/01 - One.flac",
        ),
        (&full, 2, "Two", "Caribou/Swim/02 - Two.flac"),
        (&single, 1, "One", "Caribou/Swim single/01 - One.flac"),
    ] {
        shelf.song(album, number, title, below).await;
    }
    for folder in ["Swim (2010) [Single]", "Swim", "Swim single"] {
        shelf.file(&format!("Caribou/{folder}/cover.jpg"), b"one art");
    }
    shelf.run().await;
    let end = shelf.state().await;
    assert!(
        end.files
            .contains_key("Caribou/Swim (2010) [Single]/cover.jpg"),
        "the single brought its cover: {end:?}",
    );

    shelf.run().await;

    assert_eq!(end, shelf.state().await);
}

#[tokio::test]
async fn a_second_run_leaves_a_picture_two_folders_link_in_both() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let swim = shelf.album(artist, "Swim", 2010).await;
    shelf
        .song(&swim, 1, "Sun", "Caribou/Andorra (2007)/02 - Sun.flac")
        .await;
    let andorra = shelf.album(artist, "Andorra", 2007).await;
    shelf
        .song(
            &andorra,
            1,
            "Melody Day",
            "Caribou/Andorra/01 - Melody Day.flac",
        )
        .await;
    shelf.file("Caribou/Andorra (2007)/artist.jpg", b"picture");
    std::fs::hard_link(
        shelf.path("Caribou/Andorra (2007)/artist.jpg"),
        shelf.path("Caribou/Andorra/artist.jpg"),
    )
    .expect("a second name");
    shelf.run().await;
    let end = shelf.state().await;
    assert!(
        end.files.contains_key("Caribou/Andorra (2007)/artist.jpg")
            && end.files.contains_key("Caribou/Swim (2010)/artist.jpg"),
        "each album has the picture: {end:?}",
    );

    shelf.run().await;

    assert_eq!(end, shelf.state().await);
}

#[tokio::test]
async fn a_picture_put_back_in_a_folder_two_albums_traded_stays() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let swim = shelf.album(artist, "Swim", 2010).await;
    let andorra = shelf.album(artist, "Andorra", 2007).await;
    shelf
        .song(&swim, 1, "Odessa", "Caribou/Andorra (2007)/s1.flac")
        .await;
    shelf
        .song(&andorra, 1, "Melody", "Caribou/Swim (2010)/a1.flac")
        .await;
    for folder in ["Andorra (2007)", "Swim (2010)"] {
        shelf.file(&format!("Caribou/{folder}/artist.jpg"), b"the artist");
    }
    shelf.run().await;
    for folder in ["Andorra (2007)", "Swim (2010)"] {
        shelf.file(&format!("Caribou/{folder}/artist.jpg"), b"the artist");
    }
    let before = shelf.state().await;

    shelf.run().await;

    assert_eq!(before, shelf.state().await, "each album keeps its picture");
}

#[tokio::test]
async fn a_run_waits_for_its_turn_of_the_lock_and_plans_on_it() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    shelf
        .song(&album, 1, "Odessa", "Caribou/Swim/01.flac")
        .await;
    let (folders, adoptions) = (shelf.folders().await, AdoptionLock::default());
    let stopping = AtomicBool::new(false);
    let mut run = Run::open(&shelf.storage, &folders, &adoptions, &stopping)
        .await
        .expect("the run opens");
    let turn = adoptions.turn().await;

    let (ended, ()) = tokio::join!(run.next_album(at(9_000)), async {
        tokio::task::yield_now().await;
        assert!(
            shelf.path("Caribou/Swim/01.flac").exists(),
            "nothing moves before the run has its turn",
        );
        // A song lands while the run waits.
        shelf.song(&album, 2, "Sun", "Caribou/Swim/02.flac").await;
        drop(turn);
    });

    let ended = ended.expect("the album").expect("its turn");
    assert_eq!(moved(2, 0), ended.result.expect("the album is tidied"));
}

#[tokio::test]
async fn an_album_moves_in_one_run_with_the_album_whose_song_holds_its_name() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let swim = shelf.album(artist, "Swim", 2010).await;
    shelf.song(&swim, 1, "One", "Caribou/Swim/01.flac").await;
    let andorra = shelf.album(artist, "Andorra", 2007).await;
    shelf
        .song(&andorra, 1, "One", "Caribou/Swim (2010)/01 - One.flac")
        .await;

    assert_eq!(
        vec![(andorra.id, moved(1, 0)), (swim.id, moved(1, 0))],
        shelf.run().await,
        "the one that waits has its turn once the name is free, and is told of once",
    );
    assert_eq!(
        named(&[
            "Caribou/Andorra (2007)/01 - One.flac",
            "Caribou/Swim (2010)/01 - One.flac",
        ]),
        shelf.names(),
    );
}

#[tokio::test]
async fn albums_that_hold_each_other_s_names_stay_and_are_each_told_of_once() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let swim = shelf.album(artist, "Swim", 2010).await;
    let andorra = shelf.album(artist, "Andorra", 2007).await;
    let folders = ["Caribou/Swim (2010)", "Caribou/Andorra (2007)"];
    shelf
        .song(&swim, 1, "One", &format!("{}/01 - One.flac", folders[1]))
        .await;
    shelf
        .song(&andorra, 1, "One", &format!("{}/01 - One.flac", folders[0]))
        .await;
    let before = shelf.state().await;

    let mut ended = shelf.run().await;

    ended.sort_by_key(|(album, _)| *album);
    let held = || StayReason::NameHeld("01 - One.flac".to_owned());
    assert_eq!(
        vec![
            (swim.id, shelf.stays(folders[1], held())),
            (andorra.id, shelf.stays(folders[0], held())),
        ],
        ended,
    );
    assert_eq!(before, shelf.state().await);
}

#[tokio::test]
async fn the_preview_names_every_change_and_stay_and_touches_nothing() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let gathered = shelf.album(artist, "Swim", 2010).await;
    shelf
        .song(&gathered, 1, "Odessa", "Caribou/Swim B/01 - Odessa.flac")
        .await;
    shelf
        .song(&gathered, 2, "Sun", "Caribou/Swim A/CD1/sun.flac")
        .await;
    let renamed = shelf.album(artist, "Andorra", 2007).await;
    shelf
        .song(
            &renamed,
            1,
            "Melody Day",
            "Caribou/Andorra (2007)/01 - Melody Day.flac",
        )
        .await;
    shelf
        .song(&renamed, 2, "Sandy", "Caribou/Andorra (2007)/2 sandy.flac")
        .await;
    let staying = shelf.album(artist, "Our Love", 2014).await;
    shelf
        .song(
            &staying,
            1,
            "Can't Do Without You",
            "Caribou/Our Love/01.flac",
        )
        .await;
    shelf.file("Caribou/Our Love/02.flac", b"unknown");
    let in_place = shelf.album(artist, "Suddenly", 2020).await;
    shelf
        .song(
            &in_place,
            1,
            "Sister",
            "Caribou/Suddenly (2020)/01 - Sister.flac",
        )
        .await;
    let shut = shelf.root.join("shut");
    test_util::seed_root_folder(
        &shelf.storage,
        &shut.display().to_string(),
        MediaType::Music,
    )
    .await;
    let left_out = shelf.album(artist, "Up in Flames", 2003).await;
    shelf
        .song(
            &left_out,
            1,
            "I've Lived",
            "shut/Caribou/Up in Flames/01.flac",
        )
        .await;
    let before = shelf.state().await;

    let layout = preview(&shelf.storage, &shelf.folders().await)
        .await
        .expect("the preview");

    assert_eq!(
        Layout {
            changes: vec![
                AlbumChange {
                    album_id: renamed.id,
                    old_folders: Vec::new(),
                    folder: shelf.path("Caribou/Andorra (2007)"),
                    songs: 1,
                    example: Example {
                        old: "2 sandy.flac".to_owned(),
                        new: "02 - Sandy.flac".to_owned(),
                    },
                },
                AlbumChange {
                    album_id: gathered.id,
                    old_folders: vec![shelf.path("Caribou/Swim A"), shelf.path("Caribou/Swim B")],
                    folder: shelf.path("Caribou/Swim (2010)"),
                    songs: 2,
                    example: Example {
                        old: "CD1/sun.flac".to_owned(),
                        new: "02 - Sun.flac".to_owned(),
                    },
                },
            ],
            stays: vec![StayingAlbum {
                album_id: staying.id,
                staying: Staying {
                    folder: shelf.path("Caribou/Our Love"),
                    reason: StayReason::UnknownSongs(Names {
                        first: "02.flac".to_owned(),
                        more: 0,
                    }),
                },
            }],
            in_place: 1,
            left_out: 1,
        },
        layout,
    );
    assert_eq!(before, shelf.state().await);
}

#[tokio::test]
async fn a_library_folder_is_the_tidy_up_s_only_while_the_caller_judged_it_usable() {
    let shelf = Shelf::new().await;
    let other = Path::new("/nowhere/music");
    test_util::seed_root_folder(&shelf.storage, "/nowhere/music", MediaType::Music).await;

    let folders = LibraryFolders::judge(&shelf.storage, &[shelf.root.clone(), "/movies".into()])
        .await
        .expect("a folder nobody judged usable is not read");

    assert_eq!(
        (
            vec![shelf.root.clone(), other.to_path_buf()],
            vec![shelf.root.clone()],
        ),
        (folders.all, folders.open),
        "nor is one on no record ever touched",
    );
}
