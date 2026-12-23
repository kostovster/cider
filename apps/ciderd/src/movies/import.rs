//! The movie import loop's leg: the completed downloads it takes into the library
//! and what becomes of the grabs behind them.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_api::EventHub;
use cider_core::{MediaType, QualityTier, TmdbId};
use cider_download::{DownloadClient, QueueState};
use cider_import::{ImportError, ImportOutcome, ImportPipeline, MatchHint, settle};
use cider_storage::Storage;

use crate::acquire::{self, ClaimedGrab, LoopClaim, import_loop, loop_claim};
use crate::reconcile::{Refused, UnusableContent};
use crate::requests::RequestCollaborators;

use super::{LOOP_KIND, MovieCollaborators};

#[async_trait]
impl import_loop::ImportLeg for Arc<MovieCollaborators> {
    const MEDIA: MediaType = MediaType::Movies;
    const LABEL: &'static str = LOOP_KIND;
    type Carry = ();

    fn storage(&self) -> &Storage {
        &self.storage
    }

    async fn clients(&self) -> Result<Vec<acquire::EnabledClient>, ImportError> {
        acquire::enabled_video_clients(&self.storage, &self.adapter_cache).await
    }

    async fn import_client(
        &self,
        client_id: i64,
        client: &dyn DownloadClient,
        _ticks: &mut (),
    ) -> Result<BTreeSet<i64>, ImportError> {
        import_completed_with_client(self, client_id, client).await
    }
}

impl MovieCollaborators {
    fn import_pipeline(&self) -> ImportPipeline<'_> {
        ImportPipeline::new(
            &self.storage,
            &self.events,
            &self.notifiers,
            self.adoptions.clone(),
        )
        .measured_by(self.lengths.as_ref())
    }

    fn request_collaborators(self: &Arc<Self>) -> RequestCollaborators {
        RequestCollaborators::new(
            self.storage.clone(),
            Arc::clone(&self.events),
            Some(Arc::clone(self)),
            None,
            // The reconciles only move a request's status: nothing goes out, and
            // nobody listens here.
            EventHub::new(),
        )
    }
}

// The client is a parameter so the loop-level tests can inject a fake and see its
// remove-on-import; `acquire::settled_queue` decides when the tick defers.
async fn import_completed_with_client(
    collaborators: &Arc<MovieCollaborators>,
    download_client_id: i64,
    download_client: &dyn DownloadClient,
) -> Result<BTreeSet<i64>, ImportError> {
    let mut changed = BTreeSet::new();
    let Some(items) =
        acquire::settled_queue("movie", &collaborators.storage, download_client).await?
    else {
        return Ok(changed);
    };
    let completed: Vec<String> = items
        .into_iter()
        .filter(|item| item.state == QueueState::Completed)
        .map(|item| item.handle.external_id)
        .collect();
    if completed.is_empty() {
        return Ok(changed);
    }
    let pipeline = collaborators.import_pipeline();
    let now = Timestamp::now();
    let mut imported_tmdbs = std::collections::BTreeSet::new();
    for external_id in completed {
        // Resolve the recorded grab target. A download grabbed for a series /
        // album belongs to the TV / music loop, so skip it here rather than
        // fail its movie title-match (the cross-loop noise). A movie target
        // pins the match by id (the torrent name need not match the library
        // title); an untargeted download (an external add, or a pre-link grab)
        // falls back to the title+year match.
        let claimed = match loop_claim(
            &collaborators.storage,
            download_client_id,
            &external_id,
            MediaType::Movies,
        )
        .await
        {
            LoopClaim::Claim(claimed) => Some(claimed),
            LoopClaim::Untargeted(_) => None,
            // Already imported or retired: the disposition is decided, and this
            // loop's only remaining work would be to take it again.
            LoopClaim::Terminal(_) | LoopClaim::Skip => continue,
        };
        let hint = MatchHint {
            movie_id: claimed.as_deref().map(|claimed| claimed.target_id),
            grab_id: claimed.as_deref().map(|claimed| claimed.record.id),
        };
        match pipeline
            .on_download_complete(download_client, &external_id, &hint, now)
            .await
        {
            Ok(outcomes) => {
                tracing::debug!(
                    external_id = %external_id,
                    imported = outcomes.len(),
                    "import loop processed completed download",
                );
                let landed = landed_movie_ids(&outcomes);
                changed.extend(landed.iter().copied());
                if !landed.is_empty() || (claimed.is_some() && already_held(&outcomes)) {
                    // A movie is its typed grab's one child, so the landed file,
                    // or the library's identical one, fully satisfies that grab;
                    // an untargeted download covers no library title, so nothing
                    // says what else it holds.
                    acquire::shared::finalize_imported(
                        &collaborators.storage,
                        LOOP_KIND,
                        download_client,
                        &external_id,
                        claimed
                            .as_deref()
                            .and_then(|claimed| claimed.record.media_target),
                        now,
                        std::future::ready(claimed.is_some()),
                    )
                    .await;
                    // Only a grab's import unmonitors at the cutoff, never a
                    // download cider did not grab.
                    if claimed.is_some() {
                        for movie_id in landed {
                            crate::acquire::auto_unmonitor::after_movie_import(
                                &collaborators.storage,
                                movie_id,
                                now,
                            )
                            .await;
                        }
                    }
                }
                imported_tmdbs
                    .extend(imported_movie_tmdbs(&collaborators.storage, &outcomes).await);
            }
            Err(err) => {
                handle_failed_import(
                    &collaborators.storage,
                    download_client,
                    claimed.as_deref(),
                    &external_id,
                    err,
                    now,
                )
                .await;
            }
        }
    }
    if !imported_tmdbs.is_empty() {
        crate::requests::reconcile_imports(
            &collaborators.request_collaborators(),
            &collaborators.events,
            imported_tmdbs
                .into_iter()
                .map(|tmdb_id| cider_requests::ImportedTarget::Movie { tmdb_id }),
        )
        .await;
    }
    Ok(changed)
}

fn already_held(outcomes: &[ImportOutcome]) -> bool {
    outcomes
        .iter()
        .any(|outcome| matches!(outcome, ImportOutcome::SkippedIdentical { .. }))
        && !outcomes
            .iter()
            .any(|outcome| matches!(outcome, ImportOutcome::Conflict { .. }))
}

fn landed_movie_ids(outcomes: &[ImportOutcome]) -> std::collections::BTreeSet<i64> {
    outcomes
        .iter()
        .filter_map(ImportOutcome::landed_movie_id)
        .collect()
}

// A lookup failure is logged and skipped — the reconcile is best-effort and must not abort the import tick.
async fn imported_movie_tmdbs(
    storage: &Storage,
    outcomes: &[ImportOutcome],
) -> std::collections::BTreeSet<TmdbId> {
    let mut tmdbs = std::collections::BTreeSet::new();
    for movie_id in landed_movie_ids(outcomes) {
        match storage.movies().by_id(movie_id).await {
            Ok(Some(tracked)) => {
                tmdbs.insert(tracked.movie.tmdb_id);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(movie_id, error = %err, "resolve imported movie tmdb for reconcile");
            }
        }
    }
    tmdbs
}

// A claimed download no better than the movie's file brings the movie nothing,
// so its grab ends as imported and the download leaves its client, as TV's
// import does with a file its episode already holds.
async fn end_no_better_grab(
    storage: &Storage,
    client: &dyn DownloadClient,
    claimed: &ClaimedGrab,
    candidate: QualityTier,
    external_id: &str,
    now: Timestamp,
) {
    match storage.movie_files().by_movie(claimed.target_id).await {
        Ok(files) => tracing::info!(
            external_id = %external_id,
            grab_id = claimed.record.id,
            movie_id = claimed.target_id,
            release = %cider_common::redact::log_excerpt(&claimed.record.title),
            candidate = candidate.as_str(),
            held = ?settle::held_tiers(&files).map(QualityTier::as_str).collect::<Vec<_>>(),
            "movie import loop ended a grab whose download is no better than the movie's file; the download leaves its client",
        ),
        Err(err) => tracing::warn!(
            external_id = %external_id,
            grab_id = claimed.record.id,
            movie_id = claimed.target_id,
            release = %cider_common::redact::log_excerpt(&claimed.record.title),
            candidate = candidate.as_str(),
            error = %err,
            "movie import loop ended a grab whose download is no better than the movie's file, but could not read the files it holds",
        ),
    }
    acquire::shared::finalize_imported(
        storage,
        LOOP_KIND,
        client,
        external_id,
        claimed.record.media_target,
        now,
        std::future::ready(true),
    )
    .await;
}

// An untargeted download answering `NoMediaFile` or `NoMovieMatch` may be
// another loop's, so only a claimed one retires.
async fn handle_failed_import(
    storage: &Storage,
    client: &dyn DownloadClient,
    claimed: Option<&ClaimedGrab>,
    external_id: &str,
    err: ImportError,
    now: Timestamp,
) {
    match (err, claimed) {
        (
            ImportError::NotAnUpgrade { candidate, .. }
            | ImportError::CutoffSatisfied { candidate, .. },
            Some(claimed),
        ) => {
            end_no_better_grab(storage, client, claimed, candidate, external_id, now).await;
        }
        (err @ ImportError::NoMediaFile { .. }, Some(claimed)) => {
            let content = UnusableContent::NoVideoFile;
            retire_unusable_movie_grab(storage, claimed, content, &err, external_id, now).await;
        }
        (err @ ImportError::ImplausibleForRuntime { .. }, Some(claimed)) => {
            let content = UnusableContent::TooSmallForRuntime;
            retire_unusable_movie_grab(storage, claimed, content, &err, external_id, now).await;
        }
        (err @ ImportError::LengthRefused { refusal, .. }, Some(claimed)) => {
            let content = UnusableContent::Length(refusal);
            retire_unusable_movie_grab(storage, claimed, content, &err, external_id, now).await;
        }
        (err @ (ImportError::NoMediaFile { .. } | ImportError::NoMovieMatch { .. }), _) => {
            tracing::debug!(
                external_id = %external_id,
                error = %err,
                "movie import loop skipped a completed download it does not own",
            );
        }
        (ImportError::MovieNotFound { id }, Some(claimed)) if claimed.target_id == id => {
            // The movie's delete retired this grab in its own transaction.
            tracing::debug!(
                external_id = %external_id,
                grab_id = claimed.record.id,
                movie_id = id,
                "movie import loop skipped a completed download whose movie was deleted",
            );
        }
        (err @ ImportError::GrabEnded { .. }, _) => {
            tracing::debug!(
                external_id = %external_id,
                error = %err,
                "movie import loop skipped a completed download nothing waits for any more",
            );
        }
        (err, _) => {
            tracing::warn!(
                external_id = %external_id,
                error = %err,
                "import loop could not import a completed download",
            );
        }
    }
}

async fn retire_unusable_movie_grab(
    storage: &Storage,
    claimed: &ClaimedGrab,
    content: UnusableContent,
    err: &ImportError,
    external_id: &str,
    now: Timestamp,
) {
    match crate::reconcile::retire_refused_grab(
        storage,
        &claimed.record,
        Refused::Unusable(content),
        now,
    )
    .await
    {
        Ok(()) => {
            tracing::warn!(
                external_id = %external_id,
                grab_id = claimed.record.id,
                movie_id = claimed.target_id,
                release_id = %claimed.record.release_id,
                error = %err,
                "movie import loop retired a grab whose completed download it refused; the release is blocklisted and the reconciler removes the download with its files while failed downloads are removed from the client",
            );
        }
        Err(retire_err) => {
            tracing::warn!(external_id = %external_id, error = %retire_err, "movie import loop could not retire a grab whose download it refused");
        }
    }
}

#[cfg(test)]
mod test;
