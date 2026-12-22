//! The status line under an approved or completed request: what the requested
//! title is doing now.

use std::collections::HashMap;

use cider_common::error::CiderError;
use cider_common::rfc3339;
use cider_core::{GrabTargetKind, Movie, Request, RequestStatus, RequestTarget, SeasonDelivery};
use cider_requests::{Eligibility, SeriesRequestDelivery};
use cider_storage::{Storage, TrackedMovie};
use jiff::Timestamp;
use serde::Serialize;
use utoipa::ToSchema;

use crate::acquisition_routes::movie;
use crate::acquisition_routes::view::{
    AcquisitionGate, AwaitedReleaseView, ReleaseGateView, SearchResultView,
};
use crate::library_state;
use crate::ws::EventHub;

/// A download of the movie, or of an episode of the requested seasons, is in
/// flight.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct DownloadingLine {
    /// The highest completion fraction of its downloads, in `0.0..=1.0`.
    pub progress: f32,
}

/// The release a movie waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct WaitingForReleaseLine {
    /// Its next release; `null` while no release date is known.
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

/// How many episodes can be watched, of those that have aired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct EpisodesReadyView {
    /// Aired episodes holding a file.
    pub ready: u32,
    /// Episodes that have aired.
    pub aired: u32,
    /// When the next episode airs (RFC3339); `null` when none is dated to air
    /// later.
    #[schema(required = true)]
    pub next_airs_at: Option<String>,
}

impl From<SeasonDelivery> for EpisodesReadyView {
    fn from(episodes: SeasonDelivery) -> Self {
        Self {
            ready: episodes.ready(),
            aired: episodes.aired(),
            next_airs_at: episodes.next_airing().map(rfc3339::print),
        }
    }
}

/// A series an episode of whose requested seasons has aired.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct EpisodesLine {
    /// The episodes of the requested seasons.
    #[serde(flatten)]
    pub episodes: EpisodesReadyView,
    /// The highest completion fraction, in `0.0..=1.0`, of the downloads in
    /// flight that cover an episode of the requested seasons; `null` when none
    /// does, or the downloads cannot be read.
    #[schema(required = true)]
    pub download_progress: Option<f32>,
}

/// A series an episode of whose requested seasons has aired, as the operator
/// reads it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct OperatorEpisodesLine {
    #[serde(flatten)]
    pub line: EpisodesLine,
    /// Requested seasons holding every aired episode.
    pub complete_seasons: u32,
}

/// A completed movie that holds a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AvailableLine {
    /// When the request completed (RFC3339).
    pub since: String,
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
    Episodes(OperatorEpisodesLine),
    Available(AvailableLine),
    /// A completed request whose title left the library, or holds nothing of
    /// what was asked for with none of it wanted.
    Gone,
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
    Episodes(EpisodesLine),
    Available(AvailableLine),
    /// A completed request whose title left the library, or holds nothing of
    /// what was asked for with none of it wanted.
    Gone,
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
            RequestProgressView::Episodes(episodes) => Self::Episodes(episodes.line),
            RequestProgressView::Available(line) => Self::Available(line),
            RequestProgressView::Gone => Self::Gone,
        }
    }
}

/// The reads one request list shares to decide each row's status line.
pub struct ProgressReads<'reads> {
    storage: &'reads Storage,
    hub: &'reads EventHub,
    // `None` while a download client does not answer or when the open-grab read
    // failed: an approved row with nothing ready then has no line, never "not
    // downloading".
    downloads: Option<Downloads>,
    now: Timestamp,
}

struct Downloads {
    handles: HashMap<String, f32>,
    titles: HashMap<(GrabTargetKind, i64), f32>,
}

impl Downloads {
    async fn read(storage: &Storage, hub: &EventHub) -> Result<Option<Self>, CiderError> {
        let Some(handles) = library_state::known_in_flight_handles(storage, hub).await? else {
            return Ok(None);
        };
        let titles = library_state::downloading_progress(storage, &handles).await?;
        Ok(Some(Self { handles, titles }))
    }
}

impl<'reads> ProgressReads<'reads> {
    /// Reads the downloads in flight at `now`; a failed read is logged.
    pub async fn read(storage: &'reads Storage, hub: &'reads EventHub, now: Timestamp) -> Self {
        let downloads = Downloads::read(storage, hub).await.unwrap_or_else(|err| {
            tracing::warn!(error = %err, "request status lines could not read the open grabs");
            None
        });
        Self {
            storage,
            hub,
            downloads,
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

    /// Whether what `request` asks for is open to a request again; a failed
    /// read is logged and says no.
    pub async fn admits_again(&self, request: &Request) -> bool {
        let nothing = HashMap::new();
        Eligibility::read(
            self.storage,
            request.target,
            self.downloads
                .as_ref()
                .map_or(&nothing, |downloads| &downloads.titles),
            self.now,
        )
        .await
        .map_or_else(
            |err| {
                tracing::warn!(request_id = request.id, error = %err, "failed to read whether a request can be made again");
                false
            },
            |eligibility| eligibility.admits(request.partial.as_ref()),
        )
    }

    /// Whether the requester can take `request` back: while it waits for a
    /// decision, and once approved until something it asks for has arrived. A
    /// failed read is logged and says no.
    pub async fn can_be_taken_back(&self, request: &Request) -> bool {
        match request.status {
            RequestStatus::Pending => true,
            RequestStatus::Approved => self
                .storage
                .requests()
                .arrived(request)
                .await
                .map_or_else(
                    |err| {
                        tracing::warn!(request_id = request.id, error = %err, "failed to read whether anything of a request has arrived");
                        false
                    },
                    |arrived| !arrived,
                ),
            RequestStatus::Declined | RequestStatus::Completed => false,
        }
    }

    async fn progress(&self, request: &Request) -> Result<Option<RequestProgressView>, CiderError> {
        match request.status {
            RequestStatus::Pending | RequestStatus::Declined => Ok(None),
            RequestStatus::Approved => self.decided(request, false).await,
            RequestStatus::Completed => self.decided(request, true).await,
        }
    }

    async fn decided(
        &self,
        request: &Request,
        completed: bool,
    ) -> Result<Option<RequestProgressView>, CiderError> {
        match request.target {
            RequestTarget::Movie { tmdb_id } => {
                match self.storage.movies().tracked_by_tmdb_id(tmdb_id).await? {
                    Some(tracked) if completed => self.completed_movie(request, &tracked).await,
                    Some(tracked) => self.sought_movie(&tracked.movie, false).await,
                    None => Ok(completed.then_some(RequestProgressView::Gone)),
                }
            }
            RequestTarget::Series { tvdb_id, .. } => {
                match self.storage.series().by_tvdb_id(tvdb_id).await? {
                    Some(series) => self.series(series.id, request, completed).await,
                    None => Ok(completed.then_some(RequestProgressView::Gone)),
                }
            }
        }
    }

    fn movie_download(&self, id: i64) -> Option<f32> {
        self.downloads
            .as_ref()
            .and_then(|downloads| downloads.titles.get(&(GrabTargetKind::Movie, id)).copied())
    }

    // Only of the seasons asked for: another season's download says nothing of
    // this request.
    async fn seasons_download(
        &self,
        series_id: i64,
        request: &Request,
    ) -> Result<Option<f32>, CiderError> {
        let Some(downloads) = &self.downloads else {
            return Ok(None);
        };
        let seasons =
            library_state::downloading_seasons(self.storage, &downloads.handles, series_id).await?;
        Ok(seasons
            .into_iter()
            .filter(|&(number, _fraction)| {
                cider_core::asks_for_season(request.partial.as_ref(), number)
            })
            .map(|(_number, fraction)| fraction)
            .reduce(f32::max))
    }

    async fn completed_movie(
        &self,
        request: &Request,
        tracked: &TrackedMovie,
    ) -> Result<Option<RequestProgressView>, CiderError> {
        if tracked.last_imported_at.is_some() {
            Ok(request
                .decided_at
                .and_then(|at| Timestamp::from_second(at).ok())
                .map(|since| {
                    RequestProgressView::Available(AvailableLine {
                        since: rfc3339::print(since),
                    })
                }))
        } else if tracked.movie.monitored {
            self.sought_movie(&tracked.movie, true).await
        } else {
            Ok(Some(RequestProgressView::Gone))
        }
    }

    async fn sought_movie(
        &self,
        movie: &Movie,
        completed: bool,
    ) -> Result<Option<RequestProgressView>, CiderError> {
        if let Some(progress) = self.movie_download(movie.id) {
            Ok(Some(RequestProgressView::Downloading(DownloadingLine {
                progress,
            })))
        } else if self.downloads.is_none() && !completed {
            Ok(None)
        } else {
            let status = movie::movie_status(self.storage, self.hub, movie.id, self.now).await?;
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
            Ok(Some(waiting.or(only_in_cinemas).unwrap_or(
                RequestProgressView::Searching {
                    last_search_at: status.last_search_at,
                    outcome,
                },
            )))
        }
    }

    // What is ready leads, whatever else goes on: it is what can be watched, and
    // it holds while the downloads cannot be read.
    async fn series(
        &self,
        id: i64,
        request: &Request,
        completed: bool,
    ) -> Result<Option<RequestProgressView>, CiderError> {
        let delivery = self.delivery(id, request).await?;
        let episodes = delivery.episodes();
        let download_progress = self.seasons_download(id, request).await?;
        let nothing_ready = episodes.ready() == 0;
        let line = if let Some(progress) = download_progress.filter(|_progress| nothing_ready) {
            Some(RequestProgressView::Downloading(DownloadingLine {
                progress,
            }))
        } else if nothing_ready && completed && !self.wants_any(id, request).await? {
            Some(RequestProgressView::Gone)
        } else if nothing_ready && !completed && self.downloads.is_none() {
            None
        } else if episodes.has_aired() {
            Some(RequestProgressView::Episodes(OperatorEpisodesLine {
                line: EpisodesLine {
                    episodes: episodes.into(),
                    download_progress,
                },
                complete_seasons: delivery.complete_seasons(),
            }))
        } else {
            Some(RequestProgressView::WaitingToAir(WaitingToAirLine {
                on: episodes.next_airing().map(rfc3339::print),
            }))
        };
        Ok(line)
    }

    async fn wants_any(&self, series_id: i64, request: &Request) -> Result<bool, CiderError> {
        let wanted = self
            .storage
            .episodes()
            .seasons_wanting_an_episode(series_id)
            .await?;
        Ok(wanted
            .into_iter()
            .any(|number| cider_core::asks_for_season(request.partial.as_ref(), number)))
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
