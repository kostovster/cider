use axum::http::StatusCode;
use jiff::Timestamp;

use cider_api::AdoptionOutcome;
use cider_core::{EpisodeFile, MovieFile, QualityTier};
use cider_import::{HeldFileKept, ImportOutcome, TvImportOutcome};

use crate::library_scan_pipeline::tests::{refusal_of, refused};

use super::{movie_answer, series_answer};

const ADOPTED_FILE: &str = "/library/Title/File.mkv";
const KEPT_FILE: &str = "/library/Title/Kept.mkv";

fn movie_file() -> MovieFile {
    MovieFile {
        id: 1,
        movie_id: 1,
        path: ADOPTED_FILE.to_owned(),
        size_bytes: 1,
        quality: QualityTier::Unknown,
        added_at: Timestamp::UNIX_EPOCH,
        grab_id: None,
    }
}

#[test]
fn each_movie_import_outcome_answers_its_adoption() {
    let rows = [
        (
            "imported",
            ImportOutcome::Imported { file: movie_file() },
            Ok(AdoptionOutcome::Recorded),
        ),
        (
            "upgraded",
            ImportOutcome::Upgraded {
                file: movie_file(),
                previous_quality: QualityTier::Unknown,
            },
            Ok(AdoptionOutcome::Recorded),
        ),
        (
            "already recorded",
            ImportOutcome::SkippedIdentical {
                path: ADOPTED_FILE.to_owned(),
            },
            Ok(AdoptionOutcome::Recorded),
        ),
        (
            "deleted as a copy",
            ImportOutcome::RemovedAsCopy {
                source: ADOPTED_FILE.to_owned(),
                kept: KEPT_FILE.to_owned(),
            },
            Ok(AdoptionOutcome::Recorded),
        ),
        (
            "recorded for another movie",
            ImportOutcome::Conflict {
                source: ADOPTED_FILE.to_owned(),
                destination: ADOPTED_FILE.to_owned(),
            },
            Err(refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the file in the folder is already recorded for another movie",
            )),
        ),
        (
            "a copy left unsettled",
            ImportOutcome::Unsettled {
                source: ADOPTED_FILE.to_owned(),
            },
            Err(refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the file in the folder is a copy of the movie's file that could not be \
                     deleted or take its place",
            )),
        ),
    ];

    let (expected, answers): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .map(|(row, outcome, answer)| {
            let answered = movie_answer(&outcome);
            ((row, answer), (row, answered.map_err(refusal_of)))
        })
        .unzip();

    assert_eq!(
        expected, answers,
        "each movie adopt outcome answers the review Adopt as it always has",
    );
}

fn episode_file() -> EpisodeFile {
    EpisodeFile {
        id: 1,
        path: ADOPTED_FILE.to_owned(),
        size_bytes: 1,
        quality: None,
        parsed: None,
        imported_at: Timestamp::UNIX_EPOCH,
        grab_id: None,
    }
}

fn episodes_landing() -> [(&'static str, TvImportOutcome); 4] {
    [
        (
            "imported",
            TvImportOutcome::Imported {
                file: episode_file(),
                episode_ids: vec![1],
            },
        ),
        (
            "upgraded",
            TvImportOutcome::Upgraded {
                file: episode_file(),
                episode_ids: vec![1],
                previous_quality: None,
            },
        ),
        (
            "already recorded",
            TvImportOutcome::SkippedIdentical {
                path: ADOPTED_FILE.to_owned(),
            },
        ),
        (
            "deleted as a copy",
            TvImportOutcome::RemovedAsCopy {
                source: ADOPTED_FILE.to_owned(),
                kept: KEPT_FILE.to_owned(),
            },
        ),
    ]
}

fn episodes_placing_nothing() -> [(&'static str, TvImportOutcome); 6] {
    [
        (
            "matching no episode",
            TvImportOutcome::NoEpisodeMatch {
                tag: "S09E09".to_owned(),
                source: ADOPTED_FILE.to_owned(),
            },
        ),
        (
            "matching no series",
            TvImportOutcome::NoSeriesMatch {
                release: ADOPTED_FILE.to_owned(),
            },
        ),
        (
            "naming no episode",
            TvImportOutcome::NoEpisodeInRelease {
                release: ADOPTED_FILE.to_owned(),
            },
        ),
        (
            "not wanted",
            TvImportOutcome::NotWanted {
                series_id: 1,
                tag: "S01E01".to_owned(),
                source: ADOPTED_FILE.to_owned(),
            },
        ),
        (
            "no upgrade",
            TvImportOutcome::NotAnUpgrade {
                source: ADOPTED_FILE.to_owned(),
                reason: HeldFileKept::CutoffSatisfied {
                    existing: QualityTier::Unknown,
                    cutoff: QualityTier::Unknown,
                },
            },
        ),
        (
            "a path that is not UTF-8",
            TvImportOutcome::SkippedNonUtf8Path {
                path: ADOPTED_FILE.to_owned(),
            },
        ),
    ]
}

fn episode_conflict() -> TvImportOutcome {
    TvImportOutcome::Conflict {
        source: ADOPTED_FILE.to_owned(),
        destination: ADOPTED_FILE.to_owned(),
    }
}

fn episode_unsettled() -> TvImportOutcome {
    TvImportOutcome::Unsettled {
        source: ADOPTED_FILE.to_owned(),
    }
}

#[test]
fn each_series_outcome_set_answers_its_adoption() {
    let no_episode = || {
        Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no file in the folder matched an episode of the chosen series",
        ))
    };
    let another_episode = || {
        Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "every file in the folder is already recorded for another episode",
        ))
    };
    let unsettled = || {
        Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no file in the folder could be recorded: each is a copy of an episode's file \
                 that could not be deleted or take its place",
        ))
    };
    let [(_, imported), _, _, (_, removed)] = episodes_landing();
    let [(_, matching_none), ..] = episodes_placing_nothing();
    let alone = episodes_landing()
        .into_iter()
        .map(|(row, outcome)| (row, vec![outcome], Ok(AdoptionOutcome::Recorded)))
        .chain(
            episodes_placing_nothing()
                .into_iter()
                .map(|(row, outcome)| (row, vec![outcome], no_episode())),
        );
    let rows = alone.chain([
        ("no file", Vec::new(), no_episode()),
        ("one conflict", vec![episode_conflict()], another_episode()),
        (
            "every file a conflict",
            vec![episode_conflict(), episode_conflict()],
            another_episode(),
        ),
        (
            "a conflict beside an import",
            vec![episode_conflict(), imported],
            Ok(AdoptionOutcome::Recorded),
        ),
        (
            "a copy left unsettled",
            vec![episode_unsettled()],
            unsettled(),
        ),
        (
            "a conflict beside a copy left unsettled",
            vec![episode_conflict(), episode_unsettled()],
            unsettled(),
        ),
        (
            "a copy left unsettled beside a copy deleted",
            vec![episode_unsettled(), removed],
            Ok(AdoptionOutcome::Recorded),
        ),
        (
            "a conflict beside a file matching no episode",
            vec![episode_conflict(), matching_none],
            no_episode(),
        ),
    ]);

    let (expected, answers): (Vec<_>, Vec<_>) = rows
        .map(|(row, outcomes, answer)| {
            let answered = series_answer(&outcomes);
            ((row, answer), (row, answered.map_err(refusal_of)))
        })
        .unzip();

    assert_eq!(
        expected, answers,
        "each set of episode adopt outcomes answers the review Adopt as it always has",
    );
}
