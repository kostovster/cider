//! The boot re-judge of recorded files the import's length rule refuses.
//!
//! Such a file, landed at its own number by a grab of its album before the
//! rule, moves onto the track it is, goes as a spare copy, replaces a worse
//! copy, or is set aside.

mod carrying;
mod judging;
mod planning;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cider_core::MediaType;
use cider_mediaserver::LibraryNotifier;
use cider_metadata::{MetadataError, TrackListings};
use cider_storage::Storage;
use jiff::Timestamp;

use crate::AdoptionLock;
use crate::error::ImportError;
use crate::fs;
use crate::settle::Heard;
use crate::settle::fingerprint::Program;

use self::planning::{Action, Planned};

const REFRESH_SITE: &str = "music_rejudge";
const MOVE: &str = "move";
const DROP: &str = "drop";
const REPLACE: &str = "replace";
const SET_ASIDE: &str = "set_aside";
const STAY: &str = "stay";
const WAIT: &str = "wait";

/// What the pass reads its judgement from.
#[derive(Clone, Copy)]
pub struct RejudgeSources<'run> {
    pub storage: &'run Storage,
    /// Where the lengths MusicBrainz lists for a track are asked.
    pub listings: &'run dyn TrackListings,
    /// The program audio is fingerprinted through; `None` compares payloads
    /// alone.
    pub fingerprints: Option<&'run Program>,
    /// Set once the process is stopping: the judgement ends and no set starts.
    pub stopping: &'run AtomicBool,
}

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RejudgeSummary {
    pub moved: usize,
    pub dropped: usize,
    pub replaced: usize,
    pub set_aside: usize,
    /// Refused files left recorded: no tag evidence, or not judged this time.
    pub left: usize,
    /// Sets refused at their carrying out, planned again at the next start.
    pub refused_sets: usize,
    /// The artists of the albums a file left or joined.
    pub artists: BTreeSet<i64>,
}

/// One planned action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedAction {
    /// `move`, `drop`, `replace`, `set_aside`, `stay` or `wait`.
    pub action: &'static str,
    pub file_id: i64,
    pub album_id: i64,
    pub track_id: i64,
    pub path: String,
    pub file_ms: Option<i64>,
    pub track_ms: Option<i64>,
    /// The track a move or replacement takes.
    pub target_track_id: Option<i64>,
    /// The recorded file a drop keeps or a replacement deletes.
    pub other_file_id: Option<i64>,
    pub reason: &'static str,
}

/// The whole plan of one pass, read from the library and MusicBrainz with
/// nothing changed.
#[derive(Debug)]
pub struct Plan {
    planned: Vec<Planned>,
    unjudged: BTreeMap<i64, MetadataError>,
    read: usize,
    stopped: bool,
}

impl Plan {
    /// Judge every recorded file a grab of its album landed before the length
    /// rule and plan what the pass does with each it refuses.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a file read fails.
    pub async fn read(sources: &RejudgeSources<'_>) -> Result<Self, ImportError> {
        let judgement = judging::judge(sources.storage, sources.listings, sources.stopping).await?;
        let unjudged: BTreeSet<i64> = judgement.unjudged.keys().copied().collect();
        let planned = if judgement.stopped {
            Vec::new()
        } else {
            planning::plan(
                sources.storage,
                judgement.refused,
                &unjudged,
                sources.fingerprints,
            )
            .await?
        };
        Ok(Self {
            planned,
            unjudged: judgement.unjudged,
            read: judgement.read,
            stopped: judgement.stopped,
        })
    }

    /// Every planned action, in the order the files were read.
    #[must_use]
    pub fn actions(&self) -> Vec<PlannedAction> {
        self.planned.iter().map(planned_action).collect()
    }

    /// Log the plan: one line per refused file and album not judged, then a
    /// summary.
    pub fn log(&self) {
        for (album_id, err) in &self.unjudged {
            tracing::warn!(album_id, error = %err, "re-judge of recorded files left an album for a later start: MusicBrainz did not answer for its tracks' lengths");
        }
        for action in self.actions() {
            tracing::info!(
                action = action.action,
                file_id = action.file_id,
                album_id = action.album_id,
                track_id = action.track_id,
                path = %action.path,
                file_ms = action.file_ms,
                track_ms = action.track_ms,
                target_track_id = action.target_track_id,
                other_file_id = action.other_file_id,
                reason = action.reason,
                "re-judge of recorded files planned",
            );
        }
        let count = |name: &str| {
            self.actions()
                .iter()
                .filter(|action| action.action == name)
                .count()
        };
        tracing::info!(
            read = self.read,
            refused = self.planned.len(),
            moves = count(MOVE),
            drops = count(DROP),
            replacements = count(REPLACE),
            set_asides = count(SET_ASIDE),
            stays = count(STAY),
            waits = count(WAIT),
            unjudged_albums = self.unjudged.len(),
            stopped = self.stopped,
            "re-judge of recorded files plan",
        );
    }

    /// Carry out each set of the plan on its own turn of `adoptions`, all of
    /// it or none, until `sources` reads as stopping; a set a file or track
    /// changed in since the plan is refused.
    pub async fn carry_out(
        &self,
        sources: &RejudgeSources<'_>,
        adoptions: &AdoptionLock,
        at: Timestamp,
    ) -> RejudgeSummary {
        let mut summary = RejudgeSummary {
            left: self
                .planned
                .iter()
                .filter(|planned| !planned.action.leaves())
                .count(),
            ..RejudgeSummary::default()
        };
        if let Some(roots) = music_roots(sources.storage).await {
            carry_sets(sources, adoptions, &roots, self, at, &mut summary).await;
        }
        tracing::info!(
            moved = summary.moved,
            dropped = summary.dropped,
            replaced = summary.replaced,
            set_aside = summary.set_aside,
            left = summary.left,
            refused_sets = summary.refused_sets,
            "re-judge of recorded files finished",
        );
        summary
    }

    // The planned files that leave their tracks, grouped by the albums they
    // read or write, each group carried out whole.
    fn sets(&self) -> Vec<Vec<&Planned>> {
        let mut sets: Vec<(BTreeSet<i64>, Vec<&Planned>)> = Vec::new();
        for planned in self
            .planned
            .iter()
            .filter(|planned| planned.action.leaves())
        {
            let albums = albums_of(planned);
            let (joined, apart): (Vec<_>, Vec<_>) = sets
                .into_iter()
                .partition(|(set_albums, _)| !set_albums.is_disjoint(&albums));
            let merged = joined.into_iter().fold(
                (albums, vec![planned]),
                |(mut all_albums, mut all), (set_albums, set)| {
                    all_albums.extend(set_albums);
                    all.extend(set);
                    (all_albums, all)
                },
            );
            sets = apart;
            sets.push(merged);
        }
        sets.into_iter().map(|(_, set)| set).collect()
    }
}

/// Finish the set-asides a stop cut short, judge and plan the library, log
/// the plan, then carry it out.
pub async fn run(
    sources: &RejudgeSources<'_>,
    adoptions: &AdoptionLock,
    notifiers: &[Arc<dyn LibraryNotifier>],
    at: Timestamp,
) -> RejudgeSummary {
    let healed = match music_roots(sources.storage).await {
        Some(roots) => heal(sources.storage, &roots).await,
        None => 0,
    };
    let summary = match Plan::read(sources).await {
        Ok(plan) => {
            plan.log();
            plan.carry_out(sources, adoptions, at).await
        }
        Err(err) => {
            tracing::warn!(error = %err, "re-judge of recorded files could not read the library");
            RejudgeSummary::default()
        }
    };
    let changed = summary.moved + summary.dropped + summary.replaced + summary.set_aside + healed;
    if 0 < changed {
        cider_mediaserver::refresh_all(
            notifiers,
            MediaType::Music,
            cider_mediaserver::DEFAULT_REFRESH_TIMEOUT,
            REFRESH_SITE,
        )
        .await;
    }
    summary
}

async fn music_roots(storage: &Storage) -> Option<Vec<PathBuf>> {
    storage
        .root_folders()
        .paths_for(MediaType::Music)
        .await
        .inspect_err(|err| {
            tracing::warn!(error = %err, "re-judge of recorded files could not read the music root folders");
        })
        .ok()
}

async fn carry_sets(
    sources: &RejudgeSources<'_>,
    adoptions: &AdoptionLock,
    roots: &[PathBuf],
    plan: &Plan,
    at: Timestamp,
    summary: &mut RejudgeSummary,
) {
    for set in plan.sets() {
        if sources.stopping.load(Ordering::Acquire) {
            tracing::info!(
                "re-judge of recorded files stopped before a set; the next start plans it again"
            );
            break;
        }
        let carried = {
            let _turn = adoptions.turn().await;
            carrying::carry(sources.storage, roots, &set, at).await
        };
        match carried {
            Ok(carried) => {
                summary.moved += carried.moved;
                summary.dropped += carried.dropped;
                summary.replaced += carried.replaced;
                summary.set_aside += carried.set_aside;
                summary
                    .artists
                    .extend(set.iter().flat_map(|planned| artists_of(planned)));
            }
            Err(refusal) => {
                summary.refused_sets += 1;
                let files: Vec<i64> = set.iter().map(|planned| planned.recorded.file.id).collect();
                tracing::warn!(
                    ?files,
                    reason = %refusal,
                    cause = ?refusal.source().map(ToString::to_string),
                    "re-judge of recorded files refused a set; the next start plans it again"
                );
            }
        }
    }
}

// A set-aside whose old name a stop left beside its name aside loses that
// name, while both still link one file no row records.
async fn heal(storage: &Storage, roots: &[PathBuf]) -> usize {
    let asides = match storage.activity_events().set_aside_files().await {
        Ok(asides) => asides,
        Err(err) => {
            tracing::warn!(error = %err, "re-judge of recorded files could not read its set-aside files");
            return 0;
        }
    };
    let mut healed = 0;
    for aside in asides {
        match storage.track_files().by_path(&aside.from).await {
            Ok(None) => {}
            Ok(Some(_recorded)) => continue,
            Err(err) => {
                tracing::warn!(path = %aside.from, error = %err, "re-judge of recorded files could not read a set-aside file's old name");
                continue;
            }
        }
        let removed = fs::delete::delete_second_name(
            roots.to_vec(),
            PathBuf::from(&aside.from),
            PathBuf::from(&aside.to),
        )
        .await;
        match removed {
            Ok(true) => {
                healed += 1;
                tracing::info!(album_id = aside.album_id, name = %aside.from, aside = %aside.to, "re-judge of recorded files removed the old name of a file it set aside");
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(name = %aside.from, error = %err, "re-judge of recorded files could not remove the old name of a file it set aside");
            }
        }
    }
    healed
}

fn planned_action(planned: &Planned) -> PlannedAction {
    let recorded = &planned.recorded;
    let (action, target_track_id, other_file_id, reason) = match &planned.action {
        Action::Move { to, evidence, .. } => (MOVE, Some(to.id), None, *evidence),
        Action::Drop { kept, heard } => (
            DROP,
            None,
            Some(kept.file.id),
            match heard {
                Heard::Payload => "a recorded file carries its audio, as well or better",
                Heard::Alike | Heard::Holds | Heard::HeldIn => {
                    "a recorded file prints like it, as well or better"
                }
            },
        ),
        Action::Replace { replaced, heard } => (
            REPLACE,
            Some(replaced.track.id),
            Some(replaced.file.id),
            match heard {
                Heard::Payload => "it carries a recorded file's audio, a better copy",
                Heard::Alike | Heard::Holds | Heard::HeldIn => {
                    "it prints like a recorded file, a better copy"
                }
            },
        ),
        Action::SetAside { evidence } => (SET_ASIDE, None, None, *evidence),
        Action::Stay { reason } => (STAY, None, None, *reason),
        Action::Wait { reason } => (WAIT, None, None, *reason),
    };
    PlannedAction {
        action,
        file_id: recorded.file.id,
        album_id: recorded.album.id,
        track_id: recorded.track.id,
        path: recorded.file.path.clone(),
        file_ms: recorded.tags.length_ms(),
        track_ms: recorded.track.duration_ms,
        target_track_id,
        other_file_id,
        reason,
    }
}

fn albums_of(planned: &Planned) -> BTreeSet<i64> {
    let other = match &planned.action {
        Action::Move { to_album, .. } => Some(to_album.id),
        Action::Drop { kept, .. } => Some(kept.album.id),
        Action::Replace { replaced, .. } => Some(replaced.album.id),
        Action::SetAside { .. } | Action::Stay { .. } | Action::Wait { .. } => None,
    };
    std::iter::once(planned.recorded.album.id)
        .chain(other)
        .collect()
}

fn artists_of(planned: &Planned) -> Vec<i64> {
    let other = match &planned.action {
        Action::Move { to_album, .. } => Some(to_album.artist_id),
        Action::Drop { kept, .. } => Some(kept.album.artist_id),
        Action::Replace { replaced, .. } => Some(replaced.album.artist_id),
        Action::SetAside { .. } | Action::Stay { .. } | Action::Wait { .. } => None,
    };
    std::iter::once(planned.recorded.album.artist_id)
        .chain(other)
        .collect()
}
