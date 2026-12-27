use cider_storage::test_util::Placement;
use cider_test_support::fault;

use super::shelf::{OFF, Shelf, TIDY};
use super::*;

#[tokio::test]
async fn while_the_switch_is_off_a_scan_that_ends_moves_no_song() {
    let shelf = Shelf::new(OFF).await;
    shelf.old_albums(1).await;

    let end = shelf.finalize().await.expect("the switch reads");

    assert_eq!(
        (
            RunEnd::Finished,
            0,
            vec!["Caribou/old 0/01 - Tune.flac".to_owned()],
            Vec::new(),
        ),
        (
            end,
            tidied(&shelf).await,
            shelf.songs().await,
            shelf.told.told()
        ),
    );
}

#[tokio::test]
async fn a_scan_that_ends_counts_the_albums_it_moved_alone_and_tells_of_their_artists_once() {
    let shelf = Shelf::new(TIDY).await;
    let caribou = shelf.old_albums(2).await;
    let still = shelf.artist("Air", shelf.placement).await;
    shelf
        .album(
            still,
            "First",
            &shelf.root.join("Air/First (2010)/01 - Tune.flac"),
        )
        .await;
    let split = shelf.artist("Bonobo", shelf.placement).await;
    let stays = shelf.root.join("Bonobo/old/01 - Tune.flac");
    shelf.album(split, "Black Sands", &stays).await;
    fs::write(stays.with_file_name("02 - Unknown.flac"), "?").expect("a song of no row");
    let unmounted = TempDir::new().expect("another music folder");
    let folder = add_root(&shelf.shared.storage, unmounted.path(), MediaType::Music).await;
    let away = shelf
        .artist(
            "Moby",
            Placement {
                root_folder_id: folder,
                ..shelf.placement
            },
        )
        .await;
    let lost = unmounted.path().join("Moby/old/01 - Tune.flac");
    shelf.album(away, "Play", &lost).await;
    let mounted_at = unmounted.path().with_extension("away");
    fs::rename(unmounted.path(), &mounted_at).expect("the disk goes away");

    let end = shelf.finalize().await.expect("the step runs to its end");
    fs::rename(&mounted_at, unmounted.path()).expect("the disk is back");

    let mut left = tidy_names(2);
    left.extend([
        "Air/First (2010)/01 - Tune.flac".to_owned(),
        "Bonobo/old/01 - Tune.flac".to_owned(),
        utf8(&lost),
    ]);
    left.sort();
    assert_eq!(
        (
            RunEnd::Finished,
            2,
            left,
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                caribou,
            )],
        ),
        (
            end,
            tidied(&shelf).await,
            shelf.songs().await,
            shelf.told.told()
        ),
        "two albums move; the one in place, the one that stays and the one of a folder that is \
         not there do not count",
    );
}

// The law of a stop: after whatever album it comes, no other but the one at
// hand moves, the run is not over, and the next start ends as a run nothing
// stopped, each album counted once.
#[tokio::test]
async fn a_tidy_up_stopped_after_any_album_goes_on_at_the_next_start_and_counts_each_once() {
    const ALBUMS: usize = 4;
    for after in 0..ALBUMS {
        let mut shelf = Shelf::new(TIDY).await;
        shelf.old_albums(ALBUMS).await;
        let stop = shelf.shared.stop.clone();
        let (pipeline, live) = (shelf.pipeline(), shelf.live.clone());

        let running = tokio::spawn(async move { pipeline.finalize(&live).await });
        tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
            loop {
                // The step moves an album only on its own turn, so what this one sees stays so.
                let turn = shelf.shared.adoptions.turn().await;
                let moved = shelf
                    .songs()
                    .await
                    .iter()
                    .filter(|song| song.contains("(2010)"))
                    .count();
                if after <= moved {
                    stop.give();
                    break;
                }
                drop(turn);
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the step comes to the album");
        let stopped = running
            .await
            .expect("the step joins")
            .expect("the step stops");
        let moved = shelf
            .songs()
            .await
            .iter()
            .filter(|song| song.contains("(2010)"))
            .count();
        let counted = tidied(&shelf).await;
        shelf.shared.stop = StopSignal::default();
        let resumed = shelf.finalize().await.expect("the step goes on");

        assert_eq!(
            (RunEnd::Stopped, true, i64::try_from(moved).ok()),
            (stopped, moved <= after + 1, Some(counted)),
            "stopped after {after}: the album at hand is finished and counted, no other starts",
        );
        assert_eq!(
            (
                RunEnd::Finished,
                tidy_names(ALBUMS),
                i64::try_from(ALBUMS).ok()
            ),
            (resumed, shelf.songs().await, Some(tidied(&shelf).await)),
            "stopped after {after}: the next start moves the rest and counts each album once",
        );
    }
}

#[tokio::test]
async fn an_album_that_cannot_be_recorded_stays_and_the_others_are_tidied_up() {
    let shelf = Shelf::new(TIDY).await;
    let artist = shelf.old_albums(1).await;
    let path = shelf.root.join("Caribou/old/01 - Tune.flac");
    let refused = shelf.album(artist, "Andorra", &path).await;
    fault::fail_updates_matching(&shelf.shared.storage, "track_files", "id", refused).await;

    let end = shelf.finalize().await.expect("the step goes on");

    assert_eq!(
        (
            RunEnd::Finished,
            1,
            vec![
                "Caribou/Swim 0 (2010)/01 - Tune.flac".to_owned(),
                "Caribou/old/01 - Tune.flac".to_owned(),
            ],
        ),
        (end, tidied(&shelf).await, shelf.songs().await),
    );
}

#[tokio::test]
async fn a_count_that_cannot_be_stored_ends_the_step_and_the_moved_album_s_artist_is_told() {
    let log = crate::acquire::shared::test::capture();
    let shelf = Shelf::new(TIDY).await;
    let artist = shelf.old_albums(2).await;
    fault::fail_updates(&shelf.shared.storage, "scan_run").await;

    let end = shelf.finalize().await;

    let moved = shelf
        .songs()
        .await
        .iter()
        .filter(|song| song.contains("(2010)"))
        .count();
    assert!(
        matches!(end, Err(ScanError::Storage(_))),
        "a storage failure fails the run: {end:?}",
    );
    assert_eq!(
        (
            1,
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                artist,
            )],
        ),
        (moved, shelf.told.told()),
        "no other album starts, and open pages hear of the one that moved",
    );
    assert!(
        log.has_line_with(&[
            "tidied=1",
            "in_place=0",
            "failed=0",
            "the tidy-up of the music folders failed",
        ]),
        "the log says how far the step got",
    );
}

#[tokio::test]
async fn a_switch_that_cannot_be_read_fails_the_run() {
    let shelf = Shelf::new(TIDY).await;
    shelf.old_albums(1).await;
    fault::drop_table(&shelf.shared.storage, "library_settings").await;

    let end = shelf.finalize().await;

    assert!(
        matches!(end, Err(ScanError::Storage(_))),
        "an unread switch is neither on nor off: {end:?}",
    );
}

async fn tidied(shelf: &Shelf) -> i64 {
    shelf.run().await.tidied_albums
}

fn tidy_names(count: usize) -> Vec<String> {
    (0..count)
        .map(|number| format!("Caribou/Swim {number} (2010)/01 - Tune.flac"))
        .collect()
}
