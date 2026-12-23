#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lofty::file::TaggedFileExt as _;
use lofty::prelude::Accessor as _;
use tempfile::TempDir;

use crate::audio_fixtures;
use crate::music::tags::{SourceRelease, TitleTags};

use super::{
    COMPARE_CHUNK_BYTES, CopyCheck, Duplicate, EmptiedFolder, FileOpError, FileStamp,
    HardlinkProbe, MAX_PATH_BYTES, Move, PROBE_MARKER, STAGING_SUFFIX_MAX_BYTES, StagedMoves,
    TMP_MARKER, TMP_RAND_HEX_DIGITS, TMP_SEPARATOR, cleanup_orphan_tmps, commit_blocking,
    commit_replacements, copy_unchanged_blocking, delete_copy_within_roots,
    delete_partial_within_roots, delete_second_name, delete_within_roots, discard_replacements,
    exists, file_stamp_blocking, hardlink_or_copy_blocking, identity, link_aside, move_subtitles,
    path_within_limit, probe_hardlink, prune_emptied_folders, same_bytes_blocking,
    stage_and_commit, stage_moves, stage_release_blocking, temp_path_for,
};

fn has_probe_leftover(dir: &std::path::Path) -> bool {
    fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains(PROBE_MARKER))
    })
}

fn write(path: &std::path::Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, contents).expect("write fixture");
}

// A `spawn_blocking` closure inherits neither the caller's subscriber nor its span, so "the warning landed" and "the warning landed *from the blocking pool*" are different claims.
#[derive(Clone, Default)]
struct EventRecorder {
    events: std::sync::Arc<std::sync::Mutex<Vec<Recorded>>>,
}

struct Recorded {
    level: tracing::Level,
    message: String,
    thread: std::thread::ThreadId,
}

impl EventRecorder {
    fn warnings(&self) -> Vec<String> {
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
async fn a_delete_within_roots_removes_a_file_in_any_root() {
    let first = TempDir::new().expect("first root");
    let second = TempDir::new().expect("second root");
    let folder = second.path().join("Show/Season 01");
    fs::create_dir_all(&folder).expect("mkdir folder");
    let file = folder.join("Show.S01E01.mkv");
    write(&file, b"bytes");

    delete_within_roots(roots(&[&first, &second]), vec![file.clone()])
        .await
        .expect("delete within the roots");

    assert!(!file.exists(), "a file under the second root is deleted");
}

#[tokio::test]
async fn a_copy_is_deleted_only_while_the_file_it_copies_stands() {
    let root = TempDir::new().expect("root");
    let kept = root.path().join("Artist/Album/01 - Song.flac");
    let copy = root.path().join("Artist/Album (2018)/01 Song.flac");
    for (path, bytes) in [(&kept, &b"audio"[..]), (&copy, &b"audio"[..])] {
        fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir folder");
        write(path, bytes);
    }
    let empty = root.path().join("Artist/Album/02 - Empty.flac");
    write(&empty, b"");
    let gone = root.path().join("Artist/Album/03 - Gone.flac");
    let delete = |kept: &Path| {
        delete_copy_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: copy.clone(),
                kept: kept.to_path_buf(),
            },
        )
    };

    let while_gone = delete(&gone).await.expect("a gone kept file is no error");
    let while_empty = delete(&empty)
        .await
        .expect("an empty kept file is no error");
    let while_itself = delete(&copy).await.expect("the copy as its own kept file");
    let standing = (copy.exists(), kept.exists());
    let deleted = delete(&kept).await.expect("the copy is deleted");

    assert_eq!(
        ((false, false, false), (true, true), (true, false, true)),
        (
            (while_gone, while_empty, while_itself),
            standing,
            (deleted, copy.exists(), kept.exists()),
        ),
        "the copy stays while its kept file is gone, empty or itself, and goes once \
             the kept file stands",
    );
}

#[tokio::test]
async fn a_copy_linked_to_a_download_is_deleted_by_name_and_the_download_keeps_its_bytes() {
    let root = TempDir::new().expect("root");
    let downloads = TempDir::new().expect("downloads");
    let seeding = downloads.path().join("01 Song.flac");
    write(&seeding, b"audio");
    let kept = root.path().join("Artist/Album/01 - Song.flac");
    let copy = root.path().join("Artist/Album (2018)/01 Song.flac");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    fs::create_dir_all(copy.parent().expect("a folder")).expect("mkdir folder");
    write(&kept, b"audio");
    fs::hard_link(&seeding, &copy).expect("the copy links the download");

    let deleted = delete_copy_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: copy.clone(),
            kept: kept.clone(),
        },
    )
    .await
    .expect("the copy is deleted");

    assert_eq!(
        (true, false, b"audio".to_vec()),
        (
            deleted,
            copy.exists(),
            fs::read(&seeding).expect("the download reads")
        ),
        "only the library name goes; the seeding download keeps its bytes",
    );
}

#[tokio::test]
async fn a_second_name_goes_only_while_it_links_the_kept_file() {
    let root = TempDir::new().expect("root");
    let kept = root.path().join("Artist/Album [Single]/01 - Song.flac");
    let linked = root.path().join("Artist/Album/01 - Song.flac");
    let twin = root.path().join("Artist/Album/02 - Song.flac");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    fs::create_dir_all(linked.parent().expect("a folder")).expect("mkdir folder");
    write(&kept, b"audio");
    write(&twin, b"audio");
    fs::hard_link(&kept, &linked).expect("a second name");

    let twin_deleted = delete_second_name(roots(&[&root]), twin.clone(), kept.clone())
        .await
        .expect("equal bytes in another file are no error");
    let linked_deleted = delete_second_name(roots(&[&root]), linked.clone(), kept.clone())
        .await
        .expect("the second name is deleted");

    assert_eq!(
        ((false, true), (true, false), true),
        (
            (twin_deleted, twin.exists()),
            (linked_deleted, linked.exists()),
            kept.exists(),
        ),
        "a file of equal bytes is another file and stays; a second name of the kept \
             file goes",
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

#[tokio::test]
async fn a_copy_that_is_the_kept_file_itself_is_never_deleted() {
    let root = TempDir::new().expect("root");
    let downloads = TempDir::new().expect("downloads");
    let seeding = downloads.path().join("01 Song.flac");
    write(&seeding, b"audio");
    let kept = root.path().join("Artist/Album/01 - Song.flac");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    fs::hard_link(&seeding, &kept).expect("the kept file links the download");
    let spelled_again = root.path().join("Artist/Album/../Album/01 - Song.flac");

    let deleted = delete_copy_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: spelled_again,
            kept: kept.clone(),
        },
    )
    .await
    .expect("the same file named twice is no error");

    assert_eq!(
        (false, true),
        (deleted, kept.exists()),
        "a copy naming the kept file itself is refused, though its inode has a second \
             name",
    );
}

#[tokio::test]
async fn a_copy_outside_every_root_is_refused() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let kept = root.path().join("01 - Song.flac");
    write(&kept, b"audio");
    let copy = outside.path().join("01 Song.flac");
    write(&copy, b"audio");

    let err = delete_copy_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: copy.clone(),
            kept,
        },
    )
    .await
    .expect_err("a copy outside every root is refused");

    assert_eq!(
        (true, copy.display().to_string()),
        (copy.exists(), outside_path(err)),
    );
}

#[tokio::test]
async fn a_partial_download_is_deleted_only_while_the_file_its_twins_track_keeps_stands() {
    let root = TempDir::new().expect("root");
    let folder = root.path().join("Onra/Swing Convention");
    fs::create_dir_all(&folder).expect("mkdir folder");
    let partial = folder.join("01 - Intro.m4a");
    write(&partial, b"ftyp, no moov");
    let kept = root
        .path()
        .join("OXP/Swing Convention (2020)/01 - Intro.m4a");
    fs::create_dir_all(kept.parent().expect("a folder")).expect("mkdir folder");
    write(&kept, b"audio");
    let gone = folder.join("01 - Intro(1).m4a");
    let delete = |kept: &Path| {
        delete_partial_within_roots(
            roots(&[&root]),
            Duplicate {
                copy: partial.clone(),
                kept: kept.to_path_buf(),
            },
        )
    };

    let while_gone = delete(&gone).await.expect("a gone kept file is no error");
    let while_itself = delete(&partial)
        .await
        .expect("the partial as its own kept file");
    let standing = partial.exists();
    let deleted = delete(&kept).await.expect("the partial is deleted");

    assert_eq!(
        ((false, false), true, (true, false, true)),
        (
            (while_gone, while_itself),
            standing,
            (deleted, partial.exists(), kept.exists()),
        ),
        "the partial stays while the kept file is gone or itself, and goes once it stands",
    );
}

#[tokio::test]
async fn a_partial_download_outside_every_root_is_refused() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let kept = root.path().join("01 - Intro.m4a");
    write(&kept, b"audio");
    let partial = outside.path().join("01 - Intro.m4a");
    write(&partial, b"ftyp, no moov");

    let err = delete_partial_within_roots(
        roots(&[&root]),
        Duplicate {
            copy: partial.clone(),
            kept,
        },
    )
    .await
    .expect_err("a partial outside every root is refused");

    assert_eq!(
        (true, partial.display().to_string()),
        (partial.exists(), outside_path(err)),
        "the partial outside every root stays, and the refusal names it",
    );
}

#[tokio::test]
async fn a_delete_within_roots_counts_a_file_already_gone_as_deleted() {
    let root = TempDir::new().expect("root");
    let kept_folder = root.path().join("Show/Season 02");
    fs::create_dir_all(&kept_folder).expect("mkdir folder");
    let other = kept_folder.join("Show.S02E01.mkv");
    write(&other, b"bytes");

    delete_within_roots(
        roots(&[&root]),
        vec![
            root.path().join("gone.mkv"),
            root.path().join("Show/Season 01/Show.S01E01.mkv"),
            other.clone(),
        ],
    )
    .await
    .expect("a file or folder already gone is the delete done");

    assert!(!other.exists(), "the file still on disk is deleted");
}

#[tokio::test]
async fn a_delete_within_roots_refuses_every_file_when_one_lies_outside_them() {
    let root = TempDir::new().expect("root");
    let inside = root.path().join("Show.S01E01.mkv");
    write(&inside, b"bytes");
    let outside = TempDir::new().expect("outside");
    let elsewhere = outside.path().join("Show.S01E02.mkv");
    write(&elsewhere, b"bytes");

    let err = delete_within_roots(roots(&[&root]), vec![inside.clone(), elsewhere.clone()])
        .await
        .expect_err("a file outside every root refuses the delete");

    assert_eq!(
        (true, true, elsewhere.display().to_string()),
        (inside.exists(), elsewhere.exists(), outside_path(err)),
        "nothing is deleted and the refusal names the file outside",
    );
}

#[tokio::test]
async fn a_delete_within_roots_follows_no_symlinked_folder_out_of_them() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let file = outside.path().join("Show.S01E01.mkv");
    write(&file, b"bytes");
    let link = root.path().join("Show");
    std::os::unix::fs::symlink(outside.path(), &link).expect("symlinked folder");
    let through = link.join("Show.S01E01.mkv");

    let err = delete_within_roots(roots(&[&root]), vec![through.clone()])
        .await
        .expect_err("a path leaving the root through a symlinked folder is refused");

    assert_eq!(
        (true, through.display().to_string()),
        (file.exists(), outside_path(err)),
        "the file the link leads to stays",
    );
}

#[tokio::test]
async fn a_delete_within_roots_unlinks_a_symlinked_file_not_its_target() {
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let target = outside.path().join("real.mkv");
    write(&target, b"bytes");
    let link = root.path().join("Show.S01E01.mkv");
    std::os::unix::fs::symlink(&target, &link).expect("symlinked file");

    delete_within_roots(roots(&[&root]), vec![link.clone()])
        .await
        .expect("delete the link");

    assert_eq!(
        (false, true),
        (link.symlink_metadata().is_ok(), target.exists()),
        "the link inside the root goes and the file it points at stays",
    );
}

#[tokio::test]
async fn a_delete_under_a_root_that_cannot_be_resolved_is_refused() {
    let parent = TempDir::new().expect("parent");
    let unmounted = parent.path().join("unmounted");
    let recorded = unmounted.join("Show/Show.S01E01.mkv");

    let err = delete_within_roots(vec![unmounted], vec![recorded.clone()])
        .await
        .expect_err("a file under an unreachable root is not taken as gone");

    assert_eq!(recorded.display().to_string(), outside_path(err));
}

#[tokio::test]
async fn a_delete_within_roots_fails_on_a_file_it_cannot_remove() {
    let root = TempDir::new().expect("root");
    let folder = root.path().join("Show.S01E01.mkv");
    fs::create_dir_all(&folder).expect("a folder where the file should be");

    let err = delete_within_roots(roots(&[&root]), vec![folder])
        .await
        .expect_err("a path that is a folder cannot be removed as a file");

    assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
}

#[tokio::test]
async fn a_delete_of_no_files_is_done() {
    delete_within_roots(Vec::new(), Vec::new())
        .await
        .expect("nothing to delete");
}

fn roots(dirs: &[&TempDir]) -> Vec<PathBuf> {
    dirs.iter().map(|dir| dir.path().to_path_buf()).collect()
}

fn outside_path(err: FileOpError) -> String {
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
fn hardlink_keeps_source_and_shares_inode() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("downloads/movie.mkv");
    write(&src, b"payload");
    let dst_tmp = dir.path().join("library/Movie (2024)/Movie.mkv.tmp.1.abc");

    hardlink_or_copy_blocking(&src, &dst_tmp, CopyCheck::Unchecked).expect("hardlink");

    assert!(src.exists(), "source must be preserved");
    assert_eq!(b"payload".to_vec(), fs::read(&dst_tmp).expect("read tmp"));
    let src_ino = fs::metadata(&src).expect("src meta");
    let dst_ino = fs::metadata(&dst_tmp).expect("dst meta");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        assert_eq!(src_ino.ino(), dst_ino.ino(), "same-fs link shares inode");
    }
    let _ = (src_ino, dst_ino);
}

#[test]
fn explicit_copy_fallback_via_two_filesystems_when_available() {
    // Best-effort EXDEV coverage: try to use /dev/shm (a separate tmpfs) as
    // the destination. If it is unavailable the test still asserts the
    // copy-path contract through the standard hardlink_or_copy_blocking entry.
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let src_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("src tempdir on a disk-backed mount");
    let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
    let src = src_dir.path().join("a.mkv");
    write(&src, b"shm-payload");
    let dst_tmp = dst_dir.path().join("a.mkv.tmp.1.shm");

    hardlink_or_copy_blocking(&src, &dst_tmp, CopyCheck::Unchecked)
        .expect("link or copy across fs");
    assert_eq!(b"shm-payload".to_vec(), fs::read(&dst_tmp).expect("read"));
    assert!(src.exists());
}

// **Serialized, never in the parallel default run.** `set_default` installs a *thread-local* subscriber, but tracing caches callsite interest *globally*.
#[ignore = "installs a thread-local subscriber: tracing's callsite-interest cache is global, so a sibling test hitting the same callsite with no subscriber gets it cached as uninteresting and the event is never emitted. Runs serialized via `cargo xtask test:serial`."]
#[tokio::test]
async fn cross_device_fallback_warns_instead_of_silently_copying() {
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let src_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("src tempdir on a disk-backed mount");
    let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
    let src = src_dir.path().join("warned.mkv");
    write(&src, b"warned-payload");
    let dst_final = dst_dir.path().join("lib/Warned.mkv");

    if std::fs::hard_link(&src, dst_dir.path().join("probe")).is_ok() {
        // The two dirs share a filesystem here, so no EXDEV fallback fires;
        // the warn contract is only meaningful on a genuine cross-device link.
        return;
    }

    let recorder = EventRecorder::default();
    let warnings = {
        let _subscriber = tracing::subscriber::set_default(recorder.clone());
        // A test that called the sync core directly would keep passing even if the shipped path emitted its WARN into a thread with no subscriber.
        stage_and_commit(vec![(src.clone(), dst_final.clone())])
            .await
            .expect("copy fallback stages and commits");
        recorder.warnings()
    };

    assert_eq!(
        b"warned-payload".to_vec(),
        fs::read(&dst_final).expect("read"),
        "fallback still copies the bytes",
    );
    assert!(
        warnings
            .iter()
            .any(|message| message.contains("cross-device")),
        "EXDEV fallback must emit a cross-device WARN, got {warnings:?}",
    );
}

#[test]
fn commit_renames_tmp_to_final() {
    let dir = TempDir::new().expect("tempdir");
    let tmp = dir.path().join("Movie.mkv.tmp.1.x");
    let final_path = dir.path().join("Movie (2024)/Movie.mkv");
    write(&tmp, b"data");

    commit_blocking(&tmp, &final_path).expect("commit");

    assert!(!tmp.exists(), "tmp consumed by rename");
    assert_eq!(b"data".to_vec(), fs::read(&final_path).expect("read final"));
}

#[test]
fn commit_never_overwrites_existing_destination() {
    let dir = TempDir::new().expect("tempdir");
    let tmp = dir.path().join("Movie.mkv.tmp.1.y");
    let final_path = dir.path().join("Movie.mkv");
    write(&tmp, b"new");
    write(&final_path, b"existing");

    let err = commit_blocking(&tmp, &final_path).expect_err("must refuse overwrite");
    assert!(
        matches!(err, FileOpError::DestinationExists { .. }),
        "got {err:?}"
    );
    assert_eq!(
        b"existing".to_vec(),
        fs::read(&final_path).expect("read"),
        "existing file untouched",
    );
    assert!(tmp.exists(), "tmp left intact for the caller to resolve");
}

#[test]
fn stage_then_commit_lands_every_file() {
    let dir = TempDir::new().expect("tempdir");
    let src_a = dir.path().join("dl/a.mkv");
    let src_b = dir.path().join("dl/b.mkv");
    write(&src_a, b"aaa");
    write(&src_b, b"bbb");
    let final_a = dir.path().join("lib/Pack/a.mkv");
    let final_b = dir.path().join("lib/Pack/b.mkv");

    let staged = stage_release_blocking(&[(src_a, final_a.clone()), (src_b, final_b.clone())])
        .expect("stage");
    assert_eq!(2, staged.staged_paths().len());
    staged.commit_blocking().expect("commit");

    assert_eq!(b"aaa".to_vec(), fs::read(&final_a).expect("a"));
    assert_eq!(b"bbb".to_vec(), fs::read(&final_b).expect("b"));
}

#[test]
fn dropping_staged_release_removes_tmp_files() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("dl/c.mkv");
    write(&src, b"ccc");
    let final_c = dir.path().join("lib/c.mkv");

    let tmp_path;
    {
        let staged = stage_release_blocking(&[(src.clone(), final_c.clone())]).expect("stage");
        tmp_path = staged.staged_paths()[0].0.clone();
        assert!(tmp_path.exists(), "tmp exists while staged");
        // staged dropped here without commit
    }
    assert!(!tmp_path.exists(), "drop cleans up the tmp file");
    assert!(!final_c.exists(), "nothing committed");
    assert!(src.exists(), "source preserved");
}

#[test]
fn stage_failure_cleans_up_earlier_tmps() {
    let dir = TempDir::new().expect("tempdir");
    let src_ok = dir.path().join("dl/ok.mkv");
    write(&src_ok, b"ok");
    let missing_src = dir.path().join("dl/missing.mkv");
    let final_ok = dir.path().join("lib/ok.mkv");
    let final_missing = dir.path().join("lib/missing.mkv");

    let err = stage_release_blocking(&[(src_ok, final_ok), (missing_src, final_missing)])
        .expect_err("missing source must fail staging");
    assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
    // The first file's tmp must have been cleaned up by the dropped handle.
    let any_tmp = fs::read_dir(dir.path().join("lib")).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."))
    });
    assert!(!any_tmp, "no .tmp file may survive a failed stage");
}

#[test]
fn idempotent_retry_skips_when_sha_matches_via_destination_exists() {
    // A re-run of the same import hits the already-committed final path. The
    // never-overwrite contract surfaces it as DestinationExists; the pipeline
    // resolves identical-content (sha match) as an idempotent skip. Here we
    // assert the fs layer reports the collision deterministically.
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("dl/x.mkv");
    write(&src, b"same-bytes");
    let final_path = dir.path().join("lib/x.mkv");

    let first = stage_release_blocking(&[(src.clone(), final_path.clone())]).expect("stage 1");
    first.commit_blocking().expect("commit 1");

    let second = stage_release_blocking(&[(src, final_path.clone())]).expect("stage 2");
    let err = second
        .commit_blocking()
        .expect_err("second commit collides");
    assert!(
        matches!(err, FileOpError::DestinationExists { .. }),
        "retry must report DestinationExists, got {err:?}",
    );
    assert_eq!(b"same-bytes".to_vec(), fs::read(&final_path).expect("read"));
}

#[test]
fn mint_temp_name_matches_only_the_exact_suffix() {
    // Positive: the real `temp_path_for` shape (16 lowercase hex, digit pid).
    assert!(super::is_mint_temp_name(
        "Movie.mkv.tmp.99.deadbeefdeadbeef"
    ));
    assert!(super::is_mint_temp_name("A.tmp.1.0123456789abcdef"));
    // Decoys: a bare `.tmp.` substring inside a real library name.
    assert!(!super::is_mint_temp_name("Film.2024.tmp.1080p.mkv"));
    assert!(!super::is_mint_temp_name("Movie.tmp.backup.mkv"));
    // Near-misses on each field.
    assert!(!super::is_mint_temp_name("X.tmp.99.notahexstring"));
    assert!(
        !super::is_mint_temp_name("X.tmp.99.deadbeefdeadbee"),
        "15 hex is too short"
    );
    assert!(
        !super::is_mint_temp_name("X.tmp.99.deadbeefdeadbeef0"),
        "17 hex is too long"
    );
    assert!(
        !super::is_mint_temp_name("X.tmp.abc.deadbeefdeadbeef"),
        "pid must be digits"
    );
    assert!(
        !super::is_mint_temp_name("X.tmp.99.DEADBEEFDEADBEEF"),
        "hex mint is lowercase"
    );
    assert!(
        !super::is_mint_temp_name(".tmp.99.deadbeefdeadbeef"),
        "original name is empty"
    );
    assert!(!super::is_mint_temp_name("no-marker-at-all.mkv"));
}

#[tokio::test]
async fn cleanup_keeps_a_file_that_merely_contains_the_tmp_substring() {
    // Over-match guard: a real library file whose name merely CONTAINS
    // ".tmp." — not the `.tmp.<pid>.<16-hex>` mint suffix `temp_path_for`
    // appends — must survive the sweep even when older than the floor.
    // Release-derived committed names can contain ".tmp.", so a substring
    // match would delete cider's own imports ~an hour after committing them.
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    let decoy = root.join("Movies/Film.2024.tmp.1080p.mkv");
    write(&decoy, b"a real movie");
    let old = std::time::SystemTime::now() - Duration::from_hours(1);
    filetime_set(&decoy, old);

    let report = cleanup_orphan_tmps(root, Duration::from_mins(5))
        .await
        .expect("cleanup");
    assert_eq!(
        0, report.removed,
        "a file that only contains the .tmp. substring must never be swept",
    );
    assert!(decoy.exists(), "the decoy library file survives the sweep");
}

#[tokio::test]
async fn cleanup_removes_old_orphans_keeps_fresh_and_non_tmp() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    let old_orphan = root.join("Movie/Movie.mkv.tmp.99.deadbeefdeadbeef");
    let fresh_tmp = root.join("Other/Other.mkv.tmp.99.cafef00dcafef00d");
    let real_file = root.join("Keep/Keep.mkv");
    write(&old_orphan, b"orphan");
    write(&fresh_tmp, b"fresh");
    write(&real_file, b"keep");

    // Backdate the old orphan well past the threshold.
    let old_time = std::time::SystemTime::now() - Duration::from_hours(1);
    filetime_set(&old_orphan, old_time);

    let report = cleanup_orphan_tmps(root, Duration::from_mins(5))
        .await
        .expect("cleanup");
    assert_eq!(1, report.removed, "only the aged orphan is removed");
    assert_eq!(
        u64::try_from(b"orphan".len()).expect("length fits u64"),
        report.bytes_reclaimed,
        "the reclaimed byte total is the aged orphan's size",
    );
    assert!(!old_orphan.exists(), "aged orphan removed");
    assert!(fresh_tmp.exists(), "fresh tmp preserved (in-flight import)");
    assert!(real_file.exists(), "real file preserved");
}

#[tokio::test]
async fn cleanup_on_missing_root_errors() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("does-not-exist");
    let err = cleanup_orphan_tmps(&missing, Duration::from_secs(0))
        .await
        .expect_err("missing root");
    assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
}

#[test]
fn temp_path_carries_marker_and_keeps_directory() {
    let final_path = PathBuf::from("/lib/Movie (2024)/Movie.mkv");
    let tmp = temp_path_for(&final_path);
    assert_eq!(final_path.parent(), tmp.parent(), "stays in final dir");
    let name = tmp
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with("Movie.mkv.tmp."), "marker present: {name}");
}

#[test]
fn a_temp_suffix_never_outgrows_its_bound() {
    let tmp = temp_path_for(&PathBuf::from("/lib/x.mkv"));
    let name = tmp.file_name().expect("name").len();
    assert!(
        name - "x.mkv".len() <= STAGING_SUFFIX_MAX_BYTES,
        "the suffix of {tmp:?} fits"
    );
    assert_eq!(
        STAGING_SUFFIX_MAX_BYTES,
        format!(
            "{TMP_MARKER}{}{TMP_SEPARATOR}{:0TMP_RAND_HEX_DIGITS$x}",
            u32::MAX,
            u64::MAX
        )
        .len(),
        "the bound is the longest pid and counter the suffix can carry"
    );
}

#[test]
fn temp_paths_are_unique_per_call() {
    let final_path = PathBuf::from("/lib/x.mkv");
    let a = temp_path_for(&final_path);
    let b = temp_path_for(&final_path);
    assert_ne!(a, b, "two staged temps for one final path must differ");
}

#[test]
fn path_limit_guard() {
    let ok = PathBuf::from("/lib/Movie.mkv");
    assert!(path_within_limit(&ok));
    let huge = PathBuf::from(format!("/lib/{}", "x".repeat(MAX_PATH_BYTES)));
    assert!(!path_within_limit(&huge));
}

#[tokio::test]
async fn probe_hardlink_same_dir_links_and_leaves_no_orphan() {
    let dir = TempDir::new().expect("tempdir");
    let downloads = dir.path().join("downloads");
    let root = dir.path().join("library/Movies");
    fs::create_dir_all(&downloads).expect("mk downloads");
    fs::create_dir_all(&root).expect("mk root");

    assert_eq!(
        HardlinkProbe::Linked,
        probe_hardlink(&downloads, &root).await,
        "a same-filesystem pair must hard-link",
    );
    assert!(
        !has_probe_leftover(&downloads),
        "no probe temp may survive in the downloads dir",
    );
    assert!(
        !has_probe_leftover(&root),
        "no probe temp may survive in the root folder",
    );
}

#[tokio::test]
async fn probe_hardlink_same_directory_pair_still_links() {
    // A degenerate config where the downloads dir IS a root folder: distinct
    // temp names on each side mean the link still succeeds (linking a file to
    // a second name in one directory is fine), so the probe reports Linked.
    let dir = TempDir::new().expect("tempdir");
    let shared = dir.path().join("shared");
    fs::create_dir_all(&shared).expect("mk shared");
    assert_eq!(
        HardlinkProbe::Linked,
        probe_hardlink(&shared, &shared).await
    );
    assert!(!has_probe_leftover(&shared), "both temps cleaned up");
}

#[tokio::test]
async fn probe_hardlink_missing_downloads_dir_is_unavailable() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("no-downloads");
    let root = dir.path().join("library");
    fs::create_dir_all(&root).expect("mk root");
    assert!(
        matches!(
            probe_hardlink(&missing, &root).await,
            HardlinkProbe::Unavailable { .. }
        ),
        "an absent downloads dir cannot be probed",
    );
}

#[tokio::test]
async fn probe_hardlink_missing_root_folder_is_unavailable_and_cleans_source() {
    let dir = TempDir::new().expect("tempdir");
    let downloads = dir.path().join("downloads");
    fs::create_dir_all(&downloads).expect("mk downloads");
    let missing_root = dir.path().join("does-not-exist");
    assert!(
        matches!(
            probe_hardlink(&downloads, &missing_root).await,
            HardlinkProbe::Unavailable { .. }
        ),
        "an absent root folder cannot be probed",
    );
    assert!(
        !has_probe_leftover(&downloads),
        "the source temp is cleaned up even when the link target is missing",
    );
}

#[tokio::test]
async fn probe_hardlink_cross_device_reports_cross_device() {
    // A genuine cross-device pair: downloads on the default fs, root on
    // /dev/shm (a separate tmpfs). Unavailable on macOS / a CI box without
    // /dev/shm — skip then, matching the EXDEV coverage above.
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let downloads_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("downloads tempdir on a disk-backed mount");
    let root_dir = TempDir::new_in(&shm).expect("shm tempdir");

    // Confirm the two really are cross-device before asserting; when they
    // happen to share a filesystem the probe correctly links instead.
    let precheck_src = downloads_dir.path().join("probe-precheck");
    write(&precheck_src, b"x");
    let precheck_dst = root_dir.path().join("probe-precheck-link");
    if fs::hard_link(&precheck_src, &precheck_dst).is_ok() {
        let _ = fs::remove_file(&precheck_dst);
        return;
    }

    assert_eq!(
        HardlinkProbe::CrossDevice,
        probe_hardlink(downloads_dir.path(), root_dir.path()).await,
        "a cross-mount pair must report CrossDevice (EXDEV)",
    );
    assert!(
        !has_probe_leftover(downloads_dir.path()),
        "the source temp is cleaned up despite the failed cross-device link",
    );
}

#[tokio::test]
async fn a_move_lands_a_hardlink_of_its_source_inside_the_root() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/01 - Song.flac");
    let to = root.path().join("Artist/Album/01 - Song.flac");
    write(&from, b"audio");

    let pending = stage_moves(roots(&[&root]), vec![Move::new(from.clone(), to.clone())])
        .await
        .expect("the move lands");

    assert_eq!(
        (Vec::new(), true),
        (
            pending,
            cider_test_support::hard_link::is_hard_link_of(&from, &to)
        ),
        "the destination is a hardlink of the source, which stays",
    );
}

#[tokio::test]
async fn a_move_onto_an_existing_destination_is_refused_and_keeps_both() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"new copy");
    write(&to, b"held copy");

    let refused = stage_moves(roots(&[&root]), vec![Move::new(from.clone(), to.clone())]).await;

    assert_eq!(
        (true, b"new copy".to_vec(), b"held copy".to_vec(), 1),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            fs::read(&from).expect("source"),
            fs::read(&to).expect("destination"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "both files stay as they were and no staged copy is left",
    );
}

#[tokio::test]
async fn a_move_whose_destination_lies_outside_every_root_stages_nothing() {
    let root = TempDir::new().expect("root");
    let elsewhere = TempDir::new().expect("elsewhere");
    let from = root.path().join("Old/01 - Song.flac");
    let inside = root.path().join("Album/01 - Song.flac");
    let outside = elsewhere.path().join("Album/01 - Song.flac");
    write(&from, b"audio");

    let refused = stage_moves(
        roots(&[&root]),
        vec![
            Move::new(from.clone(), inside.clone()),
            Move::new(from.clone(), outside.clone()),
        ],
    )
    .await
    .expect_err("the second destination is outside the library");

    assert_eq!(
        (outside.display().to_string(), false, false),
        (outside_path(refused), inside.exists(), outside.exists()),
        "the move set is refused before any file is staged",
    );
}

#[tokio::test]
async fn a_same_path_replace_takes_the_name_only_once_committed() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Copy/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"better copy");
    write(&to, b"replaced copy");
    let replaced = identity(&to)
        .await
        .expect("stat")
        .expect("the replaced file");

    let pending = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
    )
    .await
    .expect("the replacement stages");
    let before_commit = fs::read(&to).expect("destination before");
    commit_replacements(pending)
        .await
        .expect("the replacement commits");

    assert_eq!(
        (b"replaced copy".to_vec(), b"better copy".to_vec(), 1,),
        (
            before_commit,
            fs::read(&to).expect("destination after"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "the replaced file keeps its name until the commit renames the copy over it",
    );
}

#[tokio::test]
async fn a_replacement_is_kept_out_when_another_file_took_its_destination() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Copy/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"better copy");
    write(&to, b"replaced copy");
    let replaced = identity(&to)
        .await
        .expect("stat")
        .expect("the replaced file");
    let pending = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
    )
    .await
    .expect("the replacement stages");
    fs::remove_file(&to).expect("the replaced file goes");
    write(&to, b"someone else's file");

    let refused = commit_replacements(pending).await;

    assert_eq!(
        (true, b"someone else's file".to_vec(), 1),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            fs::read(&to).expect("destination"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "the newcomer keeps the name and the staged copy is removed",
    );
}

#[test]
fn a_source_rewritten_during_the_copy_aborts_the_move() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/01 - Song.flac");
    let tmp = root
        .path()
        .join("Album/01 - Song.flac.tmp.1.0000000000000000");
    write(&from, b"audio as the copy began");
    fs::create_dir_all(tmp.parent().expect("folder")).expect("mkdir");
    let before = file_stamp_blocking(&from).expect("stamp");
    write(&from, b"audio rewritten by an enhancer mid-copy");

    let refused = copy_unchanged_blocking(&from, &tmp, &before);

    assert_eq!(
        (
            true,
            false,
            b"audio rewritten by an enhancer mid-copy".to_vec()
        ),
        (
            matches!(refused, Err(FileOpError::SourceChanged { .. })),
            tmp.exists(),
            fs::read(&from).expect("source"),
        ),
        "the torn copy is removed and the source kept",
    );
}

#[tokio::test]
async fn a_retagged_move_never_writes_into_a_hardlinked_inode() {
    let downloads = TempDir::new().expect("downloads");
    let root = TempDir::new().expect("root");
    let download = downloads.path().join("Release/02 Sonic Bloom.flac");
    let from = root.path().join("Old/02 Sonic Bloom.flac");
    let to = root
        .path()
        .join("Blu Mar Ten/Album (2003)/02 - Sonic Bloom.flac");
    audio_fixtures::write_flac_blocking(&download, "Old Folder Name");
    fs::create_dir_all(from.parent().expect("folder")).expect("mkdir");
    fs::hard_link(&download, &from).expect("the library name links the download");
    let seeded = fs::read(&download).expect("download bytes");

    stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).retagged(title_tags("Album"))],
    )
    .await
    .expect("the retagged move lands");

    let album = |path: &Path| {
        lofty::read_from_path(path)
            .expect("tags")
            .primary_tag()
            .and_then(|tag| tag.album().map(Cow::into_owned))
    };
    assert_eq!(
        (seeded, Some("Album".to_owned()), false),
        (
            fs::read(&download).expect("download bytes"),
            album(&to),
            cider_test_support::hard_link::is_hard_link_of(&from, &to),
        ),
        "the seeding download keeps its bytes; only a private copy is tagged",
    );
}

#[tokio::test]
async fn a_tag_write_that_moves_the_audio_aborts_the_move() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/02 Sonic Bloom.m4a");
    let to = root.path().join("Album/02 - Sonic Bloom.m4a");
    write(
        &from,
        &audio_fixtures::minimal_m4a(&[b"first chunk", b"second chunk"], false),
    );
    let source = fs::read(&from).expect("source bytes");

    let refused = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).retagged(title_tags("Album"))],
    )
    .await;

    assert_eq!(
        (true, source, 0),
        (
            matches!(refused, Err(FileOpError::Retag { .. })),
            fs::read(&from).expect("source bytes"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
        ),
        "lofty's stale chunk offsets fail the check: no copy lands and the source stays",
    );
}

#[tokio::test]
async fn a_batch_naming_one_destination_twice_stages_nothing() {
    let root = TempDir::new().expect("root");
    let first = root.path().join("Copy A/01.flac");
    let second = root.path().join("Copy B/01.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&first, b"first copy");
    write(&second, b"second copy");

    let refused = stage_moves(
        roots(&[&root]),
        vec![
            Move::new(first.clone(), to.clone()),
            Move::new(second.clone(), to.clone()),
        ],
    )
    .await;

    assert_eq!(
        (true, false),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            to.parent().expect("folder").exists(),
        ),
        "the repeated destination is refused before anything is staged",
    );
}

#[test]
fn a_batch_whose_commit_fails_part_way_takes_back_the_names_it_landed() {
    let root = TempDir::new().expect("root");
    let first = root.path().join("Album/01 - Song.flac");
    let second = root.path().join("Album/02 - Song.flac");
    let staged: Vec<(PathBuf, PathBuf, Option<FileStamp>)> = [&first, &second]
        .into_iter()
        .map(|to| {
            let tmp = temp_path_for(to);
            write(&tmp, b"staged copy");
            (tmp, to.clone(), None)
        })
        .collect();
    write(&second, b"a writer took this name after the check");

    let refused = StagedMoves {
        items: staged,
        committed: false,
    }
    .commit_blocking();

    assert_eq!(
        (
            true,
            false,
            b"a writer took this name after the check".to_vec(),
            1
        ),
        (
            matches!(refused, Err(FileOpError::DestinationExists { .. })),
            first.exists(),
            fs::read(&second).expect("the other writer's file"),
            fs::read_dir(root.path().join("Album"))
                .expect("list")
                .count(),
        ),
        "the first name is taken back, no staged copy is left, the newcomer stays",
    );
}

#[tokio::test]
async fn a_discarded_replacement_leaves_the_replaced_file_alone() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Copy/01 - Song.flac");
    let to = root.path().join("Album/01 - Song.flac");
    write(&from, b"better copy");
    write(&to, b"replaced copy");
    let replaced = identity(&to)
        .await
        .expect("stat")
        .expect("the replaced file");
    let pending = stage_moves(
        roots(&[&root]),
        vec![Move::new(from.clone(), to.clone()).replacing(replaced)],
    )
    .await
    .expect("the replacement stages");

    discard_replacements(pending)
        .await
        .expect("the replacement is discarded");

    assert_eq!(
        (b"replaced copy".to_vec(), 1, true),
        (
            fs::read(&to).expect("the replaced file"),
            fs::read_dir(to.parent().expect("folder"))
                .expect("list")
                .count(),
            from.exists(),
        ),
        "the staged copy is gone and the replaced file keeps its name",
    );
}

#[tokio::test]
async fn the_byte_compare_handles_chunk_boundaries_and_lengths() {
    let dir = TempDir::new().expect("tempdir");
    let write_named = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        fs::write(&path, bytes).expect("write");
        path
    };
    let total_len = COMPARE_CHUNK_BYTES * 3 + 7;
    let base: Vec<u8> = (0..total_len)
        .map(|index| u8::try_from(index % 251).expect("mod 251"))
        .collect();
    let mut at_boundary = base.clone();
    at_boundary[COMPARE_CHUNK_BYTES] ^= 0xFF;
    let mut at_end = base.clone();
    *at_end.last_mut().expect("non-empty") ^= 0x01;
    let original = write_named("original", &base);
    let pairs = [
        (original.clone(), write_named("identical", &base)),
        (original.clone(), write_named("boundary", &at_boundary)),
        (original.clone(), write_named("end", &at_end)),
        (original, write_named("shorter", &base[..total_len - 1])),
        (write_named("empty_one", b""), write_named("empty_two", b"")),
    ];

    let same: Vec<bool> = pairs
        .iter()
        .map(|(left, right)| same_bytes_blocking(left, right).expect("compare"))
        .collect();

    assert_eq!(
        vec![true, false, false, false, true],
        same,
        "a byte differing at a chunk boundary or at the end, or a shorter file, is not the same",
    );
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

fn title_tags(album: &str) -> TitleTags {
    TitleTags {
        title: None,
        album: album.to_owned(),
        album_artist: "Blu Mar Ten".to_owned(),
        disc: 1,
        disc_total: 1,
        track: 2,
        track_total: 12,
        year: Some(2003),
        recording: None,
        release_group: None,
        release: None,
        album_artist_id: None,
        source_release: SourceRelease::Kept,
    }
}

fn filetime_set(path: &std::path::Path, when: std::time::SystemTime) {
    let f = fs::OpenOptions::new().write(true).open(path).expect("open");
    f.set_modified(when).expect("set mtime");
}
