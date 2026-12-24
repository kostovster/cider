//! What the pass does with each refused file: a move, a drop or a replacement
//! on measured evidence, a set-aside on tag evidence, or nothing.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use cider_core::{Album, FileTitle, MbId, QualityProfile, SlotTitle, Track, TrackFile};
use cider_storage::Storage;
use cider_storage::repo::track_history::OperatorDeletes;

use crate::error::ImportError;
use crate::reference;
use crate::settle::fingerprint::{Listener, Program};
use crate::settle::{self, Claim, Heard, Judgement as SlotJudgement, SlotCopy};

use super::super::matching::AS_WRITTEN;
use super::super::parse::{self, MusicTags};
use super::super::{duplicates, payload};
use super::judging::Recorded;

// A move by title needs 2 s; the import grants a file at its own number 10.
const CLOSE: Duration = Duration::from_secs(2);
const OWN_NUMBER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub(super) struct Held {
    pub file: TrackFile,
    pub track: Track,
    pub album: Album,
}

#[derive(Debug, Clone)]
pub(super) enum Action {
    Move {
        to: Track,
        to_album: Album,
        evidence: &'static str,
    },
    Drop {
        kept: Held,
        heard: Heard,
    },
    Replace {
        replaced: Held,
        heard: Heard,
    },
    SetAside {
        evidence: &'static str,
    },
    Stay {
        reason: &'static str,
    },
    // Its answer lies on an album MusicBrainz left unjudged.
    Wait {
        reason: &'static str,
    },
}

impl Action {
    pub(super) const fn leaves(&self) -> bool {
        matches!(
            self,
            Self::Move { .. } | Self::Drop { .. } | Self::Replace { .. } | Self::SetAside { .. }
        )
    }
}

#[derive(Debug, Clone)]
pub(super) struct Planned {
    pub recorded: Recorded,
    pub action: Action,
}

// A first proposal, before the plan's files are weighed against each other.
struct Proposal {
    action: Action,
    // The refused files that must leave the track a move takes.
    occupants: Vec<usize>,
    // What the file gets when its proposal falls.
    fallback: Action,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shape {
    takes: Option<i64>,
    occupants: Vec<usize>,
    keeps: Option<i64>,
    replaces: Option<i64>,
    leaves: bool,
    falls_back_leaving: bool,
}

impl Proposal {
    fn shape(&self) -> Shape {
        let (takes, keeps, replaces) = match &self.action {
            Action::Move { to, .. } => (Some(to.id), None, None),
            Action::Drop { kept, .. } => (None, Some(kept.file.id), None),
            Action::Replace { replaced, .. } => {
                (Some(replaced.track.id), None, Some(replaced.file.id))
            }
            Action::SetAside { .. } | Action::Stay { .. } | Action::Wait { .. } => {
                (None, None, None)
            }
        };
        Shape {
            takes,
            occupants: self.occupants.clone(),
            keeps,
            replaces,
            leaves: self.action.leaves(),
            falls_back_leaving: self.fallback.leaves(),
        }
    }
}

pub(super) async fn plan(
    storage: &Storage,
    refused: Vec<Recorded>,
    unjudged: &BTreeSet<i64>,
    fingerprints: Option<&Program>,
) -> Result<Vec<Planned>, ImportError> {
    let deletes = storage.track_history().operator_deletes().await?;
    let cycles = cycles(&refused);
    let mut planning = Planning {
        storage,
        refused: &refused,
        unjudged,
        deletes: &deletes,
        listener: fingerprints.map(Listener::new),
        profiles: BTreeMap::new(),
        facts: BTreeMap::new(),
    };
    let mut proposals = Vec::with_capacity(refused.len());
    for (index, recorded) in refused.iter().enumerate() {
        let proposal = match cycles.get(&index) {
            Some(&Trade { target, evidence }) => Proposal {
                action: Action::Move {
                    to: refused[target].track.clone(),
                    to_album: refused[target].album.clone(),
                    evidence,
                },
                occupants: vec![target],
                fallback: fallback(recorded),
            },
            None => planning.propose(recorded).await?,
        };
        proposals.push(proposal);
    }
    let kept = resolve(&proposals.iter().map(Proposal::shape).collect::<Vec<_>>());
    Ok(refused
        .into_iter()
        .zip(proposals)
        .zip(kept)
        .map(|((recorded, proposal), kept)| Planned {
            recorded,
            action: if kept {
                proposal.action
            } else {
                proposal.fallback
            },
        })
        .collect())
}

// Which proposals stand: a move only while every file on the track it takes
// leaves, one move or replacement a track, a drop only while the file it
// keeps stays, one replacement a held file; a fallen proposal leaves its
// file to its fallback, which may fell another.
fn resolve(shapes: &[Shape]) -> Vec<bool> {
    let mut stands = vec![true; shapes.len()];
    loop {
        let leaving: Vec<bool> = shapes
            .iter()
            .zip(&stands)
            .map(|(shape, stands)| {
                if *stands {
                    shape.leaves
                } else {
                    shape.falls_back_leaving
                }
            })
            .collect();
        let mut taken = BTreeSet::new();
        let mut replaced = BTreeSet::new();
        let mut next = stands.clone();
        for (index, shape) in shapes
            .iter()
            .enumerate()
            .filter(|(index, _)| stands[*index])
        {
            let first_taker = shape.takes.is_none_or(|track| taken.insert(track));
            let first_replacer = shape.replaces.is_none_or(|file| replaced.insert(file));
            let vacated = shape.occupants.iter().all(|occupant| leaving[*occupant]);
            next[index] = first_taker && first_replacer && vacated;
        }
        for (shape, stands) in shapes.iter().zip(next.iter_mut()) {
            if shape.keeps.is_some_and(|kept| replaced.contains(&kept)) {
                *stands = false;
            }
        }
        if next == stands {
            return stands;
        }
        stands = next;
    }
}

struct Trade {
    target: usize,
    evidence: &'static str,
}

// The cycles of refused files of one album that trade tracks, by the index of
// each: each file fits, within 2 s and then within 10 s for those left, exactly
// one track another refused file of its album holds.
fn cycles(refused: &[Recorded]) -> BTreeMap<usize, Trade> {
    let mut found = BTreeMap::new();
    for (tolerance, evidence) in [
        (
            CLOSE,
            "it trades tracks with other refused files of its album, within 2 s",
        ),
        (
            OWN_NUMBER,
            "it trades tracks with other refused files of its album, within 10 s",
        ),
    ] {
        let left: Vec<usize> = (0..refused.len())
            .filter(|index| !found.contains_key(index))
            .collect();
        let fits: BTreeMap<usize, Vec<usize>> = left
            .iter()
            .map(|&index| {
                let fitting = left
                    .iter()
                    .copied()
                    .filter(|&other| {
                        other != index
                            && refused[other].album.id == refused[index].album.id
                            && within(refused[index].length, &refused[other].track, tolerance)
                    })
                    .collect();
                (index, fitting)
            })
            .collect();
        for &start in &left {
            if let Some(cycle) = closed_cycle(&fits, start) {
                for Step { from, to } in cycle {
                    let trade = Trade {
                        target: to,
                        evidence,
                    };
                    found.insert(from, trade);
                }
            }
        }
    }
    found
}

struct Step {
    from: usize,
    to: usize,
}

fn closed_cycle(fits: &BTreeMap<usize, Vec<usize>>, start: usize) -> Option<Vec<Step>> {
    let mut cycle: Vec<Step> = Vec::new();
    let mut at = start;
    loop {
        let [next] = fits.get(&at)?.as_slice() else {
            return None;
        };
        cycle.push(Step {
            from: at,
            to: *next,
        });
        if *next == start {
            return Some(cycle);
        }
        if cycle.iter().any(|step| step.from == *next) {
            return None;
        }
        at = *next;
    }
}

struct Planning<'plan> {
    storage: &'plan Storage,
    refused: &'plan [Recorded],
    unjudged: &'plan BTreeSet<i64>,
    deletes: &'plan OperatorDeletes,
    listener: Option<Listener<'plan>>,
    profiles: BTreeMap<i64, QualityProfile>,
    facts: BTreeMap<i64, Option<Facts>>,
}

#[derive(Clone)]
struct Facts {
    tags: MusicTags,
    size: u64,
}

struct Target {
    track: Track,
    evidence: &'static str,
}

struct Weighed {
    held: Held,
    judgement: SlotJudgement,
    heard: Heard,
}

impl Planning<'_> {
    async fn propose(&mut self, recorded: &Recorded) -> Result<Proposal, ImportError> {
        let fallback = fallback(recorded);
        let targets = self.named_targets(recorded).await?;
        if targets
            .iter()
            .any(|target| self.unjudged.contains(&target.track.album_id))
        {
            return Ok(standing(Action::Wait {
                reason: "a track its tags name lies on an album not judged",
            }));
        }
        if let [Target { track, evidence }] = targets.as_slice() {
            let held = self.storage.track_files().by_track(track.id).await?;
            let occupants: Vec<usize> = held
                .iter()
                .filter_map(|held| self.refused_index(held))
                .collect();
            if occupants.len() == held.len() {
                return Ok(Proposal {
                    action: Action::Move {
                        to: track.clone(),
                        to_album: reference::album(self.storage, track.album_id).await?,
                        evidence,
                    },
                    occupants,
                    fallback,
                });
            }
        }
        Ok(match self.relation(recorded, &targets).await? {
            Some(Action::Wait { reason }) => standing(Action::Wait { reason }),
            Some(action) => Proposal {
                action,
                occupants: Vec::new(),
                fallback,
            },
            None => standing(fallback),
        })
    }

    // The tracks other than its own the file's tags name within 2 s of its
    // length: by its recording id, or by its release-group id beside its title
    // as written; never a track the operator deleted a file of.
    async fn named_targets(&self, recorded: &Recorded) -> Result<Vec<Target>, ImportError> {
        let mut named: Vec<Target> = Vec::new();
        if let Some(recording) = other_recording(recorded) {
            for track in self.storage.tracks().by_recording(recording).await? {
                named.push(Target {
                    track,
                    evidence: "its recording id names the track",
                });
            }
        }
        let group = recorded
            .tags
            .album_release_group_mbid
            .as_ref()
            .filter(|group| recorded.album.mb_id.as_ref() != Some(*group));
        if let (Some(group), Some(title)) = (group, file_title(&recorded.tags))
            && let Some(album) = self.storage.albums().by_mb_id(group).await?
        {
            for track in self.storage.tracks().by_album(album.id).await? {
                let as_written =
                    title.decorations_to_agree(&SlotTitle::new(&track.title)) == Some(AS_WRITTEN);
                if as_written && named.iter().all(|other| other.track.id != track.id) {
                    named.push(Target {
                        track,
                        evidence: "its release-group id and its title name the track",
                    });
                }
            }
        }
        Ok(named
            .into_iter()
            .filter(|Target { track, .. }| {
                track.id != recorded.track.id
                    && !self.deletes.tracks.contains(&track.id)
                    && within(recorded.length, track, CLOSE)
            })
            .collect())
    }

    fn refused_index(&self, file: &TrackFile) -> Option<usize> {
        self.refused
            .iter()
            .position(|recorded| recorded.file.id == file.id)
    }

    // A drop or a replacement only on audio measured the same, a payload or a
    // fingerprint, never on a claim, a title or a length alone.
    async fn relation(
        &mut self,
        recorded: &Recorded,
        targets: &[Target],
    ) -> Result<Option<Action>, ImportError> {
        let mut verdicts: Vec<Weighed> = Vec::new();
        for held in self.related(recorded, targets).await? {
            if let Some(weighed) = self.judged_against(recorded, held).await? {
                if self.unjudged.contains(&weighed.held.album.id) {
                    return Ok(Some(Action::Wait {
                        reason: "a copy of its audio lies on an album not judged",
                    }));
                }
                verdicts.push(weighed);
            }
        }
        let all_redundant = verdicts
            .iter()
            .all(|weighed| weighed.judgement == SlotJudgement::Redundant);
        Ok(match verdicts.as_slice() {
            [only] if only.judgement == SlotJudgement::Replaces => Some(Action::Replace {
                replaced: only.held.clone(),
                heard: only.heard,
            }),
            [first, ..] if all_redundant => Some(Action::Drop {
                kept: first.held.clone(),
                heard: first.heard,
            }),
            _ => None,
        })
    }

    // The recorded files no refused file is that may hold the file's audio: on
    // a track its tags name, a track its recording id names, a track of its own
    // album, or a track of its artist titled like it before any bracket.
    async fn related(
        &self,
        recorded: &Recorded,
        targets: &[Target],
    ) -> Result<Vec<Held>, ImportError> {
        let mut tracks: Vec<Track> = targets.iter().map(|target| target.track.clone()).collect();
        if let Some(recording) = other_recording(recorded) {
            tracks.extend(self.storage.tracks().by_recording(recording).await?);
        }
        tracks.extend(self.storage.tracks().by_album(recorded.album.id).await?);
        if let Some(title) = recorded.tags.title.as_deref() {
            let base = base_title(title);
            for album in self
                .storage
                .albums()
                .by_artist(recorded.album.artist_id)
                .await?
            {
                tracks.extend(
                    self.storage
                        .tracks()
                        .by_album(album.id)
                        .await?
                        .into_iter()
                        .filter(|track| base_title(&track.title) == base),
                );
            }
        }
        let mut seen = BTreeSet::new();
        let mut related = Vec::new();
        let mut by_album = BTreeMap::<i64, Vec<TrackFile>>::new();
        for track in tracks {
            if track.id == recorded.track.id || !seen.insert(track.id) {
                continue;
            }
            let in_album = match by_album.entry(track.album_id) {
                Entry::Occupied(read) => read.into_mut(),
                Entry::Vacant(unread) => {
                    unread.insert(self.storage.track_files().by_album(track.album_id).await?)
                }
            };
            for file in in_album.iter().filter(|file| file.track_id == track.id) {
                if self.refused_index(file).is_none() {
                    related.push(Held {
                        file: file.clone(),
                        album: reference::album(self.storage, track.album_id).await?,
                        track: track.clone(),
                    });
                }
            }
        }
        Ok(related)
    }

    async fn judged_against(
        &mut self,
        recorded: &Recorded,
        held: Held,
    ) -> Result<Option<Weighed>, ImportError> {
        let Some(facts) = self.facts_of(&held.file).await? else {
            return Ok(None);
        };
        let close = facts
            .tags
            .duration
            .is_some_and(|length| length.abs_diff(recorded.length) <= settle::AUDIO_LENGTH_BAR);
        if !close {
            return Ok(None);
        }
        let held_copy = copy_of(
            &held.file,
            &facts.tags,
            facts.size,
            &held.track,
            facts.tags.recording_mbid.clone(),
        );
        let mut copy = copy_of(
            &recorded.file,
            &recorded.tags,
            recorded.file.size_bytes,
            &held.track,
            other_recording(recorded).cloned(),
        );
        let same_payload =
            payload::same_payload(Path::new(&recorded.file.path), Path::new(&held.file.path))
                .await?;
        let heard = if same_payload {
            Some(Heard::Payload)
        } else {
            match self.listener.as_mut() {
                Some(listener) => listener.hear(&copy, &held_copy).await,
                None => None,
            }
        };
        let Some(heard) = heard else {
            return Ok(None);
        };
        copy.heard.insert(held_copy.path.clone(), heard);
        let profile = self.profile(&held.album).await?;
        Ok(settle::judge(Some(&held_copy), vec![copy], &profile)
            .into_iter()
            .next()
            .map(|judged| Weighed {
                held,
                judgement: judged.judgement,
                heard,
            }))
    }

    async fn facts_of(&mut self, file: &TrackFile) -> Result<Option<Facts>, ImportError> {
        let facts = match self.facts.entry(file.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let read = parse::read_tags_and_size(Path::new(&file.path)).await?;
                entry.insert(read.size_bytes.map(|size| Facts {
                    tags: read.tags,
                    size,
                }))
            }
        };
        Ok(facts.clone())
    }

    async fn profile(&mut self, album: &Album) -> Result<QualityProfile, ImportError> {
        let profile = match self.profiles.entry(album.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                entry.insert(duplicates::album_profile(self.storage, album).await?)
            }
        };
        Ok(profile.clone())
    }
}

fn standing(action: Action) -> Proposal {
    Proposal {
        fallback: action.clone(),
        action,
        occupants: Vec::new(),
    }
}

// Off its track only when its own tags also say it is something else: a
// recording id naming another recording, or a title its track's does not agree with.
fn fallback(recorded: &Recorded) -> Action {
    let another_recording = recorded
        .tags
        .recording_mbid
        .as_ref()
        .zip(recorded.track.mb_id.as_ref())
        .is_some_and(|(tagged, own)| tagged != own);
    let another_title = file_title(&recorded.tags).is_some_and(|title| {
        let slot = SlotTitle::new(&recorded.track.title);
        title.decorations_to_agree(&slot).is_none() && !title.reads_alike(&slot)
    });
    if another_recording {
        Action::SetAside {
            evidence: "its recording id names another recording",
        }
    } else if another_title {
        Action::SetAside {
            evidence: "its title is not its track's",
        }
    } else if recorded.tags.title.is_none() && recorded.tags.recording_mbid.is_none() {
        Action::Stay {
            reason: "its tags name no title and no recording",
        }
    } else {
        Action::Stay {
            reason: "its tags name its track",
        }
    }
}

// The recording id its tags carry, unless it is its own track's: a refused
// file's own-track id says nothing, as cider's retag may have written it.
fn other_recording(recorded: &Recorded) -> Option<&MbId> {
    recorded
        .tags
        .recording_mbid
        .as_ref()
        .filter(|recording| recorded.track.mb_id.as_ref() != Some(*recording))
}

fn file_title(tags: &MusicTags) -> Option<FileTitle> {
    tags.title
        .as_deref()
        .and_then(|title| FileTitle::new(title, tags.track))
}

fn base_title(title: &str) -> String {
    cider_core::normalise_for_match(title.split(['(', '[']).next().unwrap_or(title))
}

fn within(length: Duration, track: &Track, tolerance: Duration) -> bool {
    track
        .duration_ms
        .and_then(|ms| u64::try_from(ms).ok())
        .is_some_and(|ms| length.abs_diff(Duration::from_millis(ms)) <= tolerance)
}

fn copy_of(
    file: &TrackFile,
    tags: &MusicTags,
    size: u64,
    track: &Track,
    recording: Option<MbId>,
) -> SlotCopy {
    let path = Path::new(&file.path);
    SlotCopy {
        path: path.to_path_buf(),
        tier: settle::effective_tier(file.quality.or(tags.quality), path),
        length: tags.duration,
        audio: tags.audio,
        claim: Claim::Loose,
        recording,
        in_title_folder: false,
        size,
        at_slot_length: within(tags.duration.unwrap_or_default(), track, CLOSE),
        image_of_slot: false,
        heard: BTreeMap::new(),
    }
}

#[cfg(test)]
mod test {
    use std::collections::{BTreeMap, BTreeSet};

    use proptest::prelude::*;

    use super::{Shape, resolve};

    fn shape(leaves: bool) -> Shape {
        Shape {
            takes: None,
            occupants: Vec::new(),
            keeps: None,
            replaces: None,
            leaves,
            falls_back_leaving: false,
        }
    }

    #[test]
    fn a_move_onto_a_track_whose_file_stays_falls_and_fells_the_move_that_needed_it() {
        let chain = [
            Shape {
                takes: Some(2),
                occupants: vec![1],
                ..shape(true)
            },
            Shape {
                takes: Some(3),
                occupants: vec![2],
                ..shape(true)
            },
            shape(false),
        ];
        assert_eq!(
            vec![false, false, true],
            resolve(&chain),
            "the file on the last track stays, so the move onto it falls, and with it the \
             move onto the track it no longer vacates",
        );
    }

    #[test]
    fn a_cycle_stands_whole() {
        let swap = [
            Shape {
                takes: Some(2),
                occupants: vec![1],
                ..shape(true)
            },
            Shape {
                takes: Some(1),
                occupants: vec![0],
                ..shape(true)
            },
        ];
        assert_eq!(
            vec![true, true],
            resolve(&swap),
            "each vacates the other's track"
        );
    }

    #[test]
    fn a_drop_falls_when_another_file_replaces_the_file_it_keeps() {
        let shapes = [
            Shape {
                keeps: Some(9),
                ..shape(true)
            },
            Shape {
                takes: Some(5),
                replaces: Some(9),
                ..shape(true)
            },
        ];
        assert_eq!(
            vec![false, true],
            resolve(&shapes),
            "the kept file must stay recorded"
        );
    }

    // What each refused file and each held one contains, and the proposals.
    #[derive(Debug, Clone)]
    struct Model {
        contents: Vec<u8>,
        held: Vec<u8>,
        shapes: Vec<Shape>,
    }

    fn model() -> impl Strategy<Value = Model> {
        (1_usize..6, 1_usize..5).prop_flat_map(|(refused, held)| {
            (
                proptest::collection::vec(0_u8..4, refused),
                proptest::collection::vec(0_u8..4, held),
                proptest::collection::vec(
                    (
                        0_u8..5,
                        0..held,
                        any::<bool>(),
                        proptest::collection::vec(0..refused, 0..3),
                    ),
                    refused,
                ),
            )
                .prop_map(move |(contents, held_contents, proposals)| {
                    let shapes = proposals
                        .into_iter()
                        .enumerate()
                        .map(|(index, (kind, other, falls_back_leaving, occupants))| {
                            let other = i64::try_from(other).expect("small");
                            let same = contents[index]
                                == held_contents[usize::try_from(other).expect("small")];
                            match kind {
                                0 if same => Shape {
                                    keeps: Some(other),
                                    falls_back_leaving,
                                    ..shape(true)
                                },
                                1 if same => Shape {
                                    takes: Some(100 + other),
                                    replaces: Some(other),
                                    falls_back_leaving,
                                    ..shape(true)
                                },
                                2 => Shape {
                                    takes: Some(200 + other),
                                    occupants: occupants
                                        .into_iter()
                                        .filter(|&o| o != index)
                                        .collect(),
                                    falls_back_leaving,
                                    ..shape(true)
                                },
                                _ => Shape {
                                    falls_back_leaving,
                                    ..shape(falls_back_leaving)
                                },
                            }
                        })
                        .collect();
                    Model {
                        contents,
                        held: held_contents,
                        shapes,
                    }
                })
        })
    }

    proptest! {
        #[test]
        fn no_audio_held_before_the_plan_is_lost_by_it(model in model()) {
            let stands = resolve(&model.shapes);
            let standing: Vec<(usize, &Shape)> = model
                .shapes
                .iter()
                .enumerate()
                .filter(|(index, _)| stands[*index])
                .collect();
            let deleted_refused: BTreeSet<usize> = standing
                .iter()
                .filter(|(_, shape)| shape.keeps.is_some())
                .map(|(index, _)| *index)
                .collect();
            let deleted_held: BTreeSet<i64> =
                standing.iter().filter_map(|(_, shape)| shape.replaces).collect();
            let mut taken = BTreeMap::new();
            for (index, shape) in &standing {
                if let Some(track) = shape.takes {
                    prop_assert!(taken.insert(track, *index).is_none(), "one file a track");
                }
                if let Some(kept) = shape.keeps {
                    prop_assert!(!deleted_held.contains(&kept), "a drop's kept file stays");
                }
            }
            let before: BTreeSet<u8> = model.contents.iter().chain(&model.held).copied().collect();
            let after: BTreeSet<u8> = model
                .contents
                .iter()
                .enumerate()
                .filter(|(index, _)| !deleted_refused.contains(index))
                .map(|(_, content)| *content)
                .chain(
                    model
                        .held
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| !deleted_held.contains(&i64::try_from(*index).expect("small")))
                        .map(|(_, content)| *content),
                )
                .collect();
            prop_assert_eq!(before, after);
        }
    }
}
