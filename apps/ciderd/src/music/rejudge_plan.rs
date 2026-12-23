//! `ciderd rejudge-plan`: the plan of the boot re-judge of recorded album
//! files, read from a private copy of the database and printed.

use std::fs::Permissions;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::pin::pin;
use std::sync::atomic::AtomicBool;

use anyhow::{Context as _, Result, anyhow, bail};
use cider_common::signal;
use cider_import::music::rejudge::{Plan, PlannedAction, RejudgeSources};
use cider_import::settle::fingerprint::Program;
use cider_storage::Storage;
use futures_util::future;

use crate::config::CiderdConfig;

// Each machine-readable line opens with it, apart from the log lines around it.
const LINE_LEAD: &str = "rejudge-plan";

const OWNER_ONLY: u32 = 0o700;

const STOPPED: &str = "stopped by a signal before the plan was made";

/// Print the plan for the database `cfg` names, which stays as it is, asking
/// MusicBrainz through the contact its settings row holds.
///
/// # Errors
/// Any failure, or an interruption signal before the plan is made; neither
/// leaves a copy of the database behind.
pub async fn print_rejudge_plan(cfg: CiderdConfig) -> Result<()> {
    let mut stop = pin!(signal::shutdown_signal());
    // Its first poll starts the listening, so from here on no signal ends the
    // process before the folder is removed.
    if future::poll_immediate(&mut stop).await.is_some() {
        bail!(STOPPED);
    }
    let folder = tempfile::Builder::new()
        .permissions(Permissions::from_mode(OWNER_ONLY))
        .tempdir()
        .context("make a folder for the copy of the database")?;
    let path = cfg.storage.path.clone();
    let storage = Storage::open_copy(&path, folder.path())
        .await
        .with_context(|| format!("open a copy of the db at {}", path.display()))?;
    // A signal during the copy waits for it: a copy cut short could still be
    // writing into the folder while that is removed.
    let lines = tokio::select! {
        biased;
        () = &mut stop => Err(anyhow!(STOPPED)),
        lines = lines(cfg, &storage) => lines,
    };
    storage.close().await;
    folder.close().context("remove the copy of the database")?;
    let mut out = std::io::stdout().lock();
    for line in lines? {
        writeln!(out, "{line}").context("write a plan line")?;
    }
    Ok(())
}

async fn lines(mut cfg: CiderdConfig, storage: &Storage) -> Result<Vec<String>> {
    let row = storage
        .metadata_settings()
        .get()
        .await
        .context("read the metadata settings row")?;
    crate::boot_overlay::overlay_metadata(&mut cfg.metadata, &row);
    let provider = crate::adapters::build_musicbrainz(&cfg.metadata.music)
        .map_err(|err| anyhow!(err).context("build the MusicBrainz provider"))?
        .context("no MusicBrainz contact is set, so the music library is not wired")?;
    let fingerprints = std::env::current_exe()
        .map(Program::new)
        .context("read ciderd's own path, which fingerprints the audio")?;
    let stopping = AtomicBool::new(false);
    let plan = Plan::read(&RejudgeSources {
        storage,
        listings: &provider,
        fingerprints: Some(&fingerprints),
        stopping: &stopping,
    })
    .await
    .context("plan the re-judge of recorded album files")?;
    plan.log();
    Ok(plan.actions().iter().map(line).collect())
}

fn line(action: &PlannedAction) -> String {
    let fields = serde_json::json!({
        "action": action.action,
        "file_id": action.file_id,
        "album_id": action.album_id,
        "track_id": action.track_id,
        "path": action.path,
        "file_ms": action.file_ms,
        "track_ms": action.track_ms,
        "target_track_id": action.target_track_id,
        "other_file_id": action.other_file_id,
        "reason": action.reason,
    });
    format!("{LINE_LEAD}\t{fields}")
}
