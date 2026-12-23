//! `RequestService` — the requests orchestrator.
//!
//! It never depends on the peer
//! orchestrators `cider-import` / `cider-search`; the composition root wires
//! thin adapters over their real services to the ports.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jiff::Timestamp;

use cider_common::redact;
use cider_core::{
    GrabTargetKind, Request, RequestStatus, RequestTarget, SeasonDelivery, SeasonPartial, TmdbId,
    TvdbId,
};
use cider_events::{
    Event, EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher, RequestApproved,
    RequestCompleted, RequestCreated, RequestDeclined,
};
use cider_storage::repo::{
    ApprovedTitle, DecideOutcome, NewRequest, RequestDecision, TakeBack, TakenBack, TitleChange,
};
use cider_storage::{Storage, StorageError};

use crate::delivery::SeriesRequestDelivery;
use crate::eligibility::Eligibility;
use crate::error::RequestError;
use crate::ports::{LibraryError, RequestLibrary, RequestMetadata, SeriesListing};

/// Who decided a request — the actor behind an approve / decline, never taken
/// from request input.
///
/// It names the lifecycle event's `approved_by` / `declined_by`. Only
/// [`Self::User`] sets the stored `decided_by` (a `users(id)` reference);
/// [`Self::Auto`] and [`Self::Operator`] store `NULL`, and the event label is
/// what tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approver {
    /// The auto-approve rule fired (a pre-blessed requester). No actor id.
    Auto,
    /// An admin acted through an admin api key or an admin session. Stores a
    /// `NULL` `decided_by`, but is distinct from `Auto` on the event.
    Operator,
    /// A user acted; carries their `users` id, stored as `decided_by`.
    User(i64),
}

impl Approver {
    const fn decided_by(self) -> Option<i64> {
        match self {
            Self::Auto | Self::Operator => None,
            Self::User(id) => Some(id),
        }
    }

    fn label(self) -> String {
        match self {
            Self::Auto => "auto".to_owned(),
            Self::Operator => "operator".to_owned(),
            Self::User(id) => id.to_string(),
        }
    }
}

/// A target identified for reconciliation against the approved requests.
///
/// The request-local projection of an import notification: which library a file
/// landed in and the external id that ties it back to a request target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportedTarget {
    /// A movie file landed; matches a movie request by TMDB id.
    Movie {
        /// TMDB id of the imported movie.
        tmdb_id: TmdbId,
    },
    /// A series episode landed; matches a series request by TVDB id.
    Series {
        /// TVDB id of the imported series.
        tvdb_id: TvdbId,
    },
}

/// A request taken back, as it stood, and what that changed in the library.
#[derive(Debug)]
pub struct UndoneRequest {
    pub request: Request,
    pub undone: TakenBack,
}

/// What one [`RequestService::reconcile_removed_targets`] pass did.
///
/// The requests it returned to `Pending`, and the first failure, if any. A
/// pass can do both when a later return fails after earlier ones committed.
#[derive(Debug)]
#[must_use]
pub struct RemovedTargetsReconcile {
    /// Each request returned to `Pending`, as it stood before the return, so
    /// the decision the return cleared (`decided_at`, `decided_by`) can still
    /// be recorded.
    pub reopened: Vec<Request>,
    /// The first failure of the pass, or `None` when every read and write
    /// succeeded.
    pub error: Option<RequestError>,
}

/// The requests-library orchestrator. Cheap to construct (borrows its
/// collaborators); built per request by the API layer.
pub struct RequestService<'a> {
    storage: &'a Storage,
    events: &'a EventBus,
    metadata: &'a dyn RequestMetadata,
    library: &'a dyn RequestLibrary,
    library_publisher: &'a dyn LibraryPublisher,
}

impl<'a> RequestService<'a> {
    #[must_use]
    pub const fn new(
        storage: &'a Storage,
        events: &'a EventBus,
        metadata: &'a dyn RequestMetadata,
        library: &'a dyn RequestLibrary,
        library_publisher: &'a dyn LibraryPublisher,
    ) -> Self {
        Self {
            storage,
            events,
            metadata,
            library,
            library_publisher,
        }
    }

    /// Submit `requester_id`'s request for `target`, emitting
    /// `cider.request.created.v1`; a requester flagged `auto_approve` gets it
    /// approved at once. `downloading` maps each library title with a download
    /// in flight to its furthest completion fraction.
    ///
    /// # Errors
    /// [`RequestError::UnknownTarget`] for a target nobody knows,
    /// [`RequestError::NotRequestable`] for an ask its eligibility refuses,
    /// [`LibraryError::SeasonNotListed`] for a season nobody lists, else a
    /// collaborator's failure.
    pub async fn create_request(
        &self,
        requester_id: i64,
        target: RequestTarget,
        partial: Option<SeasonPartial>,
        downloading: &HashMap<(GrabTargetKind, i64), f32>,
        now: Timestamp,
    ) -> Result<Request, RequestError> {
        let listing = self.require_listed_target(target).await?;
        let eligibility = Eligibility::read(self.storage, target, downloading, now).await?;
        if !eligibility.admits(partial.as_ref()) {
            return Err(RequestError::NotRequestable);
        }
        if let Some(number) = partial.as_ref().and_then(|asked| {
            asked.season_numbers.iter().copied().find(|number| {
                !listing.seasons.contains(number) && eligibility.season_episodes(*number).is_none()
            })
        }) {
            return Err(LibraryError::SeasonNotListed { number }.into());
        }
        let summary = listing.summary;
        let created = self
            .storage
            .requests()
            .create(&NewRequest {
                requester_id,
                target,
                target_title: summary.title.clone(),
                target_year: summary.year,
                target_poster_url: summary.poster_url.clone(),
                partial,
                created_at: now.as_second(),
            })
            .await?;
        self.emit(Event::RequestCreated(RequestCreated {
            request_id: created.id,
            tmdb_id: event_tmdb_id(target),
            title: summary.title,
            media_type: target.media_type(),
            requested_by: requester_id.to_string(),
        }));
        self.try_auto_approve(created).await
    }

    /// Approve request `id`: add its target to the library, flip it to
    /// `Approved` with what it asks for monitored, emit
    /// `cider.request.approved.v1`, then start the title's search.
    /// `approver` is the authenticated actor: it names the event's
    /// `approved_by`, and only [`Approver::User`] sets the stored `decided_by`.
    ///
    /// The approval commits only after the add succeeds, so a failed add
    /// leaves the request `Pending` and undecided, and a retry adds it then.
    ///
    /// A decline, or a cancel (which deletes the request), that commits while
    /// the add runs wins: the approval is refused and monitors nothing, but the
    /// add has already landed, so the title stays in the library while the
    /// request ends `Declined` or gone.
    ///
    /// # Errors
    /// - [`RequestError::RequestNotFound`] when no request has `id` when the
    ///   call starts, and then nothing is added; or when the request is
    ///   cancelled while the add runs, and then the added title stays in the
    ///   library.
    /// - [`RequestError::IllegalTransition`] when the request is not `Pending`
    ///   (already approved, declined, or completed) when the call starts, and
    ///   then nothing is added; or when a decision commits while the add runs,
    ///   and then the added title stays in the library.
    /// - [`RequestError::Metadata`] / [`RequestError::Storage`] /
    ///   [`RequestError::Library`] on a collaborator failure.
    pub async fn approve_request(
        &self,
        id: i64,
        approver: Approver,
        now: Timestamp,
    ) -> Result<Request, RequestError> {
        let pending = self.require_pending(id, RequestStatus::Approved).await?;
        let title = self.add_to_library(&pending).await?;
        let outcome = self
            .storage
            .requests()
            .approve(id, title, now.as_second(), approver.decided_by())
            .await;
        // A title already there may have just been switched on, so the frame is
        // published after every add rather than only on a fresh insert.
        self.library_publisher.publish_library(LibraryChange::new(
            pending.target.media_type(),
            LibraryChangeAction::Added,
            title.id,
        ));
        let row = decided(outcome?, id, RequestStatus::Approved).inspect_err(|err| {
            if matches!(
                err,
                RequestError::IllegalTransition {
                    from: RequestStatus::Approved,
                    ..
                }
            ) {
                tracing::debug!(
                    request_id = id,
                    "a concurrent approval won while this approval's title was being added",
                );
            } else {
                tracing::warn!(
                    request_id = id,
                    title = %redact::log_excerpt(&pending.target_title),
                    error = %err,
                    "request was decided or cancelled while its title was being added; the title stays in the library as it was",
                );
            }
        })?;
        self.emit(Event::RequestApproved(RequestApproved {
            request_id: row.id,
            tmdb_id: event_tmdb_id(row.target),
            title: row.target_title.clone(),
            media_type: row.target.media_type(),
            approved_by: approver.label(),
        }));
        self.library.start_search(row.target, title.id);
        // The target may already be in the library and imported — the race a
        // not-yet-available title imported by another path before approval. No
        // future import event will arrive to drive `reconcile_imports`, so the
        // request would otherwise stick at `Approved` forever. Complete it now
        // (emitting `RequestApproved` then `RequestCompleted` is correct) and
        // return the `Completed` row.
        if self.is_satisfied(&row, now).await?
            && let Some(completed) = self.complete(&row, now).await?
        {
            return Ok(completed);
        }
        Ok(row)
    }

    /// Decline request `id` with `reason`, recording `approver`, and emit
    /// `cider.request.declined.v1`. A declined request never adds a library
    /// entity.
    ///
    /// # Errors
    /// - [`RequestError::RequestNotFound`] when no request has `id`.
    /// - [`RequestError::IllegalTransition`] when the request is not `Pending`
    ///   (already approved, declined, or completed).
    /// - [`RequestError::Storage`] on a persistence failure.
    pub async fn decline_request(
        &self,
        id: i64,
        approver: Approver,
        reason: Option<String>,
        now: Timestamp,
    ) -> Result<Request, RequestError> {
        let outcome = self
            .storage
            .requests()
            .decide(
                id,
                &RequestDecision {
                    from: RequestStatus::Pending,
                    status: RequestStatus::Declined,
                    decided_at: now.as_second(),
                    decided_by: approver.decided_by(),
                    decline_reason: reason.clone(),
                },
            )
            .await?;
        let declined = decided(outcome, id, RequestStatus::Declined)?;
        self.emit(Event::RequestDeclined(RequestDeclined {
            request_id: declined.id,
            tmdb_id: event_tmdb_id(declined.target),
            title: declined.target_title.clone(),
            media_type: declined.target.media_type(),
            declined_by: approver.label(),
            reason,
        }));
        Ok(declined)
    }

    /// Take `requester_id`'s request `id` back with what approving it changed in
    /// the library, until something it asks for has arrived. The caller removes
    /// the downloads the answer names.
    ///
    /// # Errors
    /// A [`RequestError`] naming why it stays, a title being grabbed or imported
    /// right now included; nothing is changed then.
    pub async fn take_back(
        &self,
        id: i64,
        requester_id: i64,
    ) -> Result<UndoneRequest, RequestError> {
        let request = self
            .storage
            .requests()
            .by_id(id)
            .await?
            .filter(|request| request.requester_id == requester_id)
            .ok_or(RequestError::RequestNotFound { id })?;
        // Only an approved request changed the library; one still waiting never
        // waits for it.
        let _held = match request.status {
            RequestStatus::Approved => Some(self.library.hold(request.target).await?),
            _ => None,
        };
        let taken_back = match self.storage.requests().take_back(id, requester_id).await? {
            TakeBack::TakenBack(taken_back) => Ok(taken_back),
            TakeBack::NotFound => Err(RequestError::RequestNotFound { id }),
            TakeBack::Decided(RequestStatus::Declined) => Err(RequestError::AlreadyDeclined),
            TakeBack::Arrived | TakeBack::Decided(_) => Err(RequestError::AlreadyArrived),
        }?;
        if let Some(change) = taken_back.title {
            let (action, library_id) = match change {
                TitleChange::Removed(library_id) => (LibraryChangeAction::Removed, library_id),
                TitleChange::Stopped(library_id) => (LibraryChangeAction::Changed, library_id),
            };
            self.library_publisher.publish_library(LibraryChange::new(
                request.target.media_type(),
                action,
                library_id,
            ));
        }
        Ok(UndoneRequest {
            request,
            undone: taken_back,
        })
    }

    /// Reconcile an import against the approved requests: for every approved
    /// request whose target is `imported` and whose coverage is now complete,
    /// flip the request to `Completed` and emit `cider.request.completed.v1`.
    /// Returns the ids of the requests that completed.
    ///
    /// A movie request completes when the movie's file is present, a series
    /// request once a requested season has aired and every requested season
    /// that has aired holds a file for each aired episode; until then it stays
    /// `Approved`.
    ///
    /// # Errors
    /// Returns [`RequestError::Storage`] when a coverage query or a
    /// persistence write fails.
    pub async fn reconcile_imports(
        &self,
        imported: &ImportedTarget,
        now: Timestamp,
    ) -> Result<Vec<i64>, RequestError> {
        let approved = self.storage.requests().approved().await?;
        let mut completed_ids = Vec::new();
        for request in approved {
            if !target_matches(request.target, imported) {
                continue;
            }
            if self.is_satisfied(&request, now).await?
                && let Some(completed) = self.complete(&request, now).await?
            {
                completed_ids.push(completed.id);
            }
        }
        Ok(completed_ids)
    }

    /// Return to `Pending` every approved request whose target no longer has a
    /// library row — a movie by its TMDB id, a series by its TVDB id — and
    /// report the requests it moved. The row's decision is cleared, so the
    /// operator can approve it again (which re-adds the title) or decline it,
    /// and the requester can cancel it. A title that is present counts even
    /// with no file and no monitored season, and a pending, declined or
    /// completed request is never touched. Emits no event.
    ///
    /// Every library read runs before the first write, so a failed read
    /// changes nothing and is reported as the pass's error, a
    /// [`RequestError::Storage`]. A failed return to `Pending` does not stop
    /// the pass: the remaining requests are still tried.
    pub async fn reconcile_removed_targets(&self) -> RemovedTargetsReconcile {
        match self.removed_targets().await {
            Ok(removed) => self.reopen_all(removed).await,
            Err(error) => RemovedTargetsReconcile {
                reopened: Vec::new(),
                error: Some(error),
            },
        }
    }

    async fn removed_targets(&self) -> Result<Vec<Request>, RequestError> {
        let approved = self.storage.requests().approved().await?;
        let mut removed = Vec::new();
        for request in approved {
            let present = self
                .target_in_library(request.target)
                .await
                .inspect_err(|err| {
                    tracing::warn!(
                        request_id = request.id,
                        error = %err,
                        "could not read whether an approved request's title is in the library",
                    );
                })?;
            if !present {
                removed.push(request);
            }
        }
        Ok(removed)
    }

    async fn reopen_all(&self, removed: Vec<Request>) -> RemovedTargetsReconcile {
        let mut reconcile = RemovedTargetsReconcile {
            reopened: Vec::new(),
            error: None,
        };
        for request in removed {
            match self.storage.requests().reopen(request.id).await {
                Ok(DecideOutcome::Decided(_)) => reconcile.reopened.push(request),
                Ok(DecideOutcome::NotFound | DecideOutcome::IllegalTransition(_)) => {}
                Err(err) => {
                    tracing::warn!(
                        request_id = request.id,
                        error = %err,
                        "could not return an approved request to pending",
                    );
                    if reconcile.error.is_none() {
                        reconcile.error = Some(err.into());
                    }
                }
            }
        }
        reconcile
    }

    // A movie lists no season.
    async fn require_listed_target(
        &self,
        target: RequestTarget,
    ) -> Result<SeriesListing, RequestError> {
        let kind = target.kind();
        match target {
            RequestTarget::Movie { tmdb_id } => self
                .metadata
                .movie_summary(tmdb_id)
                .await?
                .map(|summary| SeriesListing {
                    summary,
                    seasons: BTreeSet::new(),
                })
                .ok_or(RequestError::UnknownTarget {
                    kind,
                    id: tmdb_id.get(),
                }),
            RequestTarget::Series { tvdb_id, .. } => self
                .metadata
                .series_listing(tvdb_id)
                .await?
                .ok_or(RequestError::UnknownTarget {
                    kind,
                    id: tvdb_id.get(),
                }),
        }
    }

    async fn try_auto_approve(&self, created: Request) -> Result<Request, RequestError> {
        let requester = self
            .storage
            .users()
            .profile_by_id(created.requester_id)
            .await?
            .ok_or(RequestError::RequesterNotFound {
                id: created.requester_id,
            })?;
        if !requester.auto_approve {
            return Ok(created);
        }
        let now = Timestamp::from_second(created.created_at)
            .ok()
            .unwrap_or_else(Timestamp::now);
        self.approve_request(created.id, Approver::Auto, now).await
    }

    async fn require_pending(&self, id: i64, to: RequestStatus) -> Result<Request, RequestError> {
        let request = self
            .storage
            .requests()
            .by_id(id)
            .await?
            .ok_or(RequestError::RequestNotFound { id })?;
        if request.status == RequestStatus::Pending {
            Ok(request)
        } else {
            Err(RequestError::IllegalTransition {
                id,
                from: request.status,
                to,
            })
        }
    }

    async fn add_to_library(&self, request: &Request) -> Result<ApprovedTitle, RequestError> {
        match request.target {
            RequestTarget::Movie { tmdb_id } => self.library.add_movie(tmdb_id).await,
            RequestTarget::Series { tvdb_id, .. } => {
                self.library
                    .add_series(tvdb_id, request.partial.as_ref())
                    .await
            }
        }
        .map_err(Into::into)
    }

    async fn target_in_library(&self, target: RequestTarget) -> Result<bool, RequestError> {
        match target {
            RequestTarget::Movie { tmdb_id } => self
                .storage
                .movies()
                .by_tmdb_id(tmdb_id)
                .await
                .map(|movie| movie.is_some()),
            RequestTarget::Series { tvdb_id, .. } => self
                .storage
                .series()
                .by_tvdb_id(tvdb_id)
                .await
                .map(|series| series.is_some()),
        }
        .map_err(Into::into)
    }

    async fn is_satisfied(&self, request: &Request, now: Timestamp) -> Result<bool, RequestError> {
        match request.target {
            RequestTarget::Movie { tmdb_id } => self
                .storage
                .movies()
                .tracked_by_tmdb_id(tmdb_id)
                .await
                .map(|tracked| tracked.is_some_and(|t| t.last_imported_at.is_some()))
                .map_err(Into::into),
            RequestTarget::Series { tvdb_id, .. } => {
                let seasons = self.series_delivery(tvdb_id, now).await?;
                Ok(SeriesRequestDelivery::new(request.partial.as_ref(), &seasons).is_delivered())
            }
        }
    }

    async fn series_delivery(
        &self,
        tvdb_id: TvdbId,
        now: Timestamp,
    ) -> Result<BTreeMap<u16, SeasonDelivery>, StorageError> {
        match self.storage.series().by_tvdb_id(tvdb_id).await? {
            Some(series) => {
                self.storage
                    .episodes()
                    .season_delivery(series.id, now)
                    .await
            }
            None => Ok(BTreeMap::new()),
        }
    }

    // `None` when the row is no longer `Approved` (it was decided away between the approved scan and this write), in which case it is silently skipped rather than failing the reconcile batch.
    async fn complete(
        &self,
        request: &Request,
        now: Timestamp,
    ) -> Result<Option<Request>, RequestError> {
        let outcome = self
            .storage
            .requests()
            .decide(
                request.id,
                &RequestDecision {
                    from: RequestStatus::Approved,
                    status: RequestStatus::Completed,
                    decided_at: now.as_second(),
                    decided_by: request.decided_by,
                    decline_reason: None,
                },
            )
            .await?;
        let completed = match outcome {
            DecideOutcome::Decided(completed) => completed,
            DecideOutcome::NotFound | DecideOutcome::IllegalTransition(_) => return Ok(None),
        };
        self.emit(Event::RequestCompleted(RequestCompleted {
            request_id: request.id,
            tmdb_id: event_tmdb_id(request.target),
            title: request.target_title.clone(),
            media_type: request.target.media_type(),
        }));
        Ok(Some(completed))
    }

    // A full bus queue drops the notification without failing the lifecycle operation that triggered it.
    fn emit(&self, event: Event) {
        if let Err(err) = self.events.publish(event) {
            tracing::warn!(error = ?err, "request lifecycle event not delivered");
        }
    }
}

fn decided(outcome: DecideOutcome, id: i64, to: RequestStatus) -> Result<Request, RequestError> {
    match outcome {
        DecideOutcome::Decided(request) => Ok(request),
        DecideOutcome::NotFound => Err(RequestError::RequestNotFound { id }),
        DecideOutcome::IllegalTransition(from) => {
            Err(RequestError::IllegalTransition { id, from, to })
        }
    }
}

fn target_matches(target: RequestTarget, imported: &ImportedTarget) -> bool {
    match (target, imported) {
        (RequestTarget::Movie { tmdb_id }, ImportedTarget::Movie { tmdb_id: imported }) => {
            tmdb_id == *imported
        }
        (RequestTarget::Series { tvdb_id, .. }, ImportedTarget::Series { tvdb_id: imported }) => {
            tvdb_id == *imported
        }
        _ => false,
    }
}

const fn event_tmdb_id(target: RequestTarget) -> Option<TmdbId> {
    match target {
        RequestTarget::Movie { tmdb_id } => Some(tmdb_id),
        RequestTarget::Series { tmdb_id, .. } => tmdb_id,
    }
}

#[cfg(test)]
mod test;
