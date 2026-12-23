// How long a download's file is decides whether it may land: both video imports,
// asked through a stand-in for the `ciderd` child that answers the length each
// test file ends with.

#![allow(clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use cider_core::{GrabTargetKind, LengthRefusal, MediaType, QualityTier};
use cider_import::length;
use cider_import::pipeline::{ImportOutcome, ImportPipeline, MatchHint};
use cider_import::settle::fingerprint::Program;
use cider_import::tv::{SeriesGrab, TvImportOutcome, TvImportPipeline};
use cider_import::{AdoptionLock, ImportError};
use cider_storage::test_util::{
    self, Placement, TestStorage, at, episode_file, movie_file, quality_profile, storage,
};
use cider_storage::{GrabTarget, GrabbedBy, NewEpisode, NewGrab, NewMovie, NewSeason, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::media_files::LengthAnswer::{self, Stated};
use cider_test_support::media_files::{FILM_MKV, FILM_MP4, SHORT_MKV};

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const BY_HAND: GrabbedBy = GrabbedBy::Operator { episode_id: None };
const CHOICES: [GrabbedBy; 2] = [GrabbedBy::Cider, BY_HAND];
const RUNTIME: u16 = 107;
const FULL: LengthAnswer = Stated(Duration::from_mins(107));
const SIX_MINUTES: LengthAnswer = Stated(Duration::from_mins(6));
const EPISODE: LengthAnswer = Stated(Duration::from_mins(45));
// What a file of no length, and one that breaks its reader, answer.
const LENGTHLESS: [LengthAnswer; 3] = [
    LengthAnswer::Unstated,
    LengthAnswer::Garbled,
    LengthAnswer::Panics,
];
const PAST_THE_CHILD_LIMIT: Duration = Duration::from_secs(31);
// What the stand-in adds to the name of a file it hangs on.
const HANGS: &str = ".hangs";
// What it adds to the name of a file whose bytes it cannot read.
const ASKED: &str = ".asked";
const HELD_FILM: &str = "Heat (1999) SDTV.mkv";
const NEW_FILM: &str = "Heat (1999) WEBDL-480p.mkv";
const EBML_DURATION: [u8; 3] = [0x44, 0x89, 0x88];

// A movie whose profile puts a WEB-DL 480p copy, a tier with no size floor,
// before the SDTV file it may hold.
struct Film {
    storage: Storage,
    movie_id: i64,
    library: TempDir,
    _db: TempDir,
}

impl Film {
    async fn seed(runtime_minutes: Option<u16>) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let library = TempDir::new().expect("library dir");
        let placement = placement(&storage, library.path(), MediaType::Movies).await;
        let movie_id = storage
            .movies()
            .create(&NewMovie {
                year: Some(1999),
                runtime_minutes,
                ..test_util::new_movie(949, "Heat", placement)
            })
            .await
            .expect("movie")
            .id;
        Self {
            storage,
            movie_id,
            library,
            _db: dir,
        }
    }

    async fn holding(runtime_minutes: Option<u16>, length: LengthAnswer) -> Self {
        let film = Self::seed(runtime_minutes).await;
        let path = film.folder().join(HELD_FILM);
        write(&path, "held", length);
        film.storage
            .movie_files()
            .insert(&movie_file(
                film.movie_id,
                path.display().to_string(),
                10,
                QualityTier::Sdtv,
                at(1),
            ))
            .await
            .expect("the held row");
        film
    }

    fn folder(&self) -> PathBuf {
        self.library.path().join("Heat (1999)")
    }

    async fn import(
        &self,
        by: GrabbedBy,
        length: LengthAnswer,
    ) -> Result<Vec<ImportOutcome>, ImportError> {
        self.import_through(Some(common::lengths()), by, length)
            .await
    }

    async fn import_through(
        &self,
        program: Option<&Program>,
        by: GrabbedBy,
        length: LengthAnswer,
    ) -> Result<Vec<ImportOutcome>, ImportError> {
        const RELEASE: &str = "Heat.1999.480p.WEB-DL.x264-GRP";
        let target = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: self.movie_id,
        };
        let grab_id = grab(&self.storage, target, RELEASE, by).await;
        let download = TempDir::new().expect("download dir");
        let source = download.path().join(format!("{RELEASE}.mkv"));
        write(&source, "new", length);
        let client = FakeDownloadClient::completed("heat", RELEASE, download.path().to_path_buf());
        let (bus, _disp) = common::quiet_bus();
        let pipeline = ImportPipeline::new(&self.storage, &bus, &[], AdoptionLock::default())
            .measured_by(program);
        let hint = MatchHint {
            movie_id: Some(self.movie_id),
            grab_id: Some(grab_id),
        };
        let outcome = past_a_hang(
            pipeline.on_download_complete(&client, "heat", &hint, at(5_000)),
            [download.path(), &self.folder()],
        )
        .await;
        assert!(source.exists(), "the download keeps its file");
        outcome
    }

    // The movie's files on disk, by name, each with whose bytes it holds, and
    // the names its rows record.
    async fn files(&self) -> (BTreeMap<String, String>, Vec<String>) {
        let mut recorded: Vec<String> = self
            .storage
            .movie_files()
            .by_movie(self.movie_id)
            .await
            .expect("the movie's rows")
            .iter()
            .map(|row| name_of(Path::new(&row.path)))
            .collect();
        recorded.sort();
        (on_disk(&self.folder()), recorded)
    }
}

// Season 1 of a series under the same tiers as `Film`.
struct Season {
    storage: Storage,
    series_id: i64,
    episodes: Vec<i64>,
    library: TempDir,
    _db: TempDir,
}

impl Season {
    async fn seed(episodes: u16) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let library = TempDir::new().expect("library dir");
        let placement = placement(&storage, library.path(), MediaType::Tv).await;
        let series_id = storage
            .series()
            .create(&test_util::new_series(81_189, "Silo", placement))
            .await
            .expect("series")
            .id;
        let season_id = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season")
            .id;
        let mut ids = Vec::new();
        for number in 1..=episodes {
            let episode = NewEpisode {
                series_id,
                season_id,
                number,
                absolute_number: None,
                title: None,
                aired_at: Some(at(1)),
                monitored: true,
            };
            ids.push(
                storage
                    .episodes()
                    .create(&episode)
                    .await
                    .expect("episode")
                    .id,
            );
        }
        Self {
            storage,
            series_id,
            episodes: ids,
            library,
            _db: dir,
        }
    }

    fn folder(&self) -> PathBuf {
        self.library.path().join("Silo/Season 01")
    }

    fn ids(&self, numbers: &[usize]) -> Vec<i64> {
        numbers
            .iter()
            .map(|number| self.episodes[number - 1])
            .collect()
    }

    async fn hold(&self, tag: &str, numbers: &[usize], length: LengthAnswer) {
        let path = self
            .folder()
            .join(format!("Silo - {} SDTV.mkv", marker(numbers)));
        write(&path, tag, length);
        let file = self
            .storage
            .episode_files()
            .create(&episode_file(
                path.display().to_string(),
                10,
                Some(QualityTier::Sdtv),
                None,
                at(1),
            ))
            .await
            .expect("the held row");
        self.storage
            .episode_files()
            .attach(file.id, &self.ids(numbers))
            .await
            .expect("the held file's episodes");
    }

    // The import of one download holding a WEB-DL 480p file per entry of
    // `files`, grabbed for every episode they number.
    async fn import(
        &self,
        by: GrabbedBy,
        files: &[(&[usize], LengthAnswer)],
    ) -> Vec<TvImportOutcome> {
        self.import_through(Some(common::lengths()), by, files)
            .await
            .expect("the download is judged file by file")
    }

    async fn import_through(
        &self,
        program: Option<&Program>,
        by: GrabbedBy,
        files: &[(&[usize], LengthAnswer)],
    ) -> Result<Vec<TvImportOutcome>, ImportError> {
        const RELEASE: &str = "Silo.S01.480p.WEB-DL.x264-GRP";
        let target = GrabTarget {
            kind: GrabTargetKind::Series,
            id: self.series_id,
        };
        let grab_id = grab(&self.storage, target, RELEASE, by).await;
        let download = TempDir::new().expect("download dir");
        let mut covered = Vec::new();
        for (numbers, length) in files {
            covered.extend(self.ids(numbers));
            let name = format!("Silo.{}.480p.WEB-DL.x264-GRP.mkv", marker(numbers));
            write(&download.path().join(name), "new", *length);
        }
        let client = FakeDownloadClient::completed("silo", RELEASE, download.path().to_path_buf());
        let (bus, _disp) = common::quiet_bus();
        let pipeline = TvImportPipeline::new(&self.storage, &bus, &[], AdoptionLock::default())
            .measured_by(program);
        let scope = SeriesGrab {
            grab_id,
            series_id: self.series_id,
            covered_episode_ids: covered.into_iter().collect(),
        };
        past_a_hang(
            pipeline.on_download_complete(&client, "silo", Some(&scope), at(5_000)),
            [download.path(), &self.folder()],
        )
        .await
    }

    fn files(&self) -> BTreeMap<String, String> {
        on_disk(&self.folder())
    }
}

#[tokio::test]
async fn a_film_far_shorter_than_its_runtime_is_refused_whoever_chose_it() {
    for by in CHOICES {
        let missing = Film::seed(Some(RUNTIME)).await;
        let held = Film::holding(Some(RUNTIME), FULL).await;

        let refused = [
            refusal_of(missing.import(by, SIX_MINUTES).await),
            refusal_of(held.import(by, SIX_MINUTES).await),
        ];

        let too_short = LengthRefusal::TooShort {
            minutes: 6,
            of_minutes: 107,
        };
        assert_eq!([too_short; 2], refused, "refused, missing and held: {by:?}");
        assert_eq!(
            (BTreeMap::new(), Vec::new()),
            missing.files().await,
            "nothing is placed or recorded for the missing film: {by:?}",
        );
        assert_eq!(holds(HELD_FILM, "held"), held.files().await, "{by:?}");
    }
}

#[tokio::test]
async fn a_film_half_as_long_as_its_runtime_lands_and_one_a_second_shorter_does_not() {
    // Half of 107 minutes, and a second less.
    let (half, shorter) = (Duration::from_secs(3_210), Duration::from_secs(3_209));
    for by in CHOICES {
        let lands = Film::holding(Some(RUNTIME), FULL).await;
        let refused = Film::holding(Some(RUNTIME), FULL).await;

        lands
            .import(by, Stated(half))
            .await
            .expect("half the runtime lands");
        let refusal = refusal_of(refused.import(by, Stated(shorter)).await);

        assert_eq!(
            (
                holds(NEW_FILM, "new"),
                LengthRefusal::TooShort {
                    minutes: 53,
                    of_minutes: 107
                },
                holds(HELD_FILM, "held"),
            ),
            (lands.files().await, refusal, refused.files().await),
            "{by:?}",
        );
    }
}

#[tokio::test]
async fn a_film_with_no_stored_runtime_is_held_to_the_file_it_would_replace() {
    for (runtime, by) in [
        (None, GrabbedBy::Cider),
        (None, BY_HAND),
        (Some(0), GrabbedBy::Cider),
    ] {
        let held = Film::holding(runtime, FULL).await;
        let missing = Film::seed(runtime).await;

        let refusal = refusal_of(held.import(by, SIX_MINUTES).await);
        missing
            .import(by, SIX_MINUTES)
            .await
            .expect("nothing says how long the missing film is");

        assert_eq!(
            (
                LengthRefusal::TooShort {
                    minutes: 6,
                    of_minutes: 107
                },
                holds(HELD_FILM, "held"),
                holds(NEW_FILM, "new"),
            ),
            (refusal, held.files().await, missing.files().await),
            "{runtime:?} {by:?}",
        );
    }
}

#[tokio::test]
async fn a_film_that_states_no_length_replaces_a_held_file_only_when_picked_by_hand() {
    for (length, runtime) in LENGTHLESS
        .into_iter()
        .flat_map(|length| [(length, None), (length, Some(RUNTIME))])
    {
        let chosen = Film::holding(runtime, FULL).await;
        let picked = Film::holding(runtime, FULL).await;
        let missing = Film::seed(runtime).await;

        let refusal = refusal_of(chosen.import(GrabbedBy::Cider, length).await);
        picked.import(BY_HAND, length).await.expect("a pick lands");
        missing
            .import(GrabbedBy::Cider, length)
            .await
            .expect("a missing film takes it");

        assert_eq!(
            (LengthRefusal::Unstated, holds(HELD_FILM, "held")),
            (refusal, chosen.files().await),
            "{length:?}, {runtime:?}",
        );
        assert_eq!(
            [holds(NEW_FILM, "new"), holds(NEW_FILM, "new")],
            [picked.files().await, missing.files().await],
            "{length:?}, {runtime:?}",
        );
    }
}

#[tokio::test]
async fn a_held_film_that_states_no_length_is_replaced_by_no_copy_cider_chose_without_a_runtime() {
    for held in LENGTHLESS {
        let chosen = Film::holding(None, held).await;
        let picked = Film::holding(None, held).await;
        let timed = Film::holding(Some(RUNTIME), held).await;

        let refusal = refusal_of(chosen.import(GrabbedBy::Cider, FULL).await);
        picked.import(BY_HAND, FULL).await.expect("a pick lands");
        timed
            .import(GrabbedBy::Cider, FULL)
            .await
            .expect("the stored runtime says enough");

        assert_eq!(
            (
                LengthRefusal::HeldUnstated,
                holds(HELD_FILM, "held"),
                holds(NEW_FILM, "new"),
                holds(NEW_FILM, "new"),
            ),
            (
                refusal,
                chosen.files().await,
                picked.files().await,
                timed.files().await
            ),
            "{held:?}",
        );
    }
}

#[tokio::test]
async fn a_film_cider_could_not_ask_for_its_length_is_neither_placed_nor_refused() {
    for (why, program, asked) in failures_of_ours() {
        for by in CHOICES {
            for (what, film, copy) in [
                ("a missing film", Film::seed(Some(RUNTIME)).await, asked),
                (
                    "a held film",
                    Film::holding(Some(RUNTIME), FULL).await,
                    asked,
                ),
                ("the held file", Film::holding(None, asked).await, FULL),
            ] {
                let before = film.files().await;

                let imported = film.import_through(program.as_ref(), by, copy).await;

                assert!(
                    matches!(imported, Err(ImportError::MeasureLength { .. })),
                    "{why}, {what}, {by:?}: {imported:?}",
                );
                assert_eq!(before, film.files().await, "{why}, {what}, {by:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_held_row_whose_file_is_gone_holds_a_copy_to_nothing() {
    let film = Film::holding(None, FULL).await;
    std::fs::remove_file(film.folder().join(HELD_FILM)).expect("the held file goes");

    film.import(GrabbedBy::Cider, SIX_MINUTES)
        .await
        .expect("there is no file to lose");

    assert_eq!(holds(NEW_FILM, "new"), film.files().await);
}

#[tokio::test]
async fn a_far_shorter_film_a_stopped_pass_placed_is_not_recorded() {
    let film = Film::holding(Some(RUNTIME), FULL).await;
    write(&film.folder().join(NEW_FILM), "new", SIX_MINUTES);

    let refusal = refusal_of(film.import(GrabbedBy::Cider, SIX_MINUTES).await);

    let (on_disk, recorded) = film.files().await;
    assert_eq!(
        (
            LengthRefusal::TooShort {
                minutes: 6,
                of_minutes: 107
            },
            vec![HELD_FILM.to_owned()],
            Some("held".to_owned()),
        ),
        (refusal, recorded, on_disk.get(HELD_FILM).cloned()),
        "the held file stays recorded and on disk",
    );
}

#[tokio::test]
async fn a_far_shorter_film_already_in_the_library_is_left_as_it_is() {
    let film = Film::seed(None).await;
    film.import(GrabbedBy::Cider, SIX_MINUTES)
        .await
        .expect("it lands while no runtime is known");
    let landed = film.files().await;
    sqlx::query("UPDATE movies SET runtime_minutes = ?1 WHERE id = ?2")
        .bind(i64::from(RUNTIME))
        .bind(film.movie_id)
        .execute(film.storage.pool().write())
        .await
        .expect("the runtime is learnt");

    let again = film
        .import(GrabbedBy::Cider, SIX_MINUTES)
        .await
        .expect("the same bytes are already there");

    assert!(
        matches!(again.as_slice(), [ImportOutcome::SkippedIdentical { .. }]),
        "the landed file is nothing to judge again: {again:?}",
    );
    assert_eq!(landed, film.files().await);
}

#[tokio::test]
async fn an_episode_far_shorter_than_the_file_it_would_replace_is_refused_whoever_chose_it() {
    for by in CHOICES {
        let season = Season::seed(1).await;
        season.hold("held", &[1], EPISODE).await;

        let outcomes = season.import(by, &[(&[1], SIX_MINUTES)]).await;

        assert_eq!(
            vec![Some(LengthRefusal::TooShort {
                minutes: 6,
                of_minutes: 45
            })],
            refusals(&outcomes),
            "{by:?}: {outcomes:?}",
        );
        assert_eq!(
            files(&[("Silo - S01E01 SDTV.mkv", "held")]),
            season.files(),
            "{by:?}",
        );
    }
}

#[tokio::test]
async fn an_episode_with_nothing_held_lands_at_any_length() {
    for (by, length) in [
        (GrabbedBy::Cider, SIX_MINUTES),
        (GrabbedBy::Cider, LengthAnswer::Unstated),
        (GrabbedBy::Cider, LengthAnswer::Fails),
        (BY_HAND, SIX_MINUTES),
    ] {
        let season = Season::seed(1).await;

        season.import(by, &[(&[1], length)]).await;

        assert_eq!(
            files(&[("Silo - S01E01 WEBDL-480p.mkv", "new")]),
            season.files(),
            "{by:?} {length:?}",
        );
    }
}

// Every episode a file lands on counts: with its own held file's length, or with
// the mean of the known ones where nothing is held.
#[tokio::test]
async fn a_file_of_several_episodes_is_held_to_all_of_them_together() {
    let ten = [45; 10];
    for (held, numbers, minutes, of_minutes) in [
        (&[45, 45][..], &[1, 2][..], 25, Some(90)),
        (&[45, 45], &[1, 2], 45, None),
        (&[45], &[1, 2], 25, Some(90)),
        (&[45], &[1, 2], 45, None),
        (&[60, 30], &[1, 2], 44, Some(90)),
        (&[60, 30], &[1, 2], 90, None),
        (&ten, &[1, 10], 23, Some(450)),
        (&ten, &[1, 10], 225, None),
        (&[], &[1, 2], 1, None),
    ] {
        for by in CHOICES {
            let season = Season::seed(10).await;
            for (number, length) in (1..).zip(held) {
                let length = Stated(Duration::from_mins(*length));
                season.hold("held", &[number], length).await;
            }
            let copy = Stated(Duration::from_mins(minutes));

            let outcomes = season.import(by, &[(numbers, copy)]).await;

            let refusal = of_minutes.map(|of_minutes| LengthRefusal::TooShort {
                minutes,
                of_minutes,
            });
            let tags = if refusal.is_some() {
                vec!["held".to_owned(); held.len()]
            } else {
                vec!["new".to_owned()]
            };
            assert_eq!(
                (vec![refusal], tags),
                (
                    refusals(&outcomes),
                    season.files().into_values().collect::<Vec<_>>()
                ),
                "{by:?}: {minutes} minutes of {numbers:?} over {held:?}",
            );
        }
    }
}

// The double file backs one episode once the other's copy landed, and still
// stands for it with half its length.
#[tokio::test]
async fn both_halves_of_a_held_double_file_are_replaced_by_their_own_files() {
    for by in CHOICES {
        let season = Season::seed(2).await;
        let double = Stated(Duration::from_mins(90));
        season.hold("double", &[1, 2], double).await;
        let half = Stated(Duration::from_mins(44));

        let outcomes = season.import(by, &[(&[1], half), (&[2], half)]).await;

        assert_eq!(
            files(&[
                ("Silo - S01E01 WEBDL-480p.mkv", "new"),
                ("Silo - S01E02 WEBDL-480p.mkv", "new"),
            ]),
            season.files(),
            "{by:?}: {outcomes:?}",
        );
    }
}

#[tokio::test]
async fn what_is_left_of_a_double_file_refuses_a_copy_below_half_its_half() {
    let season = Season::seed(2).await;
    season
        .hold("double", &[1, 2], Stated(Duration::from_mins(90)))
        .await;
    season
        .import(GrabbedBy::Cider, &[(&[1], Stated(Duration::from_mins(44)))])
        .await;

    let outcomes = season
        .import(GrabbedBy::Cider, &[(&[2], Stated(Duration::from_mins(22)))])
        .await;

    assert_eq!(
        vec![Some(LengthRefusal::TooShort {
            minutes: 22,
            of_minutes: 45
        })],
        refusals(&outcomes),
    );
}

// A held double file stands for one of its episodes with half its length, so an
// episode's own file is no fake for being half as long.
#[tokio::test]
async fn an_episode_is_held_to_its_part_of_a_double_file() {
    let double = Stated(Duration::from_mins(90));
    for (length, lands) in [
        (Duration::from_mins(22), false),
        (Duration::from_mins(44), true),
    ] {
        let season = Season::seed(2).await;
        season.hold("double", &[1, 2], double).await;

        let outcomes = season
            .import(GrabbedBy::Cider, &[(&[1], Stated(length))])
            .await;

        let mut expected = files(&[("Silo - S01E01-E02 SDTV.mkv", "double")]);
        if lands {
            expected.extend(files(&[("Silo - S01E01 WEBDL-480p.mkv", "new")]));
        }
        assert_eq!(expected, season.files(), "{length:?}: {outcomes:?}");
    }
}

#[tokio::test]
async fn an_episode_with_a_length_no_file_states_is_replaced_only_by_a_pick() {
    for lengthless in LENGTHLESS {
        for (by, held, length, refused) in [
            (
                GrabbedBy::Cider,
                EPISODE,
                lengthless,
                Some(LengthRefusal::Unstated),
            ),
            (
                GrabbedBy::Cider,
                lengthless,
                EPISODE,
                Some(LengthRefusal::HeldUnstated),
            ),
            (BY_HAND, EPISODE, lengthless, None),
            (BY_HAND, lengthless, EPISODE, None),
        ] {
            let season = Season::seed(1).await;
            season.hold("held", &[1], held).await;

            let outcomes = season.import(by, &[(&[1], length)]).await;

            let expected = if refused.is_some() {
                files(&[("Silo - S01E01 SDTV.mkv", "held")])
            } else {
                files(&[("Silo - S01E01 WEBDL-480p.mkv", "new")])
            };
            assert_eq!(
                (vec![refused], expected),
                (refusals(&outcomes), season.files()),
                "{by:?}, held {held:?}, copy {length:?}",
            );
        }
    }
}

#[tokio::test]
async fn an_episode_cider_could_not_ask_for_its_length_is_neither_placed_nor_refused() {
    for (why, program, asked) in failures_of_ours() {
        for by in CHOICES {
            for (held, copy) in [(EPISODE, asked), (asked, EPISODE)] {
                let season = Season::seed(1).await;
                season.hold("held", &[1], held).await;

                let imported = season
                    .import_through(program.as_ref(), by, &[(&[1], copy)])
                    .await;

                assert!(
                    matches!(imported, Err(ImportError::MeasureLength { .. })),
                    "{why}, held {held:?}, {by:?}: {imported:?}",
                );
                assert_eq!(
                    files(&[("Silo - S01E01 SDTV.mkv", "held")]),
                    season.files(),
                    "{why}, held {held:?}, {by:?}",
                );
            }
        }
    }
}

#[tokio::test]
async fn a_far_shorter_file_of_a_pack_keeps_only_its_own_episode_from_landing() {
    let season = Season::seed(3).await;
    season.hold("held", &[1], EPISODE).await;
    season.hold("held", &[2], EPISODE).await;

    let outcomes = season
        .import(
            GrabbedBy::Cider,
            &[(&[1], SIX_MINUTES), (&[2], EPISODE), (&[3], EPISODE)],
        )
        .await;

    assert_eq!(
        1,
        refusals(&outcomes).iter().flatten().count(),
        "one file is refused: {outcomes:?}",
    );
    assert_eq!(
        files(&[
            ("Silo - S01E01 SDTV.mkv", "held"),
            ("Silo - S01E02 WEBDL-480p.mkv", "new"),
            ("Silo - S01E03 WEBDL-480p.mkv", "new"),
        ]),
        season.files(),
    );
}

#[tokio::test]
async fn an_encoders_mkv_mp4_and_m4v_answer_their_length() {
    for (name, bytes, minutes) in [
        ("film.mkv", FILM_MKV, "6000000"),
        ("short.mkv", SHORT_MKV, "360000"),
        ("film.mp4", FILM_MP4, "6000000"),
        ("film.m4v", FILM_MP4, "6000000"),
    ] {
        assert_eq!(minutes, answered(name, bytes).await, "{name}");
    }
}

#[tokio::test]
async fn a_damaged_header_and_another_container_answer_no_length() {
    let headless = [&[0; 4], &FILM_MKV[4..]].concat();
    for (name, bytes) in [
        ("headless.mkv", headless.as_slice()),
        ("cut.mkv", &FILM_MKV[..128]),
        ("cut.mp4", &FILM_MP4[..128]),
        ("other.avi", b"RIFF\x08\0\0\0AVI LIST".as_slice()),
        ("empty.mkv", b"".as_slice()),
    ] {
        assert_eq!("", answered(name, bytes).await, "{name}");
    }
}

// The accepted limit of reading the header alone.
#[tokio::test]
async fn a_header_that_lies_is_believed() {
    let at = SHORT_MKV
        .windows(EBML_DURATION.len())
        .position(|window| window == EBML_DURATION)
        .expect("the header states a duration")
        + EBML_DURATION.len();
    let mut lying = SHORT_MKV.to_vec();
    lying[at..at + size_of::<f64>()].copy_from_slice(&6_000_000_f64.to_be_bytes());

    assert_eq!("6000000", answered("lying.mkv", &lying).await);
}

#[tokio::test]
async fn bytes_that_do_not_read_are_an_error_and_no_missing_length() {
    let dir = TempDir::new().expect("tempdir");
    // A folder opens like a file and reads as an I/O error.
    let folders = ["film.mkv", "film.mp4"].map(|name| dir.path().join(name));
    for path in &folders {
        std::fs::create_dir(path).expect("mkdir");
    }
    for path in folders.iter().chain([&dir.path().join("gone.mkv")]) {
        let mut out = Vec::new();

        let answered = length::answer(path, &mut out).await;

        assert!(
            matches!(answered, Err(length::AnswerError::Read(_))),
            "{}: {answered:?}",
            path.display(),
        );
        assert!(out.is_empty(), "{}", path.display());
    }
}

async fn answered(name: &str, bytes: &[u8]) -> String {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("write the video");
    let mut out = Vec::new();
    length::answer(&path, &mut out)
        .await
        .expect("the read completes");
    String::from_utf8(out).expect("the answer is digits")
}

async fn placement(storage: &Storage, root: &Path, media: MediaType) -> Placement {
    let profile = quality_profile(
        "SD",
        media,
        &[QualityTier::WebDl480p, QualityTier::Sdtv],
        QualityTier::WebDl480p,
    );
    Placement::seed(storage, &root.to_string_lossy(), profile).await
}

// A grab made after every held file was recorded.
async fn grab(storage: &Storage, target: GrabTarget, release: &str, by: GrabbedBy) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(target),
            by,
            ..test_util::new_grab("rid", release, 1_000)
        })
        .await
        .expect("the grab")
        .id
}

// Each way asking a file for its length fails through no fault of the file: the
// program asked, and what the file asked ends with.
fn failures_of_ours() -> [(&'static str, Option<Program>, LengthAnswer); 4] {
    let stand_in = common::lengths();
    [
        ("no program", None, FULL),
        (
            "it does not start",
            Some(Program::new(PathBuf::from("/no-such-ciderd"))),
            FULL,
        ),
        (
            "the bytes do not read",
            Some(stand_in.clone()),
            LengthAnswer::Fails,
        ),
        (
            "it runs past its time",
            Some(stand_in.clone()),
            LengthAnswer::Hangs,
        ),
    ]
}

// Runs `work`, moving a frozen clock past the child's limit once a file of
// `folders` that hangs its reader was asked.
async fn past_a_hang<F>(work: F, folders: [&Path; 2]) -> F::Output
where
    F: Future,
{
    let end = LengthAnswer::Hangs.file_end();
    let Some(asked) = folders
        .into_iter()
        .flat_map(|folder| std::fs::read_dir(folder).into_iter().flatten())
        .map(|entry| entry.expect("an entry").path())
        .find(|path| std::fs::read_to_string(path).is_ok_and(|content| content.ends_with(&end)))
        .map(|path| PathBuf::from(format!("{}{HANGS}", path.display())))
    else {
        return work.await;
    };
    tokio::time::pause();
    // The clock stands still while a blocking task runs. The wait is bounded for
    // a file nobody asks.
    let asked = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        while !asked.exists() && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let step = async {
        asked.await.expect("the wait for the child");
        tokio::time::advance(PAST_THE_CHILD_LIMIT).await;
    };
    let (output, ()) = tokio::join!(work, step);
    tokio::time::resume();
    output
}

fn write(path: &Path, tag: &str, length: LengthAnswer) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let content = format!("{tag} {}", length.file_end());
    std::fs::write(path, content).expect("write the video");
}

fn on_disk(folder: &Path) -> BTreeMap<String, String> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| !name_of(path).ends_with(HANGS) && !name_of(path).ends_with(ASKED))
        .map(|path| {
            let content = std::fs::read_to_string(&path).expect("the file reads");
            let tag = content.split(' ').next().unwrap_or_default().to_owned();
            (name_of(&path), tag)
        })
        .collect()
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .expect("a file name")
        .to_string_lossy()
        .into_owned()
}

fn files(expected: &[(&str, &str)]) -> BTreeMap<String, String> {
    expected
        .iter()
        .map(|(name, tag)| ((*name).to_owned(), (*tag).to_owned()))
        .collect()
}

fn holds(name: &str, tag: &str) -> (BTreeMap<String, String>, Vec<String>) {
    (files(&[(name, tag)]), vec![name.to_owned()])
}

fn marker(numbers: &[usize]) -> String {
    let episodes: Vec<String> = numbers
        .iter()
        .map(|number| format!("E{number:02}"))
        .collect();
    format!("S01{}", episodes.join("-"))
}

fn refusal_of(result: Result<Vec<ImportOutcome>, ImportError>) -> LengthRefusal {
    match result {
        Err(ImportError::LengthRefused { refusal, .. }) => refusal,
        other => panic!("the file is refused for its length: {other:?}"),
    }
}

fn refusals(outcomes: &[TvImportOutcome]) -> Vec<Option<LengthRefusal>> {
    outcomes
        .iter()
        .map(|outcome| match outcome {
            TvImportOutcome::LengthRefused { refusal, .. } => Some(*refusal),
            _ => None,
        })
        .collect()
}
