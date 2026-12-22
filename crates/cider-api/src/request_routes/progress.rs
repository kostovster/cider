//! The status line under an approved or completed request: what the requested
//! title is doing now.

use std::collections::HashMap;

use cider_common::error::CiderError;
use cider_common::rfc3339;
use cider_core::{GrabTargetKind, Movie, Request, RequestStatus, RequestTarget};
use cider_requests::SeriesRequestDelivery;
use cider_search::AdapterCache;
use cider_storage::Storage;
use jiff::Timestamp;
use serde::Serialize;
use utoipa::ToSchema;

use crate::acquisition_routes::movie;
use crate::acquisition_routes::view::{
    AcquisitionGate, AwaitedReleaseView, ReleaseGateView, SearchResultView,
};
use crate::library_state::{self, QueueRead};
use crate::ws::EventHub;

/// A download of the title is in flight.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct DownloadingLine {
    /// The highest completion fraction of its downloads, in `0.0..=1.0`.
    pub progress: f32,
}

/// A movie whose search waits for its release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct WaitingForReleaseLine {
    /// The release that opens the search; `null` while no date is known.
    #[schema(required = true)]
    pub release: Option<AwaitedReleaseView>,
    /// When that release comes out (RFC3339); `null` with `release`.
    #[schema(required = true)]
    pub on: Option<String>,
}

/// A movie out in cinemas alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct InCinemasLine {
    /// Its cinema date (RFC3339).
    pub since: String,
}

/// A series none of whose requested seasons has aired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct WaitingToAirLine {
    /// When the next requested episode airs (RFC3339); `null` when none is
    /// dated.
    #[schema(required = true)]
    pub on: Option<String>,
}

/// A series with an aired requested season.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct SeasonsLine {
    /// Requested seasons holding every aired episode.
    pub complete: u32,
    /// Seasons the request asks for.
    pub requested: u32,
}

/// The request is complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AvailableLine {
    /// When it completed (RFC3339).
    pub since: String,
    /// Requested seasons holding every aired episode, for a series still in
    /// the library; `null` otherwise.
    #[schema(required = true)]
    pub seasons: Option<u32>,
}

/// What an approved or completed request's title is doing now, as the
/// operator reads it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestProgressView {
    Downloading(DownloadingLine),
    WaitingForRelease(WaitingForReleaseLine),
    InCinemas(InCinemasLine),
    WaitingToAir(WaitingToAirLine),
    /// A movie cider searches for.
    Searching {
        /// When it was last searched (RFC3339); `null` when it never was.
        #[schema(required = true)]
        last_search_at: Option<String>,
        /// How its last search ended; `null` when none is recorded.
        #[schema(required = true)]
        outcome: Option<SearchResultView>,
    },
    Seasons(SeasonsLine),
    Available(AvailableLine),
}

/// What a requester's approved or completed request is doing now: the
/// operator's line without indexer release names.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PortalProgressView {
    Downloading(DownloadingLine),
    WaitingForRelease(WaitingForReleaseLine),
    InCinemas(InCinemasLine),
    WaitingToAir(WaitingToAirLine),
    /// A movie cider searches for.
    Searching {
        /// When it was last searched (RFC3339); `null` when it never was.
        #[schema(required = true)]
        last_search_at: Option<String>,
        /// How its last search ended; `null` when none is recorded.
        #[schema(required = true)]
        outcome: Option<SearchEndView>,
    },
    Seasons(SeasonsLine),
    Available(AvailableLine),
}

/// How a movie's last search ended, without the releases it saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchEndView {
    /// A release was picked and sent to the download client.
    Grabbed,
    /// The indexers returned no release.
    NoResults,
    /// Every release found was refused as not this title.
    AllIdentityRejected,
    /// No release found could be confirmed to be this title.
    Unconfirmed,
    /// Every release found was refused for its quality, language or files.
    AllRefused,
    /// Every release accepted as this title is blocklisted.
    AllBlocklisted,
    /// Every acceptable release was already tried.
    AllJudged,
    /// No usable download client takes the acceptable releases.
    NoCapableClient,
    /// The release gate held the search.
    AvailabilityBlocked,
    /// Every source the search would have asked sat out, so none was asked.
    SourcesUnavailable,
    /// The search failed.
    SearchError,
    /// Sending the picked release to the download client failed.
    GrabError,
    /// The title stopped being wanted during the search.
    UnwantedMidSearch,
    /// A manual search ran out of time before reaching the title.
    Unreached,
}

impl From<&SearchResultView> for SearchEndView {
    fn from(result: &SearchResultView) -> Self {
        match result {
            SearchResultView::Grabbed { .. } => Self::Grabbed,
            SearchResultView::NoResults { .. } => Self::NoResults,
            SearchResultView::AllIdentityRejected { .. } => Self::AllIdentityRejected,
            SearchResultView::Unconfirmed { .. } => Self::Unconfirmed,
            SearchResultView::AllRefused { .. } => Self::AllRefused,
            SearchResultView::AllBlocklisted { .. } => Self::AllBlocklisted,
            SearchResultView::AllJudged { .. } => Self::AllJudged,
            SearchResultView::NoCapableClient { .. } => Self::NoCapableClient,
            SearchResultView::AvailabilityBlocked => Self::AvailabilityBlocked,
            SearchResultView::SourcesUnavailable { .. } => Self::SourcesUnavailable,
            SearchResultView::SearchError => Self::SearchError,
            SearchResultView::GrabError { .. } => Self::GrabError,
            SearchResultView::UnwantedMidSearch { .. } => Self::UnwantedMidSearch,
            SearchResultView::Unreached => Self::Unreached,
        }
    }
}

impl From<RequestProgressView> for PortalProgressView {
    fn from(progress: RequestProgressView) -> Self {
        match progress {
            RequestProgressView::Downloading(line) => Self::Downloading(line),
            RequestProgressView::WaitingForRelease(line) => Self::WaitingForRelease(line),
            RequestProgressView::InCinemas(line) => Self::InCinemas(line),
            RequestProgressView::WaitingToAir(line) => Self::WaitingToAir(line),
            RequestProgressView::Searching {
                last_search_at,
                outcome,
            } => Self::Searching {
                last_search_at,
                outcome: outcome.as_ref().map(SearchEndView::from),
            },
            RequestProgressView::Seasons(line) => Self::Seasons(line),
            RequestProgressView::Available(line) => Self::Available(line),
        }
    }
}

/// The reads one request list shares to decide each row's status line.
pub struct ProgressReads<'reads> {
    storage: &'reads Storage,
    clients: &'reads AdapterCache,
    hub: &'reads EventHub,
    // `None` when the queue or open-grab read failed: an approved row then has
    // no line, never "not downloading".
    downloading: Option<HashMap<(GrabTargetKind, i64), f32>>,
    now: Timestamp,
}

impl<'reads> ProgressReads<'reads> {
    /// Reads the downloads in flight at `now`; a failed read is logged.
    pub async fn read(
        storage: &'reads Storage,
        clients: &'reads AdapterCache,
        hub: &'reads EventHub,
        now: Timestamp,
    ) -> Self {
        let downloading = match library_state::read_queue(storage, clients, hub, QueueRead::Strict)
            .await
        {
            Ok(queue) => library_state::downloading_progress(
                storage,
                &library_state::in_flight(queue),
            )
            .await
            .inspect_err(|err| {
                tracing::warn!(error = %err, "request status lines could not read the open grabs");
            })
            .ok(),
            Err(err) => {
                tracing::warn!(error = %err, "request status lines could not read the download queue");
                None
            }
        };
        Self {
            storage,
            clients,
            hub,
            downloading,
            now,
        }
    }

    /// The status line of `request`: `None` for a pending or declined request,
    /// an approved one whose title is not in the library, and when a read
    /// fails, which is logged.
    pub async fn of(&self, request: &Request) -> Option<RequestProgressView> {
        self.progress(request).await.unwrap_or_else(|err| {
            tracing::warn!(request_id = request.id, error = %err, "failed to read a request's status line");
            None
        })
    }

    async fn progress(&self, request: &Request) -> Result<Option<RequestProgressView>, CiderError> {
        match (request.status, self.downloading.as_ref()) {
            (RequestStatus::Pending | RequestStatus::Declined, _)
            | (RequestStatus::Approved, None) => Ok(None),
            (RequestStatus::Approved, Some(downloading)) => match request.target {
                RequestTarget::Movie { tmdb_id } => {
                    match self.storage.movies().by_tmdb_id(tmdb_id).await? {
                        Some(found) => self.movie(&found, downloading).await.map(Some),
                        None => Ok(None),
                    }
                }
                RequestTarget::Series { tvdb_id, .. } => {
                    match self.storage.series().by_tvdb_id(tvdb_id).await? {
                        Some(series) => {
                            self.series(series.id, request, downloading).await.map(Some)
                        }
                        None => Ok(None),
                    }
                }
            },
            (RequestStatus::Completed, _) => {
                let seasons = match request.target {
                    RequestTarget::Movie { .. } => None,
                    RequestTarget::Series { tvdb_id, .. } => {
                        match self.storage.series().by_tvdb_id(tvdb_id).await? {
                            Some(series) => {
                                Some(self.delivery(series.id, request).await?.complete())
                            }
                            None => None,
                        }
                    }
                };
                Ok(request
                    .decided_at
                    .and_then(|at| Timestamp::from_second(at).ok())
                    .map(|since| {
                        RequestProgressView::Available(AvailableLine {
                            since: rfc3339::print(since),
                            seasons,
                        })
                    }))
            }
        }
    }

    async fn movie(
        &self,
        movie: &Movie,
        downloading: &HashMap<(GrabTargetKind, i64), f32>,
    ) -> Result<RequestProgressView, CiderError> {
        if let Some(&progress) = downloading.get(&(GrabTargetKind::Movie, movie.id)) {
            Ok(RequestProgressView::Downloading(DownloadingLine {
                progress,
            }))
        } else {
            let status =
                movie::movie_status(self.storage, self.clients, self.hub, movie.id, self.now)
                    .await?;
            let waiting = status.gates.into_iter().find_map(|gate| match gate {
                AcquisitionGate::WaitingForRelease(ReleaseGateView {
                    release, opens_at, ..
                }) => Some(RequestProgressView::WaitingForRelease(
                    WaitingForReleaseLine {
                        release,
                        on: opens_at,
                    },
                )),
                _ => None,
            });
            let outcome = status.last_outcome.map(|outcome| outcome.result);
            let only_in_cinemas = movie
                .release_dates()
                .only_in_cinemas_since(self.now)
                .filter(|_since| !matches!(outcome, Some(SearchResultView::Grabbed { .. })))
                .map(|since| {
                    RequestProgressView::InCinemas(InCinemasLine {
                        since: rfc3339::print(since),
                    })
                });
            Ok(waiting
                .or(only_in_cinemas)
                .unwrap_or(RequestProgressView::Searching {
                    last_search_at: status.last_search_at,
                    outcome,
                }))
        }
    }

    async fn series(
        &self,
        id: i64,
        request: &Request,
        downloading: &HashMap<(GrabTargetKind, i64), f32>,
    ) -> Result<RequestProgressView, CiderError> {
        if let Some(&progress) = downloading.get(&(GrabTargetKind::Series, id)) {
            Ok(RequestProgressView::Downloading(DownloadingLine {
                progress,
            }))
        } else {
            let delivery = self.delivery(id, request).await?;
            Ok(if delivery.has_aired() {
                RequestProgressView::Seasons(SeasonsLine {
                    complete: delivery.complete(),
                    requested: delivery.requested(),
                })
            } else {
                RequestProgressView::WaitingToAir(WaitingToAirLine {
                    on: delivery.next_airing().map(rfc3339::print),
                })
            })
        }
    }

    async fn delivery(
        &self,
        series_id: i64,
        request: &Request,
    ) -> Result<SeriesRequestDelivery, CiderError> {
        let seasons = self
            .storage
            .episodes()
            .season_delivery(series_id, self.now)
            .await?;
        Ok(SeriesRequestDelivery::new(
            request.partial.as_ref(),
            &seasons,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::SearchEndView;
    use crate::acquisition_routes::view::SearchResultView;

    #[test]
    fn a_search_end_names_how_each_search_outcome_ended() {
        let title = || "Movie.2026.1080p".to_owned();
        let outcomes = [
            SearchResultView::Grabbed {
                candidates: 3,
                release_title: title(),
            },
            SearchResultView::NoResults {
                missed_sources: vec!["The Pirate Bay".to_owned()],
            },
            SearchResultView::AllIdentityRejected {
                candidates: 2,
                sample_titles: vec![title()],
                missed_sources: Vec::new(),
            },
            SearchResultView::Unconfirmed {
                candidates: 1,
                missed_sources: Vec::new(),
            },
            SearchResultView::AllRefused {
                candidates: 1,
                missed_sources: Vec::new(),
            },
            SearchResultView::AllBlocklisted {
                candidates: 1,
                missed_sources: Vec::new(),
            },
            SearchResultView::AllJudged {
                candidates: 1,
                missed_sources: Vec::new(),
            },
            SearchResultView::NoCapableClient { candidates: 1 },
            SearchResultView::AvailabilityBlocked,
            SearchResultView::SourcesUnavailable {
                sources: vec!["The Pirate Bay".to_owned()],
            },
            SearchResultView::SearchError,
            SearchResultView::GrabError {
                candidates: 1,
                release_title: title(),
            },
            SearchResultView::UnwantedMidSearch {
                candidates: 1,
                release_title: title(),
            },
            SearchResultView::Unreached,
        ];
        assert_eq!(
            vec![
                SearchEndView::Grabbed,
                SearchEndView::NoResults,
                SearchEndView::AllIdentityRejected,
                SearchEndView::Unconfirmed,
                SearchEndView::AllRefused,
                SearchEndView::AllBlocklisted,
                SearchEndView::AllJudged,
                SearchEndView::NoCapableClient,
                SearchEndView::AvailabilityBlocked,
                SearchEndView::SourcesUnavailable,
                SearchEndView::SearchError,
                SearchEndView::GrabError,
                SearchEndView::UnwantedMidSearch,
                SearchEndView::Unreached,
            ],
            outcomes.iter().map(SearchEndView::from).collect::<Vec<_>>(),
        );
    }
}
