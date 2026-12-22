//! The boot re-file: a grabbed episode file recorded on another episode than
//! the one its release's title names moves onto that episode.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;

use cider_core::{EpisodeFile, EpisodeIndex, MediaType, QualityTier, Series};
use cider_mediaserver::LibraryNotifier;
use cider_storage::{EpisodeRefile, GrabbedEpisodeFile, SeriesFilter, Storage};

use crate::fs::{self, FileOpError, Move, PendingReplacement};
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
    let pending = match fs::stage_moves(plan.roots.clone(), staging.moves).await {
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
    if let Err(err) = fs::commit_replacements(pending).await {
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
    if let Err(err) = fs::discard_replacements(pending).await {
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
        fs::delete_second_name(plan.roots.clone(), name.to_path_buf(), kept.to_path_buf()).await;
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use cider_core::{
        Episode, GrabStatus, GrabTargetKind, MediaType, ProfileLanguage, QualityProfile,
        QualityTier, SeriesStatus, TvdbId,
    };
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        ActivitySubject, AutoUnmonitorReason, GrabTarget, GrabbedBy, NewEpisode, NewEpisodeFile,
        NewGrab, NewQualityProfile, NewRootFolder, NewSeason, NewSeries, Storage,
    };
    use tempfile::TempDir;

    use super::{RefileSummary, run};
    use crate::AdoptionLock;
    use crate::naming::episode_destination_path;

    const SERIES: &str = "Great Greek Myths";

    // TMDB's season 1 of Great Greek Myths.
    const TITLES: [&str; 20] = [
        "Zeus and the Conquest of Power",
        "Zeus in Love",
        "Prometheus, The Rebel of Olympus",
        "Hades, A Reluctant King",
        "Athena, Armed Wisdom",
        "Apollo, Shadow and Light",
        "Aphrodite, Dictated by Desire",
        "Dionysus, An Outsider in the City",
        "Hermes, The Impenetrable Messenger",
        "Tartarus, The Damned of the Earth",
        "Psyche, Beauty and the Beast",
        "Perseus, The Look of Death",
        "Orpheus, A Hymn of Impossible Love",
        "Medea, Murderous Love",
        "Bellerophon, The Man Who Wanted to be a God",
        "Theseus, The Ravages of Oversight",
        "Dedalus and Icarus, A Shattered Dream",
        "Heracles, The Man Who Became a God",
        "Oedipus, The Riddle Solver",
        "Antigone, The Woman Who Said No",
    ];

    // ROKU's titles of its S01E01-E13, which production imported by number.
    const ROKU: [&str; 13] = [
        "Zeus.and.the.Conquest.of.Power",
        "Zeus.in.Love",
        "Hades.A.Reluctant.King",
        "Orpheus.A.Hymn.of.Impossible.Love",
        "Theseus.The.Ravages.of.Oversight",
        "Prometheus.The.Rebel.of.Olympus",
        "Apollo.Shadow.and.Light",
        "Dionysus.An.Outsider.in.the.City",
        "Dedalus.and.Icarus.A.Shattered.Dream",
        "Athena.Armed.Wisdom",
        "Aphrodite.Dictated.by.Desire",
        "Hermes.The.Impenetrable.Messenger",
        "Psyche.Beauty.and.the.Beast",
    ];

    // The episode each ROKU number's content is, by its title: one cycle
    // (3, 4, 13, 11, 7, 6) and two chains (12, 9, 17 and 10, 5, 16).
    const TITLED: [(u16, u16); 13] = [
        (1, 1),
        (2, 2),
        (3, 4),
        (4, 13),
        (5, 16),
        (6, 3),
        (7, 6),
        (8, 8),
        (9, 17),
        (10, 5),
        (11, 7),
        (12, 9),
        (13, 11),
    ];

    struct Library {
        _dir: TempDir,
        root: PathBuf,
        episodes: Vec<Episode>,
    }

    impl Library {
        // The scheme's name of season 1 episode `number`.
        fn name_of(&self, number: u16) -> PathBuf {
            episode_destination_path(
                &self.root,
                SERIES,
                1,
                &[number],
                Some(TITLES[usize::from(number) - 1]),
                QualityTier::WebDl1080p,
                "mkv",
            )
        }

        fn episode(&self, number: u16) -> i64 {
            self.episodes
                .iter()
                .find(|episode| episode.number == number)
                .expect("episode")
                .id
        }
    }

    fn roku(number: u16) -> String {
        format!(
            "Great.Greek.Myths.2015.S01E{number:02}.{}.1080p.ROKU.WEB-DL.AAC2.0.H.264",
            ROKU[usize::from(number) - 1]
        )
    }

    fn roku_imported_by_number() -> Vec<(u16, String)> {
        (1..=13).map(|number| (number, roku(number))).collect()
    }

    // Each file's own bytes, of its own length.
    fn content(number: u16) -> Vec<u8> {
        format!("content of S01E{number:02} ")
            .repeat(usize::from(number))
            .into_bytes()
    }

    fn read(path: &Path) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }

    // Season 1 of the series, and for each `(number, release)` a file of
    // `content(number)` recorded on that episode under its scheme name,
    // landed by a grab of `release`.
    async fn seed(storage: &Storage, files: &[(u16, String)]) -> Library {
        let dir = TempDir::new().expect("library");
        let root = dir.path().to_path_buf();
        let root_row = storage
            .root_folders()
            .create(&NewRootFolder {
                path: root.display().to_string(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "HD".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: TvdbId::try_from(318_970_i64).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: SERIES.to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2015),
                status: SeriesStatus::Ended,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root_row.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let mut episodes = Vec::new();
        for (number, title) in (1..).zip(TITLES) {
            episodes.push(
                storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id: series.id,
                        season_id: season.id,
                        number,
                        absolute_number: None,
                        title: Some(title.to_owned()),
                        aired_at: Some(at(1_000)),
                        monitored: true,
                    })
                    .await
                    .expect("episode"),
            );
        }
        let library = Library {
            _dir: dir,
            root,
            episodes,
        };
        for (number, release) in files {
            record_grabbed_file(storage, &library, series.id, *number, release).await;
        }
        library
    }

    async fn record_grabbed_file(
        storage: &Storage,
        library: &Library,
        series_id: i64,
        number: u16,
        release: &str,
    ) {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                release_id: format!("rid-{release}"),
                title: release.to_owned(),
                indexer: None,
                download_client: 1,
                external_id: Some(format!("hash-{number}")),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                by: GrabbedBy::Cider,
                status: GrabStatus::Imported,
                grabbed_at: 2_000,
            })
            .await
            .expect("grab");
        let path = library.name_of(number);
        std::fs::create_dir_all(path.parent().expect("season folder")).expect("mkdir");
        std::fs::write(&path, content(number)).expect("write");
        let file = storage
            .episode_files()
            .create(&NewEpisodeFile {
                path: path.display().to_string(),
                size_bytes: u64::try_from(content(number).len()).expect("size"),
                quality: Some(QualityTier::WebDl1080p),
                parsed: None,
                imported_at: at(3_000),
                grab_id: Some(grab.id),
            })
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[library.episode(number)])
            .await
            .expect("attach");
    }

    async fn refile(storage: &Storage) -> RefileSummary {
        run(storage, &[], &AdoptionLock::default(), at(9_000)).await
    }

    async fn recorded(storage: &Storage, library: &Library, number: u16) -> Vec<String> {
        storage
            .episode_files()
            .for_episode(library.episode(number))
            .await
            .expect("files")
            .into_iter()
            .map(|file| file.path)
            .collect()
    }

    // Every name in the season folder, staging leftovers included.
    fn season_folder(library: &Library) -> BTreeSet<String> {
        std::fs::read_dir(library.name_of(1).parent().expect("season folder"))
            .expect("read season folder")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn summary(moved: usize, refused: usize) -> RefileSummary {
        RefileSummary {
            moved,
            refused,
            skipped: 0,
        }
    }

    async fn assert_titled(storage: &Storage, library: &Library) {
        for (number, titled) in TITLED {
            assert_eq!(
                Some(content(number)),
                read(&library.name_of(titled)),
                "ROKU S01E{number:02}'s content is under E{titled:02}'s name",
            );
            assert_eq!(
                vec![library.name_of(titled).display().to_string()],
                recorded(storage, library, titled).await,
                "E{titled:02} records its one file",
            );
        }
    }

    #[tokio::test]
    async fn the_great_greek_myths_cycle_and_chains_land_each_file_on_its_titled_episode() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = seed(&storage, &roku_imported_by_number()).await;
        let tartarus_id = library.episode(10);
        storage
            .activity_events()
            .auto_unmonitor(
                ActivitySubject::Episode(tartarus_id),
                AutoUnmonitorReason::CutoffReached,
                at(4_000),
            )
            .await
            .expect("auto-unmonitor E10");

        assert_eq!(summary(10, 0), refile(&storage).await, "ten files move");

        assert_titled(&storage, &library).await;
        for emptied in [10, 12] {
            assert!(
                read(&library.name_of(emptied)).is_none(),
                "E{emptied:02}'s old name is gone"
            );
            assert!(
                recorded(&storage, &library, emptied).await.is_empty(),
                "E{emptied:02} is left for its own release",
            );
        }
        assert_eq!(
            13,
            season_folder(&library).len(),
            "thirteen files and no staging leftover"
        );
        let tartarus = storage
            .episodes()
            .by_id(tartarus_id)
            .await
            .expect("E10")
            .expect("present");
        assert!(
            tartarus.monitored,
            "E10, which cider unmonitored, is monitored again once it has no file",
        );
        let moved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_event WHERE kind = 'copy_settled' AND reason = 'moved'",
        )
        .fetch_one(storage.pool().read())
        .await
        .expect("events");
        assert_eq!(10, moved, "one moved event per file, on its new episode");
        let hades = storage
            .episode_history()
            .by_episode(library.episode(4))
            .await
            .expect("history");
        assert!(
            hades
                .iter()
                .any(|row| row.kind == cider_core::EpisodeHistoryKind::Imported
                    && row.created_at == at(9_000)),
            "E04 records the file it took: {hades:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_second_run_moves_nothing() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = seed(&storage, &roku_imported_by_number()).await;
        refile(&storage).await;

        assert_eq!(summary(0, 0), refile(&storage).await);

        assert_titled(&storage, &library).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_record_leaves_no_new_name() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = seed(&storage, &roku_imported_by_number()).await;
        let before = season_folder(&library);
        sqlx::query(
            "CREATE TRIGGER refuse_relink BEFORE UPDATE ON episode_file_episodes \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("trigger");

        assert_eq!(summary(0, 10), refile(&storage).await);

        assert_eq!(
            before,
            season_folder(&library),
            "no new name and no staged copy"
        );
        for number in 1..=13 {
            assert_eq!(
                Some(content(number)),
                read(&library.name_of(number)),
                "E{number:02} keeps its file",
            );
            assert_eq!(
                vec![library.name_of(number).display().to_string()],
                recorded(&storage, &library, number).await,
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn a_name_a_stopped_pass_linked_is_finished() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = seed(&storage, &roku_imported_by_number()).await;
        std::fs::hard_link(library.name_of(5), library.name_of(16)).expect("pre-placed E16");

        assert_eq!(summary(10, 0), refile(&storage).await);

        assert_titled(&storage, &library).await;
        storage.close().await;
    }

    #[tokio::test]
    async fn a_recorded_size_disagreeing_with_disk_refuses_the_series() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = seed(&storage, &roku_imported_by_number()).await;
        sqlx::query("UPDATE episode_files SET size_bytes = size_bytes + 1 WHERE path = ?1")
            .bind(library.name_of(1).display().to_string())
            .execute(storage.pool().write())
            .await
            .expect("size");
        let before = season_folder(&library);

        assert_eq!(summary(0, 10), refile(&storage).await);

        assert_eq!(before, season_folder(&library));
        for number in 1..=13 {
            assert_eq!(Some(content(number)), read(&library.name_of(number)));
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_keeping_a_file_that_does_not_move_is_left_alone() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = seed(&storage, &roku_imported_by_number()).await;
        let adopted = library
            .root
            .join(SERIES)
            .join("Season 01")
            .join("E16 adopted.mkv");
        std::fs::write(&adopted, b"adopted by the scan").expect("write");
        let file = storage
            .episode_files()
            .create(&NewEpisodeFile {
                path: adopted.display().to_string(),
                size_bytes: 19,
                quality: Some(QualityTier::WebDl1080p),
                parsed: None,
                imported_at: at(3_000),
                grab_id: None,
            })
            .await
            .expect("adopted file");
        storage
            .episode_files()
            .attach(file.id, &[library.episode(16)])
            .await
            .expect("attach");

        assert_eq!(
            summary(8, 2),
            refile(&storage).await,
            "Theseus cannot take E16, so Athena cannot take E05",
        );

        for stays in [5, 10] {
            assert_eq!(
                Some(content(stays)),
                read(&library.name_of(stays)),
                "E{stays:02} keeps its file",
            );
        }
        for (number, titled) in TITLED
            .into_iter()
            .filter(|(number, _)| ![5, 10].contains(number))
        {
            assert_eq!(Some(content(number)), read(&library.name_of(titled)));
        }
        assert_eq!(
            vec![adopted.display().to_string()],
            recorded(&storage, &library, 16).await
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn pack_and_untitled_grab_files_stay() {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = seed(
            &storage,
            &[
                (
                    1,
                    "Great.Greek.Myths.2015.S01.1080p.ROKU.WEB-DL.AAC2.0.H.264".to_owned(),
                ),
                (
                    2,
                    "Great.Greek.Myths.2015.S01E03.1080p.ROKU.WEB-DL.AAC2.0.H.264".to_owned(),
                ),
            ],
        )
        .await;

        assert_eq!(summary(0, 0), refile(&storage).await);

        for number in [1, 2] {
            assert_eq!(Some(content(number)), read(&library.name_of(number)));
            assert_eq!(
                vec![library.name_of(number).display().to_string()],
                recorded(&storage, &library, number).await,
            );
        }
        storage.close().await;
    }
}
