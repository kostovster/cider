use std::collections::BTreeSet;
use std::path::Path;

use cider_core::{
    Episode, EpisodeFile, MediaType, ProfileLanguage, QualityProfile, QualityTier, Series,
    SeriesAlias, SeriesStatus, TvdbId,
};
use cider_events::{BusConfig, EventBus};
use cider_storage::test_util::{TestStorage, at, storage};
use jiff::Timestamp;

use super::{
    AtPath, Episodes, HeldFileKept, LandRequest, Supersession, TvImportOutcome, TvImportPipeline,
    series_named_by,
};
use crate::AdoptionLock;
use crate::landing::Paths;

// The transaction-scoped writer bypasses `EpisodeHistoryRepo::record`, so it carries that repo's write gate itself — the `error` column exists only on a failure row, and a failure quotes the download client's own words.
async fn seed_episode(storage: &cider_storage::Storage) -> Episode {
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/data/tv".to_owned(),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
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
        .create(&cider_storage::NewSeries {
            tvdb_id: TvdbId::try_from(81_189_i64).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: "Show".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&cider_storage::NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    storage
        .episodes()
        .create(&cider_storage::NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 1,
            absolute_number: None,
            title: Some("Pilot".to_owned()),
            aired_at: None,
            monitored: true,
        })
        .await
        .expect("episode")
}

// An operator delete that keeps the file on disk can retire such a row meanwhile, freeing its id for the next file recorded.
#[tokio::test]
async fn an_upgrade_leaves_a_superseded_file_whose_row_was_removed_meanwhile() {
    let TestStorage { storage, dir } = storage().await;
    let (events, _dispatcher) =
        EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let episode = seed_episode(&storage).await;
    let series = storage
        .series()
        .by_id(episode.series_id)
        .await
        .expect("series read")
        .expect("series");
    let folder = dir.path().join("library").join("Show").join("Season 01");
    std::fs::create_dir_all(&folder).expect("season folder");
    let superseded_path = folder.join("Show - S01E01 - 720p.mkv");
    std::fs::write(&superseded_path, b"720p").expect("superseded file");
    let source = dir.path().join("download").join("Show.S01E01.1080p.mkv");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("download dir");
    std::fs::write(&source, b"1080p").expect("source file");
    let destination = folder.join("Show - S01E01 - 1080p.mkv");

    let file = |path: &Path| cider_storage::NewEpisodeFile {
        path: path.display().to_string(),
        size_bytes: 1,
        quality: None,
        parsed: None,
        imported_at: at(1),
        grab_id: None,
    };
    let files = storage.episode_files();
    let superseded = files
        .create(&file(&superseded_path))
        .await
        .expect("superseded row");
    assert!(
        files
            .delete_recorded(superseded.id, &superseded.path, None, &[], None)
            .await
            .expect("operator delete"),
        "the operator deletes the superseded row while the upgrade copies",
    );
    let newcomer = files
        .create(&file(&dir.path().join("Other - S02E05.mkv")))
        .await
        .expect("newcomer row");
    assert_eq!(superseded.id, newcomer.id, "the freed id is reused");

    TvImportPipeline::new(&storage, &events, &[], AdoptionLock::default())
        .land_file(&LandRequest {
            at: AtPath {
                episodes: Episodes {
                    series: &series,
                    season: 1,
                    numbers: &[1],
                    ids: &[episode.id],
                },
                paths: Paths {
                    source: &source,
                    destination: &destination,
                },
                now: at(3),
            },
            quality: QualityTier::WebDl1080p,
            supersession: &Supersession {
                superseded: vec![superseded.clone()],
                upgraded: BTreeSet::from([episode.id]),
                ..Supersession::beside(Vec::new())
            },
            grab_id: None,
            monitors_landed: false,
        })
        .await
        .expect("the upgrade lands");

    assert_eq!(
        Some(newcomer.clone()),
        files.by_id(newcomer.id).await.expect("by_id"),
        "the file that took the freed id survives the upgrade",
    );
    assert!(
        superseded_path.exists(),
        "the superseded file the operator kept stays on disk",
    );
    assert!(destination.exists(), "the upgrade landed its file");
    storage.close().await;
}

#[test]
fn a_plex_form_name_matches_its_series_by_title_and_bracketed_year() {
    assert_eq!(
        Some("Some Show".to_owned()),
        matched(
            &[monitored_series("Some Show", Some(2024))],
            "Some Show (2024) S01E01 1080p WEB-DL",
        ),
        "a plex-form name with its bracketed year names the series of that year",
    );
}

#[test]
fn plex_stem_matches_a_monitored_series() {
    assert_eq!(
        Some("House of the Dragon".to_owned()),
        matched(
            &[monitored_series("House of the Dragon", Some(2022))],
            "House of the Dragon - S03E04 - Tumbleton",
        ),
        "a plex-form name with a dash before its marker names the series",
    );
}

#[test]
fn punctuated_library_title_matches_its_scene_named_release() {
    // A scene name never carries a colon while the library row keeps `Star
    // Trek: Strange New Worlds`; refusing it would retire the download as
    // unusable and blocklist the release the search grabbed.
    assert_eq!(
        Some("Star Trek: Strange New Worlds".to_owned()),
        matched(
            &[monitored_series(
                "Star Trek: Strange New Worlds",
                Some(2022)
            )],
            "Star.Trek.Strange.New.Worlds.S02E01.1080p.WEB-DL",
        ),
        "the scene name without the colon names the punctuated library title",
    );
}

#[test]
fn comma_and_ampersand_library_title_matches_its_scene_named_release() {
    // A comma is dropped and `&` spells out, so the scene form of `Sex, Love &
    // Goop` is `Sex.Love.and.Goop`.
    assert_eq!(
        Some("Sex, Love & Goop".to_owned()),
        matched(
            &[monitored_series("Sex, Love & Goop", Some(2021))],
            "Sex.Love.and.Goop.S01E01.1080p.WEB-DL",
        ),
        "the scene name spelling out `&` and dropping the comma names the series",
    );
}

#[test]
fn series_titles_colliding_only_under_the_fold_are_refused_not_ordered() {
    // Resolving the tie by candidate order would import episodes into
    // whichever series the library listed first.
    let library = [
        monitored_series("Up", Some(2009)),
        monitored_series("Up!", Some(2009)),
    ];
    assert_eq!(
        None,
        matched(&library, "Up.S01E01.1080p.WEB-DL"),
        "two series folding equal are ambiguous, not a first-row win",
    );
}

#[test]
fn single_monitored_series_does_not_claim_an_unrelated_year_less_release() {
    // `match_series` builds its candidate set from every monitored series
    // with no title narrowing, so the name gate is all that keeps a lone
    // candidate from claiming an unrelated release.
    assert_eq!(
        None,
        matched(
            &[monitored_series("Breaking Bad", Some(2008))],
            "Some.Unrelated.Show.S01E01.1080p.WEB-DL",
        ),
        "an unrelated release must not match the lone monitored series",
    );
}

#[test]
fn the_year_fallback_takes_only_a_series_whose_year_agrees() {
    // A release year one off the first-air year, or against a series with no
    // year on record, still matches; a year decades off names another
    // same-titled series and matches nothing.
    let against = |year, stem| matched(&[monitored_series("Battlestar Galactica", year)], stem);
    assert_eq!(
        [
            Some("Battlestar Galactica".to_owned()),
            Some("Battlestar Galactica".to_owned()),
            None,
        ],
        [
            against(Some(2004), "Battlestar.Galactica.2003.S01E01.720p"),
            against(None, "Battlestar.Galactica.1978.S01E01.720p"),
            against(Some(2004), "Battlestar.Galactica.1978.S01E01.720p"),
        ],
        "a year within one of the first-air year, or against none, matches; one decades off does not",
    );
}

#[test]
fn the_written_year_picks_the_series_of_that_year_among_same_titled_ones() {
    let library = [
        monitored_series("Shogun", Some(1980)),
        monitored_series("Shogun", Some(1981)),
    ];
    assert_eq!(
        [Some(Some(1981)), None],
        [
            "Shogun.1981.S01E01.1080p.WEB-DL",
            "Shogun.S01E01.1080p.WEB-DL",
        ]
        .map(|stem| series_named_by(
            &library,
            &cider_parser::series_name_of(stem),
            cider_parser::series_year_of(stem),
        )
        .map(|series| series.year)),
        "an exact year picks its series; no year leaves the two ambiguous",
    );
}

#[test]
fn a_series_title_owning_a_year_like_word_matches_it() {
    assert_eq!(
        [
            Some("Blade Runner 2099".to_owned()),
            Some("Blade Runner 2099".to_owned()),
            Some("Mystery Science Theater 3000".to_owned()),
            None,
        ],
        [
            (
                "Blade Runner 2099",
                "Blade.Runner.2099.S01E01.1080p.WEB.H264-CAKES"
            ),
            (
                "Blade Runner 2099",
                "Blade.Runner.2099.2026.S01E01.1080p.WEB.H264-CAKES"
            ),
            (
                "Mystery Science Theater 3000",
                "Mystery.Science.Theater.3000.S01E01.480p"
            ),
            (
                "Blade Runner",
                "Blade.Runner.2099.S01E01.1080p.WEB.H264-CAKES"
            ),
        ]
        .map(|(title, stem)| matched(&[monitored_series(title, Some(2026))], stem)),
        "the title keeps its own number, and a series without it is not named",
    );
}

#[test]
fn a_name_its_alias_gives_names_the_series_at_the_aliases_year() {
    let library = [aliased_series(
        "Great Greek Myths",
        Some(2015),
        &[("Great Greek Myths The Iliad", Some(2019))],
    )];
    let named = |stem| matched(&library, stem);
    assert_eq!(
        [
            Some("Great Greek Myths".to_owned()),
            Some("Great Greek Myths".to_owned()),
            Some("Great Greek Myths".to_owned()),
            None,
            None,
            None,
            None,
        ],
        [
            named("Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB"),
            named("Great.Greek.Myths.The.Iliad.S02E01.The.Apple.of.Discord.1080p.WEB"),
            named("Great.Greek.Myths.The.Iliad.2020.S02E01.1080p.WEB"),
            named("Great.Greek.Myths.The.Iliad.2016.S02E01.1080p.WEB"),
            named("Great.Greek.Myths.The.Iliad.2022.S02E01.1080p.WEB"),
            named("Great.Greek.Myths.The.Iliad.Extended.2019.S02E01.1080p.WEB"),
            named("Great.Greek.Myths.The.Odyssey.2020.S03E01.1080p.WEB"),
        ],
        "the alias names the series with or without its year and within one of it; \
             another year, more words or another name is another show",
    );
}

#[test]
fn the_written_year_is_judged_against_the_year_of_the_title_naming_the_release() {
    // An alias and a later series titled alike both name the 2018 and 2019
    // releases within a year; the exact year tells which is which.
    let mut library = [
        aliased_series(
            "Great Greek Myths",
            Some(2015),
            &[("Great Greek Myths The Iliad", Some(2019))],
        ),
        monitored_series("Great Greek Myths The Iliad", Some(2018)),
    ];
    library[1].id = 2;
    assert_eq!(
        [Some(1), Some(2), None],
        [
            "Great.Greek.Myths.The.Iliad.2019.S01E01.1080p.WEB",
            "Great.Greek.Myths.The.Iliad.2018.S01E01.1080p.WEB",
            "Great.Greek.Myths.The.Iliad.S01E01.1080p.WEB",
        ]
        .map(|stem| series_named_by(
            &library,
            &cider_parser::series_name_of(stem),
            cider_parser::series_year_of(stem),
        )
        .map(|series| series.id)),
        "2019 is the alias's year, 2018 the other series' first-air year; no year is a tie",
    );
}

fn aliased_series(title: &str, year: Option<u16>, aliases: &[(&str, Option<u16>)]) -> Series {
    Series {
        aliases: aliases
            .iter()
            .map(|&(alias, year)| SeriesAlias::new(alias, year).expect("a valid alias"))
            .collect(),
        ..monitored_series(title, year)
    }
}

fn matched(library: &[Series], stem: &str) -> Option<String> {
    series_named_by(
        library,
        &cider_parser::series_name_of(stem),
        cider_parser::series_year_of(stem),
    )
    .map(|series| series.title)
}

fn monitored_series(title: &str, year: Option<u16>) -> Series {
    Series {
        id: 1,
        tvdb_id: TvdbId::try_from(1_i64).expect("tvdb id"),
        tmdb_id: None,
        imdb_id: None,
        title: title.to_owned(),
        original_title: None,
        original_language: None,
        year,
        status: SeriesStatus::Continuing,
        overview: None,
        network: None,
        poster_url: None,
        backdrop_url: None,
        monitored: true,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: Timestamp::from_second(0).expect("epoch"),
        last_search_at: None,
        aliases: Vec::new(),
    }
}

#[test]
fn an_outcome_names_the_episodes_it_landed_a_file_on() {
    let file = EpisodeFile {
        id: 1,
        path: "/tv/Show/Season 01/Show - S01E01.mkv".to_owned(),
        size_bytes: 1,
        quality: None,
        parsed: None,
        imported_at: at(1),
        grab_id: None,
    };
    let path = || "/dl/Show.S01E01.mkv".to_owned();
    let outcomes = [
        TvImportOutcome::Imported {
            file: file.clone(),
            episode_ids: vec![11, 12],
        },
        TvImportOutcome::Upgraded {
            file,
            episode_ids: vec![13],
            previous_quality: None,
        },
        TvImportOutcome::SkippedIdentical { path: path() },
        TvImportOutcome::Conflict {
            source: path(),
            destination: path(),
        },
        TvImportOutcome::NoSeriesMatch { release: path() },
        TvImportOutcome::NoEpisodeInRelease { release: path() },
        TvImportOutcome::NoEpisodeMatch {
            tag: "S01E01".to_owned(),
            source: path(),
        },
        TvImportOutcome::NotWanted {
            series_id: 1,
            tag: "S01E01".to_owned(),
            source: path(),
        },
        TvImportOutcome::NotAnUpgrade {
            source: path(),
            reason: HeldFileKept::CutoffSatisfied {
                existing: QualityTier::BluRay1080p,
                cutoff: QualityTier::BluRay1080p,
            },
        },
        TvImportOutcome::SkippedNonUtf8Path { path: path() },
        TvImportOutcome::RemovedAsCopy {
            source: path(),
            kept: path(),
        },
        TvImportOutcome::Unsettled { source: path() },
    ];
    let landed: Vec<&[i64]> = outcomes
        .iter()
        .map(TvImportOutcome::landed_episode_ids)
        .collect();
    let mut expected: Vec<&[i64]> = vec![&[11, 12], &[13]];
    expected.resize(outcomes.len(), &[]);
    assert_eq!(
        expected, landed,
        "an imported or upgraded file names its episodes; every other outcome none",
    );
}
