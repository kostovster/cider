//! Library file-row reconciliation against disk.
//!
//! An import writes a `*_files` row per landed file; nothing removes that row
//! when the file is deleted **out-of-band** (outside cider — an operator `rm`, a
//! cleanup cron). A dangling row still satisfies the "has a file" predicate, so
//! the episode / movie / track reads as present: the acquisition loops treat it
//! as not-wanted and never re-fetch it.
//!
//! File ids are reused once freed, so the retirement matches the row on id
//! **and** path: a row removed or replaced since the sweep read it is left
//! alone and logged, never deleted by id alone.
//!
//! The delete is destructive, so it runs behind two guards, because the named
//! failure mode is a root folder whose filesystem is **unmounted** — every path
//! under it then stats missing, and a naive sweep would delete the whole
//! library's file rows.
//!
//! A per-file stat that fails with anything other than `NotFound` (a permission
//! or IO error) exempts that row: only a definitively-absent file is retired.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cider_core::{MediaType, RootFolder};
use cider_events::LibraryPublisher;
use cider_import::fs::Presence;
use cider_import::place;
use cider_storage::{Storage, StorageError};
use jiff::Timestamp;

use crate::library_publisher;

// Deliberately slow: an out-of-band deletion is rare and not time-critical, and each sweep stats every file row.
const SWEEP_INTERVAL: Duration = Duration::from_hours(6);

// The sanity brake fires only once a root holds at least this many rows, so a small or freshly-seeded library is never brake-skipped.
const BRAKE_MIN_ROWS: usize = 20;

// A genuine out-of-band deletion is a small slice of a library; losing half or more at once signals a content/mount fault.
const BRAKE_MISSING_PCT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileTable {
    Episode,
    Movie,
    Track,
}

const fn table_media_type(table: FileTable) -> MediaType {
    match table {
        FileTable::Episode => MediaType::Tv,
        FileTable::Movie => MediaType::Movies,
        FileTable::Track => MediaType::Music,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileRow {
    table: FileTable,
    id: i64,
    path: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct DiskProbe {
    healthy_roots: HashSet<String>,
    missing: HashSet<String>,
    errored: HashSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SweepPlan {
    delete: Vec<FileRow>,
    unhealthy_roots: Vec<String>,
    // Roots skipped by the sanity brake, each with `(missing, total)`.
    braked_roots: Vec<(String, usize, usize)>,
    errored: usize,
    unrooted: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SweepSummary {
    scanned: usize,
    deleted: usize,
    changed_since_read: usize,
    back_on_disk: usize,
    delete_errors: usize,
    exempt_unhealthy_roots: usize,
    braked_roots: usize,
    errored_probes: usize,
    unrooted: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct RetireTally {
    deleted: usize,
    changed_since_read: usize,
    back_on_disk: usize,
    delete_errors: usize,
}

/// Run the library file-row reconciliation loop until the process exits. The
/// first tick fires immediately (a startup sweep), then every [`SWEEP_INTERVAL`].
/// `library` tells open pages of each title a sweep took a file from.
pub async fn run_file_reconcile_loop(storage: Storage, library: Arc<dyn LibraryPublisher>) {
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        match run_sweep(&storage, library.as_ref(), Timestamp::now()).await {
            Ok(summary) => {
                if summary.deleted > 0
                    || summary.changed_since_read > 0
                    || summary.back_on_disk > 0
                    || summary.delete_errors > 0
                    || summary.exempt_unhealthy_roots > 0
                    || summary.braked_roots > 0
                {
                    tracing::info!(?summary, "[file-reconcile] sweep complete");
                } else {
                    tracing::debug!(
                        ?summary,
                        "[file-reconcile] sweep complete; nothing to retire"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "[file-reconcile] sweep failed; retrying next tick");
            }
        }
    }
}

// A probe-task panic or a per-row retirement failure is logged and skipped so one fault never wedges the sweep.
async fn run_sweep(
    storage: &Storage,
    library: &dyn LibraryPublisher,
    now: Timestamp,
) -> Result<SweepSummary, StorageError> {
    let roots = storage.root_folders().list().await?;
    let rows = load_rows(storage).await?;
    if rows.is_empty() {
        return Ok(SweepSummary::default());
    }
    let probe = {
        let roots = roots.clone();
        let rows = rows.clone();
        match tokio::task::spawn_blocking(move || probe_disk(&roots, &rows)).await {
            Ok(probe) => probe,
            Err(err) => {
                tracing::warn!(error = %err, "[file-reconcile] disk probe task panicked; skipping tick");
                return Ok(SweepSummary::default());
            }
        }
    };
    let plan = plan_sweep(&roots, &rows, &probe);
    for root in &plan.unhealthy_roots {
        tracing::warn!(
            root = %root,
            "[file-reconcile] root folder absent, unreadable, or empty; exempting its rows this tick (mount fault?)"
        );
    }
    for (root, missing, total) in &plan.braked_roots {
        tracing::warn!(
            root = %root, missing, total,
            "[file-reconcile] half or more of a mounted root's file rows are missing; skipping the root (content/mount fault, not a deletion)"
        );
    }
    // Read before a row goes, since what it backed goes with it.
    let titles = titles_of(storage, &plan.delete).await?;
    let tally = retire_rows(storage, &plan.delete, now).await;
    if 0 < tally.deleted {
        for (media, ids) in [
            (MediaType::Movies, titles.movies),
            (MediaType::Tv, titles.series),
            (MediaType::Music, titles.artists),
        ] {
            library_publisher::publish_changed(library, media, &ids);
        }
    }
    Ok(SweepSummary {
        scanned: rows.len(),
        deleted: tally.deleted,
        changed_since_read: tally.changed_since_read,
        back_on_disk: tally.back_on_disk,
        delete_errors: tally.delete_errors,
        exempt_unhealthy_roots: plan.unhealthy_roots.len(),
        braked_roots: plan.braked_roots.len(),
        errored_probes: plan.errored,
        unrooted: plan.unrooted,
    })
}

async fn load_rows(storage: &Storage) -> Result<Vec<FileRow>, StorageError> {
    let mut rows = Vec::new();
    for (id, path) in storage.episode_files().all_paths().await? {
        rows.push(FileRow {
            table: FileTable::Episode,
            id,
            path,
        });
    }
    for (id, path) in storage.movie_files().all_paths().await? {
        rows.push(FileRow {
            table: FileTable::Movie,
            id,
            path,
        });
    }
    for (id, path) in storage.track_files().all_paths().await? {
        rows.push(FileRow {
            table: FileTable::Track,
            id,
            path,
        });
    }
    Ok(rows)
}

// The titles whose pages show the files, by library.
#[derive(Debug, Default)]
struct Titles {
    movies: BTreeSet<i64>,
    series: BTreeSet<i64>,
    artists: BTreeSet<i64>,
}

async fn titles_of(storage: &Storage, rows: &[FileRow]) -> Result<Titles, StorageError> {
    let mut titles = Titles::default();
    for row in rows {
        match row.table {
            FileTable::Movie => {
                let file = storage.movie_files().by_id(row.id).await?;
                titles.movies.extend(file.map(|file| file.movie_id));
            }
            FileTable::Episode => {
                for id in storage.episode_files().episode_ids(row.id).await? {
                    let episode = storage.episodes().by_id(id).await?;
                    titles
                        .series
                        .extend(episode.map(|episode| episode.series_id));
                }
            }
            FileTable::Track => {
                if let Some(file) = storage.track_files().by_id(row.id).await?
                    && let Some(track) = storage.tracks().by_id(file.track_id).await?
                {
                    let album = storage.albums().by_id(track.album_id).await?;
                    titles.artists.extend(album.map(|album| album.artist_id));
                }
            }
        }
    }
    Ok(titles)
}

// A file on disk again since the sweep's probe is left alone, so no `deleted` row is recorded for media that is present.
async fn retire_rows(storage: &Storage, rows: &[FileRow], now: Timestamp) -> RetireTally {
    let mut tally = RetireTally::default();
    for row in rows {
        match reprobe(&row.path).await {
            Ok(Presence::Missing) => {}
            Ok(Presence::Present) => {
                tally.back_on_disk += 1;
                tracing::info!(
                    table = ?row.table, id = row.id, path = %row.path,
                    "[file-reconcile] file no longer missing since the sweep probed it; left alone"
                );
                continue;
            }
            Ok(Presence::Errored(err)) => {
                tally.delete_errors += 1;
                tracing::warn!(
                    table = ?row.table, id = row.id, path = %row.path, error = %err,
                    "[file-reconcile] re-probe could not stat the file; leaving the row for the next tick"
                );
                continue;
            }
            Err(err) => {
                tally.delete_errors += 1;
                tracing::warn!(
                    table = ?row.table, id = row.id, path = %row.path, error = %err,
                    "[file-reconcile] re-probe task failed; leaving the row for the next tick"
                );
                continue;
            }
        }
        // A file restored after the re-probe but before the retirement commits is still retired; its next import records it again.
        match retire_row(storage, row, now).await {
            Ok(true) => {
                tally.deleted += 1;
                tracing::info!(
                    table = ?row.table, id = row.id, path = %row.path,
                    "[file-reconcile] retired a library file row whose file was deleted out-of-band"
                );
            }
            Ok(false) => {
                tally.changed_since_read += 1;
                tracing::info!(
                    table = ?row.table, id = row.id, path = %row.path,
                    "[file-reconcile] file row removed or replaced since the sweep read it; left alone"
                );
            }
            Err(err) => {
                tally.delete_errors += 1;
                tracing::warn!(
                    table = ?row.table, id = row.id, path = %row.path, error = %err,
                    "[file-reconcile] failed to retire a dangling file row; leaving it for the next tick"
                );
            }
        }
    }
    tally
}

async fn reprobe(path: &str) -> Result<Presence, tokio::task::JoinError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || stat(&path)).await
}

fn stat(path: &str) -> Presence {
    Presence::of(std::fs::symlink_metadata(path))
}

// `Ok(false)` — nothing written — when the row no longer matches the id and path the sweep read.
async fn retire_row(
    storage: &Storage,
    row: &FileRow,
    now: Timestamp,
) -> Result<bool, StorageError> {
    match row.table {
        FileTable::Episode => {
            storage
                .episode_files()
                .delete_vanished(row.id, &row.path, now)
                .await
        }
        FileTable::Movie => match storage.movie_files().by_id(row.id).await? {
            Some(file) => {
                storage
                    .movie_files()
                    .delete_vanished(row.id, &row.path, file.movie_id, now)
                    .await
            }
            None => Ok(false),
        },
        FileTable::Track => match storage.track_files().by_id(row.id).await? {
            Some(file) => {
                storage
                    .track_files()
                    .delete_vanished(row.id, &row.path, file.track_id, now)
                    .await
            }
            None => Ok(false),
        },
    }
}

// All filesystem syscalls happen here, so the caller runs this on the blocking pool.
fn probe_disk(roots: &[RootFolder], rows: &[FileRow]) -> DiskProbe {
    let mut probe = DiskProbe::default();
    for root in roots {
        if root_is_mounted(&root.path) {
            probe.healthy_roots.insert(root.path.clone());
        }
    }
    for row in rows {
        match stat(&row.path) {
            Presence::Present => {}
            Presence::Missing => {
                probe.missing.insert(row.path.clone());
            }
            Presence::Errored(_) => {
                probe.errored.insert(row.path.clone());
            }
        }
    }
    probe
}

/// Whether a root folder looks mounted: present, readable, and non-empty. An
/// unmounted filesystem presents as an empty mountpoint (or an error), so an
/// empty or unreadable directory is treated as not-mounted.
pub fn root_is_mounted(path: &str) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

/// Whether the sanity brake holds back a mounted root of `total` rows, of
/// which `missing` probed gone: at least [`BRAKE_MIN_ROWS`] rows and at least
/// [`BRAKE_MISSING_PCT`]% of them gone.
pub const fn brake_holds(missing: usize, total: usize) -> bool {
    BRAKE_MIN_ROWS <= total && BRAKE_MISSING_PCT * total <= missing * 100
}

fn plan_sweep(roots: &[RootFolder], rows: &[FileRow], probe: &DiskProbe) -> SweepPlan {
    let mut plan = SweepPlan::default();
    let mut unhealthy: BTreeSet<String> = BTreeSet::new();
    // root path -> (rows that probed missing, total rows under the root)
    let mut buckets: BTreeMap<String, (Vec<FileRow>, usize)> = BTreeMap::new();
    for row in rows {
        let Some(root) =
            place::owning_root(roots, table_media_type(row.table), Path::new(&row.path))
        else {
            plan.unrooted += 1;
            continue;
        };
        if !probe.healthy_roots.contains(&root.path) {
            unhealthy.insert(root.path.clone());
            continue;
        }
        let bucket = buckets.entry(root.path.clone()).or_default();
        bucket.1 += 1;
        if probe.errored.contains(&row.path) {
            plan.errored += 1;
        } else if probe.missing.contains(&row.path) {
            bucket.0.push(row.clone());
        }
    }
    plan.unhealthy_roots = unhealthy.into_iter().collect();
    for (root_path, (missing_rows, total)) in buckets {
        let missing = missing_rows.len();
        if brake_holds(missing, total) {
            plan.braked_roots.push((root_path, missing, total));
        } else {
            plan.delete.extend(missing_rows);
        }
    }
    plan
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        BRAKE_MIN_ROWS, DiskProbe, FileRow, FileTable, RetireTally, SweepSummary, plan_sweep,
        probe_disk, retire_row, retire_rows, root_is_mounted,
    };
    use cider_core::{
        EpisodeHistoryKind, MediaType, MovieHistoryKind, QualityTier, ReleaseType, RootFolder,
        TrackHistoryKind,
    };
    use cider_events::{LibraryChange, LibraryChangeAction, NoopLibraryPublisher};
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        NewAlbum, NewEpisode, NewEpisodeFile, NewMovie, NewSeason, NewSeries, NewTrack, Storage,
        StorageError,
    };
    use jiff::Timestamp;
    use tempfile::TempDir;

    use crate::library_publisher::test::RecordingLibrary;

    fn root(path: &str, media_type: MediaType) -> RootFolder {
        RootFolder {
            id: 1,
            path: path.to_owned(),
            media_type,
            created_at: at(0),
            copies_accepted_at: None,
        }
    }

    fn row(table: FileTable, id: i64, path: &str) -> FileRow {
        FileRow {
            table,
            id,
            path: path.to_owned(),
        }
    }

    fn set(paths: &[&str]) -> std::collections::HashSet<String> {
        paths.iter().map(|p| (*p).to_owned()).collect()
    }

    fn healthy(roots: &[&str], missing: &[&str], errored: &[&str]) -> DiskProbe {
        DiskProbe {
            healthy_roots: set(roots),
            missing: set(missing),
            errored: set(errored),
        }
    }

    #[test]
    fn dangling_row_under_a_mounted_root_is_planned_for_deletion() {
        let roots = vec![root("/tv", MediaType::Tv)];
        let rows = vec![row(FileTable::Episode, 1, "/tv/show/ep.mkv")];
        let probe = healthy(&["/tv"], &["/tv/show/ep.mkv"], &[]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert_eq!(
            vec![1],
            plan.delete.iter().map(|r| r.id).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_missing_row_under_an_unmounted_root_is_exempt() {
        let roots = vec![root("/music", MediaType::Music)];
        let rows = vec![row(FileTable::Track, 7, "/music/a/x.flac")];
        // The root is absent from healthy_roots — the mount guard fires.
        let probe = healthy(&[], &["/music/a/x.flac"], &[]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert!(
            plan.delete.is_empty(),
            "an unmounted root must exempt its rows"
        );
        assert_eq!(vec!["/music".to_owned()], plan.unhealthy_roots);
    }

    #[test]
    fn a_non_notfound_stat_error_exempts_only_that_row() {
        let roots = vec![root("/tv", MediaType::Tv)];
        let rows = vec![
            row(FileTable::Episode, 1, "/tv/a.mkv"), // NotFound -> delete
            row(FileTable::Episode, 2, "/tv/b.mkv"), // other error -> exempt
        ];
        let probe = healthy(&["/tv"], &["/tv/a.mkv"], &["/tv/b.mkv"]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert_eq!(
            vec![1],
            plan.delete.iter().map(|r| r.id).collect::<Vec<_>>()
        );
        assert_eq!(1, plan.errored);
    }

    #[test]
    fn the_sanity_brake_skips_a_root_at_exactly_half_missing() {
        let roots = vec![root("/tv", MediaType::Tv)];
        let total = BRAKE_MIN_ROWS;
        let missing_count = total / 2; // exactly BRAKE_MISSING_PCT — brakes inclusively
        let mut rows = Vec::new();
        let mut missing = Vec::new();
        let paths: Vec<String> = (0..total).map(|i| format!("/tv/e{i}.mkv")).collect();
        for (i, path) in paths.iter().enumerate() {
            rows.push(row(
                FileTable::Episode,
                i64::try_from(i).expect("index fits i64"),
                path,
            ));
            if i < missing_count {
                missing.push(path.as_str());
            }
        }
        let probe = healthy(&["/tv"], &missing, &[]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert!(
            plan.delete.is_empty(),
            "the brake must delete nothing under the root"
        );
        assert_eq!(
            vec![("/tv".to_owned(), missing_count, total)],
            plan.braked_roots
        );
    }

    #[test]
    fn the_brake_allows_a_root_just_under_half_missing() {
        // One row below the BRAKE_MISSING_PCT boundary, with enough rows to clear
        // the floor: the brake does not fire and the missing rows are deleted.
        let roots = vec![root("/tv", MediaType::Tv)];
        let total = BRAKE_MIN_ROWS;
        let missing_count = total / 2 - 1;
        let mut rows = Vec::new();
        let mut missing = Vec::new();
        let paths: Vec<String> = (0..total).map(|i| format!("/tv/e{i}.mkv")).collect();
        for (i, path) in paths.iter().enumerate() {
            rows.push(row(
                FileTable::Episode,
                i64::try_from(i).expect("index fits i64"),
                path,
            ));
            if i < missing_count {
                missing.push(path.as_str());
            }
        }
        let probe = healthy(&["/tv"], &missing, &[]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert_eq!(missing_count, plan.delete.len());
        assert!(plan.braked_roots.is_empty());
    }

    #[test]
    fn the_brake_does_not_fire_below_the_row_floor() {
        // Three rows, all missing (100%) — but below BRAKE_MIN_ROWS, so a small
        // library where a couple of deletions is a large fraction still acts.
        let roots = vec![root("/tv", MediaType::Tv)];
        let paths = ["/tv/a.mkv", "/tv/b.mkv", "/tv/c.mkv"];
        let rows: Vec<FileRow> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| {
                row(
                    FileTable::Episode,
                    i64::try_from(i).expect("index fits i64"),
                    p,
                )
            })
            .collect();
        let probe = healthy(&["/tv"], &paths, &[]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert_eq!(3, plan.delete.len());
        assert!(plan.braked_roots.is_empty());
    }

    #[test]
    fn a_present_file_is_left_alone() {
        let roots = vec![root("/tv", MediaType::Tv)];
        let rows = vec![row(FileTable::Episode, 1, "/tv/a.mkv")];
        let probe = healthy(&["/tv"], &[], &[]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert!(plan.delete.is_empty());
    }

    #[test]
    fn a_row_under_no_known_root_is_exempt() {
        let roots = vec![root("/tv", MediaType::Tv)];
        // A movie file with no Movies root configured.
        let rows = vec![row(FileTable::Movie, 5, "/movies/x.mkv")];
        let probe = healthy(&["/tv"], &["/movies/x.mkv"], &[]);
        let plan = plan_sweep(&roots, &rows, &probe);
        assert!(plan.delete.is_empty());
        assert_eq!(1, plan.unrooted);
    }

    #[test]
    fn root_is_mounted_tracks_presence_and_non_emptiness() {
        let dir = TempDir::new().expect("tempdir");
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).expect("mkdir");
        assert!(
            !root_is_mounted(empty.to_str().unwrap()),
            "an empty dir is not mounted"
        );
        assert!(
            !root_is_mounted(dir.path().join("nope").to_str().unwrap()),
            "a missing dir is not mounted"
        );
        std::fs::write(empty.join("marker"), b"x").expect("write");
        assert!(
            root_is_mounted(empty.to_str().unwrap()),
            "a non-empty dir is mounted"
        );
    }

    #[test]
    fn probe_disk_marks_missing_present_and_healthy_roots() {
        let dir = TempDir::new().expect("tempdir");
        let root_path = dir.path().to_str().unwrap().to_owned();
        let present = dir.path().join("present.mkv");
        std::fs::write(&present, b"x").expect("write present");
        let missing = dir.path().join("gone.mkv"); // never created
        let roots = vec![root(&root_path, MediaType::Tv)];
        let rows = vec![
            row(FileTable::Episode, 1, present.to_str().unwrap()),
            row(FileTable::Episode, 2, missing.to_str().unwrap()),
        ];
        let probe = probe_disk(&roots, &rows);
        assert!(probe.healthy_roots.contains(&root_path));
        assert!(probe.missing.contains(missing.to_str().unwrap()));
        assert!(!probe.missing.contains(present.to_str().unwrap()));
        assert!(probe.errored.is_empty());
    }

    #[test]
    fn probe_disk_marks_a_file_it_cannot_stat_errored_not_missing() {
        let dir = TempDir::new().expect("tempdir");
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").expect("write the blocker");
        let unstattable = format!("{}/ep.mkv", blocker.to_str().unwrap());
        let rows = vec![row(FileTable::Episode, 1, &unstattable)];

        let probe = probe_disk(&[], &rows);

        assert_eq!(
            (set(&[]), set(&[unstattable.as_str()])),
            (probe.missing, probe.errored),
            "a stat failing with something other than NotFound marks the row errored",
        );
    }

    #[tokio::test]
    async fn sweep_deletes_a_dangling_episode_file_row_under_a_mounted_root() {
        let TestStorage { storage, dir: _db } = storage().await;
        let lib = TempDir::new().expect("libdir");
        // A sibling file keeps the root non-empty after the target is deleted, so
        // the mount guard sees the root as mounted.
        std::fs::write(lib.path().join("keep.mkv"), b"x").expect("sibling");
        let gone = lib.path().join("ep.mkv");
        std::fs::write(&gone, b"x").expect("target");
        test_util::seed_root_folder(&storage, lib.path().to_str().unwrap(), MediaType::Tv).await;
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                gone.to_str().unwrap().to_owned(),
                1,
                None,
                None,
                at(1),
            ))
            .await
            .expect("file");
        // Out-of-band deletion.
        std::fs::remove_file(&gone).expect("rm");

        let summary = run_sweep(&storage, at(10)).await.expect("sweep");

        assert_eq!(1, summary.deleted);
        assert!(
            storage
                .episode_files()
                .by_id(file.id)
                .await
                .expect("by_id")
                .is_none(),
            "the dangling row is retired, so the episode goes file-less and re-acquirable"
        );
    }

    #[tokio::test]
    async fn sweep_exempts_rows_when_the_root_is_unmounted() {
        let TestStorage { storage, dir: _db } = storage().await;
        // An empty library dir stands in for an unmounted root.
        let lib = TempDir::new().expect("libdir");
        let gone = lib.path().join("ep.mkv"); // never created on disk
        test_util::seed_root_folder(&storage, lib.path().to_str().unwrap(), MediaType::Tv).await;
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                gone.to_str().unwrap().to_owned(),
                1,
                None,
                None,
                at(1),
            ))
            .await
            .expect("file");

        let summary = run_sweep(&storage, at(10)).await.expect("sweep");

        assert_eq!(0, summary.deleted, "an unmounted root deletes nothing");
        assert_eq!(1, summary.exempt_unhealthy_roots);
        assert!(
            storage
                .episode_files()
                .by_id(file.id)
                .await
                .expect("by_id")
                .is_some(),
            "the row survives an unmounted root"
        );
    }

    #[tokio::test]
    async fn sweep_records_a_deleted_row_for_every_episode_a_vanished_file_backed() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (lib, root_id) = mounted_root(&storage, MediaType::Tv).await;
        let (e1, e2) = two_episodes(&storage, root_id).await;
        let pack = landed(&lib, "s01e01-e02.mkv");
        let file = storage
            .episode_files()
            .create(&episode_file(&pack))
            .await
            .expect("the pack's row is stored");
        storage
            .episode_files()
            .attach(file.id, &[e1, e2])
            .await
            .expect("the pack backs both episodes");
        std::fs::remove_file(&pack).expect("the pack is deleted out-of-band");

        let summary = run_sweep(&storage, at(10)).await.expect("sweep");

        assert_eq!(
            SweepSummary {
                scanned: 1,
                deleted: 1,
                changed_since_read: 0,
                back_on_disk: 0,
                delete_errors: 0,
                exempt_unhealthy_roots: 0,
                braked_roots: 0,
                errored_probes: 0,
                unrooted: 0,
            },
            summary,
            "the one vanished row is retired and nothing else is counted",
        );
        for episode in [e1, e2] {
            assert_eq!(
                vec![(EpisodeHistoryKind::Deleted, Some(vanished(&pack)))],
                episode_trail(&storage, episode).await,
                "episode {episode} records that its file disappeared outside cider",
            );
        }
    }

    #[tokio::test]
    async fn sweep_records_a_deleted_row_for_the_movie_a_vanished_file_backed() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (lib, root_id) = mounted_root(&storage, MediaType::Movies).await;
        let movie_id = movie(&storage, root_id).await;
        let path = landed(&lib, "movie.mkv");
        storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie_id,
                path.clone(),
                1,
                QualityTier::WebDl1080p,
                at(1),
            ))
            .await
            .expect("the movie's file row is stored");
        std::fs::remove_file(&path).expect("the file is deleted out-of-band");

        let summary = run_sweep(&storage, at(10)).await.expect("sweep");

        assert_eq!(
            SweepSummary {
                scanned: 1,
                deleted: 1,
                changed_since_read: 0,
                back_on_disk: 0,
                delete_errors: 0,
                exempt_unhealthy_roots: 0,
                braked_roots: 0,
                errored_probes: 0,
                unrooted: 0,
            },
            summary,
            "the one vanished row is retired and nothing else is counted",
        );
        // Deliberately partial: the row is identified by `event` and the note it
        // carries; its insert-assigned `id`, the `movie_id` the read is keyed on,
        // and `created_at` are not what the retirement proves.
        let trail: Vec<_> = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("the movie's history reads back")
            .into_iter()
            .map(|row| (row.event, row.detail))
            .collect();
        assert_eq!(
            vec![(MovieHistoryKind::Deleted, Some(vanished(&path)))],
            trail,
            "the movie records that its file disappeared outside cider",
        );
    }

    #[tokio::test]
    async fn sweep_records_a_deleted_row_for_the_track_a_vanished_file_backed() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (lib, root_id) = mounted_root(&storage, MediaType::Music).await;
        let track_id = track(&storage, root_id).await;
        let path = landed(&lib, "01 - Airbag.flac");
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_id,
                path.clone(),
                1,
                Some(QualityTier::Flac),
                None,
                at(1),
            ))
            .await
            .expect("the track's file row is stored");
        std::fs::remove_file(&path).expect("the file is deleted out-of-band");

        let summary = run_sweep(&storage, at(10)).await.expect("sweep");

        assert_eq!(
            SweepSummary {
                scanned: 1,
                deleted: 1,
                changed_since_read: 0,
                back_on_disk: 0,
                delete_errors: 0,
                exempt_unhealthy_roots: 0,
                braked_roots: 0,
                errored_probes: 0,
                unrooted: 0,
            },
            summary,
            "the one vanished row is retired and nothing else is counted",
        );
        // Deliberately partial: the row is identified by `kind` and the note it
        // carries; its insert-assigned `id`, the `track_id` the read is keyed on,
        // and `created_at` are not what the retirement proves.
        let trail: Vec<_> = storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("the track's history reads back")
            .into_iter()
            .map(|row| (row.kind, row.release_title))
            .collect();
        assert_eq!(
            vec![(TrackHistoryKind::Deleted, Some(vanished(&path)))],
            trail,
            "the track records that its file disappeared outside cider",
        );
    }

    #[tokio::test]
    async fn retiring_leaves_a_row_alone_when_its_id_now_names_another_file() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (lib, root_id) = mounted_root(&storage, MediaType::Tv).await;
        let (e1, _e2) = two_episodes(&storage, root_id).await;
        let files = storage.episode_files();
        let gone = landed(&lib, "gone.mkv");
        let read = files
            .create(&episode_file(&gone))
            .await
            .expect("the swept row is stored");
        let stale = FileRow {
            table: FileTable::Episode,
            id: read.id,
            path: gone.clone(),
        };
        // Between the sweep's read and its delete, the row goes and a new file
        // takes its freed id.
        files
            .delete_recorded(read.id, &gone, read.grab_id, &[], None)
            .await
            .expect("the swept row is removed");
        let live = files
            .create(&episode_file(&landed(&lib, "live.mkv")))
            .await
            .expect("a new file lands");
        files
            .attach(live.id, &[e1])
            .await
            .expect("the new file backs an episode");
        assert_eq!(read.id, live.id, "precondition: the freed id was reused");

        let retired = retire_row(&storage, &stale, at(10)).await.expect("retire");

        assert!(
            !retired,
            "a row whose id now names another file matches nothing"
        );

        assert_eq!(
            Some(live),
            files.by_id(read.id).await.expect("by_id"),
            "the live row that reused the id stays",
        );
        assert!(
            episode_trail(&storage, e1).await.is_empty(),
            "no delete is recorded against the live file's episode",
        );
    }

    #[tokio::test]
    async fn a_file_back_on_disk_since_the_probe_is_not_retired() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (lib, root_id) = mounted_root(&storage, MediaType::Tv).await;
        let (e1, _e2) = two_episodes(&storage, root_id).await;
        let path = landed(&lib, "ep.mkv");
        let file = storage
            .episode_files()
            .create(&episode_file(&path))
            .await
            .expect("the episode's row is stored");
        storage
            .episode_files()
            .attach(file.id, &[e1])
            .await
            .expect("the file backs the episode");
        let rows = vec![row(FileTable::Episode, file.id, &path)];
        std::fs::remove_file(&path).expect("the file is deleted out-of-band");
        assert!(
            probe_disk(&[], &rows).missing.contains(&path),
            "precondition: the sweep's probe sees the file missing",
        );
        std::fs::write(&path, b"x").expect("the file is restored before the retirement");

        let tally = retire_rows(&storage, &rows, at(10)).await;

        assert_eq!(
            RetireTally {
                deleted: 0,
                changed_since_read: 0,
                back_on_disk: 1,
                delete_errors: 0,
            },
            tally,
            "a file back on disk is left alone",
        );
        assert_eq!(
            Some(file.clone()),
            storage.episode_files().by_id(file.id).await.expect("by_id"),
            "the row stays",
        );
        assert!(
            episode_trail(&storage, e1).await.is_empty(),
            "no disappearance is recorded for a file that is present",
        );
    }

    #[tokio::test]
    async fn a_file_whose_re_probe_errors_is_not_retired_nor_counted_back_on_disk() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (lib, root_id) = mounted_root(&storage, MediaType::Tv).await;
        let (e1, _e2) = two_episodes(&storage, root_id).await;
        // A regular file where the path needs a directory: the stat fails with
        // `NotADirectory`, not `NotFound`, even for root, which a permission
        // error would not stop.
        let blocker = landed(&lib, "not-a-dir");
        let path = format!("{blocker}/ep.mkv");
        let stat = std::fs::symlink_metadata(&path).expect_err("the path cannot stat");
        assert_ne!(
            std::io::ErrorKind::NotFound,
            stat.kind(),
            "precondition: the stat fails with something other than NotFound",
        );
        let file = storage
            .episode_files()
            .create(&episode_file(&path))
            .await
            .expect("the episode's row is stored");
        storage
            .episode_files()
            .attach(file.id, &[e1])
            .await
            .expect("the file backs the episode");
        let rows = vec![row(FileTable::Episode, file.id, &path)];

        let tally = retire_rows(&storage, &rows, at(10)).await;

        assert_eq!(
            RetireTally {
                deleted: 0,
                changed_since_read: 0,
                back_on_disk: 0,
                delete_errors: 1,
            },
            tally,
            "an unstattable file is counted as an error, never as back on disk",
        );
        assert_eq!(
            Some(file.clone()),
            storage.episode_files().by_id(file.id).await.expect("by_id"),
            "the row stays",
        );
        assert!(
            episode_trail(&storage, e1).await.is_empty(),
            "no disappearance is recorded for a file whose state is unknown",
        );
    }

    #[tokio::test]
    async fn a_failed_history_write_leaves_the_row_and_the_trail_for_the_next_sweep() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (lib, root_id) = mounted_root(&storage, MediaType::Tv).await;
        let (e1, e2) = two_episodes(&storage, root_id).await;
        let pack = landed(&lib, "s01e01-e02.mkv");
        let file = storage
            .episode_files()
            .create(&episode_file(&pack))
            .await
            .expect("the pack's row is stored");
        storage
            .episode_files()
            .attach(file.id, &[e1, e2])
            .await
            .expect("the pack backs both episodes");
        std::fs::remove_file(&pack).expect("the pack is deleted out-of-band");
        // The second episode's row fails after the row delete and the first
        // episode's row have run.
        cider_test_support::fail_inserts_matching(&storage, "episode_history", "episode_id", e2)
            .await;

        let failed = run_sweep(&storage, at(10))
            .await
            .expect("a failed row does not fail the sweep");

        assert_eq!(
            SweepSummary {
                scanned: 1,
                deleted: 0,
                changed_since_read: 0,
                back_on_disk: 0,
                delete_errors: 1,
                exempt_unhealthy_roots: 0,
                braked_roots: 0,
                errored_probes: 0,
                unrooted: 0,
            },
            failed,
            "the failed history write counts as a delete error and retires nothing",
        );
        assert_eq!(
            Some(file.clone()),
            storage.episode_files().by_id(file.id).await.expect("by_id"),
            "the row is back for the next sweep",
        );
        assert!(
            episode_trail(&storage, e1).await.is_empty(),
            "the first episode's row rolled back with it",
        );

        cider_test_support::clear_insert_fault(&storage, "episode_history").await;
        let retried = run_sweep(&storage, at(10)).await.expect("sweep");

        assert_eq!(
            SweepSummary {
                scanned: 1,
                deleted: 1,
                changed_since_read: 0,
                back_on_disk: 0,
                delete_errors: 0,
                exempt_unhealthy_roots: 0,
                braked_roots: 0,
                errored_probes: 0,
                unrooted: 0,
            },
            retried,
            "the next sweep retires the row and counts nothing else",
        );
        for episode in [e1, e2] {
            assert_eq!(
                vec![(EpisodeHistoryKind::Deleted, Some(vanished(&pack)))],
                episode_trail(&storage, episode).await,
                "episode {episode} records the retirement once",
            );
        }
    }

    #[tokio::test]
    async fn a_sweep_tells_open_pages_once_of_each_title_it_took_files_from() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (films, films_id) = mounted_root(&storage, MediaType::Movies).await;
        let (shows, shows_id) = mounted_root(&storage, MediaType::Tv).await;
        let (songs, songs_id) = mounted_root(&storage, MediaType::Music).await;
        let movie_id = movie(&storage, films_id).await;
        let (e1, e2) = two_episodes(&storage, shows_id).await;
        let track_id = track(&storage, songs_id).await;
        let film = landed(&films, "movie.mkv");
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie_id,
                film.clone(),
                1,
                QualityTier::WebDl1080p,
                at(1),
            ))
            .await
            .expect("the movie's file row");
        let mut gone = vec![film];
        for (episode, name) in [(e1, "1.mkv"), (e2, "2.mkv")] {
            let path = landed(&shows, name);
            let row = storage
                .episode_files()
                .create(&episode_file(&path))
                .await
                .expect("the episode's file row");
            storage
                .episode_files()
                .attach(row.id, &[episode])
                .await
                .expect("the file backs its episode");
            gone.push(path);
        }
        let song = landed(&songs, "01.flac");
        storage
            .track_files()
            .insert(&test_util::track_file(
                track_id,
                song.clone(),
                1,
                Some(QualityTier::Flac),
                None,
                at(1),
            ))
            .await
            .expect("the track's file row");
        gone.push(song);
        let library = RecordingLibrary::default();

        super::run_sweep(&storage, &library, at(10))
            .await
            .expect("a sweep that finds every file");
        let nothing = library.told();
        for path in gone {
            std::fs::remove_file(path).expect("the file is deleted out-of-band");
        }
        super::run_sweep(&storage, &library, at(20))
            .await
            .expect("sweep");

        // Each library is empty but for the one title.
        let changed = |media| LibraryChange::new(media, LibraryChangeAction::Changed, 1);
        assert_eq!(
            (
                Vec::new(),
                vec![
                    changed(MediaType::Movies),
                    changed(MediaType::Tv),
                    changed(MediaType::Music),
                ],
            ),
            (nothing, library.told()),
        );
    }

    async fn run_sweep(storage: &Storage, now: Timestamp) -> Result<SweepSummary, StorageError> {
        super::run_sweep(storage, &NoopLibraryPublisher, now).await
    }

    // Kept mounted by a sibling file that outlives the one a test deletes.
    async fn mounted_root(storage: &Storage, media_type: MediaType) -> (TempDir, i64) {
        let lib = TempDir::new().expect("libdir");
        std::fs::write(lib.path().join("keep"), b"x").expect("the sibling keeps the root mounted");
        let root_folder_id =
            test_util::seed_root_folder(storage, lib.path().to_str().unwrap(), media_type).await;
        (lib, root_folder_id)
    }

    async fn quality_profile(storage: &Storage, media_type: MediaType, tier: QualityTier) -> i64 {
        test_util::seed_quality_profile(
            storage,
            test_util::quality_profile("Test", media_type, &[tier], tier),
        )
        .await
    }

    async fn two_episodes(storage: &Storage, root_folder_id: i64) -> (i64, i64) {
        let placement = Placement {
            root_folder_id,
            quality_profile_id: quality_profile(storage, MediaType::Tv, QualityTier::WebDl1080p)
                .await,
        };
        let series = storage
            .series()
            .create(&NewSeries {
                year: Some(2018),
                ..test_util::new_series(1, "The Terror", placement)
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let mut ids = Vec::new();
        for number in [1_u16, 2] {
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: None,
                    aired_at: None,
                    monitored: true,
                })
                .await
                .expect("episode");
            ids.push(episode.id);
        }
        (ids[0], ids[1])
    }

    async fn movie(storage: &Storage, root_folder_id: i64) -> i64 {
        let placement = Placement {
            root_folder_id,
            quality_profile_id: quality_profile(
                storage,
                MediaType::Movies,
                QualityTier::WebDl1080p,
            )
            .await,
        };
        storage
            .movies()
            .create(&NewMovie {
                year: Some(1999),
                ..test_util::new_movie(603, "The Matrix", placement)
            })
            .await
            .expect("movie")
            .id
    }

    async fn track(storage: &Storage, root_folder_id: i64) -> i64 {
        let metadata_profile_id = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let placement = Placement {
            root_folder_id,
            quality_profile_id: quality_profile(storage, MediaType::Music, QualityTier::Flac).await,
        };
        let artist = storage
            .artists()
            .create(&test_util::new_artist(
                "Radiohead",
                placement,
                metadata_profile_id,
            ))
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Airbag".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track")
            .id
    }

    fn landed(lib: &TempDir, name: &str) -> String {
        let path = lib.path().join(name);
        std::fs::write(&path, b"x").expect("the file lands on disk");
        path.to_str().unwrap().to_owned()
    }

    fn episode_file(path: &str) -> NewEpisodeFile {
        cider_storage::test_util::episode_file(
            path.to_owned(),
            1,
            Some(QualityTier::WebDl1080p),
            None,
            at(1),
        )
    }

    fn vanished(path: &str) -> String {
        format!("file disappeared outside cider: {path}")
    }

    // Deliberately partial: the kind and the note are what a retirement proves.
    async fn episode_trail(
        storage: &Storage,
        episode_id: i64,
    ) -> Vec<(EpisodeHistoryKind, Option<String>)> {
        storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("the episode's history reads back")
            .into_iter()
            .map(|row| (row.kind, row.release_title))
            .collect()
    }

    mod lost_file_monitoring {
        use cider_storage::test_util::{TestStorage, at, storage};
        use cider_storage::{ActivitySubject, AutoUnmonitorReason, MovieUpdate};

        use super::{
            MediaType, QualityTier, Storage, TempDir, landed, mounted_root, movie, run_sweep,
        };

        #[tokio::test]
        async fn a_lost_file_of_a_movie_cider_unmonitored_at_its_cutoff_brings_it_back_monitored() {
            let TestStorage { storage, dir: _db } = storage().await;
            let (_lib, movie_id) = movie_with_a_lost_file(&storage).await;
            let flipped = storage
                .activity_events()
                .auto_unmonitor(
                    ActivitySubject::Movie(movie_id),
                    AutoUnmonitorReason::CutoffReached,
                    at(2),
                )
                .await
                .expect("cider unmonitors the movie at its cutoff");
            assert!(
                flipped,
                "the movie was monitored before cider unmonitored it"
            );

            run_sweep(&storage, at(10)).await.expect("sweep");

            assert!(
                monitored(&storage, movie_id).await,
                "a movie cider itself unmonitored is wanted again once its file is lost"
            );
        }

        #[tokio::test]
        async fn a_lost_file_of_a_movie_the_operator_unmonitored_leaves_it_unmonitored() {
            let TestStorage { storage, dir: _db } = storage().await;
            let (_lib, movie_id) = movie_with_a_lost_file(&storage).await;
            storage
                .movies()
                .update(
                    movie_id,
                    &MovieUpdate {
                        monitored: Some(false),
                        ..MovieUpdate::default()
                    },
                )
                .await
                .expect("the operator unmonitors the movie")
                .expect("movie row");

            run_sweep(&storage, at(10)).await.expect("sweep");

            assert!(
                !monitored(&storage, movie_id).await,
                "a movie the operator unmonitored stays unmonitored after its file is lost"
            );
        }

        async fn movie_with_a_lost_file(storage: &Storage) -> (TempDir, i64) {
            let (lib, root_id) = mounted_root(storage, MediaType::Movies).await;
            let movie_id = movie(storage, root_id).await;
            let path = landed(&lib, "movie.mkv");
            storage
                .movie_files()
                .insert(&cider_storage::test_util::movie_file(
                    movie_id,
                    path.clone(),
                    1,
                    QualityTier::WebDl1080p,
                    at(1),
                ))
                .await
                .expect("the movie's file row is stored");
            std::fs::remove_file(&path).expect("the file is deleted out-of-band");
            (lib, movie_id)
        }

        async fn monitored(storage: &Storage, movie_id: i64) -> bool {
            storage
                .movies()
                .by_id(movie_id)
                .await
                .expect("read movie")
                .expect("movie row")
                .movie
                .monitored
        }
    }
}
