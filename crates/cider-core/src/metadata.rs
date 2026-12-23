// Fields are public: these are transfer records carrying no invariant beyond what their construction site enforces.

use jiff::Timestamp;
use url::Url;

use crate::ImdbId;
use crate::ReleaseDates;
use crate::TmdbId;

/// A single movie search result — enough to disambiguate and pick, not the
/// full record.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MovieCandidate {
    pub tmdb_id: TmdbId,
    /// Display title in the operator's region language.
    pub title: String,
    /// Release year, when TMDB knows one.
    pub year: Option<u16>,
    /// Short synopsis, when present.
    pub overview: Option<String>,
    pub poster_url: Option<Url>,
}

/// The full metadata record for a single movie, fetched after a candidate is
/// chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MovieDetail {
    /// Display title in the operator's region language.
    pub title: String,
    /// Original-language title, when it differs and TMDB provides it.
    pub original_title: Option<String>,
    /// Release year, when TMDB knows one.
    pub year: Option<u16>,
    /// Runtime in whole minutes, when TMDB knows it.
    pub runtime_minutes: Option<u16>,
    /// IMDb identifier, when TMDB has it linked.
    pub imdb_id: Option<ImdbId>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// TMDB genre names.
    pub genres: Vec<String>,
    /// Theatrical release date for the operator's region; when the provider
    /// lists no cinema, digital or physical date for that region, its primary
    /// release date instead. `None` when neither is known.
    pub in_cinemas_at: Option<Timestamp>,
    /// Digital (streaming / purchase) release date, when known.
    pub digital_release_at: Option<Timestamp>,
    /// Physical (disc) release date, when known.
    pub physical_release_at: Option<Timestamp>,
    pub poster_url: Option<Url>,
    pub backdrop_url: Option<Url>,
    /// ISO 639-1 original-language code (e.g. `en`), when known.
    pub language: Option<String>,
    /// YouTube video key of the best official trailer (e.g. `abc123`), when the
    /// provider surfaces one. Embeds as `youtube.com/embed/{key}`.
    pub trailer_key: Option<String>,
    /// Top cast member display names, in billing order.
    pub cast: Vec<String>,
    /// Region content rating (e.g. `R`) for the operator's region, when known.
    pub certification: Option<String>,
}

impl MovieDetail {
    #[must_use]
    pub const fn release_dates(&self) -> ReleaseDates {
        ReleaseDates {
            cinema: self.in_cinemas_at,
            digital: self.digital_release_at,
            physical: self.physical_release_at,
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use url::Url;

    use super::{MovieCandidate, MovieDetail};
    use crate::{ImdbId, TmdbId};

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("fixture url parses")
    }

    #[test]
    fn candidate_holds_its_fields() {
        let candidate = MovieCandidate {
            tmdb_id: TmdbId::try_from(550_i64).expect("valid tmdb id"),
            title: "Fight Club".to_owned(),
            year: Some(1999),
            overview: Some("An insomniac office worker...".to_owned()),
            poster_url: Some(url("https://image.tmdb.org/poster.jpg")),
        };
        assert_eq!(550, candidate.tmdb_id.get());
        assert_eq!(Some(1999), candidate.year);
    }

    #[test]
    fn detail_holds_optional_fields_as_none() {
        let detail = MovieDetail {
            title: "Untitled".to_owned(),
            original_title: None,
            year: None,
            runtime_minutes: None,
            imdb_id: None,
            overview: None,
            genres: Vec::new(),
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            poster_url: None,
            backdrop_url: None,
            language: None,
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        };
        assert!(detail.genres.is_empty());
        assert!(detail.cast.is_empty());
        assert_eq!(None, detail.imdb_id);
    }

    #[test]
    fn detail_carries_full_record() {
        let detail = MovieDetail {
            title: "Fight Club".to_owned(),
            original_title: Some("Fight Club".to_owned()),
            year: Some(1999),
            runtime_minutes: Some(139),
            imdb_id: Some(ImdbId::try_from("tt0137523").expect("valid imdb id")),
            overview: Some("An insomniac office worker...".to_owned()),
            genres: vec!["Drama".to_owned()],
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            poster_url: Some(url("https://image.tmdb.org/poster.jpg")),
            backdrop_url: Some(url("https://image.tmdb.org/backdrop.jpg")),
            language: Some("en".to_owned()),
            trailer_key: Some("abc123".to_owned()),
            cast: vec!["Brad Pitt".to_owned(), "Edward Norton".to_owned()],
            certification: Some("R".to_owned()),
        };
        assert_eq!(Some(139), detail.runtime_minutes);
        assert_eq!(vec!["Drama".to_owned()], detail.genres);
        assert_eq!(Some("abc123".to_owned()), detail.trailer_key);
        assert_eq!(
            vec!["Brad Pitt".to_owned(), "Edward Norton".to_owned()],
            detail.cast
        );
        assert_eq!(Some("R".to_owned()), detail.certification);
    }
}
