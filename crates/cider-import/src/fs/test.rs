use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{FileOpError, MAX_PATH_BYTES, exists, identity, path_within_limit};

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
    pub fn messages_at(&self, level: tracing::Level) -> Vec<String> {
        self.events
            .lock()
            .expect("recorder lock")
            .iter()
            .filter(|recorded| recorded.level == level)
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

        (
            recorder.messages_at(tracing::Level::WARN),
            recorder.emitted_off_thread(caller),
        )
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
