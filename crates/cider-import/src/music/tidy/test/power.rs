use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::Album;
use cider_storage::DB_FILE_NAME;
use cider_storage::test_util::at;

use crate::fs::cut;
use crate::music::relocation::{finish, relocate};

use super::super::planning::moves::AlbumMoves;
use super::super::planning::{Plan, Planned};
use super::super::{StayReason, Staying, Tidied, TidiedAlbum, carry_out};
use super::shelf::{IN_PLACE, Shelf, State, moved, named};

const OLD_NAMES: [&str; 6] = [
    "Caribou/Swim/01.flac",
    "Caribou/Swim/02.flac",
    "Caribou/Swim/art/disc.jpg",
    "Caribou/Swim/back.jpg",
    "Caribou/Swim/scans/cover.jpg",
    "Caribou/Swim/scans/second.flac",
];

const NEW_NAMES: [&str; 4] = [
    "Caribou/Swim (2010)/01 - Odessa.flac",
    "Caribou/Swim (2010)/02 - Sun.flac",
    "Caribou/Swim (2010)/back.jpg",
    "Caribou/Swim (2010)/scans/cover.jpg",
];

// Where the new folder holds a picture of the old one already.
const EQUAL: &str = "Caribou/Swim (2010)/art/disc.jpg";

// Two songs whose folder goes to another name, with a picture beside them and
// one in a folder below, where a second name of a song lies too.
async fn swim() -> (Shelf, Album) {
    let shelf = Shelf::new().await;
    let artist = shelf.artist("Caribou").await;
    let album = shelf.album(artist, "Swim", 2010).await;
    shelf
        .song(&album, 1, "Odessa", "Caribou/Swim/01.flac")
        .await;
    shelf.song(&album, 2, "Sun", "Caribou/Swim/02.flac").await;
    shelf.file("Caribou/Swim/art/disc.jpg", b"disc");
    shelf.file(EQUAL, b"disc");
    shelf.file("Caribou/Swim/back.jpg", b"back");
    shelf.file("Caribou/Swim/scans/cover.jpg", b"cover");
    std::fs::hard_link(
        shelf.path("Caribou/Swim/02.flac"),
        shelf.path("Caribou/Swim/scans/second.flac"),
    )
    .expect("a second name");
    (shelf, album)
}

async fn moves(shelf: &Shelf, album: &Album) -> AlbumMoves {
    match Planned::read(&shelf.storage, &shelf.folders().await, album)
        .await
        .expect("the plan")
        .plan
    {
        Plan::Moves(moves) => moves,
        _other => panic!("the album has moves"),
    }
}

// What the roots works on step by step in the library `swim` makes, each path
// once, and how many steps come before the first the album is on record for.
struct Trace {
    steps: Vec<PathBuf>,
    recorded_at: usize,
}

impl Trace {
    async fn read() -> Self {
        let (shelf, album) = swim().await;
        let (moves, open) = (moves(&shelf, &album).await, shelf.folders().await);
        let steps = cut::trace_of(relocate(
            &shelf.storage,
            open.library(),
            &moves.first(),
            at(9_000),
        ))
        .await
        .iter()
        .map(|path| match path.strip_prefix(&shelf.root) {
            Ok(below) => below.to_path_buf(),
            Err(_outside) => PathBuf::from("the database"),
        })
        .collect();
        Self {
            steps,
            recorded_at: Self::steps_before_the_record().await,
        }
    }

    async fn steps_before_the_record() -> usize {
        let mut steps = 0;
        loop {
            let (shelf, album) = swim().await;
            let before = shelf.rows().await;
            let (moves, open) = (moves(&shelf, &album).await, shelf.folders().await);
            cut::after(
                steps,
                relocate(&shelf.storage, open.library(), &moves.first(), at(9_000)),
            )
            .await;
            if before != shelf.rows().await {
                return steps;
            }
            steps += 1;
        }
    }

    // Each path worked on before the record, once.
    fn before_the_record(&self) -> Vec<&str> {
        let mut told = BTreeSet::new();
        self.steps[..self.recorded_at]
            .iter()
            .filter(|path| told.insert(*path))
            .map(|path| path.to_str().expect("a plain name"))
            .collect()
    }
}

#[tokio::test]
async fn every_new_name_is_kept_before_the_record() {
    let trace = Trace::read().await;

    assert_eq!(
        [
            &NEW_NAMES[..],
            &[
                "Caribou/Swim (2010)",
                "Caribou",
                "",
                "Caribou/Swim (2010)/art",
                "Caribou/Swim (2010)/scans",
            ],
        ]
        .concat(),
        trace.before_the_record(),
    );
}

#[tokio::test]
async fn no_old_name_goes_before_the_record_is_kept_nor_is_forgotten_before_its_going_is() {
    let trace = Trace::read().await;
    let mut gone = Vec::new();
    for steps in trace.recorded_at..=trace.steps.len() {
        let (shelf, album) = swim().await;
        let (moves, open) = (moves(&shelf, &album).await, shelf.folders().await);
        cut::after(
            steps,
            relocate(&shelf.storage, open.library(), &moves.first(), at(9_000)),
        )
        .await;
        let done = &trace.steps[..steps];
        let standing = OLD_NAMES.iter().filter(|name| shelf.path(name).exists());
        let standing = standing.count();
        if done.iter().all(|path| path != Path::new("the database")) {
            assert_eq!(OLD_NAMES.len(), standing, "{done:?}");
        }
        let to_go = shelf.storage.left_names().of_album(album.id).await;
        let to_go = to_go.expect("the names").len();
        assert_eq!(
            if steps < trace.steps.len() {
                OLD_NAMES.len()
            } else {
                0
            },
            to_go,
            "{done:?}",
        );
        gone.push(OLD_NAMES.len().strict_sub(standing));
    }

    assert!(gone.is_sorted(), "{gone:?}: no name comes back");
    assert_eq!(
        Some(Path::new("Caribou")),
        trace.steps.last().map(PathBuf::as_path),
        "the folder the album's old one went from is kept last",
    );
}

#[tokio::test]
async fn old_names_a_power_cut_brings_back_go_again() {
    let steps = Trace::read().await.steps.len();
    let (shelf, album) = swim().await;
    let (moves, open) = (moves(&shelf, &album).await, shelf.folders().await);
    // The disk refuses to keep that the old names went.
    cut::failing(
        steps.strict_sub(1),
        relocate(&shelf.storage, open.library(), &moves.first(), at(9_000)),
    )
    .await
    .expect("the album is moved");
    assert_eq!(
        named(&[&NEW_NAMES[..], &[EQUAL]].concat()),
        shelf.names(),
        "every old name went",
    );
    for (old, new) in [
        (OLD_NAMES[0], NEW_NAMES[0]),
        (OLD_NAMES[3], NEW_NAMES[2]),
        (OLD_NAMES[5], NEW_NAMES[1]),
    ] {
        let old = shelf.path(old);
        std::fs::create_dir_all(old.parent().expect("a folder")).expect("mkdir");
        std::fs::hard_link(shelf.path(new), old).expect("it is back");
    }

    assert_eq!(
        TidiedAlbum {
            leftovers: 3,
            ..IN_PLACE
        },
        shelf.tidy(&album).await,
    );

    assert_eq!(end_of_a_whole_turn().await, shelf.state().await);
    let again = cut::trace_of(finish(&shelf.storage, open.library(), album.id)).await;
    assert_eq!(Vec::<PathBuf>::new(), again, "nothing is left to go");
}

#[tokio::test]
async fn old_names_a_power_cut_forgot_were_gone_are_only_forgotten_again() {
    let steps = Trace::read().await.steps.len();
    let (shelf, album) = swim().await;
    let (moves, open) = (moves(&shelf, &album).await, shelf.folders().await);
    cut::after(
        steps.strict_sub(1),
        relocate(&shelf.storage, open.library(), &moves.first(), at(9_000)),
    )
    .await;
    let before = shelf.state().await;
    assert_eq!(end_of_a_whole_turn().await, before, "every old name went");

    assert_eq!(IN_PLACE, shelf.tidy(&album).await);

    assert_eq!(before, shelf.state().await);
    let left = shelf.storage.left_names().albums().await;
    assert_eq!(Vec::<i64>::new(), left.expect("the names"));
}

#[tokio::test]
async fn a_folder_the_disk_does_not_keep_leaves_the_album_as_it_was() {
    let folders = [
        ("Caribou/Swim (2010)", "01 - Odessa.flac"),
        ("Caribou", "01 - Odessa.flac"),
        ("", "01 - Odessa.flac"),
        ("Caribou/Swim (2010)/art", "art/disc.jpg"),
        ("Caribou/Swim (2010)/scans", "scans/cover.jpg"),
    ];
    let steps = Trace::read().await.steps;
    for (folder, name) in folders {
        let step = steps
            .iter()
            .position(|path| path == Path::new(folder))
            .unwrap_or_else(|| panic!("{folder:?} is kept: {steps:?}"));
        let (shelf, album) = swim().await;
        let (before, open) = (shelf.state().await, shelf.folders().await);
        let moves = moves(&shelf, &album).await;

        let refused = cut::failing(step, carry_out(&shelf.storage, &open, &moves, at(9_000)))
            .await
            .expect("no write fails");

        assert_eq!(
            Tidied::Stays(Staying {
                folder: shelf.path("Caribou/Swim"),
                reason: StayReason::LinkRefused(name.to_owned()),
            }),
            refused,
            "{folder:?} is not kept",
        );
        assert_eq!(before, shelf.state().await, "{folder:?} is not kept");
        assert_eq!(moved(2, 3), shelf.tidy(&album).await, "the next turn");
    }
}

// The database's WAL under another name, and in its place a device no sync of
// succeeds: SQLite goes on with the file it has open.
struct UnkeptDatabase {
    wal: PathBuf,
    aside: PathBuf,
}

impl UnkeptDatabase {
    fn of(shelf: &Shelf) -> Self {
        let wal = shelf.storage.data_dir().join(format!("{DB_FILE_NAME}-wal"));
        let aside = wal.with_extension("aside");
        std::fs::rename(&wal, &aside).expect("the WAL goes aside");
        std::os::unix::fs::symlink("/dev/null", &wal).expect("a symlink");
        Self { wal, aside }
    }

    fn mend(self) {
        std::fs::rename(self.aside, self.wal).expect("the WAL is back");
    }
}

async fn end_of_a_whole_turn() -> State {
    let (shelf, album) = swim().await;
    shelf.tidy(&album).await;
    shelf.state().await
}

#[tokio::test]
async fn a_record_the_disk_does_not_keep_lets_no_old_name_go_until_the_next_turn() {
    let (shelf, album) = swim().await;
    let (audio, before) = (shelf.audio().await, shelf.names());
    let moves = moves(&shelf, &album).await;
    let open = shelf.folders().await;
    let unkept = UnkeptDatabase::of(&shelf);

    relocate(&shelf.storage, open.library(), &moves.first(), at(9_000))
        .await
        .expect("the album is moved");
    let finished = finish(&shelf.storage, open.library(), album.id).await;
    unkept.mend();

    assert_eq!(0, finished.expect("storage answers"));
    assert_eq!(audio, shelf.audio().await);
    assert_eq!(NEW_NAMES[..2], shelf.recorded(&album).await);
    assert_eq!(named(&[&OLD_NAMES[..], &[EQUAL]].concat()), before);
    assert_eq!(
        before
            .union(&named(&NEW_NAMES))
            .cloned()
            .collect::<BTreeSet<_>>(),
        shelf.names(),
        "every old name stands beside its new one",
    );
    assert_eq!(
        TidiedAlbum {
            leftovers: 6,
            ..IN_PLACE
        },
        shelf.tidy(&album).await,
    );
    assert_eq!(end_of_a_whole_turn().await, shelf.state().await);
}

#[tokio::test]
async fn the_record_is_kept_once_before_the_old_names_a_stop_left_go() {
    let (shelf, album) = swim().await;
    let recorded_at = Trace::steps_before_the_record().await;
    let whole = moves(&shelf, &album).await;
    let open = shelf.folders().await;
    let stopped = cut::after(
        recorded_at,
        relocate(&shelf.storage, open.library(), &whole.first(), at(9_000)),
    )
    .await;
    assert!(stopped.is_none(), "the move is stopped before its end");

    let finishing = cut::trace_of(finish(&shelf.storage, open.library(), album.id)).await;
    let again = cut::trace_of(finish(&shelf.storage, open.library(), album.id)).await;

    let kept = |steps: &[PathBuf]| -> Vec<usize> {
        steps
            .iter()
            .enumerate()
            .filter(|(_, path)| path.as_path() == shelf.storage.data_dir())
            .map(|(step, _)| step)
            .collect()
    };
    // Each of the names is looked at once before.
    assert_eq!(vec![OLD_NAMES.len()], kept(&finishing), "{finishing:?}");
    assert_eq!(Vec::<PathBuf>::new(), again, "nothing is left to go");
    assert_eq!(end_of_a_whole_turn().await, shelf.state().await);
}
