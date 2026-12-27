use std::sync::Mutex;

use cider_api::NamingView;
use cider_storage::test_util::Placement;
use cider_test_support::{as_plain_user, fault};
use lofty::file::TaggedFileExt as _;
use wiremock::Request;

use super::shelf::{BOTH, NAMES, OFF, Shelf};
use super::*;

// The music section of `boot_config`.
const MUSIC_REFRESH: &str = "/library/sections/3/refresh";
const LENGTH: Duration = Duration::from_secs(200);
const OLD: &str = "an old rip";

#[tokio::test]
async fn while_the_switch_is_off_a_scan_that_ends_writes_into_no_song() {
    let shelf = Shelf::new(OFF).await;
    old_names(&shelf, 1).await;

    let end = shelf.finalize().await.expect("the switch reads");

    assert_eq!(
        (RunEnd::Finished, 0, 0, Vec::new(), None),
        (
            end,
            shelf.run().await.named_songs,
            named(&shelf, 1),
            shelf.told.told(),
            shelf.live.naming(),
        ),
    );
}

#[tokio::test]
async fn a_scan_that_ends_names_what_it_can_counts_that_alone_and_the_next_one_finds_it_done() {
    let log = crate::acquire::shared::test::capture();
    let shelf = Shelf::new(NAMES).await;
    let caribou = old_names(&shelf, 2).await;
    let air = shelf.artist("Air", shelf.placement).await;
    let moon = shelf.bare_album(air, "Moon Safari").await;
    let another = shelf.root.join("Air/02 - Sexy Boy.flac");
    write_song(&another, OLD, "La femme", 2);
    shelf
        .record(moon, 1, "La femme", &shelf.root.join("Air/gone.flac"))
        .await;
    shelf.record(moon, 2, "Sexy Boy", &another).await;
    let sound = shelf.root.join("Air/03 - Talisman.wav");
    fs::write(
        &sound,
        media_files::wav(8_000, 1, &[0.0; 80]).expect("a sound"),
    )
    .expect("a song");
    shelf.record(moon, 3, "Talisman", &sound).await;
    let before = fs::read(&sound).expect("the song");

    let (first, naming) = finalize_watched(&shelf).await;
    let told = shelf.told.told();
    let counted = shelf.run().await.named_songs;
    let (second, naming_again) = finalize_watched(&shelf).await;

    assert_eq!(
        (
            RunEnd::Finished,
            3,
            2,
            ("Moon Safari".to_owned(), "La femme".to_owned()),
            before,
            // Two albums of one song and one of three, each a turn.
            [0, 1, 2, 5]
                .map(|done| NamingView { done, total: 5 })
                .to_vec(),
            [caribou, air].map(changed).to_vec(),
        ),
        (
            first,
            counted,
            named(&shelf, 2),
            tags(&another),
            fs::read(&sound).expect("the song"),
            naming,
            told,
        ),
        "two songs take every name, one that names another song the album's alone; one that is \
         gone and one of a format without a writer stay",
    );
    assert_eq!(
        (
            RunEnd::Finished,
            3,
            [0, 2].map(|done| NamingView { done, total: 2 }).to_vec(),
            None,
        ),
        (
            second,
            shelf.run().await.named_songs,
            naming_again,
            shelf.live.naming(),
        ),
        "the next scan looks again at the gone song and the one that names another, no more",
    );
    assert!(
        log.has_line_with(&[
            "due=5",
            "written=3",
            "already_right=0",
            "1 wav: cider does not retag this format",
            "naming_another=1",
            "failed=1",
            "left_out=0",
            "the writing of names into songs ended",
        ]),
        "one line at the end says what became of the songs",
    );
}

// The law of an end from outside: after whatever song it comes, no other but
// the one at hand is written, and the count says those that were.
#[tokio::test]
async fn a_naming_stopped_or_switched_off_after_any_song_goes_on_with_the_rest_at_the_next_scan() {
    const SONGS: usize = 4;
    for (after, by_stop) in (0..SONGS).flat_map(|after| [(after, true), (after, false)]) {
        let mut shelf = Shelf::new(NAMES).await;
        old_names(&shelf, SONGS).await;
        let (pipeline, live) = (shelf.pipeline(), shelf.live.clone());

        let running = tokio::spawn(async move { pipeline.finalize(&live).await });
        tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
            loop {
                // The step writes only on its own turn, so what this one sees stays so.
                let turn = shelf.shared.adoptions.turn().await;
                if after <= named(&shelf, SONGS) {
                    if by_stop {
                        shelf.shared.stop.give();
                    } else {
                        shelf.switch(OFF).await;
                    }
                    break;
                }
                drop(turn);
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the step comes to the song");
        let ended = running.await.expect("the step joins").expect("it ends");
        let written = named(&shelf, SONGS);
        let counted = shelf.run().await.named_songs;
        shelf.shared.stop = StopSignal::default();
        shelf.switch(NAMES).await;
        let resumed = shelf.finalize().await.expect("the step goes on");

        let by_the_end = if by_stop {
            RunEnd::Stopped
        } else {
            RunEnd::Finished
        };
        assert_eq!(
            (by_the_end, true, i64::try_from(written).ok()),
            (ended, written <= after + 1, Some(counted)),
            "after {after} songs, by a stop: {by_stop}",
        );
        assert_eq!(
            (RunEnd::Finished, SONGS, i64::try_from(SONGS).ok()),
            (
                resumed,
                named(&shelf, SONGS),
                Some(shelf.run().await.named_songs)
            ),
            "after {after} songs, by a stop: {by_stop}: the rest follows, each counted once",
        );
    }
}

#[tokio::test]
async fn a_named_song_that_cannot_be_counted_ends_the_step_and_its_artist_is_told() {
    let log = crate::acquire::shared::test::capture();
    let shelf = Shelf::new(NAMES).await;
    let artist = old_names(&shelf, 6).await;
    fault::fail_updates(&shelf.shared.storage, "scan_run").await;

    let end = shelf.finalize().await;

    assert!(
        matches!(end, Err(ScanError::Storage(_))),
        "a storage failure fails the run: {end:?}",
    );
    assert_eq!(
        (1, vec![changed(artist)]),
        (named(&shelf, 6), shelf.told.told()),
    );
    assert!(
        log.has_line_with(&[
            "due=6",
            "written=1",
            "the writing of names into songs failed"
        ]),
        "the log says how far the step got",
    );
}

#[tokio::test]
async fn the_naming_is_over_once_the_media_servers_are_asked() {
    let plex = MockServer::builder().start().await;
    let mut shelf = Shelf::new(NAMES).await;
    old_names(&shelf, 1).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (told, live) = (Arc::clone(&seen), shelf.live.clone());
    Mock::given(method("GET"))
        .and(path(MUSIC_REFRESH))
        .respond_with(move |_request: &Request| {
            told.lock().expect("lock").push(live.naming());
            ResponseTemplate::new(200)
        })
        .mount(&plex)
        .await;

    let end = shelf.pipeline_refreshing(&plex).finalize(&shelf.live).await;

    assert_eq!(
        (RunEnd::Finished, 1, vec![None]),
        (
            end.expect("the step runs to its end"),
            named(&shelf, 1),
            seen.lock().expect("lock").clone(),
        ),
    );
}

#[derive(Debug, Clone, Copy)]
enum Before {
    // The one album lies in the folder a new download gets, its song looked at last.
    Nothing,
    AnAlbumMoves,
    // Counted by a cider that was stopped in this run.
    AnAlbumMovedBeforeARestart,
    // Whose count then fails.
    ASongIsWritten,
}

#[tokio::test]
async fn a_naming_that_fails_leaves_no_media_server_without_word_of_what_changed_before_it() {
    for (before, asked) in [
        (Before::Nothing, 0),
        (Before::AnAlbumMoves, 1),
        (Before::AnAlbumMovedBeforeARestart, 1),
        (Before::ASongIsWritten, 1),
    ] {
        let plex = cider_test_support::mocks::plex_mock().await;
        let mut shelf = Shelf::new(BOTH).await;
        let storage = shelf.shared.storage.clone();
        match before {
            Before::Nothing | Before::AnAlbumMovedBeforeARestart => {
                let artist = shelf.artist("Air", shelf.placement).await;
                let tidy = shelf.root.join("Air/First (2010)/01 - Tune.flac");
                shelf.album(artist, "First", &tidy).await;
            }
            Before::AnAlbumMoves => {
                shelf.old_albums(1).await;
            }
            Before::ASongIsWritten => {
                shelf.switch(NAMES).await;
                old_names(&shelf, 1).await;
            }
        }
        if matches!(before, Before::AnAlbumMovedBeforeARestart) {
            storage
                .scan_run()
                .add_tidied_album(1)
                .await
                .expect("an album is counted");
        }
        if matches!(before, Before::ASongIsWritten) {
            fault::fail_updates(&storage, "scan_run").await;
        } else {
            // Which only the writing of names reads.
            fault::rename_column(&storage, "track_files", "names_mark", "gone").await;
        }

        let end = shelf.pipeline_refreshing(&plex).finalize(&shelf.live).await;

        assert!(
            matches!(end, Err(ScanError::Storage(_))),
            "{before:?}: the run fails all the same: {end:?}",
        );
        assert_eq!(
            vec![MUSIC_REFRESH.to_owned(); asked],
            cider_test_support::mocks::plex_refreshed_section_paths(&plex).await,
            "{before:?}",
        );
    }
}

// How the step ended and each word it gave on the way of how far it is.
async fn finalize_watched(shelf: &Shelf) -> (RunEnd, Vec<NamingView>) {
    let mut told: Vec<NamingView> = Vec::new();
    let listening = async {
        loop {
            if let Some(naming) = shelf.live.naming()
                && told.last() != Some(&naming)
            {
                told.push(naming);
            }
            tokio::task::yield_now().await;
        }
    };
    let end = tokio::select! {
        end = shelf.finalize() => end,
        never = listening => never,
    };
    (end.expect("the step runs to its end"), told)
}

#[test]
fn the_songs_of_a_folder_cider_may_not_write_to_are_left_and_the_folder_is_named_once() {
    use std::os::unix::fs::PermissionsExt as _;

    let log = crate::acquire::shared::test::capture();
    as_plain_user(|| async {
        let shelf = Shelf::new(NAMES).await;
        old_names(&shelf, 1).await;
        let locked = TempDir::new().expect("another music folder");
        let folder = add_root(&shelf.shared.storage, locked.path(), MediaType::Music).await;
        let moby = shelf
            .artist(
                "Moby",
                Placement {
                    root_folder_id: folder,
                    ..shelf.placement
                },
            )
            .await;
        let play = shelf.bare_album(moby, "Play").await;
        let song = locked.path().join("01 - Tune.flac");
        write_song(&song, OLD, "Tune", 1);
        shelf.record(play, 1, "Tune", &song).await;
        let lock = |mode| {
            fs::set_permissions(locked.path(), fs::Permissions::from_mode(mode)).expect("chmod");
        };

        lock(0o555);
        let end = shelf.finalize().await;
        lock(0o755);

        assert_eq!(
            (RunEnd::Finished, 1, OLD.to_owned()),
            (
                end.expect("the step runs to its end"),
                named(&shelf, 1),
                tags(&song).0
            ),
        );
        let folder = utf8(locked.path());
        assert_eq!(
            1,
            log.text()
                .lines()
                .filter(|line| line.contains(&folder) && line.contains("left without"))
                .count(),
        );
    });
}

// `count` albums of one artist, each of one song with another album's name.
async fn old_names(shelf: &Shelf, count: usize) -> i64 {
    let artist = shelf.artist("Caribou", shelf.placement).await;
    for number in 0..count {
        let album = shelf.bare_album(artist, &format!("Swim {number}")).await;
        let path = old_song(shelf, number);
        write_song(&path, OLD, "Tune", 1);
        shelf.record(album, 1, "Tune", &path).await;
    }
    artist
}

fn old_song(shelf: &Shelf, number: usize) -> PathBuf {
    shelf.root.join(format!("Caribou/{number}/01 - Tune.flac"))
}

// How many of the first `count` albums of `old_names` have their name in their song.
fn named(shelf: &Shelf, count: usize) -> usize {
    (0..count)
        .filter(|&number| tags(&old_song(shelf, number)).0 == format!("Swim {number}"))
        .count()
}

fn write_song(path: &Path, album: &str, title: &str, track: u32) {
    media_files::write_tagged_flac(
        path,
        Some(LENGTH),
        &AudioTags {
            album: Some(album),
            title: Some(title),
            track: Some(track),
            ..AudioTags::default()
        },
    );
}

// A song's album and title.
fn tags(path: &Path) -> (String, String) {
    let song = lofty::read_from_path(path).expect("a song");
    let tag = song.primary_tag().expect("tags");
    (
        tag.album().expect("an album").into_owned(),
        tag.title().expect("a title").into_owned(),
    )
}

fn changed(artist: i64) -> LibraryChange {
    LibraryChange::new(MediaType::Music, LibraryChangeAction::Changed, artist)
}
