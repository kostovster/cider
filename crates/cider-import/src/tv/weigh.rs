//! Weighing a TV import's file against the files its episodes hold: whether it
//! lands, and which held files go. The one place that decides what the
//! operator's pick may replace.

use std::collections::BTreeSet;
use std::path::Path;

use cider_core::{EpisodeFile, QualityProfile, QualityTier};
use cider_storage::{CopySettled, HeldEpisodeFile};

use crate::landing::{self, RejectImport};
use crate::settle::video::{self, Replacing};

// How far a release the operator picked reaches.
#[derive(Debug, Clone, Copy)]
pub enum Reach {
    // It names its episodes.
    Episodes,
    // It is a season's, or spans several.
    Pack,
}

impl Reach {
    // A release naming a season or several is a pack, whatever it holds.
    pub fn of_release(title: &str) -> Self {
        if cider_parser::season_span_of(title).is_none()
            && cider_parser::episode_name_of(title).is_some()
        {
            Self::Episodes
        } else {
            Self::Pack
        }
    }
}

// The episodes of a file that the operator picked, never none, and how the
// picked release reaches them.
#[derive(Debug, Clone)]
pub struct Picked {
    reach: Reach,
    episodes: BTreeSet<i64>,
}

impl Picked {
    // What a pick covering `covered` says of a file of `episodes`: `None` when it
    // covers none of them, so the file is weighed as one cider chose.
    pub fn of(reach: Reach, covered: &BTreeSet<i64>, episodes: &BTreeSet<i64>) -> Option<Self> {
        let episodes: BTreeSet<i64> = episodes.intersection(covered).copied().collect();
        (!episodes.is_empty()).then_some(Self { reach, episodes })
    }

    fn speaks_for(&self, held: &HeldEpisodeFile, landing: &BTreeSet<i64>) -> bool {
        held.episodes
            .intersection(landing)
            .all(|episode| self.episodes.contains(episode))
    }

    fn replacing(
        &self,
        copy: QualityTier,
        held: Vec<HeldEpisodeFile>,
        profile: &QualityProfile,
    ) -> Replacing<HeldEpisodeFile> {
        match self.reach {
            Reach::Episodes => Replacing::all(held),
            Reach::Pack => Replacing::no_better_than(copy, held, profile),
        }
    }
}

// The files the landing's episodes hold outside any extras folder, read on the
// adoption turn, each with every episode it backs. `picked` is `None` for a copy
// cider chose.
#[derive(Debug, Clone)]
pub struct Arrival {
    pub quality: QualityTier,
    pub profile: QualityProfile,
    pub held: Vec<HeldEpisodeFile>,
    pub episodes: BTreeSet<i64>,
    pub picked: Option<Picked>,
}

pub enum Weighed {
    Lands(Supersession),
    // `beside_held` replaces nothing.
    Refused {
        refusal: RejectImport,
        beside_held: Supersession,
    },
}

impl Arrival {
    // The pick decides over a held file that, of the landing's episodes, backs
    // picked ones only; the upgrade gate decides over every other one.
    pub fn weigh(self) -> Weighed {
        let Self {
            quality,
            profile,
            held,
            episodes,
            picked,
        } = self;
        let gate = |held: &[HeldEpisodeFile]| {
            landing::upgrade_decision(quality, video::held_tiers(held), &profile)
        };
        let over_everything = gate(&held);
        let is_upgrade = over_everything.is_none();
        let (of_the_pick, others): (Vec<HeldEpisodeFile>, Vec<HeldEpisodeFile>) =
            held.into_iter().partition(|held| {
                picked
                    .as_ref()
                    .is_some_and(|picked| picked.speaks_for(held, &episodes))
            });
        let mut replacing = match gate(&others) {
            None => Replacing::of(others, &profile),
            Some(_refusal) => Replacing {
                replaced: Vec::new(),
                beside: others,
            },
        };
        if let Some(picked) = &picked {
            let by_the_pick = picked.replacing(quality, of_the_pick, &profile);
            replacing.replaced.extend(by_the_pick.replaced);
            replacing.beside.extend(by_the_pick.beside);
        }
        let brings_nothing = match picked.as_ref().map(|picked| picked.reach) {
            None => true,
            Some(Reach::Episodes) => false,
            Some(Reach::Pack) => episodes.iter().all(|episode| {
                replacing
                    .beside
                    .iter()
                    .any(|held| held.episodes.contains(episode))
            }),
        };
        match over_everything {
            Some(refusal) if brings_nothing => Weighed::Refused {
                refusal,
                beside_held: Supersession {
                    beside: files(replacing.replaced.into_iter().chain(replacing.beside)),
                    ..Supersession::default()
                },
            },
            Some(_) | None => {
                Weighed::Lands(Supersession::of(replacing, is_upgrade, &episodes, &profile))
            }
        }
    }
}

// What a landing changes beside its episodes' held files: the replaced files
// backing only its episodes (deleted, row and file, once the new file lands),
// the replaced files also backing another episode (unlinked from its episodes,
// kept), the episodes it upgrades and the best tier it upgrades, and the held
// files it lands beside, which stay.
#[derive(Default)]
pub struct Supersession {
    pub superseded: Vec<EpisodeFile>,
    pub unlinked: Vec<EpisodeFile>,
    pub upgraded_episode_ids: BTreeSet<i64>,
    pub previous_quality: Option<QualityTier>,
    pub beside: Vec<EpisodeFile>,
}

impl Supersession {
    fn of(
        replacing: Replacing<HeldEpisodeFile>,
        is_upgrade: bool,
        episodes: &BTreeSet<i64>,
        profile: &QualityProfile,
    ) -> Self {
        let (upgraded_episode_ids, previous_quality) = if is_upgrade {
            (
                replacing
                    .ranked(profile)
                    .into_iter()
                    .flat_map(|held| held.episodes.intersection(episodes).copied())
                    .collect(),
                replacing.previous_quality(profile),
            )
        } else {
            (BTreeSet::new(), None)
        };
        let (superseded, unlinked): (Vec<HeldEpisodeFile>, Vec<HeldEpisodeFile>) = replacing
            .replaced
            .into_iter()
            .partition(|held| held.backs_only(episodes));
        Self {
            superseded: files(superseded),
            unlinked: files(unlinked),
            upgraded_episode_ids,
            previous_quality,
            beside: files(replacing.beside),
        }
    }

    pub fn takes_the_name_of(&self, destination: &Path) -> bool {
        self.superseded
            .iter()
            .any(|superseded| Path::new(&superseded.path) == destination)
    }

    // An unlinked file is still on disk and keeps its other episodes, so it
    // has no copy_settled event.
    pub fn settled(&self, destination: &Path) -> Vec<CopySettled> {
        video::landing_events(destination, &self.superseded, &self.beside)
    }
}

fn files(held: impl IntoIterator<Item = HeldEpisodeFile>) -> Vec<EpisodeFile> {
    held.into_iter().map(|held| held.file).collect()
}

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;

    use cider_core::{EpisodeFile, MediaType, ProfileLanguage, QualityProfile, QualityTier};
    use cider_storage::HeldEpisodeFile;
    use jiff::Timestamp;
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::{Arrival, Picked, Reach, Supersession, Weighed};
    use crate::landing;

    const CASES: u32 = 4_096;
    const TIERS: [QualityTier; 6] = [
        QualityTier::WebDl2160p,
        QualityTier::BluRay1080p,
        QualityTier::WebDl1080p,
        QualityTier::WebDl720p,
        QualityTier::Sdtv,
        QualityTier::Unknown,
    ];

    // The files an arrival replaces, and the ones that stay, by id.
    #[derive(Debug, PartialEq, Eq)]
    struct Judged {
        lands: bool,
        replaced: BTreeSet<i64>,
        beside: BTreeSet<i64>,
        upgraded: BTreeSet<i64>,
    }

    impl Judged {
        fn of(arrival: &Arrival) -> Self {
            let (lands, supersession) = match arrival.clone().weigh() {
                Weighed::Lands(supersession) => (true, supersession),
                Weighed::Refused { beside_held, .. } => (false, beside_held),
            };
            let Supersession {
                superseded,
                unlinked,
                upgraded_episode_ids,
                beside,
                ..
            } = supersession;
            Self {
                lands,
                replaced: superseded
                    .iter()
                    .chain(&unlinked)
                    .map(|file| file.id)
                    .collect(),
                beside: beside.iter().map(|file| file.id).collect(),
                upgraded: upgraded_episode_ids,
            }
        }
    }

    // Any profile, held files of any mix of episodes and tiers, and a copy cider
    // chose or one picked as either kind for any of the episodes, none included.
    fn arrivals() -> impl Strategy<Value = Arrival> {
        let profile = (
            proptest::collection::vec(select(&TIERS[..]), 0..6),
            proptest::collection::btree_set(select(&TIERS[..]), 0..3),
            select(&TIERS[..]),
            any::<bool>(),
        )
            .prop_map(
                |(order, unlisted, cutoff, upgrade_allowed)| QualityProfile {
                    name: "generated".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: order.iter().copied().chain(unlisted).collect(),
                    preferred_order: order,
                    upgrade_allowed,
                    cutoff,
                    language: ProfileLanguage::Any,
                },
            );
        let held = proptest::collection::vec(
            (
                proptest::collection::btree_set(1_i64..=4, 1..=3),
                select(&TIERS[..]),
            ),
            0..5,
        );
        (
            profile,
            held,
            proptest::collection::btree_set(1_i64..=3, 1..=3),
            select(vec![None, Some(Reach::Episodes), Some(Reach::Pack)]),
            proptest::collection::btree_set(1_i64..=4, 0..=4),
            select(&TIERS[..]),
        )
            .prop_map(
                |(profile, held, episodes, reach, covered, quality)| Arrival {
                    quality,
                    profile,
                    held: (1..)
                        .zip(held)
                        .filter(|(_id, (backed, _tier))| !backed.is_disjoint(&episodes))
                        .map(|(id, (backed, tier))| held_file(id, backed, tier))
                        .collect(),
                    picked: reach.and_then(|reach| Picked::of(reach, &covered, &episodes)),
                    episodes,
                },
            )
    }

    // An arrival the operator picked as `reach`, for one of its episodes at least.
    fn picked_as(reach: Reach) -> impl Strategy<Value = Arrival> {
        (
            arrivals(),
            proptest::collection::btree_set(1_i64..=4, 0..=4),
            any::<proptest::sample::Index>(),
        )
            .prop_map(move |(arrival, mut covered, one)| {
                covered.extend(
                    arrival
                        .episodes
                        .iter()
                        .nth(one.index(arrival.episodes.len())),
                );
                Arrival {
                    picked: Picked::of(reach, &covered, &arrival.episodes),
                    ..arrival
                }
            })
    }

    fn held_file(id: i64, episodes: BTreeSet<i64>, tier: QualityTier) -> HeldEpisodeFile {
        HeldEpisodeFile {
            file: EpisodeFile {
                id,
                path: format!("/library/{id}"),
                size_bytes: 1,
                quality: Some(tier),
                parsed: None,
                imported_at: Timestamp::UNIX_EPOCH,
                grab_id: None,
            },
            episodes,
        }
    }

    fn tier_of(held: &HeldEpisodeFile) -> QualityTier {
        held.file.quality.unwrap_or(QualityTier::Unknown)
    }

    fn ids<'held>(held: impl IntoIterator<Item = &'held HeldEpisodeFile>) -> BTreeSet<i64> {
        held.into_iter().map(|held| held.file.id).collect()
    }

    fn gate_admits<'held>(
        arrival: &Arrival,
        held: impl IntoIterator<Item = &'held HeldEpisodeFile>,
    ) -> bool {
        landing::upgrade_decision(
            arrival.quality,
            held.into_iter().map(tier_of),
            &arrival.profile,
        )
        .is_none()
    }

    // Whether `held` backs an episode of the landing the operator did not pick.
    fn backs_an_unpicked_episode(arrival: &Arrival, held: &HeldEpisodeFile) -> bool {
        held.episodes.intersection(&arrival.episodes).any(|id| {
            arrival
                .picked
                .as_ref()
                .is_none_or(|picked| !picked.episodes.contains(id))
        })
    }

    fn ranked_above_the_copy(arrival: &Arrival, held: &HeldEpisodeFile) -> bool {
        let place = |tier| {
            arrival
                .profile
                .ranks(tier)
                .then(|| arrival.profile.preference_rank(tier))
                .flatten()
        };
        match (place(tier_of(held)), place(arrival.quality)) {
            (Some(held), Some(copy)) => held < copy,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(CASES))]

        #[test]
        fn every_held_file_is_replaced_or_stays_and_a_refused_file_replaces_none(
            arrival in arrivals(),
        ) {
            let judged = Judged::of(&arrival);
            let both: BTreeSet<i64> = judged.replaced.union(&judged.beside).copied().collect();
            prop_assert_eq!(ids(&arrival.held), both, "no held file is lost");
            prop_assert!(judged.replaced.is_disjoint(&judged.beside), "none is both");
            prop_assert!(judged.lands || judged.replaced.is_empty(), "a refusal replaces none");
        }

        #[test]
        fn a_file_of_an_episode_nobody_picked_goes_only_for_a_copy_the_gate_admits(
            arrival in arrivals(),
        ) {
            let judged = Judged::of(&arrival);
            let others: Vec<&HeldEpisodeFile> = arrival
                .held
                .iter()
                .filter(|held| backs_an_unpicked_episode(&arrival, held))
                .collect();
            let admitted = gate_admits(&arrival, others.iter().copied());
            for held in others {
                prop_assert!(
                    !judged.replaced.contains(&held.file.id)
                        || (admitted && arrival.profile.ranks(tier_of(held))),
                    "the pick says nothing of {held:?}: {judged:?}",
                );
            }
        }

        #[test]
        fn a_picked_episode_always_lands_and_replaces_every_file_of_picked_episodes_alone(
            arrival in picked_as(Reach::Episodes),
        ) {
            let judged = Judged::of(&arrival);
            let of_the_pick = ids(
                arrival
                    .held
                    .iter()
                    .filter(|held| !backs_an_unpicked_episode(&arrival, held)),
            );
            prop_assert!(judged.lands, "a pick of an episode the file holds always lands");
            prop_assert!(of_the_pick.is_subset(&judged.replaced), "{of_the_pick:?} go: {judged:?}");
        }

        #[test]
        fn a_picked_pack_replaces_no_better_file_and_lands_unless_every_episode_keeps_one(
            arrival in picked_as(Reach::Pack),
        ) {
            let judged = Judged::of(&arrival);
            let better = ids(
                arrival
                    .held
                    .iter()
                    .filter(|held| ranked_above_the_copy(&arrival, held)),
            );
            prop_assert!(judged.replaced.is_disjoint(&better), "{better:?} stay: {judged:?}");
            for held in &arrival.held {
                prop_assert!(
                    !judged.lands
                        || backs_an_unpicked_episode(&arrival, held)
                        || better.contains(&held.file.id)
                        || judged.replaced.contains(&held.file.id),
                    "a file no better than the pack's goes: {held:?}, {judged:?}",
                );
            }
            let others = |held: &&HeldEpisodeFile| backs_an_unpicked_episode(&arrival, held);
            let admitted = gate_admits(&arrival, arrival.held.iter().filter(others));
            let every_episode_keeps_a_file = arrival.episodes.iter().all(|episode| {
                arrival.held.iter().any(|held| {
                    let stays = if others(&held) {
                        !admitted || !arrival.profile.ranks(tier_of(held))
                    } else {
                        better.contains(&held.file.id)
                    };
                    stays && held.episodes.contains(episode)
                })
            });
            prop_assert_eq!(
                gate_admits(&arrival, &arrival.held) || !every_episode_keeps_a_file,
                judged.lands,
                "a pack is refused only when the gate refuses it and it fills nothing",
            );
        }

        #[test]
        fn a_copy_cider_chose_lands_and_replaces_by_the_gate_alone(arrival in arrivals()) {
            let arrival = Arrival { picked: None, ..arrival };
            let admitted = gate_admits(&arrival, &arrival.held);
            let ranked = ids(
                arrival
                    .held
                    .iter()
                    .filter(|held| admitted && arrival.profile.ranks(tier_of(held))),
            );
            let judged = Judged::of(&arrival);
            prop_assert_eq!((admitted, ranked), (judged.lands, judged.replaced));
        }

        #[test]
        fn only_a_copy_the_gate_admits_over_everything_held_upgrades(arrival in arrivals()) {
            let judged = Judged::of(&arrival);
            let expected: BTreeSet<i64> = if gate_admits(&arrival, &arrival.held) {
                arrival
                    .held
                    .iter()
                    .filter(|held| {
                        judged.replaced.contains(&held.file.id)
                            && arrival.profile.ranks(tier_of(held))
                    })
                    .flat_map(|held| held.episodes.intersection(&arrival.episodes).copied())
                    .collect()
            } else {
                BTreeSet::new()
            };
            prop_assert_eq!(expected, judged.upgraded);
        }
    }
}
