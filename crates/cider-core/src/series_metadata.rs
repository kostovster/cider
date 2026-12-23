//! Series (TV) metadata transfer types — the shape a series metadata
//! provider returns to the orchestrator, independent of any one provider's
//! wire format.
//!
//! Fields are public: these are transfer records carrying no invariant beyond
//! what their construction site enforces.

use std::collections::BTreeSet;

use jiff::Timestamp;
use url::Url;

use crate::ImdbId;
use crate::TmdbId;
use crate::TvdbId;

/// Where a series sits in its broadcast lifecycle.
///
/// Mapped from the provider's status string; an unrecognised provider status
/// is a malformed response, not a silent default (the adapter fails loudly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum SeriesStatus {
    /// The series is still in production and airing new episodes.
    Continuing,
    /// The series has concluded; no further episodes are expected.
    Ended,
    /// The series is announced but has not yet aired its first episode.
    Upcoming,
}

/// An id another catalogue gives a series, which the provider resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesExternalId {
    Tvdb(TvdbId),
    Imdb(ImdbId),
}

/// A single series search result — enough to disambiguate and pick, not the
/// full record.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SeriesCandidate {
    /// Display title in the operator's region language.
    pub title: String,
    /// Original-language title, when it differs and the provider supplies it.
    pub original_title: Option<String>,
    /// First-air year, when the provider knows one.
    pub year: Option<u16>,
    /// Short synopsis, when present.
    pub overview: Option<String>,
    /// TMDB identifier of this candidate, when cross-referable.
    pub tmdb_id: Option<TmdbId>,
    /// IMDb identifier of this candidate, when cross-referable.
    pub imdb_id: Option<ImdbId>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<Url>,
}

/// The full structural metadata record for a single series, fetched after a
/// candidate is chosen. Episodes are fetched separately (see [`EpisodeDetail`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SeriesDetail {
    /// Display title in the operator's region language.
    pub title: String,
    /// Original-language title, when it differs and the provider supplies it.
    pub original_title: Option<String>,
    /// First-air year, when the provider knows one.
    pub year: Option<u16>,
    /// Broadcast lifecycle status.
    pub status: SeriesStatus,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// IMDb identifier, when the provider has it linked.
    pub imdb_id: Option<ImdbId>,
    /// TMDB identifier, when the provider has it linked.
    pub tmdb_id: Option<TmdbId>,
    /// TVDB identifier, when the provider has it linked.
    pub tvdb_id: Option<TvdbId>,
    /// Genre names.
    pub genres: Vec<String>,
    /// Originating network / broadcaster, when known.
    pub network: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<Url>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<Url>,
    /// ISO 639-1 original-language code (e.g. `en`) as the provider sends it,
    /// when known.
    pub original_language: Option<String>,
    /// YouTube video key of the best official trailer (e.g. `abc123`), when the
    /// provider surfaces one. Embeds as `youtube.com/embed/{key}`.
    pub trailer_key: Option<String>,
    /// Top cast member display names, in billing order.
    pub cast: Vec<String>,
    /// Region content rating (e.g. `R`) for the operator's region, when known.
    pub certification: Option<String>,
}

/// One episode of a series.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EpisodeDetail {
    /// Season number this episode belongs to (`0` for specials).
    pub season_number: u16,
    /// Episode number within its season.
    pub episode_number: u16,
    /// Series-absolute episode number, when the provider tracks one.
    pub absolute_number: Option<u16>,
    /// Episode title, when present.
    pub title: Option<String>,
    /// First-aired timestamp (anchored at midnight UTC for a bare date), when
    /// known.
    pub aired_at: Option<Timestamp>,
    /// Synopsis, when present.
    pub overview: Option<String>,
}

/// A series' structural detail composed with its full episode list.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SeriesFull {
    /// The structural series record.
    pub detail: SeriesDetail,
    /// Every episode of the series, in the provider's order.
    pub episodes: Vec<EpisodeDetail>,
}

impl SeriesFull {
    /// The seasons the provider lists an episode of.
    #[must_use]
    pub fn season_numbers(&self) -> BTreeSet<u16> {
        self.episodes
            .iter()
            .map(|episode| episode.season_number)
            .collect()
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use url::Url;

    use super::{EpisodeDetail, SeriesCandidate, SeriesDetail, SeriesFull, SeriesStatus};
    use crate::{ImdbId, TmdbId, TvdbId};

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("fixture url parses")
    }

    #[test]
    fn candidate_holds_its_fields() {
        let candidate = SeriesCandidate {
            title: "Breaking Bad".to_owned(),
            original_title: None,
            year: Some(2008),
            overview: Some("A chemistry teacher...".to_owned()),
            tmdb_id: Some(TmdbId::try_from(1396_i64).expect("valid tmdb id")),
            imdb_id: Some(ImdbId::try_from("tt0903747").expect("valid imdb id")),
            poster_url: Some(url("https://example.com/poster.jpg")),
        };
        assert_eq!(
            1396,
            candidate.tmdb_id.expect("tmdb id").get(),
            "the candidate keeps its TMDB id"
        );
        assert_eq!(Some(2008), candidate.year);
    }

    #[test]
    fn detail_carries_full_record() {
        let detail = SeriesDetail {
            title: "Breaking Bad".to_owned(),
            original_title: Some("Breaking Bad".to_owned()),
            year: Some(2008),
            status: SeriesStatus::Ended,
            overview: Some("A chemistry teacher...".to_owned()),
            imdb_id: Some(ImdbId::try_from("tt0903747").expect("valid imdb id")),
            tmdb_id: Some(TmdbId::try_from(1396_i64).expect("valid tmdb id")),
            tvdb_id: Some(TvdbId::try_from(81189_i64).expect("valid tvdb id")),
            genres: vec!["Drama".to_owned(), "Crime".to_owned()],
            network: Some("AMC".to_owned()),
            poster_url: Some(url("https://example.com/poster.jpg")),
            backdrop_url: Some(url("https://example.com/backdrop.jpg")),
            original_language: None,
            trailer_key: Some("abc123".to_owned()),
            cast: vec!["Bryan Cranston".to_owned(), "Aaron Paul".to_owned()],
            certification: Some("TV-MA".to_owned()),
        };
        assert_eq!(SeriesStatus::Ended, detail.status);
        assert_eq!(Some("AMC".to_owned()), detail.network);
        assert_eq!(Some("abc123".to_owned()), detail.trailer_key);
        assert_eq!(
            vec!["Bryan Cranston".to_owned(), "Aaron Paul".to_owned()],
            detail.cast
        );
        assert_eq!(Some("TV-MA".to_owned()), detail.certification);
    }

    #[test]
    fn episode_holds_optional_fields_as_none() {
        let episode = EpisodeDetail {
            season_number: 1,
            episode_number: 1,
            absolute_number: None,
            title: None,
            aired_at: None,
            overview: None,
        };
        assert_eq!(1, episode.season_number);
        assert_eq!(None, episode.absolute_number);
    }

    #[test]
    fn full_composes_detail_and_episodes() {
        let detail = SeriesDetail {
            title: "Breaking Bad".to_owned(),
            original_title: None,
            year: Some(2008),
            status: SeriesStatus::Ended,
            overview: None,
            imdb_id: None,
            tmdb_id: None,
            tvdb_id: Some(TvdbId::try_from(81189_i64).expect("valid tvdb id")),
            genres: Vec::new(),
            network: None,
            poster_url: None,
            backdrop_url: None,
            original_language: None,
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        };
        let full = SeriesFull {
            detail,
            episodes: vec![EpisodeDetail {
                season_number: 1,
                episode_number: 1,
                absolute_number: Some(1),
                title: Some("Pilot".to_owned()),
                aired_at: None,
                overview: None,
            }],
        };
        assert_eq!(1, full.episodes.len());
        assert_eq!("Breaking Bad", full.detail.title);
    }
}
