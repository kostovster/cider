//! Weighing a movie or TV import's file against the files its title holds:
//! whether it lands, and which held files go. The one place that decides what a
//! copy the operator picked may replace.
//!
//! A *leaf* is what a video file backs: an episode, or the movie itself.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::{QualityProfile, QualityTier};
use cider_storage::{CopySettled, GrabRecord, GrabbedBy, Storage};

use crate::error::ImportError;
use crate::landing::{self, RejectImport};
use crate::settle::video::{self, VideoRow};

// The release the operator picked: `always` is the one leaf it was picked for,
// `covered` every leaf its grab covers.
#[derive(Debug, Clone)]
pub struct Pick {
    grab_id: i64,
    grabbed_at: i64,
    always: Option<i64>,
    covered: BTreeSet<i64>,
}

impl Pick {
    // `None` for a grab cider chose. Without an episode's own release list, the
    // pick is for the one leaf the release covers, when it covers exactly one.
    fn of(grab: &GrabRecord, covered: BTreeSet<i64>) -> Option<Self> {
        match grab.by {
            GrabbedBy::Cider => None,
            GrabbedBy::Operator { episode_id } => Some(Self {
                grab_id: grab.id,
                grabbed_at: grab.grabbed_at,
                always: episode_id.or_else(|| {
                    let mut leaves = covered.iter().copied();
                    leaves.next().filter(|_only| leaves.next().is_none())
                }),
                covered,
            }),
        }
    }

    pub async fn read(
        storage: &Storage,
        grab_id: Option<i64>,
        covered: BTreeSet<i64>,
    ) -> Result<Option<Self>, ImportError> {
        let grab = match grab_id {
            Some(id) => storage.grab_history().by_id(id).await?,
            None => None,
        };
        Ok(grab.and_then(|grab| Self::of(&grab, covered)))
    }

    // A pick speaks only over the files that were there when it was made: its own
    // download's files and a later grab's are none of them.
    fn follows<Row>(&self, held: &Row) -> bool
    where
        Row: VideoRow,
    {
        held.grab_id().map_or_else(
            || held.recorded_at().as_second() <= self.grabbed_at,
            |grab_id| grab_id < self.grab_id,
        )
    }

    pub fn landed<Row>(&self, held: &Row) -> bool
    where
        Row: VideoRow,
    {
        held.grab_id() == Some(self.grab_id)
    }

    fn picks(&self, leaf: i64) -> bool {
        self.always == Some(leaf) || self.covered.contains(&leaf)
    }

    fn rule<Row>(&self, held: &Row, leaf: i64) -> Rule
    where
        Row: VideoRow,
    {
        if !self.follows(held) {
            Rule::Gate
        } else if self.always == Some(leaf) {
            Rule::Always
        } else if self.covered.contains(&leaf) {
            Rule::UnlessBetter
        } else {
            Rule::Gate
        }
    }
}

#[derive(Debug, Clone)]
pub struct Held<Row> {
    pub row: Row,
    pub leaves: BTreeSet<i64>,
}

// `held` are the files the landing's leaves hold outside any extras folder, read
// on the adoption turn, each with every leaf it backs. `pick` is `None` for a
// copy cider chose.
#[derive(Debug, Clone)]
pub struct Arrival<'a, Row> {
    pub quality: QualityTier,
    pub profile: &'a QualityProfile,
    pub held: Vec<Held<Row>>,
    pub leaves: BTreeSet<i64>,
    pub pick: Option<&'a Pick>,
}

// A refused file's supersession replaces nothing.
pub struct Weighed<Row> {
    pub refusal: Option<RejectImport>,
    pub supersession: Supersession<Row>,
}

impl<Row> Arrival<'_, Row>
where
    Row: VideoRow,
{
    pub fn weigh(self) -> Weighed<Row> {
        let refusal = self.gate(|_held| true);
        let gate_admits = self.gate(|held| self.is_gated(held)).is_none();
        let lost: Vec<BTreeSet<i64>> = self
            .held
            .iter()
            .map(|held| self.lost(held, gate_admits))
            .collect();
        let is_unfilled = |leaf: i64| {
            !self
                .held
                .iter()
                .zip(&lost)
                .any(|(held, lost)| held.leaves.contains(&leaf) && !lost.contains(&leaf))
        };
        let fills_a_pick = self.pick.is_some_and(|pick| {
            self.leaves
                .iter()
                .any(|leaf| pick.picks(*leaf) && is_unfilled(*leaf))
        });
        match refusal {
            Some(refusal) if !fills_a_pick => Weighed {
                refusal: Some(refusal),
                supersession: Supersession::beside(self.held),
            },
            refusal => Weighed {
                supersession: self.supersession(lost, refusal.is_none()),
                refusal: None,
            },
        }
    }

    fn gate(&self, weighed: impl Fn(&Held<Row>) -> bool) -> Option<RejectImport> {
        landing::upgrade_decision(
            self.quality,
            self.held
                .iter()
                .filter(|held| weighed(held))
                .map(|held| video::row_tier(&held.row)),
            self.profile,
        )
    }

    fn rule(&self, held: &Held<Row>, leaf: i64) -> Rule {
        self.pick
            .map_or(Rule::Gate, |pick| pick.rule(&held.row, leaf))
    }

    fn is_gated(&self, held: &Held<Row>) -> bool {
        held.leaves
            .intersection(&self.leaves)
            .any(|leaf| matches!(self.rule(held, *leaf), Rule::Gate))
    }

    fn lost(&self, held: &Held<Row>, gate_admits: bool) -> BTreeSet<i64> {
        let tier = video::row_tier(&held.row);
        held.leaves
            .intersection(&self.leaves)
            .copied()
            .filter(|leaf| match self.rule(held, *leaf) {
                Rule::Always => true,
                Rule::UnlessBetter => !self.is_better(tier),
                Rule::Gate => gate_admits && self.profile.ranks(tier),
            })
            .collect()
    }

    // By the profile's order where it ranks both files, else by the quality
    // ladder. A file whose quality cider cannot tell is taken for better.
    fn is_better(&self, held: QualityTier) -> bool {
        if self.profile.ranks(held) && self.profile.ranks(self.quality) {
            self.profile.preference_rank(held) < self.profile.preference_rank(self.quality)
        } else {
            !held.is_classified() || self.quality < held
        }
    }

    fn supersession(self, lost: Vec<BTreeSet<i64>>, is_upgrade: bool) -> Supersession<Row> {
        let mut supersession = Supersession {
            leaves: self.leaves.len(),
            ..Supersession::beside(Vec::new())
        };
        let mut upgraded_tiers = Vec::new();
        for (held, lost) in self.held.into_iter().zip(lost) {
            let tier = video::row_tier(&held.row);
            if is_upgrade && !lost.is_empty() && self.profile.ranks(tier) {
                supersession.upgraded.extend(&lost);
                upgraded_tiers.push(tier);
            }
            if !lost.is_empty() {
                supersession.takes.push(Take {
                    path: PathBuf::from(held.row.path()),
                    leaves: lost.clone(),
                    made_for: held.row.leaves_named().max(held.leaves.len()),
                });
            }
            let kept: BTreeSet<i64> = held.leaves.difference(&lost).copied().collect();
            if kept.is_empty() {
                supersession.superseded.push(held.row);
            } else {
                if !kept.is_disjoint(&self.leaves) {
                    supersession.beside.push(held.row.clone());
                }
                if !lost.is_empty() {
                    supersession.unlinked.push(Unlinked {
                        row: held.row,
                        leaves: lost,
                    });
                }
            }
        }
        supersession.previous_quality = self.profile.best_held(upgraded_tiers);
        supersession
    }
}

// A held file that loses `leaves` to the landing and stays for others.
#[derive(Debug)]
pub struct Unlinked<Row> {
    pub row: Row,
    pub leaves: BTreeSet<i64>,
}

// What the landing takes from one held file, superseded or unlinked: `leaves` of
// the `made_for` it held when it landed itself, which may be more than it still
// backs.
#[derive(Debug)]
pub struct Take {
    pub path: PathBuf,
    pub leaves: BTreeSet<i64>,
    pub made_for: usize,
}

// `superseded` files leave the disk once the new file lands on its `leaves`.
#[derive(Debug)]
pub struct Supersession<Row> {
    pub superseded: Vec<Row>,
    pub unlinked: Vec<Unlinked<Row>>,
    pub upgraded: BTreeSet<i64>,
    pub previous_quality: Option<QualityTier>,
    pub beside: Vec<Row>,
    pub takes: Vec<Take>,
    pub leaves: usize,
}

impl<Row> Supersession<Row> {
    pub fn beside(held: Vec<Held<Row>>) -> Self {
        Self {
            superseded: Vec::new(),
            unlinked: Vec::new(),
            upgraded: BTreeSet::new(),
            previous_quality: None,
            beside: held.into_iter().map(|held| held.row).collect(),
            takes: Vec::new(),
            leaves: 0,
        }
    }
}

impl<Row> Supersession<Row>
where
    Row: VideoRow,
{
    pub fn replaces(&self, path: &Path) -> bool {
        self.superseded
            .iter()
            .any(|held| Path::new(held.path()) == path)
    }

    // A file that only lost leaves is still on disk, so it has no `replaced`
    // event.
    pub fn settled(&self, destination: &Path) -> Vec<CopySettled> {
        video::landing_events(destination, &self.superseded, &self.beside)
    }
}

enum Rule {
    Always,
    UnlessBetter,
    Gate,
}

#[cfg(test)]
mod test {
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
    const NOT_OLDER: [(Option<i64>, i64); 3] =
        [(Some(PICK_GRAB), 200), (Some(15), 150), (None, 101)];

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
            let deleted: BTreeSet<i64> =
                supersession.superseded.iter().map(|file| file.id).collect();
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
                _ => {
                    tier_of(held) == QualityTier::Unknown
                        || rung(self.quality) < rung(tier_of(held))
                }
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
}
