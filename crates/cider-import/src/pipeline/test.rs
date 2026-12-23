use std::collections::BTreeSet;
use std::path::Path;

use cider_core::{MediaType, MovieFile, ProfileLanguage, QualityProfile, QualityTier, Resolution};
use cider_events::{BusConfig, EventBus};
use cider_storage::NewMovieHistory;
use cider_storage::test_util::{TestStorage, at, storage};

use super::{
    AtPath, ImplausibleBitrate, ImportOutcome, ImportPipeline, Landing, MovieTitleKey,
    NewMovieFile, best_title_year_match, choose_feature_file, import_detail, min_bytes_per_minute,
    runtime_plausibility, year_filter,
};
use crate::AdoptionLock;
use crate::landing::Paths;
use crate::weigh::Supersession;

use crate::fs::is_same_file;

#[test]
fn an_outcome_names_the_movie_it_landed_a_file_for() {
    let file = MovieFile {
        id: 1,
        movie_id: 7,
        path: "/movies/Heat (1995)/Heat (1995).mkv".to_owned(),
        size_bytes: 1,
        quality: QualityTier::BluRay1080p,
        added_at: at(1),
        grab_id: None,
    };
    let path = || "/dl/Heat.1995.1080p.mkv".to_owned();
    let outcomes = [
        ImportOutcome::Imported { file: file.clone() },
        ImportOutcome::Upgraded {
            file,
            previous_quality: QualityTier::WebDl720p,
        },
        ImportOutcome::SkippedIdentical { path: path() },
        ImportOutcome::Conflict {
            source: path(),
            destination: path(),
        },
        ImportOutcome::RemovedAsCopy {
            source: path(),
            kept: path(),
        },
        ImportOutcome::Unsettled { source: path() },
    ];
    assert_eq!(
        vec![Some(7), Some(7), None, None, None, None],
        outcomes
            .iter()
            .map(ImportOutcome::landed_movie_id)
            .collect::<Vec<_>>(),
        "an imported or upgraded file names its movie; every other outcome none",
    );
}

#[test]
fn a_short_file_claiming_1080p_fails_the_runtime_plausibility_gate() {
    // The incident file: 418 MB standing in for a 173-minute film.
    let actual = runtime_plausibility(418_000_000, Some(173), Some(Resolution::R1080p));
    assert_eq!(
        Err(ImplausibleBitrate {
            actual_bytes_per_minute: 2_416_184,
            minimum_bytes_per_minute: 4_000_000,
        }),
        actual
    );
}

#[test]
fn every_resolution_rung_reports_its_own_floor() {
    // The 2160p and 720p arms had no direct coverage, so a wrong floor on
    // either would only surface as a rejected (or admitted) real import.
    assert_eq!(
        Some(8_000_000),
        min_bytes_per_minute(Some(Resolution::R2160p))
    );
    assert_eq!(
        Some(4_000_000),
        min_bytes_per_minute(Some(Resolution::R1080p))
    );
    assert_eq!(
        Some(2_000_000),
        min_bytes_per_minute(Some(Resolution::R720p))
    );
    assert_eq!(None, min_bytes_per_minute(Some(Resolution::R576p)));
    assert_eq!(None, min_bytes_per_minute(Some(Resolution::R480p)));
    assert_eq!(None, min_bytes_per_minute(None));
}

#[test]
fn the_2160p_and_720p_rungs_gate_on_their_own_floors() {
    // A 100-minute 2160p claim at 5 MB/min: implausible for UHD, and well
    // clear of the 720p floor the same file would be judged by.
    assert_eq!(
        Err(ImplausibleBitrate {
            actual_bytes_per_minute: 5_000_000,
            minimum_bytes_per_minute: 8_000_000,
        }),
        runtime_plausibility(500_000_000, Some(100), Some(Resolution::R2160p))
    );
    assert_eq!(
        Ok(()),
        runtime_plausibility(500_000_000, Some(100), Some(Resolution::R720p))
    );
    // A 100-minute 720p claim at 1 MB/min is below even the lowest floor.
    assert_eq!(
        Err(ImplausibleBitrate {
            actual_bytes_per_minute: 1_000_000,
            minimum_bytes_per_minute: 2_000_000,
        }),
        runtime_plausibility(100_000_000, Some(100), Some(Resolution::R720p))
    );
}

#[test]
fn a_real_feature_clears_the_runtime_plausibility_gate() {
    // A 173-minute 1080p feature at a modest 12 MB/min.
    assert_eq!(
        Ok(()),
        runtime_plausibility(2_076_000_000, Some(173), Some(Resolution::R1080p))
    );
}

#[test]
fn the_runtime_gate_passes_what_it_cannot_judge() {
    assert_eq!(
        Ok(()),
        runtime_plausibility(1, None, Some(Resolution::R1080p))
    );
    assert_eq!(
        Ok(()),
        runtime_plausibility(1, Some(0), Some(Resolution::R1080p))
    );
    assert_eq!(Ok(()), runtime_plausibility(1, Some(173), None));
    assert_eq!(
        Ok(()),
        runtime_plausibility(1, Some(173), Some(Resolution::R480p))
    );
}

#[tokio::test]
async fn the_feature_is_the_largest_file_not_the_alphabetically_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    let extra = dir.path().join("A.Bonus.mkv");
    let feature = dir.path().join("Z.Feature.mkv");
    std::fs::write(&extra, vec![0_u8; 1_024]).expect("write extra");
    std::fs::write(&feature, vec![0_u8; 8_192]).expect("write feature");

    let chosen = choose_feature_file(vec![extra, feature.clone()], dir.path())
        .await
        .expect("a feature is chosen");
    assert_eq!(feature, chosen.feature);
    assert_eq!(vec!["A.Bonus.mkv".to_owned()], chosen.passed_over);
}

#[tokio::test]
async fn the_passed_over_parts_reach_the_import_history_detail() {
    // A multi-part rip imports one half and abandons the other; without the
    // names in the history the operator sees a clean import and half a film.
    let dir = tempfile::tempdir().expect("tempdir");
    let cd1 = dir.path().join("Film.CD1.avi");
    let cd2 = dir.path().join("Film.CD2.avi");
    std::fs::write(&cd1, vec![0_u8; 2_048]).expect("write cd1");
    std::fs::write(&cd2, vec![0_u8; 1_024]).expect("write cd2");

    let chosen = choose_feature_file(vec![cd1.clone(), cd2], dir.path())
        .await
        .expect("a feature is chosen");
    let detail = import_detail(std::path::Path::new("/lib/Film.avi"), &chosen.passed_over);
    assert_eq!("/lib/Film.avi; passed over: Film.CD2.avi", detail);
}

#[test]
fn a_passed_over_name_is_capped() {
    // The names come from inside a torrent, so their length is the
    // uploader's choice, not cider's.
    let long = format!("{}.mkv", "x".repeat(400));
    let detail = import_detail(std::path::Path::new("/lib/Film.mkv"), &[long]);
    assert!(detail.contains('…'), "truncation is visible: {detail}");
    assert!(detail.chars().count() < 200, "the row stays bounded");
}

#[test]
fn a_long_passed_over_list_is_summarised() {
    let names: Vec<String> = (0..11).map(|n| format!("part{n}.mkv")).collect();
    let detail = import_detail(std::path::Path::new("/lib/Film.mkv"), &names);
    assert!(
        detail.ends_with("(+3 more)"),
        "expected a bounded summary, got {detail}"
    );
}

#[tokio::test]
async fn an_empty_download_reports_no_media_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let err = choose_feature_file(Vec::new(), dir.path())
        .await
        .expect_err("an empty download has no feature");
    assert!(matches!(err, super::ImportError::NoMediaFile { .. }));
}

fn profile(upgrade_allowed: bool) -> QualityProfile {
    QualityProfile {
        name: "HD".to_owned(),
        media_type: MediaType::Movies,
        allowed: BTreeSet::from([
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl720p,
        ]),
        preferred_order: vec![
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
        ],
        upgrade_allowed,
        cutoff: QualityTier::BluRay1080p,
        language: ProfileLanguage::Any,
    }
}

fn movie(id: i64, title: &str, year: Option<u16>) -> MovieTitleKey {
    MovieTitleKey {
        id,
        title: title.to_owned(),
        year,
    }
}

// A scene release names extra words after the library title, so the parsed release title is a SUPERSET of the library title.
#[test]
fn library_title_contained_in_release_title_with_matching_year_matches() {
    let library = vec![movie(23, "Nosferatu", Some(1922))];
    let matched = best_title_year_match(library, "Nosferatu A Symphony of Horror", Some(1922))
        .expect("the contained library title matches");
    assert_eq!(23, matched.id);
}

#[test]
fn contained_match_requires_the_year_to_agree() {
    let library = vec![movie(23, "Nosferatu", Some(1922))];
    assert!(
        best_title_year_match(library, "Nosferatu the Vampyre", Some(1979)).is_none(),
        "a different year must not match on the title prefix",
    );
}

#[test]
fn contained_match_is_whole_word_and_prefers_the_longest_title() {
    // "Up" (2009) must not match the release "Wake Up Dead Man 2009" — well,
    // it WOULD as a word run, so the guard here is the longest-title pick:
    // both "Up" and "Wake Up Dead Man" are contained, the specific one wins.
    let library = vec![
        movie(1, "Up", Some(2009)),
        movie(2, "Wake Up Dead Man", Some(2009)),
    ];
    let matched = best_title_year_match(library, "Wake Up Dead Man", Some(2009)).expect("match");
    assert_eq!(2, matched.id, "the most specific contained title wins");

    // A one-word library title is not matched inside a longer word.
    let library = vec![movie(3, "Her", Some(2013))];
    assert!(
        best_title_year_match(library, "Gather 2013", Some(2013)).is_none(),
        "'Her' must not match inside the word 'Gather'",
    );
}

#[test]
fn punctuated_library_title_is_contained_in_a_scene_release_title() {
    let library = vec![movie(1, "Dune: Part Three", Some(2026))];
    let matched = best_title_year_match(library, "Dune Part Three Extended Cut", Some(2026))
        .expect("the punctuated library title matches its scene release");
    assert_eq!(1, matched.id);
}

// A comma is dropped and `&` spells out, so `The Good, the Bad & the Ugly` is contained in the scene release title `The Good the Bad and the Ugly …`.
#[test]
fn comma_and_ampersand_library_title_is_contained_in_a_scene_release_title() {
    let library = vec![movie(1, "The Good, the Bad & the Ugly", Some(1966))];
    let matched = best_title_year_match(
        library,
        "The Good the Bad and the Ugly 1966 Remastered",
        Some(1966),
    )
    .expect("the punctuated library title matches its scene release");
    assert_eq!(1, matched.id);
}

#[test]
fn exact_match_wins_over_contained() {
    let library = vec![
        movie(1, "Nosferatu the Beast", Some(1922)),
        movie(2, "Nosferatu", Some(1922)),
    ];
    let matched = best_title_year_match(library, "Nosferatu", Some(1922)).expect("exact");
    assert_eq!(2, matched.id, "the exact title beats the contained one");
}

// With a parsed year the candidate set is year-narrowed and NOT title-validated, so a lone same-year film that fails the exact/contained gate must not match.
#[test]
fn single_candidate_fallback_only_without_a_year() {
    let no_year = vec![movie(9, "The Northman", None)];
    let matched = best_title_year_match(no_year, "The Northman", None).expect("no-year single");
    assert_eq!(9, matched.id);

    let with_year = vec![movie(9, "The Northman", Some(2022))];
    assert!(
        best_title_year_match(with_year, "Some Other Film", Some(2022)).is_none(),
        "a year-narrowed lone candidate is not a blind match",
    );
}

// A release whose title folds to nothing carries no evidence, so it must claim nothing — not even the sole row of a one-movie library.
#[test]
fn empty_title_does_not_blind_match_a_one_movie_library() {
    let library = vec![movie(1, "The Northman", None)];
    assert!(
        best_title_year_match(library, "", None).is_none(),
        "an empty extracted title must not claim the lone library movie",
    );
}

// The stricter per-row rule is the intended semantics; refusal by accidental over-matching was not a safety property.
#[test]
fn a_generic_release_title_resolves_only_the_whole_word_containing_row() {
    let library = vec![
        movie(1, "Wake Up Dead Man", None),
        movie(2, "The Batman", None),
    ];
    let matched = best_title_year_match(library, "Man", None)
        .expect("whole-word containment leaves exactly one row");
    assert_eq!(1, matched.id, "'Man' is a word in one title, not the other");
}

// Resolving that by row order would import into whichever title sorted first — the exact arm refuses, like every other rule.
#[test]
fn titles_colliding_only_under_the_fold_are_refused_not_ordered() {
    let library = vec![movie(1, "Up", Some(2009)), movie(2, "Up!", Some(2009))];
    assert!(
        best_title_year_match(library, "Up", Some(2009)).is_none(),
        "two titles folding equal are ambiguous, not a first-row win",
    );
}

#[test]
fn two_equally_specific_containment_matches_are_refused() {
    let tie = vec![
        movie(1, "Frozen", Some(2015)),
        movie(2, "Fever", Some(2015)),
    ];
    assert!(
        best_title_year_match(tie, "Frozen Fever", Some(2015)).is_none(),
        "two one-word titles tie at the longest contained length",
    );

    let both_contain = vec![
        movie(1, "The Matrix", None),
        movie(2, "Matrix Reloaded", None),
    ];
    assert!(
        best_title_year_match(both_contain, "Matrix", None).is_none(),
        "a bare release title inside two library titles is ambiguous",
    );
}

// Its `title_contains` is a raw `LIKE '%term%'` against the UNfolded stored title, so narrowing that way withheld every punctuated library row from the folded matcher entirely.
#[test]
fn the_storage_narrow_never_keys_on_the_title() {
    assert!(
        year_filter(None).title_contains.is_none(),
        "a no-year release must not narrow by the unfolded stored title",
    );
    let with_year = year_filter(Some(2026));
    assert!(with_year.title_contains.is_none());
    assert_eq!(Some(2026), with_year.year_min);
    assert_eq!(Some(2026), with_year.year_max);
}

#[test]
fn no_year_release_matches_a_punctuated_library_title_among_several() {
    let library = vec![
        movie(1, "Dune: Part Three", None),
        movie(2, "The Northman", None),
    ];
    let matched = best_title_year_match(library, "Dune Part Three", None)
        .expect("the punctuated library title matches its scene release");
    assert_eq!(1, matched.id);
}

// The whole title validation on the year-less leg lives in this matcher, so a one-movie library must refuse a release that has nothing to do with it.
#[test]
fn no_year_release_does_not_blind_match_an_unrelated_one_movie_library() {
    let library = vec![movie(1, "The Northman", None)];
    assert!(
        best_title_year_match(library, "Some Unrelated Film", None).is_none(),
        "a lone candidate is returned only when the release title is inside it",
    );
}

#[test]
fn a_bare_release_title_resolves_the_sole_library_title_containing_it() {
    let library = vec![movie(1, "The Matrix", None)];
    let matched = best_title_year_match(library, "Matrix", None)
        .expect("the sole containing library title matches");
    assert_eq!(1, matched.id);
}

async fn seed_movie(storage: &cider_storage::Storage) -> cider_core::Movie {
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/data/movies".to_owned(),
            media_type: MediaType::Movies,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
            profile: profile(false),
            created_at: at(1),
        })
        .await
        .expect("profile");
    storage
        .movies()
        .create(&cider_storage::NewMovie {
            tmdb_id: cider_core::TmdbId::try_from(550_u32).expect("tmdb"),
            imdb_id: None,
            title: "Fight Club".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(1999),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id: root.id,
            quality_profile_id: profile.id,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: at(1),
        })
        .await
        .expect("movie")
}

// An upgrade reads the file it replaces before the copy, which can take minutes. An operator delete that keeps the file on disk can retire that row meanwhile, freeing its id for the next file recorded.
#[tokio::test]
async fn an_upgrade_leaves_a_replaced_file_whose_row_was_removed_meanwhile() {
    let TestStorage { storage, dir } = storage().await;
    let (events, _dispatcher) =
        EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let movie = seed_movie(&storage).await;
    let folder = dir.path().join("library").join("Fight Club (1999)");
    std::fs::create_dir_all(&folder).expect("movie folder");
    let replaced_path = folder.join("Fight Club (1999) WEBDL-720p.mkv");
    std::fs::write(&replaced_path, b"720p").expect("replaced file");
    let source = dir
        .path()
        .join("download")
        .join("Fight.Club.1999.1080p.mkv");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("download dir");
    std::fs::write(&source, b"1080p").expect("source file");
    let destination = folder.join("Fight Club (1999) WEBDL-1080p.mkv");

    let file = |path: &Path| NewMovieFile {
        movie_id: movie.id,
        path: path.display().to_string(),
        size_bytes: 1,
        quality: QualityTier::WebDl720p,
        added_at: at(2),
        grab_id: None,
    };
    let files = storage.movie_files();
    let replaced = files
        .insert(&file(&replaced_path))
        .await
        .expect("replaced row");
    assert!(
        files
            .delete_recorded(
                replaced.id,
                &replaced.path,
                None,
                &NewMovieHistory {
                    movie_id: movie.id,
                    event: cider_core::MovieHistoryKind::Deleted,
                    detail: None,
                    created_at: at(3),
                },
                None,
            )
            .await
            .expect("operator delete"),
        "the operator deletes the replaced row while the upgrade copies",
    );
    let newcomer = files
        .insert(&file(&folder.join("Fight Club (1999) Extended.mkv")))
        .await
        .expect("newcomer row");
    assert_eq!(replaced.id, newcomer.id, "the freed id is reused");

    ImportPipeline::new(&storage, &events, &[], AdoptionLock::default())
        .land_file(&Landing {
            at: AtPath {
                movie: &movie,
                paths: Paths {
                    source: &source,
                    destination: &destination,
                },
                now: at(4),
            },
            quality: QualityTier::WebDl1080p,
            supersession: Supersession {
                superseded: vec![replaced],
                previous_quality: Some(QualityTier::WebDl720p),
                ..Supersession::beside(Vec::new())
            },
            passed_over: &[],
            grab_id: None,
            monitors_movie: false,
        })
        .await
        .expect("the upgrade lands");

    assert_eq!(
        Some(newcomer.clone()),
        files.by_id(newcomer.id).await.expect("by_id"),
        "the file that took the freed id survives the upgrade",
    );
    assert!(
        replaced_path.exists(),
        "the replaced file the operator kept stays on disk",
    );
    assert!(destination.exists(), "the upgrade landed its file");
    storage.close().await;
}

// This is the cheap discriminator that skips the per-tick re-compare of a completed-but-seeding torrent's hardlinked library copy.
#[tokio::test]
async fn is_same_file_identifies_hardlinks_not_distinct_copies() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let original = dir.path().join("original.mkv");
    std::fs::write(&original, b"shared bytes").expect("write original");

    let link = dir.path().join("link.mkv");
    std::fs::hard_link(&original, &link).expect("hardlink");
    assert!(
        is_same_file(&original, &link).await.expect("stat"),
        "a hardlink shares the inode and is the same file",
    );

    let copy = dir.path().join("copy.mkv");
    std::fs::write(&copy, b"shared bytes").expect("write copy");
    assert!(
        !is_same_file(&original, &copy).await.expect("stat"),
        "a byte-identical but distinct copy is a different inode",
    );

    let missing = dir.path().join("missing.mkv");
    assert!(
        !is_same_file(&original, &missing).await.expect("stat"),
        "a missing path is never the same file",
    );
}
