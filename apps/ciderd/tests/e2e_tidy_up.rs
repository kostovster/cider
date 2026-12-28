// The tidy-up of the music folders as the operator meets it: the built binary, its switch on, over a music folder on a real disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod music_scan;

use std::collections::BTreeSet;

use serde_json::json;

use cider_storage::{LibrarySettingsUpdate, ScanPhase};
use cider_test_support::scan_fixture;

use music_scan::{Library, Shelf, tree};

const SWITCHES: LibrarySettingsUpdate = LibrarySettingsUpdate {
    tidy_music_folders: true,
    tag_music_files: false,
};
const STAYS: &str = "an album stays as it is";
const STARTS: &str = "the tidy-up of the music folders starts";
const ENDED: &str = "the tidy-up of the music folders ended";

// Enough that a stop or a request sent once the first album moved meets the step at work.
const MANY: usize = 300;

#[tokio::test]
async fn a_scan_with_the_switch_on_tidies_up_what_it_can_and_a_second_one_finds_nothing_to_do() {
    let library = Library::new(SWITCHES).await;
    a_library_of_every_kind(&library).await;

    let cider = library.start().await;
    let first = cider.scan().await;
    let searched = library.searched().await;
    let pending = cider.pending(&library.music).await;
    let left = tree(&library.music);
    let stamps = scan_fixture::fingerprint_tree(&[library.music.as_path()]);
    let second = cider.scan().await;
    let searched_again = library.searched().await.split_off(searched.len());

    assert_eq!(
        (
            json!(3),
            BTreeSet::from(
                [
                    "Artist/Album (2020)/01 - Track.flac",
                    "Caribou/Swim (2010)/01 - Odessa.flac",
                    "Caribou/Swim (2010)/cover.jpg",
                    "Compilations/Warehouse Nights (1989)/01 - Derrick May - Strings.flac",
                    "Justin Martin/Swamp Thang/01 - Swamp Rat.flac",
                    "Justin Martin/Swamp Thang/02 - Hood Rich.flac",
                    "Nemo Ignotus/Nusquam Zzz (1901)/01 - Nihil.flac",
                    "Nobody/Left Alone/01 - Unasked.flac",
                    "Various Artists/Night Train/01 - Lull.flac",
                ]
                .map(str::to_owned)
            ),
            BTreeSet::from(
                [
                    "Justin Martin/Swamp Thang",
                    "Nemo Ignotus/Nusquam Zzz (1901)"
                ]
                .map(str::to_owned)
            ),
        ),
        (first["tidied_albums"].clone(), left, pending.clone()),
        "one scan settles the copies and tidies up what it can; an album with an unknown song \
         and a compilation whose artists are not known stay: {first}",
    );
    assert_eq!(
        (json!(0), stamps, pending),
        (
            second["tidied_albums"].clone(),
            scan_fixture::fingerprint_tree(&[library.music.as_path()]),
            cider.pending(&library.music).await,
        ),
        "the next scan moves nothing and brings no folder back to the review: {second}",
    );
    assert_eq!(
        2,
        searched_again.len(),
        "it searches the two pending folders alone: {searched_again:?}",
    );
    assert!(
        searched_again.iter().all(|query| searched.contains(query)),
        "and each of them was searched before: {searched_again:?} after {searched:?}",
    );
    let log = cider.stop().await;
    let told = |album: &str| {
        log.iter()
            .filter(|line| line.contains(STAYS) && line.contains(album))
            .count()
    };
    assert_eq!(
        (2, 2, 4, 2, 2),
        (
            told("Swamp Thang"),
            told("Night Train"),
            log.iter().filter(|line| line.contains(STAYS)).count(),
            log.iter().filter(|line| line.contains(STARTS)).count(),
            log.iter().filter(|line| line.contains(ENDED)).count(),
        ),
        "each run frames its tidy-up in the log and names each album that stays once: {log:#?}",
    );
}

// Side by side: an old folder with a cover, already decided on in a review, one song in two folders, a compilation
// whose artists are known and one whose are not, an album with a song no row records, a folder nothing matches and
// one the operator skipped.
async fn a_library_of_every_kind(library: &Library) {
    let shelf = library.shelf().await;
    let caribou = shelf.artist("Caribou").await;
    let old_rip = "Caribou/Caribou - Swim [FLAC]";
    let swim = shelf.album(caribou, "Swim", 2010).await;
    shelf
        .song(
            swim,
            "Odessa",
            &format!("{old_rip}/Caribou - Swim - 01 - Odessa.flac"),
        )
        .await;
    shelf.file(&format!("{old_rip}/cover.jpg"));
    shelf.skipped(old_rip).await;
    let various = shelf.various_artists().await;
    let waiting = shelf.album(various, "Night Train", 1995).await;
    shelf
        .song(
            waiting,
            "Lull",
            "Various Artists/Night Train/01 - Lull.flac",
        )
        .await;
    let credited = shelf.album(various, "Warehouse Nights", 1989).await;
    let strings = shelf
        .song(
            credited,
            "Strings",
            "Various Artists/Warehouse Nights/01 - Strings.flac",
        )
        .await;
    shelf.credit(credited, strings, "Derrick May").await;
    let justin = shelf.artist("Justin Martin").await;
    let thang = shelf.album(justin, "Swamp Thang", 2012).await;
    shelf
        .song(
            thang,
            "Swamp Rat",
            "Justin Martin/Swamp Thang/01 - Swamp Rat.flac",
        )
        .await;
    shelf.stranger(
        "Justin Martin",
        "Swamp Thang",
        "Swamp Thang",
        2,
        "Hood Rich",
    );
    shelf.stranger(
        "Nemo Ignotus",
        "Nusquam Zzz",
        "Nusquam Zzz (1901)",
        1,
        "Nihil",
    );
    shelf.stranger("Nobody", "Left Alone", "Left Alone", 1, "Unasked");
    shelf.skipped("Nobody/Left Alone").await;
    let copies = scan_fixture::stage_album_copies(&library.music);
    shelf.storage.close().await;
    assert_eq!(2, copies.len(), "one song lies in two folders");
}

#[tokio::test]
async fn a_scan_stopped_while_it_tidies_up_goes_on_at_the_next_start_and_counts_each_album_once() {
    let library = Library::new(SWITCHES).await;
    let shelf = library.shelf().await;
    let justin = shelf.artist("Justin Martin").await;
    let thang = shelf.album(justin, "Swamp Thang", 2012).await;
    let stays = "Justin Martin/Swamp Thang/01 - Swamp Rat.flac";
    shelf.song(thang, "Swamp Rat", stays).await;
    shelf.file("Justin Martin/Swamp Thang/02 - Hood Rich.flac");
    shelf.skipped("Justin Martin/Swamp Thang").await;
    many_old_albums(&shelf).await;
    shelf.storage.close().await;

    let cider = library.start().await;
    cider.start_scan().await;
    cider.await_count("tidied_albums", 1).await;
    let mut log = cider.stop().await;
    let stopped = library.run().await;
    let cider = library.start().await;
    let ended = cider.await_scan().await;
    let after = tree(&library.music);
    let again = cider.scan().await;
    log.extend(cider.stop().await);

    assert!(
        matches!(stopped.state, ScanPhase::Running)
            || stopped.tidied_albums == i64::try_from(MANY).expect("a small count"),
        "a run stopped before its end stays open: {stopped:?} {log:#?}",
    );
    let mut names = many_new_names();
    names.insert(stays.to_owned());
    names.insert("Justin Martin/Swamp Thang/02 - Hood Rich.flac".to_owned());
    assert_eq!(
        (json!(MANY), names, json!(0)),
        (
            ended["tidied_albums"].clone(),
            after,
            again["tidied_albums"].clone(),
        ),
        "the next start tidies up the rest, and the run counts each album once",
    );
    assert_eq!(
        2,
        log.iter().filter(|line| line.contains(STAYS)).count(),
        "the album that stays is named once by each of the two runs, not again for the stop",
    );
}

#[tokio::test]
async fn an_album_refreshed_while_the_scan_tidies_up_is_moved_and_counted_by_one_of_the_two() {
    let library = Library::new(SWITCHES).await;
    let shelf = library.shelf().await;
    let last = many_old_albums(&shelf).await;
    shelf.storage.close().await;

    let cider = library.start().await;
    cider.start_scan().await;
    cider.await_count("tidied_albums", 1).await;
    let refreshed = cider.refresh(last).await;
    let ended = cider.await_scan().await;

    // The album holds one song, so the refresh answers 1 when it came first.
    let by_refresh = refreshed["tidied"].as_u64().expect("a count of songs");
    let by_scan = ended["tidied_albums"].as_u64().expect("a count of albums");
    assert_eq!(
        (Some(by_refresh + by_scan), many_new_names()),
        (u64::try_from(MANY).ok(), tree(&library.music)),
        "every album is tidied up, the refreshed one once: {refreshed} {ended}",
    );
    cider.stop().await;
}

// `MANY` albums of one song in an old folder each; answers the last one the tidy-up comes to.
async fn many_old_albums(shelf: &Shelf) -> i64 {
    let mut last = 0;
    for number in 0..MANY {
        let name = format!("Band {number:03}");
        let artist = shelf.artist(&name).await;
        last = shelf.album(artist, "Record", 2000).await;
        shelf
            .song(last, "Tune", &format!("{name}/Old Rip/01 - Tune.flac"))
            .await;
    }
    last
}

fn many_new_names() -> BTreeSet<String> {
    (0..MANY)
        .map(|number| format!("Band {number:03}/Record (2000)/01 - Tune.flac"))
        .collect()
}
