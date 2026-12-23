use std::collections::{BTreeMap, BTreeSet};

use cider_core::{EpisodeFile, MediaType, ProfileLanguage, QualityProfile, QualityTier};
use jiff::Timestamp;
use proptest::prelude::*;
use proptest::sample::select;

use super::{Arrival, Held, Pick};
use crate::landing;

const CASES: u32 = 8_192;
const LADDER: [QualityTier; 7] = [
    QualityTier::Unknown,
    QualityTier::Sdtv,
    QualityTier::WebDl480p,
    QualityTier::WebDl720p,
    QualityTier::WebDl1080p,
    QualityTier::BluRay1080p,
    QualityTier::WebDl2160p,
];
const PICK_GRAB: i64 = 10;
const PICKED_AT: i64 = 100;
// A held file's grab and the second it was recorded: of an older grab, of no
// grab before the pick and at its very second, then of the pick itself, of a
// later grab and of no grab after the pick.
const OLDER: [(Option<i64>, i64); 3] = [(Some(5), 200), (None, 50), (None, PICKED_AT)];
const NOT_OLDER: [(Option<i64>, i64); 3] = [(Some(PICK_GRAB), 200), (Some(15), 150), (None, 101)];

#[derive(Debug, Clone)]
struct Case {
    quality: QualityTier,
    profile: QualityProfile,
    held: Vec<Held<EpisodeFile>>,
    landing: BTreeSet<i64>,
    pick: Option<Pick>,
}

#[derive(Debug)]
struct Judged {
    lands: bool,
    lost: BTreeMap<i64, BTreeSet<i64>>,
    deleted: BTreeSet<i64>,
    beside: BTreeSet<i64>,
    upgraded: BTreeSet<i64>,
}

impl Case {
    fn judged(&self) -> Judged {
        let weighed = Arrival {
            quality: self.quality,
            profile: &self.profile,
            held: self.held.clone(),
            leaves: self.landing.clone(),
            pick: self.pick.as_ref(),
        }
        .weigh();
        let supersession = weighed.supersession;
        let deleted: BTreeSet<i64> = supersession.superseded.iter().map(|file| file.id).collect();
        Judged {
            lands: weighed.refusal.is_none(),
            lost: self
                .held
                .iter()
                .filter(|held| deleted.contains(&held.row.id))
                .map(|held| (held.row.id, held.leaves.clone()))
                .chain(
                    supersession
                        .unlinked
                        .into_iter()
                        .map(|unlinked| (unlinked.row.id, unlinked.leaves)),
                )
                .collect(),
            deleted,
            beside: supersession.beside.iter().map(|file| file.id).collect(),
            upgraded: supersession.upgraded,
        }
    }

    fn is_always(&self, leaf: i64) -> bool {
        self.pick
            .as_ref()
            .is_some_and(|pick| pick.always == Some(leaf))
    }

    fn is_picked(&self, leaf: i64) -> bool {
        self.is_always(leaf)
            || self
                .pick
                .as_ref()
                .is_some_and(|pick| pick.covered.contains(&leaf))
    }

    fn is_gated(&self, held: &Held<EpisodeFile>, leaf: i64) -> bool {
        !is_older(held) || !self.is_picked(leaf)
    }

    fn gate_admits(&self, weighed: impl Fn(&Held<EpisodeFile>) -> bool) -> bool {
        landing::upgrade_decision(
            self.quality,
            self.held.iter().filter(|held| weighed(held)).map(tier_of),
            &self.profile,
        )
        .is_none()
    }

    fn gate_admits_over_the_gated(&self) -> bool {
        self.gate_admits(|held| self.links(held).any(|leaf| self.is_gated(held, leaf)))
    }

    fn links<'case>(
        &'case self,
        held: &'case Held<EpisodeFile>,
    ) -> impl Iterator<Item = i64> + 'case {
        held.leaves.intersection(&self.landing).copied()
    }

    fn is_better(&self, held: &Held<EpisodeFile>) -> bool {
        let place = |wanted: QualityTier| {
            self.profile
                .preferred_order
                .iter()
                .position(|tier| *tier == wanted)
                .filter(|_place| wanted != QualityTier::Unknown)
        };
        let rung = |wanted: QualityTier| LADDER.iter().position(|tier| *tier == wanted);
        match (place(tier_of(held)), place(self.quality)) {
            (Some(held), Some(copy)) => held < copy,
            _ => tier_of(held) == QualityTier::Unknown || rung(self.quality) < rung(tier_of(held)),
        }
    }
}

impl Judged {
    fn loses(&self, held: &Held<EpisodeFile>, leaf: i64) -> bool {
        self.lost
            .get(&held.row.id)
            .is_some_and(|lost| lost.contains(&leaf))
    }
}

fn tier_of(held: &Held<EpisodeFile>) -> QualityTier {
    held.row.quality.unwrap_or(QualityTier::Unknown)
}

fn is_older(held: &Held<EpisodeFile>) -> bool {
    OLDER.contains(&(held.row.grab_id, held.row.imported_at.as_second()))
}

fn cases() -> impl Strategy<Value = Case> {
    let profile = (
        proptest::collection::vec(select(&LADDER[..]), 0..6),
        proptest::collection::btree_set(select(&LADDER[..]), 0..3),
        select(&LADDER[..]),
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
    let origins: Vec<(Option<i64>, i64)> = OLDER.into_iter().chain(NOT_OLDER).collect();
    let held = proptest::collection::vec(
        (
            proptest::collection::btree_set(1_i64..=4, 1..=3),
            select(&LADDER[..]),
            select(origins),
        ),
        0..5,
    );
    let pick = proptest::option::weighted(
        0.8,
        (
            proptest::option::of(1_i64..=4),
            proptest::collection::btree_set(1_i64..=4, 0..=4),
        )
            .prop_map(|(always, covered)| Pick {
                grab_id: PICK_GRAB,
                grabbed_at: PICKED_AT,
                always,
                covered,
            }),
    );
    (
        profile,
        held,
        proptest::collection::btree_set(1_i64..=3, 1..=3),
        pick,
        select(&LADDER[..]),
    )
        .prop_map(|(profile, held, landing, pick, quality)| Case {
            quality,
            profile,
            held: (1..)
                .zip(held)
                .filter(|(_id, (leaves, _tier, _origin))| !leaves.is_disjoint(&landing))
                .map(|(id, (leaves, tier, (grab_id, recorded_at)))| Held {
                    row: EpisodeFile {
                        id,
                        path: format!("/library/{id}"),
                        size_bytes: 1,
                        quality: Some(tier),
                        parsed: None,
                        imported_at: Timestamp::from_second(recorded_at)
                            .unwrap_or(Timestamp::UNIX_EPOCH),
                        grab_id,
                    },
                    leaves,
                })
                .collect(),
            landing,
            pick,
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn a_file_leaves_the_disk_exactly_when_no_leaf_is_left_on_it(case in cases()) {
        let judged = case.judged();
        for held in &case.held {
            let none = BTreeSet::new();
            let lost = judged.lost.get(&held.row.id).unwrap_or(&none);
            let left: BTreeSet<i64> = held.leaves.difference(lost).copied().collect();
            prop_assert!(lost.is_subset(&case.landing), "only a leaf of the landing is lost");
            prop_assert_eq!(
                (left.is_empty(), !left.is_disjoint(&case.landing)),
                (
                    judged.deleted.contains(&held.row.id),
                    judged.beside.contains(&held.row.id)
                ),
                "deleted with no leaf left, beside while it stays on one of the landing's"
            );
        }
        prop_assert!(judged.lands || judged.lost.is_empty(), "a refused file changes nothing");
    }

    #[test]
    fn a_landed_pick_leaves_no_older_file_on_the_leaf_it_was_picked_for(case in cases()) {
        let judged = case.judged();
        for held in case.held.iter().filter(|held| is_older(held)) {
            for leaf in case.links(held).filter(|leaf| case.is_always(*leaf)) {
                prop_assert_eq!(
                    judged.lands,
                    judged.loses(held, leaf),
                    "an older file of that leaf goes with the landing, whatever its quality",
                );
            }
        }
    }

    #[test]
    fn another_covered_leaf_keeps_its_better_older_file_and_loses_the_rest(case in cases()) {
        let judged = case.judged();
        for held in case.held.iter().filter(|held| is_older(held)) {
            for leaf in case
                .links(held)
                .filter(|leaf| case.is_picked(*leaf) && !case.is_always(*leaf))
            {
                prop_assert_eq!(
                    judged.lands && !case.is_better(held),
                    judged.loses(held, leaf),
                    "a better file never loses the leaf, any other always does",
                );
            }
        }
    }

    #[test]
    fn a_link_the_pick_says_nothing_of_goes_only_for_a_copy_the_gate_admits(case in cases()) {
        let judged = case.judged();
        let admitted = case.gate_admits_over_the_gated();
        for held in &case.held {
            for leaf in case.links(held).filter(|leaf| case.is_gated(held, *leaf)) {
                prop_assert_eq!(
                    judged.lands && admitted && case.profile.ranks(tier_of(held)),
                    judged.loses(held, leaf),
                    "the gate over such files decides, as for a copy cider chose",
                );
            }
        }
    }

    #[test]
    fn a_file_lands_when_the_gate_admits_it_or_it_fills_a_picked_leaf(case in cases()) {
        let judged = case.judged();
        let admitted = case.gate_admits_over_the_gated();
        let fills = case.landing.iter().any(|leaf| {
            case.is_picked(*leaf)
                && !case.held.iter().any(|held| {
                    held.leaves.contains(leaf)
                        && if case.is_gated(held, *leaf) {
                            !admitted || !case.profile.ranks(tier_of(held))
                        } else {
                            !case.is_always(*leaf) && case.is_better(held)
                        }
                })
        });
        prop_assert_eq!(
            case.gate_admits(|_held| true) || fills,
            judged.lands,
            "nothing else lands a file, and nothing else refuses one",
        );
    }

    #[test]
    fn a_copy_cider_chose_is_judged_by_the_gate_alone(case in cases()) {
        let case = Case { pick: None, ..case };
        let judged = case.judged();
        let admitted = case.gate_admits(|_held| true);
        let expected: BTreeMap<i64, BTreeSet<i64>> = case
            .held
            .iter()
            .filter(|held| admitted && case.profile.ranks(tier_of(held)))
            .map(|held| (held.row.id, case.links(held).collect()))
            .collect();
        prop_assert_eq!(
            (admitted, expected),
            (judged.lands, judged.lost),
            "it lands when the gate admits it and takes every ranked file's leaves",
        );
    }

    #[test]
    fn only_a_copy_the_gate_admits_over_everything_held_upgrades(case in cases()) {
        let judged = case.judged();
        let admitted = case.gate_admits(|_held| true);
        let expected: BTreeSet<i64> = case
            .held
            .iter()
            .filter(|held| admitted && case.profile.ranks(tier_of(held)))
            .flat_map(|held| case.links(held).filter(|leaf| judged.loses(held, *leaf)))
            .collect();
        prop_assert_eq!(expected, judged.upgraded, "a pick the gate refuses upgrades nothing");
    }
}
