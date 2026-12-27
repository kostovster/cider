use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use cider_core::{Album, MediaType};
use cider_storage::AlbumUpdate;
use cider_storage::test_util::{self, at};

use crate::AdoptionLock;
use crate::fs::cut;
use crate::music::folder_split;
use crate::music::relocation::{Refusal, relocate};

use super::super::planning::moves::AlbumMoves;
use super::super::planning::{Plan, Planned};
use super::super::{
    LibraryFolders, Run, StayReason, Staying, Tidied, TidiedAlbum, album as tidy_album, carry_out,
};
use super::shelf::{IN_PLACE, Shelf, moved, named};

async fn moves_of(shelf: &Shelf, folders: &LibraryFolders, album: &Album) -> AlbumMoves {
    match Planned::read(&shelf.storage, folders, album)
        .await
        .expect("the plan")
        .plan
    {
        Plan::Moves(moves) => moves,
        _other => panic!("the album has moves"),
    }
}

async fn swim(shelf: &Shelf) -> Album {
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    shelf
        .song(&album, 1, "Odessa", "Caribou/Swim/01.flac")
        .await;
    shelf.song(&album, 2, "Sun", "Caribou/Swim/02.flac").await;
    album
}

// Everything the mover does in one library: an album gathered from two folders
// whose songs trade names, with covers that go, meet their equal or need a
// counter, a second name of a song, disc and system files; one that shares a
// folder with it; one that stays.
async fn busy_library() -> Shelf {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let swim = shelf.album(artist, "Swim", 2010).await;
    for (number, title, below) in [
        (1, "One", "Caribou/Swim (2010)/02 - Two.flac"),
        (2, "Two", "Caribou/Swim (2010)/01 - One.flac"),
        (3, "Three", "Caribou/Swim/CD1/03 Three.flac"),
        (4, "Four", "Dan Snaith/Mixed/04 Four.flac"),
    ] {
        shelf.song(&swim, number, title, below).await;
    }
    let andorra = shelf.album(artist, "Andorra", 2007).await;
    shelf
        .song(&andorra, 1, "One", "Dan Snaith/Mixed/11 One.flac")
        .await;
    let staying = shelf.album(artist, "Our Love", 2014).await;
    shelf
        .song(&staying, 1, "One", "Caribou/Our Love/01 One.flac")
        .await;
    for (below, bytes) in [
        ("Caribou/Our Love/02 Unknown.flac", "unknown"),
        ("Caribou/Swim (2010)/cover.jpg", "new folder's art"),
        ("Caribou/Swim (2010)/folder.jpg", "same art"),
        ("Caribou/Swim/cover.jpg", "old folder's art"),
        ("Caribou/Swim/folder.jpg", "same art"),
        ("Caribou/Swim/CD1/back.jpg", "back"),
        ("Caribou/Swim/CD1/.DS_Store", "system"),
        ("Dan Snaith/Mixed/notes.txt", "notes"),
        ("Dan Snaith/.DS_Store", "system"),
    ] {
        shelf.file(below, bytes.as_bytes());
    }
    std::fs::hard_link(
        shelf.path("Caribou/Swim/CD1/03 Three.flac"),
        shelf.path("Caribou/Swim/Three.flac"),
    )
    .expect("a second name");
    shelf
}

#[tokio::test]
async fn a_run_cut_off_at_any_step_leaves_every_song_playable_and_the_next_ends_the_same() {
    let whole = busy_library().await;
    let audio = whole.audio().await;
    let bytes: BTreeSet<Vec<u8>> = whole
        .files()
        .into_values()
        .filter(|bytes| bytes != b"system")
        .collect();
    whole.run().await;
    let end = whole.state().await;
    let mut steps = 0;
    loop {
        let shelf = busy_library().await;

        let ended = cut::after(steps, shelf.run()).await;

        assert_eq!(audio, shelf.audio().await, "cut at step {steps}");
        let left: BTreeSet<Vec<u8>> = shelf.files().into_values().collect();
        assert!(
            bytes.is_subset(&left),
            "cut at step {steps}: a file is gone from {:?}",
            shelf.names(),
        );
        shelf.run().await;
        assert_eq!(end, shelf.state().await, "cut at step {steps}");
        if ended.is_some() {
            break;
        }
        steps += 1;
    }
    assert!(60 < steps, "{steps}: the run was hardly cut");
}

// `Swim` in an old folder with two pictures, one of which the new folder holds
// too, and a second name of a song, stopped right after its move is on record.
async fn stopped_after_the_record() -> (Shelf, Album) {
    let mut steps = 0;
    loop {
        let shelf = Shelf::new().await;
        let album = swim(&shelf).await;
        shelf.file("Caribou/Swim/cover.jpg", b"art");
        shelf.file("Caribou/Swim/folder.jpg", b"same art");
        shelf.file("Caribou/Swim/.DS_Store", b"system");
        shelf.file("Caribou/Swim (2010)/folder.jpg", b"same art");
        std::fs::hard_link(
            shelf.path("Caribou/Swim/02.flac"),
            shelf.path("Caribou/Swim/sun.flac"),
        )
        .expect("a second name");
        let before = shelf.rows().await;
        let ended = cut::after(steps, shelf.tidy(&album)).await;
        if before != shelf.rows().await {
            assert!(ended.is_none(), "the album is stopped before its end");
            return (shelf, album);
        }
        steps += 1;
    }
}

#[tokio::test]
async fn an_old_name_a_stop_left_goes_and_so_does_the_folder_it_kept() {
    let (shelf, album) = stopped_after_the_record().await;

    let tidied = shelf.tidy(&album).await;

    assert_eq!(
        TidiedAlbum {
            leftovers: 5,
            ..IN_PLACE
        },
        tidied,
    );
    assert_eq!(
        named(&["Caribou", "Caribou/Swim (2010)"]),
        shelf.subfolders(),
    );
}

#[tokio::test]
async fn what_a_stopped_tidy_up_left_goes_at_the_next_start_whatever_the_switch_says() {
    let (shelf, album) = stopped_after_the_record().await;

    folder_split::run(&shelf.storage, &[], &AdoptionLock::default(), at(9_000)).await;

    assert_eq!(
        named(&["Caribou", "Caribou/Swim (2010)"]),
        shelf.subfolders(),
    );
    assert_eq!(IN_PLACE, shelf.tidy(&album).await, "nothing is left to go");
}

#[tokio::test]
async fn a_folder_a_stop_left_empty_goes() {
    let library = async || {
        let shelf = Shelf::new().await;
        let artist = shelf.artist("Caribou").await;
        let album = shelf.album(artist, "Swim", 2010).await;
        shelf.song(&album, 1, "Odessa", "dan/Swim/01.flac").await;
        shelf.file("dan/.DS_Store", b"system");
        (shelf, album)
    };
    let mut steps = 0;
    let (shelf, album) = loop {
        let (shelf, album) = library().await;
        let ended = cut::after(steps, shelf.tidy(&album)).await;
        assert!(ended.is_none(), "a stop came between the two folders");
        if !shelf.path("dan/Swim").exists() {
            break (shelf, album);
        }
        steps += 1;
    };
    assert!(shelf.path("dan").exists(), "the artist's folder is there");

    assert_eq!(IN_PLACE, shelf.tidy(&album).await);

    assert!(!shelf.path("dan").exists(), "the artist's old folder goes");
}

#[tokio::test]
async fn what_came_to_an_old_place_since_is_no_leftover() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    for (below, bytes) in [
        ("Caribou/Swim/back.jpg", "back"),
        ("Caribou/Swim/cover.jpg", "art"),
        ("Caribou/Swim/folder.jpg", "same art"),
        ("Caribou/Swim (2010)/folder.jpg", "same art"),
        ("Caribou/Swim/notes.txt", "notes"),
    ] {
        shelf.file(below, bytes.as_bytes());
    }
    shelf.tidy(&album).await;
    let song = std::fs::read(shelf.path("Caribou/Swim (2010)/01 - Odessa.flac")).expect("reads");
    shelf.file("Caribou/Swim/01.flac", &song);
    shelf.file("Caribou/Swim/02.flac", b"another song");
    shelf.file("Caribou/Swim/cover.jpg", b"another cover");
    shelf.file("Caribou/Swim/folder.jpg", b"same art");
    shelf.file("Caribou/Swim/notes.txt", b"notes");
    std::fs::hard_link(
        shelf.path("Caribou/Swim (2010)/back.jpg"),
        shelf.path("Caribou/Swim/back.jpg"),
    )
    .expect("the picture in both folders");
    let other = shelf.album(album.artist_id, "Andorra", 2007).await;
    let track = shelf.track(&other, 1, 1, "Melody Day").await;
    shelf.record(track, "Caribou/Swim/01.flac").await;
    let before = shelf.state().await;

    assert_eq!(IN_PLACE, shelf.tidy(&album).await);

    assert_eq!(before, shelf.state().await);
}

#[tokio::test]
async fn a_song_put_back_as_a_file_of_its_own_before_a_move_is_finished_stays() {
    let (shelf, album) = stopped_after_the_record().await;
    let put_back = ["Caribou/Swim/01.flac", "Caribou/Swim/sun.flac"];
    for below in put_back {
        let song = std::fs::read(shelf.path(below)).expect("it reads");
        std::fs::remove_file(shelf.path(below)).expect("the old name goes");
        shelf.file(below, &song);
    }

    let tidied = shelf.tidy(&album).await;

    assert_eq!(
        TidiedAlbum {
            leftovers: 3,
            ..IN_PLACE
        },
        tidied,
    );
    assert!(
        named(&put_back).is_subset(&shelf.names()),
        "however alike, neither is a name of the album's file: {:?}",
        shelf.names(),
    );
}

#[tokio::test]
async fn an_old_name_another_song_is_recorded_under_is_no_leftover() {
    let (shelf, album) = stopped_after_the_record().await;
    let old = "Caribou/Swim/01.flac";
    let other = shelf.album(album.artist_id, "Andorra", 2007).await;
    let track = shelf.track(&other, 1, 1, "Melody Day").await;
    shelf.record(track, old).await;

    let tidied = shelf.tidy(&album).await;

    assert_eq!(
        TidiedAlbum {
            leftovers: 4,
            ..IN_PLACE
        },
        tidied,
        "all but the one the other album has now",
    );
    assert!(shelf.path(old).exists(), "the other album keeps its song");
    assert_eq!(
        Vec::<i64>::new(),
        shelf
            .storage
            .left_names()
            .albums()
            .await
            .expect("the names"),
        "and its name is to go no longer",
    );
}

#[tokio::test]
async fn an_old_name_in_a_library_folder_shut_since_waits_until_it_is_open() {
    let (shelf, album) = stopped_after_the_record().await;
    let old = shelf.path("Caribou/Swim");
    test_util::seed_root_folder(&shelf.storage, &old.display().to_string(), MediaType::Music).await;
    let before = shelf.state().await;

    assert_eq!(IN_PLACE, shelf.tidy(&album).await);
    assert_eq!(before, shelf.state().await, "nothing in it is touched");

    let open = LibraryFolders::judge(&shelf.storage, &[shelf.root.clone(), old.clone()])
        .await
        .expect("both folders read");
    let tidied = tidy_album(&shelf.storage, &open, &album, at(9_000)).await;
    assert_eq!(
        TidiedAlbum {
            leftovers: 5,
            ..IN_PLACE
        },
        tidied.expect("the album is tidied"),
    );
    assert!(old.exists(), "a library folder stays");
}

// An album whose songs trade names, two of them from a folder it leaves, with
// pictures that go or meet their equal.
async fn trading_library() -> Shelf {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    for (number, title, below) in [
        (1, "One", "Caribou/Swim/CD1/1 One.flac"),
        (2, "Two", "Caribou/Swim (2010)/01 - One.flac"),
        (3, "Three", "Caribou/Swim/3 Three.flac"),
    ] {
        shelf.song(&album, number, title, below).await;
    }
    for (below, bytes) in [
        ("Caribou/Swim (2010)/folder.jpg", "same art"),
        ("Caribou/Swim/CD1/back.jpg", "back"),
        ("Caribou/Swim/folder.jpg", "same art"),
    ] {
        shelf.file(below, bytes.as_bytes());
    }
    shelf
}

#[tokio::test]
async fn whatever_the_disk_refuses_once_the_next_run_ends_as_a_run_without_it() {
    let refused = refuse_each_step_once(trading_library).await;
    assert!(30 < refused, "{refused}: hardly anything was refused");
}

#[tokio::test]
async fn whatever_the_disk_refuses_once_of_the_one_folder_an_album_leaves_goes_in_the_next_run() {
    refuse_each_step_once(async || {
        let shelf = Shelf::new().await;
        swim(&shelf).await;
        shelf.file("Caribou/Swim/cover.jpg", b"art");
        shelf
    })
    .await;
}

// An old name that stayed would be an unknown song to the album beside it.
#[tokio::test]
async fn whatever_the_disk_refuses_once_of_songs_that_trade_names_holds_no_other_album() {
    refuse_each_step_once(async || {
        let shelf = Shelf::new().await;
        let artist = shelf.artist("Caribou").await;
        let swim = shelf.album(artist, "Swim", 2010).await;
        let andorra = shelf.album(artist, "Andorra", 2007).await;
        for (album, number, title, below) in [
            (&swim, 1, "One", "Caribou/Swim (2010)/02 - Two.flac"),
            (&swim, 2, "Two", "Mixed/All/x.flac"),
            (&andorra, 1, "One", "Mixed/All/a.flac"),
        ] {
            shelf.song(album, number, title, below).await;
        }
        shelf
    })
    .await;
}

// Refuses every step of a run over the library once, each in a library of its
// own, and lets another run follow; answers how many steps there were.
async fn refuse_each_step_once<L>(library: L) -> usize
where
    L: AsyncFn() -> Shelf,
{
    let whole = library().await;
    let audio = whole.audio().await;
    whole.run().await;
    let end = whole.state().await;
    let mut step = 0;
    loop {
        let shelf = library().await;
        let folders = shelf.folders().await;
        let trace = cut::trace_of(run_on(&shelf, &folders)).await;
        if trace.len() <= step {
            break step;
        }
        let shelf = library().await;
        let folders = shelf.folders().await;

        cut::failing(step, run_on(&shelf, &folders)).await;

        let refused = &trace[step];
        assert_eq!(audio, shelf.audio().await, "step {step}: {refused:?}");
        shelf.run().await;
        assert_eq!(end, shelf.state().await, "step {step}: {refused:?}");
        step += 1;
    }
}

// A run that goes on, or ends, whatever fails in it.
async fn run_on(shelf: &Shelf, folders: &LibraryFolders) {
    let (adoptions, stopping) = (AdoptionLock::default(), AtomicBool::new(false));
    if let Ok(mut run) = Run::open(&shelf.storage, folders, &adoptions, &stopping).await {
        while let Ok(Some(_turn)) = run.next_album(at(9_000)).await {}
    }
}

async fn rename(shelf: &Shelf, album: &Album, title: &str) {
    let update = AlbumUpdate {
        title: Some(title.to_owned()),
        release_type: None,
        monitored: None,
    };
    shelf
        .storage
        .albums()
        .update(album.id, &update)
        .await
        .expect("the album is renamed");
}

// `Swim` about to move back into the folder a run brought it out of.
async fn returning_library() -> Shelf {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim/cover.jpg", b"art");
    shelf.file("Caribou/Swim/scans/back.jpg", b"back");
    shelf.run().await;
    rename(&shelf, &album, "Andorra").await;
    shelf.run().await;
    rename(&shelf, &album, "Swim").await;
    shelf
}

#[tokio::test]
async fn an_album_that_comes_back_to_a_folder_it_left_ends_the_same_cut_off_or_not() {
    let whole = returning_library().await;
    let audio = whole.audio().await;
    whole.run().await;
    let end = whole.state().await;
    assert_eq!(
        named(&[
            "Caribou/Swim (2010)/01 - Odessa.flac",
            "Caribou/Swim (2010)/02 - Sun.flac",
            "Caribou/Swim (2010)/cover.jpg",
            "Caribou/Swim (2010)/scans/back.jpg",
        ]),
        whole.names(),
    );
    let mut steps = 0;
    loop {
        let shelf = returning_library().await;

        let ended = cut::after(steps, shelf.run()).await;

        assert_eq!(audio, shelf.audio().await, "cut at step {steps}");
        shelf.run().await;
        assert_eq!(end, shelf.state().await, "cut at step {steps}");
        if ended.is_some() {
            break;
        }
        steps += 1;
    }
    assert!(20 < steps, "{steps}: the run was hardly cut");
}

#[tokio::test]
async fn an_album_whose_rows_changed_since_its_plan_stays_until_the_next_turn() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let folders = shelf.folders().await;
    let moves = moves_of(&shelf, &folders, &album).await;
    shelf.song(&album, 3, "Kaili", "Caribou/Swim/03.flac").await;
    let before = shelf.state().await;

    let refused = carry_out(&shelf.storage, &folders, &moves, at(9_000))
        .await
        .expect("no write fails");

    assert_eq!(
        Tidied::Stays(Staying {
            folder: shelf.path("Caribou/Swim"),
            reason: StayReason::Changed,
        }),
        refused,
    );
    assert_eq!(before, shelf.state().await);
    assert_eq!(moved(3, 0), shelf.tidy(&album).await);
}

#[tokio::test]
async fn a_refused_move_leaves_a_new_name_a_stop_left_until_a_later_run_takes_it_over() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    let cut_off = cut::after(
        // Past both links, before the record.
        steps_until_linked().await,
        tidy_album(&shelf.storage, &shelf.folders().await, &album, at(9_000)),
    )
    .await;
    assert!(cut_off.is_none(), "the move is stopped before its end");
    let new_names = [
        "Caribou/Swim (2010)/01 - Odessa.flac",
        "Caribou/Swim (2010)/02 - Sun.flac",
    ];
    assert!(
        named(&new_names).is_subset(&shelf.names()),
        "both songs are linked"
    );
    let folders = shelf.folders().await;
    let moves = moves_of(&shelf, &folders, &album).await;
    std::fs::rename(shelf.path("Caribou/Swim/02.flac"), shelf.path("aside")).expect("a song goes");
    let before = shelf.state().await;

    let refused = relocate(&shelf.storage, folders.library(), &moves.first(), at(9_000)).await;

    assert!(
        matches!(refused, Err(Refusal::SourceGone(_))),
        "{refused:?}"
    );
    assert_eq!(
        before,
        shelf.state().await,
        "the stopped move's names stand"
    );
    std::fs::rename(shelf.path("aside"), shelf.path("Caribou/Swim/02.flac")).expect("it is back");
    assert_eq!(moved(2, 0), shelf.tidy(&album).await);
    assert_eq!(named(&new_names), shelf.names());
}

#[tokio::test]
async fn a_refused_move_leaves_a_name_that_linked_a_file_of_the_album_before() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim/cover.jpg", b"art");
    shelf.file("Caribou/Swim/scans/back.jpg", b"back");
    std::fs::create_dir_all(shelf.path("Caribou/Swim (2010)")).expect("mkdir");
    std::fs::hard_link(
        shelf.path("Caribou/Swim/cover.jpg"),
        shelf.path("Caribou/Swim (2010)/cover.jpg"),
    )
    .expect("one cover in both folders");
    let folders = shelf.folders().await;
    let moves = moves_of(&shelf, &folders, &album).await;
    std::fs::remove_file(shelf.path("Caribou/Swim/scans/back.jpg")).expect("a picture goes");
    let before = shelf.state().await;

    let refused = relocate(&shelf.storage, folders.library(), &moves.first(), at(9_000)).await;

    assert!(
        matches!(refused, Err(Refusal::SourceGone(_))),
        "{refused:?}"
    );
    assert_eq!(before, shelf.state().await);
}

#[tokio::test]
async fn an_album_that_stays_keeps_every_name_whichever_step_the_disk_refuses() {
    let library = async || {
        let shelf = Shelf::new().await;
        let artist = shelf.artist("Caribou").await;
        let album = shelf.album(artist, "Swim", 2010).await;
        shelf
            .song(&album, 1, "Odessa", "Caribou/Swim/01.flac")
            .await;
        shelf
            .song(&album, 2, "Sun", "Caribou/Swim (2010)/02 - Sun.flac")
            .await;
        shelf.file("Caribou/Swim/cover.jpg", b"art");
        std::fs::hard_link(
            shelf.path("Caribou/Swim/cover.jpg"),
            shelf.path("Caribou/Swim (2010)/cover.jpg"),
        )
        .expect("one cover in both folders");
        (shelf, album)
    };
    let (whole, album) = library().await;
    let folders = whole.folders().await;
    let turn = tidy_album(&whole.storage, &folders, &album, at(9_000));
    let mut stayed = 0;
    for step in 0..cut::steps_of(turn).await {
        let (shelf, album) = library().await;
        let (before, folders) = (shelf.state().await, shelf.folders().await);

        let turn = tidy_album(&shelf.storage, &folders, &album, at(9_000));
        let ended = cut::failing(step, turn).await;

        if matches!(&ended, Ok(ended) if matches!(ended.outcome, Tidied::Stays(_))) {
            assert_eq!(before, shelf.state().await, "step {step}: {ended:?}");
            stayed += 1;
        }
    }
    assert!(4 < stayed, "{stayed}: the album hardly ever stayed");
}

#[tokio::test]
async fn a_refused_move_leaves_no_folder_it_made_below_another() {
    let shelf = Shelf::new().await;
    let album = swim(&shelf).await;
    shelf.file("Caribou/Swim/scans/back.jpg", b"back");
    shelf.file("Caribou/Swim/scans/cover.jpg", b"cover");
    let folders = shelf.folders().await;
    let moves = moves_of(&shelf, &folders, &album).await;
    std::fs::remove_file(shelf.path("Caribou/Swim/scans/cover.jpg")).expect("a picture goes");
    let before = shelf.state().await;

    let refused = relocate(&shelf.storage, folders.library(), &moves.first(), at(9_000)).await;

    assert!(
        matches!(refused, Err(Refusal::SourceGone(_))),
        "{refused:?}"
    );
    assert_eq!(before, shelf.state().await);
}

// How many file steps bring the album's songs under both names, found on a
// library of its own.
async fn steps_until_linked() -> usize {
    let mut steps = 0;
    loop {
        let trial = Shelf::new().await;
        let album = swim(&trial).await;
        let folders = trial.folders().await;
        cut::after(
            steps,
            tidy_album(&trial.storage, &folders, &album, at(9_000)),
        )
        .await;
        if trial.path("Caribou/Swim (2010)/02 - Sun.flac").exists() {
            return steps;
        }
        steps += 1;
    }
}

#[tokio::test]
async fn a_library_folder_that_is_shut_is_no_empty_folder_to_remove() {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    shelf.song(&album, 1, "Odessa", "dan/Swim/01.flac").await;
    // As a disk that is not mounted leaves its folder.
    let shut = shelf.path("dan/Archive");
    std::fs::create_dir_all(&shut).expect("mkdir");
    test_util::seed_root_folder(
        &shelf.storage,
        &shut.display().to_string(),
        MediaType::Music,
    )
    .await;

    assert_eq!(moved(1, 0), shelf.tidy(&album).await);

    assert!(
        shut.exists() && !shelf.path("dan/Swim").exists(),
        "the album's old folder goes, the library folder beside it stays",
    );
}
