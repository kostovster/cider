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

#[derive(Debug, Clone, Copy)]
struct TierScore {
    tier: Option<QualityTier>,
    component: Option<i32>,
    total: i32,
}

impl TierScore {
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
mod tests;
