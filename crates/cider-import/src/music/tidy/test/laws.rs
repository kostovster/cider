use std::collections::{BTreeMap, BTreeSet};

use cider_core::{Album, ReleaseType};
use cider_storage::AlbumUpdate;
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert_eq, proptest};
use proptest::sample::{Index, select, subsequence};
use proptest::test_runner::TestCaseError;

use crate::fs::cut;

use super::super::{StayReason, Tidied, TidiedAlbum};
use super::shelf::{Shelf, State};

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

// Those of `FOLDERS` that name Caribou's name the compilations' here.
const COMPILATIONS: &str = "Compilations";

const CREDITS: [Option<&str>; 3] = [Some("Burial"), Some("Four Tet & Burial"), None];

const SYSTEM_FILES: [&str; 3] = [".DS_Store", "CD1/thumbs.db", "Desktop.ini"];

#[derive(Debug, Clone)]
struct MadeLibrary {
    albums: Vec<MadeAlbum>,
    files: Vec<MadeFile>,
    one_cover: Option<OneCover>,
}

// The same cover in every folder a song lies in.
#[derive(Debug, Clone, Copy)]
enum OneCover {
    // A file of its own in each.
    Copied,
    Linked,
}

// A file that lies again at a name the tidy-up left, put there by somebody.
#[derive(Debug, Clone)]
struct PutBack {
    // Which of the names the events tell of.
    name: Index,
    linked: bool,
}

#[derive(Debug, Clone)]
struct MadeAlbum {
    by: MadeArtist,
    title: &'static str,
    release_type: ReleaseType,
    songs: Vec<MadeSong>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MadeArtist {
    Caribou,
    Dan,
    // A compilation's, each of its songs with the artists it is credited to.
    Various([Option<&'static str>; TITLES.len()]),
}

#[derive(Debug, Clone)]
struct MadeSong {
    // Its place among `TITLES`.
    slot: usize,
    folder: String,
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

fn song(slot: usize) -> impl Strategy<Value = MadeSong> + use<> {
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
        .prop_map(move |(folder, name)| MadeSong {
            slot,
            folder: folder.to_owned(),
            name,
        })
}

fn album() -> impl Strategy<Value = MadeAlbum> + use<> {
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
                            folder: if together {
                                home.to_owned()
                            } else {
                                song.folder
                            },
                            ..song
                        })
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .prop_map(|((by_dan, title, release_type), songs)| MadeAlbum {
            by: if by_dan {
                MadeArtist::Dan
            } else {
                MadeArtist::Caribou
            },
            title,
            release_type,
            songs,
        })
}

// A compilation, half of them with every credit known and some of the songs
// under a name that carries artists already, their own or another's.
fn compilation() -> impl Strategy<Value = MadeAlbum> + use<> {
    (
        album(),
        [(); TITLES.len()].map(|()| select(CREDITS.to_vec())),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(made, credits, all_known, credited_names)| MadeAlbum {
            by: MadeArtist::Various(if all_known {
                credits.map(|credit| credit.or(CREDITS[0]))
            } else {
                credits
            }),
            songs: made
                .songs
                .into_iter()
                .map(|song| MadeSong {
                    folder: song.folder.replace("Caribou", COMPILATIONS),
                    name: if credited_names {
                        song.name.replacen(" - ", " - Burial - ", 1)
                    } else {
                        song.name
                    },
                    ..song
                })
                .collect(),
            ..made
        })
}

fn file() -> impl Strategy<Value = MadeFile> + use<> {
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

fn library() -> impl Strategy<Value = MadeLibrary> + use<> {
    (vec(album(), 1..=3), vec(file(), 0..=6)).prop_map(|(albums, files)| MadeLibrary {
        albums,
        files,
        one_cover: None,
    })
}

fn one_cover() -> impl Strategy<Value = Option<OneCover>> + use<> {
    option::of(select(vec![OneCover::Copied, OneCover::Linked]))
}

fn put_back() -> impl Strategy<Value = Vec<PutBack>> + use<> {
    let one = (any::<Index>(), any::<bool>()).prop_map(|(name, linked)| PutBack { name, linked });
    vec(one, 0..=4)
}

fn joined(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

impl MadeLibrary {
    fn with(mut self, compilation: Option<MadeAlbum>, one_cover: Option<OneCover>) -> Self {
        self.albums.extend(compilation);
        Self { one_cover, ..self }
    }

    // Every album with its row; a name already taken, or below a file, leaves
    // its song or file out.
    async fn shelve(&self) -> (Shelf, Vec<Album>) {
        let library = Shelf::new().await;
        let caribou = library.artist("Caribou").await;
        let dan = library.artist("Dan Snaith").await;
        let various = library.various_artists().await;
        let mut albums = Vec::new();
        for made in &self.albums {
            let (artist, credits) = match made.by {
                MadeArtist::Caribou => (caribou, [None; TITLES.len()]),
                MadeArtist::Dan => (dan, [None; TITLES.len()]),
                MadeArtist::Various(credits) => (various, credits),
            };
            let row = library
                .release(artist, made.title, 2010, made.release_type, None)
                .await;
            for (slot, title) in TITLES.iter().enumerate() {
                let number = u16::try_from(slot + 1).expect("a number");
                let track = library.track(&row, 1, number, title).await;
                if let Some(credit) = credits[slot] {
                    library.credit(&row, track, credit).await;
                }
                let Some(song) = made.songs.iter().find(|song| song.slot == slot) else {
                    continue;
                };
                let below = joined(&song.folder, &song.name);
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
        if let Some(cover) = self.one_cover {
            cover.shelve(&library, &songs);
        }
        (library, albums)
    }
}

impl OneCover {
    fn shelve(self, library: &Shelf, songs: &[String]) {
        let covers: BTreeSet<String> = songs
            .iter()
            .map(|song| song.rsplit_once('/').map_or("", |(folder, _name)| folder))
            .map(|folder| joined(folder, "cover.jpg"))
            .filter(|cover| library.free(cover))
            .collect();
        let mut first: Option<&String> = None;
        for cover in &covers {
            match (self, first) {
                (Self::Linked, Some(first)) => {
                    std::fs::hard_link(library.path(first), library.path(cover)).expect("a link");
                }
                (Self::Copied | Self::Linked, _) => library.file(cover, b"content of one cover"),
            }
            first = first.or(Some(cover));
        }
    }
}

impl PutBack {
    // Nothing where the name is taken or the file that stood for it is gone.
    fn shelve(&self, library: &Shelf, left: &[(String, String)]) {
        if left.is_empty() {
            return;
        }
        let (old, new) = self.name.get(left);
        if !library.free(old) || !library.path(new).exists() {
            return;
        }
        if self.linked {
            let old = library.path(old);
            std::fs::create_dir_all(old.parent().expect("a folder")).expect("mkdir");
            std::fs::hard_link(library.path(new), old).expect("a second name");
        } else {
            library.file(old, &std::fs::read(library.path(new)).expect("it reads"));
        }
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

// A compilation one of whose recorded songs has no known artists stays for that
// reason, and one that moved or is in place names each song's artists.
async fn assert_names_known_artists(
    shelf: &Shelf,
    album: &Album,
    credits: [Option<&str>; TITLES.len()],
    ended: &Tidied,
) -> Result<(), TestCaseError> {
    let tracks = shelf.storage.tracks().by_album(album.id).await;
    let tracks = tracks.expect("the tracks");
    let files = shelf.storage.track_files().by_album(album.id).await;
    let mut all_known = true;
    for file in files.expect("the files") {
        let slot = tracks.iter().position(|track| track.id == file.track_id);
        let slot = slot.expect("the song's track");
        let Some(credit) = credits[slot] else {
            all_known = false;
            continue;
        };
        if !matches!(ended, Tidied::Stays(_)) {
            let name = file.path.rsplit_once('/').expect("a path").1;
            let expected = format!("{:02} - {credit} - {}.", slot + 1, TITLES[slot]);
            prop_assert_eq!(expected.as_str(), &name[..expected.len().min(name.len())]);
        }
    }
    let waits = matches!(ended, Tidied::Stays(staying)
        if matches!(staying.reason, StayReason::UnknownArtists(_)));
    prop_assert_eq!(!all_known, waits, "{:?}", ended);
    Ok(())
}

async fn holds_after_a_run(made: MadeLibrary, put_back: Vec<PutBack>) -> Result<(), TestCaseError> {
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
    for (album, made) in albums.iter().zip(&made.albums) {
        let turn = ended.iter().find(|(id, _)| *id == album.id);
        if let (MadeArtist::Various(credits), Some((_, TidiedAlbum { outcome, .. }))) =
            (made.by, turn)
        {
            assert_names_known_artists(&shelf, album, credits, outcome).await?;
        }
    }
    if ended
        .iter()
        .all(|(_, turn)| !matches!(turn.outcome, Tidied::Moved { .. }))
    {
        prop_assert_eq!(&before, &after, "a run that moves no album touches nothing");
    }
    let events = events(&shelf, &albums).await;
    assert_none_to_go(&shelf).await?;

    let again = shelf.run().await;

    prop_assert_eq!(&after, &shelf.state().await, "a second run changes nothing");
    prop_assert_eq!(&events, &self::events(&shelf, &albums).await);
    prop_assert_eq!(
        true,
        again
            .iter()
            .all(|(_, turn)| !matches!(turn.outcome, Tidied::Moved { .. }) && turn.leftovers == 0),
        "{:?}",
        again
    );
    for each in &put_back {
        each.shelve(&shelf, &events);
    }
    let after = shelf.state().await;

    shelf.run().await;

    prop_assert_eq!(&after, &shelf.state().await, "what was put back stays");
    Ok(())
}

// Every old and new name the albums' events tell of.
async fn events(shelf: &Shelf, albums: &[Album]) -> Vec<(String, String)> {
    let mut events = Vec::new();
    for album in albums {
        let told = shelf.left_names(album).await;
        events.extend(told.into_iter().map(|(_by, old, new)| (old, new)));
    }
    events
}

async fn assert_none_to_go(shelf: &Shelf) -> Result<(), TestCaseError> {
    let to_go = shelf.storage.left_names().albums().await;
    prop_assert_eq!(
        Vec::<i64>::new(),
        to_go.expect("the names"),
        "nothing is left to go"
    );
    Ok(())
}

// An album had another title for one run, files came back to names it or
// another left, and it has its title again.
async fn returning(made: &MadeLibrary, which: Index, put_back: &[PutBack]) -> Shelf {
    let (shelf, albums) = made.shelve().await;
    let album = which.get(&albums);
    let entitle = async |title: &str| {
        let update = AlbumUpdate {
            title: Some(title.to_owned()),
            release_type: None,
            monitored: None,
        };
        let updated = shelf.storage.albums().update(album.id, &update).await;
        updated.expect("the album has another title");
    };
    shelf.run().await;
    entitle("Our Love").await;
    shelf.run().await;
    let left = events(&shelf, &albums).await;
    for each in put_back {
        each.shelve(&shelf, &left);
    }
    entitle(&album.title).await;
    shelf
}

async fn holds_when_an_album_comes_back(
    made: MadeLibrary,
    which: Index,
    put_back: Vec<PutBack>,
    at: Index,
) -> Result<(), TestCaseError> {
    let whole = returning(&made, which, &put_back).await;
    let (audio, before) = (whole.audio().await, whole.state().await);
    let held = contents(&whole, &before);
    let steps = cut::steps_of(whole.run()).await;
    let end = whole.state().await;
    assert_nothing_lost(&held, &contents(&whole, &end))?;
    prop_assert_eq!(&audio, &whole.audio().await, "each row names its audio");
    assert_none_to_go(&whole).await?;
    whole.run().await;
    prop_assert_eq!(&end, &whole.state().await, "a second run changes nothing");

    let shelf = returning(&made, which, &put_back).await;
    cut::after(at.index(steps), shelf.run()).await;

    prop_assert_eq!(&audio, &shelf.audio().await, "at the cut");
    assert_nothing_lost(&held, &contents(&shelf, &shelf.state().await))?;
    shelf.run().await;
    prop_assert_eq!(&end, &shelf.state().await, "after one more run");
    assert_none_to_go(&shelf).await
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
    assert_none_to_go(&shelf).await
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
    fn a_run_loses_nothing_overwrites_nothing_and_has_nothing_left_to_do(
        made in library(),
        // Drawn last, so that the kept failures draw the library they did.
        compilation in option::of(compilation()),
        cover in one_cover(),
        put_back in put_back(),
    ) {
        on_this_thread(holds_after_a_run(made.with(compilation, cover), put_back))?;
    }

    #[test]
    fn a_run_cut_off_anywhere_is_finished_by_the_next(
        made in library(),
        at in any::<Index>(),
        compilation in option::of(compilation()),
        cover in one_cover(),
    ) {
        on_this_thread(holds_when_cut_off(made.with(compilation, cover), at))?;
    }

    #[test]
    fn an_album_that_comes_back_and_files_put_back_lose_nothing_cut_off_or_not(
        made in library(),
        compilation in option::of(compilation()),
        cover in one_cover(),
        which in any::<Index>(),
        put_back in put_back(),
        at in any::<Index>(),
    ) {
        let made = made.with(compilation, cover);
        on_this_thread(holds_when_an_album_comes_back(made, which, put_back, at))?;
    }
}
