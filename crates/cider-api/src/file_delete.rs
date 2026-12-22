//! What the file deletes share, and the title deletes' one query.
//!
//! The movie, episode and track file deletes share the disk removal confined
//! to root folders, the blocklist entry for the file's release, the outcome
//! they answer and the log of a committed delete; the four title deletes
//! share [`DeleteTitleParams`].

use std::path::PathBuf;

#[cfg(test)]
use axum::extract::Query;
#[cfg(test)]
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::MediaType;
use cider_import::{ImportError, TitleLevel};
use cider_storage::{GrabRecord, NewBlocklistEntry, OnDelete, Storage, StorageError};
use jiff::Timestamp;
use serde::Deserialize;

use crate::movie_routes::error;

// Distinct from the reconciler's own reasons so an operator reading the list can tell a release they rejected from one the reconciler retired.
const REASON_OPERATOR_DELETE: &str = "deleted by operator";

/// Query parameters shared by the four title deletes: `DELETE /api/movies/{id}`,
/// `/api/series/{id}`, `/api/artists/{id}` and `/api/albums/{id}`. Any other
/// key answers 400.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct DeleteTitleParams {
    /// When `true`, also remove the title's files from disk; when absent or
    /// `false`, only the database rows are removed.
    #[serde(default)]
    pub delete_files: bool,
}

/// Query parameters shared by the three `DELETE .../files/{file_id}` routes.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DeleteFileParams {
    /// The `path` of the file the caller listed, echoed back byte for byte.
    /// Required: file ids are reused once freed (an upgrade replaces a file and
    /// its successor can take the same id), so the id alone can name a file
    /// the caller never listed. A row whose path differs answers 404 and
    /// nothing is deleted.
    pub path: String,
    /// When `true`, also remove the file from disk; when absent or `false`,
    /// only the database row is removed. Defaults to `false`.
    #[serde(default)]
    pub delete_from_disk: bool,
    /// When `true`, also blocklist the release the deleted file was imported
    /// from, so the acquisition loops do not grab it again for this target.
    /// Defaults to `false`: deleting a *good* file (upgrade housekeeping) must
    /// not poison the release.
    #[serde(default)]
    pub blocklist_release: bool,
}

#[cfg(test)]
impl DeleteFileParams {
    /// The delete's query as the page sends it: the two flags plus the path of
    /// the file row the page listed, parsed by the route's extractor.
    // allow-reason: a test-only builder whose query is well-formed by construction
    #[allow(clippy::expect_used)]
    pub(crate) fn echoing(
        delete_from_disk: bool,
        blocklist_release: bool,
        path: &str,
    ) -> AppQuery<Self> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("delete_from_disk", &delete_from_disk.to_string())
            .append_pair("blocklist_release", &blocklist_release.to_string())
            .append_pair("path", path)
            .finish();
        let Query(params) = Query::try_from_uri(
            &format!("/files?{query}")
                .parse()
                .expect("a valid request uri"),
        )
        .expect("the delete query parses");
        AppQuery::new(params)
    }
}

/// Where the release a deleted file came from was found, for a delete that
/// asked to blocklist it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseOrigin {
    /// The grab the file row records as its landing grab, no longer open.
    Linked(GrabRecord),
    /// The file row records no grab, and the caller's per-media inference
    /// found this one.
    Inferred(GrabRecord),
    /// No release to blocklist.
    Unresolved(Unresolved),
}

impl ReleaseOrigin {
    #[must_use]
    const fn grab(&self) -> Option<&GrabRecord> {
        match self {
            Self::Linked(grab) | Self::Inferred(grab) => Some(grab),
            Self::Unresolved(_) => None,
        }
    }
}

/// Why a delete that asked to blocklist found no release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unresolved {
    /// The file records grab `grab_id`, but no grab row carries that id. The
    /// link names the file's own release, so no other grab is inferred.
    LinkedGrabMissing {
        /// The grab id the file row records.
        grab_id: i64,
    },
    /// The file records grab `grab_id`, which is still open: its download is
    /// still in the client, and would land the file again on the next import
    /// tick whatever the blocklist said.
    LinkedGrabOpen {
        /// The grab id the file row records.
        grab_id: i64,
    },
    /// The file records no grab and the inference found none.
    NoneInferred,
}

/// The release a deleted file came from, `None` unless `params` asks to
/// blocklist it.
///
/// A file linked to grab `grab_id` resolves through that grab alone:
/// [`ReleaseOrigin::Linked`] once it has left the open state, else
/// [`ReleaseOrigin::Unresolved`]; an unlinked one through `infer`, run only then.
///
/// # Errors
/// The [`StorageError`] of the grab read, or the one `infer` returns.
pub async fn resolve_origin<Infer, Inference>(
    storage: &Storage,
    params: &DeleteFileParams,
    grab_id: Option<i64>,
    infer: Infer,
) -> Result<Option<ReleaseOrigin>, StorageError>
where
    Infer: FnOnce() -> Inference,
    Inference: Future<Output = Result<Option<GrabRecord>, StorageError>>,
{
    if !params.blocklist_release {
        return Ok(None);
    }
    match grab_id {
        Some(grab_id) => storage
            .grab_history()
            .by_id(grab_id)
            .await
            .map(|grab| match grab {
                Some(grab) if grab.is_terminal() => ReleaseOrigin::Linked(grab),
                Some(_open) => ReleaseOrigin::Unresolved(Unresolved::LinkedGrabOpen { grab_id }),
                None => ReleaseOrigin::Unresolved(Unresolved::LinkedGrabMissing { grab_id }),
            }),
        None => infer().await.map(|grab| {
            grab.map_or(
                ReleaseOrigin::Unresolved(Unresolved::NoneInferred),
                ReleaseOrigin::Inferred,
            )
        }),
    }
    .map(Some)
}

/// Commit a resolved file delete: its blocklist entry, the file's removal from
/// disk when asked, then `record`, the repo's recorded delete, given the
/// delete's time and that entry.
///
/// # Errors
/// The disk removal's error; [`CiderError::NotFound`] when `record` removed no
/// row; `record`'s storage error, mapped through [`CiderError::from`].
pub(crate) async fn commit<Record>(
    storage: &Storage,
    media: MediaType,
    file_id: i64,
    path: &str,
    params: &DeleteFileParams,
    origin: Option<&ReleaseOrigin>,
    record: Record,
) -> Result<DeleteFileOutcome, CiderError>
where
    Record: AsyncFnOnce(Timestamp, Option<OnDelete<'_>>) -> Result<bool, StorageError>,
{
    let now = Timestamp::now();
    let blocklist_entry = blocklist_origin(params, origin.and_then(ReleaseOrigin::grab), now);
    if params.delete_from_disk {
        remove_from_disk(storage, media, path).await?;
    }
    require_committed(
        record(now, blocklist_entry.as_ref().map(OnDelete::Blocklist)).await,
        file_id,
        path,
        params,
    )?;
    Ok(DeleteFileOutcome::blocklisting(
        params,
        blocklist_entry.as_ref(),
    ))
}

async fn remove_from_disk(
    storage: &Storage,
    media: MediaType,
    path: &str,
) -> Result<(), CiderError> {
    let roots = storage.root_folders().paths_for(media).await?;
    cider_import::delete_from_library(TitleLevel::of_file(media), roots, vec![PathBuf::from(path)])
        .await
        .map_err(|err| error::map_import_error(ImportError::from(err)))
}

/// Log a committed manual file delete.
///
/// Call it only once the delete has committed, so a delete that failed
/// never logs as done.
pub fn trace(
    media: &str,
    target_id: i64,
    file_id: i64,
    path: &str,
    params: &DeleteFileParams,
    origin: Option<&ReleaseOrigin>,
) {
    tracing::info!(
        media,
        target_id,
        file_id,
        path,
        delete_from_disk = params.delete_from_disk,
        blocklist_release = params.blocklist_release,
        "operator deleted an imported file"
    );
    match origin {
        Some(ReleaseOrigin::Linked(grab)) => {
            trace_blocklisted(media, file_id, path, "linked", grab);
        }
        Some(ReleaseOrigin::Inferred(grab)) => {
            trace_blocklisted(media, file_id, path, "inferred", grab);
        }
        Some(ReleaseOrigin::Unresolved(reason)) => tracing::info!(
            media,
            file_id,
            path,
            resolution = "unresolved",
            ?reason,
            "no release to blocklist for the deleted file"
        ),
        None => {}
    }
}

fn trace_blocklisted(media: &str, file_id: i64, path: &str, resolution: &str, grab: &GrabRecord) {
    tracing::info!(
        media,
        file_id,
        path,
        resolution,
        grab_id = grab.id,
        release_id = %grab.release_id,
        "blocklisted the deleted file's release at the operator's request"
    );
}

fn blocklist_origin(
    params: &DeleteFileParams,
    grab: Option<&GrabRecord>,
    now: Timestamp,
) -> Option<NewBlocklistEntry> {
    grab.filter(|_grab| params.blocklist_release)
        .map(|grab| NewBlocklistEntry {
            release_id: grab.release_id.clone(),
            title: Some(grab.title.clone()),
            target: grab.media_target,
            reason: REASON_OPERATOR_DELETE.to_owned(),
            indexer: grab.indexer.clone(),
            blocklisted_at: now.as_second(),
        })
}

/// Turn the storage delete's result into the route's.
///
/// `Ok(false)` — the row was removed, replaced or re-linked after the route
/// resolved it — is a 404 with nothing written. A storage failure maps through
/// [`CiderError::from`] with the database unchanged, and a retry completes the
/// delete. Either way, with `delete_from_disk` the disk file may already be
/// gone, so the outcome is also logged at `warn` naming the file.
///
/// # Errors
/// [`CiderError::NotFound`] when no row matched, or the storage error mapped
/// through [`CiderError::from`].
pub fn require_committed(
    result: Result<bool, StorageError>,
    file_id: i64,
    path: &str,
    params: &DeleteFileParams,
) -> Result<(), CiderError> {
    match result {
        Ok(true) => Ok(()),
        Ok(false) => {
            if params.delete_from_disk {
                tracing::warn!(
                    file_id,
                    path,
                    "a deleted file left the disk but its row was already removed, \
                     replaced or re-linked; nothing was recorded"
                );
            }
            Err(CiderError::NotFound)
        }
        Err(err) => {
            if params.delete_from_disk {
                tracing::warn!(
                    file_id,
                    path,
                    error = %err,
                    "a deleted file left the disk but its database delete failed; nothing \
                     was recorded, and retrying the delete completes it"
                );
            }
            Err(CiderError::from(err))
        }
    }
}

/// What a file delete did, so an explicit operator opt-in cannot silently do
/// nothing.
///
/// The opt-in can fail to find anything to act on — a manually imported file, or
/// a grab predating the typed link, has no originating release. That outcome is
/// reported rather than swallowed behind a 204: the operator ticked a box, and
/// "the release is now blocked" and "there was no release to block" are
/// different answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct DeleteFileOutcome {
    /// Whether the originating release was blocklisted. Always `false` when the
    /// caller did not ask for it.
    pub blocklisted: bool,
    /// Whether the caller asked to blocklist but no originating release could be
    /// resolved — the request succeeded, the opt-in did not apply.
    pub blocklist_unresolved: bool,
}

impl DeleteFileOutcome {
    #[must_use]
    const fn blocklisting(
        params: &DeleteFileParams,
        blocklist_entry: Option<&NewBlocklistEntry>,
    ) -> Self {
        Self {
            blocklisted: blocklist_entry.is_some(),
            blocklist_unresolved: params.blocklist_release && blocklist_entry.is_none(),
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use axum::extract::Query;
    use axum::http::Uri;
    use cider_common::error::CiderError;
    use cider_core::{GrabStatus, GrabTargetKind};
    use cider_storage::{GrabRecord, GrabTarget, GrabbedBy};
    use jiff::Timestamp;

    use super::{DeleteFileParams, blocklist_origin, require_committed};

    #[test]
    fn a_delete_that_echoes_no_listed_path_is_refused() {
        // The file id alone can name a file the page never listed (ids are
        // reused), so the listed file's path is a required parameter; the route
        // answers 400 before any row is read.
        let uri: Uri = "/api/movies/1/files/2?delete_from_disk=true&blocklist_release=true"
            .parse()
            .expect("a valid request uri");

        assert!(
            Query::<DeleteFileParams>::try_from_uri(&uri).is_err(),
            "a delete query without the listed file's path does not parse",
        );
    }

    #[test]
    fn a_resolved_grab_blocklists_nothing_without_the_opt_in() {
        let grab = GrabRecord {
            id: 3,
            release_id: "rid-landed".to_owned(),
            title: "The Odyssey 2026 1080p WEBRip".to_owned(),
            indexer: Some("rutracker".to_owned()),
            download_client: 1,
            external_id: Some("hash".to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 1,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Imported,
            grabbed_at: 2,
            last_progress_at: None,
            last_waiting_at: None,
            failure_reason: None,
        };
        let entry = blocklist_origin(
            &DeleteFileParams {
                path: "/data/movies/kept.mkv".to_owned(),
                delete_from_disk: false,
                blocklist_release: false,
            },
            Some(&grab),
            Timestamp::now(),
        );
        assert_eq!(
            None, entry,
            "a delete the operator did not opt in for writes no blocklist entry"
        );
    }

    #[test]
    fn a_row_gone_by_the_time_the_delete_runs_answers_404() {
        // The route cannot stage this race, since nothing runs between its read
        // and the transaction; the storage unit of work reports it as `false`.
        // The `warn!` a disk delete adds is not captured: tracing caches callsite
        // interest globally, so capture is only reliable in a serialized lane,
        // which this crate does not have.
        for delete_from_disk in [true, false] {
            let result = require_committed(
                Ok(false),
                7,
                "/data/movies/gone.mkv",
                &DeleteFileParams {
                    path: "/data/movies/gone.mkv".to_owned(),
                    delete_from_disk,
                    blocklist_release: false,
                },
            );
            assert!(
                matches!(result, Err(CiderError::NotFound)),
                "a row removed or replaced mid-delete is a 404 (delete_from_disk={delete_from_disk}), got {result:?}"
            );
        }
    }
}
