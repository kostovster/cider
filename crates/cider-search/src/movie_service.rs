//! Movie-aware search over [`SearchService`]: the availability gate the
//! automatic searches apply, the operator's ungated search, and the
//! prerelease drop until a home release is out.

use std::collections::BTreeSet;

use jiff::Timestamp;

use cider_core::{IndexerCategory, Movie, QualityProfile, ReleaseDate, SearchOpening};

use crate::orchestrator::SearchTarget;
use crate::service::{
    Diagnosed, IndexerFailures, ReleaseView, SearchService, SearchServiceError, TargetedSearch,
};

/// Whether a movie may be searched yet, and what opens its search when it may
/// not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovieAvailability {
    /// The movie's first release has come out — searching is allowed.
    Searchable,
    /// The movie is not out yet; the search is held.
    Blocked {
        /// The release that opens the search and its day; `None` while no
        /// release date is known.
        opens: Option<ReleaseDate>,
    },
}

impl MovieAvailability {
    /// Whether searching is allowed.
    #[must_use]
    pub const fn is_searchable(self) -> bool {
        matches!(self, Self::Searchable)
    }
}

/// Movie-aware search: the availability gate and the prerelease drop layered
/// over the media-agnostic [`SearchService`].
///
/// Cheap to construct (borrows [`SearchService`]); built per request.
pub struct MovieSearch<'a> {
    search: &'a SearchService<'a>,
}

impl<'a> MovieSearch<'a> {
    /// Bind a movie search to an underlying [`SearchService`].
    #[must_use]
    pub const fn new(search: &'a SearchService<'a>) -> Self {
        Self { search }
    }

    /// Whether `movie` may be searched as of `now`: once its first release has
    /// come out. A movie with no release date is held.
    #[must_use]
    pub fn availability(movie: &Movie, now: Timestamp) -> MovieAvailability {
        match movie.release_dates().opening(now) {
            SearchOpening::Open => MovieAvailability::Searchable,
            SearchOpening::On(date) => MovieAvailability::Blocked { opens: Some(date) },
            SearchOpening::Undated => MovieAvailability::Blocked { opens: None },
        }
    }

    /// The automatic search for `movie`: its kept releases ranked best first,
    /// or the hold when it is not out yet (no indexer is asked), with the
    /// releases dropped as unmatched and the failed indexers.
    ///
    /// # Errors
    /// Propagates any [`SearchServiceError`] from the underlying search.
    pub async fn search_diagnosed(
        &self,
        movie: &Movie,
        profile: QualityProfile,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        now: Timestamp,
    ) -> Result<Diagnosed<MovieSearchOutcome>, SearchServiceError> {
        if !Self::availability(movie, now).is_searchable() {
            return Ok(Diagnosed {
                value: MovieSearchOutcome::Blocked,
                unmatched: Vec::new(),
                failures: IndexerFailures::default(),
            });
        }
        let found = self
            .search_by_hand_diagnosed(movie, profile, categories, indexer_filter, now)
            .await?;
        Ok(found.map(|releases| MovieSearchOutcome::Searched { releases }))
    }

    /// The operator's search for `movie`: its kept releases ranked best first,
    /// whatever its release dates say, with the releases dropped as unmatched
    /// and the failed indexers.
    ///
    /// # Errors
    /// Propagates any [`SearchServiceError`] from the underlying search.
    pub async fn search_by_hand_diagnosed(
        &self,
        movie: &Movie,
        profile: QualityProfile,
        categories: &BTreeSet<IndexerCategory>,
        indexer_filter: &[String],
        now: Timestamp,
    ) -> Result<Diagnosed<Vec<ReleaseView>>, SearchServiceError> {
        let before_home_release = !movie.release_dates().home_release_out(now);
        let TargetedSearch {
            kept,
            unmatched,
            failures,
            ..
        } = self
            .search
            .search_targeted_diagnosed(
                &movie_query_text(movie),
                categories,
                indexer_filter,
                profile,
                SearchTarget::for_library([movie.title.clone()])
                    .with_before_home_release(before_home_release)
                    .with_original_language(movie.original_language.clone()),
            )
            .await?;
        Ok(Diagnosed {
            value: kept,
            unmatched,
            failures,
        })
    }
}

/// The result of the automatic movie search: the ranked releases, or the hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MovieSearchOutcome {
    /// The gate allowed the search; carries the kept (non-disqualified)
    /// releases, ranked best → worst.
    Searched {
        /// Ranked releases that survived the prerelease drop.
        releases: Vec<ReleaseView>,
    },
    /// The movie is not out yet, so the gate held the search.
    Blocked,
}

// The title is folded to its scene form first, so a library title carrying an apostrophe or other scene-hostile punctuation (`Marvel's`, `Face/Off`) becomes the form the indexers key on.
fn movie_query_text(movie: &Movie) -> String {
    let title = cider_core::clean_title(&movie.title);
    match movie.year {
        Some(year) => format!("{title} ({year})"),
        None => title,
    }
}

#[cfg(test)]
mod test {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        reason = "tests may panic to signal failure"
    )]

    // The indexer fixtures below are wiremock servers on `127.0.0.1`, which the fail-closed default policy refuses — these tests exercise the search, not the guard, so they carry the operator's opt-in explicitly.
    fn dialling_cache() -> crate::AdapterCache {
        crate::AdapterCache::with_policy(cider_common::settings_validation::EgressPolicy::new(true))
    }
    use std::collections::BTreeSet;

    use jiff::{SignedDuration, Timestamp};
    use wiremock::MockServer;

    use cider_core::{
        ImdbId, Language, LanguageCode, MediaType, Movie, MovieRelease, ProfileLanguage,
        QualityProfile, QualityTier, ReleaseDate, TmdbId, TrackerKind,
    };
    use cider_storage::Storage;
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_test_support::mocks::{self, FeedItem};

    use super::{MovieAvailability, MovieSearch, MovieSearchOutcome};
    use crate::service::SearchService;

    fn now() -> Timestamp {
        "2026-05-29T00:00:00Z"
            .parse::<Timestamp>()
            .expect("fixed now is valid")
    }

    // A monitored movie out in cinemas a year ago, with no home release date; tests set only the dates they exercise.
    fn movie() -> Movie {
        Movie {
            id: 1,
            tmdb_id: TmdbId::try_from(550_i64).expect("valid tmdb id"),
            imdb_id: None,
            title: "The Matrix".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(1999),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id: 1,
            quality_profile_id: 1,
            in_cinemas_at: Some(now() - SignedDuration::from_hours(24 * 365)),
            digital_release_at: None,
            physical_release_at: None,
            added_at: now(),
            last_search_at: None,
        }
    }

    fn profile() -> QualityProfile {
        let order = vec![
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
            QualityTier::Sdtv,
        ];
        QualityProfile {
            name: "any".to_owned(),
            media_type: MediaType::Movies,
            allowed: order.iter().copied().collect(),
            preferred_order: order,
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl1080p,
            language: ProfileLanguage::Any,
        }
    }

    #[test]
    fn movie_query_text_composes_title_and_year() {
        let m = movie();
        assert_eq!("The Matrix (1999)", super::movie_query_text(&m));
    }

    #[test]
    fn movie_query_text_cleans_scene_hostile_punctuation_in_the_title() {
        let mut m = movie();
        m.title = "Marvel's The Avengers".to_owned();
        m.year = Some(2012);
        assert_eq!("Marvels The Avengers (2012)", super::movie_query_text(&m));
    }

    #[test]
    fn movie_query_text_without_year_is_the_clean_bare_title() {
        let mut m = movie();
        m.title = "Face/Off".to_owned();
        m.year = None;
        assert_eq!("Face Off", super::movie_query_text(&m));
    }

    #[test]
    fn a_movie_in_cinemas_is_searchable_while_its_digital_release_is_ahead() {
        let m = Movie {
            digital_release_at: Some(now() + SignedDuration::from_hours(24 * 60)),
            ..movie()
        };
        assert_eq!(
            MovieAvailability::Searchable,
            MovieSearch::availability(&m, now())
        );
    }

    #[test]
    fn a_movie_not_out_yet_is_blocked_until_its_first_release() {
        let mut m = movie();
        m.in_cinemas_at = Some(now() + SignedDuration::from_hours(24));
        m.digital_release_at = Some(now() + SignedDuration::from_hours(24 * 60));
        assert_eq!(
            MovieAvailability::Blocked {
                opens: Some(ReleaseDate {
                    release: MovieRelease::Cinema,
                    at: now() + SignedDuration::from_hours(24),
                }),
            },
            MovieSearch::availability(&m, now()),
        );

        m.in_cinemas_at = Some(now() - SignedDuration::from_hours(24));
        assert_eq!(
            MovieAvailability::Searchable,
            MovieSearch::availability(&m, now())
        );
    }

    #[test]
    fn a_movie_with_no_release_date_is_blocked_undated() {
        let m = Movie {
            in_cinemas_at: None,
            ..movie()
        };
        assert_eq!(
            MovieAvailability::Blocked { opens: None },
            MovieSearch::availability(&m, now()),
        );
    }

    // The cam carries an explicit 480p resolution so its tier (`Sdtv`) is allowed by the test profile — only the prerelease cliff can disqualify it, isolating the rule under test from the tier cliff.
    async fn newznab_mock() -> MockServer {
        let server = MockServer::start().await;
        let body = mocks::feed(&[
            FeedItem {
                length: 2000,
                seeders: Some(50),
                ..mocks::torznab_item(
                    "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
                    "magnet:?xt=urn:btih:web",
                    2040,
                )
            },
            FeedItem {
                length: 1000,
                seeders: Some(99),
                ..mocks::torznab_item(
                    "The.Matrix.1999.480p.CAM.XViD-RIPPERS",
                    "magnet:?xt=urn:btih:cam",
                    2040,
                )
            },
        ]);
        mocks::mount_search(&server, None, &body, None).await;
        server
    }

    async fn add_indexer(storage: &Storage, server: &MockServer) {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Torznab,
                &format!("{}/api", server.uri()),
                &[2040],
            ))
            .await
            .expect("create indexer");
    }

    #[tokio::test]
    async fn blocked_movie_returns_blocked_without_touching_indexers() {
        // No indexer is configured: if the gate let the search through it would
        // still succeed (empty result), so a Blocked outcome proves the gate
        // short-circuited before the fan-out.
        let TestStorage { storage, dir: _dir } = storage().await;
        let service = SearchService::new(&storage, crate::AdapterCache::default());
        let movie_search = MovieSearch::new(&service);

        let m = Movie {
            in_cinemas_at: Some(now() + SignedDuration::from_hours(24 * 7)),
            ..movie()
        };

        let outcome = movie_search
            .search_diagnosed(&m, profile(), &BTreeSet::new(), &[], now())
            .await
            .expect("search")
            .value;
        assert_eq!(MovieSearchOutcome::Blocked, outcome);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_cam_is_refused_until_a_home_release_has_come_out() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_mock().await;
        add_indexer(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());
        let day = SignedDuration::from_hours(24);
        let second = SignedDuration::from_secs(1);
        let dated = |digital: Option<Timestamp>, physical: Option<Timestamp>| Movie {
            digital_release_at: digital,
            physical_release_at: physical,
            ..movie()
        };

        let mut kept = Vec::new();
        for m in [
            dated(None, None),
            dated(Some(now() + day * 120), None),
            dated(Some(now() + second), None),
            dated(Some(now()), None),
            dated(Some(now() + day * 30), Some(now() - day)),
            dated(Some(now() - day), None),
        ] {
            kept.push(search_titles(&service, &m).await);
        }

        let web = "The.Matrix.1999.1080p.WEB-DL.x264-FLUX";
        let cam = "The.Matrix.1999.480p.CAM.XViD-RIPPERS";
        assert_eq!(
            [
                vec![web],
                vec![web],
                vec![web],
                vec![web, cam],
                vec![web, cam],
                vec![web, cam],
            ],
            kept.iter()
                .map(|titles| titles.iter().map(String::as_str).collect::<Vec<_>>())
                .collect::<Vec<_>>()
                .as_slice(),
            "a cam is refused while no home release has come out, and kept from the first one on",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_automatic_search_refuses_a_cam_before_the_home_release_too() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = newznab_mock().await;
        add_indexer(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());
        let m = Movie {
            digital_release_at: Some(now() + SignedDuration::from_hours(24 * 120)),
            ..movie()
        };

        let outcome = MovieSearch::new(&service)
            .search_diagnosed(&m, profile(), &BTreeSet::new(), &[], now())
            .await
            .expect("search")
            .value;
        let MovieSearchOutcome::Searched { releases } = outcome else {
            panic!("a movie out in cinemas must search");
        };
        assert_eq!(
            vec!["The.Matrix.1999.1080p.WEB-DL.x264-FLUX"],
            releases
                .iter()
                .map(|release| release.title.as_str())
                .collect::<Vec<_>>(),
        );
        storage.close().await;
    }

    // The operator's search (the manual picker) through the same scorer, its titles sorted.
    async fn search_titles(service: &SearchService<'_>, movie: &Movie) -> Vec<String> {
        let mut titles: Vec<String> = MovieSearch::new(service)
            .search_by_hand_diagnosed(movie, profile(), &BTreeSet::new(), &[], now())
            .await
            .expect("search")
            .value
            .into_iter()
            .map(|release| release.title)
            .collect();
        titles.sort();
        titles
    }

    #[tokio::test]
    async fn the_indexer_imdb_id_reaches_the_release_view() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let body = mocks::feed(&[FeedItem {
            length: 2000,
            seeders: Some(50),
            extra: r#"<torznab:attr name="imdb" value="133093"/>"#.to_owned(),
            ..mocks::torznab_item(
                "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
                "magnet:?xt=urn:btih:web",
                2040,
            )
        }]);
        mocks::mount_search(&server, None, &body, None).await;
        add_indexer(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());

        let outcome = MovieSearch::new(&service)
            .search_diagnosed(&movie(), profile(), &BTreeSet::new(), &[], now())
            .await
            .expect("search")
            .value;
        let MovieSearchOutcome::Searched { releases } = outcome else {
            panic!("a movie out in cinemas must search");
        };
        assert_eq!(
            vec![Some("tt0133093")],
            releases
                .iter()
                .map(|release| release.imdb_id.as_ref().map(ImdbId::as_str))
                .collect::<Vec<_>>(),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_search_admits_its_original_language() {
        const KOREAN: &str = "Parasite.2019.KOREAN.1080p.WEB-DL.x264-GRP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        let body = mocks::feed(&[FeedItem {
            length: 2000,
            seeders: Some(50),
            ..mocks::torznab_item(KOREAN, "magnet:?xt=urn:btih:ko", 2040)
        }]);
        mocks::mount_search(&server, None, &body, None).await;
        add_indexer(&storage, &server).await;
        let service = SearchService::new(&storage, dialling_cache());
        let english = QualityProfile {
            language: ProfileLanguage::Only(Language::English),
            ..profile()
        };
        let titles_for = |original: Option<&str>| {
            let movie = Movie {
                title: "Parasite".to_owned(),
                year: Some(2019),
                original_language: original.and_then(LanguageCode::parse),
                ..movie()
            };
            let english = english.clone();
            let service = &service;
            async move {
                let outcome = MovieSearch::new(service)
                    .search_diagnosed(&movie, english, &BTreeSet::new(), &[], now())
                    .await
                    .expect("search")
                    .value;
                let MovieSearchOutcome::Searched { releases } = outcome else {
                    panic!("a movie out in cinemas must search");
                };
                releases
                    .into_iter()
                    .map(|release| release.title)
                    .collect::<Vec<_>>()
            }
        };

        assert_eq!(
            vec![KOREAN.to_owned()],
            titles_for(Some("ko")).await,
            "a Korean-original movie keeps its KOREAN release",
        );
        assert!(
            titles_for(None).await.is_empty(),
            "with the original unknown, only the profile language passes",
        );
        storage.close().await;
    }
}
