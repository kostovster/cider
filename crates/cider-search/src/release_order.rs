use std::cmp::Reverse;

use cider_core::{QualityTier, ReleaseLanguages, ReleaseProtocol, Source, SourceSignals};

use crate::orchestrator::RankedRelease;
use crate::scoring;
use crate::service::ReleaseView;

/// A release's place in a ranked list, best first: the better audio tier,
/// then the higher score; at one score a video release on the tier its
/// profile lists first, then an original web copy before a re-encode, then a
/// copy naming no second language; then Usenet, torrent, Soulseek, then a
/// release without peer signals, then the peer with a free upload slot, a
/// shorter queue and a faster upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseOrder {
    band: Reverse<i32>,
    score: Reverse<i32>,
    copy: Option<CopyRank>,
    tie_order: u8,
    peer: Option<PeerRank>,
}

impl ReleaseOrder {
    pub fn of_ranked(ranked: &RankedRelease) -> Self {
        let tier = TierScore {
            tier: ranked.tier,
            component: ranked
                .score
                .components
                .get(scoring::COMPONENT_TIER)
                .copied(),
            total: ranked.score.total,
        };
        Self::new(
            tier,
            CopyRank::of(tier, ranked.parsed.source, ranked.parsed.language.as_ref()),
            ranked.release.protocol,
            ranked.release.source_signals,
        )
    }

    pub fn of_view(view: &ReleaseView) -> Self {
        let tier = TierScore {
            tier: QualityTier::parse(&view.quality),
            component: view.score.components.get(scoring::COMPONENT_TIER).copied(),
            total: view.score.total,
        };
        Self::new(
            tier,
            CopyRank::of(tier, view.source, view.languages.as_ref()),
            view.protocol,
            view.source_signals,
        )
    }

    fn new(
        tier: TierScore,
        copy: Option<CopyRank>,
        protocol: ReleaseProtocol,
        signals: Option<SourceSignals>,
    ) -> Self {
        Self {
            band: Reverse(AudioBand::of(tier).0),
            score: Reverse(tier.total),
            copy,
            tie_order: protocol.tie_order(),
            peer: signals.map(PeerRank::of),
        }
    }
}

// The tier a release ranked on, the score's tier component and its total.
#[derive(Debug, Clone, Copy)]
struct TierScore {
    tier: Option<QualityTier>,
    component: Option<i32>,
    total: i32,
}

impl TierScore {
    // The tier component of a release that ranked on a tier of `ladder` and was
    // not disqualified.
    fn kept_on(self, ladder: &[QualityTier]) -> Option<i32> {
        self.tier
            .zip(self.component)
            .filter(|&(tier, _)| ladder.contains(&tier) && !scoring::disqualifies(self.total))
            .map(|(_, component)| component)
    }
}

// The score's tier component of a release ranked on an audio tier, so the better tier comes first whatever the other components; 0 for every other release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AudioBand(i32);

impl AudioBand {
    const NONE: Self = Self(0);

    fn of(tier: TierScore) -> Self {
        tier.kept_on(QualityTier::audio_ladder())
            .map_or(Self::NONE, Self)
    }
}

// How a video release ranks among releases of its score: the tier earlier in
// its profile (a higher tier component), then an original web copy before a
// re-encode, then a copy naming no second language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CopyRank {
    place: Reverse<i32>,
    reencode: bool,
    second_language: bool,
}

impl CopyRank {
    // `None` for a release not kept on a video tier, so audio, music and
    // disqualified releases keep their order.
    fn of(
        tier: TierScore,
        source: Option<Source>,
        languages: Option<&ReleaseLanguages>,
    ) -> Option<Self> {
        tier.kept_on(QualityTier::video_ladder())
            .map(|component| Self {
                place: Reverse(component),
                reencode: matches!(source, Some(Source::WebRip)),
                second_language: languages.is_some_and(ReleaseLanguages::names_a_second_language),
            })
    }
}

/// A Soulseek peer's place among peers, best first: a free upload slot, then
/// a shorter queue, then a faster upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PeerRank {
    free_slot: Reverse<bool>,
    queue_len: u32,
    speed: Reverse<u32>,
}

impl PeerRank {
    pub const fn of(signals: SourceSignals) -> Self {
        Self {
            free_slot: Reverse(signals.free_slot),
            queue_len: signals.queue_len,
            speed: Reverse(signals.avg_speed_bps),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "tests may panic to signal failure")]
    use std::cmp::{Ordering, Reverse};
    use std::collections::{BTreeMap, BTreeSet};

    use cider_core::{QualityTier, ReleaseProtocol, SourceSignals};
    use cider_indexers::{IndexerId, Release};
    use jiff::Timestamp;
    use url::Url;

    use crate::orchestrator::RankedRelease;
    use crate::scoring::{self, MatchScore};

    use super::{CopyRank, ReleaseOrder, TierScore};

    type Row = (
        &'static str,
        i32,
        QualityTier,
        ReleaseProtocol,
        Option<SourceSignals>,
    );

    const TORRENT: ReleaseProtocol = ReleaseProtocol::Torrent;
    const SOULSEEK: ReleaseProtocol = ReleaseProtocol::Soulseek;
    const USENET: ReleaseProtocol = ReleaseProtocol::Usenet;
    const FLAC: QualityTier = QualityTier::Flac;
    const MP3_320: QualityTier = QualityTier::Mp3_320;
    // The score's tier components of a profile ranking FLAC first and MP3 320 second.
    const FLAC_RANK: i32 = 1000;
    const MP3_320_RANK: i32 = 990;
    // The score's tier components of a movie profile ranking 4K web copies first
    // and 1080p Blu-ray second.
    const WEB_2160P_RANK: i32 = 1000;
    const BLURAY_1080P_RANK: i32 = 990;
    const CLEAN_4K: &str = "Dune.2021.2160p.WEB-DL.DDP5.1-CCC";

    #[test]
    fn at_equal_score_the_tier_earlier_in_the_profile_leads() {
        let ranked = sorted(vec![
            video(
                "Dune.2021.1080p.BluRay.x264-AAA",
                QualityTier::BluRay1080p,
                BLURAY_1080P_RANK,
                1040,
                USENET,
            ),
            video(
                CLEAN_4K,
                QualityTier::WebDl2160p,
                WEB_2160P_RANK,
                1040,
                USENET,
            ),
        ]);

        assert_eq!(
            vec![CLEAN_4K, "Dune.2021.1080p.BluRay.x264-AAA"],
            ranked,
            "at an equal score the tier the profile lists first leads, whatever the names",
        );
    }

    #[test]
    fn an_original_web_copy_leads_a_reencode_of_equal_score_and_place() {
        let ranked = sorted(vec![
            web_4k("Dune.2021.2160p.WEBRip.x265-PSA", 1040, USENET),
            web_4k(CLEAN_4K, 1040, USENET),
        ]);

        assert_eq!(
            vec![CLEAN_4K, "Dune.2021.2160p.WEBRip.x265-PSA"],
            ranked,
            "a WEB-DL leads a WEBRip of the same tier and score",
        );
    }

    #[test]
    fn a_copy_naming_no_second_language_leads_at_equal_score() {
        let ranked = sorted(vec![
            web_4k(
                "Dune.2021.2160p.WEB-DL.DDP5.1.Hindi.English-BBB",
                1040,
                USENET,
            ),
            web_4k("Dune.2021.MULTi.2160p.WEB-DL.DDP5.1-DDD", 1040, USENET),
            web_4k(CLEAN_4K, 1040, USENET),
        ]);

        assert_eq!(
            vec![
                CLEAN_4K,
                "Dune.2021.2160p.WEB-DL.DDP5.1.Hindi.English-BBB",
                "Dune.2021.MULTi.2160p.WEB-DL.DDP5.1-DDD",
            ],
            ranked,
            "a copy naming two languages or MULTi goes behind a clean one of equal score, \
             and the two keep their order",
        );
    }

    #[test]
    fn the_copy_keys_settle_a_tie_before_the_protocol() {
        let ranked = sorted(vec![
            web_4k("Dune.2021.MULTi.2160p.WEB-DL.DDP5.1-DDD", 1040, USENET),
            web_4k(CLEAN_4K, 1040, TORRENT),
        ]);

        assert_eq!(
            vec![CLEAN_4K, "Dune.2021.MULTi.2160p.WEB-DL.DDP5.1-DDD"],
            ranked,
            "a clean torrent copy leads a MULTi Usenet copy of equal score and tier",
        );
    }

    #[test]
    fn the_score_still_leads_the_copy_keys() {
        let ranked = sorted(vec![
            video(
                "Dune.2021.1080p.BluRay.x264-AAA",
                QualityTier::BluRay1080p,
                BLURAY_1080P_RANK,
                1030,
                TORRENT,
            ),
            web_4k("Dune.2021.DUAL.2160p.WEBRip.x265-EEE", 1040, USENET),
        ]);

        assert_eq!(
            vec![
                "Dune.2021.DUAL.2160p.WEBRip.x265-EEE",
                "Dune.2021.1080p.BluRay.x264-AAA",
            ],
            ranked,
            "quality first: a higher-scoring DUAL re-encode leads a clean copy scoring lower",
        );
    }

    #[test]
    fn audio_releases_ignore_the_copy_keys() {
        let flac = |title: &str| video(title, FLAC, FLAC_RANK, 1010, TORRENT);
        let ranked = sorted(vec![
            flac("Artist.Album.2020.MULTi.WEBRip.FLAC-GRP"),
            flac("Artist.Album.2020.FLAC-GRP"),
        ]);

        assert_eq!(
            vec![
                "Artist.Album.2020.MULTi.WEBRip.FLAC-GRP",
                "Artist.Album.2020.FLAC-GRP",
            ],
            ranked,
            "a release ranked on an audio tier keeps its order whatever its name says of \
             source or language",
        );
    }

    #[test]
    fn a_better_audio_tier_outranks_a_higher_total() {
        let mut releases = [
            (
                "mp3-web-seeded",
                order_ranked(MP3_320, MP3_320_RANK, MP3_320_RANK + 40, TORRENT),
            ),
            ("flac", order_ranked(FLAC, FLAC_RANK, FLAC_RANK, TORRENT)),
        ];
        releases.sort_by_key(|&(_, order)| order);

        assert_eq!(
            ["flac", "mp3-web-seeded"],
            releases.map(|(label, _)| label),
            "a source and seeder bonus never lifts a worse audio tier over a better one",
        );
    }

    #[test]
    fn a_disqualified_release_still_ranks_last() {
        let mut releases = [
            (
                "flac-in-the-wrong-language",
                order_ranked(FLAC, FLAC_RANK, FLAC_RANK - 1_000_000, TORRENT),
            ),
            (
                "mp3",
                order_ranked(MP3_320, MP3_320_RANK, MP3_320_RANK, TORRENT),
            ),
            (
                "disallowed",
                order_ranked(FLAC, -1_000_000, -1_000_000 + 20, USENET),
            ),
        ];
        releases.sort_by_key(|&(_, order)| order);

        assert_eq!(
            ["mp3", "flac-in-the-wrong-language", "disallowed"],
            releases.map(|(label, _)| label),
            "a disqualified release has no tier band, so every kept one leads it and the \
             disqualified ones keep their score order",
        );
    }

    #[test]
    fn video_lists_keep_their_order() {
        let video = |tier: QualityTier, component: i32, total: i32| {
            let tier = tier_score(tier, component, total);
            ReleaseOrder::new(tier, CopyRank::of(tier, None, None), TORRENT, None)
        };
        let mut releases = [
            ("720p", video(QualityTier::WebDl720p, 990, 1040)),
            ("1080p", video(QualityTier::WebDl1080p, 1000, 1020)),
            ("2160p", video(QualityTier::WebDl2160p, 1010, 1030)),
        ];
        releases.sort_by_key(|&(_, order)| order);

        assert_eq!(
            ["720p", "2160p", "1080p"],
            releases.map(|(label, _)| label),
            "a video release has no audio tier band, so the higher total leads whatever its tier",
        );
    }

    #[test]
    fn a_signal_less_set_keeps_the_stable_order_by_score_exactly() {
        let totals = [10_i32, 10, 5, 10, 5, 8, 8, 12];
        let mut reference: Vec<(usize, i32)> = totals.iter().copied().enumerate().collect();
        reference.sort_by_key(|&(_, total)| Reverse(total));

        let mut got: Vec<(usize, i32)> = totals.iter().copied().enumerate().collect();
        got.sort_by_key(|&(_, total)| order(total, TORRENT, None));

        assert_eq!(
            reference, got,
            "a signal-less torrent set keeps the stable Reverse(total) order exactly"
        );
    }

    #[test]
    fn two_signal_less_torrents_of_one_score_are_equal() {
        assert_eq!(
            Ordering::Equal,
            order(7, TORRENT, None).cmp(&order(7, TORRENT, None))
        );
    }

    #[test]
    fn a_higher_score_outranks_whatever_the_protocol_and_signals() {
        let peer = Some(sig(true, 999_999, 0));
        assert_eq!(
            (Ordering::Less, Ordering::Less, Ordering::Greater),
            (
                order(20, TORRENT, None).cmp(&order(10, SOULSEEK, peer)),
                order(20, SOULSEEK, peer).cmp(&order(10, TORRENT, None)),
                order(10, SOULSEEK, peer).cmp(&order(20, USENET, None)),
            )
        );
    }

    #[test]
    fn a_tie_goes_to_usenet_then_torrent_then_soulseek() {
        let mut releases = [
            ("soulseek", order(10, SOULSEEK, Some(sig(true, 999_999, 0)))),
            ("torrent", order(10, TORRENT, None)),
            ("usenet", order(10, USENET, None)),
        ];
        releases.sort_by_key(|&(_, order)| order);

        assert_eq!(
            ["usenet", "torrent", "soulseek"],
            releases.map(|(label, _)| label),
        );
    }

    // No Soulseek parse leaves a folder without signals; were one to, it
    // would sort before the folders carrying them.
    #[test]
    fn a_release_without_signals_ties_ahead_of_one_with_them() {
        assert_eq!(
            Ordering::Less,
            order(10, SOULSEEK, None).cmp(&order(10, SOULSEEK, Some(sig(true, 999_999, 0))))
        );
    }

    #[test]
    fn two_peers_break_a_tie_by_free_slot_then_queue_then_speed() {
        let peer = |signals| order(10, SOULSEEK, Some(signals));
        assert_eq!(
            (
                Ordering::Less,
                Ordering::Less,
                Ordering::Less,
                Ordering::Equal
            ),
            (
                peer(sig(true, 100, 9)).cmp(&peer(sig(false, 500, 3))),
                peer(sig(true, 100, 2)).cmp(&peer(sig(true, 900, 9))),
                peer(sig(true, 900, 2)).cmp(&peer(sig(true, 100, 2))),
                peer(sig(true, 100, 2)).cmp(&peer(sig(true, 100, 2))),
            ),
            "a free slot first, then the shorter queue, then the faster upload; equal \
             signals tie",
        );
    }

    #[test]
    fn todays_music_lists_keep_their_order() {
        let free = Some(sig(true, 800, 1));
        let quick = Some(sig(true, 100, 0));
        let busy = Some(sig(false, 900, 0));
        let queued = Some(sig(false, 800, 3));
        let sets: [(&str, Vec<Row>, Vec<&str>); 4] = [
            (
                "torrent-only",
                vec![
                    ("a", 1010, FLAC, TORRENT, None),
                    ("b", 1012, FLAC, TORRENT, None),
                    ("c", 1010, FLAC, TORRENT, None),
                    ("d", 1005, FLAC, TORRENT, None),
                ],
                vec!["b", "a", "c", "d"],
            ),
            (
                "artist picker, torrents of two albums",
                vec![
                    ("album-1", 1010, FLAC, TORRENT, None),
                    ("album-2", 1010, FLAC, TORRENT, None),
                    ("album-2-best", 1012, FLAC, TORRENT, None),
                ],
                vec!["album-2-best", "album-1", "album-2"],
            ),
            (
                "soulseek-only",
                vec![
                    ("a", 1010, FLAC, SOULSEEK, free),
                    ("b", 1010, FLAC, SOULSEEK, busy),
                    ("c", 1012, FLAC, SOULSEEK, queued),
                    ("d", 1010, FLAC, SOULSEEK, free),
                    ("e", 1010, FLAC, SOULSEEK, quick),
                ],
                vec!["c", "e", "a", "d", "b"],
            ),
            (
                "mixed, a WEB-tagged torrent's source points first in its tier",
                vec![
                    ("folder-10", 1010, FLAC, SOULSEEK, quick),
                    ("torrent-10", 1010, FLAC, TORRENT, None),
                    ("folder-12", 1012, FLAC, SOULSEEK, queued),
                    ("torrent-12", 1012, FLAC, TORRENT, None),
                    ("torrent-10-later", 1010, FLAC, TORRENT, None),
                    ("torrent-web", 1030, FLAC, TORRENT, None),
                ],
                vec![
                    "torrent-web",
                    "torrent-12",
                    "folder-12",
                    "torrent-10",
                    "torrent-10-later",
                    "folder-10",
                ],
            ),
        ];

        for (set, mut releases, expected) in sets {
            releases.sort_by_key(|&(_, total, tier, protocol, signals)| {
                tiered(tier, total, protocol, signals)
            });
            assert_eq!(
                expected,
                releases
                    .iter()
                    .map(|&(label, ..)| label)
                    .collect::<Vec<_>>(),
                "{set}",
            );
        }
    }

    fn order(
        total: i32,
        protocol: ReleaseProtocol,
        signals: Option<SourceSignals>,
    ) -> ReleaseOrder {
        let untiered = TierScore {
            tier: None,
            component: None,
            total,
        };
        ReleaseOrder::new(untiered, None, protocol, signals)
    }

    fn order_ranked(
        tier: QualityTier,
        component: i32,
        total: i32,
        protocol: ReleaseProtocol,
    ) -> ReleaseOrder {
        ReleaseOrder::new(tier_score(tier, component, total), None, protocol, None)
    }

    fn tiered(
        tier: QualityTier,
        total: i32,
        protocol: ReleaseProtocol,
        signals: Option<SourceSignals>,
    ) -> ReleaseOrder {
        let component = if tier == FLAC {
            FLAC_RANK
        } else {
            MP3_320_RANK
        };
        ReleaseOrder::new(tier_score(tier, component, total), None, protocol, signals)
    }

    const fn tier_score(tier: QualityTier, component: i32, total: i32) -> TierScore {
        TierScore {
            tier: Some(tier),
            component: Some(component),
            total,
        }
    }

    fn sorted(mut releases: Vec<RankedRelease>) -> Vec<String> {
        releases.sort_by_key(ReleaseOrder::of_ranked);
        releases
            .into_iter()
            .map(|ranked| ranked.release.title)
            .collect()
    }

    fn web_4k(title: &str, total: i32, protocol: ReleaseProtocol) -> RankedRelease {
        video(
            title,
            QualityTier::WebDl2160p,
            WEB_2160P_RANK,
            total,
            protocol,
        )
    }

    // Only the tier component is set: the order reads the total and that one.
    fn video(
        title: &str,
        tier: QualityTier,
        component: i32,
        total: i32,
        protocol: ReleaseProtocol,
    ) -> RankedRelease {
        RankedRelease {
            release: Release {
                title: title.to_owned(),
                download_url: Url::parse("https://indexer.invalid/1").expect("static URL parses"),
                protocol,
                size_bytes: 1,
                seeders: None,
                leechers: None,
                published_at: Timestamp::UNIX_EPOCH,
                categories: BTreeSet::new(),
                source_signals: None,
                audio: None,
                imdb_id: None,
            },
            parsed: cider_parser::parse(title),
            score: MatchScore {
                total,
                components: BTreeMap::from([(scoring::COMPONENT_TIER, component)]),
            },
            tier: Some(tier),
            served_by: IndexerId::new(1),
            indexers: BTreeSet::new(),
            unmatched_reason: None,
        }
    }

    fn sig(free_slot: bool, avg_speed_bps: u32, queue_len: u32) -> SourceSignals {
        SourceSignals {
            free_slot,
            avg_speed_bps,
            queue_len,
        }
    }
}
