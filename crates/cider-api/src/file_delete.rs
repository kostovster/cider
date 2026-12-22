//! What the file deletes share, and the title deletes' one query.
//!
//! The movie, episode and track file deletes share the disk removal confined
//! to root folders, the blocklist entry for the file's release, the outcome
//! they answer, the log of a committed delete and the search for another copy;
//! the four title deletes share [`DeleteTitleParams`].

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
use crate::search_missing::{self, SearchMissingSummary};
use crate::ws::{EventHub, LibraryChange};

// Distinct from the reconciler's own reasons so an operator reading the list can tell a release they rejected from one the reconciler retired.
const REASON_OPERATOR_DELETE: &str = "deleted by operator";

// The size every file the route tests seed records.
#[cfg(test)]
const TEST_FILE_SIZE: &str = "5";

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
    /// The `size_bytes` of the file the caller listed. Required: a copy that
    /// replaced the file can take both its id and its path. A row of another
    /// size answers 404 and nothing is deleted.
    pub size_bytes: u64,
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
    /// When `true`, get another copy: the file leaves the disk and its release
    /// is blocklisted, whatever the two flags above say, the movie, every
    /// episode the file backed or the track's album is monitored, and its
    /// search for missing starts on a task of its own. Defaults to `false`.
    #[serde(default)]
    pub get_another_copy: bool,
}

impl DeleteFileParams {
    /// Whether the caller listed a file at `path` of `size_bytes`.
    pub(crate) fn echo(&self, path: &str, size_bytes: u64) -> bool {
        self.path == path && self.size_bytes == size_bytes
    }

    pub(crate) const fn purpose(&self) -> DeletePurpose {
        if self.get_another_copy {
            DeletePurpose::GetAnother
        } else {
            DeletePurpose::Delete {
                from_disk: self.delete_from_disk,
                blocklist: self.blocklist_release,
            }
        }
    }
}

/// What the delete of one file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletePurpose {
    /// The file goes from the library.
    Delete {
        /// Whether it leaves the disk too.
        from_disk: bool,
        /// Whether its release is blocklisted.
        blocklist: bool,
    },
    /// Another copy takes its place: the file leaves the disk, its release is
    /// blocklisted and what it backed is monitored and searched.
    GetAnother,
}

impl DeletePurpose {
    pub(crate) const fn leaves_disk(self) -> bool {
        match self {
            Self::Delete { from_disk, .. } => from_disk,
            Self::GetAnother => true,
        }
    }

    const fn blocklists(self) -> bool {
        match self {
            Self::Delete { blocklist, .. } => blocklist,
            Self::GetAnother => true,
        }
    }

    pub(crate) const fn gets_another(self) -> bool {
        matches!(self, Self::GetAnother)
    }

    fn asked(self, entry: Option<&NewBlocklistEntry>) -> Option<OnDelete<'_>> {
        match self {
            Self::Delete { .. } => entry.map(OnDelete::Blocklist),
            Self::GetAnother => Some(OnDelete::GetAnother(entry)),
        }
    }
}

#[cfg(test)]
impl DeleteFileParams {
    /// The delete's query as the page sends it: the two flags plus the path and
    /// size of the file row the page listed, parsed by the route's extractor.
    pub(crate) fn echoing(
        delete_from_disk: bool,
        blocklist_release: bool,
        path: &str,
    ) -> AppQuery<Self> {
        Self::queried(&[
            ("delete_from_disk", &delete_from_disk.to_string()),
            ("blocklist_release", &blocklist_release.to_string()),
            ("size_bytes", TEST_FILE_SIZE),
            ("path", path),
        ])
    }

    /// The query of a delete that asks for another copy, whose two other flags
    /// stay at their defaults.
    pub(crate) fn getting_another(path: &str, size_bytes: u64) -> AppQuery<Self> {
        Self::queried(&[
            ("get_another_copy", "true"),
            ("size_bytes", &size_bytes.to_string()),
            ("path", path),
        ])
    }

    // allow-reason: a test-only builder whose query is well-formed by construction
    #[allow(clippy::expect_used)]
    fn queried(pairs: &[(&str, &str)]) -> AppQuery<Self> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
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

/// The release a deleted file came from, `None` unless `purpose` blocklists
/// it.
///
/// A file linked to grab `grab_id` resolves through that grab alone:
/// [`ReleaseOrigin::Linked`] once it has left the open state, else
/// [`ReleaseOrigin::Unresolved`]; an unlinked one through `infer`, run only then.
///
/// # Errors
/// The [`StorageError`] of the grab read, or the one `infer` returns.
pub async fn resolve_origin<Infer, Inference>(
    storage: &Storage,
    purpose: DeletePurpose,
    grab_id: Option<i64>,
    infer: Infer,
) -> Result<Option<ReleaseOrigin>, StorageError>
where
    Infer: FnOnce() -> Inference,
    Inference: Future<Output = Result<Option<GrabRecord>, StorageError>>,
{
    if !purpose.blocklists() {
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

/// Commit a resolved file delete: the file's removal from disk when `purpose`
/// takes it, then `record`, the repo's recorded delete, given the delete's time
/// and what it writes beside the delete.
///
/// # Errors
/// The disk removal's error; [`CiderError::NotFound`] when `record` removed no
/// row; `record`'s storage error, mapped through [`CiderError::from`].
pub(crate) async fn commit<Record>(
    storage: &Storage,
    media: MediaType,
    file_id: i64,
    path: &str,
    purpose: DeletePurpose,
    origin: Option<&ReleaseOrigin>,
    record: Record,
) -> Result<DeleteFileOutcome, CiderError>
where
    Record: AsyncFnOnce(Timestamp, Option<OnDelete<'_>>) -> Result<bool, StorageError>,
{
    let now = Timestamp::now();
    let blocklist_entry = blocklist_origin(purpose, origin.and_then(ReleaseOrigin::grab), now);
    if purpose.leaves_disk() {
        remove_from_disk(storage, media, path).await?;
    }
    require_committed(
        record(now, purpose.asked(blocklist_entry.as_ref())).await,
        file_id,
        path,
        purpose,
    )?;
    Ok(DeleteFileOutcome::blocklisting(
        purpose,
        blocklist_entry.as_ref(),
    ))
}

/// Start the search for another copy of the title `id` a deleted file was of,
/// on a task of its own, and publish `change` once it ended.
///
/// Call it only once the delete has committed, so the search finds the title
/// wanted and its release blocklisted.
pub(crate) fn search_again<F>(
    media: MediaType,
    id: i64,
    hub: EventHub,
    change: LibraryChange,
    search: F,
) where
    F: Future<Output = Result<Option<SearchMissingSummary>, ImportError>> + Send + 'static,
{
    search_missing::start_after_add(media, id, async move {
        let summary = search.await;
        hub.publish_library(change);
        summary
    });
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
    purpose: DeletePurpose,
    origin: Option<&ReleaseOrigin>,
) {
    tracing::info!(
        media,
        target_id,
        file_id,
        path,
        delete_from_disk = purpose.leaves_disk(),
        blocklist_release = purpose.blocklists(),
        get_another_copy = purpose.gets_another(),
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
    purpose: DeletePurpose,
    grab: Option<&GrabRecord>,
    now: Timestamp,
) -> Option<NewBlocklistEntry> {
    grab.filter(|_grab| purpose.blocklists())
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
/// delete. Either way a file the delete takes off the disk may already be gone,
/// so the outcome is also logged at `warn` naming the file.
///
/// # Errors
/// [`CiderError::NotFound`] when no row matched, or the storage error mapped
/// through [`CiderError::from`].
pub fn require_committed(
    result: Result<bool, StorageError>,
    file_id: i64,
    path: &str,
    purpose: DeletePurpose,
) -> Result<(), CiderError> {
    match result {
        Ok(true) => Ok(()),
        Ok(false) => {
            if purpose.leaves_disk() {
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
            if purpose.leaves_disk() {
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
        purpose: DeletePurpose,
        blocklist_entry: Option<&NewBlocklistEntry>,
    ) -> Self {
        Self {
            blocklisted: blocklist_entry.is_some(),
            blocklist_unresolved: purpose.blocklists() && blocklist_entry.is_none(),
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

    use super::{DeleteFileParams, DeletePurpose, blocklist_origin, require_committed};

    #[test]
    fn a_delete_that_does_not_echo_the_listed_file_is_refused() {
        // The file id alone can name a file the page never listed (ids are
        // reused, and so is the path of a file a picked copy replaced), so the
        // listed file's path and size are required; the route answers 400
        // before any row is read.
        for echoed in ["size_bytes=5", "path=/data/movies/a.mkv"] {
            let uri: Uri = format!("/api/movies/1/files/2?get_another_copy=true&{echoed}")
                .parse()
                .expect("a valid request uri");

            assert!(
                Query::<DeleteFileParams>::try_from_uri(&uri).is_err(),
                "a delete query with only {echoed} does not parse",
            );
        }
    }

    #[test]
    fn getting_another_copy_takes_the_file_off_the_disk_whatever_the_other_flags_say() {
        let purposes = [(false, false), (true, false), (false, true), (true, true)].map(
            |(delete_from_disk, blocklist_release)| {
                DeleteFileParams {
                    path: "/data/movies/a.mkv".to_owned(),
                    size_bytes: 5,
                    delete_from_disk,
                    blocklist_release,
                    get_another_copy: true,
                }
                .purpose()
            },
        );

        assert_eq!([DeletePurpose::GetAnother; 4], purposes);
        assert!(
            DeletePurpose::GetAnother.leaves_disk() && DeletePurpose::GetAnother.blocklists(),
            "a kept file would hold the next copy's name, an unblocked release come back"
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
            DeletePurpose::Delete {
                from_disk: true,
                blocklist: false,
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
        for purpose in [
            DeletePurpose::Delete {
                from_disk: true,
                blocklist: false,
            },
            DeletePurpose::Delete {
                from_disk: false,
                blocklist: false,
            },
            DeletePurpose::GetAnother,
        ] {
            let result = require_committed(Ok(false), 7, "/data/movies/gone.mkv", purpose);
            assert!(
                matches!(result, Err(CiderError::NotFound)),
                "a row removed or replaced mid-delete is a 404 ({purpose:?}), got {result:?}"
            );
        }
    }
}
