//! The boot re-file: a grabbed episode file recorded on another episode than
//! the one its release's title names moves onto that episode.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;

use cider_core::{EpisodeFile, EpisodeIndex, MediaType, QualityTier, Series};
use cider_mediaserver::LibraryNotifier;
use cider_storage::{EpisodeRefile, GrabbedEpisodeFile, SeriesFilter, Storage};

use crate::fs::moves::{Move, PendingReplacement};
use crate::fs::{self, FileOpError};
use crate::{AdoptionLock, ImportError, landing, reference};

const REFRESH_SITE: &str = "tv_refile";

/// What one re-file pass did, counted in files, and the series it could not
/// read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RefileSummary {
    /// Files now on the episode their grab's title names.
    pub moved: usize,
    /// Files whose grab's title names another episode that stay where they
    /// were, or whose move stopped after its record.
    pub refused: usize,
    /// Series whose files the pass could not read or plan.
    pub skipped: usize,
}

/// Move each grabbed episode file onto the episode its release's title names.
///
/// The episode is the one the import would read the title as and the name the
/// naming scheme's; every series moves on one turn of `adoptions`, recorded at
/// `at`, whole or not at all, and a second run moves nothing.
pub async fn run(
    storage: &Storage,
    notifiers: &[Arc<dyn LibraryNotifier>],
    adoptions: &AdoptionLock,
    at: Timestamp,
) -> RefileSummary {
    let summary = {
        let _turn = adoptions.turn().await;
        let Plans { plans, skipped } = plan(storage).await;
        log_plans(&plans);
        let mut summary = RefileSummary {
            skipped,
            ..RefileSummary::default()
        };
        for plan in &plans {
            summary.refused += plan.refused.len();
            if !plan.moves.is_empty() {
                let moved = execute(storage, plan, at).await;
                summary.moved += moved;
                summary.refused += plan.moves.len() - moved;
            }
        }
        summary
    };
    tracing::info!(
        moved = summary.moved,
        refused = summary.refused,
        skipped_series = summary.skipped,
        "episode re-file finished",
    );
    if 0 < summary.moved {
        cider_mediaserver::refresh_all(
            notifiers,
            MediaType::Tv,
            cider_mediaserver::DEFAULT_REFRESH_TIMEOUT,
            REFRESH_SITE,
        )
        .await;
    }
    summary
}

struct SeriesPlan {
    series_id: i64,
    roots: Vec<PathBuf>,
    // Every file of the series whose grab's title reads an episode title.
    titled: Vec<EpisodeFile>,
    moves: Vec<PlannedMove>,
    refused: Vec<RefusedMove>,
}

struct Plans {
    plans: Vec<SeriesPlan>,
    skipped: usize,
}

struct Settled {
    moves: Vec<PlannedMove>,
    refused: Vec<RefusedMove>,
}

struct RefusedMove {
    planned: PlannedMove,
    reason: &'static str,
}

struct PlannedMove {
    grabbed: GrabbedEpisodeFile,
    from: Filed,
    to: Filed,
    destination: PathBuf,
}

struct Filed {
    episode_id: i64,
    tag: String,
}

impl PlannedMove {
    const fn file(&self) -> &EpisodeFile {
        &self.grabbed.file
    }

    fn source(&self) -> &Path {
        Path::new(&self.grabbed.file.path)
    }
}

async fn plan(storage: &Storage) -> Plans {
    let series = match storage.series().list(&SeriesFilter::default()).await {
        Ok(series) => series,
        Err(err) => {
            tracing::warn!(error = %err, "episode re-file could not list the series");
            return Plans {
                plans: Vec::new(),
                skipped: 1,
            };
        }
    };
    let mut plans = Vec::new();
    let mut skipped = 0;
    for one in &series {
        match plan_series(storage, one).await {
            Ok(Some(plan)) => plans.push(plan),
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(series_id = one.id, error = %err, "episode re-file skips a series it could not read");
                skipped += 1;
            }
        }
    }
    Plans { plans, skipped }
}

async fn plan_series(
    storage: &Storage,
    series: &Series,
) -> Result<Option<SeriesPlan>, ImportError> {
    let titled: Vec<_> = storage
        .episode_files()
        .grabbed_single_episode_files(series.id)
        .await?
        .into_iter()
        .filter_map(|grabbed| {
            cider_parser::episode_name_of(&grabbed.release_title)
                .filter(|name| name.title().is_some())
                .map(|name| (grabbed, name))
        })
        .collect();
    if titled.is_empty() {
        return Ok(None);
    }
    let numbers = storage.seasons().numbers(series.id).await?;
    let episodes = storage.episodes().by_series(series.id).await?;
    let index = EpisodeIndex::of_series(&numbers, &episodes);
    let season_of = |episode: &cider_core::Episode| numbers.number_of(episode.season_id);
    let root = reference::root_path(storage, series.root_folder_id).await?;
    let mut wanted = Vec::new();
    for (grabbed, name) in &titled {
        let named = name.episodes_in(&index);
        let Some((season, backed)) = episodes
            .iter()
            .find(|episode| episode.id == grabbed.episode_id)
            .and_then(|episode| season_of(episode).map(|season| (season, episode)))
        else {
            continue;
        };
        let (to_season, to_number) = (named.season(), named.episodes());
        if season == to_season && [backed.number] == to_number {
            continue;
        }
        let Some(target) = episodes
            .iter()
            .find(|episode| season_of(episode) == Some(to_season) && [episode.number] == to_number)
        else {
            continue;
        };
        let source = Path::new(&grabbed.file.path);
        let scheme = crate::naming::episode_destination_path(
            &root,
            &series.title,
            to_season,
            to_number,
            target.title.as_deref(),
            grabbed.file.quality.unwrap_or(QualityTier::Unknown),
            &landing::extension_lossy(source),
        );
        let destination = super::series_destination(storage, series, to_season, &scheme).await?;
        wanted.push(PlannedMove {
            grabbed: grabbed.clone(),
            from: Filed {
                episode_id: backed.id,
                tag: cider_core::format_season_episode_tag(season, &[backed.number]),
            },
            to: Filed {
                episode_id: target.id,
                tag: cider_core::format_season_episode_tag(to_season, to_number),
            },
            destination,
        });
    }
    let Settled { moves, refused } = settle_refusals(storage, wanted).await?;
    Ok(Some(SeriesPlan {
        series_id: series.id,
        roots: storage.root_folders().paths_for(MediaType::Tv).await?,
        titled: titled
            .into_iter()
            .map(|(grabbed, _name)| grabbed.file)
            .collect(),
        moves,
        refused,
    }))
}

// A refused move keeps its file on its episode, so a move onto that episode
// is refused in turn, until every remaining move vacates what it takes.
async fn settle_refusals(
    storage: &Storage,
    wanted: Vec<PlannedMove>,
) -> Result<Settled, ImportError> {
    let mut moves = wanted;
    let mut refused = Vec::new();
    loop {
        let moving: BTreeSet<i64> = moves.iter().map(|each| each.file().id).collect();
        let targets: Vec<i64> = moves.iter().map(|each| each.to.episode_id).collect();
        let mut kept = Vec::with_capacity(moves.len());
        let before = refused.len();
        for each in moves {
            match refusal(storage, &each, &moving, &targets).await? {
                Some(reason) => refused.push(RefusedMove {
                    planned: each,
                    reason,
                }),
                None => kept.push(each),
            }
        }
        moves = kept;
        if refused.len() == before {
            return Ok(Settled { moves, refused });
        }
    }
}

async fn refusal(
    storage: &Storage,
    each: &PlannedMove,
    moving: &BTreeSet<i64>,
    targets: &[i64],
) -> Result<Option<&'static str>, ImportError> {
    if 1 < targets
        .iter()
        .filter(|&&target| target == each.to.episode_id)
        .count()
    {
        return Ok(Some("another file's title names the same episode"));
    }
    let kept_on_target = storage
        .episode_files()
        .for_episode(each.to.episode_id)
        .await?
        .into_iter()
        .any(|held| !moving.contains(&held.id));
    if kept_on_target {
        return Ok(Some("the episode keeps a file that is not moving"));
    }
    let name = each.destination.display().to_string();
    let name_taken = match storage.episode_files().by_path(&name).await? {
        Some(holder) => !moving.contains(&holder.id),
        None => landing::recorded_anywhere(storage, &name).await?,
    };
    Ok(name_taken.then_some("another recorded file holds the episode's name"))
}

// Logged before any file is touched, so a pass run without its library still
// reports what it would move.
fn log_plans(plans: &[SeriesPlan]) {
    for plan in plans {
        for each in &plan.moves {
            tracing::info!(
                file_id = each.file().id,
                from = %each.file().path,
                to = %each.destination.display(),
                from_episode = each.from.episode_id,
                from_tag = %each.from.tag,
                to_episode = each.to.episode_id,
                to_tag = %each.to.tag,
                "episode re-file planned: a grabbed file moves onto the episode its release's title names",
            );
        }
        for RefusedMove { planned, reason } in &plan.refused {
            tracing::info!(
                file_id = planned.file().id,
                from = %planned.file().path,
                to = %planned.destination.display(),
                from_tag = %planned.from.tag,
                to_tag = %planned.to.tag,
                reason,
                "episode re-file refused a move",
            );
        }
        if !plan.refused.is_empty() {
            tracing::warn!(
                series_id = plan.series_id,
                refused = plan.refused.len(),
                "episode re-file leaves files of a series on episodes their titles do not name",
            );
        }
    }
    tracing::info!(
        series = plans.iter().filter(|plan| !plan.moves.is_empty()).count(),
        moves = plans.iter().map(|plan| plan.moves.len()).sum::<usize>(),
        refused = plans.iter().map(|plan| plan.refused.len()).sum::<usize>(),
        "episode re-file plan",
    );
}

// The files moved: every move of the plan, or none.
async fn execute(storage: &Storage, plan: &SeriesPlan, at: Timestamp) -> usize {
    if !sizes_agree(
        plan.titled.iter().map(|file| (Path::new(&file.path), file)),
        plan.series_id,
    )
    .await
    {
        return 0;
    }
    let staging = match staging(plan).await {
        Ok(Some(staging)) => staging,
        Ok(None) => {
            tracing::warn!(
                series_id = plan.series_id,
                "episode re-file refused the series: a file it moves or a name it takes changed on disk",
            );
            return 0;
        }
        Err(err) => {
            tracing::warn!(
                series_id = plan.series_id,
                error = %err,
                "episode re-file refused the series: a file it moves or a name it takes could not be read",
            );
            return 0;
        }
    };
    drop_own_subtitles(plan).await;
    let pending = match fs::moves::stage_moves(plan.roots.clone(), staging.moves).await {
        Ok(pending) => pending,
        Err(err) => {
            tracing::warn!(series_id = plan.series_id, error = %err, "episode re-file refused the series: its files could not be placed");
            return 0;
        }
    };
    let refiles: Vec<EpisodeRefile> = plan
        .moves
        .iter()
        .map(|each| EpisodeRefile {
            file: each.file().clone(),
            from_episode_id: each.from.episode_id,
            to_episode_id: each.to.episode_id,
            path: each.destination.display().to_string(),
            release_title: each.grabbed.release_title.clone(),
            grabbed_at: each.grabbed.grabbed_at,
        })
        .collect();
    let recorded = storage.episode_files().refile(&refiles, at).await;
    if !matches!(recorded, Ok(true)) {
        if let Err(err) = recorded {
            tracing::warn!(series_id = plan.series_id, error = %err, "episode re-file refused the series: its record failed");
        } else {
            tracing::warn!(
                series_id = plan.series_id,
                "episode re-file refused the series: a file's row changed since it was read"
            );
        }
        withdraw(plan, pending, &staging.placed).await;
        return 0;
    }
    if let Err(err) = fs::moves::commit_replacements(pending).await {
        tracing::error!(
            series_id = plan.series_id,
            error = %err,
            "episode re-file stopped part way: its moves are recorded but a file did not take its new name; nothing is deleted",
        );
        return 0;
    }
    let moved = plan
        .moves
        .iter()
        .map(|each| (each.destination.as_path(), each.file()));
    if !sizes_agree(moved, plan.series_id).await {
        return 0;
    }
    delete_old_names(plan).await;
    plan.moves.len()
}

// The moved files can trade names, and a name one takes can have been another
// video's before, so a subtitle cider made could end up beside a file it is not
// of, and stay there after a stop once the first file has its new name. What
// follows can still fail: cider makes a text again, a wrong one stays.
async fn drop_own_subtitles(plan: &SeriesPlan) {
    let names = plan
        .moves
        .iter()
        .flat_map(|each| [each.source().to_path_buf(), each.destination.clone()])
        .collect();
    if let Err(err) = fs::own_subtitles::drop_own_subtitles(plan.roots.clone(), names).await {
        tracing::warn!(series_id = plan.series_id, error = %err, "episode re-file leaves a subtitle cider made under a name a file leaves or takes");
    }
}

// Each file's recorded size against the file at `path`; a disagreement is a
// move cider stopped part way, which the operator settles.
async fn sizes_agree<'plan, I>(files: I, series_id: i64) -> bool
where
    I: Iterator<Item = (&'plan Path, &'plan EpisodeFile)>,
{
    for (path, file) in files {
        match landing::file_size(path).await {
            Ok(size) if size == file.size_bytes => {}
            Ok(size) => {
                tracing::error!(
                    series_id,
                    file_id = file.id,
                    path = %path.display(),
                    recorded = file.size_bytes,
                    on_disk = size,
                    "episode re-file refused the series: a file's recorded size disagrees with disk",
                );
                return false;
            }
            Err(err) => {
                tracing::error!(
                    series_id,
                    file_id = file.id,
                    path = %path.display(),
                    recorded = file.size_bytes,
                    error = %err,
                    "episode re-file refused the series: a file's size on disk could not be read",
                );
                return false;
            }
        }
    }
    true
}

struct Staging {
    moves: Vec<Move>,
    // The moves whose new name this pass places, by index into the plan.
    placed: Vec<usize>,
}

// A destination another move vacates is replaced; one already linking the
// moving file is a name a stopped pass placed, finished here; anything else
// on disk, or a moving file gone, refuses the series.
async fn staging(plan: &SeriesPlan) -> Result<Option<Staging>, FileOpError> {
    let vacated: BTreeSet<&Path> = plan.moves.iter().map(PlannedMove::source).collect();
    let mut staging = Staging {
        moves: Vec::new(),
        placed: Vec::new(),
    };
    for (index, each) in plan.moves.iter().enumerate() {
        let Some(source) = fs::identity(each.source()).await? else {
            return Ok(None);
        };
        let place = Move::new(each.file().path.clone().into(), each.destination.clone());
        match fs::identity(&each.destination).await? {
            None => {
                staging.moves.push(place);
                staging.placed.push(index);
            }
            Some(held) if vacated.contains(each.destination.as_path()) => {
                staging.moves.push(place.replacing(held));
            }
            Some(held) if held.same_inode(source) => {}
            Some(_other) => return Ok(None),
        }
    }
    Ok(Some(staging))
}

// A refused record leaves every file where its row says: the staged
// replacements go, and so does each new name this pass placed.
async fn withdraw(plan: &SeriesPlan, pending: Vec<PendingReplacement>, placed: &[usize]) {
    if let Err(err) = fs::moves::discard_replacements(pending).await {
        tracing::warn!(series_id = plan.series_id, error = %err, "episode re-file could not discard a staged copy; the orphan sweep reclaims it");
    }
    for &index in placed {
        let each = &plan.moves[index];
        remove_second_name(plan, &each.destination, each.source()).await;
    }
}

async fn delete_old_names(plan: &SeriesPlan) {
    let taken: BTreeSet<&Path> = plan
        .moves
        .iter()
        .map(|each| each.destination.as_path())
        .collect();
    for each in &plan.moves {
        if !taken.contains(each.source()) {
            remove_second_name(plan, each.source(), &each.destination).await;
        }
    }
}

async fn remove_second_name(plan: &SeriesPlan, name: &Path, kept: &Path) {
    let removed =
        fs::delete::delete_second_name(plan.roots.clone(), name.to_path_buf(), kept.to_path_buf())
            .await;
    if !matches!(removed, Ok(true)) {
        tracing::warn!(
            series_id = plan.series_id,
            name = %name.display(),
            kept = %kept.display(),
            error = ?removed.err().map(|err| err.to_string()),
            "episode re-file leaves a second name of a file it moved",
        );
    }
}

#[cfg(test)]
mod test;
