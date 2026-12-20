//! The TV query type, the sources a leg's search may ask and the
//! blocklist-aware release picker shared by every acquisition strategy.
//!
//! What the search is *for* — the library titles, the prerelease flag — is
//! not here: it belongs to the sub-scope, not to one of its several queries,
//! and lives in `SearchTarget`.

use std::collections::BTreeSet;
use std::pin::Pin;

use cider_core::MediaType;
use cider_download::ReleaseUrlKind;
use cider_indexers::IndexerCategory;
use cider_search::{ReleaseView, TvSearch};
use cider_storage::{IndexerRecord, Storage, StorageError};

/// One outbound TV search request.
pub struct AcquisitionQuery {
    /// The free-text query (`"Breaking Bad S03E07"`, `"Breaking Bad S03"`,
    /// `"Breaking Bad"`).
    pub text: String,
    /// The categories the search scopes to; an empty set searches every
    /// category.
    pub categories: BTreeSet<IndexerCategory>,
    /// Structured season/episode context for a torznab `tvsearch`; `None` for
    /// a plain `t=search`.
    pub tv: Option<TvSearch>,
}

/// The indexer categories one leg's searches scope to.
pub struct SearchCategories {
    leg: MediaType,
    categories: &'static [IndexerCategory],
}

impl SearchCategories {
    /// TV: HD, UHD, anime.
    pub const TV: Self = Self {
        leg: MediaType::Tv,
        categories: &[
            IndexerCategory::TVHD,
            IndexerCategory::TVUHD,
            IndexerCategory::TVAnime,
        ],
    };
    /// Movies: foreign, HD, UHD, Blu-ray.
    pub const MOVIES: Self = Self {
        leg: MediaType::Movies,
        categories: &[
            IndexerCategory::MoviesForeign,
            IndexerCategory::MoviesHD,
            IndexerCategory::MoviesUHD,
            IndexerCategory::MoviesBluray,
        ],
    };
    /// Music: MP3, lossless.
    pub const MUSIC: Self = Self {
        leg: MediaType::Music,
        categories: &[IndexerCategory::MusicMP3, IndexerCategory::MusicLossless],
    };

    /// The categories a search of this leg takes.
    pub fn set(&self) -> BTreeSet<IndexerCategory> {
        self.categories.iter().copied().collect()
    }

    fn served_by(&self, record: &IndexerRecord) -> bool {
        if cider_search::joins_torrent_fan_out(record.kind) {
            record
                .categories
                .iter()
                .any(|category| self.categories.contains(category))
        } else {
            cider_search::searched_for(self.leg, record.kind)
        }
    }
}

/// The enabled indexers a search of `categories` asks: each serving them, and
/// none out for a cause only a probe ends.
///
/// # Errors
/// [`StorageError`] when the indexers cannot be read.
pub async fn search_sources(
    storage: &Storage,
    categories: &SearchCategories,
) -> Result<Vec<IndexerRecord>, StorageError> {
    Ok(storage
        .indexers()
        .list()
        .await?
        .into_iter()
        // A row waiting out a rate limit or timeouts stays a source, so its
        // searches still record that no source was available.
        .filter(|record| {
            record.enabled
                && categories.served_by(record)
                && record
                    .sit_out
                    .as_ref()
                    .is_none_or(|run| run.cause().is_search_cleared())
        })
        .collect())
}

/// The first ranked release that both satisfies `accept` and is not blocklisted,
/// or `None` when every candidate is rejected.
///
/// The blocklist verdict is [`ReleaseView::blocklisted`], stamped onto every
/// candidate by the search that produced it — a snapshot of the blocklist
/// as of that search, not a fresh read.
///
/// A candidate its indexer reports no seeders for is passed over for the first
/// one that may have some (an unreported count keeps its rank), and picked only
/// when no other is left: a torrent nobody seeds stalls, and its retirement
/// blocklists it and backs the target off.
pub fn pick(
    candidates: &[ReleaseView],
    accept: impl Fn(&ReleaseView) -> bool,
) -> Option<&ReleaseView> {
    let mut grabbable = candidates
        .iter()
        .filter(|release| accept(release) && !release.blocklisted());
    grabbable.next().map(|first| {
        if first.is_unseeded() {
            grabbable
                .find(|release| !release.is_unseeded())
                .unwrap_or(first)
        } else {
            first
        }
    })
}

/// The transport a grab sends `release` over, or `None` for a link no grab
/// accepts.
pub fn release_url_kind(release: &ReleaseView) -> Option<ReleaseUrlKind> {
    release
        .release_url()
        .ok()
        .map(|release_url| ReleaseUrlKind::from(&release_url))
}

/// The transports no enabled download client that builds takes, among those a
/// set of candidates is sent over.
pub struct Unserviceable(Vec<ReleaseUrlKind>);

impl Unserviceable {
    /// The transports of `releases` that `accepts_any` says no client takes,
    /// asking once per transport.
    ///
    /// # Errors
    /// The first error `accepts_any` answers.
    pub async fn among<'clients, E>(
        releases: &[ReleaseView],
        accepts_any: impl Fn(
            ReleaseUrlKind,
        )
            -> Pin<Box<dyn Future<Output = Result<bool, E>> + Send + 'clients>>,
    ) -> Result<Self, E> {
        // `accepts_any` hands back a boxed `Send` future rather than being an
        // async closure: an async closure's future cannot be required `Send`,
        // and the engine's search must stay `Send` to run on the loop's task.
        let mut asked = Vec::new();
        let mut refused = Vec::new();
        for kind in releases.iter().filter_map(release_url_kind) {
            if asked.contains(&kind) {
                continue;
            }
            asked.push(kind);
            if !accepts_any(kind).await? {
                refused.push(kind);
            }
        }
        Ok(Self(refused))
    }

    /// Whether no client takes `release`; never for a link no grab accepts.
    pub fn refuses(&self, release: &ReleaseView) -> bool {
        release_url_kind(release).is_some_and(|kind| self.0.contains(&kind))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::{BTreeMap, BTreeSet};
    use std::convert::Infallible;
    use std::sync::Mutex;
    use std::time::Duration;

    use jiff::Timestamp;

    use cider_core::{ReleaseProtocol, TrackerKind};
    use cider_download::ReleaseUrlKind;
    use cider_search::{ReleaseView, ReleaseViewParts, ScoreView};
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_storage::{
        IndexerSearchOutcome, Judge, ProbeReport, ProbeVerdict, Prober, SearchDial,
        SearchOutcomeKind, SourceCause, Storage,
    };

    fn release(release_id: &str, blocklisted: bool) -> ReleaseView {
        seeded(release_id, Some(1), blocklisted)
    }

    fn seeded(release_id: &str, seeders: Option<u32>, blocklisted: bool) -> ReleaseView {
        ReleaseView::from_parts(ReleaseViewParts {
            release_id: release_id.to_owned(),
            title: format!("Show S01E01 1080p [{release_id}]"),
            download_url: format!("magnet:?xt=urn:btih:{release_id}"),
            protocol: ReleaseProtocol::Torrent,
            size_bytes: 1,
            seeders,
            leechers: None,
            quality: "web-dl-1080p".to_owned(),
            published_at: 0,
            categories: vec![5040],
            served_by: "primary".to_owned(),
            indexers: vec!["primary".to_owned()],
            score: ScoreView {
                total: 100,
                components: BTreeMap::new(),
            },
            source_signals: None,
            expected_audio_count: None,
            blocklisted,
        })
    }

    #[test]
    fn the_first_accepted_candidate_the_search_did_not_flag_is_picked() {
        let candidates = vec![
            release("unaccepted", false),
            release("flagged", true),
            release("grabbable", false),
        ];
        let chosen = super::pick(&candidates, |release| release.release_id != "unaccepted")
            .expect("a grabbable candidate remains");
        assert_eq!(
            "grabbable", chosen.release_id,
            "an unaccepted candidate and a search-flagged one are both skipped",
        );
    }

    #[test]
    fn a_candidate_known_to_have_no_seeders_is_passed_over_for_one_that_has_some() {
        let candidates = vec![
            seeded("dead", Some(0), false),
            seeded("seeded", Some(3), false),
        ];
        let chosen = super::pick(&candidates, |_release| true).expect("a seeded candidate");
        assert_eq!(
            "seeded", chosen.release_id,
            "a candidate that has seeders is picked over one known to have none",
        );
    }

    #[test]
    fn an_unknown_seeder_count_is_not_passed_over() {
        let candidates = vec![
            seeded("dead", Some(0), false),
            seeded("unknown", None, false),
            seeded("seeded", Some(3), false),
        ];
        let chosen = super::pick(&candidates, |_release| true).expect("a candidate");
        assert_eq!(
            "unknown", chosen.release_id,
            "a candidate whose indexer reports no seeder count keeps its rank",
        );
    }

    #[test]
    fn a_candidate_with_no_seeders_is_picked_when_no_other_is_grabbable() {
        let candidates = vec![
            seeded("dead", Some(0), false),
            seeded("unaccepted", Some(3), false),
            seeded("flagged", Some(3), true),
        ];
        let chosen = super::pick(&candidates, |release| release.release_id != "unaccepted")
            .expect("the dead candidate is still grabbable");
        assert_eq!(
            "dead", chosen.release_id,
            "a candidate known to have no seeders is picked when it is the only grabbable one",
        );
    }

    #[test]
    fn every_candidate_flagged_yields_no_pick() {
        let candidates = vec![release("first", true), release("second", true)];
        assert!(
            super::pick(&candidates, |_release| true).is_none(),
            "an all-blocklisted candidate set leaves the target open",
        );
    }

    fn linked(download_url: &str, protocol: ReleaseProtocol) -> ReleaseView {
        let mut linked = release("linked", false);
        linked.download_url = download_url.to_owned();
        linked.protocol = protocol;
        linked
    }

    #[test]
    fn every_link_reads_as_the_transport_its_grab_uses() {
        let kinds: Vec<Option<ReleaseUrlKind>> = [
            linked("magnet:?xt=urn:btih:abc", ReleaseProtocol::Torrent),
            linked(
                "https://tracker.example/1.torrent",
                ReleaseProtocol::Torrent,
            ),
            linked("https://indexer.example/getnzb/1", ReleaseProtocol::Usenet),
            linked("slsk://peer/Music%2FAlbum", ReleaseProtocol::Soulseek),
            linked("ftp://tracker.example/1.torrent", ReleaseProtocol::Torrent),
        ]
        .iter()
        .map(super::release_url_kind)
        .collect();

        assert_eq!(
            vec![
                Some(ReleaseUrlKind::Magnet),
                Some(ReleaseUrlKind::TorrentFile),
                Some(ReleaseUrlKind::NzbFile),
                Some(ReleaseUrlKind::PeerFolder),
                None,
            ],
            kinds,
            "a Usenet release's http link is an NZB, and a link no grab accepts has no transport",
        );
    }

    #[tokio::test]
    async fn the_unserviceable_transports_are_asked_once_each_and_refuse_their_releases() {
        let candidates = vec![
            linked("https://indexer.example/getnzb/1", ReleaseProtocol::Usenet),
            linked("magnet:?xt=urn:btih:abc", ReleaseProtocol::Torrent),
            linked("https://indexer.example/getnzb/2", ReleaseProtocol::Usenet),
            linked("ftp://tracker.example/1.torrent", ReleaseProtocol::Torrent),
        ];
        let asked = Mutex::new(Vec::new());

        let unserviceable = super::Unserviceable::among(&candidates, |kind| {
            asked.lock().unwrap().push(kind);
            Box::pin(std::future::ready(Ok::<_, Infallible>(
                kind != ReleaseUrlKind::NzbFile,
            )))
        })
        .await
        .expect("infallible");

        assert_eq!(
            (
                vec![ReleaseUrlKind::NzbFile, ReleaseUrlKind::Magnet],
                vec![true, false, true, false],
            ),
            (
                asked.into_inner().unwrap(),
                candidates
                    .iter()
                    .map(|release| unserviceable.refuses(release))
                    .collect::<Vec<_>>(),
            ),
            "each transport is asked once; only the NZBs are refused, never an unparseable link",
        );
    }

    #[test]
    fn an_empty_candidate_set_yields_no_pick() {
        assert!(
            super::pick(&[], |_release| true).is_none(),
            "an empty candidate set leaves the target open",
        );
    }

    async fn seed_tv_indexer(storage: &Storage, name: &str) -> i64 {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Torznab,
                &format!("https://{name}.example/api"),
                &[5040],
            ))
            .await
            .expect("the indexer is stored")
            .id
    }

    async fn rate_limit(storage: &Storage, indexer_id: i64, searched_at: i64) {
        storage
            .sit_outs()
            .note_search(
                searched_at,
                &[SearchDial {
                    outcome: IndexerSearchOutcome {
                        indexer_id,
                        kind: SearchOutcomeKind::RateLimited,
                        cache: None,
                        duration: Duration::from_secs(1),
                    },
                    reason: "indexer rate limited".to_owned(),
                    retry_after: Some(Duration::from_hours(1)),
                }],
            )
            .await
            .expect("the rate limit is stored");
    }

    async fn fail_probe(storage: &Storage, indexer_id: i64, probed_at: i64) {
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id,
                probed_at,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_secs(1),
                verdict: ProbeVerdict::Failed {
                    cause: SourceCause::Failed,
                    reason: "indexer refused the probe".to_owned(),
                },
            })
            .await
            .expect("the failed probe is stored");
    }

    #[tokio::test]
    async fn a_search_cleared_run_keeps_its_source_and_a_probe_cleared_one_drops_it_lapsed_or_not()
    {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        seed_tv_indexer(&storage, "clear").await;
        let limited = seed_tv_indexer(&storage, "limited").await;
        rate_limit(&storage, limited, now).await;
        let limited_lapsed = seed_tv_indexer(&storage, "limited-lapsed").await;
        rate_limit(&storage, limited_lapsed, 1).await;
        let failed = seed_tv_indexer(&storage, "failed").await;
        fail_probe(&storage, failed, now).await;
        let failed_lapsed = seed_tv_indexer(&storage, "failed-lapsed").await;
        fail_probe(&storage, failed_lapsed, 1).await;
        let runs: BTreeMap<String, Option<(SourceCause, bool)>> = storage
            .indexers()
            .list()
            .await
            .expect("list indexers")
            .into_iter()
            .map(|record| {
                let run = record
                    .sit_out
                    .as_ref()
                    .map(|run| (run.cause(), now < run.until()));
                (record.name, run)
            })
            .collect();

        let sources: BTreeSet<String> =
            super::search_sources(&storage, &super::SearchCategories::TV)
                .await
                .expect("the sources are read")
                .into_iter()
                .map(|record| record.name)
                .collect();

        assert_eq!(
            (
                BTreeMap::from([
                    ("clear".to_owned(), None),
                    ("failed".to_owned(), Some((SourceCause::Failed, true))),
                    (
                        "failed-lapsed".to_owned(),
                        Some((SourceCause::Failed, false))
                    ),
                    ("limited".to_owned(), Some((SourceCause::RateLimited, true))),
                    (
                        "limited-lapsed".to_owned(),
                        Some((SourceCause::RateLimited, false)),
                    ),
                ]),
                BTreeSet::from([
                    "clear".to_owned(),
                    "limited".to_owned(),
                    "limited-lapsed".to_owned(),
                ]),
            ),
            (runs, sources),
            "a rate-limited row stays a source before and after its until; a probe-cleared row \
             is no source, before its until or after it",
        );
    }

    #[tokio::test]
    async fn a_fan_out_row_storing_no_category_is_no_source() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "uncategorised",
                TrackerKind::Torznab,
                "https://uncategorised.example/api",
                &[],
            ))
            .await
            .expect("the indexer is stored");

        let sources: Vec<String> = super::search_sources(&storage, &super::SearchCategories::TV)
            .await
            .expect("the sources are read")
            .into_iter()
            .map(|record| record.name)
            .collect();

        assert_eq!(
            Vec::<String>::new(),
            sources,
            "a torrent row storing no category serves no leg, as the fan-out never dials it",
        );
    }
}
