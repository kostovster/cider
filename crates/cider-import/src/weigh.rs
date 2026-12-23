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
mod test;
