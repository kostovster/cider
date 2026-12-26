use std::collections::BTreeSet;

use cider_core::{
    EpisodeHistoryKind, FailureReason, GrabStatus, GrabTargetKind, MediaType, MovieHistoryKind,
    Request, RequestStatus, RequestTarget, Role, SeasonPartial, SeriesStatus, TmdbId, TvdbId,
};
use jiff::Timestamp;
use tempfile::TempDir;

use super::{
    ApprovedTitle, DecideOutcome, NewRequest, RequestDecision, TakeBack, TakenBack, TitleChange,
};
use crate::repo::title_delete::{LeftDownload, LeftDownloads};
use crate::repo::{
    GrabTarget, GrabbedBy, NewEpisode, NewEpisodeHistory, NewGrab, NewMovie, NewMovieHistory,
    NewSeason, NewSeasonWithEpisodes, SeriesMetadataPatch,
};
use crate::storage::Storage;
use crate::test_util::{self, Placement, TestStorage, at};

const APPROVED_AT: i64 = 1_000;
const MOVIE: u32 = 550;
const SERIES: u32 = 81_189;

struct Household {
    storage: Storage,
    _dir: TempDir,
    member: i64,
    other: i64,
    movies: Placement,
    tv: Placement,
}

// A season's flags: its number, its own, then each episode's.
type SeasonFlags = (u16, bool, Vec<bool>);

impl Household {
    async fn new() -> Self {
        let TestStorage { storage, dir } = test_util::storage().await;
        let mut members = Vec::new();
        for name in ["member", "other"] {
            members.push(
                storage
                    .users()
                    .create(name, "!seed", Role::User, 1)
                    .await
                    .expect("a member")
                    .id,
            );
        }
        let movies = Placement::on_seeded_profile(&storage, MediaType::Movies, "/movies").await;
        let tv = Placement::on_seeded_profile(&storage, MediaType::Tv, "/tv").await;
        Self {
            storage,
            _dir: dir,
            member: members[0],
            other: members[1],
            movies,
            tv,
        }
    }

    async fn movie(&self, monitored: bool) -> i64 {
        self.storage
            .movies()
            .create(&NewMovie {
                monitored,
                ..test_util::new_movie(MOVIE, "Fight Club", self.movies)
            })
            .await
            .expect("a movie")
            .id
    }

    async fn series(&self, tvdb: u32, seasons: &[SeasonFlags]) -> i64 {
        let groups: Vec<NewSeasonWithEpisodes> = seasons
            .iter()
            .map(|(number, monitored, episodes)| group(*number, *monitored, episodes))
            .collect();
        self.storage
            .series()
            .create_with_children(
                &test_util::new_series(tvdb, &format!("Series {tvdb}"), self.tv),
                &groups,
            )
            .await
            .expect("a series")
            .id
    }

    async fn ask(&self, member: i64, target: RequestTarget, seasons: Option<&[u16]>) -> i64 {
        self.storage
            .requests()
            .create(&NewRequest {
                requester_id: member,
                target,
                target_title: "Asked for".to_owned(),
                target_year: None,
                target_poster_url: None,
                partial: seasons.map(|seasons| SeasonPartial {
                    season_numbers: seasons.iter().copied().collect::<BTreeSet<u16>>(),
                }),
                created_at: 900,
            })
            .await
            .expect("a request")
            .id
    }

    async fn approve(&self, request: i64, title: ApprovedTitle) -> Request {
        let outcome = self
            .storage
            .requests()
            .approve(request, title, APPROVED_AT, None)
            .await
            .expect("the approval commits");
        let DecideOutcome::Decided(approved) = outcome else {
            panic!("expected an approval, got {outcome:?}");
        };
        approved
    }

    async fn held_series_request(&self, series: i64, seasons: Option<&[u16]>) -> i64 {
        let request = self.ask(self.member, series_target(SERIES), seasons).await;
        self.approve(request, found(series)).await;
        request
    }

    async fn take_back(&self, request: i64) -> TakeBack {
        self.storage
            .requests()
            .take_back(request, self.member)
            .await
            .expect("the take-back reads and writes")
    }

    async fn grab(&self, target: GrabTarget, handle: &str, grabbed_at: i64, covers: &[i64]) -> i64 {
        self.grab_by(GrabbedBy::Cider, target, handle, grabbed_at, covers)
            .await
    }

    async fn grab_by(
        &self,
        by: GrabbedBy,
        target: GrabTarget,
        handle: &str,
        grabbed_at: i64,
        covers: &[i64],
    ) -> i64 {
        let grab = self
            .storage
            .grab_history()
            .insert(&NewGrab {
                by,
                external_id: Some(handle.to_owned()),
                media_target: Some(target),
                ..test_util::new_grab(handle, handle, grabbed_at)
            })
            .await
            .expect("a grab")
            .id;
        for &episode_id in covers {
            self.episode_event(
                episode_id,
                EpisodeHistoryKind::Grabbed,
                grabbed_at,
                Some(grab),
            )
            .await;
        }
        grab
    }

    async fn episode_event(
        &self,
        episode_id: i64,
        kind: EpisodeHistoryKind,
        at_secs: i64,
        grab_id: Option<i64>,
    ) {
        self.storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind,
                release_title: None,
                quality: None,
                error: None,
                grab_id,
                created_at: at(at_secs),
            })
            .await
            .expect("a history row");
    }

    async fn episode_file(&self, episode_id: i64) {
        let file = self
            .storage
            .episode_files()
            .create(&test_util::episode_file(
                format!("/tv/{episode_id}.mkv"),
                1,
                None,
                None,
                at(10),
            ))
            .await
            .expect("a file");
        self.storage
            .episode_files()
            .attach(file.id, &[episode_id])
            .await
            .expect("the file backs its episode");
    }

    async fn season(&self, series: i64, number: u16) -> i64 {
        self.storage
            .seasons()
            .by_series_and_number(series, number)
            .await
            .expect("the season reads")
            .expect("the season is listed")
            .id
    }

    async fn episodes(&self, series: i64, number: u16) -> Vec<i64> {
        let season = self.season(series, number).await;
        self.storage
            .episodes()
            .by_series(series)
            .await
            .expect("the episodes read")
            .into_iter()
            .filter(|episode| episode.season_id == season)
            .map(|episode| episode.id)
            .collect()
    }

    async fn flags(&self, series: i64) -> Vec<SeasonFlags> {
        let episodes = self
            .storage
            .episodes()
            .by_series(series)
            .await
            .expect("the episodes read");
        self.storage
            .seasons()
            .by_series(series)
            .await
            .expect("the seasons read")
            .into_iter()
            .map(|season| {
                let flags = episodes
                    .iter()
                    .filter(|episode| episode.season_id == season.id)
                    .map(|episode| episode.monitored)
                    .collect();
                (season.number, season.monitored, flags)
            })
            .collect()
    }

    async fn follows_new_seasons(&self, series: i64) -> bool {
        self.storage
            .series()
            .monitors_new_seasons(series)
            .await
            .expect("the switch reads")
            .expect("the series is there")
    }

    async fn set_new_seasons(&self, series: i64, on: bool) {
        self.storage
            .series()
            .set_new_seasons_monitored(series, on, at(50))
            .await
            .expect("the switch is set");
    }

    async fn refresh(&self, series: i64, seasons: &[(u16, usize)]) {
        self.refresh_as(SeriesStatus::Continuing, series, seasons, Some(at(5)))
            .await;
    }

    async fn refresh_as(
        &self,
        status: SeriesStatus,
        series: i64,
        seasons: &[(u16, usize)],
        aired_at: Option<Timestamp>,
    ) {
        let stored = self
            .storage
            .series()
            .by_id(series)
            .await
            .expect("the series reads")
            .expect("the series is there");
        let mut groups: Vec<NewSeasonWithEpisodes> = seasons
            .iter()
            .map(|&(number, episodes)| group(number, false, &vec![false; episodes]))
            .collect();
        for episode in groups.iter_mut().flat_map(|group| &mut group.episodes) {
            episode.aired_at = aired_at;
        }
        let answer = SeriesMetadataPatch {
            status,
            ..test_util::metadata_of(&stored)
        };
        self.storage
            .series()
            .refresh(series, &answer, &groups, at(1_500))
            .await
            .expect("the refresh writes")
            .expect("the series is there");
    }

    async fn grab_ended(&self, grab: i64) -> (GrabStatus, Option<String>) {
        let grab = self
            .storage
            .grab_history()
            .by_id(grab)
            .await
            .expect("the grab reads")
            .expect("a grab row is never deleted");
        (grab.status, grab.failure_reason)
    }

    async fn is_gone(&self, request: i64) -> bool {
        self.storage
            .requests()
            .by_id(request)
            .await
            .expect("the request reads")
            .is_none()
    }

    async fn everything(&self) -> Vec<String> {
        let mut rows = Vec::new();
        for table in [
            "SELECT json_array('request', id, status, turned_on_new_seasons, added_movie_id, added_series_id) FROM requests ORDER BY id",
            "SELECT json_array('found', request_id, movie_id, season_id, episode_id, switched_on_event_id) FROM request_monitoring ORDER BY rowid",
            "SELECT json_array('movie', id, monitored) FROM movies ORDER BY id",
            "SELECT json_array('series', id, monitors_new_seasons) FROM series ORDER BY id",
            "SELECT json_array('season', id, monitored) FROM seasons ORDER BY id",
            "SELECT json_array('episode', id, monitored) FROM episodes ORDER BY id",
            "SELECT json_array('grab', id, status, failure_reason, movie_id, series_id) FROM grab_history ORDER BY id",
        ] {
            rows.extend(
                sqlx::query_scalar::<_, String>(table)
                    .fetch_all(self.storage.pool().read())
                    .await
                    .expect("the rows read"),
            );
        }
        rows
    }
}

fn group(number: u16, monitored: bool, episodes: &[bool]) -> NewSeasonWithEpisodes {
    NewSeasonWithEpisodes {
        season: NewSeason {
            series_id: 0,
            number,
            monitored,
        },
        episodes: (1..)
            .zip(episodes)
            .map(|(episode, &monitored)| NewEpisode {
                series_id: 0,
                season_id: 0,
                number: episode,
                absolute_number: None,
                title: None,
                aired_at: Some(at(5)),
                monitored,
            })
            .collect(),
    }
}

fn movie_target() -> RequestTarget {
    RequestTarget::Movie {
        tmdb_id: TmdbId::try_from(MOVIE).expect("a TMDB id"),
    }
}

fn series_target(tvdb: u32) -> RequestTarget {
    RequestTarget::Series {
        tvdb_id: TvdbId::try_from(tvdb).expect("a TVDB id"),
        tmdb_id: None,
    }
}

const fn found(id: i64) -> ApprovedTitle {
    ApprovedTitle { id, added: false }
}

const fn added(id: i64) -> ApprovedTitle {
    ApprovedTitle { id, added: true }
}

const fn a_movie(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Movie,
        id,
    }
}

const fn a_series(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Series,
        id,
    }
}

fn taken_back(title: TitleChange, handles: &[&str]) -> TakeBack {
    TakeBack::TakenBack(TakenBack {
        title: Some(title),
        downloads: LeftDownloads(
            handles
                .iter()
                .map(|&handle| LeftDownload {
                    download_client: 1,
                    external_id: handle.to_owned(),
                })
                .collect(),
        ),
    })
}

fn retired() -> (GrabStatus, Option<String>) {
    (
        GrabStatus::Failed,
        Some(FailureReason::RequestTakenBack.to_string()),
    )
}

const fn open() -> (GrabStatus, Option<String>) {
    (GrabStatus::Grabbed, None)
}

#[tokio::test]
async fn approving_monitors_what_is_asked_for_and_says_whether_it_turned_new_seasons_on() {
    let home = Household::new().await;
    let unasked = |on: bool| (1, on, vec![on; 2]);
    let mut seen = Vec::new();
    for (tvdb, seasons, followed) in [
        (1_u32, None, false),
        (2, None, true),
        (3, Some([0_u16, 2].as_slice()), false),
    ] {
        let series = home
            .series(
                tvdb,
                &[(0, false, vec![false]), unasked(false), (2, false, vec![])],
            )
            .await;
        if followed {
            home.set_new_seasons(series, true).await;
        }
        let request = home.ask(home.member, series_target(tvdb), seasons).await;
        let approved = home.approve(request, found(series)).await;
        seen.push((
            approved.status,
            approved.decided_at,
            approved.turned_on_new_seasons,
            home.follows_new_seasons(series).await,
            home.flags(series).await,
        ));
    }
    let approved = RequestStatus::Approved;
    let whole = vec![(0, false, vec![false]), unasked(true), (2, true, vec![])];
    assert_eq!(
        vec![
            (approved, Some(APPROVED_AT), true, true, whole.clone()),
            (approved, Some(APPROVED_AT), false, true, whole),
            (
                approved,
                Some(APPROVED_AT),
                false,
                false,
                vec![(0, true, vec![true]), unasked(false), (2, true, vec![])],
            ),
        ],
        seen,
        "a whole series is every regular season and the new ones, chosen seasons are those alone",
    );
}

#[tokio::test]
async fn approving_leaves_a_movie_that_holds_a_file_as_it_was() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    home.storage
        .movie_files()
        .insert(&test_util::movie_file(
            movie,
            "/movies/fc.mkv".to_owned(),
            1,
            cider_core::QualityTier::BluRay1080p,
            at(10),
        ))
        .await
        .expect("a file");
    let request = home.ask(home.member, movie_target(), None).await;

    home.approve(request, found(movie)).await;

    let monitored = home
        .storage
        .movies()
        .by_id(movie)
        .await
        .expect("the movie reads")
        .expect("the movie is there")
        .movie
        .monitored;
    assert!(!monitored, "a movie at its cutoff is not watched again");
}

#[tokio::test]
async fn approving_a_request_that_is_no_longer_pending_switches_nothing_on() {
    let home = Household::new().await;
    let series = home.series(SERIES, &[(1, false, vec![false])]).await;
    let declined = home.ask(home.member, series_target(SERIES), None).await;
    home.storage
        .requests()
        .decide(
            declined,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Declined,
                decided_at: 950,
                decided_by: None,
                decline_reason: None,
            },
        )
        .await
        .expect("a decline");
    let mut outcomes = Vec::new();
    for request in [declined, 9_999] {
        outcomes.push(
            home.storage
                .requests()
                .approve(request, found(series), APPROVED_AT, None)
                .await
                .expect("the approval reads"),
        );
    }
    assert_eq!(
        (
            vec![
                DecideOutcome::IllegalTransition(RequestStatus::Declined),
                DecideOutcome::NotFound,
            ],
            vec![(1, false, vec![false])],
            false,
        ),
        (
            outcomes,
            home.flags(series).await,
            home.follows_new_seasons(series).await,
        ),
    );
}

#[tokio::test]
async fn an_approval_that_cannot_be_recorded_switches_nothing_on() {
    let home = Household::new().await;
    home.series(SERIES, &[(1, false, vec![false; 2])]).await;
    let series = home
        .storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SERIES).expect("a TVDB id"))
        .await
        .expect("the series reads")
        .expect("the series is there")
        .id;
    let request = home.ask(home.member, series_target(SERIES), None).await;
    let before = home.everything().await;
    fail(&home, "BEFORE UPDATE OF status ON requests").await;

    let approval = home
        .storage
        .requests()
        .approve(request, added(series), APPROVED_AT, None)
        .await;

    assert_eq!(
        (true, before),
        (approval.is_err(), home.everything().await),
        "the switches go on with the decision or not at all",
    );
}

async fn fail(home: &Household, event: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER refused {event} BEGIN SELECT RAISE(ABORT, 'refused'); END"
    )))
    .execute(home.storage.pool().write())
    .await
    .expect("the fault is armed");
}

#[tokio::test]
async fn taking_back_the_request_that_added_a_movie_deletes_it_and_retires_its_grab() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    let request = home.ask(home.member, movie_target(), None).await;
    home.approve(request, added(movie)).await;
    let grab = home.grab(a_movie(movie), "hash", 1_100, &[]).await;

    let outcome = home.take_back(request).await;

    assert_eq!(
        (
            taken_back(TitleChange::Removed(movie), &["hash"]),
            true,
            None,
            retired(),
        ),
        (
            outcome,
            home.is_gone(request).await,
            home.storage
                .movies()
                .by_id(movie)
                .await
                .expect("the movie reads"),
            home.grab_ended(grab).await,
        ),
    );
}

#[tokio::test]
async fn taking_back_the_request_that_added_a_series_deletes_it_and_retires_its_grabs() {
    let home = Household::new().await;
    let series = home
        .series(
            SERIES,
            &[(0, false, vec![false]), (1, false, vec![false; 2])],
        )
        .await;
    let request = home.ask(home.member, series_target(SERIES), None).await;
    home.approve(request, added(series)).await;
    // The provider lists another episode and another season meanwhile.
    home.refresh(series, &[(1, 3), (2, 1)]).await;
    let first = home.episodes(series, 1).await;
    let second = home.episodes(series, 2).await;
    let pack = home.grab(a_series(series), "pack", 1_100, &first).await;
    let single = home.grab(a_series(series), "single", 1_600, &second).await;

    let outcome = home.take_back(request).await;

    assert_eq!(
        (
            taken_back(TitleChange::Removed(series), &["pack", "single"]),
            true,
            None,
            [retired(), retired()],
        ),
        (
            outcome,
            home.is_gone(request).await,
            home.storage
                .series()
                .by_id(series)
                .await
                .expect("the series reads"),
            [home.grab_ended(pack).await, home.grab_ended(single).await],
        ),
    );
}

// As Tulsa King stands: season 4 watched before, one of its episodes held.
#[tokio::test]
async fn a_season_that_was_on_before_stays_on_and_the_others_go_off() {
    for whole in [false, true] {
        let home = Household::new().await;
        let before = vec![
            (0, false, vec![false]),
            (1, false, vec![false; 2]),
            (2, false, vec![false; 2]),
            (3, false, vec![false; 2]),
            (4, true, vec![true, false]),
        ];
        let series = home.series(SERIES, &before).await;
        let held = home.episodes(series, 4).await;
        home.episode_file(held[0]).await;
        let asked: Option<&[u16]> = if whole { None } else { Some(&[1, 2, 3]) };
        let request = home.held_series_request(series, asked).await;
        let asked_for = home.flags(series).await;

        let outcome = home.take_back(request).await;

        let season_4 = if whole {
            (4, true, vec![true; 2])
        } else {
            before[4].clone()
        };
        assert_eq!(
            (
                vec![
                    before[0].clone(),
                    (1, true, vec![true; 2]),
                    (2, true, vec![true; 2]),
                    (3, true, vec![true; 2]),
                    season_4,
                ],
                taken_back(TitleChange::Stopped(series), &[]),
                before,
                false,
                true,
            ),
            (
                asked_for,
                outcome,
                home.flags(series).await,
                home.follows_new_seasons(series).await,
                home.is_gone(request).await,
            ),
            "whole series: {whole}",
        );
    }
}

#[tokio::test]
async fn an_approval_taken_back_at_once_leaves_every_flag_as_it_was() {
    const FLAGS: u32 = 7;
    let home = Household::new().await;
    let mut wrong = Vec::new();
    for bits in 0..(1_u32 << FLAGS) {
        let on = |flag: u32| bits & (1 << flag) != 0;
        let tvdb = bits.strict_add(1);
        let before = vec![
            (1, on(0), vec![on(1), on(2)]),
            (2, on(3), vec![on(4), on(5)]),
        ];
        let series = home.series(tvdb, &before).await;
        // The switch writes to seasons yet to start alone; both have started.
        home.set_new_seasons(series, on(6)).await;
        for seasons in [None, Some([1_u16].as_slice())] {
            let request = home.ask(home.member, series_target(tvdb), seasons).await;
            home.approve(request, found(series)).await;
            home.take_back(request).await;
            let after = (
                home.flags(series).await,
                home.follows_new_seasons(series).await,
            );
            if after != (before.clone(), on(6)) {
                wrong.push((before.clone(), on(6), seasons, after));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "what an approval switches on is exactly what taking it back switches off: {wrong:?}",
    );
}

#[tokio::test]
async fn what_somebody_switched_on_since_the_approval_stays_on() {
    let home = Household::new().await;
    let series = home
        .series(
            SERIES,
            &[
                (1, false, vec![false; 2]),
                (2, false, vec![false; 2]),
                (3, false, vec![false; 2]),
            ],
        )
        .await;
    let request = home.held_series_request(series, None).await;
    let first = home.season(series, 1).await;
    let second = home.episodes(series, 2).await;
    // By hand, off and on again: a season, an episode, and the switch itself.
    for on in [false, true] {
        home.storage
            .seasons()
            .set_monitored_with_episodes(first, on)
            .await
            .expect("the season is switched");
        home.storage
            .episodes()
            .set_monitored(second[1], on)
            .await
            .expect("the episode is switched");
        home.set_new_seasons(series, on).await;
    }

    let outcome = home.take_back(request).await;

    assert_eq!(
        (
            taken_back(TitleChange::Stopped(series), &[]),
            vec![
                (1, true, vec![true; 2]),
                (2, false, vec![false, true]),
                (3, false, vec![false; 2]),
            ],
            true,
        ),
        (
            outcome,
            home.flags(series).await,
            home.follows_new_seasons(series).await,
        ),
    );
}

#[tokio::test]
async fn a_title_the_request_added_stays_while_somebody_watches_a_part_of_it() {
    let home = Household::new().await;
    let series = home
        .series(
            SERIES,
            &[(1, false, vec![false; 2]), (2, false, vec![false; 2])],
        )
        .await;
    let request = home
        .ask(home.member, series_target(SERIES), Some(&[1]))
        .await;
    home.approve(request, added(series)).await;
    let second = home.season(series, 2).await;
    home.storage
        .seasons()
        .set_monitored_with_episodes(second, true)
        .await
        .expect("the operator watches season 2");

    let outcome = home.take_back(request).await;

    assert_eq!(
        (
            taken_back(TitleChange::Stopped(series), &[]),
            vec![(1, false, vec![false; 2]), (2, true, vec![true; 2])],
        ),
        (outcome, home.flags(series).await),
    );
}

#[tokio::test]
async fn a_title_the_request_added_stays_while_it_holds_a_file() {
    let home = Household::new().await;
    let series = home
        .series(SERIES, &[(0, false, vec![false]), (1, false, vec![false])])
        .await;
    let request = home.ask(home.member, series_target(SERIES), None).await;
    home.approve(request, added(series)).await;
    let special = home.episodes(series, 0).await;
    home.episode_file(special[0]).await;
    home.episode_event(special[0], EpisodeHistoryKind::Imported, 1_200, None)
        .await;

    assert_eq!(
        (
            taken_back(TitleChange::Stopped(series), &[]),
            vec![(0, false, vec![false]), (1, false, vec![false])],
        ),
        (home.take_back(request).await, home.flags(series).await),
        "a special is nothing the request asked for, and its file is nobody's to lose",
    );
}

#[tokio::test]
async fn what_the_series_gained_since_the_approval_goes_off_with_what_brought_it() {
    let home = Household::new().await;
    let series = home
        .series(SERIES, &[(1, false, vec![false]), (2, true, vec![true])])
        .await;
    let request = home.held_series_request(series, None).await;
    home.refresh(series, &[(1, 2), (2, 2), (3, 1)]).await;
    let gained = home.flags(series).await;

    home.take_back(request).await;

    assert_eq!(
        (
            vec![
                (1, true, vec![true; 2]),
                (2, true, vec![true; 2]),
                (3, true, vec![true]),
            ],
            vec![
                (1, false, vec![false; 2]),
                (2, true, vec![true; 2]),
                (3, false, vec![false]),
            ],
        ),
        (gained, home.flags(series).await),
        "an episode came on by its season and season 3 by the switch, both the approval's; \
         season 2 was on before, and so is what it gains",
    );
}

// Migration 0135 credits New seasons to a request for chosen seasons approved before it.
#[tokio::test]
async fn a_season_gained_outside_the_chosen_ones_goes_with_the_request_that_brought_it() {
    let mut ended = Vec::new();
    for also_asked in [false, true] {
        let home = Household::new().await;
        let series = home.series(SERIES, &[(2, false, vec![false])]).await;
        home.set_new_seasons(series, true).await;
        let request = home
            .ask(home.member, series_target(SERIES), Some(&[2]))
            .await;
        home.approve(request, added(series)).await;
        sqlx::query("UPDATE requests SET turned_on_new_seasons = 1")
            .execute(home.storage.pool().write())
            .await
            .expect("the switch is the request's");
        home.refresh(series, &[(2, 1), (3, 1)]).await;
        if also_asked {
            let other = home
                .ask(home.other, series_target(SERIES), Some(&[3]))
                .await;
            home.approve(other, found(series)).await;
        }
        let covered = home.episodes(series, 3).await;
        let grab = home.grab(a_series(series), "hash", 1_600, &covered).await;

        let outcome = home.take_back(request).await;

        ended.push((
            outcome == taken_back(TitleChange::Removed(series), &["hash"]),
            home.flags(series).await,
            home.grab_ended(grab).await,
        ));
    }
    assert_eq!(
        vec![
            (true, vec![], retired()),
            (
                false,
                vec![(2, false, vec![false]), (3, true, vec![true])],
                open(),
            ),
        ],
        ended,
        "the season New seasons brought goes with its download and leaves the series to nobody, \
         unless another approved request asks for it",
    );
}

#[tokio::test]
async fn a_season_new_seasons_brought_goes_off_after_the_operator_set_that_switch() {
    for on in [false, true] {
        let home = Household::new().await;
        let series = home.series(SERIES, &[(1, false, vec![false])]).await;
        let request = home.ask(home.member, series_target(SERIES), None).await;
        home.approve(request, added(series)).await;
        home.refresh(series, &[(1, 1), (2, 1)]).await;
        home.set_new_seasons(series, on).await;
        home.refresh(series, &[(1, 1), (2, 2), (3, 1)]).await;
        let gained = home.flags(series).await;

        let outcome = home.take_back(request).await;

        let season_3 = (3, on, vec![on]);
        let expected = if on {
            (
                taken_back(TitleChange::Stopped(series), &[]),
                vec![
                    (1, false, vec![false]),
                    (2, false, vec![false; 2]),
                    season_3.clone(),
                ],
            )
        } else {
            (taken_back(TitleChange::Removed(series), &[]), Vec::new())
        };
        assert_eq!(
            (
                vec![(1, true, vec![true]), (2, true, vec![true; 2]), season_3],
                expected,
            ),
            (gained, (outcome, home.flags(series).await)),
            "season 3 came by the operator's own switch, set to {on}",
        );
    }
}

#[tokio::test]
async fn a_season_that_comes_on_as_an_ended_series_goes_on_is_the_requests() {
    let home = Household::new().await;
    let series = home.series(SERIES, &[(1, false, vec![false])]).await;
    let request = home.held_series_request(series, None).await;
    for (status, seasons) in [
        (SeriesStatus::Ended, [(1, 1)].as_slice()),
        (SeriesStatus::Ended, &[(1, 1), (2, 1)]),
        (SeriesStatus::Continuing, &[(1, 1), (2, 1)]),
    ] {
        home.refresh_as(status, series, seasons, None).await;
    }
    let gained = home.flags(series).await;

    home.take_back(request).await;

    assert_eq!(
        (
            vec![(1, true, vec![true]), (2, true, vec![true])],
            vec![(1, false, vec![false]), (2, false, vec![false])],
        ),
        (gained, home.flags(series).await),
    );
}

#[tokio::test]
async fn new_seasons_stay_on_unless_this_request_turned_them_on() {
    let home = Household::new().await;
    let mut kept = Vec::new();
    for (tvdb, followed, another) in [
        (1_u32, false, false),
        (2, true, false),
        (3, false, true),
        (4, true, true),
    ] {
        let series = home.series(tvdb, &[(1, false, vec![false])]).await;
        if followed {
            home.set_new_seasons(series, true).await;
        }
        let request = home.ask(home.member, series_target(tvdb), None).await;
        home.approve(request, found(series)).await;
        let theirs = home.ask(home.other, series_target(tvdb), None).await;
        if another {
            home.approve(theirs, found(series)).await;
        }
        home.take_back(request).await;
        kept.push(home.follows_new_seasons(series).await);
    }
    assert_eq!(
        vec![false, true, true, true],
        kept,
        "off alone where this request turned it on and no other approved request for the whole \
         series is left; one still waiting for approval holds nothing on",
    );
}

#[tokio::test]
async fn what_another_approved_request_covers_stays_until_that_one_is_taken_back() {
    let home = Household::new().await;
    let before = vec![(1, false, vec![false]), (2, false, vec![false])];
    let series = home.series(SERIES, &before).await;
    let mine = home.held_series_request(series, None).await;
    let theirs = home.ask(home.other, series_target(SERIES), None).await;
    home.approve(theirs, found(series)).await;
    let episodes = [
        home.episodes(series, 1).await,
        home.episodes(series, 2).await,
    ]
    .concat();
    let pack = home.grab(a_series(series), "pack", 1_100, &episodes).await;

    let mine = home.take_back(mine).await;
    let between = (
        home.flags(series).await,
        home.follows_new_seasons(series).await,
        home.grab_ended(pack).await,
    );
    let theirs = home
        .storage
        .requests()
        .take_back(theirs, home.other)
        .await
        .expect("the take-back reads and writes");

    let on = vec![(1, true, vec![true]), (2, true, vec![true])];
    assert_eq!(
        (
            taken_back(TitleChange::Stopped(series), &[]),
            (on, true, open()),
            taken_back(TitleChange::Stopped(series), &["pack"]),
            before,
            false,
        ),
        (
            mine,
            between,
            theirs,
            home.flags(series).await,
            home.follows_new_seasons(series).await,
        ),
    );
}

#[tokio::test]
async fn another_request_for_other_seasons_keeps_its_own() {
    let home = Household::new().await;
    let series = home
        .series(SERIES, &[(1, false, vec![false]), (2, false, vec![false])])
        .await;
    let mine = home
        .ask(home.member, series_target(SERIES), Some(&[1]))
        .await;
    home.approve(mine, added(series)).await;
    let theirs = home
        .ask(home.other, series_target(SERIES), Some(&[2]))
        .await;
    home.approve(theirs, found(series)).await;
    let first = home.episodes(series, 1).await;
    let second = home.episodes(series, 2).await;
    let my_grab = home.grab(a_series(series), "mine", 1_100, &first).await;
    let their_grab = home.grab(a_series(series), "theirs", 1_100, &second).await;

    assert_eq!(
        (
            taken_back(TitleChange::Stopped(series), &["mine"]),
            vec![(1, false, vec![false]), (2, true, vec![true])],
            [retired(), open()],
            false,
        ),
        (
            home.take_back(mine).await,
            home.flags(series).await,
            [
                home.grab_ended(my_grab).await,
                home.grab_ended(their_grab).await,
            ],
            home.is_gone(theirs).await,
        ),
        "the title my request added stays, since their request names it",
    );
}

#[tokio::test]
async fn a_waiting_request_keeps_the_title_but_nothing_switched_on() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    let mine = home.ask(home.member, movie_target(), None).await;
    home.approve(mine, added(movie)).await;
    let theirs = home.ask(home.other, movie_target(), None).await;
    let grab = home.grab(a_movie(movie), "hash", 1_100, &[]).await;

    let outcome = home.take_back(mine).await;

    let monitored = home
        .storage
        .movies()
        .by_id(movie)
        .await
        .expect("the movie reads")
        .map(|tracked| tracked.movie.monitored);
    assert_eq!(
        (
            taken_back(TitleChange::Stopped(movie), &["hash"]),
            Some(false),
            retired(),
            false,
        ),
        (
            outcome,
            monitored,
            home.grab_ended(grab).await,
            home.is_gone(theirs).await,
        ),
        "nobody approved the waiting request, so nothing downloads for it",
    );
}

#[tokio::test]
async fn an_approved_request_for_the_same_movie_keeps_it_and_its_download() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    let mine = home.ask(home.member, movie_target(), None).await;
    home.approve(mine, added(movie)).await;
    let theirs = home.ask(home.other, movie_target(), None).await;
    home.approve(theirs, found(movie)).await;
    let grab = home.grab(a_movie(movie), "hash", 1_100, &[]).await;

    assert_eq!(
        (taken_back(TitleChange::Stopped(movie), &[]), open()),
        (home.take_back(mine).await, home.grab_ended(grab).await),
    );
}

#[tokio::test]
async fn only_grabs_made_for_the_request_alone_are_retired() {
    let home = Household::new().await;
    let series = home
        .series(
            SERIES,
            &[
                (1, false, vec![true, false, false]),
                (2, false, vec![false]),
            ],
        )
        .await;
    let first = home.episodes(series, 1).await;
    let second = home.episodes(series, 2).await;
    // Held, and sought in a better copy, since before the request.
    home.episode_file(first[0]).await;
    let picked_before = home
        .grab(a_series(series), "picked-before", 500, &first[1..2])
        .await;
    let request = home.held_series_request(series, Some(&[1])).await;
    let pack = home.grab(a_series(series), "pack", 1_100, &first).await;
    let spanning = home
        .grab(
            a_series(series),
            "spanning",
            1_100,
            &[first.clone(), second].concat(),
        )
        .await;
    let better = home
        .grab(a_series(series), "better", 1_100, &first[..1])
        .await;
    let nameless = home.grab(a_series(series), "nameless", 1_100, &[]).await;

    let outcome = home.take_back(request).await;

    let mut ended = Vec::new();
    for grab in [pack, spanning, better, nameless, picked_before] {
        ended.push(home.grab_ended(grab).await);
    }
    assert_eq!(
        (
            taken_back(TitleChange::Stopped(series), &["pack"]),
            vec![retired(), open(), open(), open(), open()],
        ),
        (outcome, ended),
        "a pack of the season goes; one that also covers another season, a better copy of an \
         episode watched before, one that names no episode and one made before stay",
    );
}

#[tokio::test]
async fn a_release_the_operator_picked_for_the_movie_stays_and_keeps_it() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    let request = home.ask(home.member, movie_target(), None).await;
    home.approve(request, added(movie)).await;
    let by = GrabbedBy::Operator { episode_id: None };
    let picked = home.grab_by(by, a_movie(movie), "picked", 1_100, &[]).await;

    assert_eq!(
        (taken_back(TitleChange::Stopped(movie), &[]), open()),
        (home.take_back(request).await, home.grab_ended(picked).await),
    );
}

#[tokio::test]
async fn a_release_the_operator_picked_for_an_episode_stays_and_ciders_own_grab_goes() {
    let home = Household::new().await;
    let series = home.series(SERIES, &[(1, false, vec![false, false])]).await;
    let request = home.ask(home.member, series_target(SERIES), None).await;
    home.approve(request, added(series)).await;
    let episodes = home.episodes(series, 1).await;
    let by = GrabbedBy::Operator {
        episode_id: Some(episodes[0]),
    };
    let picked = home
        .grab_by(by, a_series(series), "picked", 1_100, &episodes[..1])
        .await;
    let own = home
        .grab(a_series(series), "own", 1_100, &episodes[1..])
        .await;

    assert_eq!(
        (
            taken_back(TitleChange::Stopped(series), &["own"]),
            open(),
            retired(),
        ),
        (
            home.take_back(request).await,
            home.grab_ended(picked).await,
            home.grab_ended(own).await,
        ),
    );
}

#[tokio::test]
async fn a_grab_somebody_still_wants_keeps_the_title() {
    let home = Household::new().await;
    let series = home
        .series(SERIES, &[(0, false, vec![false]), (1, false, vec![false])])
        .await;
    let request = home.ask(home.member, series_target(SERIES), None).await;
    home.approve(request, added(series)).await;
    let special = home.episodes(series, 0).await;
    let picked = home
        .grab(a_series(series), "a-special", 1_100, &special)
        .await;

    assert_eq!(
        (taken_back(TitleChange::Stopped(series), &[]), open()),
        (home.take_back(request).await, home.grab_ended(picked).await),
    );
}

#[tokio::test]
async fn nothing_is_written_once_an_episode_asked_for_arrived() {
    let home = Household::new().await;
    let series = home
        .series(
            SERIES,
            &[(1, false, vec![false; 2]), (2, false, vec![false])],
        )
        .await;
    let request = home
        .ask(home.member, series_target(SERIES), Some(&[1]))
        .await;
    let approved = home.approve(request, added(series)).await;
    let first = home.episodes(series, 1).await;
    let second = home.episodes(series, 2).await;
    home.grab(a_series(series), "pack", 1_100, &first).await;
    // Another season's arrival is none of the request's.
    home.episode_event(second[0], EpisodeHistoryKind::Imported, 1_200, None)
        .await;
    let before_it = home.storage.requests().arrived(&approved).await;
    // Watched and removed since: it arrived all the same.
    home.episode_event(first[0], EpisodeHistoryKind::Imported, 1_300, None)
        .await;
    home.episode_event(first[0], EpisodeHistoryKind::Deleted, 1_400, None)
        .await;
    let before = home.everything().await;

    let outcome = home.take_back(request).await;

    assert_eq!(
        (false, true, TakeBack::Arrived, before),
        (
            before_it.expect("the arrivals read"),
            home.storage
                .requests()
                .arrived(&approved)
                .await
                .expect("the arrivals read"),
            outcome,
            home.everything().await,
        ),
        "the button's answer and the write's are one",
    );
}

#[tokio::test]
async fn a_movie_arrived_once_it_holds_a_file_or_was_imported_since() {
    for removed in [false, true] {
        let home = Household::new().await;
        let movie = home.movie(false).await;
        let request = home.ask(home.member, movie_target(), None).await;
        let approved = home.approve(request, added(movie)).await;
        if removed {
            home.storage
                .movie_history()
                .insert(&NewMovieHistory {
                    movie_id: movie,
                    event: MovieHistoryKind::Imported,
                    detail: None,
                    created_at: at(1_200),
                })
                .await
                .expect("an import");
        } else {
            home.storage
                .movie_files()
                .insert(&test_util::movie_file(
                    movie,
                    "/movies/fc.mkv".to_owned(),
                    1,
                    cider_core::QualityTier::WebDl1080p,
                    at(1_200),
                ))
                .await
                .expect("a file");
        }
        let before = home.everything().await;
        assert_eq!(
            (TakeBack::Arrived, true, before),
            (
                home.take_back(request).await,
                home.storage
                    .requests()
                    .arrived(&approved)
                    .await
                    .expect("the arrivals read"),
                home.everything().await,
            ),
            "removed again since: {removed}",
        );
    }
}

#[tokio::test]
async fn a_file_held_before_the_request_is_no_arrival() {
    let home = Household::new().await;
    let before = vec![(1, false, vec![false; 2])];
    let series = home.series(SERIES, &before).await;
    let first = home.episodes(series, 1).await;
    home.episode_file(first[0]).await;
    home.episode_event(first[0], EpisodeHistoryKind::Imported, 500, None)
        .await;
    let request = home.held_series_request(series, None).await;

    assert_eq!(
        (taken_back(TitleChange::Stopped(series), &[]), before),
        (home.take_back(request).await, home.flags(series).await),
    );
}

#[tokio::test]
async fn another_users_request_is_left_alone() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    let theirs = home.ask(home.other, movie_target(), None).await;
    home.approve(theirs, added(movie)).await;
    let before = home.everything().await;

    assert_eq!(
        (TakeBack::NotFound, TakeBack::NotFound, before),
        (
            home.take_back(theirs).await,
            home.take_back(9_999).await,
            home.everything().await,
        ),
    );
}

#[tokio::test]
async fn an_ended_request_is_left_alone() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    let mut outcomes = Vec::new();
    for ended in [RequestStatus::Declined, RequestStatus::Completed] {
        let request = home.ask(home.member, movie_target(), None).await;
        let from = if matches!(ended, RequestStatus::Completed) {
            home.approve(request, added(movie)).await;
            RequestStatus::Approved
        } else {
            RequestStatus::Pending
        };
        home.storage
            .requests()
            .decide(
                request,
                &RequestDecision {
                    from,
                    status: ended,
                    decided_at: 1_500,
                    decided_by: None,
                    decline_reason: None,
                },
            )
            .await
            .expect("the request ends");
        let before = home.everything().await;
        outcomes.push((
            home.take_back(request).await,
            before == home.everything().await,
        ));
    }
    assert_eq!(
        vec![
            (TakeBack::Decided(RequestStatus::Declined), true),
            (TakeBack::Decided(RequestStatus::Completed), true),
        ],
        outcomes,
    );
}

#[tokio::test]
async fn a_waiting_request_and_one_whose_title_is_gone_just_go() {
    let home = Household::new().await;
    let waiting = home.ask(home.member, series_target(SERIES), None).await;
    let movie = home.movie(false).await;
    let orphan = home.ask(home.member, movie_target(), None).await;
    home.approve(orphan, added(movie)).await;
    let _ = home
        .storage
        .movies()
        .delete(movie)
        .await
        .expect("the operator deletes the title");
    let nothing = || TakeBack::TakenBack(TakenBack::default());
    assert_eq!(
        (nothing(), nothing(), true, true),
        (
            home.take_back(waiting).await,
            home.take_back(orphan).await,
            home.is_gone(waiting).await,
            home.is_gone(orphan).await,
        ),
    );
}

// The title of an approved request deleted and added again by hand is not the
// one the approval added.
#[tokio::test]
async fn a_title_added_again_by_hand_since_is_left_alone() {
    let home = Household::new().await;
    let movie = home.movie(false).await;
    let request = home.ask(home.member, movie_target(), None).await;
    home.approve(request, added(movie)).await;
    let _ = home
        .storage
        .movies()
        .delete(movie)
        .await
        .expect("the operator deletes the title");
    let again = home.movie(true).await;

    let outcome = home.take_back(request).await;

    assert_eq!(
        (
            movie,
            taken_back(TitleChange::Stopped(again), &[]),
            Some(true),
        ),
        (
            again,
            outcome,
            home.storage
                .movies()
                .by_id(again)
                .await
                .expect("the movie reads")
                .map(|tracked| tracked.movie.monitored),
        ),
        "the new row took the freed id",
    );
}

#[tokio::test]
async fn a_take_back_that_fails_half_way_leaves_everything_as_it_was() {
    let home = Household::new().await;
    let series = home
        .series(SERIES, &[(1, false, vec![false; 2]), (2, true, vec![true])])
        .await;
    let request = home.held_series_request(series, None).await;
    let first = home.episodes(series, 1).await;
    home.grab(a_series(series), "pack", 1_100, &first).await;
    let movie = home.movie(false).await;
    let added_one = home.ask(home.member, movie_target(), None).await;
    home.approve(added_one, added(movie)).await;
    home.grab(a_movie(movie), "hash", 1_100, &[]).await;
    let before = home.everything().await;
    // The delete of the request is the last write of the whole act.
    fail(&home, "BEFORE DELETE ON requests").await;

    let mut failed = Vec::new();
    for id in [request, added_one] {
        failed.push(
            home.storage
                .requests()
                .take_back(id, home.member)
                .await
                .is_err(),
        );
    }

    assert_eq!((vec![true; 2], before), (failed, home.everything().await));
}
