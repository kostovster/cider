// cider's names in the songs as the operator meets them: the built binary, its switch on, over a music folder on a real disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod music_scan;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lofty::config::WriteOptions;
use lofty::file::TaggedFileExt as _;
use lofty::tag::{Accessor as _, ItemKey, TagExt as _};
use serde_json::json;
use tempfile::TempDir;
use wiremock::MockServer;

use cider_core::MediaType;
use cider_storage::test_util::at;
use cider_storage::{LibrarySettingsUpdate, NewRootFolder, ScanPhase};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{fault, mocks, scan_fixture};

use music_scan::{Library, MUSIC_REFRESH, PATIENCE, POLL, Shelf, below, tree};

const NAMES: LibrarySettingsUpdate = LibrarySettingsUpdate {
    tidy_music_folders: false,
    tag_music_files: true,
};
const LENGTH: Duration = Duration::from_secs(200);
const OLD_RIP: &str = "an old rip";
const ENDED: &str = "the writing of names into songs ended";
// Enough that a kill once the first song was written meets the step at work.
const MANY: u16 = 300;

#[tokio::test]
async fn a_scan_names_what_it_can_a_second_one_opens_no_named_song_and_a_change_writes_its_songs_alone()
 {
    let library = Library::new(NAMES).await;
    let locked = TempDir::new().expect("another music folder");
    let download = TempDir::new().expect("a downloads folder");
    let shelf = library.shelf().await;
    let locked_song = a_locked_folder(&shelf, locked.path()).await;
    let changing = a_library_of_every_kind(&shelf, download.path()).await;
    shelf.storage.close().await;
    let downloaded = download.path().join("Odessa.flac");
    let before = scan_fixture::fingerprint_tree(&[&library.music, locked.path()]);
    let download_was = fs::read(&downloaded).expect("the download");

    let cider = library.start_bound_by_permissions().await;
    let first = cider.scan().await;
    let named = scan_fixture::fingerprint_tree(&[&library.music, locked.path()]);
    let second = cider.scan().await;
    let after = scan_fixture::fingerprint_tree(&[&library.music, locked.path()]);
    let log = cider.stop().await;

    let written: BTreeSet<String> = before
        .0
        .iter()
        .filter(|(path, stamp)| named.0.get(*path) != Some(stamp))
        .map(|(path, _)| below(&library.music, path))
        .collect();
    assert_eq!(
        (
            json!(6),
            BTreeSet::from(
                [
                    "Artist/Album (2020)/01 - Track.flac",
                    "Caribou/Swim/01 - Odessa.flac",
                    "Caribou/Swim/02 - Sun.flac",
                    "Justin Martin/Ghettos/01 - Hood Rich.flac",
                    "Justin Martin/Ghettos/02 - Hood Rich.flac",
                    "Various Artists/Night Train/01 - Lull.flac",
                ]
                .map(str::to_owned)
            ),
        ),
        (first["named_songs"].clone(), written),
        "a song already right, one of a format without a writer and one in a locked folder stay \
         the files they were: {first}",
    );
    assert_eq!(
        (json!(0), json!(null), named),
        (
            second["named_songs"].clone(),
            second["naming"].clone(),
            after
        ),
        "the second scan writes nothing: {second}",
    );
    assert_eq!(
        [
            said("Swim", "Caribou", "Odessa", 1, "Somebody"),
            said("Night Train", "Various Artists", "Lull", 1, "Somebody"),
            // It names song 1, so it keeps the number and the title it had.
            said("Ghettos", "Justin Martin", "Hood Rich", 7, "Somebody"),
            said("Album", "Artist", "Track", 1, "Artist"),
        ],
        [
            "Caribou/Swim/01 - Odessa.flac",
            "Various Artists/Night Train/01 - Lull.flac",
            "Justin Martin/Ghettos/02 - Hood Rich.flac",
            "Artist/Album (2020)/01 - Track.flac",
        ]
        .map(|song| Said::by(&library.music.join(song))),
    );
    assert_eq!(
        (download_was, OLD_RIP.to_owned()),
        (
            fs::read(&downloaded).expect("the download"),
            Said::by(&locked_song).album
        ),
        "a download that shared its song's file keeps its bytes",
    );
    the_log_tells_what_became_of_the_songs(&log);
    changes_write_their_songs_alone(&library, &changing).await;
}

fn the_log_tells_what_became_of_the_songs(log: &[String]) {
    let ended: Vec<&String> = log.iter().filter(|line| line.contains(ENDED)).collect();
    let tells = |line: &str, facts: &[&str]| facts.iter().all(|fact| line.contains(fact));
    assert!(
        ended.len() == 2
            && tells(
                ended[0],
                &[
                    "due=8",
                    "written=6",
                    "already_right=1",
                    "1 opus: cider does not retag this format",
                    "naming_another=1",
                    "left_out=1",
                ],
            )
            && tells(
                ended[1],
                &["due=1", "written=0", "naming_another=1", "left_out=1"],
            ),
        "the second scan looks again at the song that names another one alone: {log:#?}",
    );
    let naming_another: Vec<&String> = log
        .iter()
        .filter(|line| line.contains("names another song of its album"))
        .collect();
    assert!(
        naming_another.len() == 2
            && naming_another
                .iter()
                .all(|line| tells(line, &["02 - Hood Rich.flac", "title=\"Hood Rich\""])),
        "each scan names it with the title it carries: {naming_another:#?}",
    );
}

async fn changes_write_their_songs_alone(library: &Library, changing: &Changing) {
    for (table, column, id, value, writes) in [
        (
            "tracks",
            "title",
            changing.sun,
            "SUN",
            vec!["Caribou/Swim/02 - Sun.flac"],
        ),
        (
            "tracks",
            "track_number",
            changing.sun,
            "9",
            vec!["Caribou/Swim/02 - Sun.flac"],
        ),
        (
            "artists",
            "name",
            changing.caribou,
            "Manitoba",
            vec![
                "Caribou/Swim/01 - Odessa.flac",
                "Caribou/Swim/02 - Sun.flac",
            ],
        ),
    ] {
        let storage = library.open().await;
        fault::set_behind_the_repo(&storage, table, column, id, value).await;
        storage.close().await;
        let before = scan_fixture::fingerprint_tree(&[&library.music]);

        let cider = library.start().await;
        cider.scan().await;
        cider.stop().await;

        let after = scan_fixture::fingerprint_tree(&[&library.music]);
        let written: Vec<String> = after
            .0
            .iter()
            .filter(|(path, stamp)| before.0.get(*path) != Some(stamp))
            .map(|(path, _)| below(&library.music, path))
            .collect();
        assert_eq!(writes, written, "{table}.{column} becomes {value}");
    }
}

// Rows whose change the names of a song follow.
struct Changing {
    caribou: i64,
    sun: i64,
}

// Side by side: an album whose songs carry another album's names, one of them hard-linked to a download, one that
// is right, a compilation, a song that names another one of its album, an Opus song and one no row records yet.
async fn a_library_of_every_kind(shelf: &Shelf, download: &Path) -> Changing {
    let caribou = shelf.artist("Caribou").await;
    let swim = shelf.album(caribou, "Swim", 2010).await;
    let odessa = "Caribou/Swim/01 - Odessa.flac";
    old_rip(&download.join("Odessa.flac"), "Odessa", 1);
    fs::create_dir_all(shelf.root.join("Caribou/Swim")).expect("mkdir");
    fs::hard_link(download.join("Odessa.flac"), shelf.root.join(odessa)).expect("one file");
    shelf.record(swim, 1, "Odessa", odessa).await;
    old_rip(&shelf.root.join("Caribou/Swim/02 - Sun.flac"), "Sun", 2);
    let sun = shelf
        .record(swim, 2, "Sun", "Caribou/Swim/02 - Sun.flac")
        .await;
    let opus = "Caribou/Swim/03 - Kaili.opus";
    fs::write(shelf.root.join(opus), media_files::SILENT_OPUS).expect("a song");
    shelf.record(swim, 3, "Kaili", opus).await;

    let air = shelf.artist("Air").await;
    let safari = shelf.album(air, "Moon Safari", 1998).await;
    let right = "Air/Moon Safari/01 - La femme.flac";
    already_right(&shelf.root.join(right));
    shelf.record(safari, 1, "La femme", right).await;

    let various = shelf.various_artists().await;
    let train = shelf.album(various, "Night Train", 1995).await;
    let lull = "Various Artists/Night Train/01 - Lull.flac";
    old_rip(&shelf.root.join(lull), "Lull", 1);
    let track = shelf.record(train, 1, "Lull", lull).await;
    shelf.credit(train, track, "Derrick May").await;

    let justin = shelf.artist("Justin Martin").await;
    let ghettos = shelf.album(justin, "Ghettos", 2012).await;
    for (number, title, tagged) in [(1, "Hood Rich", 1), (2, "Swamp Rat", 7)] {
        let path = format!("Justin Martin/Ghettos/{number:02} - Hood Rich.flac");
        old_rip(&shelf.root.join(&path), "Hood Rich", tagged);
        shelf.record(ghettos, number, title, &path).await;
    }

    let copies = scan_fixture::stage_album_copies(&shelf.root);
    fs::remove_dir_all(copies[1].parent().expect("a folder")).expect("one copy stays");
    Changing { caribou, sun }
}

// A second music folder cider may read alone, holding one recorded song; answers the song.
async fn a_locked_folder(shelf: &Shelf, folder: &Path) -> PathBuf {
    shelf
        .storage
        .root_folders()
        .create(&NewRootFolder {
            path: folder.display().to_string(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("a music folder");
    let moby = shelf.artist("Moby").await;
    let play = shelf.album(moby, "Play", 1999).await;
    let song = folder.join("Moby/Play/01 - Honey.flac");
    old_rip(&song, "Honey", 1);
    // An absolute path stays as it is below any other.
    shelf
        .record(play, 1, "Honey", &song.display().to_string())
        .await;
    fs::set_permissions(folder, Permissions::from_mode(0o555)).expect("chmod");
    song
}

#[tokio::test]
async fn with_both_switches_one_scan_gives_folder_and_names_and_plex_is_asked_once_for_both() {
    let library = Library::new(LibrarySettingsUpdate {
        tidy_music_folders: true,
        ..NAMES
    })
    .await;
    let plex = mocks::plex_mock().await;
    library.refreshes(&plex).await;
    let shelf = library.shelf().await;
    let caribou = shelf.artist("Caribou").await;
    let swim = shelf.album(caribou, "Swim", 2010).await;
    let old = "Caribou/Old/Caribou - Odessa.flac";
    old_rip(&shelf.root.join(old), "Odessa", 1);
    shelf.record(swim, 1, "Odessa", old).await;
    shelf.storage.close().await;

    let cider = library.start().await;
    let ended = cider.scan().await;
    cider.stop().await;

    let new = "Caribou/Swim (2010)/01 - Odessa.flac";
    assert_eq!(
        (
            json!([1, 1]),
            BTreeSet::from([new.to_owned()]),
            said("Swim", "Caribou", "Odessa", 1, "Somebody"),
            vec![MUSIC_REFRESH.to_owned()],
        ),
        (
            json!([ended["tidied_albums"], ended["named_songs"]]),
            tree(&library.music),
            Said::by(&library.music.join(new)),
            mocks::plex_refreshed_section_paths(&plex).await,
        ),
    );
}

#[tokio::test]
async fn a_cider_killed_at_any_moment_of_the_step_ends_it_at_the_next_start_and_loses_no_song() {
    let library = Library::new(NAMES).await;
    let shelf = library.shelf().await;
    let band = shelf.artist("Band").await;
    let mut albums = BTreeMap::new();
    for number in 0..MANY {
        let title = format!("Record {number:03}");
        let album = shelf.album(band, &title, 2000).await;
        let path = format!("Band/{title}/01 - Tune.flac");
        old_rip(&shelf.root.join(&path), "Tune", 1);
        shelf.record(album, 1, "Tune", &path).await;
        albums.insert(album, (title, path));
    }
    shelf.storage.close().await;
    let songs = tree(&library.music);

    for least in [1, 30, 60, 90] {
        let cider = library.start().await;
        if least == 1 {
            cider.start_scan().await;
        }
        cider.await_count("named_songs", least).await;
        cider.kill().await;

        // A fast disk can be done before the kill comes.
        if !matches!(library.run().await.state, ScanPhase::Running) {
            break;
        }
        let storage = library.open().await;
        for (&album, (title, path)) in &albums {
            let said = Said::by(&library.music.join(path));
            assert!(
                said.album == *title || said.album == OLD_RIP,
                "a song is whole, the old one or the new one: {said:?}",
            );
            let marks = storage
                .track_files()
                .names_marks(album)
                .await
                .expect("the marks");
            assert!(
                marks.is_empty() || said.album == *title,
                "{path} is marked and does not carry its names",
            );
        }
        storage.close().await;
        for left in tree(&library.music).difference(&songs) {
            grow_old(&library.music.join(left));
        }
    }
    // What a kill inside a write leaves, whichever moment the ones above met.
    let staged = library
        .music
        .join("Band/Record 299/01 - Tune.flac.tmp.1.00000000000000ff");
    fs::write(&staged, "half a song").expect("a staged file");
    grow_old(&staged);

    let cider = library.start().await;
    let ended = cider.await_scan().await;
    daemon::eventually(PATIENCE, POLL, async || {
        let left = tree(&library.music);
        if left == songs {
            Ok(())
        } else {
            Err(format!("{:?}", left.symmetric_difference(&songs)))
        }
    })
    .await;
    let again = cider.scan().await;
    cider.stop().await;

    let named = albums
        .values()
        .filter(|(title, path)| Said::by(&library.music.join(path)).album == *title)
        .count();
    let counted = ended["named_songs"].as_u64().expect("a count");
    assert_eq!(
        (usize::from(MANY), json!(0)),
        (named, again["named_songs"].clone())
    );
    // Each kill can lose the count of the turn it met, never add one.
    assert!(
        (u64::from(MANY) - 4..=u64::from(MANY)).contains(&counted),
        "{counted}",
    );
}

// Old enough for the sweep of staged files.
fn grow_old(path: &Path) {
    let old = SystemTime::now() - Duration::from_hours(2);
    File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(old))
        .expect("a file of two hours ago");
}

#[tokio::test]
async fn a_refreshed_album_alone_gets_its_names_and_plex_is_asked_once_a_press() {
    let library = Library::new(NAMES).await;
    let plex = mocks::plex_mock().await;
    library.refreshes(&plex).await;
    let shelf = library.shelf().await;
    let caribou = shelf.artist("Caribou").await;
    let mut albums = Vec::new();
    for title in ["Swim", "Andorra"] {
        let album = shelf.album(caribou, title, 2010).await;
        for number in 1..=6 {
            let path = format!("Caribou/{title}/{number:02} - Tune {number}.flac");
            old_rip(
                &shelf.root.join(&path),
                &format!("Tune {number}"),
                u32::from(number),
            );
            shelf
                .record(album, number, &format!("Tune {number}"), &path)
                .await;
        }
        albums.push(album);
    }
    shelf.storage.close().await;

    let cider = library.start().await;
    // Pressed twice: the second finds what the first wrote, or writes the rest.
    cider.refresh(albums[0]).await;
    cider.refresh(albums[0]).await;
    await_named(&library, &plex, "Swim", 1).await;
    let andorra = names_of(&library, "Andorra");
    cider.refresh(albums[1]).await;
    await_named(&library, &plex, "Andorra", 2).await;
    cider.stop().await;

    let asked = mocks::plex_refreshed_section_paths(&plex).await.len();
    assert_eq!(BTreeSet::from([OLD_RIP.to_owned()]), andorra);
    assert!(
        (2..=3).contains(&asked),
        "each press that wrote a song asks once, never once a song: {asked}",
    );
}

// Until every song of `album` is named and Plex was asked `count` times.
async fn await_named(library: &Library, plex: &MockServer, album: &str, count: usize) {
    daemon::eventually(PATIENCE, POLL, async || {
        let asked = mocks::plex_refreshed_section_paths(plex).await;
        let names = names_of(library, album);
        if count <= asked.len() && names == BTreeSet::from([album.to_owned()]) {
            Ok(())
        } else {
            Err(format!("{names:?}, and Plex was asked {asked:?}"))
        }
    })
    .await;
}

// The albums the songs in the folder of `album` say they are of.
fn names_of(library: &Library, album: &str) -> BTreeSet<String> {
    let folder = library.music.join("Caribou").join(album);
    tree(&folder)
        .iter()
        .map(|song| folder.join(song))
        // But for a copy that is being written.
        .filter(|song| song.extension().is_some_and(|format| format == "flac"))
        .map(|song| Said::by(&song).album)
        .collect()
}

// A song tagged as one of another album and another artist.
fn old_rip(path: &Path, title: &str, track: u32) {
    media_files::write_tagged_flac(
        path,
        Some(LENGTH),
        &AudioTags {
            artist: Some("Somebody"),
            album: Some(OLD_RIP),
            title: Some(title),
            track: Some(track),
            ..AudioTags::default()
        },
    );
}

// The song `La femme` as cider would name it.
fn already_right(path: &Path) {
    media_files::write_tagged_flac(
        path,
        Some(LENGTH),
        &AudioTags {
            disc: Some(1),
            track: Some(1),
            title: Some("La femme"),
            artist: Some("Air"),
            album: Some("Moon Safari"),
            album_artist: Some("Air"),
            ..AudioTags::default()
        },
    );
    let mut song = lofty::read_from_path(path).expect("a song");
    let tag = song.primary_tag_mut().expect("tags");
    tag.insert_text(ItemKey::RecordingDate, "1998".to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("the year is written");
}

// What a song says of itself.
#[derive(Debug, PartialEq, Eq)]
struct Said {
    album: String,
    album_artist: Option<String>,
    title: String,
    track: Option<u32>,
    artist: Option<String>,
}

impl Said {
    fn by(path: &Path) -> Self {
        let song = lofty::read_from_path(path).expect("a song");
        let tag = song.primary_tag().expect("tags");
        Self {
            album: tag.album().expect("an album").into_owned(),
            album_artist: tag.get_string(ItemKey::AlbumArtist).map(str::to_owned),
            title: tag.title().expect("a title").into_owned(),
            track: tag.track(),
            artist: tag.artist().map(std::borrow::Cow::into_owned),
        }
    }
}

fn said(album: &str, album_artist: &str, title: &str, track: u32, artist: &str) -> Said {
    Said {
        album: album.to_owned(),
        album_artist: Some(album_artist.to_owned()),
        title: title.to_owned(),
        track: Some(track),
        artist: Some(artist.to_owned()),
    }
}
