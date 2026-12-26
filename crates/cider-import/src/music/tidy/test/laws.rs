use std::collections::{BTreeMap, BTreeSet};

use cider_core::{Album, ReleaseType};
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert_eq, proptest};
use proptest::sample::{Index, select, subsequence};
use proptest::test_runner::TestCaseError;

use super::super::Tidied;
use super::shelf::{Shelf, State};
use crate::fs::cut;

const CASES: u32 = 192;

const TITLES: [&str; 5] = ["One", "Two", "Three", "Four", "Five"];

const FOLDERS: [&str; 11] = [
    "Caribou/Swim (2010)",
    "Caribou/Swim (2010) [Single]",
    "Caribou/Swim (2010) [Album]",
    "Caribou/Swim (2010)/Disc 1",
    "Caribou/Andorra (2010)",
    "Caribou/Swim",
    "Caribou/Swim/CD1",
    "Dan Snaith/Mixed",
    "Dan Snaith/Swim (2010)",
    "Dan Snaith",
    "",
];

const SYSTEM_FILES: [&str; 3] = [".DS_Store", "CD1/thumbs.db", "Desktop.ini"];

#[derive(Debug, Clone)]
struct MadeLibrary {
    albums: Vec<MadeAlbum>,
    files: Vec<MadeFile>,
}

#[derive(Debug, Clone)]
struct MadeAlbum {
    by_dan: bool,
    title: &'static str,
    release_type: ReleaseType,
    songs: Vec<MadeSong>,
}

#[derive(Debug, Clone)]
struct MadeSong {
    // Its place among `TITLES`.
    slot: usize,
    folder: &'static str,
    name: String,
}

#[derive(Debug, Clone)]
struct MadeFile {
    folder: &'static str,
    kind: MadeKind,
}

#[derive(Debug, Clone)]
enum MadeKind {
    // One of a few contents, so some meet their equal.
    Other { name: &'static str, content: u8 },
    System(&'static str),
    UnknownSong(&'static str),
    SecondNameOf(Index),
    Symlink,
}

fn song(slot: usize) -> impl Strategy<Value = MadeSong> {
    let written = move |named: usize| {
        vec![
            format!("{:02} - {}.flac", named + 1, TITLES[named]),
            format!("{:02} - {} (1).flac", named + 1, TITLES[named]),
            format!("{:02} {}.flac", slot + 1, TITLES[slot]),
            format!("{}.MP3", TITLES[slot]),
        ]
    };
    // Half the names are scheme names, its own or another song's.
    (
        select(FOLDERS.to_vec()),
        (0..TITLES.len()).prop_flat_map(move |named| select(written(named))),
    )
        .prop_map(move |(folder, name)| MadeSong { slot, folder, name })
}

fn album() -> impl Strategy<Value = MadeAlbum> {
    (
        any::<bool>(),
        select(vec!["Swim", "Swim", "Andorra"]),
        select(vec![ReleaseType::Album, ReleaseType::Single]),
        subsequence((0..TITLES.len()).collect::<Vec<_>>(), 1..=TITLES.len()),
        select(FOLDERS.to_vec()),
        any::<bool>(),
    )
        .prop_flat_map(|(by_dan, title, release_type, slots, home, together)| {
            (
                Just((by_dan, title, release_type)),
                slots
                    .into_iter()
                    .map(|slot| {
                        song(slot).prop_map(move |song| MadeSong {
                            folder: if together { home } else { song.folder },
                            ..song
                        })
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .prop_map(|((by_dan, title, release_type), songs)| MadeAlbum {
            by_dan,
            title,
            release_type,
            songs,
        })
}

fn file() -> impl Strategy<Value = MadeFile> {
    let other = (
        select(vec![
            "cover.jpg",
            "cover (1).jpg",
            "Scans/back.jpg",
            "README",
            "README/notes",
            "09 - Lost.flac.set-aside",
        ]),
        0..4_u8,
    )
        .prop_map(|(name, content)| MadeKind::Other { name, content });
    let kind = proptest::prop_oneof![
        12 => other,
        3 => select(SYSTEM_FILES.to_vec()).prop_map(MadeKind::System),
        1 => select(vec!["99 Unknown.ape", "01 - One.flac", "02 - Two (1).flac"])
            .prop_map(MadeKind::UnknownSong),
        2 => any::<Index>().prop_map(MadeKind::SecondNameOf),
        1 => Just(MadeKind::Symlink),
    ];
    (select(FOLDERS.to_vec()), kind).prop_map(|(folder, kind)| MadeFile { folder, kind })
}

fn library() -> impl Strategy<Value = MadeLibrary> {
    (vec(album(), 1..=3), vec(file(), 0..=6))
        .prop_map(|(albums, files)| MadeLibrary { albums, files })
}

fn joined(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

impl MadeLibrary {
    // Every album with its row; a name already taken, or below a file, leaves
    // its song or file out.
    async fn shelve(&self) -> (Shelf, Vec<Album>) {
        let library = Shelf::new().await;
        let artists = [
            library.artist("Caribou").await,
            library.artist("Dan Snaith").await,
        ];
        let mut albums = Vec::new();
        for made in &self.albums {
            let artist = artists[usize::from(made.by_dan)];
            let row = library
                .release(artist, made.title, 2010, made.release_type, None)
                .await;
            for (slot, title) in TITLES.iter().enumerate() {
                let number = u16::try_from(slot + 1).expect("a number");
                let track = library.track(&row, 1, number, title).await;
                let Some(song) = made.songs.iter().find(|song| song.slot == slot) else {
                    continue;
                };
                let below = joined(song.folder, &song.name);
                if library.free(&below) {
                    library.file(&below, format!("song {track} at {below}").as_bytes());
                    library.record(track, &below).await;
                }
            }
            albums.push(row);
        }
        let songs: Vec<String> = library.rows().await.into_values().collect();
        for (number, made) in self.files.iter().enumerate() {
            made.shelve(&library, number, &songs);
        }
        (library, albums)
    }
}

impl MadeFile {
    fn shelve(&self, library: &Shelf, number: usize, songs: &[String]) {
        let name = match &self.kind {
            MadeKind::Other { name, .. } | MadeKind::System(name) | MadeKind::UnknownSong(name) => {
                (*name).to_owned()
            }
            MadeKind::SecondNameOf(_) => format!("second {number}.flac"),
            MadeKind::Symlink => "linked.jpg".to_owned(),
        };
        let below = joined(self.folder, &name);
        if !library.free(&below) {
            return;
        }
        match &self.kind {
            // One in four is empty.
            MadeKind::Other { content: 0, .. } => library.file(&below, b""),
            MadeKind::Other { content, .. } => {
                library.file(&below, format!("content {content}").as_bytes());
            }
            MadeKind::System(_) => library.file(&below, b"system"),
            MadeKind::UnknownSong(_) => {
                library.file(&below, format!("unknown {number}").as_bytes());
            }
            MadeKind::SecondNameOf(_) if songs.is_empty() => {}
            MadeKind::SecondNameOf(song) => {
                library.file(&below, b"");
                std::fs::remove_file(library.path(&below)).expect("only its folder is needed");
                std::fs::hard_link(library.path(song.get(songs).as_str()), library.path(&below))
                    .expect("a second name");
            }
            MadeKind::Symlink => {
                library.file(&below, b"");
                std::fs::remove_file(library.path(&below)).expect("only its folder is needed");
                std::os::unix::fs::symlink("elsewhere", library.path(&below)).expect("a link");
            }
        }
    }
}

fn is_system_file(name: &str) -> bool {
    [".ds_store", "thumbs.db", "desktop.ini"]
        .iter()
        .any(|system| name.to_lowercase().ends_with(system))
}

// How many files hold each content, one file under two names counted once.
fn contents(shelf: &Shelf, state: &State) -> BTreeMap<String, usize> {
    use std::os::unix::fs::MetadataExt as _;
    let mut files = BTreeSet::new();
    let mut contents = BTreeMap::new();
    for (name, bytes) in state.files.iter().filter(|(name, _)| !is_system_file(name)) {
        let meta = std::fs::symlink_metadata(shelf.path(name)).expect("a stat");
        if files.insert(meta.ino()) {
            *contents.entry(bytes.clone()).or_default() += 1;
        }
    }
    contents
}

// Nothing is lost and nothing appears: every song and unknown file is there
// once, and another file goes only while its equal stays.
fn assert_nothing_lost(
    before: &BTreeMap<String, usize>,
    after: &BTreeMap<String, usize>,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    for (content, count) in after {
        let may_go = content.is_empty() || content.starts_with("content ");
        let held = before[content];
        prop_assert_eq!(
            true,
            *count == held || (may_go && *count < held),
            "{:?}: {} before, {} after",
            content,
            held,
            count
        );
    }
    Ok(())
}

async fn holds_after_a_run(made: MadeLibrary) -> Result<(), TestCaseError> {
    let (shelf, albums) = made.shelve().await;
    let (before, audio) = (shelf.state().await, shelf.audio().await);
    let held = contents(&shelf, &before);

    let ended = shelf.run().await;
    let after = shelf.state().await;

    assert_nothing_lost(&held, &contents(&shelf, &after))?;
    prop_assert_eq!(&audio, &shelf.audio().await, "each row names its audio");
    let told: Vec<i64> = ended.iter().map(|(album, _)| *album).collect();
    prop_assert_eq!(
        told.len(),
        told.iter().collect::<BTreeSet<_>>().len(),
        "each album is told of once"
    );
    for (id, turn) in &ended {
        if !matches!(turn.outcome, Tidied::Moved { .. }) {
            let album = albums.iter().find(|album| album.id == *id).expect("made");
            for file in shelf
                .storage
                .track_files()
                .by_album(album.id)
                .await
                .expect("files")
            {
                prop_assert_eq!(&before.rows[&file.id], &after.rows[&file.id]);
            }
        }
    }
    if ended
        .iter()
        .all(|(_, turn)| !matches!(turn.outcome, Tidied::Moved { .. }))
    {
        prop_assert_eq!(&before, &after, "a run that moves no album touches nothing");
    }
    let events = events(&shelf, &albums).await;

    let again = shelf.run().await;

    prop_assert_eq!(&after, &shelf.state().await, "a second run changes nothing");
    prop_assert_eq!(events, self::events(&shelf, &albums).await);
    prop_assert_eq!(
        true,
        again
            .iter()
            .all(|(_, turn)| !matches!(turn.outcome, Tidied::Moved { .. }) && turn.leftovers == 0),
        "{:?}",
        again
    );
    Ok(())
}

async fn events(shelf: &Shelf, albums: &[Album]) -> usize {
    let mut events = 0;
    for album in albums {
        events += shelf.left_names(album).await.len();
    }
    events
}

async fn holds_when_cut_off(made: MadeLibrary, at: Index) -> Result<(), TestCaseError> {
    let (whole, _albums) = made.shelve().await;
    let steps = cut::steps_of(whole.run()).await;
    let end = whole.state().await;
    let (shelf, _albums) = made.shelve().await;
    let (audio, held) = (shelf.audio().await, contents(&shelf, &shelf.state().await));

    cut::after(at.index(steps), shelf.run()).await;

    prop_assert_eq!(&audio, &shelf.audio().await, "at the cut");
    assert_nothing_lost(&held, &contents(&shelf, &shelf.state().await))?;
    shelf.run().await;
    prop_assert_eq!(&end, &shelf.state().await, "after one more run");
    prop_assert_eq!(&audio, &shelf.audio().await);
    Ok(())
}

fn on_this_thread<F>(law: F) -> Result<(), TestCaseError>
where
    F: Future<Output = Result<(), TestCaseError>>,
{
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(law)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn a_run_loses_nothing_overwrites_nothing_and_has_nothing_left_to_do(made in library()) {
        on_this_thread(holds_after_a_run(made))?;
    }

    #[test]
    fn a_run_cut_off_anywhere_is_finished_by_the_next(made in library(), at in any::<Index>()) {
        on_this_thread(holds_when_cut_off(made, at))?;
    }
}
