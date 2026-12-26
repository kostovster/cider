//! The [`RequestOps`] composite port — the object-safe seam the request /
//! admin handlers build a `cider_requests::RequestService` from.
//!
//! Handlers extract `Option<Arc<dyn RequestOps>>` from `ApiState`. `None` means
//! no metadata provider is configured, and the request endpoints answer `503`.

use std::sync::Arc;

use cider_common::detached;
use cider_common::error::CiderError;
use cider_core::Request;
use cider_events::{EventBus, LibraryPublisher};
use cider_requests::{RequestError, RequestLibrary, RequestMetadata, RequestService};
use cider_storage::Storage;

/// The reason the request portal refuses while no metadata provider is
/// configured, naming the setting that enables it.
pub(crate) const PORTAL_DISABLED: &str =
    "request portal disabled: set a TMDB API key in Settings → Media servers";

/// The request-orchestration collaborators the request / admin handlers need,
/// bundled behind one object-safe port.
pub trait RequestOps: Send + Sync {
    /// The metadata-existence port (TMDB title lookup).
    fn metadata(&self) -> &dyn RequestMetadata;
    /// The library port: finds or adds an approved target with nothing of it
    /// monitored, holds a title, and starts its search.
    fn library(&self) -> &dyn RequestLibrary;
    /// The library-change publish port a successful approval add pushes a
    /// `library.update` frame through.
    fn library_publisher(&self) -> &dyn LibraryPublisher;
}

/// Extract the wired [`RequestOps`], or a fail-closed `503` when no metadata
/// provider is configured.
///
/// # Errors
/// Returns [`CiderError::Unavailable`] when `ops` is `None`.
pub fn require_request_ops(
    ops: Option<&Arc<dyn RequestOps>>,
) -> Result<&Arc<dyn RequestOps>, CiderError> {
    ops.ok_or(CiderError::Unavailable(PORTAL_DISABLED))
}

pub(crate) fn request_service<'a>(
    storage: &'a Storage,
    bus: &'a EventBus,
    ops: &'a Arc<dyn RequestOps>,
) -> RequestService<'a> {
    RequestService::new(
        storage,
        bus,
        ops.metadata(),
        ops.library(),
        ops.library_publisher(),
    )
}

/// Run a request's `change` to its end, also once nobody waits for the answer.
/// A refusal is an answer, so one nobody waits for is no failure to log.
pub(crate) async fn run_to_end<F>(change: F) -> Result<Request, CiderError>
where
    F: Future<Output = Result<Request, RequestError>> + Send + 'static,
{
    detached::run(async move {
        match change.await.map_err(CiderError::from) {
            Err(refusal) if refusal.is_refusal() => Ok(Err(refusal)),
            ended => ended.map(Ok),
        }
    })
    .await
    .flatten()
}
