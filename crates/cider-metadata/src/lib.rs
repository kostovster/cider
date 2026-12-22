//! Movie-, series- and music-metadata provider traits + their adapters.
//!
//! Three orchestrator-facing traits live here, one per media type:
//! [`MovieMetadataProviderCore`] (movies), [`SeriesMetadataProviderCore`] (TV)
//! and [`MusicMetadataProviderCore`] (music). Orchestrators depend on the
//! trait, never on a concrete adapter.
//!
//! Adapters: [`tmdb::TmdbProvider`] implements *both* the movie and the series
//! trait (TMDB covers movies and TV); [`musicbrainz::MusicBrainzProvider`]
//! implements the music trait and [`wikimedia::WikimediaClient`] the enrichment
//! trait.

mod cache;
pub mod matcher;
pub mod musicbrainz;
mod provider_http;
pub mod tmdb;
mod util;
pub mod wikimedia;

use async_trait::async_trait;
use cider_core::{
    AlbumMetadata, AlbumMetadataSearchResult, ArtistMetadata, ArtistMetadataSearchResult, Editions,
    EpisodeDetail, ImdbId, MbId, MovieCandidate, MovieDetail, SeriesCandidate, SeriesDetail,
    SeriesExternalId, SeriesFull, TmdbId, TrackMetadata, TvdbId,
};
use thiserror::Error;

pub use matcher::{Candidate, MatchVerdict};

/// Whether a by-id fetch may answer from the provider's cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// A cached record younger than the cache's time to live answers.
    Cached,
    /// The provider is asked; its answer replaces the cached record.
    Fresh,
}

/// Failure modes common to every metadata provider.
#[derive(Debug, Error)]
pub enum MetadataError {
    /// The provider has no record for the requested identifier or query.
    #[error("metadata not found")]
    NotFound,
    /// Authentication against the provider failed (bad or missing API key).
    #[error("metadata provider authentication failed: {reason}")]
    AuthFailed {
        /// Human-readable cause.
        reason: String,
    },
    /// The provider rejected the request for exceeding its rate limit.
    #[error("metadata provider rate limited")]
    RateLimited,
    /// The provider could not be reached (transport or HTTP-level failure).
    #[error("metadata provider unreachable: {source}")]
    Unreachable {
        /// Underlying HTTP-layer error.
        #[source]
        source: cider_http::Error,
    },
    /// The provider returned a body that did not match the expected shape.
    #[error("metadata provider returned malformed data: {detail}")]
    Malformed {
        /// What was malformed.
        detail: String,
    },
    /// The artist lists more release groups than the provider reads, so none
    /// of them is returned.
    #[error(
        "metadata provider lists {listed} release groups for the artist, more than the {limit} it reads"
    )]
    TooManyReleaseGroups {
        /// Release groups the provider lists for the artist.
        listed: usize,
        /// The most release groups the provider reads for one artist.
        limit: usize,
    },
    /// Any other failure that does not fit the categories above.
    #[error("metadata provider error: {source}")]
    Other {
        /// Underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl MetadataError {
    /// Whether retrying the same call could succeed: true for a rate limit or
    /// an unreachable host, false for anything a retry would meet again.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        // Exhaustive on purpose: a new variant is classified here deliberately.
        match self {
            Self::RateLimited | Self::Unreachable { .. } => true,
            Self::NotFound
            | Self::AuthFailed { .. }
            | Self::Malformed { .. }
            | Self::TooManyReleaseGroups { .. }
            | Self::Other { .. } => false,
        }
    }
}

/// A movie metadata provider behind a uniform interface.
#[async_trait]
pub trait MovieMetadataProviderCore: Send + Sync {
    /// Operator-facing display name of this provider (e.g. `"tmdb"`).
    fn name(&self) -> &str;

    /// Search for movies matching `query`, optionally constrained to `year`.
    ///
    /// Returns the candidate rows in the provider's relevance order. An
    /// empty result is `Ok(Vec::new())`, never an error.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth failure, rate limiting, transport
    /// failure, or a malformed response.
    async fn search_movie(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<MovieCandidate>, MetadataError>;

    /// Fetch the full record for a movie by its TMDB id, from the cache as
    /// `freshness` allows.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the id is unknown, or another
    /// [`MetadataError`] on auth/transport/shape failure.
    async fn get_movie(
        &self,
        tmdb_id: TmdbId,
        freshness: Freshness,
    ) -> Result<MovieDetail, MetadataError>;

    /// Resolve a movie by its IMDb id, returning `None` when the provider has
    /// no movie linked to that id (an empty external-id lookup is a valid,
    /// non-error result — distinct from a transport failure).
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth/transport/shape failure.
    async fn get_movie_by_imdb(
        &self,
        imdb_id: &ImdbId,
    ) -> Result<Option<MovieDetail>, MetadataError>;

    /// The movie an IMDb id names, as a search would list it; `None` when the
    /// provider links no movie to it.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth/transport/shape failure.
    async fn find_movie(&self, imdb_id: &ImdbId) -> Result<Option<MovieCandidate>, MetadataError>;
}

/// A series (TV) metadata provider behind a uniform interface.
#[async_trait]
pub trait SeriesMetadataProviderCore: Send + Sync {
    /// Search for series matching `query`, optionally constrained to first-air
    /// `year`.
    ///
    /// Returns the candidate rows in the provider's relevance order. An empty
    /// result is `Ok(Vec::new())`, never an error.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth failure, rate limiting, transport
    /// failure, or a malformed response.
    async fn search_series(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<SeriesCandidate>, MetadataError>;

    /// Fetch the structural record for a series by its TVDB id, from the cache
    /// as `freshness` allows.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the id is unknown, or another
    /// [`MetadataError`] on auth/transport/shape failure.
    async fn get_series(
        &self,
        id: TvdbId,
        freshness: Freshness,
    ) -> Result<SeriesDetail, MetadataError>;

    /// Fetch every episode of a series by its TVDB id, in the provider's order,
    /// from the cache as `freshness` allows.
    ///
    /// An episodeless series is `Ok(Vec::new())`, never an error.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the id is unknown, or another
    /// [`MetadataError`] on auth/transport/shape failure.
    async fn get_series_episodes(
        &self,
        id: TvdbId,
        freshness: Freshness,
    ) -> Result<Vec<EpisodeDetail>, MetadataError>;

    /// Resolve a TMDB series id to its TVDB counterpart, returning `None` when
    /// the TMDB series is unknown or carries no TVDB cross-reference.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth/transport/shape failure.
    async fn resolve_tvdb_from_tmdb(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TvdbId>, MetadataError>;

    /// The series another catalogue's `id` names, as a search would list it;
    /// `None` when the provider links no series to it.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth/transport/shape failure.
    async fn find_series(
        &self,
        id: &SeriesExternalId,
    ) -> Result<Option<SeriesCandidate>, MetadataError>;
}

/// What any [`SeriesMetadataProviderCore`] also answers, built on its own methods.
#[async_trait]
pub trait SeriesMetadataProviderExt: SeriesMetadataProviderCore {
    /// A series' structural detail together with its episodes, from the cache
    /// as `freshness` allows.
    ///
    /// # Errors
    /// The [`MetadataError`] of the detail or the episode fetch.
    async fn get_series_full(
        &self,
        id: TvdbId,
        freshness: Freshness,
    ) -> Result<SeriesFull, MetadataError>;
}

#[async_trait]
impl<T> SeriesMetadataProviderExt for T
where
    T: SeriesMetadataProviderCore + ?Sized,
{
    async fn get_series_full(
        &self,
        id: TvdbId,
        freshness: Freshness,
    ) -> Result<SeriesFull, MetadataError> {
        let detail = self.get_series(id, freshness).await?;
        let episodes = self.get_series_episodes(id, freshness).await?;
        Ok(SeriesFull { detail, episodes })
    }
}

/// One release group looked up by its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseGroupLookup {
    pub album: AlbumMetadata,
    /// The artists whose own page at the provider is known to list the group;
    /// one the lookup cannot tell of is absent.
    pub listed_for: Vec<MbId>,
}

impl ReleaseGroupLookup {
    /// Whether `artist`'s own page at the provider is known to list the group.
    #[must_use]
    pub fn is_listed_for(&self, artist: &MbId) -> bool {
        self.listed_for.contains(artist)
    }
}

/// A music metadata provider behind a uniform interface.
///
/// The trait is MBID-centric:
/// every fetch takes a validated [`MbId`].
#[async_trait]
pub trait MusicMetadataProviderCore: TrackListings + Send + Sync {
    /// Operator-facing display name of this provider (e.g. `"musicbrainz"`).
    fn name(&self) -> &str;

    /// Search for artists matching `query`.
    ///
    /// Returns the candidate rows in the provider's relevance order. An empty
    /// result is `Ok(Vec::new())`, never an error.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth failure, rate limiting, transport
    /// failure, or a malformed response.
    async fn search_artist(
        &self,
        query: &str,
    ) -> Result<Vec<ArtistMetadataSearchResult>, MetadataError>;

    /// Search for release groups (albums / EPs / compilations) matching
    /// `query`.
    ///
    /// Returns the candidate rows in the provider's relevance order, each
    /// carrying its artist-credit so the add flow can resolve the parent
    /// artist. An empty result is `Ok(Vec::new())`, never an error.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on auth failure, rate limiting, transport
    /// failure, or a malformed response.
    async fn search_release_group(
        &self,
        query: &str,
    ) -> Result<Vec<AlbumMetadataSearchResult>, MetadataError>;

    /// Fetch the full record for an artist by its MusicBrainz id.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the id is unknown, or another
    /// [`MetadataError`] on auth/transport/shape failure.
    async fn get_artist_by_mbid(&self, mb_id: &MbId) -> Result<ArtistMetadata, MetadataError>;

    /// List an artist's release groups (albums) by the artist's MusicBrainz id.
    ///
    /// Returns every release group the provider's own artist page lists, in
    /// the provider's order, never a truncated list. An artist with no release
    /// groups is `Ok(Vec::new())`, never an error.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the artist id is unknown,
    /// [`MetadataError::TooManyReleaseGroups`] when the artist lists more
    /// release groups than the provider reads, or another [`MetadataError`] on
    /// auth/transport/shape failure.
    async fn artist_release_groups(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<AlbumMetadata>, MetadataError>;

    /// Fetch one release group by its MusicBrainz id when its artist credit
    /// names `artist`, whether or not the artist's release groups list it.
    ///
    /// Returns `Ok(None)` when the release group credits other artists only.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the release-group id is unknown,
    /// or another [`MetadataError`] on auth/transport/shape failure.
    async fn credited_release_group(
        &self,
        artist: &MbId,
        release_group: &MbId,
    ) -> Result<Option<ReleaseGroupLookup>, MetadataError>;

    /// Fetch one release group (album) by its MusicBrainz id, whichever artist's
    /// discography lists it.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the release-group id is unknown,
    /// or another [`MetadataError`] on auth/transport/shape failure.
    async fn release_group(&self, mb_id: &MbId) -> Result<ReleaseGroupLookup, MetadataError>;

    /// Fetch the track list for a release group (album) by its MusicBrainz
    /// release-group id. The provider picks one canonical release of the group
    /// and reads its tracks, carrying each track's own disc number and
    /// artist-credit.
    ///
    /// A release group with no tracks is `Ok(Vec::new())`, never an error.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the release-group id is unknown,
    /// or another [`MetadataError`] on auth/transport/shape failure.
    async fn album_tracks(&self, mb_id: &MbId) -> Result<Vec<TrackMetadata>, MetadataError>;

    /// The editions of release group `mb_id` that list a track, the standard
    /// edition first; `None` when no release lists a track.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the release-group id is unknown
    /// or lists no release, or another [`MetadataError`] on
    /// auth/transport/shape failure.
    async fn release_group_editions(&self, mb_id: &MbId)
    -> Result<Option<Editions>, MetadataError>;

    /// The tracks of release (edition) `release`, each with its own disc
    /// number and artist-credit.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the release id is unknown, or
    /// another [`MetadataError`] on auth/transport/shape failure.
    async fn edition_tracks(&self, release: &MbId) -> Result<Vec<TrackMetadata>, MetadataError>;

    /// The length in milliseconds of recording `recording`; `None` when the
    /// provider knows none.
    ///
    /// # Errors
    /// Returns [`MetadataError::NotFound`] when the recording id is unknown, or
    /// another [`MetadataError`] on auth/transport/shape failure.
    async fn recording_length(&self, recording: &MbId) -> Result<Option<i64>, MetadataError>;
}

/// The lengths a music provider lists for a track beyond the one an album
/// stores.
#[async_trait]
pub trait TrackListings: Send + Sync {
    /// Every track of every release of release group `mb_id`, each with its
    /// own disc number, track number, title, recording and length.
    ///
    /// # Errors
    /// [`MetadataError::NotFound`] for a group the provider does not know,
    /// [`MetadataError::Malformed`] for an answer that does not read, another
    /// [`MetadataError`] on rate limiting or transport failure.
    async fn release_group_listings(
        &self,
        mb_id: &MbId,
    ) -> Result<Vec<TrackMetadata>, MetadataError>;

    /// Every length in milliseconds the provider lists for recording
    /// `recording`: its own and each release track's, from MusicBrainz's first
    /// 25 releases of it.
    ///
    /// # Errors
    /// [`MetadataError::NotFound`] for a recording the provider does not know,
    /// [`MetadataError::Malformed`] for an answer that does not read, another
    /// [`MetadataError`] on rate limiting or transport failure.
    async fn recording_listed_lengths(&self, recording: &MbId) -> Result<Vec<i64>, MetadataError>;
}

#[cfg(test)]
mod test {
    use super::MetadataError;

    #[test]
    fn only_a_rate_limit_or_an_unreachable_host_is_retryable() {
        let errors = [
            MetadataError::RateLimited,
            MetadataError::Unreachable {
                source: cider_http::Error::Timeout,
            },
            MetadataError::NotFound,
            MetadataError::AuthFailed {
                reason: "rejected key".to_owned(),
            },
            MetadataError::Malformed {
                detail: "not json".to_owned(),
            },
            MetadataError::TooManyReleaseGroups {
                listed: 1_200,
                limit: 1_000,
            },
            MetadataError::Other {
                source: "unclassified".into(),
            },
        ];

        assert_eq!(
            vec![true, true, false, false, false, false, false],
            errors
                .iter()
                .map(MetadataError::is_retryable)
                .collect::<Vec<_>>(),
            "a retry can clear a rate limit or an unreachable host and nothing else",
        );
    }
}
