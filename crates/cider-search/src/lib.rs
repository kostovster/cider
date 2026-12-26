//! Search orchestration and minimal release scoring.
//!
//! [`SearchOrchestrator`] fans a [`SearchQuery`] out across an injected set
//! of indexers (composing the `Indexer` trait only — never a concrete
//! adapter), parses and de-duplicates the merged releases, then ranks them
//! with the fixed-weight [`score`] against a quality profile.
//!
//! [`MovieSearch`] layers the movie rules on top of the media-agnostic
//! [`SearchService`]: an availability gate ([`MovieAvailability`]) that holds a
//! search until the movie's first release, and a scorer drop that disqualifies
//! cam, telesync, telecine and workprint rips until a home release is out.

mod adapters;
pub mod album_match;
mod client_cache;
mod error;
#[cfg(test)]
mod fixtures;
mod health;
mod movie_service;
mod orchestrator;
mod probe;
mod release_fetch;
mod release_order;
mod removal;
mod routing;
mod scoring;
mod service;
mod torrent_meta;

pub use adapters::cached_download_client;
pub use album_match::{
    AlbumCandidate, Credit, ExpectedAlbum, SoulseekQuery, TakenFile, TrackCandidate, WantedTrack,
    match_albums, match_track_files, seen_folders,
};
pub use cider_download::CategoryWrites;
pub use cider_indexers::TvSearch;
pub use client_cache::AdapterCache;
pub use error::SearchServiceError;
pub use health::note_blocked_indexer;
pub use movie_service::{MovieAvailability, MovieSearch, MovieSearchOutcome};
pub use orchestrator::{
    IndexerFailure, RankedRelease, SearchContext, SearchOrchestrator, SearchOutcome, SearchQuery,
    SearchTarget,
};
pub use probe::{
    ClientProbe, IndexerProbe, ProbeOutcome, StoredProbe, download_client_answers,
    probe_download_client, probe_indexer, probe_slskd, probe_stored_indexer,
};
pub use release_fetch::{
    classify_release_for_indexer, parse_release_url, resolve_release_content_for_indexer,
};
pub use removal::{remove_from_client, remove_left_downloads};
pub use routing::{ClientRouter, RoutedClient, StoredClients, unserviceable_release_message};
pub use scoring::{
    MarkerScope, MatchScore, ReleaseSignals, TierSource, UnmatchedReason, score, unmatched_reason,
};
#[cfg(feature = "test-util")]
pub use service::ReleaseViewParts;
pub use service::{
    AlbumCandidates, AlbumRequest, CandidatesFor, Diagnosed, ErrorCause, FailedLeg, GrabAck,
    GrabFiles, GrabRelease, IndexerFailureView, IndexerFailures, JudgedReleases, MediaTarget,
    PeerFolder, PushError, PushRequest, PushTarget, Pushed, QueueItemView, QueueStateView,
    ReleaseOrigin, ReleaseSearchView, ReleaseView, ScoreView, SearchService, SkippedSourceView,
    SourceCauseView, TargetedSearch, TrackRequest, TrackSearch, UnmatchedRelease, VerifyFor,
    default_profile, joins_torrent_fan_out, peer_file_folder, peer_folder, rank_releases,
    searched_for,
};
