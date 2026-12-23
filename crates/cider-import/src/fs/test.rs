use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{
    EmptiedFolder, FileOpError, MAX_PATH_BYTES, exists, identity, link_aside, move_subtitles,
    path_within_limit, prune_emptied_folders,
};

pub fn write(path: &std::path::Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, contents).expect("write fixture");
}

// A `spawn_blocking` closure inherits neither the caller's subscriber nor its span, so "the warning landed" and "the warning landed *from the blocking pool*" are different claims.
#[derive(Clone, Default)]
pub struct EventRecorder {
    events: std::sync::Arc<std::sync::Mutex<Vec<Recorded>>>,
}

struct Recorded {
    level: tracing::Level,
    message: String,
    thread: std::thread::ThreadId,
}

impl EventRecorder {
    pub fn warnings(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("recorder lock")
            .iter()
            .filter(|recorded| recorded.level == tracing::Level::WARN)
            .map(|recorded| recorded.message.clone())
            .collect()
    }

    fn emitted_off_thread(&self, caller: std::thread::ThreadId) -> bool {
        self.events
            .lock()
            .expect("recorder lock")
            .iter()
            .any(|recorded| recorded.thread != caller)
    }
}

struct MessageVisitor {
    message: String,
}

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        }
    }
}

impl tracing::Subscriber for EventRecorder {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = MessageVisitor {
            message: String::new(),
        };
        event.record(&mut visitor);
        self.events.lock().expect("recorder lock").push(Recorded {
            level: *event.metadata().level(),
            message: visitor.message,
            thread: std::thread::current().id(),
        });
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

// **Serialized, never in the parallel default run.** `set_default` installs a *thread-local* subscriber, but tracing caches callsite interest *globally*.
#[ignore = "installs a thread-local subscriber: tracing's callsite-interest cache is global, so a sibling test hitting the same callsite with no subscriber gets it cached as uninteresting and the event is never emitted. Runs serialized via `cargo xtask test:serial`."]
#[tokio::test]
async fn blocking_work_carries_the_callers_subscriber_onto_the_pool() {
    let recorder = EventRecorder::default();
    let caller = std::thread::current().id();

    let (warnings, emitted_off_thread) = {
        let _subscriber = tracing::subscriber::set_default(recorder.clone());

        super::blocking(std::path::Path::new("/probe"), || {
            tracing::warn!("cross-device link (EXDEV): emitted from the blocking pool");
            Ok::<(), FileOpError>(())
        })
        .await
        .expect("the blocking task completes");

        (recorder.warnings(), recorder.emitted_off_thread(caller))
    };

    assert!(
        warnings.iter().any(|message| message.contains("EXDEV")),
        "a WARN emitted inside a blocking closure must reach the caller's \
             subscriber, got {warnings:?}",
    );
    assert!(
        emitted_off_thread,
        "the WARN must arrive from a blocking-pool thread, not the caller's — \
             a same-thread event would mean the filesystem work never left the runtime",
    );
}

// A panic inside a blocking closure cannot be re-raised (the workspace denies `panic`), so it surfaces as a typed error the import step is abandoned on, rather than an unwind or an endlessly-retried `WARN`.
#[tokio::test]
async fn a_panicking_blocking_task_is_a_typed_task_error() {
    let result: Result<(), FileOpError> =
        super::blocking(std::path::Path::new("/lib/corrupt.mkv"), || {
            panic!("boom");
        })
        .await;

    let err = result.expect_err("a panicked task cannot produce a value");
    assert!(
        matches!(&err, FileOpError::Task { path } if path == "/lib/corrupt.mkv"),
        "a panicked blocking task is a typed Task error naming its path, got {err:?}",
    );
}

#[tokio::test]
async fn a_name_aside_already_linking_the_file_is_taken_and_another_file_s_is_not() {
    let root = TempDir::new().expect("root");
    let path = root.path().join("01 - Song.flac");
    write(&path, b"audio");
    let first = link_aside(roots(&[&root]), path.clone())
        .await
        .expect("the first link");
    let again = link_aside(roots(&[&root]), path.clone())
        .await
        .expect("the same link again");
    fs::remove_file(&first).expect("the name aside goes");
    write(&first, b"another file");
    let beside = link_aside(roots(&[&root]), path.clone())
        .await
        .expect("a counted link");

    assert_eq!(
        (
            root.path().join("01 - Song.flac.set-aside"),
            root.path().join("01 - Song.flac.set-aside"),
            root.path().join("01 - Song (1).flac.set-aside"),
            b"another file".to_vec(),
        ),
        (
            first.clone(),
            again,
            beside,
            fs::read(&first).expect("the name another file holds"),
        ),
        "a name aside that already links the file is its name aside; one another file \
             holds is left to it",
    );
}

pub fn roots(dirs: &[&TempDir]) -> Vec<PathBuf> {
    dirs.iter().map(|dir| dir.path().to_path_buf()).collect()
}

pub fn outside_path(err: FileOpError) -> String {
    match err {
        FileOpError::OutsideLibrary { path } => path,
        other => panic!("expected a refusal outside the library, got {other:?}"),
    }
}

// The broken symlink is the case that separates the two readings: `exists` follows the link, the `stat(2)` fails with `ENOENT`, and the answer is still `false`.
#[tokio::test]
async fn exists_reads_a_stat_failure_as_false_never_an_error() {
    let dir = TempDir::new().expect("tempdir");
    let present = dir.path().join("lib/Movie.mkv");
    write(&present, b"bytes");
    let absent = dir.path().join("lib/Gone.mkv");
    let dangling = dir.path().join("lib/Dangling.mkv");
    std::os::unix::fs::symlink(&absent, &dangling).expect("symlink to a missing target");

    assert!(
        exists(&present)
            .await
            .expect("a live stat is never an error"),
        "a file that is there exists",
    );
    assert!(
        !exists(&absent)
            .await
            .expect("a missing path is not an error"),
        "a path that was never created does not exist",
    );
    assert!(
        !exists(&dangling)
            .await
            .expect("a broken symlink is a stat FAILURE, and must not surface as an error"),
        "a broken symlink reads as absent, mirroring `Path::exists`",
    );
}

// A root test process reads a 0o000 folder, so no walk can be driven into EACCES here.
#[test]
fn an_io_error_maps_to_the_variant_naming_its_cause() {
    let path = Path::new("/library/Album/01 - A.flac");

    let mapped = [
        FileOpError::from_io(path, io::Error::from(io::ErrorKind::PermissionDenied)),
        FileOpError::from_io(path, io::Error::from_raw_os_error(28)),
        FileOpError::from_io(path, io::Error::from(io::ErrorKind::NotFound)),
    ];

    assert!(
        matches!(
            &mapped,
            [
                FileOpError::PermissionDenied { path: denied },
                FileOpError::NoSpace { path: full },
                FileOpError::Io { path: other, source },
            ] if [denied, full, other].iter().all(|named| *named == "/library/Album/01 - A.flac")
                && source.kind() == io::ErrorKind::NotFound
        ),
        "permission denied and ENOSPC name their cause, any other error stays Io with its \
             source: {mapped:?}",
    );
}

#[test]
fn path_limit_guard() {
    let ok = PathBuf::from("/lib/Movie.mkv");
    assert!(path_within_limit(&ok));
    let huge = PathBuf::from(format!("/lib/{}", "x".repeat(MAX_PATH_BYTES)));
    assert!(!path_within_limit(&huge));
}

#[tokio::test]
async fn a_hardlink_shares_its_identity_and_counts_as_shared() {
    let root = TempDir::new().expect("root");
    let first = root.path().join("first.flac");
    let second = root.path().join("second.flac");
    let alone = root.path().join("alone.flac");
    write(&first, b"audio");
    write(&alone, b"audio");
    fs::hard_link(&first, &second).expect("link");
    let id = |path: PathBuf| async move { identity(&path).await.expect("stat").expect("file") };
    let (first_id, second_id, alone_id) = (id(first).await, id(second).await, id(alone).await);

    assert_eq!(
        (true, true, false, false, None),
        (
            first_id.same_inode(second_id),
            first_id.is_shared(),
            first_id.same_inode(alone_id),
            alone_id.is_shared(),
            identity(&root.path().join("missing")).await.expect("stat"),
        ),
        "two names of one inode share it; a lone file and a missing name do not",
    );
}

#[tokio::test]
async fn a_folder_left_with_art_and_a_cue_is_removed() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album (2003)");
    let emptied = root.path().join("Artist/Album (2003) [copy]");
    write(&home.join("01 - Song.flac"), b"audio");
    write(&home.join("cover.jpg"), b"art");
    write(&emptied.join("cover.jpg"), b"art");
    write(&emptied.join("album.cue"), b"cue sheet");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (false, b"cue sheet".to_vec(), b"art".to_vec()),
        (
            emptied.exists(),
            fs::read(home.join("album.cue")).expect("the cue moved home"),
            fs::read(home.join("cover.jpg")).expect("home keeps its art"),
        ),
        "the copy of the art is deleted, the cue moves home, the folder goes",
    );
}

#[tokio::test]
async fn a_subtitle_follows_its_video_unless_its_new_name_holds_another_file() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("copy/Heat.1995.mkv");
    let to = root.path().join("Heat (1995)/Heat (1995).mkv");
    write(&to, b"video");
    write(&from.with_extension("en.srt"), b"english");
    write(&from.with_extension("fr.srt"), b"same");
    write(&to.with_extension("fr.srt"), b"same");
    write(&from.with_extension("de.srt"), b"german");
    write(&to.with_extension("de.srt"), b"another");
    fs::create_dir_all(from.with_extension("es.srt")).expect("a folder named like one");

    let settled = move_subtitles(roots(&[&root]), from.clone(), to.clone())
        .await
        .expect("the subtitles settle");

    assert_eq!(
        (false, b"english".to_vec(), false, true, true),
        (
            settled,
            fs::read(to.with_extension("en.srt")).expect("the subtitle moved"),
            from.with_extension("fr.srt").exists(),
            from.with_extension("de.srt").exists(),
            from.with_extension("es.srt").is_dir(),
        ),
        "a free name takes the subtitle, an identical one deletes it, another file keeps \
             it where it is, and a folder is no subtitle",
    );
}

#[tokio::test]
async fn a_subtitle_named_outside_every_root_is_refused() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let from = root.path().join("copy/Heat.1995.mkv");
    let to = outside.path().join("Heat (1995)/Heat (1995).mkv");
    write(&to, b"video");
    write(&from.with_extension("en.srt"), b"english");

    let refused = move_subtitles(roots(&[&root]), from.clone(), to)
        .await
        .expect_err("the destination lies outside every root");

    assert_eq!(
        (true, true),
        (
            matches!(refused, FileOpError::OutsideLibrary { .. }),
            from.with_extension("en.srt").exists(),
        ),
        "an OutsideLibrary refusal, with the subtitle still where it lay",
    );
}

#[tokio::test]
async fn a_folder_holding_an_ape_file_is_kept() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album");
    let emptied = root.path().join("Artist/Album [APE]");
    fs::create_dir_all(&home).expect("home");
    write(&emptied.join("01 - Song.ape"), b"monkey's audio");
    write(&emptied.join("notes.txt"), b"notes");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (true, true, false),
        (
            emptied.join("01 - Song.ape").exists(),
            emptied.join("notes.txt").exists(),
            home.join("notes.txt").exists(),
        ),
        "media cider does not import keeps its folder, and nothing in it moves",
    );
}

#[tokio::test]
async fn a_leftover_whose_name_home_holds_with_other_bytes_keeps_the_folder() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album");
    let emptied = root.path().join("Artist/Album [Deluxe]");
    write(&home.join("cover.jpg"), b"standard art");
    write(&emptied.join("cover.jpg"), b"deluxe art");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (b"deluxe art".to_vec(), b"standard art".to_vec()),
        (
            fs::read(emptied.join("cover.jpg")).expect("kept"),
            fs::read(home.join("cover.jpg")).expect("home's own"),
        ),
        "a different file under a taken name is never deleted or moved",
    );
}

#[tokio::test]
async fn a_plexmatch_keeps_its_folder() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Show");
    let emptied = root.path().join("Show (copy)");
    fs::create_dir_all(&home).expect("home");
    write(&emptied.join(".plexmatch"), b"tvdbid: 1");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(emptied.clone(), emptied.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (true, false),
        (
            emptied.join(".plexmatch").exists(),
            home.join(".plexmatch").exists()
        ),
        "Plex's match hint stays where it was",
    );
}

#[tokio::test]
async fn pruning_walks_up_to_the_title_folder_and_no_further() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Artist/Album");
    let title = root.path().join("Artist/Album [2CD]");
    let disc = title.join("CD1");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&disc).expect("disc folder");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(disc.clone(), title.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (false, false, true),
        (
            disc.exists(),
            title.exists(),
            root.path().join("Artist").exists()
        ),
        "the disc folder and its title folder go, the artist folder stays",
    );
}

#[tokio::test]
async fn pruning_stops_below_the_root() {
    let root = TempDir::new().expect("root");
    let home = root.path().join("Movie (2001)");
    fs::create_dir_all(&home).expect("home");
    let top = root.path().to_path_buf();

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(top.clone(), top.clone())],
    )
    .await
    .expect("the prune runs");

    assert!(top.exists(), "a root folder is never removed, empty or not");
}

#[tokio::test]
async fn pruning_never_follows_a_symlinked_folder() {
    let root = TempDir::new().expect("root");
    let elsewhere = TempDir::new().expect("elsewhere");
    let home = root.path().join("Artist/Album");
    let linked = root.path().join("Artist/Linked");
    fs::create_dir_all(&home).expect("home");
    write(&elsewhere.path().join("notes.txt"), b"not the library's");
    std::os::unix::fs::symlink(elsewhere.path(), &linked).expect("symlink");

    prune_emptied_folders(
        roots(&[&root]),
        home.clone(),
        vec![EmptiedFolder::new(linked.clone(), linked.clone())],
    )
    .await
    .expect("the prune runs");

    assert_eq!(
        (true, false),
        (
            elsewhere.path().join("notes.txt").exists(),
            home.join("notes.txt").exists()
        ),
        "a folder that resolves outside the roots is left alone",
    );
}
